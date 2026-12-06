//! M4a school population, v2 (docs/design/npc-schedules.md; first slice docs/design/M4a-population.md):
//! HL's own timetable, read from the player's `PhoenixGameData.sqlite`, runs for every character
//! on the server-owned game clock; only characters near a player get a body.
//!
//! - **Named characters** (`CharacterDefinition`): the 146 students plus everyone with an active
//!   `Schedule_Overland` "Main" entry (professors, staff, villagers) and HL's house ghosts, whose
//!   daily round is keyed `M_ATL_01_<House>` (Fat Friar: breakfast at the Hufflepuff table,
//!   library, Clock Tower, common room...). Each carries its HL identity: name, house, year,
//!   gender, `Registry` subtype → [`NpcKind`], ghosts' own one-off meshes (`look`).
//! - **Students' week**: their year's `ActivityDefinition` classes (Mon-Fri); breakfast and dinner
//!   at their house table (HL's `Breakfast_*` / `Dinner_*` Great Hall windows); clubs and
//!   excursions on their weekdays for a share of students; their house common room in the evening;
//!   free time at castle `FreeTime`/`Mingle` spots otherwise; in bed 21:30-07:00.
//! - **Everyone else**: their rows (highest `Priority`, then the narrowest window), including
//!   `GoToBed` → `Sleep` at the activity's hours (absent).
//! - **Stations** (`crate::stations`): at their location a character takes a free HL station
//!   inside the location's volume and does its task (sit, eat, read, talk, lean...), replicated
//!   as `Npc::task`; classrooms keep their furniture seats (`crate::seats`).
//! - **Crowds** (`SeatFillerSchedule`, HL's seat fillers: 962 castle and 379 Hogsmeade places by
//!   count — Great Hall tables 600-1930, common rooms, courtyards, the Hogsmeade high street,
//!   graveyard ghosts at night): anonymous lightweight bodies (no physics) that exist only while
//!   a player is within the row's own `FillDistance`, on stations where the room has them.
//!   `BP_GhostSpawner_C` markers add a roaming ghost each.
//! - **Virtual state** for named characters: a straight-line walk from where they were to where
//!   they should be, advanced by real time, so a character is where the schedule says whether
//!   or not anybody watched it get there. Bodies within `npc.embody_m` of a player (capped at
//!   `--npcs`) walk server-side paths (`crate::nav`) and dissolve beyond `npc.disembody_m`.

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use avian3d::prelude::*;
use bevy::prelude::*;
use lightyear::prelude::*;
use rusqlite::{Connection, OpenFlags, types::ValueRef};
use shared::{
    Character, Locomotion, PlayerInput, Seated,
    ambient::{NpcKind, NpcTask},
    appearance::{Appearance, Gender, House, Pronoun, VoiceGender},
    movement::FLOAT_HEIGHT,
    net::{NetLoco, Npc, PlayerName},
};

use shared::worldcol::WorldCollision;

use crate::npc_tuning as tuning;

pub use crate::clock::GameClock;
use crate::{
    CellRooms, ServerPlayer, ServerSettings, nav,
    npc_stairs::FlightGround,
    stations::{Holder, Stations},
};

// Embody / virtual-walk / bedtime / crowd-fill / ghost-speed tunables are the `npc.*`
// properties in `crate::npc_tuning` (docs/properties/npc.md).
/// Crowd bodies (seat fillers) at most at once, by default (`--crowd`). 90 since 2026-10-11 (was 60):
/// with the 30 named diners that is 113 NPCs in the Great Hall at dinner, which holds 60 fps on a
/// quiet box (docs/design/living-npcs.md §8).
pub const DEFAULT_CROWD: usize = 90;

#[derive(Clone)]
pub struct PopulationConfig {
    pub db: PathBuf,
    pub max_bodies: usize,
    pub max_crowd: usize,
    /// The install (direct world), for HL's named-character looks (`/Game/Data/CC/...`).
    pub provider: Option<std::sync::Arc<hlassets::provider::Provider>>,
}

/// HL's ghost character definitions the crowds and unnamed ghosts draw from
/// (`/Game/Data/CC/Ghost/DA_ExtraGhostCharacter{F,M}{1..5}`).
const EXTRA_GHOSTS: usize = 5;

/// The ghosts' looks from HL's `CustomizableCharacterDefinition`s: named ghosts by character id,
/// and the generic female / male ones (`hlassets::export::cc` wire strings).
#[derive(Default)]
struct GhostLooks {
    named: HashMap<String, String>,
    female: Vec<String>,
    male: Vec<String>,
}

fn load_ghost_looks(p: &hlassets::provider::Provider, ids: &[String]) -> GhostLooks {
    use hlassets::export::cc;
    let read = |id: &str| -> Option<String> {
        let path = format!("/Game/Data/CC/Ghost/DA_{id}");
        p.package_id(&path)?;
        match cc::customizable_character(p, &path) {
            Ok(l) if !l.pieces.is_empty() => Some(cc::to_wire(&l)),
            Ok(_) => None,
            Err(e) => {
                warn!("population: ghost look {path}: {e:#}");
                None
            }
        }
    };
    let mut g = GhostLooks::default();
    for id in ids {
        if let Some(w) = read(id) {
            g.named.insert(id.clone(), w);
        }
    }
    for i in 1..=EXTRA_GHOSTS {
        g.female.extend(read(&format!("ExtraGhostCharacterF{i}")));
        g.male.extend(read(&format!("ExtraGhostCharacterM{i}")));
    }
    g
}

/// A school-year character is a student, except HL's shopkeepers: `CharacterDefinition` gives some
/// vendors a Year (Gerbold Ollivander 4, Calliope Snelling 3, Eddie Thistlewood 3), which sent them
/// to class as students instead of keeping their shops (RC50 gate: Ollivanders had no shopkeeper).
fn is_student(year: u8, subtype: &str) -> bool {
    (1..=7).contains(&year) && NpcKind::from_subtype(subtype) != NpcKind::Vendor
}

/// rc183 ([`hl_roster`]): only HL's school registry goes to school (`Registry.SubtypeID` `Student`,
/// `T3Student`, `Prefect` with a Year). `CharacterDefinition` gives a Year to 26 townsfolk (the
/// Feldcroft Sallows, the Irondale Abrils, the Bickles, Sirona at the Three Broomsticks, Patrick
/// Redding at Honeydukes, Thaddeus Travers at Dervish and Banges...), to Professor Fig (5) and to the
/// calibration extra; [`is_student`] sent all of them to Year 3 / Year 5 lessons in the castle.
fn is_hl_student(year: u8, subtype: &str) -> bool {
    (1..=7).contains(&year) && NpcKind::from_subtype(subtype) == NpcKind::Student
}

/// rc183: HL's own roster and days (`OPENHL_NPC_HL_ROSTER`, default on): [`is_hl_student`], and a
/// student with HL `Main` rows of their own keeps them (HL's named students hold one place all day —
/// Sebastian at the DADA Tower, Poppy at the Beasts class, Amit up the Astronomy Tower — from a
/// staggered wake to `WanderAndVanish`, then bed) instead of the synthesized week of lessons, meals
/// and evenings, which stays for the students HL gives no day (the T3 students, the prefects).
/// `0`: every Year 1-7 character but vendors is a student on the synthesized week (before rc183).
fn hl_roster() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_on("OPENHL_NPC_HL_ROSTER"))
}

/// rc180: HL's painted characters (`Registry.SubtypeID` `PortraitCharacter`: the Fat Lady, Sir Cadogan,
/// the Librarian's portrait... 14 with `Main` rows; `AmbientPortrait`) live in their frames. Their
/// schedule rows only name the painting's station site (`HOG_Portrait_FatLady`), and HL seats the
/// body at the frame's `BP_StationPortrait_*`, flattened into the canvas by the portrait Blueprint
/// (`FlattenPercent`, frame mask, its own light rig). We have no painted-body renderer, so as walkers
/// they stood on the floor under their frames (owner rc178). They are not spawned.
/// `OPENHL_NPC_PORTRAITS_STAY=0`: they walk again (before rc180).
fn lives_in_painting(subtype: &str) -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_on("OPENHL_NPC_PORTRAITS_STAY")) && is_painted_subtype(subtype)
}

/// [`lives_in_painting`] without its switch.
fn is_painted_subtype(subtype: &str) -> bool {
    subtype.eq_ignore_ascii_case("PortraitCharacter") || subtype.eq_ignore_ascii_case("AmbientPortrait")
}

/// Named characters' own looks (students, professors, staff, townsfolk...): HL's
/// `CustomizableCharacterDefinition` `/Game/Data/CC/<group>/DA_<CharacterID>` (any group but the
/// ghosts', which [`load_ghost_looks`] reads), as `hlassets::export::cc` wire strings by id.
pub(crate) fn load_named_looks(p: &hlassets::provider::Provider, ids: &[String]) -> HashMap<String, String> {
    use hlassets::export::cc;
    let mut index: HashMap<String, String> = HashMap::new();
    for (_, path, _) in p.packages() {
        if let Some(rest) = path.strip_prefix("/Game/Data/CC/")
            && !rest.starts_with("Ghost/")
            && let Some(leaf) = rest.rsplit('/').next()
            && let Some(id) = leaf.strip_prefix("DA_")
        {
            index.entry(id.to_ascii_lowercase()).or_insert_with(|| path.to_owned());
        }
    }
    let mut out = HashMap::new();
    for id in ids {
        let Some(path) = index.get(&id.to_ascii_lowercase()) else { continue };
        match cc::customizable_character(p, path) {
            Ok(l) if !l.pieces.is_empty() => {
                out.insert(id.clone(), cc::to_wire(&l));
            }
            Ok(l) => warn!("population: {path}: no pieces resolved ({:?})", l.skipped),
            Err(e) => warn!("population: look {path}: {e:#}"),
        }
    }
    out
}

/// Console lines for this module (`/npcs`), forwarded by main's console. The clock
/// itself (`/time`, `/timescale`) is `crate::clock`.
#[derive(Resource, Default)]
pub struct PopulationCommands(pub Vec<String>);

/// SCHOOL-LIFE HOOK (docs/design/progression.md §1A.2; written only by `crate::school::curfew`):
/// night patrols and investigations. HL character id → (HL location id, activity label). While an
/// entry exists the character goes to that location instead of following its schedule (walking
/// there like any other schedule change), and holds no station there (patrols stand and look).
#[derive(Resource, Default)]
pub struct ScheduleOverrides(pub HashMap<String, (String, String)>);

/// DEV / filming (`/stage`, trailer v4): the [`ScheduleOverrides`] location id prefix of a staged
/// character. Staged locations are appended to [`Population`]'s own location list (no HL row).
pub const STAGE_PREFIX: &str = "STAGE:";

/// A parsed `/stage` console line (see [`parse_stage`]).
#[derive(Clone, Debug, PartialEq)]
pub enum StageCmd {
    /// Put `who` at `at` (feet, world m) facing `yaw_deg` (our yaw, degrees), awake whatever the
    /// schedule says; with `walk_to` (x, z) they then walk there and face `yaw_deg` on arrival.
    Place { who: String, at: Vec3, yaw_deg: f32, walk_to: Option<(f32, f32)> },
    /// Hand `who` back to the schedule.
    Off { who: String },
}

pub const STAGE_USAGE: &str = "usage: /stage <character id or name fragment> <x> <y> <z> <yaw deg> [walk-to <x> <z>] | /stage <character> off";

/// `/stage <who> <x> <y> <z> <yaw> [walk-to <x> <z>]` | `/stage <who> off`.
pub fn parse_stage(line: &str) -> Result<StageCmd, String> {
    let w: Vec<&str> = line.split_whitespace().collect();
    if w.first() != Some(&"/stage") || w.len() < 3 {
        return Err(STAGE_USAGE.into());
    }
    let who = w[1].to_owned();
    if w.len() == 3 && w[2].eq_ignore_ascii_case("off") {
        return Ok(StageCmd::Off { who });
    }
    let num = |i: usize| w.get(i).and_then(|v| v.parse::<f32>().ok()).filter(|v| v.is_finite()).ok_or_else(|| STAGE_USAGE.to_owned());
    let at = Vec3::new(num(2)?, num(3)?, num(4)?);
    let yaw_deg = num(5)?;
    let walk_to = match w.get(6) {
        None => None,
        Some(k) if k.eq_ignore_ascii_case("walk-to") && w.len() == 9 => Some((num(7)?, num(8)?)),
        Some(_) => return Err(STAGE_USAGE.into()),
    };
    Ok(StageCmd::Place { who, at, yaw_deg, walk_to })
}

/// Character `id` is `/stage`d (its [`ScheduleOverrides`] entry is a [`STAGE_PREFIX`] location).
fn is_staged(ov: Option<&ScheduleOverrides>, id: &str) -> bool {
    ov.and_then(|o| o.0.get(id)).is_some_and(|(loc, _)| loc.starts_with(STAGE_PREFIX))
}

/// A `/stage`d body standing where the server has no ground (an interior the world export has
/// no floor for): held at this body position every fixed tick instead of falling through the
/// floor the clients draw (render-126 retest: Aesop fell to y -3.8). Removed by `/stage off`.
#[derive(Component)]
pub struct StagedPin(pub Vec3);

/// Every fixed tick: pinned staged bodies stay where the director put them (cf. `transit::pin_held`).
fn pin_staged(mut q: Query<(&StagedPin, &mut Position, &mut LinearVelocity)>) {
    for (p, mut pos, mut vel) in &mut q {
        pos.0 = p.0;
        vel.0 = Vec3::ZERO;
    }
}

/// Feet for a staged body at the director's spot `at`, with `ground(p)` = the ground right
/// under `p` (at about its height) if any: that ground, else the nearest ground within 2 m
/// around the spot, else the spot as given. Never "no body" (render-126: a staged spot the
/// schedule's 2.5 m ground search missed was never embodied). `.1`: stood on found ground.
fn staged_feet(at: Vec3, mut ground: impl FnMut(Vec3) -> Option<Vec3>) -> (Vec3, bool) {
    if let Some(g) = ground(at) {
        return (g, true);
    }
    for r in [0.5_f32, 1.0, 1.5, 2.0] {
        for k in 0..8 {
            let a = k as f32 * std::f32::consts::FRAC_PI_4;
            if let Some(g) = ground(at + Vec3::new(a.cos() * r, 0.0, a.sin() * r)) {
                return (g, true);
            }
        }
    }
    (at, false)
}

/// PLUGIN HOOK (docs/design/plugins.md §18.3; written only by `crate::plugins` from a plugin's
/// `assign-npcs`): HL character id → where a scheduling plugin wants them. Consulted after
/// [`ScheduleOverrides`] and only while `npc.native_scheduler` is `false`; a character without an
/// assignment then keeps doing what it was doing.
#[derive(Resource, Default)]
pub struct PluginAssignments(pub HashMap<String, PluginAssignment>);

#[derive(Clone, Debug, PartialEq)]
pub struct PluginAssignment {
    /// HL `LocationID`; `None` = asleep / absent.
    pub location: Option<String>,
    /// Shown on the NPC (`Npc::activity`).
    pub activity: String,
    /// HL activity type steering station use: "Class" | "Meal" | "Club" | "Sleep" | anything
    /// else (free time).
    pub kind: Option<String>,
}

/// Summary of every named character for the plugin host's snapshot.
#[derive(Clone, Debug)]
pub struct NpcSummary {
    pub id: String,
    pub name: String,
    pub kind: NpcKind,
    pub student: bool,
    pub embodied: bool,
    pub activity: String,
    pub location: Option<String>,
}

/// SCHOOL-LIFE HOOK (docs/design/progression.md §1A, "NPC professors at their desks"): staff take
/// HL's professor desk stations (`BP_Station_ProfessorDesk_1p_C`) of their location when it has any.
fn prefer_desk(stations: &Stations, cands: Vec<usize>, kind: NpcKind) -> Vec<usize> {
    if kind != NpcKind::Staff {
        return cands;
    }
    let desks: Vec<usize> = cands.iter().copied().filter(|&i| stations.all[i].class.contains("ProfessorDesk")).collect();
    if desks.is_empty() { cands } else { desks }
}

// ---------------------------------------------------------------------------
// Data
// ---------------------------------------------------------------------------

/// A location's volume (HL `Locations.Volume*`): a box rotated about the vertical.
#[derive(Clone, Copy, Debug)]
struct Vol {
    center: Vec3,
    /// Half extents along the box's own x / z (m) and up (m).
    half: Vec2,
    half_y: f32,
    /// Rotation about +Y (rad, UE yaw).
    rot: f32,
}

impl Vol {
    fn contains(&self, p: Vec3, margin: f32) -> bool {
        let d = p - self.center;
        if d.y.abs() > self.half_y + 2.5 {
            return false;
        }
        // UE yaw rotates x toward y (= our z).
        let (s, c) = self.rot.sin_cos();
        let lx = d.x * c + d.z * s;
        let lz = -d.x * s + d.z * c;
        lx.abs() <= self.half.x + margin && lz.abs() <= self.half.y + margin
    }
    fn reach(&self) -> f32 {
        self.half.length()
    }
}

struct Loc {
    id: String,
    feet: Vec3,
    yaw: f32,
    /// Spread radius for several characters at one location (m).
    radius: f32,
    vol: Option<Vol>,
    /// Other locations sharing this exact volume (the Great Hall's four house tables): a station
    /// belongs to whichever of them has the nearest point.
    siblings: Vec<usize>,
}

/// What an activity is (HL `ActivityTypes`), as far as behaviour goes.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum Act {
    Class,
    Meal,
    Club,
    Sleep,
    #[default]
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
}

#[derive(Clone)]
struct Entry {
    start: u16,
    end: u16,
    /// Bit 0 = Sunday .. bit 6 = Saturday.
    days: u8,
    priority: i32,
    loc: usize,
    activity: String,
    act: Act,
}

impl Entry {
    fn active(&self, day: u8, now: u16) -> bool {
        if self.days & (1 << day) == 0 {
            return false;
        }
        window(self.start, self.end, now)
    }
    fn span(&self) -> u16 {
        if self.start <= self.end { self.end - self.start } else { 2400 - self.start + self.end }
    }
}

/// `now` within [start, end) (HHMM), wrapping midnight.
fn window(start: u16, end: u16, now: u16) -> bool {
    if start <= end { start <= now && now < end } else { now >= start || now < end }
}

/// The schedule entry a character follows at `now` on `day` (highest priority, then the narrowest window).
fn best_entry(d: &NpcDef, day: u8, now: u16) -> Option<&Entry> {
    d.entries.iter().filter(|e| e.active(day, now)).max_by_key(|e| (e.priority, u16::MAX - e.span()))
}

/// rc79: a shopkeeper's counter hours from a day sampled every 10 minutes ((HHMM, at the counter), in time
/// order): the first sample at the counter to 10 minutes after the last; `None` if never there.
fn vendor_window(samples: impl Iterator<Item = (u16, bool)>) -> Option<(u16, u16)> {
    let open: Vec<u16> = samples.filter(|s| s.1).map(|s| s.0).collect();
    Some((*open.first()?, open.last().map(|&t| if t >= 2350 { 2400 } else { add_min(t, 10) })?))
}

/// HHMM + minutes.
fn add_min(hhmm: u16, m: u16) -> u16 {
    let t = (hhmm / 100 * 60 + hhmm % 100 + m) % 1440;
    t / 60 * 100 + t % 60
}

struct NpcDef {
    id: String,
    name: String,
    student: bool,
    kind: NpcKind,
    look: Option<String>,
    appearance: Appearance,
    entries: Vec<Entry>,
    /// The student's friend clique (0 = none): cliques of ~3 share a house and year and keep one timetable
    /// of meals, electives, clubs and free-time spots, so they leave, walk and sit together.
    friends: u64,
    /// School year (0 = not a student): Years 3+ may spend a weekend block in Hogsmeade.
    year: u8,
    /// rc183 ([`hl_roster`]): a student whose day is their own HL `Main` rows (no synthesized week).
    own_day: bool,
}

/// A place students spend free time, from HL's own student seat-filler rows (`SeatFillerSchedule`,
/// SubtypeID `*Student`): the location, the row's hours, HL's head count as the weight.
#[derive(Clone, Debug)]
struct FreeSpot {
    loc: usize,
    start: u16,
    end: u16,
    weight: f32,
    /// Common rooms, dorm lobbies and house tables: that house only.
    house: Option<House>,
    /// Hogsmeade (weekend visits of Years 3+).
    village: bool,
    /// Open to the sky (courtyards, bridges, grounds, village streets): left in the rain.
    outdoor: bool,
}

/// `OPENHL_<var>=0` / `off` turns a behaviour off (read once).
fn env_on(var: &str) -> bool {
    !std::env::var(var).is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off"))
}

/// Students' free time at HL's student places with staggered blocks, bedtimes and weekend village
/// visits (docs/design/npc-schedules.md); `OPENHL_NPC_HL_FREETIME=0` = the old pool (any `HOG_`
/// FreeTime / Mingle location, re-drawn every game hour, everyone to bed at `npc.bedtime`).
fn hl_freetime() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_on("OPENHL_NPC_HL_FREETIME"))
}

/// Rain sends free time indoors, thins outdoor crowds, hurries walkers (`OPENHL_NPC_RAIN=0` off).
fn rain_reactions() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_on("OPENHL_NPC_RAIN"))
}

/// Standing NPCs clear the area round a spell's impact (`OPENHL_NPC_SPELL_REACT=0` off).
fn spell_reactions() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_on("OPENHL_NPC_SPELL_REACT"))
}

/// Named walkers sidestep / wait for players in their way (`OPENHL_NPC_YIELD=0` off).
fn named_yield() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_on("OPENHL_NPC_YIELD"))
}

/// NPC walkers keep out of each other (`nav::separate`; `OPENHL_NPC_SEPARATE=0` off).
fn npc_separation() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_on("OPENHL_NPC_SEPARATE"))
}

/// A named NPC's key for `nav::separate` (apart from every crowd key).
fn named_key(e: Entity) -> u64 {
    e.to_bits() | 1 << 63
}

/// A crowd member's key for `nav::separate`.
fn crowd_key(row: usize, i: u16) -> u64 {
    (row as u64) << 16 | i as u64
}

/// Every NPC's feet and key: the named bodies (`named`: entity, body centre) and the crowd.
fn npc_bodies(named: impl Iterator<Item = (Entity, Vec3)>, pop: &Population) -> Vec<(Vec3, u64)> {
    named.map(|(e, p)| (p - Vec3::Y * FLOAT_HEIGHT, named_key(e))).chain(pop.crowd.iter().map(|(&(row, i), b)| (b.pos, crowd_key(row, i)))).collect()
}

/// Round 2 (protocol 0033): a startled NPC holds `NpcTask::React` for `npc.spell_flinch_secs` (the
/// client plays HL's `DragonFight_React_*` clip) before stepping back (`OPENHL_NPC_REACT_CLIPS=0`:
/// round 1's movement only, the task never changes).
fn react_clips() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_on("OPENHL_NPC_REACT_CLIPS"))
}

/// Round 2: a seated named body's rigid body is disabled while it sits, so the capsule stays on
/// the seat point instead of floating up onto the bench collider (`OPENHL_NPC_SEAT_PIN=0` off).
/// Safe only with `shared::phys_disable::BodyDisableFlagPlugin` (RC57 crash: avian 0.7 left the
/// stood-up body's colliders flagged disabled and double-counted its contacts).
fn seat_pin() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_on("OPENHL_NPC_SEAT_PIN"))
}

/// rc183: someone who walked into an interior the server has no floor for stays inside (no body)
/// until the schedule sends them elsewhere. Before, the next embody pass found ground at their spot,
/// put them back on the way, and they walked into the doorway again: the same character vanished
/// and reappeared every few seconds (rc182: Eleazar Fig, Bully2, Eric Skillington twice within 3 s
/// in the History classroom). `OPENHL_NPC_STAY_INSIDE=0`: re-embodied at once (before rc183).
fn stay_inside() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_on("OPENHL_NPC_STAY_INSIDE"))
}

/// rc183: people leaving an interior come out of its doorway one at a time, each beside the last
/// ([`DOOR_GAP_SECS`] apart, a hashed step to the side), not all on one point in the same frame
/// (rc182: seven of a History class appeared on one spot as the bell rang). `OPENHL_NPC_DOOR_TRICKLE=0`: off.
fn door_trickle() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_on("OPENHL_NPC_DOOR_TRICKLE"))
}

/// rc183: a crowd member never wears the same face and hair as another NPC within
/// [`TWIN_M`] (the look is re-rolled inside the same capped variety). `OPENHL_NPC_DISTINCT_LOOKS=0`: off.
fn distinct_looks() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_on("OPENHL_NPC_DISTINCT_LOOKS"))
}

/// rc183: the curfew watchers' extra prefects (`<generic prefect>#2`, `#3`: not HL characters,
/// sharing the generic prefect's name) exist only on a night patrol. Through the day they were three
/// "Generic Gryffindor Prefect Boy"s in class and the corridors. `OPENHL_NPC_CLONES_DUTY_ONLY=0`:
/// they keep a student's day (before rc183).
fn clones_on_duty_only() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_on("OPENHL_NPC_CLONES_DUTY_ONLY"))
}

/// rc183: a station's clip plays only at the station (feet within [`STATION_REACH`] of its place,
/// seated tasks only while seated), and someone standing with nobody near and no station is in HL's
/// `Observe` (`Idle`: the client's idle with HL's idle breaks), not the planter-investigate loop.
/// `OPENHL_NPC_TASK_IN_PLACE=0`: the station task wherever the body stopped, `Browse` as the
/// fallback (before rc183).
fn task_in_place() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_on("OPENHL_NPC_TASK_IN_PLACE"))
}

/// rc183: an extra curfew prefect ([`clones_on_duty_only`]) with no patrol to walk: no body.
fn off_duty_clone(id: &str, ov: Option<&ScheduleOverrides>) -> bool {
    clones_on_duty_only() && id.contains('#') && !ov.is_some_and(|o| o.0.contains_key(id))
}

/// rc183: a named character with no free station at their place joins someone standing near for a
/// chat, else stands where they are (HL's `Observe`); never a walk to a random point of the location
/// every 25-45 s, a third of the time even with a partner at hand (rc182: bodies pacing a few metres
/// back and forth in corridors). `OPENHL_NPC_STAY_PUT=0`: the random strolls (before rc183).
fn stay_put() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_on("OPENHL_NPC_STAY_PUT"))
}

/// rc183 ([`task_in_place`]): may a body at `feet` play its station's `task` there? A seated task
/// only while seated; a station clip (lean, browse, drink, cheer...) only within [`STATION_REACH`] of
/// the station's place `place`, on its storey; standing idle and talking anywhere.
fn station_task_here(task: NpcTask, feet: Vec3, place: Vec3, seated: bool) -> bool {
    if task.seated() {
        return seated;
    }
    matches!(task, NpcTask::Idle | NpcTask::Talk) || (feet.with_y(0.0).distance(place.with_y(0.0)) <= STATION_REACH && (feet.y - place.y).abs() < 1.0)
}

/// rc183: how far from its station place a body may stand and still play the station's clip (m).
const STATION_REACH: f32 = 0.75;
/// rc183: crowd looks are distinct within this of each other (m).
const TWIN_M: f32 = 12.0;
/// rc183: seconds between two people coming out of one doorway.
const DOOR_GAP_SECS: f32 = 1.2;

/// A startled body's timeline (round 2): `(step_at, until)`. The step back starts once the
/// reaction clip's first beat is over (`flinch`); the body is back to what it did after the walk
/// (`travel`) and the hold facing the impact.
fn react_schedule(now: f32, flinch: f32, travel: f32, hold: f32) -> (f32, f32) {
    (now + flinch, now + flinch + travel + hold)
}

/// HL location ids of Hogsmeade interiors (shops, pubs) among the seat-filler places; every other
/// `HM_` place is a street, square or yard.
const HM_INDOORS: [&str; 9] = ["HM_Honeydukes", "HM_HoneyDukesBackRoom", "HM_ThreeBroomsticks", "HM_Hogshead", "HM_Zonkos", "HM_CeridwensCauldrons", "HM_HairdressingSalon", "HM_DogweednDeathcap", "HM_BroomShopping"];

/// Is HL location `id` open to the sky (a courtyard, bridge, the grounds, a village street)?
pub(crate) fn outdoor(id: &str) -> bool {
    if id.starts_with("HM_") {
        return !HM_INDOORS.iter().any(|i| i.eq_ignore_ascii_case(id));
    }
    let l = id.to_ascii_lowercase();
    ["courtyard", "garden", "grounds", "bridge", "pitch", "ponddock", "boathouse", "owlery", "athletes", "astronomytower", "class_flying"].iter().any(|k| l.contains(k))
}

/// HHMM -> minutes since midnight, and back.
fn hhmm_min(t: u16) -> u16 {
    (t / 100) * 60 + t % 100
}

fn sub_min(hhmm: u16, m: u16) -> u16 {
    add_min(hhmm, 1440 - (m % 1440))
}

fn unit64(h: u64) -> f64 {
    ((h >> 11) as f64 + 0.5) / (1u64 << 53) as f64
}

/// What a character is doing now.
#[derive(Clone, PartialEq, Debug)]
enum Doing {
    At { loc: usize, activity: String, act: Act },
    Asleep,
}

struct NpcState {
    doing: Doing,
    /// Virtual walk (feet): from → to, started at real time `depart`.
    from: Vec3,
    to: Vec3,
    depart: f32,
    body: Option<Entity>,
    /// The location they were at before this walk (for leaving through its door).
    from_loc: Option<usize>,
    /// Embodied on an island (a ledge / roof the grid can't leave): stay virtual
    /// until this walk arrives.
    hold_virtual: bool,
    /// A real classroom seat this body currently holds (M4a seats, `crate::seats`):
    /// (location index, seat index). Only ever held while embodied; freed the moment
    /// the body dissolves or the schedule moves them elsewhere.
    seat: Option<(usize, usize)>,
    /// An HL station place this body holds (`crate::stations`), freed like `seat`.
    station: Option<(usize, u32)>,
    /// A station was already looked for at this location (don't search every second).
    station_tried: bool,
    /// What the body is doing where it stands (replicated as `Npc::task`).
    task: NpcTask,
    /// rc183: the location whose interior (no floor on the server) they walked into: they stay
    /// inside, unembodied, until the schedule sends them elsewhere ([`stay_inside`]).
    inside: Option<usize>,
    /// rc183: real second their body last dissolved (re-embodied soon after = churn, `/npcs audit`).
    left_at: f32,
}

impl NpcState {
    fn virtual_feet(&self, now: f32) -> Vec3 {
        let d = self.from.distance(self.to);
        if d < 0.01 {
            return self.to;
        }
        let speed = tuning::VIRTUAL_SPEED.get().max(d / tuning::VIRTUAL_MAX_SECS.get());
        self.from.lerp(self.to, ((now - self.depart) * speed / d).clamp(0.0, 1.0))
    }
}

/// One `SeatFillerSchedule` row (or a ghost spawner): `count` anonymous characters at a place.
struct CrowdRow {
    key: String,
    subtype: String,
    loc: Option<usize>,
    center: Vec3,
    radius: f32,
    start: u16,
    end: u16,
    kind: NpcKind,
    female: Option<bool>,
    house: Option<House>,
    count: u16,
    fill_m: f32,
    activity: String,
    /// Drifts about its place (ghosts) instead of holding a spot.
    wander: bool,
    /// Its place is open to the sky ([`outdoor`]): thinned in the rain. Hogsmeade interiors
    /// (`indoor_village`) take some of the street's people in instead.
    exposed: bool,
    indoor_village: bool,
}

impl CrowdRow {
    /// Members wanted now: HL's count, thinned outdoors / swelled in Hogsmeade's shops and pubs in
    /// the rain (`npc.rain_shelter`, `npc.rain_thin`; `OPENHL_NPC_RAIN=0` = HL's count always).
    fn wanted(&self, rain: f32) -> u16 {
        // Economy Stage G (`crate::worldloop`): on Market Day the Plaza's rows swell
        // (`worldloop.market_crowd_mul`; `OPENHL_MARKET_CROWD=0`: HL's count).
        let count = crate::worldloop::crowd_count(&self.key, self.count);
        if self.wander || !rain_reactions() || rain < tuning::RAIN_SHELTER.get() {
            return count;
        }
        let share = rain.clamp(0.0, 1.0) * tuning::RAIN_THIN.get();
        if self.exposed {
            (count as f32 * (1.0 - share)).ceil() as u16
        } else if self.indoor_village {
            (count as f32 * (1.0 + share * 0.5)).round().min(40.0) as u16
        } else {
            count
        }
    }
}

struct CrowdBody {
    entity: Entity,
    place: Option<(usize, u32)>,
    home: Vec3,
    pos: Vec3,
    target: Vec3,
    next_pick: f32,
    wander: bool,
    /// Strolls between its place's stations ([`stroll_pick`]); `walk` is the leg under way.
    stroller: bool,
    walk: Option<CrowdWalk>,
    /// Cleared away from a spell, going back later ([`spell_clear`]).
    react: Option<CrowdReact>,
}

/// A strolling crowd member's walk to its next station: straight, over checked ground.
struct CrowdWalk {
    /// Feet at the new station's slot, the way it faces there, and its task.
    to: Vec3,
    yaw: f32,
    task: NpcTask,
    /// Walk speed factor (1 = `npc.crowd_stroll_speed`; clearing away from a spell: faster).
    hurry: f32,
    /// rc94: waypoints (feet) to pass first, in order: a path found by the room grid search
    /// (`nav::Search`) where the straight line is refused (the Grand Staircase: up a flight to another
    /// landing). Empty: straight to `to`.
    via: Vec<Vec3>,
    /// When it sets off (real seconds): a companion leaves a moment after its stroller, and nobody
    /// sets off within [`SET_OFF_GAP_SECS`] of a neighbour doing so (`stroll_crowd`).
    start: f32,
}

/// Two crowd members within [`SET_OFF_NEAR_M`] never set off within this many seconds of each other
/// (side by side, in step, they'd leave as one body).
const SET_OFF_GAP_SECS: f32 = 1.0;
const SET_OFF_NEAR_M: f32 = 1.2;

/// A crowd walker held in its last metre by someone in the way ([`nav::arrival_blocked`]) gives
/// its spot up after this many seconds and picks another soon after.
const ARRIVE_WAIT_SECS: f32 = 3.0;

/// Does a walker (feet, set-off time) within [`SET_OFF_NEAR_M`] of `from` set off within
/// [`SET_OFF_GAP_SECS`] of `now` (just left, or about to)?
fn setting_off_near(from: Vec3, now: f32, walkers: impl Iterator<Item = (Vec3, f32)>) -> bool {
    walkers.into_iter().any(|(p, start)| (start - now).abs() < SET_OFF_GAP_SECS && p.with_y(0.0).distance(from.with_y(0.0)) < SET_OFF_NEAR_M && (p.y - from.y).abs() < 1.0)
}

/// rc94: a strolling crowd member's path search under way (`stroll_crowd`): the station it claimed
/// and the walk it will take once the search finds the way.
struct StrollSearch {
    search: nav::Search,
    walk: CrowdWalk,
    place: (usize, u32),
}

/// A crowd member stepped away from a spell ([`spell_clear`]): when to go back, and to what.
struct CrowdReact {
    until: f32,
    back: Vec3,
    yaw: f32,
    task: NpcTask,
    /// Round 2: the step back still to take (held under the reaction clip until `step_at`).
    step: Option<CrowdWalk>,
    step_at: f32,
}

/// On a crowd body: its row and member index.
#[derive(Component)]
pub struct CrowdMember {
    row: usize,
    i: u16,
}

#[derive(Default, Debug)]
struct PopStats {
    embodied: u32,
    disembodied: u32,
    paths: u32,
    paths_complete: u32,
    path_ms: f32,
    path_ms_max: f32,
    arrivals: u32,
    warps: u32,
    retargets: u32,
    /// Walked to an interior location's doorway and went inside (interior not loaded).
    went_inside: u32,
    /// Embodied at a doorway, coming out of an interior.
    from_doors: u32,
    stations_taken: u32,
    crowd_spawned: u32,
    /// Crowd strolls: legs started / no free station in range / path refused (`stroll_crowd`).
    stroll_walks: u32,
    stroll_no_station: u32,
    stroll_refused: u32,
    /// ... of which taken with a companion walking alongside (`npc.crowd_pair_share`).
    stroll_pairs: u32,
    crowd_removed: u32,
    /// rc183: bodies embodied within [`CHURN_SECS`] of their last dissolve (the same character
    /// vanishing and reappearing: `/npcs audit`).
    churn: u32,
    /// rc183: door exits held back so a doorway lets people out one at a time ([`door_trickle`]).
    door_waits: u32,
    /// Closest two walking NPCs have come (feet, flat m; `None` before any two walked) and the
    /// pair-seconds spent under [`CLOSE_WALKERS_M`] ([`walker_spacing`], `/npcs audit`).
    closest_walkers: Option<f32>,
    close_walker_secs: f32,
}

/// Two walking NPCs nearer than this (m, feet) count as walking into each other (`/npcs audit`).
const CLOSE_WALKERS_M: f32 = 0.6;

/// rc183: a body back within this many seconds of dissolving counts as churn.
const CHURN_SECS: f32 = 15.0;

#[derive(Resource)]
pub struct Population {
    locs: Vec<Loc>,
    npcs: Vec<NpcDef>,
    state: Vec<NpcState>,
    free_spots: Vec<usize>,
    max_bodies: usize,
    stats: PopStats,
    last_resolved: Option<(u8, u16)>,
    /// Interior locations (no floor in the world export): the reachable point
    /// closest to them, found by the searches that walked there.
    doors: HashMap<usize, Vec3>,
    /// Real second (`Time<Real>`) of the last `embody` pass, for [`Population::counter_points`].
    clock: f32,
    /// Locations any `Class` `ActivityDefinition` targets (M4a seats, `crate::seats`):
    /// the only ones worth scanning a region's furniture against.
    classroom_locs: Vec<usize>,
    crowd_rows: Vec<CrowdRow>,
    crowd: HashMap<(usize, u16), CrowdBody>,
    max_crowd: usize,
    /// Ghost spawner markers already turned into crowd rows.
    spawners_seen: usize,
    ghost_looks: GhostLooks,
    /// Characters a world-event vignette is using (character id -> real-time second the hold ends): not embodied
    /// (an existing body dissolves back to its virtual walk) until then. See [`Population::hold_for_event`].
    held: HashMap<String, f32>,
    /// Where students spend free time (HL's student seat-filler places; [`Population::free_spot`]).
    student_spots: Vec<FreeSpot>,
    /// The server weather's rain now (0-1, `crate::weather::WeatherDirector`), for the rain reactions.
    rain: f32,
    /// rc183: interior location → (real second of its last door exit, exits so far) ([`door_trickle`]).
    door_exits: HashMap<usize, (f32, u32)>,
}

/// A clique's evening in the common room: arriving 19:40-20:15 and off to bed up to
/// `npc.bed_stagger_mins` before `npc.bedtime` (by clique key).
fn evening(key: u64) -> (u16, u16) {
    let (start, _) = bed_wake(key);
    (add_min(1940, (mix(key, 41) % 36) as u16), start)
}

/// (bedtime, wake) of a student (clique key): staggered over `npc.bed_stagger_mins` before
/// `npc.bedtime` and after `npc.wake`.
fn bed_wake(key: u64) -> (u16, u16) {
    let spread = tuning::BED_STAGGER_MINS.get() as u64 + 1;
    (sub_min(tuning::BEDTIME.get(), (mix(key, 43) % spread) as u16), add_min(tuning::WAKE.get(), (mix(key, 47) % spread) as u16))
}

/// Mixes two 64-bit keys (a clique key and a salt) into a well-spread hash.
fn mix(a: u64, b: u64) -> u64 {
    let mut x = a ^ b.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

fn hash(s: &str, salt: u64) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325 ^ salt, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3))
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
fn display_name(id: &str) -> String {
    let mut out = String::new();
    for (i, c) in id.chars().enumerate() {
        if i > 0 && c.is_uppercase() && !out.ends_with(' ') {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

fn house_of(s: Option<&str>) -> Option<House> {
    match s? {
        "Gryffindor" => Some(House::Gryffindor),
        "Hufflepuff" => Some(House::Hufflepuff),
        "Ravenclaw" => Some(House::Ravenclaw),
        "Slytherin" => Some(House::Slytherin),
        _ => None,
    }
}

/// A plausible, stable look per character (the client clamps ids to its catalog). Townsfolk
/// get a hashed outfit instead of the school uniform. The variety is deliberately capped (3
/// heads, 3 skin tones, 5 hairstyles per gender): every distinct head / skin / hair set is
/// another set of full-resolution character textures on every client, and a hall of NPCs
/// drawing from the whole catalog measured ≈1.3 GB of VRAM (docs/design/npc-schedules.md).
pub(crate) fn appearance_for(id: &str, female: bool, house: House, kind: NpcKind) -> Appearance {
    let h = hash(id, 7);
    let pick = |shift: u32, n: u64| 1 + ((h >> shift) % n) as u8;
    let (heads, skins, hairs) = (3, 3, 5);
    let mut gear = [0u16; 6];
    if matches!(kind, NpcKind::Townsperson | NpcKind::Staff | NpcKind::Vendor) {
        gear[5] = 1 + ((h >> 44) % 30) as u16;
    }
    Appearance {
        gender: if female { Gender::Female } else { Gender::Male },
        head: pick(0, heads),
        skin: pick(8, skins),
        eye_color: pick(16, 5),
        brow_shape: pick(20, 3),
        brow_color: pick(24, 4),
        hair_style: pick(28, hairs),
        hair_color: pick(36, 6),
        pronoun: if female { Pronoun::SheHer } else { Pronoun::HeHim },
        voice: if female { VoiceGender::Female } else { VoiceGender::Male },
        house,
        gear,
        ..default()
    }
}

/// rc183: what makes two NPCs read as the same person at a glance: HL's own look (a named
/// character's definition), else the modular face and hair (gender, head, hair style); skin tone,
/// eyes and hair colour alone don't tell twins apart across a room.
fn look_key(look: Option<&str>, a: &Appearance) -> u64 {
    match look {
        Some(l) => hash(l, 77),
        None => (1 << 63) | ((a.gender == Gender::Female) as u64) | (a.head as u64) << 8 | (a.hair_style as u64) << 16,
    }
}

/// HL's own one-off ghost meshes (`/Game/RiggedObjects/Characters/Human/OneOff/Ghost_*`) by
/// character id; generic ghosts get one of HL's `*_Ghost_Master` combined costumes.
fn ghost_look(id: &str, female: bool) -> String {
    let named = match id {
        "NearlyHeadlessNick" => Some("SK_Ghost_NearlyHeadlessNick_Master"),
        "FatFriar" => Some("SK_Ghost_FatFriar_Master"),
        "GreyLady" => Some("SK_Ghost_AF_GreyLady_Master"),
        "BloodyBaron" => Some("SK_Ghost_BloodyBaron_Master"),
        "Peeves" => Some("SK_Ghost_Peeves_Master"),
        "RichardJackdaw" | "RichardJackdawHead" => Some("SK_Ghost_RichardJackdaw_Master"),
        "DumfreyWestland" => Some("SK_AM_Ghost_SirDumfreyWestland_Master"),
        "SirNestorAmset" => Some("SK_AM_Ghost_SirNestorAmset_Master"),
        "SirPatrickDelaneyPodmore" => Some("SK_OM_GHO_SirPatrickDelaneyPodmore_Master"),
        _ => None,
    };
    if let Some(n) = named {
        return n.to_owned();
    }
    const M: [&str; 4] = ["SK_HUM_M_CMBH_OldRoyal_Ghost_Master", "SK_HUM_M_CMBH_TownWarlockNoJacket_Ghost_Master", "SK_HUM_M_CMB_Gangster_Ghost_Master", "SK_HUM_M_CMBH_Intro01_Ghost_Master"];
    const F: [&str; 4] = ["SK_HUM_F_CMBH_BallGown_Ghost_Master", "SK_HUM_F_CMBH_Botanist_Ghost_Master", "SK_HUM_F_CMBH_NobleDress_Ghost_Master", "SK_HUM_F_CMB_StreetWitch_Ghost_Master"];
    let set = if female { &F } else { &M };
    set[(hash(id, 3) % 4) as usize].to_owned()
}

/// Station classes a schedule character never uses (beds, guards and patrols, mission-only
/// and creature stations, house-elf chores).
fn usable_station(cls: &str) -> bool {
    let c = cls.to_ascii_lowercase();
    // rc183: HL's bare `BP_Station_C` markers are station *sites* (`Area_HOG_Class_Astronomy`,
    // `Area_M_ZZD`, `HOG_CMP_Sebastian`: 504 in the first 212 regions, every one an area, mission or
    // scene anchor), not places to stand: their people stood in the middle of rooms and corridors
    // under the planter loop, two on one point where sites coincide (`OPENHL_NPC_HL_STATIONS=0`: used).
    if c == "bp_station_c" && crate::seats::hl_station_actions() {
        return false;
    }
    !["bed", "patrol", "guard", "custom", "mission", "apparate", "gob", "troll", "dw_", "deathminion", "elf", "kid", "owl", "player"].iter().any(|k| c.contains(k))
}

impl Population {
    pub fn load(db: &Path, origin: [f32; 3], max_bodies: usize, max_crowd: usize) -> Result<Self, String> {
        Self::load_roster(db, origin, max_bodies, max_crowd, hl_roster())
    }

    /// [`Self::load`] with [`hl_roster`]'s rule given (the plugin parity test compares the
    /// `openhl-schedules` port, which predates it, against the old rule).
    pub(crate) fn load_roster(db: &Path, origin: [f32; 3], max_bodies: usize, max_crowd: usize, roster: bool) -> Result<Self, String> {
        let c = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| format!("{}: {e}", db.display()))?;
        let err = |e: rusqlite::Error| e.to_string();
        let ue = |x: f32, y: f32, z: f32| Vec3::new(x - origin[0], z - origin[2], y - origin[1]) * 0.01;
        // Locations (UE cm → our metres).
        let mut locs = vec![];
        let mut loc_ix: HashMap<String, usize> = HashMap::new();
        {
            let mut st = c
                .prepare("SELECT LocationID, XPos, YPos, ZPos, ZRot, VolumeExtentX, VolumeExtentY, VolumeOriginX, VolumeOriginY, VolumeOriginZ, VolumeExtentZ, VolumeRotZ FROM Locations")
                .map_err(err)?;
            let mut rows = st.query([]).map_err(err)?;
            while let Some(r) = rows.next().map_err(err)? {
                let Some(id) = get_s(r.get_ref(0).map_err(err)?) else { continue };
                let f = |i: usize| r.get_ref(i).ok().and_then(get_f).unwrap_or(0.0) as f32;
                let feet = ue(f(1), f(2), f(3));
                let th = f(4).to_radians();
                let yaw = f32::atan2(-th.cos(), -th.sin());
                let radius = (f(5).min(f(6)) * 0.01 * 0.6).clamp(0.8, 6.0);
                let vol = (f(5) > 1.0 && f(6) > 1.0).then(|| Vol {
                    center: ue(f(7), f(8), f(9)),
                    half: Vec2::new(f(5), f(6)) * 0.01,
                    half_y: (f(10) * 0.01).max(1.0),
                    rot: f(11).to_radians(),
                });
                loc_ix.insert(id.clone(), locs.len());
                locs.push(Loc { id, feet, yaw, radius, vol, siblings: vec![] });
            }
        }
        // Siblings: locations sharing one volume (house tables of the Great Hall).
        {
            let mut by_vol: HashMap<(i32, i32, i32, i32, i32), Vec<usize>> = HashMap::new();
            for (i, l) in locs.iter().enumerate() {
                if let Some(v) = l.vol {
                    let q = |x: f32| (x * 4.0).round() as i32;
                    by_vol.entry((q(v.center.x), q(v.center.y), q(v.center.z), q(v.half.x), q(v.half.y))).or_default().push(i);
                }
            }
            for group in by_vol.values().filter(|g| g.len() > 1) {
                for &i in group {
                    locs[i].siblings = group.iter().copied().filter(|&j| j != i).collect();
                }
            }
        }
        // Activities.
        struct ActDef {
            kind: String,
            start: u16,
            end: u16,
            loc: Option<String>,
            days: u8,
        }
        let mut acts: HashMap<String, ActDef> = HashMap::new();
        {
            let mut st = c
                .prepare("SELECT ActivityID, ActivityTypeID, StartTime, EndTime, LocationID, Sunday, Monday, Tuesday, Wednesday, Thursday, Friday, Saturday FROM ActivityDefinition")
                .map_err(err)?;
            let mut rows = st.query([]).map_err(err)?;
            while let Some(r) = rows.next().map_err(err)? {
                let g = |i: usize| r.get_ref(i).ok();
                let Some(id) = g(0).and_then(get_s) else { continue };
                let mut days = 0u8;
                for d in 0..7 {
                    if g(5 + d).and_then(get_f).unwrap_or(0.0) != 0.0 {
                        days |= 1 << d;
                    }
                }
                acts.insert(
                    id,
                    ActDef {
                        kind: g(1).and_then(get_s).unwrap_or_default(),
                        start: g(2).and_then(get_f).unwrap_or(0.0) as u16,
                        end: g(3).and_then(get_f).unwrap_or(2400.0) as u16,
                        loc: g(4).and_then(get_s),
                        days: if days == 0 { 0x7f } else { days },
                    },
                );
            }
        }
        // Characters, with their HL identity.
        let mut npcs: Vec<(u8, House, NpcDef)> = vec![];
        let mut npc_ix: HashMap<String, usize> = HashMap::new();
        {
            let mut st = c
                .prepare(
                    "SELECT c.CharacterID, c.DEV_DisplayName, c.HouseID, c.Year, a.GenderID, r.SubtypeID FROM CharacterDefinition c \
                     LEFT JOIN ActorDefinition a ON a.RegistryID = c.CharacterID LEFT JOIN Registry r ON r.RegistryID = c.CharacterID",
                )
                .map_err(err)?;
            let mut rows = st.query([]).map_err(err)?;
            while let Some(r) = rows.next().map_err(err)? {
                let g = |i: usize| r.get_ref(i).ok();
                let Some(id) = g(0).and_then(get_s) else { continue };
                let year = g(3).and_then(get_f).unwrap_or(0.0) as u8;
                let house = house_of(g(2).and_then(get_s).as_deref());
                let female = g(4).and_then(get_s).as_deref() == Some("F");
                let subtype = g(5).and_then(get_s).unwrap_or_default();
                if lives_in_painting(&subtype) {
                    continue;
                }
                let student = if roster { is_hl_student(year, &subtype) } else { is_student(year, &subtype) };
                let kind = if student { NpcKind::Student } else { NpcKind::from_subtype(&subtype) };
                let house = house.unwrap_or(House::ALL[(hash(&id, 11) % 4) as usize]);
                let name = g(1).and_then(get_s).unwrap_or_else(|| display_name(&id));
                let look = (kind == NpcKind::Ghost || id == "Peeves").then(|| ghost_look(&id, female));
                npc_ix.insert(id.clone(), npcs.len());
                npcs.push((
                    year,
                    house,
                    NpcDef {
                        appearance: appearance_for(&id, female, house, kind),
                        name,
                        student,
                        kind: if id == "Peeves" { NpcKind::Ghost } else { kind },
                        look,
                        id,
                        entries: vec![],
                        friends: 0,
                        year: if student { year } else { 0 },
                        own_day: false,
                    },
                ));
            }
        }
        // School life hook (curfew watchers, docs/design/progression.md §1A.3): HL has one generic
        // prefect per house and gender; the night patrols need more bodies, so each gets
        // `school::data::PREFECT_EXTRA` fellow prefects (`<id>#2`...), each with their own look
        // and timetable (the school's watcher list adds the same ids).
        let mut extra = vec![];
        for (year, house, d) in npcs.iter().filter(|(_, _, d)| crate::school::data::is_generic_prefect(&d.id)) {
            for id in crate::school::data::prefect_clones(&d.id) {
                let female = d.id.ends_with("Girl");
                extra.push((
                    *year,
                    *house,
                    NpcDef { appearance: appearance_for(&id, female, *house, d.kind), name: d.name.clone(), student: d.student, kind: d.kind, look: None, id, entries: vec![], friends: 0, year: d.year, own_day: false },
                ));
            }
        }
        for e in extra {
            npc_ix.insert(e.2.id.clone(), npcs.len());
            npcs.push(e);
        }
        // Schedule rows: "Main" for everyone; ghosts also follow their house round (`M_ATL_01_*`).
        {
            let mut st = c
                .prepare("SELECT CharacterID, ActivityID, Priority, OverrideLocationID, OverrideStartTime, OverrideEndTime, ScheduleKeys FROM Schedule_Overland")
                .map_err(err)?;
            let mut rows = st.query([]).map_err(err)?;
            while let Some(r) = rows.next().map_err(err)? {
                let g = |i: usize| r.get_ref(i).ok();
                let (Some(ch), Some(aid)) = (g(0).and_then(get_s), g(1).and_then(get_s)) else { continue };
                let (Some(&n), Some(a)) = (npc_ix.get(&ch), acts.get(&aid)) else { continue };
                let keys = g(6).and_then(get_s).unwrap_or_default();
                let ghost = npcs[n].2.kind == NpcKind::Ghost;
                let wanted = keys.split(',').map(str::trim).any(|k| k == "Main" || (ghost && k.starts_with("M_ATL_01")));
                if !wanted {
                    continue;
                }
                let (os, oe) = (g(4).and_then(get_f).map(|x| x as i32), g(5).and_then(get_f).map(|x| x as i32));
                let act = Act::from_type(&a.kind);
                let (start, end) = match (os, oe) {
                    // 2400-2400 rows are hooks (GoToBed): the activity's own hours, at the override location.
                    (Some(2400), Some(2400)) if act == Act::Sleep => (a.start, a.end),
                    (Some(2400), Some(2400)) => continue,
                    (Some(0), Some(2400)) | (None, None) => (a.start, a.end),
                    (Some(s), Some(e)) if s >= 0 && e >= 0 => (s as u16, e as u16),
                    _ => (a.start, a.end),
                };
                let loc_id = g(3).and_then(get_s).or_else(|| a.loc.clone());
                let loc = loc_id.as_ref().and_then(|l| loc_ix.get(l)).copied();
                let Some(loc) = loc.or(if act == Act::Sleep { Some(0) } else { None }) else { continue };
                npcs[n].2.entries.push(Entry {
                    start,
                    end: if end == 0 { 2400 } else { end },
                    days: a.days,
                    priority: g(2).and_then(get_f).unwrap_or(0.0) as i32,
                    loc,
                    activity: aid,
                    act,
                });
            }
        }
        // rc183 (`hl_roster`): students with an HL day of their own keep it.
        if roster {
            for (_, _, d) in npcs.iter_mut().filter(|(_, _, d)| d.student) {
                d.own_day = d.entries.iter().any(|e| e.act != Act::Sleep);
            }
        }
        // Classes by year: one class per time slot (a year splits between concurrent ones).
        let mut classes: Vec<(u8, &String, &ActDef)> = acts
            .iter()
            .filter(|(_, a)| a.kind == "Class")
            .filter_map(|(id, a)| {
                let y = id.rsplit_once("Year").and_then(|(_, y)| y.parse::<u8>().ok())?;
                Some((y, id, a))
            })
            .collect();
        classes.sort_by(|a, b| a.1.cmp(b.1));
        // M4a seats: the locations worth scanning a region's furniture against.
        let mut classroom_locs: Vec<usize> = classes.iter().filter_map(|(_, _, a)| a.loc.as_ref().and_then(|l| loc_ix.get(l)).copied()).collect();
        classroom_locs.sort_unstable();
        classroom_locs.dedup();
        // Clubs and excursions in the castle (weekday-masked, HL's `Club` / `Excursion` rows).
        let mut clubs: Vec<(&String, &ActDef, usize)> = acts
            .iter()
            .filter(|(_, a)| (a.kind == "Club" || a.kind == "Excursion") && a.days != 0x7f && a.start >= 600)
            .filter_map(|(id, a)| Some((id, a, *loc_ix.get(a.loc.as_ref()?)?)))
            .collect();
        clubs.sort_by(|a, b| a.0.cmp(b.0));
        let house_loc = |prefix: &str, house: House| loc_ix.get(&format!("{prefix}{}", house.key_name())).copied();
        // School life hook (canon curriculum, docs/design/progression.md §2.2): students sit the
        // canon subjects of their Year in HL's own slots and rooms, the same timetable the school
        // runs for players (`school::data::canon_rows`); an elective slot picks one per student.
        let canon = crate::school::data::canon_rows(&classes.iter().filter_map(|(_, id, a)| Some(((*id).clone(), a.start, a.end, a.days, a.loc.clone()?))).collect::<Vec<_>>());
        let mut per_year: HashMap<(u8, u8), usize> = HashMap::new();
        for (year, house, _) in npcs.iter().filter(|(_, _, d)| d.student && !d.own_day) {
            *per_year.entry((*year, *house as u8)).or_default() += 1;
        }
        for (year, house, def) in npcs.iter_mut() {
            if !def.student || def.own_day {
                continue;
            }
            // Friend cliques of about three (docs/design/polish-ledger.md area 6, walking in groups).
            let n = per_year.get(&(*year, *house as u8)).copied().unwrap_or(1);
            let clique = hash(&def.id, 123) % (n / 3).max(1) as u64;
            def.friends = hash(&format!("{}-{year}-{clique}", house.key_name()), 55) | 1;
            let fg = def.friends;
            let mut slots: HashMap<(u16, u16), Vec<&crate::school::data::CanonClass>> = HashMap::new();
            for c in canon.iter().filter(|c| c.year == *year) {
                slots.entry((c.start, c.end)).or_default().push(c);
            }
            for ((start, end), opts) in slots {
                let c = opts[(mix(fg, start as u64) % opts.len() as u64) as usize];
                let Some(&loc) = loc_ix.get(&c.location) else { continue };
                def.entries.push(Entry { start, end, days: c.days, priority: 100, loc, activity: c.activity.clone(), act: Act::Class });
            }
            let h = mix(fg, 99);
            // Meals at the house table: breakfast 07:20-09:55, dinner 17:00-19:35 (HL's windows),
            // each student for ~45 minutes of it.
            if let Some(table) = house_loc("HOG_GreatHall_", *house) {
                let b = add_min(720, (h % 90) as u16);
                def.entries.push(Entry { start: b, end: add_min(b, 45), days: 0x7f, priority: 60, loc: table, activity: "Breakfast".into(), act: Act::Meal });
                let d = add_min(1700, ((h >> 8) % 105) as u16);
                def.entries.push(Entry { start: d, end: add_min(d, 50), days: 0x7f, priority: 60, loc: table, activity: "Dinner".into(), act: Act::Meal });
            }
            // Evenings in the common room before bed (arriving and leaving over a spread per clique).
            if let Some(cr) = loc_ix.get(&format!("HOG_{}_CommonRoom", house.key_name())).copied() {
                let (start, end) = if hl_freetime() { evening(fg) } else { (2000, tuning::BEDTIME.get()) };
                def.entries.push(Entry { start, end, days: 0x7f, priority: 40, loc: cr, activity: format!("{}_CommonRoom", house.key_name()), act: Act::Free });
            }
            // A share of students at each club / excursion.
            for (id, a, loc) in &clubs {
                if mix(fg, hash(id, 5)).is_multiple_of(5) {
                    def.entries.push(Entry { start: a.start, end: a.end, days: a.days, priority: 70, loc: *loc, activity: (*id).clone(), act: Act::Club });
                }
            }
        }
        // Free-time spots in the castle.
        let mut free_spots: Vec<usize> = acts
            .values()
            .filter(|a| a.kind == "FreeTime" || a.kind == "Mingle")
            .filter_map(|a| a.loc.as_ref().and_then(|l| loc_ix.get(l)).copied())
            .filter(|&l| locs[l].id.starts_with("HOG_"))
            .collect();
        free_spots.sort_unstable();
        free_spots.dedup();
        let npcs: Vec<NpcDef> = npcs.into_iter().map(|(_, _, d)| d).filter(|d| d.student || d.entries.iter().any(|e| e.act != Act::Sleep)).collect();
        let state = npcs
            .iter()
            .map(|_| NpcState {
                doing: Doing::Asleep,
                from: Vec3::ZERO,
                to: Vec3::ZERO,
                depart: 0.0,
                body: None,
                from_loc: None,
                hold_virtual: false,
                seat: None,
                station: None,
                station_tried: false,
                task: NpcTask::Idle,
                inside: None,
                left_at: f32::NEG_INFINITY,
            })
            .collect();
        // Seat-filler crowds (castle + Hogsmeade + the Deathday party).
        let mut crowd_rows = vec![];
        {
            let mut st = c
                .prepare("SELECT ScheduleKey, LocationID, StartTime, EndTime, SubtypeID, GenderID, HouseID, Count, ActivityTypeID, FillDistance FROM SeatFillerSchedule")
                .map_err(err)?;
            let mut rows = st.query([]).map_err(err)?;
            while let Some(r) = rows.next().map_err(err)? {
                let g = |i: usize| r.get_ref(i).ok();
                let (Some(key), Some(loc_id), Some(subtype)) = (g(0).and_then(get_s), g(1).and_then(get_s), g(4).and_then(get_s)) else { continue };
                if !(loc_id.starts_with("HOG_") || loc_id.starts_with("HM_")) || key.ends_with("_INTRO") {
                    continue;
                }
                let kind = NpcKind::from_subtype(&subtype);
                // No rig of ours for these yet (house-elves, goblins, children, prisoners).
                if matches!(kind, NpcKind::HouseElf | NpcKind::Goblin | NpcKind::Child) || subtype.contains("Prisoner") {
                    continue;
                }
                let Some(&loc) = loc_ix.get(&loc_id) else { continue };
                let l = &locs[loc];
                let (center, radius) = l.vol.map_or((l.feet, l.radius.max(3.0)), |v| (v.center.with_y(l.feet.y), v.reach().clamp(2.0, 25.0)));
                let count = g(7).and_then(get_f).unwrap_or(1.0).clamp(0.0, 40.0) as u16;
                if count == 0 {
                    continue;
                }
                crowd_rows.push(CrowdRow {
                    subtype,
                    loc: Some(loc),
                    center,
                    radius,
                    start: g(2).and_then(get_f).unwrap_or(0.0) as u16,
                    end: g(3).and_then(get_f).unwrap_or(2400.0) as u16,
                    kind,
                    female: match g(5).and_then(get_s).as_deref() {
                        Some("F") => Some(true),
                        Some("M") => Some(false),
                        _ => None,
                    },
                    house: house_of(g(6).and_then(get_s).as_deref()),
                    count,
                    fill_m: (g(9).and_then(get_f).unwrap_or(2000.0) as f32 * 0.01).clamp(tuning::FILL_MIN_M.get(), tuning::FILL_MAX_M.get()),
                    activity: g(8).and_then(get_s).unwrap_or_else(|| "FreeTime".into()),
                    wander: kind == NpcKind::Ghost,
                    exposed: outdoor(&loc_id),
                    indoor_village: loc_id.starts_with("HM_") && !outdoor(&loc_id),
                    key,
                });
            }
        }
        // Students' free-time places: HL's own student seat-filler rows (castle; Hogsmeade for
        // weekend visits), at their hours, weighted by HL's head count.
        let student_spots: Vec<FreeSpot> = crowd_rows
            .iter()
            .filter(|r| r.kind == NpcKind::Student && !r.wander)
            .filter_map(|r| {
                let loc = r.loc?;
                let id = &locs[loc].id;
                // `HOG_GreatHall` itself is a mission conversation row (`HER_CONV`), not a place to hang out.
                if id == "HOG_GreatHall" {
                    return None;
                }
                let own = matches!(area_of(id), "CommonRooms" | "GreatHall");
                let house = own.then(|| House::ALL.into_iter().find(|h| id.contains(h.key_name()))).flatten();
                if own && house.is_none() {
                    return None;
                }
                Some(FreeSpot { loc, start: r.start, end: r.end, weight: r.count.max(1) as f32, house, village: id.starts_with("HM_"), outdoor: outdoor(id) })
            })
            .collect();
        Ok(Self {
            locs,
            npcs,
            state,
            free_spots,
            student_spots,
            rain: 0.0,
            max_bodies,
            stats: PopStats::default(),
            last_resolved: None,
            doors: HashMap::new(),
            clock: 0.0,
            classroom_locs,
            crowd_rows,
            crowd: HashMap::new(),
            max_crowd,
            spawners_seen: 0,
            ghost_looks: GhostLooks::default(),
            held: HashMap::new(),
            door_exits: HashMap::new(),
        })
    }

    /// HL's own ghost looks (`/Game/Data/CC/Ghost`): named ghosts get theirs, a crowd / unnamed
    /// ghost one of the generic ones of its gender (stable per id); the mesh-only fallback
    /// stays when the install wasn't readable.
    fn apply_ghost_looks(&mut self, g: GhostLooks) {
        for d in self.npcs.iter_mut().filter(|d| d.kind == NpcKind::Ghost) {
            if let Some(w) = g.named.get(&d.id) {
                d.look = Some(w.clone());
            } else {
                let female = d.appearance.gender == Gender::Female;
                let set = if female { &g.female } else { &g.male };
                if !set.is_empty() {
                    d.look = Some(set[(hash(&d.id, 3) % set.len() as u64) as usize].clone());
                }
            }
        }
        self.ghost_looks = g;
    }

    /// A crowd ghost's look (see [`Self::apply_ghost_looks`]).
    fn crowd_ghost_look(&self, id: &str, female: bool) -> String {
        let set = if female { &self.ghost_looks.female } else { &self.ghost_looks.male };
        if set.is_empty() { ghost_look(id, female) } else { set[(hash(id, 3) % set.len() as u64) as usize].clone() }
    }

    /// A world-event vignette's ghost (`crate::worldevents`, SceneRig `Spawn_ByDBInfo` actors): the NPC data and look of
    /// character `db_id` (`ExtraGhostCharacterF3` = the 3rd generic female ghost, or a named house ghost), as an
    /// anonymous body the population does not schedule. `None` for a character that is not a ghost we can dress.
    pub(crate) fn event_ghost(&self, db_id: &str, female: bool) -> Option<(Npc, Appearance)> {
        let generic = db_id.strip_prefix("ExtraGhostCharacter").and_then(|r| r.get(1..)?.parse::<usize>().ok());
        let named = self.ghost_looks.named.get(db_id).cloned();
        let look = match (&named, generic) {
            (Some(l), _) => l.clone(),
            (None, Some(n)) => {
                let set = if female { &self.ghost_looks.female } else { &self.ghost_looks.male };
                // Generic looks were read in id order F1..F5 / M1..M5 (a failed read shifts them: modulo keeps it valid).
                if set.is_empty() { ghost_look(db_id, female) } else { set[(n.max(1) - 1) % set.len()].clone() }
            }
            (None, None) if db_id.is_empty() => self.crowd_ghost_look("event", female),
            (None, None) => self.npcs.iter().find(|d| d.id == db_id && d.kind == NpcKind::Ghost).and_then(|d| d.look.clone()).unwrap_or_else(|| self.crowd_ghost_look(db_id, female)),
        };
        let id = format!("EV:{db_id}");
        let h = hash(&id, 5);
        let house = House::ALL[(h % 4) as usize];
        Some((Npc { character: id.clone(), activity: "Event".into(), kind: NpcKind::Ghost, task: NpcTask::Idle, look: Some(look) }, appearance_for(&id, female, house, NpcKind::Ghost)))
    }

    /// An anonymous student of `house` for a world-event vignette (the kite flyers): school uniform, stable look.
    pub(crate) fn event_student(&self, house: &str, female: bool) -> Option<(Npc, Appearance)> {
        let house = house_of(Some(house))?;
        let id = format!("EV:student:{house:?}:{female}");
        Some((Npc { character: id.clone(), activity: "Event".into(), kind: NpcKind::Student, task: NpcTask::Idle, look: None }, appearance_for(&id, female, house, NpcKind::Student)))
    }

    /// `/stage` (DEV / filming): the character matching `frag` (exact id, else id or name
    /// fragment, case-insensitive) is moved onto a staged location of its own: `at`, or the
    /// walk-to point (at `at`'s height) with the virtual walk starting from `at`, facing `yaw`
    /// (rad). Returns (npc index, location id) for the [`ScheduleOverrides`] entry.
    pub(crate) fn stage(&mut self, frag: &str, at: Vec3, yaw: f32, walk_to: Option<(f32, f32)>, now: f32) -> Option<(usize, String)> {
        let f = frag.to_ascii_lowercase();
        let n = self
            .npcs
            .iter()
            .position(|d| d.id.eq_ignore_ascii_case(frag))
            .or_else(|| self.npcs.iter().position(|d| d.id.to_ascii_lowercase().contains(&f) || d.name.to_ascii_lowercase().contains(&f)))?;
        let id = format!("{STAGE_PREFIX}{}", self.npcs[n].id);
        let dest = walk_to.map_or(at, |(x, z)| Vec3::new(x, at.y, z));
        let loc = match self.locs.iter().position(|l| l.id == id) {
            Some(i) => i,
            None => {
                self.locs.push(Loc { id: id.clone(), feet: dest, yaw, radius: 0.0, vol: None, siblings: vec![] });
                self.locs.len() - 1
            }
        };
        self.locs[loc].feet = dest;
        self.locs[loc].yaw = yaw;
        let s = &mut self.state[n];
        s.from = at;
        s.to = dest;
        s.depart = now;
        s.hold_virtual = false;
        Some((n, id))
    }

    /// A world-event vignette is using character `id` until real second `until` (`Time<Real>::elapsed_secs`): their
    /// schedule body is not drawn meanwhile, so a named ghost is never in the world twice. Schedule state is untouched
    /// (they keep walking virtually); the hold lapses by itself.
    pub(crate) fn hold_for_event(&mut self, id: &str, until: f32) {
        let e = self.held.entry(id.to_owned()).or_insert(until);
        *e = e.max(until);
    }

    fn is_held(&self, n: usize, now: f32) -> bool {
        !self.held.is_empty() && self.held.get(&self.npcs[n].id).is_some_and(|u| now < *u)
    }

    /// (location index, feet) of every classroom location, for `crate::seats`'s scan.
    pub(crate) fn classroom_points(&self) -> Vec<(usize, Vec3)> {
        self.classroom_locs.iter().map(|&l| (l, self.locs[l].feet)).collect()
    }

    /// Where `n` should be at (day, hhmm).
    fn resolve(&self, n: usize, day: u8, now: u16, ov: Option<&ScheduleOverrides>, pa: Option<&PluginAssignments>) -> Doing {
        let d = &self.npcs[n];
        // School-life hook: a night patrol / investigation.
        if let Some((loc_id, activity)) = ov.and_then(|o| o.0.get(&d.id))
            && let Some(loc) = self.locs.iter().position(|l| l.id == *loc_id)
        {
            return Doing::At { loc, activity: activity.clone(), act: Act::Free };
        }
        // Plugin hook: a scheduling plugin drives everyone (docs/design/plugins.md §18.3).
        if !tuning::NATIVE_SCHEDULER.get() {
            return match pa.and_then(|p| p.0.get(&d.id)) {
                Some(PluginAssignment { location: None, .. }) => Doing::Asleep,
                Some(PluginAssignment { location: Some(loc_id), activity, kind }) => match self.locs.iter().position(|l| l.id == *loc_id) {
                    Some(loc) => Doing::At { loc, activity: activity.clone(), act: kind.as_deref().map_or(Act::Free, Act::from_type) },
                    None => self.state[n].doing.clone(),
                },
                None => self.state[n].doing.clone(),
            };
        }
        if let Some(e) = best_entry(d, day, now) {
            if e.act == Act::Sleep {
                return Doing::Asleep;
            }
            return Doing::At { loc: e.loc, activity: e.activity.clone(), act: e.act };
        }
        // rc183: outside their own HL rows (HL's `WanderAndVanish` before bed) they are gone.
        if d.own_day {
            return Doing::Asleep;
        }
        if d.student && hl_freetime() {
            let key = if d.friends != 0 { d.friends } else { hash(&d.id, 0) };
            let (bed, wake) = bed_wake(key);
            if window(wake, bed, now)
                && let Some(loc) = self.free_spot(n, day, now)
            {
                return Doing::At { loc, activity: "FreeTime".into(), act: Act::Free };
            }
            return Doing::Asleep;
        }
        if d.student && (tuning::WAKE.get()..tuning::BEDTIME.get()).contains(&now) && !self.free_spots.is_empty() {
            // A different spot each game hour.
            let key = if d.friends != 0 { d.friends } else { hash(&d.id, 0) };
            let i = (mix(key, (day as u64) << 8 | (now / 100) as u64) % self.free_spots.len() as u64) as usize;
            return Doing::At { loc: self.free_spots[i], activity: "FreeTime".into(), act: Act::Free };
        }
        Doing::Asleep
    }

    /// Student `n`'s free-time place at (weekday, hhmm): one of HL's student places open now, held
    /// for a block of `npc.free_block_mins` (each clique's blocks offset by its key), picked by
    /// weighted rendezvous hashing (weight = HL's head count there), so a place closing or going
    /// out in the rain only moves the students who were there. Common rooms and house tables only
    /// for their own house; open-air places not while it rains; at weekends a share of Year 3+
    /// cliques spends a block in Hogsmeade.
    fn free_spot(&self, n: usize, day: u8, now: u16) -> Option<usize> {
        let d = &self.npcs[n];
        let key = if d.friends != 0 { d.friends } else { hash(&d.id, 0) };
        let block = tuning::FREE_BLOCK_MINS.get().max(15) as u64;
        let minute = hhmm_min(now) as u64 + mix(key, 71) % block;
        let seed = mix(key, ((day as u64) << 16) | (minute / block));
        let raining = rain_reactions() && self.rain >= tuning::RAIN_SHELTER.get();
        let weekend = day == 0 || day == 6;
        let village = weekend && d.year >= 3 && (1000..1700).contains(&now) && unit64(mix(seed, 5)) < tuning::VILLAGE_SHARE.get() as f64;
        let pick = |village: bool| {
            self.student_spots
                .iter()
                .enumerate()
                .filter(|(_, s)| s.village == village && window(s.start, s.end, now) && s.house.is_none_or(|h| h == d.appearance.house) && !(raining && s.outdoor))
                .map(|(i, s)| (unit64(mix(seed, i as u64 + 1)).ln() / s.weight as f64, s.loc))
                .max_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, loc)| loc)
        };
        if village && let Some(l) = pick(true) {
            return Some(l);
        }
        pick(false)
    }

    /// Where exactly `n` stands at `loc` (spread over the location).
    fn spot(&self, n: usize, loc: usize) -> Vec3 {
        let l = &self.locs[loc];
        let h = hash(&self.npcs[n].id, hash(&l.id, 1));
        let a = (h % 3600) as f32 / 3600.0 * std::f32::consts::TAU;
        let r = ((h >> 16) % 1000) as f32 / 1000.0;
        l.feet + Vec3::new(a.cos(), 0.0, a.sin()) * (r.sqrt() * l.radius)
    }

    /// The built-in scheduler's answer for everyone at (weekday, hhmm): (id, Some((location id,
    /// activity)) or None = asleep). For the plugin parity test (docs/design/plugins.md §18.3).
    #[cfg(test)]
    pub(crate) fn native_answers(&self, day: u8, now: u16) -> Vec<(String, Option<(String, String)>)> {
        (0..self.npcs.len())
            .map(|n| {
                let a = match self.resolve(n, day, now, None, None) {
                    Doing::At { loc, activity, .. } => Some((self.locs[loc].id.clone(), activity)),
                    Doing::Asleep => None,
                };
                (self.npcs[n].id.clone(), a)
            })
            .collect()
    }

    /// Every named character (for the plugin host's snapshot).
    /// rc79 (`sinks`' closed-shop reply): a shopkeeper's name, whether they keep their counter now (HL's
    /// `*_VendorHours` activity) and today's hours there (HHMM, as the schedule resolves them: HL's
    /// `HM_TScrolls_VendorHours` runs 0000-2400 and `GoToBed` 2200-0600 takes the night).
    pub fn shop_hours(&self, id: &str) -> Option<(String, bool, Option<(u16, u16)>)> {
        let n = self.npcs.iter().position(|d| d.id == id)?;
        let d = &self.npcs[n];
        let counter = |a: &str| a.contains("VendorHours");
        let open = matches!(&self.state[n].doing, Doing::At { activity, .. } if counter(activity));
        let day = self.last_resolved.map_or(1, |(day, _)| day);
        let hours = vendor_window((0..144u16).map(|i| add_min(0, i * 10)).map(|t| (t, best_entry(d, day, t).is_some_and(|e| e.act != Act::Sleep && counter(&e.activity)))));
        Some((d.name.clone(), open, hours))
    }

    /// rc123 (`inventory`'s shop refusals): `Some(opening HHMM if known)` while this shopkeeper is asleep (no
    /// body, so the reach check fails at the counter); `None` when awake or unknown. The counter is any HL
    /// `*Vendor*` activity (Pippin's is `HM_PippensPotionsVendor`, not `*_VendorHours`).
    pub fn closed_until(&self, id: &str) -> Option<Option<u16>> {
        let n = self.npcs.iter().position(|d| d.id == id)?;
        if !matches!(self.state[n].doing, Doing::Asleep) {
            return None;
        }
        let day = self.last_resolved.map_or(1, |(day, _)| day);
        let counter = |t| best_entry(&self.npcs[n], day, t).is_some_and(|e| e.act != Act::Sleep && e.activity.contains("Vendor"));
        Some(vendor_window((0..144u16).map(|i| add_min(0, i * 10)).map(|t| (t, counter(t)))).map(|(open, _)| open))
    }

    /// rc125 (`inventory::shop_in_reach`): a shopkeeper at work (any HL `*Vendor*` activity) with no body, arrived
    /// at her spot: her kind and where a customer trades with her (`Position` space): the spot, the location's own
    /// point (where the client's shop prompt shows, `client::hlui::vendor::ShopCounter`) and, when known, its
    /// doorway. HL's shop interiors have no floor in the world export (Penny's `HM_AvatarShop_PennyVendor`):
    /// she walks in and her body dissolves, but her shop stays open.
    pub fn counter_points(&self, id: &str) -> Option<(NpcKind, Vec<Vec3>)> {
        let n = self.npcs.iter().position(|d| d.id == id)?;
        let s = &self.state[n];
        let Doing::At { loc, activity, .. } = &s.doing else { return None };
        if s.body.is_some() || !activity.contains("Vendor") || self.is_held(n, self.clock) || s.virtual_feet(self.clock).distance(s.to) > 0.3 {
            return None;
        }
        let up = Vec3::Y * FLOAT_HEIGHT;
        Some((self.npcs[n].kind, [s.to, self.locs[*loc].feet].into_iter().chain(self.doors.get(loc).copied()).map(|p| p + up).collect()))
    }

    pub fn summaries(&self) -> Vec<NpcSummary> {
        self.npcs
            .iter()
            .zip(&self.state)
            .map(|(d, s)| NpcSummary {
                id: d.id.clone(),
                name: d.name.clone(),
                kind: d.kind,
                student: d.student,
                embodied: s.body.is_some(),
                activity: match &s.doing {
                    Doing::At { activity, .. } => activity.clone(),
                    Doing::Asleep => "Asleep".into(),
                },
                location: match &s.doing {
                    Doing::At { loc, .. } => Some(self.locs[*loc].id.clone()),
                    Doing::Asleep => None,
                },
            })
            .collect()
    }

    fn activity(&self, n: usize) -> String {
        match &self.state[n].doing {
            Doing::At { activity, .. } => activity.clone(),
            Doing::Asleep => "Asleep".into(),
        }
    }

    /// Usable stations of `loc` (inside its volume, nearer its point than its siblings').
    fn stations_of(&self, loc: usize, st: &Stations) -> Vec<usize> {
        let l = &self.locs[loc];
        let Some(v) = l.vol else { return st.near(l.feet, l.radius + 1.0, 3.0, "station").into_iter().filter(|&i| usable_station(&st.all[i].class)).collect() };
        st.near(v.center, v.reach() + 1.0, v.half_y + 2.5, "station")
            .into_iter()
            .filter(|&i| {
                let s = &st.all[i];
                if !usable_station(&s.class) || !v.contains(s.pos, 0.5) {
                    return false;
                }
                let d = |j: usize| self.locs[j].feet.with_y(0.0).distance(s.pos.with_y(0.0));
                let mine = d(loc);
                l.siblings.iter().all(|&j| d(j) >= mine)
            })
            .collect()
    }
}

/// Where a location is, coarsely, for the census ([`Population::census`]) and the free-time rules:
/// HL's location ids name their place (`HOG_GreatHall_Gryffindor`, `HOG_Class_Charms`, `HM_ThePlaza`).
pub(crate) fn area_of(id: &str) -> &'static str {
    let l = id.to_ascii_lowercase();
    let has = |k: &[&str]| k.iter().any(|k| l.contains(k));
    if l.starts_with("hm_") {
        "Hogsmeade"
    } else if !l.starts_with("hog_") {
        "Elsewhere"
    } else if has(&["greathall"]) {
        "GreatHall"
    } else if has(&["commonroom", "dormlobby", "slytherin_cmn", "hufflepuffbasement", "gryffindortower", "slytherindungeonentry"]) {
        "CommonRooms"
    } else if has(&["office", "bedroom", "livingquarters", "portrait", "kitchens", "deathday", "undercroft"]) {
        "Private"
    } else if has(&["library", "academics"]) {
        "Library"
    } else if has(&["class", "potionshallway", "greenhouses"]) {
        "Classrooms"
    } else if has(&["courtyard", "quad", "garden", "grounds", "bridge", "pitch", "athletes", "ponddock", "boathouse", "owlery", "belltowers", "astronomytower", "clocktower"]) {
        "Outdoors"
    } else {
        "Halls"
    }
}

/// One moment of the population ([`Population::census`]).
#[derive(Default, Debug)]
pub(crate) struct Census {
    /// Area -> (students, other named characters, crowd seat fillers HL has active there).
    pub areas: std::collections::BTreeMap<&'static str, (u32, u32, u32)>,
    /// Named characters asleep / in class / at a meal / at a club / free.
    pub asleep: u32,
    pub class: u32,
    pub meal: u32,
    pub club: u32,
    pub free: u32,
    /// Students somewhere HL never sends a student for free time: a professor's office or
    /// bedroom, a portrait, the kitchens, another house's common room, a hamlet.
    pub misplaced: u32,
    /// Distinct places named students are spread over.
    pub student_places: u32,
    /// Named students in all; of them up and about; in free time at an open-air place.
    pub students: u32,
    pub students_up: u32,
    pub free_outdoors: u32,
}

impl Census {
    pub fn line(&self) -> String {
        let areas: Vec<String> = self.areas.iter().map(|(a, (s, o, c))| format!("{a} {s}/{o}/{c}")).collect();
        format!(
            "up {} (class {}, meal {}, club {}, free {}), asleep {}, misplaced {}, student places {} | {}",
            self.class + self.meal + self.club + self.free,
            self.class,
            self.meal,
            self.club,
            self.free,
            self.asleep,
            self.misplaced,
            self.student_places,
            areas.join(", ")
        )
    }
}

impl Population {
    /// Who is where at (weekday, hhmm) by the schedule alone (bodies or not), and HL's seat-filler
    /// counts for the hour: the census the headless tests and `/npcs census` print.
    pub(crate) fn census(&self, day: u8, now: u16) -> Census {
        let mut c = Census::default();
        let mut places = std::collections::HashSet::new();
        for n in 0..self.npcs.len() {
            let d = &self.npcs[n];
            match self.resolve(n, day, now, None, None) {
                Doing::Asleep => c.asleep += 1,
                Doing::At { loc, act, .. } => {
                    match act {
                        Act::Class => c.class += 1,
                        Act::Meal => c.meal += 1,
                        Act::Club => c.club += 1,
                        _ => c.free += 1,
                    }
                    let id = &self.locs[loc].id;
                    let area = area_of(id);
                    let e = c.areas.entry(area).or_default();
                    // rc183: students on their own HL day count with the other named characters (HL puts them there).
                    if d.student && !d.own_day {
                        e.0 += 1;
                        c.students_up += 1;
                        places.insert(loc);
                        // Only the synthesized free time counts: HL's own rows for a named student
                        // (Anne Sallow at home in Feldcroft) are where HL puts them.
                        let pooled = !d.entries.iter().any(|e| e.loc == loc);
                        let other_house = id.contains("CommonRoom") && !id.contains(d.appearance.house.key_name());
                        if pooled && (area == "Private" || area == "Elsewhere" || other_house) {
                            c.misplaced += 1;
                        }
                        if pooled && outdoor(id) {
                            c.free_outdoors += 1;
                        }
                    } else {
                        e.1 += 1;
                    }
                }
            }
        }
        c.student_places = places.len() as u32;
        c.students = self.npcs.iter().filter(|d| d.student && !d.own_day).count() as u32;
        for r in &self.crowd_rows {
            if window(r.start, r.end, now) {
                let area = r.loc.map_or("Halls", |l| area_of(&self.locs[l].id));
                c.areas.entry(area).or_default().2 += r.count as u32;
            }
        }
        c
    }
}

trait HouseName {
    fn key_name(self) -> &'static str;
}

impl HouseName for House {
    /// HL's house names as they appear in location ids (`HOG_GreatHall_Gryffindor`).
    fn key_name(self) -> &'static str {
        match self {
            House::Gryffindor => "Gryffindor",
            House::Hufflepuff => "Hufflepuff",
            House::Ravenclaw => "Ravenclaw",
            House::Slytherin => "Slytherin",
        }
    }
}

// ---------------------------------------------------------------------------
// Bodies
// ---------------------------------------------------------------------------

/// On an embodied character: its index and path-following state.
#[derive(Component)]
pub struct NpcBrain {
    idx: usize,
    /// Final destination of the whole route.
    goal: Vec3,
    /// The current leg's target: `goal` itself, or the next room-graph doorway on the
    /// way there (M4a room graph, `nav::RoomGraph`). What the grid search below aims at.
    target: Vec3,
    /// Remaining doorway waypoints after `target`, nearest first popped last (a stack).
    legs: Vec<Vec3>,
    face_yaw: f32,
    path: Vec<Vec3>,
    wp: usize,
    needs_path: bool,
    complete: bool,
    arrived: bool,
    /// Progress watchdog: best distance to the current waypoint and when it improved.
    best: f32,
    best_at: f32,
    repaths: u32,
    cell: Option<usize>,
    /// The schedule location the goal belongs to.
    goal_loc: Option<usize>,
    /// Search in progress (time-sliced across frames).
    search: Option<nav::Search>,
    search_started: f32,
    /// The goal has no floor (an interior not in the world export): walk to the
    /// closest reachable point, then go inside (the body dissolves).
    indoor: bool,
    inside: bool,
    /// Spawned somewhere the grid can't leave: dissolve and wait out the walk.
    island: bool,
    /// Ghosts: when to drift to a new point of their location.
    next_drift: f32,
    /// Stepped away from a spell ([`spell_clear`]): until when, and where / which way to go back.
    react_until: f32,
    react_back: Option<(Vec3, f32)>,
    /// Round 2: under the reaction clip (`NpcTask::React`) until this, then the step back to take.
    flinch_until: f32,
    react_step: Option<(Vec3, f32)>,
}

impl NpcBrain {
    fn go(&mut self, goal: Vec3, face: f32, world: Option<&shared::worldcol::WorldIndex>, room_graph: &nav::RoomGraph, here: Vec3) {
        let (target, legs) = route_to(world, room_graph, here, goal);
        self.goal = goal;
        self.target = target;
        self.legs = legs;
        self.face_yaw = face;
        self.needs_path = true;
        self.search = None;
        self.arrived = false;
        self.inside = false;
        self.repaths = 0;
    }
}

pub struct PopulationPlugin(pub PopulationConfig);

impl Plugin for PopulationPlugin {
    fn build(&self, app: &mut App) {
        let cfg = &self.0;
        let world = app.world().resource::<ServerSettings>().world.clone();
        let origin = world.as_ref().map_or([354430.0, -443246.0, -83000.0], |w| w.origin_ue_cm);
        let room_graph = world.as_deref().map(nav::RoomGraph::load).unwrap_or_default();
        let t0 = std::time::Instant::now();
        match Population::load(&cfg.db, origin, cfg.max_bodies, cfg.max_crowd) {
            Ok(mut p) => {
                if let Some(provider) = &cfg.provider {
                    let t1 = std::time::Instant::now();
                    let ids: Vec<String> = p.npcs.iter().filter(|d| d.kind == NpcKind::Ghost).map(|d| d.id.clone()).collect();
                    let g = load_ghost_looks(provider, &ids);
                    info!(
                        "population: HL ghost looks: {} named, {} + {} generic (female + male) in {:.0} ms",
                        g.named.len(),
                        g.female.len(),
                        g.male.len(),
                        t1.elapsed().as_secs_f32() * 1000.0
                    );
                    p.apply_ghost_looks(g);
                    // Everyone else HL defines a look for (named students, professors, staff):
                    // their own head, hair and outfit instead of a hashed modular look.
                    let t2 = std::time::Instant::now();
                    let ids: Vec<String> = p.npcs.iter().filter(|d| d.kind != NpcKind::Ghost).map(|d| d.id.clone()).collect();
                    let named = load_named_looks(provider, &ids);
                    for d in p.npcs.iter_mut().filter(|d| d.kind != NpcKind::Ghost) {
                        if let Some(w) = named.get(&d.id) {
                            d.look = Some(w.clone());
                        }
                    }
                    info!("population: HL character looks for {} of {} named characters in {:.0} ms", named.len(), ids.len(), t2.elapsed().as_secs_f32() * 1000.0);
                }
                let students = p.npcs.iter().filter(|n| n.student).count();
                let ghosts = p.npcs.iter().filter(|n| n.kind == NpcKind::Ghost).count();
                info!(
                    "population: {} characters ({students} students, {ghosts} ghosts, {} other scheduled), {} locations, {} free-time spots, {} schedule entries, {} crowd rows ({} places); loaded in {:.0} ms",
                    p.npcs.len(),
                    p.npcs.len() - students - ghosts,
                    p.locs.len(),
                    p.free_spots.len(),
                    p.npcs.iter().map(|n| n.entries.len()).sum::<usize>(),
                    p.crowd_rows.len(),
                    p.crowd_rows.iter().map(|r| r.count as usize).sum::<usize>(),
                    t0.elapsed().as_secs_f32() * 1000.0
                );
                if !app.world().contains_resource::<Stations>() {
                    app.add_plugins(crate::stations::StationsPlugin);
                }
                app.insert_resource(p)
                    .init_resource::<ScheduleOverrides>()
                    .init_resource::<PluginAssignments>()
                    .insert_resource(room_graph)
                    .init_resource::<nav::NavCache>()
                    .init_resource::<crate::npc_stairs::FlightGround>()
                    .init_resource::<PopulationCommands>()
                    .init_resource::<NpcStalls>()
                    .add_systems(
                        Update,
                        (follow_weather, stage_in, npc_audit, commands_in, resolve, embody, use_stations, invalidate_nav_cache, plan_paths, (steer, glide_ghosts).chain(), log_stalls, npc_tasks, crowd, drift_crowd, spell_clear, stroll_crowd, npc_rooms, walker_spacing, log_population).chain(),
                    )
                    .add_systems(FixedUpdate, pin_staged);
            }
            Err(e) => warn!("population: disabled ({e})"),
        }
    }
}

/// Immediate walking target and remaining room-graph waypoints for a fresh route from
/// `here` to `goal` (M4a room graph, `nav::RoomGraph::route`): `goal` itself when the
/// walk stays in one region (or the graph has nothing for it), else the first doorway
/// to aim for with the rest of the crossing queued up behind it.
fn route_to(world: Option<&shared::worldcol::WorldIndex>, room_graph: &nav::RoomGraph, here: Vec3, goal: Vec3) -> (Vec3, Vec<Vec3>) {
    let mut legs = match world.and_then(|w| Some((w.cell_at(here)?, w.cell_at(goal)?))) {
        Some((from, to)) if from != to => room_graph.route(here, from, to),
        _ => vec![],
    };
    legs.reverse();
    let target = legs.pop().unwrap_or(goal);
    (target, legs)
}

/// `/stage` (DEV / filming, trailer v4): pins a named character to a spot (and optionally a walk)
/// through [`ScheduleOverrides`], so a scene (a professor on night duty in a lit corridor) is
/// there on cue. `/stage <who> off` hands them back to the schedule. A body already in the world
/// is moved to the spot at once and walks from there; otherwise one appears there as soon as a
/// player is near. Curfew patrols write the same hook: stage outside curfew hours, or a watcher
/// on duty may be re-routed by the next patrol pass.
#[allow(clippy::too_many_arguments)]
fn stage_in(
    mut commands: Commands,
    time: Res<Time<Real>>,
    settings: Res<ServerSettings>,
    room_graph: Res<nav::RoomGraph>,
    mut cmds: ResMut<PopulationCommands>,
    mut pop: ResMut<Population>,
    mut overrides: ResMut<ScheduleOverrides>,
    mut seats: ResMut<crate::seats::Seats>,
    mut stations: ResMut<Stations>,
    mut bodies: Query<(&mut Position, &mut Transform, &mut LinearVelocity, &mut NpcBrain, &mut Npc)>,
    pins: Query<(), With<StagedPin>>,
) {
    if !cmds.0.iter().any(|l| l.split_whitespace().next() == Some("/stage")) {
        return;
    }
    let now = time.elapsed_secs();
    let (stage, rest): (Vec<String>, Vec<String>) = std::mem::take(&mut cmds.0).into_iter().partition(|l| l.split_whitespace().next() == Some("/stage"));
    cmds.0 = rest;
    for line in stage {
        match parse_stage(&line) {
            Err(u) => println!("{u}"),
            Ok(StageCmd::Off { who }) => {
                let f = who.to_ascii_lowercase();
                let keys: Vec<String> = overrides.0.iter().filter(|(k, (loc, _))| loc.starts_with(STAGE_PREFIX) && k.to_ascii_lowercase().contains(&f)).map(|(k, _)| k.clone()).collect();
                if keys.is_empty() {
                    println!("/stage: nobody staged matching {who:?}");
                }
                for k in keys {
                    overrides.0.remove(&k);
                    // A body held where the server has no ground can't walk off from there: it
                    // goes back to its virtual walk from the spot and is embodied again on real
                    // ground along its schedule (an unpinned body would drop through the floor).
                    if let Some(n) = pop.npcs.iter().position(|d| d.id == k)
                        && let Some(b) = pop.state[n].body.filter(|b| pins.contains(*b))
                    {
                        commands.entity(b).despawn();
                        let s = &mut pop.state[n];
                        s.body = None;
                        s.depart = now;
                        release_places(s, &mut seats, &mut stations);
                        pop.stats.disembodied += 1;
                    }
                    println!("stage: {k} back to the schedule");
                }
            }
            Ok(StageCmd::Place { who, at, yaw_deg, walk_to }) => {
                let yaw = yaw_deg.to_radians();
                let Some((n, loc_id)) = pop.stage(&who, at, yaw, walk_to, now) else {
                    println!("/stage: no character matching {who:?}");
                    continue;
                };
                let id = pop.npcs[n].id.clone();
                let loc = pop.locs.iter().position(|l| l.id == loc_id).unwrap_or(0);
                pop.state[n].doing = Doing::At { loc, activity: "Staged".into(), act: Act::Free };
                pop.state[n].task = NpcTask::Idle;
                release_places(&mut pop.state[n], &mut seats, &mut stations);
                overrides.0.insert(id.clone(), (loc_id, "Staged".into()));
                let dest = pop.state[n].to;
                if let Some(b) = pop.state[n].body
                    && let Ok((mut pos, mut tf, mut vel, mut brain, mut npc)) = bodies.get_mut(b)
                {
                    let body = at + Vec3::Y * (FLOAT_HEIGHT + 0.05);
                    commands.entity(b).try_remove::<(StagedPin, GravityScale)>();
                    pos.0 = body;
                    tf.translation = body;
                    tf.rotation = Quat::from_rotation_y(yaw);
                    vel.0 = Vec3::ZERO;
                    brain.go(dest, yaw, settings.world.as_deref(), &room_graph, at);
                    brain.goal_loc = Some(loc);
                    npc.activity = "Staged".into();
                }
                println!(
                    "stage: {} ({id}) at ({:.1}, {:.1}, {:.1}) yaw {yaw_deg:.0}{}{}",
                    pop.npcs[n].name,
                    at.x,
                    at.y,
                    at.z,
                    walk_to.map_or(String::new(), |(x, z)| format!(", walking to ({x:.1}, {z:.1})")),
                    if pop.state[n].body.is_some() { " (body moved)" } else { " (a body appears when a player is near)" }
                );
            }
        }
    }
}

/// rc158: does `/tpnpc` take a player in `world` out of its dungeon first ([`crate::dungeons::ConsoleLeaves`])?
/// `OPENHL_TPNPC_LEAVES_DUNGEON=0`: no, the body moves inside its dungeon's own frame, as before.
fn tpnpc_leaves_dungeon(world: Option<&shared::net::PlayerWorld>) -> bool {
    matches!(world, Some(shared::net::PlayerWorld::Dungeon(_))) && shared::social::env_on("OPENHL_TPNPC_LEAVES_DUNGEON")
}

fn commands_in(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut cmds: ResMut<PopulationCommands>,
    clock: Res<GameClock>,
    pop: Res<Population>,
    bodies: Query<(&PlayerName, &Npc, &Position, &NpcBrain)>,
    crowd: Query<(&PlayerName, &Npc, &Position), With<CrowdMember>>,
    mut players: Query<(Entity, &PlayerName, &mut Position, &mut LinearVelocity, &mut Transform, Option<&shared::net::PlayerWorld>), (With<Character>, Without<Npc>)>,
    mut leaves: Option<ResMut<crate::dungeons::ConsoleLeaves>>,
) {
    // rc94: a `/stage` line the console pushed after `stage_in` ran this frame waits for it (it
    // used to be taken here and dropped: `/stage` silently did nothing about half the time).
    let (stage, lines): (Vec<String>, Vec<String>) = std::mem::take(&mut cmds.0).into_iter().partition(|l| l.split_whitespace().next() == Some("/stage"));
    cmds.0 = stage;
    for line in lines {
        // `/tpnpc <player> <character id or name fragment>` (dev/verification): puts the player 3 m
        // from that named NPC — its embodied body if it has one, else where its schedule has it
        // (the virtual walk's destination) — so shop/prompt checks need no coordinate hunting.
        if line.split_whitespace().next() == Some("/tpnpc") {
            let words: Vec<&str> = line.split_whitespace().collect();
            let (Some(who), Some(frag)) = (words.get(1), words.get(2)) else {
                println!("usage: /tpnpc <player> <npc id or name fragment | @vendor | @seated | @talk | @walking | @patrol>");
                continue;
            };
            let frag = frag.to_ascii_lowercase();
            let any_vendor = frag == "@vendor";
            // `@seated` / `@talk`: the first embodied student sitting / in a standing conversation
            // (windowed checks of blinks, bench pairs and W02 groups need one and `/npcs` only lists
            // bodies near a player); else a student in class / at free time, where it will be.
            // Round 2: `@walking` = a student body on its way (the make-way check), `@patrol` = a
            // curfew watcher on its round (`NightPatrol`).
            let any_seated = frag == "@seated";
            let any_talk = frag == "@talk";
            let any_walking = frag == "@walking";
            let any_patrol = frag == "@patrol";
            let patrol = |activity: &str| activity.to_ascii_lowercase().contains("patrol");
            let hit = bodies.iter().find(|(n, npc, _, brain)| (any_seated && npc.kind == NpcKind::Student && npc.task.seated()) || (any_talk && npc.kind == NpcKind::Student && npc.task == NpcTask::Talk) || (any_walking && npc.kind == NpcKind::Student && !brain.arrived) || (any_patrol && patrol(&npc.activity)) || (any_vendor && npc.kind == NpcKind::Vendor) || npc.character.to_ascii_lowercase().contains(&frag) || n.0.to_ascii_lowercase().contains(&frag)).map(|(n, npc, p, _)| (npc.character.clone(), n.0.clone(), p.0 - Vec3::Y * FLOAT_HEIGHT)).or_else(|| {
                pop.npcs
                    .iter()
                    .zip(&pop.state)
                    .find(|(d, s)| matches!(s.doing, Doing::At { .. }) && ((any_seated && d.student && matches!(s.doing, Doing::At { act: Act::Class | Act::Meal, .. })) || ((any_talk || any_walking) && d.student && matches!(s.doing, Doing::At { act: Act::Free, .. })) || (any_patrol && matches!(&s.doing, Doing::At { activity, .. } if patrol(activity))) || (any_vendor && d.kind == NpcKind::Vendor) || d.id.to_ascii_lowercase().contains(&frag) || d.name.to_ascii_lowercase().contains(&frag)))
                    .map(|(d, s)| (d.id.clone(), d.name.clone(), s.to))
            });
            let Some((id, name, feet)) = hit else {
                println!("/tpnpc: no awake NPC matching {frag:?} (asleep or unknown)");
                continue;
            };
            let Some((e, pname, mut pos, mut vel, mut tf, world)) = players.iter_mut().find(|p| p.1.0.eq_ignore_ascii_case(who)) else {
                println!("/tpnpc: no player {who:?}");
                continue;
            };
            let dest = feet + Vec3::new(3.0, 0.3, 0.0);
            // rc158: an NPC stands in the Overland; a player inside a dungeon is taken out to it by the way out, as a
            // console `/tp` is (rc149). Before, the body was moved inside its dungeon's own frame to the NPC's Overland
            // coordinates, held 20 s over nothing and put back where it stood.
            if tpnpc_leaves_dungeon(world)
                && let Some(l) = leaves.as_mut()
            {
                l.0.push((e, dest));
                println!("tpnpc: {} -> {name} ({id}) at ({:.1}, {:.1}, {:.1}); taking the player out of its dungeon, 3 m away", pname.0, feet.x, feet.y, feet.z);
                continue;
            }
            pos.0 = dest + Vec3::Y * FLOAT_HEIGHT;
            tf.translation = pos.0;
            vel.0 = Vec3::ZERO;
            commands.entity(e).insert(crate::TpHold { feet: dest, since: time.elapsed_secs() });
            println!("tpnpc: {} -> {name} ({id}) at ({:.1}, {:.1}, {:.1}); player now 3 m away", pname.0, feet.x, feet.y, feet.z);
            continue;
        }
        if line.split_whitespace().next() == Some("/npcs") && line.split_whitespace().nth(1) == Some("census") {
            // Who the schedule has where now, by area (students / other named / HL crowd count), and
            // the bodies actually in the world by task.
            println!("{} | schedule: {}", clock.label(), pop.census(clock.day, clock.hhmm()).line());
            let mut tasks: std::collections::BTreeMap<String, usize> = Default::default();
            for (_, npc, ..) in &bodies {
                *tasks.entry(format!("{:?}", npc.task)).or_default() += 1;
            }
            for (_, npc, _) in &crowd {
                *tasks.entry(format!("{:?}", npc.task)).or_default() += 1;
            }
            println!("  bodies {} + crowd {} (rain {:.2}) | tasks {:?}", bodies.iter().count(), crowd.iter().count(), pop.rain, tasks);
            continue;
        }
        if line.split_whitespace().next() == Some("/npcs") {
            let awake = pop.state.iter().filter(|s| s.doing != Doing::Asleep).count();
            println!(
                "{} | {} characters, {awake} up and about, {} embodied (max {}), {} crowd (max {}):",
                clock.label(),
                pop.npcs.len(),
                bodies.iter().count(),
                pop.max_bodies,
                crowd.iter().count(),
                pop.max_crowd
            );
            for (name, npc, pos, brain) in &bodies {
                println!(
                    "  {:<24} ({:<16}) {:<34} {:?}/{:?} feet ({:.1}, {:.1}, {:.1}) {}",
                    name.0,
                    npc.character,
                    npc.activity,
                    npc.kind,
                    npc.task,
                    pos.x,
                    pos.y - FLOAT_HEIGHT,
                    pos.z,
                    if brain.arrived { "arrived".into() } else { format!("walking, {:.0} m to go", pos.0.distance(brain.goal)) }
                );
            }
            for (name, npc, pos) in &crowd {
                println!("  {:<24} {:<34} {:?}/{:?} feet ({:.1}, {:.1}, {:.1}) crowd", name.0, npc.activity, npc.kind, npc.task, pos.x, pos.y - FLOAT_HEIGHT, pos.z);
            }
        }
    }
}

/// rc183 (`/npcs audit`): one NPC body as a player would judge it.
#[derive(Clone, Debug)]
pub(crate) struct AuditBody {
    pub character: String,
    pub name: String,
    pub named: bool,
    pub feet: Vec3,
    pub task: NpcTask,
    pub seated: bool,
    pub moving: bool,
    pub look: u64,
    pub ghost: bool,
    /// The station place it holds (point, class), if any.
    pub place: Option<(Vec3, String)>,
    /// Coarse area of its schedule location ([`area_of`]).
    pub area: &'static str,
}

/// rc183: the defects of a set of bodies (see [`audit`]).
#[derive(Default, Debug, PartialEq)]
pub(crate) struct Audit {
    pub named: u32,
    pub crowd: u32,
    /// Extra bodies of a named character already in the world.
    pub dup_ids: u32,
    /// Named bodies sharing a name with another named body (prefect copies).
    pub dup_names: u32,
    /// Pairs of bodies standing inside each other.
    pub stacked: u32,
    /// Pairs within [`TWIN_M`] wearing the same face and hair.
    pub twins: u32,
    /// Seated clips on a standing body.
    pub seated_standing: u32,
    /// A station clip played away from its station.
    pub off_station: u32,
    /// The planter-investigate loop where nothing is browsed.
    pub planter: u32,
    /// Standing on an HL site marker (`BP_Station_C`).
    pub at_site: u32,
    /// Area -> task -> bodies.
    pub areas: std::collections::BTreeMap<&'static str, std::collections::BTreeMap<String, u32>>,
}

/// rc183: counts what a player sees as wrong (a pure function of the bodies, for `/npcs audit` and the tests).
pub(crate) fn audit(bodies: &[AuditBody]) -> Audit {
    let mut a = Audit::default();
    let mut ids: HashMap<&str, u32> = HashMap::new();
    let mut names: HashMap<&str, u32> = HashMap::new();
    for b in bodies {
        if b.named {
            a.named += 1;
            *ids.entry(&b.character).or_default() += 1;
            *names.entry(&b.name).or_default() += 1;
        } else {
            a.crowd += 1;
        }
        let task = if b.moving { "Walk".to_owned() } else { format!("{:?}", b.task) };
        *a.areas.entry(b.area).or_default().entry(task).or_default() += 1;
        if b.moving {
            continue;
        }
        let class = b.place.as_ref().map(|p| p.1.as_str());
        if b.task.seated() && !b.seated {
            a.seated_standing += 1;
        }
        let at_place = b.place.as_ref().is_some_and(|(p, _)| station_task_here(b.task, b.feet, *p, true));
        if !b.task.seated() && !matches!(b.task, NpcTask::Idle | NpcTask::Talk | NpcTask::Drift | NpcTask::React) && !at_place {
            a.off_station += 1;
        }
        if b.task == NpcTask::Browse && !class.is_some_and(|c| crate::seats::hl_station_task(c, 1, NpcTask::Browse, false) == NpcTask::Browse) {
            a.planter += 1;
        }
        if class.is_some_and(|c| c.eq_ignore_ascii_case("BP_Station_C")) {
            a.at_site += 1;
        }
    }
    a.dup_ids = ids.values().map(|c| c - 1).sum();
    a.dup_names = names.values().filter(|&&c| c > 1).map(|c| *c).sum();
    for (i, x) in bodies.iter().enumerate() {
        for y in &bodies[i + 1..] {
            let flat = x.feet.with_y(0.0).distance(y.feet.with_y(0.0));
            if flat < 0.35 && (x.feet.y - y.feet.y).abs() < 1.0 {
                a.stacked += 1;
            }
            if !x.ghost && !y.ghost && x.look == y.look && x.feet.distance(y.feet) < TWIN_M {
                a.twins += 1;
            }
        }
    }
    a
}

impl Audit {
    pub fn line(&self) -> String {
        let areas: Vec<String> = self.areas.iter().map(|(area, t)| format!("{area} {} ({})", t.values().sum::<u32>(), t.iter().map(|(k, v)| format!("{k} {v}")).collect::<Vec<_>>().join(", "))).collect();
        format!(
            "named {} crowd {} | identity: dup ids {}, dup names {}, stacked {}, twins {} | wrong place: seated-standing {}, off-station {}, planter {}, at site {} | {}",
            self.named,
            self.crowd,
            self.dup_ids,
            self.dup_names,
            self.stacked,
            self.twins,
            self.seated_standing,
            self.off_station,
            self.planter,
            self.at_site,
            areas.join("; ")
        )
    }
}

/// rc183: `/npcs audit` — the bodies in the world right now, as a player would judge them
/// ([`audit`]), plus the churn count (bodies back within [`CHURN_SECS`] of vanishing).
fn npc_audit(
    mut cmds: ResMut<PopulationCommands>,
    clock: Res<GameClock>,
    pop: Res<Population>,
    stations: Res<Stations>,
    named: Query<(&Npc, &PlayerName, &Position, &NpcBrain, &Appearance, Option<&Seated>)>,
    crowd: Query<(&Npc, &PlayerName, &Position, &CrowdMember, &Appearance, &NetLoco)>,
) {
    if !cmds.0.iter().any(|l| l.split_whitespace().take(2).eq(["/npcs", "audit"])) {
        return;
    }
    let (mine, rest): (Vec<String>, Vec<String>) = std::mem::take(&mut cmds.0).into_iter().partition(|l| l.split_whitespace().take(2).eq(["/npcs", "audit"]));
    cmds.0 = rest;
    let place = |p: Option<(usize, u32)>| p.filter(|p| p.0 < stations.all.len()).map(|(i, s)| (stations.slot_pose(i, s).0, stations.all[i].class.clone()));
    let mut bodies = vec![];
    for (npc, name, pos, brain, app, seated) in &named {
        let s = &pop.state[brain.idx];
        let area = match &s.doing {
            Doing::At { loc, .. } => area_of(&pop.locs[*loc].id),
            Doing::Asleep => "Asleep",
        };
        bodies.push(AuditBody {
            character: npc.character.clone(),
            name: name.0.clone(),
            named: true,
            feet: pos.0 - Vec3::Y * FLOAT_HEIGHT,
            task: npc.task,
            seated: seated.is_some_and(|x| x.0),
            moving: !brain.arrived,
            look: look_key(npc.look.as_deref(), app),
            ghost: npc.kind == NpcKind::Ghost,
            place: place(s.station),
            area,
        });
    }
    for (npc, name, pos, m, app, net) in &crowd {
        let b = pop.crowd.get(&(m.row, m.i));
        let row = &pop.crowd_rows[m.row];
        bodies.push(AuditBody {
            character: npc.character.clone(),
            name: name.0.clone(),
            named: false,
            feet: pos.0 - Vec3::Y * FLOAT_HEIGHT,
            task: npc.task,
            seated: net.seated,
            moving: b.is_some_and(|b| b.walk.is_some()),
            look: look_key(npc.look.as_deref(), app),
            ghost: npc.kind == NpcKind::Ghost,
            place: place(b.and_then(|b| b.place)),
            area: row.loc.map_or("Halls", |l| area_of(&pop.locs[l].id)),
        });
    }
    let a = audit(&bodies);
    for _ in mine {
        let closest = pop.stats.closest_walkers.map_or("-".to_owned(), |d| format!("{d:.2} m"));
        println!(
            "npc audit {} | {} | churn {} (door waits {}) | walkers closest {closest}, {:.1} pair-s under {CLOSE_WALKERS_M} m",
            clock.label(),
            a.line(),
            pop.stats.churn,
            pop.stats.door_waits,
            pop.stats.close_walker_secs
        );
    }
}

/// Releases whatever place (seat, station) `n` holds.
fn release_places(s: &mut NpcState, seats: &mut crate::seats::Seats, stations: &mut Stations) {
    if let Some((loc, idx)) = s.seat.take() {
        seats.free(loc, idx);
    }
    if let Some(p) = s.station.take() {
        stations.release(p);
    }
    s.station_tried = false;
}

/// Once per game minute: everyone's schedule. Changes retarget the virtual walk
/// (and a body's path).
fn resolve(
    time: Res<Time<Real>>,
    clock: Res<GameClock>,
    settings: Res<ServerSettings>,
    room_graph: Res<nav::RoomGraph>,
    mut pop: ResMut<Population>,
    mut seats: ResMut<crate::seats::Seats>,
    mut stations: ResMut<Stations>,
    mut brains: Query<(&Position, &mut NpcBrain, &mut Npc)>,
    overrides: Option<Res<ScheduleOverrides>>,
    assignments: Option<Res<PluginAssignments>>,
    mut native_was: Local<Option<bool>>,
    mut raining_was: Local<bool>,
) {
    let key = (clock.day, clock.hhmm());
    let native = tuning::NATIVE_SCHEDULER.get();
    let flipped = native_was.replace(native).is_some_and(|w| w != native);
    // Rain starting or stopping re-decides free time at once (a frozen clock never ticks a minute).
    let raining = rain_reactions() && pop.rain >= tuning::RAIN_SHELTER.get();
    let rain_flipped = std::mem::replace(&mut *raining_was, raining) != raining;
    if pop.last_resolved == Some(key) && !flipped && !rain_flipped &&!overrides.as_ref().is_some_and(|o| o.is_changed()) && !assignments.as_ref().is_some_and(|a| a.is_changed()) {
        return;
    }
    let ov = overrides.as_deref();
    let pa = assignments.as_deref();
    let first = pop.last_resolved.is_none();
    pop.last_resolved = Some(key);
    let now = time.elapsed_secs();
    let mut changed = 0;
    for n in 0..pop.npcs.len() {
        let doing = pop.resolve(n, key.0, key.1, ov, pa);
        if doing == pop.state[n].doing {
            continue;
        }
        changed += 1;
        let to = match &doing {
            Doing::At { loc, .. } => pop.spot(n, *loc),
            Doing::Asleep => pop.state[n].to,
        };
        let face = match &doing {
            Doing::At { loc, .. } => pop.locs[*loc].yaw,
            Doing::Asleep => 0.0,
        };
        // Where they are now: their body, or their virtual walk.
        let body = pop.state[n].body;
        let here = body.and_then(|b| brains.get(b).ok()).map(|(p, ..)| p.0 - Vec3::Y * FLOAT_HEIGHT).unwrap_or_else(|| pop.state[n].virtual_feet(now));
        let goal_loc = match &doing {
            Doing::At { loc, .. } => Some(*loc),
            Doing::Asleep => None,
        };
        let s = &mut pop.state[n];
        s.from_loc = match &s.doing {
            Doing::At { loc, .. } => Some(*loc),
            Doing::Asleep => None,
        };
        // Leaving wherever they were frees any seat / station held there (a still-embodied
        // character finds a new one at the destination, `use_stations`).
        release_places(s, &mut seats, &mut stations);
        s.doing = doing;
        s.task = NpcTask::Idle;
        s.inside = None;
        // On the first pass everyone starts where they should be. So does someone who has never
        // been anywhere yet (asleep since the server started: no position but the origin) — a
        // school-life night patrol woke them (`ScheduleOverrides`); without this they'd walk
        // out of (0, 0, 0), the courtyard.
        let never_placed = s.from == Vec3::ZERO && s.to == Vec3::ZERO && body.is_none();
        s.from = if first || never_placed { to } else { here };
        s.to = to;
        s.depart = now;
        s.hold_virtual = false;
        let activity = pop.activity(n);
        if let Some(b) = body
            && let Ok((_, mut brain, mut npc)) = brains.get_mut(b)
        {
            brain.go(to, face, settings.world.as_deref(), &room_graph, here);
            brain.goal_loc = goal_loc;
            brain.react_back = None;
            brain.react_step = None;
            brain.flinch_until = 0.0;
            npc.activity = activity.clone();
            info!("npc {}: {} -> {activity} ({:.0} m away)", pop.npcs[n].name, clock.label(), here.distance(to));
        }
    }
    if changed > 0 && !first {
        pop.stats.retargets += changed;
    }
    if first {
        let awake = pop.state.iter().filter(|s| s.doing != Doing::Asleep).count();
        info!("population: clock {} | {awake} of {} characters up and about", clock.label(), pop.npcs.len());
    }
}

/// A player on a broom or a mount (HL spawns no new NPCs around them).
fn riding(l: Option<&Locomotion>) -> bool {
    l.is_some_and(|l| matches!(l.mode, shared::flight::MoveMode::Broom | shared::flight::MoveMode::MountGround | shared::flight::MoveMode::MountFly))
}

/// A rider moving faster than this is passing by; slower (hovering, a broom idling at a doorway)
/// they are a watcher like anyone on foot. Walking is 1.6 m/s, a jog 4.5.
const PASSING_BY_MPS: f32 = 3.0;

/// A player on a broom or mount who is actually travelling: HL embodies no new NPCs around them
/// (they pass by too fast to see them). A rider hovering in place is not passing anything —
/// render-132 TOUR: the Viewer's bot script toggled it back onto a broom after landing and it
/// spent its whole Great Hall visit at `Broom (Hover)` 0.1 m/s. `riding` alone struck it from the
/// eyes that pull bodies/crowds in, so dinner had 0 diners while the other, grounded player at the
/// spawn courtyard had the server's 6 bodies — which read like a two-player replication gap.
/// rc155: only a player in the Overland pulls the castle's and the village's NPCs and crowds in (`OPENHL_POP_OVERLAND_EYES=0`:
/// any player, rc154: a traveller arriving in DADA_Forgotten_Dungeon embodied ~25 castle NPCs around their dungeon-local
/// feet, which match the DADA tower, in one 200 ms `Update` frame, for nobody to see).
fn overland_eye(world: Option<&shared::net::PlayerWorld>) -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    !*ON.get_or_init(|| shared::social::env_on("OPENHL_POP_OVERLAND_EYES")) || matches!(world, None | Some(shared::net::PlayerWorld::Overland))
}

fn passing_by(l: Option<&Locomotion>, v: Option<&LinearVelocity>) -> bool {
    riding(l) && v.is_some_and(|v| v.0.length() > PASSING_BY_MPS)
}

/// Bodies near players; virtual far away.
fn embody(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    settings: Res<ServerSettings>,
    room_graph: Res<nav::RoomGraph>,
    rooms: Res<CellRooms>,
    mut pop: ResMut<Population>,
    mut seats: ResMut<crate::seats::Seats>,
    mut stations: ResMut<Stations>,
    spatial: SpatialQuery,
    players: Query<(&Position, &ServerPlayer, Option<&Locomotion>, Option<&LinearVelocity>, Option<&shared::net::PlayerWorld>), With<Character>>,
    bodies: Query<(&Position, &NpcBrain)>,
    characters: Query<Entity, With<Character>>,
    overrides: Option<Res<ScheduleOverrides>>,
    flights: Res<FlightGround>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 0.5;
    pop.clock = now;
    let stair_rule = crate::npc_stairs::enabled();
    let filter = if stair_rule { flights.filter(characters.iter()) } else { SpatialQueryFilter::from_excluded_entities(characters.iter().collect::<Vec<_>>()) };
    let eyes: Vec<Vec3> = players.iter().filter(|(_, sp, .., w)| sp.placed && overland_eye(*w)).map(|(p, ..)| p.0).collect();
    // HL embodies no new NPCs around a player flying past on a broom or a mount (they pass by too
    // fast to see them; it spares the spawn and upload hitches mid-flight): players on foot — and
    // riders hovering in place (`passing_by`) — pull new bodies / crowds in, while everyone keeps
    // the ones already there.
    let ground_eyes: Vec<Vec3> = players.iter().filter(|(_, sp, l, v, w)| sp.placed && !passing_by(*l, *v) && overland_eye(*w)).map(|(p, ..)| p.0).collect();
    let near = |p: Vec3, r: f32| eyes.iter().any(|e| e.distance(p) < r);
    pop.held.retain(|_, u| now < *u);
    // Dissolve far / sleeping bodies (they carry on virtually from where they are).
    for n in 0..pop.state.len() {
        let Some(b) = pop.state[n].body else { continue };
        let Ok((pos, brain)) = bodies.get(b) else {
            pop.state[n].body = None;
            continue;
        };
        if brain.island {
            info!("npc {}: embodied on an island; back to virtual until the walk arrives", pop.npcs[n].name);
            let s = &mut pop.state[n];
            s.hold_virtual = true;
            s.left_at = now;
            s.body = None;
            release_places(s, &mut seats, &mut stations);
            commands.entity(b).despawn();
            pop.stats.disembodied += 1;
            continue;
        }
        let off_duty = off_duty_clone(&pop.npcs[n].id, overrides.as_deref());
        if brain.inside || !near(pos.0, tuning::DISEMBODY_M.get()) || pop.state[n].doing == Doing::Asleep || pop.is_held(n, now) || off_duty {
            let feet = pos.0 - Vec3::Y * FLOAT_HEIGHT;
            if brain.inside {
                info!("npc {}: went inside ({})", pop.npcs[n].name, pop.activity(n));
                pop.stats.went_inside += 1;
            }
            let inside = match (&pop.state[n].doing, brain.inside && stay_inside()) {
                (Doing::At { loc, .. }, true) => Some(*loc),
                _ => None,
            };
            let s = &mut pop.state[n];
            s.inside = inside;
            s.left_at = now;
            s.from = if brain.arrived || brain.inside { s.to } else { feet };
            s.depart = now;
            s.body = None;
            release_places(s, &mut seats, &mut stations);
            commands.entity(b).despawn();
            pop.stats.disembodied += 1;
        }
    }
    if eyes.is_empty() {
        return;
    }
    let mut count = pop.state.iter().filter(|s| s.body.is_some()).count();
    // Closest first.
    let mut cands: Vec<(f32, usize, Vec3)> = (0..pop.state.len())
        .filter(|&n| {
            let s = &pop.state[n];
            let inside = s.inside.is_some_and(|l| matches!(&s.doing, Doing::At { loc, .. } if *loc == l));
            s.body.is_none() && s.doing != Doing::Asleep && !pop.is_held(n, now) && !(s.hold_virtual && s.virtual_feet(now).distance(s.to) > 0.3) && !inside && !off_duty_clone(&pop.npcs[n].id, overrides.as_deref())
        })
        .filter_map(|n| {
            let v = pop.state[n].virtual_feet(now);
            let d = ground_eyes.iter().map(|e| e.distance(v)).fold(f32::INFINITY, f32::min);
            (d < tuning::EMBODY_M.get()).then_some((d, n, v))
        })
        .collect();
    cands.sort_by(|a, b| a.0.total_cmp(&b.0));
    for (_, n, v) in cands {
        if count >= pop.max_bodies {
            break;
        }
        // Stand on real ground near the virtual point, at about its height (not
        // on a roof above a straight line through a building). Leaving an
        // interior that has no floor: come out of its doorway.
        let st = &pop.state[n];
        let progress = if st.from.distance(st.to) < 0.01 { 1.0 } else { v.distance(st.from) / st.from.distance(st.to) };
        // `/stage`d: the director's spot is where the body appears, whatever the schedule's
        // ground search would make of it (a spot whose ground the 2.5 m search misses — inside a
        // furniture / wall collider's footprint, or under a gallery — left them virtual for good).
        let staged = is_staged(overrides.as_deref(), &pop.npcs[n].id);
        let mut pin = false;
        let feet = if staged {
            let (f, grounded) = staged_feet(v, |p| nav::snap_to_ground(&spatial, &filter, p, 0.6).filter(|g| (g.y - p.y).abs() < 0.6));
            if !grounded || f.distance(v) > 0.05 {
                info!("npc {}: staged spot ({:.1}, {:.1}, {:.1}) {}", pop.npcs[n].name, v.x, v.y, v.z, if grounded { format!("has no ground under it; standing on the nearest at ({:.1}, {:.1}, {:.1})", f.x, f.y, f.z) } else { "has no ground near it on the server; held there as given".to_owned() });
            }
            if st.from.distance(st.to) < 0.01 {
                // Standing (no walk-to): this is where they stay; with no server ground there
                // (an interior the world export has no floor for) held in place, not dropped.
                let s = &mut pop.state[n];
                (s.from, s.to) = (f, f);
                pin = !grounded;
            }
            f
        } else {
            match nav::snap_to_ground(&spatial, &filter, v, 2.5) {
                Some(g) => g,
                None => match st.from_loc.and_then(|l| pop.doors.get(&l).map(|d| (l, *d))) {
                    Some((l, door)) if progress < 0.6 && eyes.iter().any(|e| e.distance(door) < tuning::EMBODY_M.get()) => {
                        if door_trickle() {
                            // One at a time, each a step to the side of the last.
                            let (last, k) = pop.door_exits.get(&l).copied().unwrap_or((f32::NEG_INFINITY, 0));
                            if now - last < DOOR_GAP_SECS {
                                pop.stats.door_waits += 1;
                                continue;
                            }
                            pop.door_exits.insert(l, (now, k + 1));
                            let side = [0.0_f32, 0.7, -0.7, 1.3, -1.3][(k % 5) as usize];
                            let dir = (pop.state[n].to - door).with_y(0.0).normalize_or(Vec3::X);
                            let off = door + Vec3::new(-dir.z, 0.0, dir.x) * side;
                            pop.stats.from_doors += 1;
                            nav::snap_to_ground(&spatial, &filter, off, 0.6).filter(|g| (g.y - door.y).abs() < 0.5).unwrap_or(door)
                        } else {
                            pop.stats.from_doors += 1;
                            door
                        }
                    }
                    _ => continue,
                },
            }
        };
        // rc94: never put down on a flight, a rail or in geometry in the Grand Staircase: the
        // nearest real floor, else stay virtual for now (the virtual walk moves on).
        let feet = if staged || !stair_rule {
            feet
        } else {
            match crate::npc_stairs::nearest_ok(&spatial, &filter, &flights, feet, 2.5) {
                Some(f) => f,
                None => continue,
            }
        };
        let (goal_loc, act) = match &pop.state[n].doing {
            Doing::At { loc, act, .. } => (Some(*loc), *act),
            Doing::Asleep => (None, Act::Free),
        };
        let mut face_override = None;
        // M4a seats: a real desk/chair for a classroom location, if one's known and free
        // (only embodied — visible — students compete for seats; see `crate::seats`).
        if let Some(loc) = goal_loc
            && act == Act::Class
            && let Some((idx, point)) = seats.take(loc, n)
        {
            pop.state[n].seat = Some((loc, idx));
            pop.state[n].to = point;
            // rc184 (`seats::class_seats_on`): the seat's own facing, not the location's.
            face_override = seats.face(loc, idx);
        } else if let Some(loc) = goal_loc
            && pop.npcs[n].kind != NpcKind::Ghost
            && !overrides.as_ref().is_some_and(|o| o.0.contains_key(&pop.npcs[n].id))
        {
            // An HL station inside the location's volume.
            let cands = prefer_desk(&stations, pop.stations_of(loc, &stations), pop.npcs[n].kind);
            if let Some(place) = stations.claim(&cands, Holder::Named(n), hash(&pop.npcs[n].id, loc as u64)) {
                let (p, yaw) = stations.slot_pose(place.0, place.1);
                pop.state[n].station = Some(place);
                pop.state[n].to = p;
                face_override = Some(yaw);
                pop.stats.stations_taken += 1;
            }
            pop.state[n].station_tried = true;
        }
        let arrived = pop.state[n].from.distance(pop.state[n].to) < 0.01 || v.distance(pop.state[n].to) < 0.3;
        let goal = pop.state[n].to;
        let face = face_override.unwrap_or(match &pop.state[n].doing {
            Doing::At { loc, .. } => pop.locs[*loc].yaw,
            Doing::Asleep => 0.0,
        });
        let d = &pop.npcs[n];
        let (name, id, look, activity, kind, appearance) = (d.name.clone(), d.id.clone(), d.look.clone(), pop.activity(n), d.kind, d.appearance.clone());
        let ghost = kind == NpcKind::Ghost;
        let cell = settings.world.as_ref().and_then(|w| w.cell_at(feet));
        let (target, legs) = if arrived { (goal, vec![]) } else { route_to(settings.world.as_deref(), &room_graph, feet, goal) };
        let body = feet + Vec3::Y * (FLOAT_HEIGHT + 0.05);
        let rot = Quat::from_rotation_y(face);
        let e = commands
            .spawn((
                Name::new(format!("NPC {name}")),
                PlayerName(name.clone()),
                Npc { character: id, activity: activity.clone(), kind, task: NpcTask::Idle, look },
                appearance,
                Transform::from_translation(body).with_rotation(rot),
                Position(body),
                Rotation(rot),
                NetLoco { grounded: true, ..default() },
                NpcBrain {
                    idx: n,
                    goal,
                    target,
                    legs,
                    face_yaw: face,
                    path: vec![],
                    wp: 0,
                    needs_path: !arrived,
                    complete: false,
                    arrived,
                    best: f32::INFINITY,
                    best_at: now,
                    repaths: 0,
                    cell,
                    goal_loc,
                    search: None,
                    search_started: now,
                    indoor: false,
                    inside: false,
                    island: false,
                    // A ghost sets off about its haunt within seconds of appearing.
                    next_drift: now + if ghost { 1.0 + (hash(&name, 4) % 4) as f32 } else { 5.0 + (hash(&name, 4) % 20) as f32 },
                    react_until: 0.0,
                    react_back: None,
                    flinch_until: 0.0,
                    react_step: None,
                },
                rooms.player_rooms(cell),
                Replicate::to_clients(NetworkTarget::All),
            ))
            .id();
        // Ghosts are no physics characters: they glide through walls and doors ([`glide_ghosts`]),
        // like the crowd's ghosts. Everyone else walks as a capsule (`Character`).
        if ghost {
            commands.entity(e).insert(LinearVelocity::ZERO);
        } else {
            commands.entity(e).insert(Character);
        }
        if pin {
            commands.entity(e).insert((StagedPin(body), GravityScale(0.0)));
        }
        pop.state[n].body = Some(e);
        pop.stats.embodied += 1;
        if now - pop.state[n].left_at < CHURN_SECS {
            pop.stats.churn += 1;
        }
        count += 1;
        info!(
            "npc {name}: embodied at ({:.1}, {:.1}, {:.1}) doing {activity}{}",
            feet.x,
            feet.y,
            feet.z,
            if arrived { "" } else { " (on the way)" }
        );
    }
}

/// Bodies that arrived without a place take a free station of their location (it may only have
/// loaded once they got near); ghosts drift about their location instead.
fn use_stations(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    settings: Res<ServerSettings>,
    room_graph: Res<nav::RoomGraph>,
    mut pop: ResMut<Population>,
    mut stations: ResMut<Stations>,
    mut q: Query<(&Position, &mut NpcBrain)>,
    overrides: Option<Res<ScheduleOverrides>>,
    mut waiting: Local<HashMap<usize, f32>>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 1.0;
    waiting.retain(|_, t| now - *t < 600.0);
    // Free-time NPCs without a station: where they stand (for pairing up).
    let loose: Vec<(usize, Vec3)> = q
        .iter()
        .filter(|(_, b)| b.arrived && !b.inside)
        .filter(|(_, b)| {
            let s = &pop.state[b.idx];
            s.station_tried && s.station.is_none() && s.seat.is_none() && pop.npcs[b.idx].kind != NpcKind::Ghost
        })
        .map(|(p, b)| (b.idx, p.0 - Vec3::Y * FLOAT_HEIGHT))
        .collect();
    for (pos, mut brain) in &mut q {
        if !brain.arrived || brain.inside || brain.react_back.is_some() {
            continue;
        }
        let n = brain.idx;
        let Some(loc) = brain.goal_loc else { continue };
        let feet = pos.0 - Vec3::Y * FLOAT_HEIGHT;
        if pop.npcs[n].kind == NpcKind::Ghost {
            if now >= brain.next_drift {
                // HL's ghosts float about their haunt: on to another of its spots (HL's own station
                // points in the location, else a point of its volume), a short hover there, again.
                let h = hash(&pop.npcs[n].id, (now * 10.0) as u64);
                let spots: Vec<Vec3> = pop.stations_of(loc, &stations).into_iter().map(|i| stations.all[i].pos).collect();
                let to = haunt_point(&pop.locs[loc], &spots, feet, h);
                let face = f32::atan2(-(to - feet).x, -(to - feet).z);
                brain.go(to, face, settings.world.as_deref(), &room_graph, feet);
                brain.goal_loc = Some(loc);
                brain.next_drift = now + to.distance(feet) / tuning::GHOST_SPEED.get() + GHOST_HOVER_SECS.0 + (h % 1000) as f32 / 1000.0 * (GHOST_HOVER_SECS.1 - GHOST_HOVER_SECS.0);
            }
            continue;
        }
        let s = &pop.state[n];
        // School-life hook: a patrolling character stands and looks (no station).
        if overrides.as_ref().is_some_and(|o| o.0.contains_key(&pop.npcs[n].id)) || s.station.is_some() || s.seat.is_some() {
            continue;
        }
        // No station here (all taken / none): HL's NPCs are never idle in the open — join someone
        // nearby for a chat (stand facing them, `npc_tasks` then makes both `Talk`), else stroll to
        // another point of the location and look around (`Browse`), every 25-45 s.
        if s.station_tried {
            if matches!(s.doing, Doing::At { act: Act::Class, .. }) || now < brain.next_drift {
                continue;
            }
            let h = hash(&pop.npcs[n].id, (now / 25.0) as u64);
            brain.next_drift = now + 25.0 + (h % 20) as f32;
            // A station first, if one has come free (or its markers loaded since).
            let cands = prefer_desk(&stations, pop.stations_of(loc, &stations), pop.npcs[n].kind);
            if let Some(place) = stations.claim(&cands, Holder::Named(n), hash(&pop.npcs[n].id, loc as u64)) {
                let (p, yaw) = stations.slot_pose(place.0, place.1);
                pop.state[n].station = Some(place);
                pop.state[n].to = p;
                pop.stats.stations_taken += 1;
                brain.go(p, yaw, settings.world.as_deref(), &room_graph, feet);
                brain.goal_loc = Some(loc);
                continue;
            }
            // rc183: already in a conversation: stay in it.
            if stay_put() && loose.iter().any(|(j, p)| *j != n && p.distance(feet) < tuning::TALK_GROUP.get()) {
                continue;
            }
            let partner = loose
                .iter()
                .filter(|(j, p)| *j != n && p.distance(feet) < 12.0 && p.distance(feet) > 1.6)
                .min_by(|a, b| a.1.distance(feet).total_cmp(&b.1.distance(feet)));
            // rc183 ([`stay_put`]): nobody to join: stand where they are.
            if stay_put() && partner.is_none() {
                continue;
            }
            let (to, face) = match partner {
                Some((j, p)) if stay_put() || !h.is_multiple_of(3) => {
                    let dir = (feet - *p).with_y(0.0).normalize_or(Vec3::X);
                    // W02: a free place beside the partner (nobody standing inside another).
                    let others: Vec<Vec3> = loose.iter().filter(|(k, _)| *k != n && k != j).map(|(_, q)| *q).collect();
                    let to = join_spot(*p, dir, &others);
                    (to, f32::atan2(-(*p - to).x, -(*p - to).z))
                }
                _ => {
                    let l = &pop.locs[loc];
                    let r = l.vol.map_or(l.radius, |v| v.half.min_element()).clamp(1.5, 10.0);
                    let a = (h % 3600) as f32 / 3600.0 * std::f32::consts::TAU;
                    let to = l.feet + Vec3::new(a.cos(), 0.0, a.sin()) * (((h >> 16) % 1000) as f32 / 1000.0).sqrt() * r;
                    (to, f32::atan2(-(to - feet).x, -(to - feet).z))
                }
            };
            brain.go(to, face, settings.world.as_deref(), &room_graph, feet);
            brain.goal_loc = Some(loc);
            continue;
        }
        // The place's station markers not loaded yet: wait for them (at most
        // `npc.crowd_station_wait_secs`) rather than settle for a chat in the open for good.
        let centre = pop.locs[loc].vol.map_or(pop.locs[loc].feet, |v| v.center);
        if let Some(w) = settings.world.as_deref()
            && !stations.settled_at(w, centre)
            && now - *waiting.entry(n).or_insert(now) < tuning::CROWD_STATION_WAIT_SECS.get()
        {
            continue;
        }
        waiting.remove(&n);
        pop.state[n].station_tried = true;
        let cands = prefer_desk(&stations, pop.stations_of(loc, &stations), pop.npcs[n].kind);
        if let Some(place) = stations.claim(&cands, Holder::Named(n), hash(&pop.npcs[n].id, loc as u64)) {
            let (p, yaw) = stations.slot_pose(place.0, place.1);
            pop.state[n].station = Some(place);
            pop.state[n].to = p;
            pop.stats.stations_taken += 1;
            brain.go(p, yaw, settings.world.as_deref(), &room_graph, feet);
            brain.goal_loc = Some(loc);
        }
    }
}

/// World collision changed (regions streamed in or out): ground samples may be stale.
fn invalidate_nav_cache(time: Res<Time<Real>>, mut next: Local<f32>, mut last: Local<usize>, wc: Option<Res<WorldCollision>>, mut cache: ResMut<nav::NavCache>) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 1.0;
    let Some(wc) = wc else { return };
    let (_, _, colliders) = wc.summary();
    if colliders != *last {
        *last = colliders;
        cache.clear();
    }
}

/// Expansions per frame for all searches together (~2-4 ms).
const NAV_BUDGET: usize = 3000;

/// Starts and advances path searches (time-sliced).
fn plan_paths(
    time: Res<Time<Real>>,
    mut pop: ResMut<Population>,
    mut cache: ResMut<nav::NavCache>,
    spatial: SpatialQuery,
    characters: Query<Entity, With<Character>>,
    flights: Res<FlightGround>,
    mut q: Query<(&Position, &mut NpcBrain)>,
) {
    let now = time.elapsed_secs();
    // rc94: the flights are ground at any phase (`npc_stairs`): the live stair colliders out of the
    // queries, every flight's parts in as the cache's extra ground.
    let stair_rule = crate::npc_stairs::enabled();
    let filter = if stair_rule {
        cache.set_extra(flights.extra());
        flights.filter(characters.iter())
    } else {
        SpatialQueryFilter::from_excluded_entities(characters.iter().collect::<Vec<_>>())
    };
    let mut budget = NAV_BUDGET;
    for (pos, mut brain) in &mut q {
        if budget == 0 {
            break;
        }
        let feet = pos.0 - Vec3::Y * FLOAT_HEIGHT;
        if brain.needs_path && pop.npcs[brain.idx].kind == NpcKind::Ghost {
            // Ghosts need no path: they glide straight to the goal, through walls ([`glide_ghosts`]).
            // Its floor when there is one near; none = an interior we don't have (in they go on arrival).
            brain.needs_path = false;
            let (goal, indoor) = match nav::snap_to_ground(&spatial, &filter, brain.goal, 2.5) {
                Some(g) => (g, false),
                None => (brain.goal, true),
            };
            brain.legs.clear();
            (brain.goal, brain.target, brain.indoor) = (goal, goal, indoor);
            brain.path = vec![goal];
            (brain.wp, brain.complete, brain.search) = (0, true, None);
            continue;
        }
        if brain.needs_path {
            brain.needs_path = false;
            // The leg's target on real ground; none within 2.5 m = an interior we don't
            // have. Only meaningful on the final leg (room-graph doorways always have
            // floor) — an intermediate leg's "indoor" would otherwise wrongly trigger
            // the final arrival's go-inside handling mid-route.
            let (mut target, indoor) = match nav::snap_to_ground(&spatial, &filter, brain.target, 2.5) {
                Some(g) => (g, false),
                None => (brain.target, true),
            };
            // rc94: a place to stand in the Grand Staircase is real floor, off the flights and
            // rails (a seat or a station is HL's own spot).
            let placed = pop.state[brain.idx].seat.is_some() || pop.state[brain.idx].station.is_some();
            if stair_rule && !indoor && brain.legs.is_empty() && !placed && let Some(ok) = crate::npc_stairs::nearest_ok(&spatial, &filter, &flights, target, 3.0) {
                target = ok;
            }
            brain.target = target;
            if brain.legs.is_empty() {
                brain.goal = target;
                brain.indoor = indoor;
            } else {
                brain.indoor = false;
            }
            brain.search = Some(nav::Search::new(feet, target));
            brain.search_started = now;
        }
        let Some(search) = brain.search.as_mut() else { continue };
        let t0 = std::time::Instant::now();
        let slice = budget.min(1500);
        let before = search.expansions;
        let done = search.step(&mut cache, &spatial, &filter, slice);
        budget = budget.saturating_sub((search.expansions - before).max(1));
        pop.stats.path_ms += t0.elapsed().as_secs_f32() * 1000.0;
        let Some(path) = done else { continue };
        brain.search = None;
        let wall = now - brain.search_started;
        let st = &mut pop.stats;
        st.paths += 1;
        st.paths_complete += path.complete as u32;
        st.path_ms_max = st.path_ms_max.max(wall * 1000.0);
        let name = pop.npcs[brain.idx].name.clone();
        let r = path.rejects;
        let leg = if brain.legs.is_empty() { String::new() } else { format!(" (leg, {} to go)", brain.legs.len()) };
        if path.complete {
            debug!(
                "npc {name}: path{leg} {} waypoints, {} expansions over {wall:.2} s; from ({:.1}, {:.1}, {:.1}) via {:.1?}",
                path.points.len(),
                path.expansions,
                feet.x,
                feet.y,
                feet.z,
                &path.points[..path.points.len().min(4)]
            );
        } else if brain.indoor {
            info!(
                "npc {name}: goal is indoors (no floor in the world export); walking to its doorway, {:.0} m short ({} expansions)",
                path.short_m, path.expansions
            );
            if let (Some(loc), Some(end)) = (brain.goal_loc, path.points.last()) {
                pop.doors.entry(loc).or_insert(*end);
            }
        } else {
            info!(
                "npc {name}: no full path ({} expansions over {wall:.2} s; rejects: no ground {}, steep {}, step {}, blocked {}); walking to the closest point, {:.0} m short",
                path.expansions, r.no_ground, r.steep, r.step, r.blocked, path.short_m
            );
        }
        if !path.complete && !brain.indoor && path.expansions < 60 && path.short_m > 5.0 {
            brain.island = true;
        }
        brain.path = path.points;
        brain.complete = path.complete;
        brain.wp = 0;
        brain.best = f32::INFINITY;
        brain.best_at = now;
    }
}
/// Follows the path through `PlayerInput`; arrival, stuck handling, warps.
fn steer(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut pop: ResMut<Population>,
    mut stalls: ResMut<NpcStalls>,
    mut q: Query<(Entity, &mut Position, &mut Transform, &mut LinearVelocity, &mut PlayerInput, &mut NpcBrain, &Locomotion, &mut Seated)>,
    players: Query<&Position, (With<crate::ServerPlayer>, Without<NpcBrain>)>,
    flights: Res<FlightGround>,
    mut stair_waits: Local<HashMap<Entity, f32>>,
    mut taken_waits: Local<HashMap<Entity, f32>>,
) {
    let now = time.elapsed_secs();
    let stair_rule = crate::npc_stairs::enabled();
    stair_waits.retain(|e, _| q.contains(*e));
    taken_waits.retain(|e, _| q.contains(*e));
    // Players named walkers make way for (`OPENHL_NPC_YIELD=0`: none).
    let player_feet: Vec<Vec3> = if named_yield() { players.iter().map(|p| p.0 - Vec3::Y * FLOAT_HEIGHT).collect() } else { vec![] };
    // trailer2: every other NPC a walker keeps out of (`nav::separate`): named bodies and the crowd.
    let npc_feet: Vec<(Vec3, u64)> = if npc_separation() { npc_bodies(q.iter().map(|(e, p, ..)| (e, p.0)), &pop) } else { vec![] };
    // W02 walking together: friends (one clique) walking to the same goal, (clique, goal, feet).
    let walking: Vec<(u64, Vec3, Vec3, usize)> = q
        .iter()
        .filter(|(.., b, _, _)| !b.arrived && !b.path.is_empty())
        .map(|(_, p, _, _, _, b, ..)| (pop.npcs[b.idx].friends, b.goal, p.0 - Vec3::Y * FLOAT_HEIGHT, b.idx))
        .filter(|(f, ..)| *f != 0)
        .collect();
    let walkers: Vec<(u64, Vec3, Vec3)> = walking.iter().map(|w| (w.0, w.1, w.2)).collect();
    for (me, mut pos, mut tf, mut vel, mut input, mut brain, loco, mut seated) in &mut q {
        let feet = pos.0 - Vec3::Y * FLOAT_HEIGHT;
        let mut next = PlayerInput { seq: input.seq, yaw: input.yaw, ..default() };
        // Seated the moment the body has arrived at a claimed seat or a seated station; stood
        // back up the instant it hasn't. The anim state machine plays enter/loop/exit off this edge.
        let s = &pop.state[brain.idx];
        let mut want_seated = brain.arrived && (s.seat.is_some() || (s.station.is_some() && s.task.seated()));
        // Polish seat validation (`crate::seats::sit_point`): sit only on the seat itself — a path that
        // ended short of it puts the body on it, too far and it stands (never seated in the open).
        if want_seated && !seated.0 {
            match crate::seats::sit_point(feet, s.to, crate::seats::validate_on()) {
                Some(p) if p != feet => {
                    pos.0 = p + Vec3::Y * FLOAT_HEIGHT;
                    tf.translation = pos.0;
                    vel.0 = Vec3::ZERO;
                }
                Some(_) => {}
                None => want_seated = false,
            }
        }
        if seated.0 != want_seated {
            seated.0 = want_seated;
            // Round 2: a seated body is held at its seat point. Its capsule is a tnua float
            // controller, whose ground ray met the bench collider under it and lifted the body
            // `FLOAT_HEIGHT` above the bench top: 0.43-0.50 m above the seat clip's root (the
            // polish pass's unidentified "0.50 m off its seat"). With the rigid body disabled
            // nothing moves it until it stands up (`OPENHL_NPC_SEAT_PIN=0` off).
            if seat_pin() {
                if want_seated {
                    commands.entity(me).try_insert(RigidBodyDisabled);
                } else {
                    commands.entity(me).try_remove::<RigidBodyDisabled>();
                }
            }
        }
        if brain.arrived || brain.needs_path || brain.search.is_some() {
            if brain.arrived {
                next.yaw = brain.face_yaw;
                // Face the way the location faces (tnua turns an aiming body to `yaw`).
                next.aim = true;
            }
        } else if let Some(&wp) = brain.path.get(brain.wp) {
            let flat = (wp - feet).with_y(0.0);
            let d = flat.length();
            let last = brain.wp + 1 == brain.path.len();
            // W01: on the same storey too. Spiral stairs stack turns over one footprint, and a
            // flat-only test 'reached' the waypoints of the turn overhead, leaving the body
            // walking at a point 4-5 m above it until the watchdog warped it (polish v7 run4).
            // A waypoint where the next leg climbs or drops (a stair flight's foot or head) is
            // met closely: on a switchback, cutting the landing put bodies on the wrong side of
            // the wall between flights, walking down the lower one into it (polish v7 diag2).
            let turn_to_stairs = brain.path.get(brain.wp + 1).is_some_and(|n| (n.y - wp.y).abs() > tuning::STAIR_LEG_RISE.get());
            if waypoint_reached(d, wp.y - feet.y, last, turn_to_stairs) {
                brain.wp += 1;
                brain.best = f32::INFINITY;
                brain.best_at = now;
            } else {
                // W02: with friends heading the same way, walk with them: nobody jogs off, and
                // whoever is ahead waits (watchdog paused) until the last one catches up.
                let pace = group_pace(pop.npcs[brain.idx].friends, brain.goal, feet, &walkers);
                // ... side by side: each aims off the path by its place in the group, closing up near
                // a waypoint (and on stairs) so the waypoint is still reached.
                let mut aim = flat;
                if pace != GroupPace::Alone && !turn_to_stairs && d > tuning::WALK_GROUP_CLOSE_UP_M.get() && (wp.y - feet.y).abs() < 0.3 {
                    let off = side_slot(pop.npcs[brain.idx].friends, brain.goal, feet, brain.idx, &walking);
                    let dir = flat / d;
                    aim = flat + Vec3::new(-dir.z, 0.0, dir.x) * off;
                }
                // ... and out of every other NPC (not on a stair flight, nor in the last stretch to
                // its own spot, which it must reach: a seat beside seated neighbours).
                let mut pace_apart = 1.0;
                if !npc_feet.is_empty() && !turn_to_stairs && !(last && d < 1.5) {
                    let apart = nav::separate(feet, aim, named_key(me), &npc_feet, |_| true);
                    aim = apart.dir * aim.length();
                    pace_apart = apart.speed;
                }
                next.yaw = f32::atan2(-aim.x, -aim.z);
                next.move_dir = Vec2::Y * pace_apart;
                // Make way: a player in the corridor ahead is passed with a sidestep, one standing on
                // the waypoint is waited for (the crowd's rule, `nav::yield_to_bodies`).
                let mut yielding = false;
                let mut taken = false;
                if !player_feet.is_empty() {
                    let y = nav::yield_to_bodies(feet, feet + aim.normalize_or_zero() * d.min(4.0), &player_feet);
                    if y.yielding {
                        yielding = true;
                        if y.speed <= 0.0 {
                            next.move_dir = Vec2::ZERO;
                            taken = true;
                        } else {
                            next.yaw = f32::atan2(-y.dir.x, -y.dir.z);
                        }
                    }
                }
                // rc94: in the Grand Staircase a player standing on a waypoint on the way (a flight's
                // foot) is waited for at most `npc.stair_wait_secs`, then that waypoint is given up and
                // the next one taken (passing the player): the walker would otherwise stand on the
                // flight, holding it built, for as long as the player stays (after8 audit: 42 s).
                if taken && stair_rule && !last && flights.in_volume(feet) {
                    let since = *taken_waits.entry(me).or_insert(now);
                    if now - since > tuning::STAIR_WAIT_SECS.get() {
                        taken_waits.remove(&me);
                        brain.wp += 1;
                        brain.best = f32::INFINITY;
                        brain.best_at = now;
                    }
                } else {
                    taken_waits.remove(&me);
                }
                // Jog when far from the goal (late for class), walk the last stretch. Ghosts glide.
                let remaining = feet.distance(brain.goal);
                next.walk = remaining < 25.0 || pop.npcs[brain.idx].kind == NpcKind::Ghost;
                if pace != GroupPace::Alone || yielding {
                    next.walk = true;
                }
                // rc94: the next step is onto a flight that is not standing yet: wait for it (being
                // this close, the body is building it: `ambient::drive_staircases`); re-plan if it
                // never stands.
                let mut stair_wait = false;
                if stair_rule && let Some(fi) = flights.blocking(feet, feet + flat / d.max(1e-3) * 0.6) {
                    let since = *stair_waits.entry(me).or_insert(now);
                    if now - since < tuning::STAIR_WAIT_SECS.get() {
                        stair_wait = true;
                    } else {
                        info!("npc {}: flight {fi} never stood up after {:.0} s; re-planning", pop.npcs[brain.idx].name, now - since);
                        stair_waits.remove(&me);
                        brain.needs_path = true;
                    }
                } else {
                    stair_waits.remove(&me);
                }
                if pace == GroupPace::Wait || (yielding && next.move_dir == Vec2::ZERO) || stair_wait {
                    next.move_dir = Vec2::ZERO;
                    brain.best_at = now;
                } else if d < brain.best - 0.25 {
                    brain.best = d;
                    brain.best_at = now;
                } else if now - brain.best_at > 3.0 {
                    // No progress: re-plan, then warp past it.
                    brain.repaths += 1;
                    let name = &pop.npcs[brain.idx].name;
                    if brain.repaths <= 2 {
                        // W01 diagnostics: what the body is doing when it stalls (`log_stalls` adds
                        // what its capsule meets toward the waypoint).
                        let msg = format!(
                            "npc {name}: stuck at ({:.1}, {:.1}, {:.1}); re-planning (waypoint ({:.1}, {:.1}, {:.1}) {d:.1} m, speed {:.2}, vy {:.2}, grounded {}, mode {:?}",
                            feet.x, feet.y, feet.z, wp.x, wp.y, wp.z, loco.ground_speed, loco.vertical_speed, loco.grounded, loco.mode
                        );
                        stalls.0.push((me, flat, msg));
                        brain.needs_path = true;
                    } else if stair_rule && flights.flight_ground(wp, 0.3, 0.3).is_some_and(|(_, fi)| !flights.standable(fi)) {
                        // rc94: never put a body on a flight that is not standing.
                        info!("npc {name}: stuck again; the next waypoint is on a flight that is apart: re-planning");
                        brain.needs_path = true;
                        brain.repaths = 0;
                    } else {
                        info!("npc {name}: stuck again; warping to the next waypoint");
                        pos.0 = wp + Vec3::Y * (FLOAT_HEIGHT + 0.05);
                        tf.translation = pos.0;
                        vel.0 = Vec3::ZERO;
                        pop.stats.warps += 1;
                        brain.wp += 1;
                        brain.repaths = 0;
                    }
                    brain.best = f32::INFINITY;
                    brain.best_at = now;
                }
            }
        } else {
            // End of the path (this leg of the route).
            let short = feet.distance(brain.target);
            if !brain.legs.is_empty() {
                // An intermediate room-graph doorway: on to the next leg.
                if !brain.complete && short > 3.0 {
                    // The grid couldn't quite reach the doorway (stairs, a tight frame):
                    // step through it so a hard room-graph crossing doesn't stall the route.
                    pos.0 = brain.target + Vec3::Y * (FLOAT_HEIGHT + 0.05);
                    tf.translation = pos.0;
                    vel.0 = Vec3::ZERO;
                    pop.stats.warps += 1;
                }
                brain.target = brain.legs.pop().unwrap();
                brain.needs_path = true;
                continue;
            }
            // rc183: a classroom seat within reach is sat on (`steer`'s seat snap), not gone "inside"
            // in front of the player a metre from it ([`stay_inside`]).
            let seat_in_reach = stay_inside() && pop.state[brain.idx].seat.is_some() && short <= crate::seats::SIT_SNAP_M;
            if brain.indoor && !brain.complete && !seat_in_reach {
                // At the doorway of an interior we don't have: in they go.
                brain.inside = true;
                brain.arrived = true;
                continue;
            }
            if !brain.complete && short > 2.0 {
                // The grid couldn't reach it (door, gap, unloaded area): warp the rest.
                info!("npc {}: warping the last {short:.0} m", pop.npcs[brain.idx].name);
                pos.0 = brain.goal + Vec3::Y * (FLOAT_HEIGHT + 0.05);
                tf.translation = pos.0;
                vel.0 = Vec3::ZERO;
                pop.stats.warps += 1;
            }
            brain.arrived = true;
            pop.stats.arrivals += 1;
            let n = brain.idx;
            debug!("npc {}: arrived for {}", pop.npcs[n].name, pop.activity(n));
        }
        if next.move_dir != input.move_dir || next.yaw != input.yaw || next.walk != input.walk || next.aim != input.aim {
            next.seq = input.seq.wrapping_add(1);
            *input = next;
        }
    }
}

/// What each body is doing where it stands (HL's station task, or its activity's), replicated
/// as `Npc::task` for the client's clips.
fn npc_tasks(time: Res<Time<Real>>, mut next: Local<f32>, mut pop: ResMut<Population>, stations: Res<Stations>, mut q: Query<(&Position, &mut NpcBrain, &mut Npc, Option<&Seated>)>) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 0.5;
    let in_place = task_in_place();
    let spots: Vec<Vec3> = q.iter().filter(|(_, b, ..)| b.arrived).map(|(p, ..)| p.0).collect();
    for (pos, mut brain, mut npc, seated) in &mut q {
        let n = brain.idx;
        let s = &pop.state[n];
        let h = hash(&pop.npcs[n].id, 17);
        let company = spots.iter().filter(|p| p.distance(pos.0) < tuning::TALK_GROUP.get()).count() > 1;
        let task = if pop.npcs[n].kind == NpcKind::Ghost {
            // Standing ghosts gesture at whoever is near (HL's ghost idle breaks).
            match (brain.arrived, company) {
                (false, _) => NpcTask::Drift,
                (true, true) => NpcTask::Talk,
                (true, false) => NpcTask::Idle,
            }
        } else if brain.flinch_until > now {
            // Round 2: startled by a spell (the client plays HL's reaction clip), not moved yet.
            NpcTask::React
        } else if !brain.arrived || brain.react_back.is_some() {
            NpcTask::Idle
        } else if s.seat.is_some() && (!in_place || seated.is_some_and(|x| x.0)) {
            // rc184 (`seats::class_seats_on`): HL's forward-authored desk clip for every classroom seat;
            // the plain seat pose `sit_loop` is authored turned round (students knelt at their chairs).
            if h.is_multiple_of(3) || crate::seats::class_seats_on() { NpcTask::Read } else { NpcTask::Sit }
        } else if let Some((i, _)) = s.station
            && (!in_place || station_task_here(stations.all.get(i).map_or(NpcTask::Idle, |st| st.task), pos.0 - Vec3::Y * FLOAT_HEIGHT, s.to, seated.is_some_and(|x| x.0)))
        {
            stations.all.get(i).map_or(NpcTask::Idle, |st| st.task)
        } else if in_place {
            // rc183: no station (or not at it): a conversation with someone within `npc.talk_group`,
            // else HL's `Observe` — standing, idle breaks and glances on the client.
            if company { NpcTask::Talk } else { NpcTask::Idle }
        } else {
            match &s.doing {
                // Standing in class without a desk: following the lesson.
                Doing::At { act: Act::Class, .. } => NpcTask::Browse,
                // Someone to talk to within `npc.talk_group` (2.5 m): a conversation; else looking around until the
                // next stroll (`use_stations`) — never a bare idle in the open.
                _ => {
                    if company { NpcTask::Talk } else { NpcTask::Browse }
                }
            }
        };
        // W02: a standing conversation turns into its circle (pairs face each other, threes and
        // fours face the middle) instead of whichever way each member arrived.
        if task == NpcTask::Talk
            && s.station.is_none()
            && s.seat.is_none()
            && let Some(yaw) = talk_face(pos.0, &spots)
        {
            let d = (yaw - brain.face_yaw + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI;
            if d.abs() > tuning::TALK_FACE_HYSTERESIS.get() {
                brain.face_yaw = yaw;
            }
        }
        pop.state[n].task = task;
        if npc.task != task {
            npc.task = task;
        }
    }
}

// ---------------------------------------------------------------------------
// Crowds (seat fillers)
// ---------------------------------------------------------------------------

/// W02: how a walker paces itself against its clique (see [`group_pace`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum GroupPace {
    /// No friend walking to the same goal nearby.
    Alone,
    /// With friends: walk.
    With,
    /// Ahead of a friend by more than `WALK_GROUP_LEAD`: stop until they catch up.
    Wait,
}

/// W02: a walker (`friends` clique, heading for `goal`, at `feet`) among `walkers` (clique,
/// goal, feet) of everyone walking. Friends count when they go to the same goal (within 1 m)
/// and are within `WALK_GROUP_RANGE`; "ahead" compares the straight distance to the goal.
fn group_pace(friends: u64, goal: Vec3, feet: Vec3, walkers: &[(u64, Vec3, Vec3)]) -> GroupPace {
    if friends == 0 {
        return GroupPace::Alone;
    }
    let range = tuning::WALK_GROUP_RANGE.get();
    let mine = feet.distance(goal);
    let mut furthest: Option<f32> = None;
    for (f, g, p) in walkers {
        if *f != friends || g.distance(goal) > 1.0 || *p == feet || p.distance(feet) > range {
            continue;
        }
        let theirs = p.distance(goal);
        furthest = Some(furthest.map_or(theirs, |x: f32| x.max(theirs)));
    }
    match furthest {
        None => GroupPace::Alone,
        Some(behind) if mine < behind - tuning::WALK_GROUP_LEAD.get() => GroupPace::Wait,
        Some(_) => GroupPace::With,
    }
}

/// Side by side (docs/design/living-npcs.md): how far to the right of its path walker `me` (population
/// index) aims among its friends walking with it — clique `friends`, same goal, within
/// `npc.walk_group_range` — by its place in the group (index order, the same for every member):
/// a pair at ±half `npc.walk_group_spacing`, three at -1, 0, +1 spacing. 0 alone.
fn side_slot(friends: u64, goal: Vec3, feet: Vec3, me: usize, walking: &[(u64, Vec3, Vec3, usize)]) -> f32 {
    if friends == 0 {
        return 0.0;
    }
    let range = tuning::WALK_GROUP_RANGE.get();
    let mut ids: Vec<usize> = walking.iter().filter(|(f, g, p, _)| *f == friends && g.distance(goal) <= 1.0 && p.distance(feet) <= range).map(|w| w.3).collect();
    ids.push(me);
    ids.sort_unstable();
    ids.dedup();
    if ids.len() < 2 {
        return 0.0;
    }
    let rank = ids.iter().position(|&i| i == me).unwrap_or(0) as f32;
    (rank - (ids.len() - 1) as f32 * 0.5) * tuning::WALK_GROUP_SPACING.get()
}

/// W01 diagnostics: stalls `steer` saw this frame (body, flat direction to its waypoint, message).
#[derive(Resource, Default)]
pub struct NpcStalls(Vec<(Entity, Vec3, String)>);

/// Logs each stall with what the body's capsule meets 0.4 m toward its waypoint (height of the
/// contact above the feet and its normal): a riser, a rail, the underside of a flight.
fn log_stalls(spatial: SpatialQuery, mut stalls: ResMut<NpcStalls>, q: Query<(&Position, &Rotation, Option<&Collider>)>) {
    for (e, flat, msg) in stalls.0.drain(..) {
        let Ok((pos, rot, shape)) = q.get(e) else { continue };
        let feet = pos.0 - Vec3::Y * FLOAT_HEIGHT;
        let hit = shape.zip(Dir3::new(flat).ok()).and_then(|(shape, dir)| {
            let cfg = ShapeCastConfig { max_distance: tuning::STALL_PROBE.get(), ignore_origin_penetration: true, ..default() };
            spatial.cast_shape(shape, pos.0, rot.0, dir, &cfg, &SpatialQueryFilter::from_excluded_entities([e]))
        });
        let ahead = hit.map_or("clear".to_owned(), |h| {
            format!("hit at {:.2} m, {:+.2} m above the feet, normal ({:.2}, {:.2}, {:.2})", h.distance, h.point1.y - feet.y, h.normal1.x, h.normal1.y, h.normal1.z)
        });
        info!("{msg}; ahead {ahead})");
    }
}

/// Steering has reached waypoint `wp`: within 0.7 m flat (0.5 m for the path's last, 0.3 m
/// where the next leg is a stair flight) and on the body's storey (`dy` = waypoint minus feet).
fn waypoint_reached(flat: f32, dy: f32, last: bool, stairs_next: bool) -> bool {
    let reach = if stairs_next {
        tuning::WAYPOINT_REACH_STAIRS.get()
    } else if last {
        tuning::WAYPOINT_REACH_LAST.get()
    } else {
        tuning::WAYPOINT_REACH.get()
    };
    flat < reach && dy.abs() < tuning::WAYPOINT_SAME_STOREY.get()
}

/// W02: where a joiner stands beside `partner` (1.1 m out, coming from `dir`): the first of
/// the arrival side and 60/120 degree turns around the partner with nobody within 0.9 m.
fn join_spot(partner: Vec3, dir: Vec3, others: &[Vec3]) -> Vec3 {
    let mut first = None;
    for a in tuning::JOIN_ANGLES_DEG.get() {
        let to = partner + Quat::from_rotation_y(a.to_radians()) * dir * tuning::JOIN_DISTANCE.get();
        first.get_or_insert(to);
        if others.iter().all(|q| q.with_y(0.0).distance(to.with_y(0.0)) > tuning::JOIN_CLEARANCE.get()) {
            return to;
        }
    }
    first.unwrap_or(partner)
}

/// W02: the yaw that faces a standing conversation's middle: the centroid of the bodies within
/// 2.5 m (`spots` includes `me`). `None` alone or when the middle is underfoot.
fn talk_face(me: Vec3, spots: &[Vec3]) -> Option<f32> {
    let group: Vec<Vec3> = spots.iter().copied().filter(|p| p.distance(me) < tuning::TALK_GROUP.get()).collect();
    if group.len() < 2 {
        return None;
    }
    let mid = group.iter().copied().sum::<Vec3>() / group.len() as f32;
    let d = (mid - me).with_y(0.0);
    (d.length() > tuning::TALK_FACE_MIN.get()).then(|| f32::atan2(-d.x, -d.z))
}

/// Is the body at `b` in plain view from the player at `a` (both body centres; characters don't
/// block)?
fn in_sight(spatial: &SpatialQuery, filter: &SpatialQueryFilter, a: Vec3, b: Vec3) -> bool {
    let (from, to) = (a + Vec3::Y * 0.6, b + Vec3::Y * 0.35);
    let d = to - from;
    let Ok(dir) = Dir3::new(d) else { return true };
    spatial.cast_ray(from, dir, d.length(), true, filter).is_none()
}

fn crowd_member_id(row: &CrowdRow, i: u16) -> String {
    format!("SF:{}:{i}", row.key)
}

/// Fills seat-filler rows near players and empties the rest (twice a second).
fn crowd(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    clock: Res<GameClock>,
    timeline: Res<LocalTimeline>,
    settings: Res<ServerSettings>,
    rooms: Res<CellRooms>,
    mut pop: ResMut<Population>,
    mut stations: ResMut<Stations>,
    spatial: SpatialQuery,
    players: Query<(&Position, &ServerPlayer, Option<&Locomotion>, Option<&LinearVelocity>, Option<&shared::net::PlayerWorld>), With<Character>>,
    characters: Query<Entity, With<Character>>,
    mut waiting: Local<HashMap<usize, f32>>,
    flights: Res<FlightGround>,
    // Spots refused until a time; and when each row was last in someone's reach.
    mut memo: Local<(HashMap<(usize, u16), f32>, HashMap<usize, f32>)>,
    looks: Query<(&Position, &Appearance, &Npc)>,
) {
    let (refused, kept) = &mut *memo;
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 0.5;
    let stair_rule = crate::npc_stairs::enabled();
    refused.retain(|_, until| now < *until);
    let pop = &mut *pop;
    // rc183: faces already in the world (and spawned this pass), for distinct crowd looks; and where
    // every NPC body stands (feet), so no crowd member is put down inside another body.
    let mut faces: Vec<(Vec3, u64)> = if distinct_looks() { looks.iter().map(|(p, a, n)| (p.0, look_key(n.look.as_deref(), a))).collect() } else { vec![] };
    let mut occupied: Vec<Vec3> = if crate::stations::places_exclusive() { looks.iter().map(|(p, ..)| p.0 - Vec3::Y * FLOAT_HEIGHT).collect() } else { vec![] };
    // Ghost spawners (BP_GhostSpawner_C) found so far: one roaming ghost each, at all hours.
    let spawners: Vec<(String, Vec3)> = stations.all.iter().filter(|s| s.kind == "ghost_spawner").map(|s| (s.id.clone(), s.pos)).collect();
    if spawners.len() > pop.spawners_seen {
        for (id, p) in &spawners[pop.spawners_seen..] {
            pop.crowd_rows.push(CrowdRow {
                key: id.clone(),
                subtype: "GhostSpawner".into(),
                loc: None,
                center: *p,
                radius: 8.0,
                start: 0,
                end: 2400,
                kind: NpcKind::Ghost,
                female: None,
                house: None,
                count: 1,
                fill_m: 40.0,
                activity: "Haunt".into(),
                wander: true,
                exposed: false,
                indoor_village: false,
            });
        }
        pop.spawners_seen = spawners.len();
    }
    let eyes: Vec<Vec3> = players.iter().filter(|(_, sp, .., w)| sp.placed && overland_eye(*w)).map(|(p, ..)| p.0).collect();
    // As in `embody`: players flying past pull no new crowd in; those on foot or hovering do.
    let ground_eyes: Vec<Vec3> = players.iter().filter(|(_, sp, l, v, w)| sp.placed && !passing_by(*l, *v) && overland_eye(*w)).map(|(p, ..)| p.0).collect();
    let hhmm = clock.hhmm();
    let dist = |r: &CrowdRow| eyes.iter().map(|e| (e.distance(r.center) - r.radius * 0.5).max(0.0)).fold(f32::INFINITY, f32::min);
    let ground_dist = |r: &CrowdRow| ground_eyes.iter().map(|e| (e.distance(r.center) - r.radius * 0.5).max(0.0)).fold(f32::INFINITY, f32::min);
    let filter = if stair_rule { flights.filter(characters.iter()) } else { SpatialQueryFilter::from_excluded_entities(characters.iter().collect::<Vec<_>>()) };
    // A row is in reach within its fill distance, or (in plain view of a player) from `npc.fill_seen_m`:
    // its crowd is there before the player is close enough to see anyone arrive.
    let seen_m = tuning::FILL_SEEN_M.get();
    // In view: a clear line to the row's middle (at chest and above head height) or to one of four
    // spots half its radius out — one pillar or table in the way does not hide a whole crowd.
    let in_view = |r: &CrowdRow, from: &[Vec3]| {
        let h = r.radius * 0.5;
        let spots = [Vec3::Y * 0.3, Vec3::Y * 1.6, Vec3::new(h, 0.3, 0.0), Vec3::new(-h, 0.3, 0.0), Vec3::new(0.0, 0.3, h), Vec3::new(0.0, 0.3, -h)];
        from.iter().any(|eye| (eye.distance(r.center) - h).max(0.0) < seen_m && spots.iter().any(|o| in_sight(&spatial, &filter, *eye, r.center + Vec3::Y * FLOAT_HEIGHT + *o)))
    };
    let reach: Vec<bool> = pop.crowd_rows.iter().map(|r| window(r.start, r.end, hhmm) && (ground_dist(r) < r.fill_m || (ground_dist(r) < seen_m && in_view(r, &ground_eyes)))).collect();
    // Rows to keep filled: in reach of anyone (flying past included), and `npc.crowd_linger_secs` after.
    for (ri, r) in pop.crowd_rows.iter().enumerate() {
        if reach[ri] || dist(r) < r.fill_m * 1.25 || (dist(r) < seen_m && in_view(r, &eyes)) {
            kept.insert(ri, now);
        }
    }
    kept.retain(|_, at| now - *at < tuning::CROWD_LINGER_SECS.get().max(1.0) + 600.0);
    // Empty rows that are out of everyone's range, or out of their hours. A member that should go
    // while a player is still around stays as long as that player can see it: nobody vanishes in
    // plain view.
    let watched = |e: Entity| {
        looks.get(e).is_ok_and(|(p, ..)| eyes.iter().any(|eye| eye.distance(p.0) < tuning::WATCHED_M.get() && in_sight(&spatial, &filter, *eye, p.0)))
    };
    let mut drop = vec![];
    for (&(ri, i), b) in &pop.crowd {
        let r = &pop.crowd_rows[ri];
        let far = dist(r) > seen_m.max(r.fill_m) * 1.25;
        let unwanted = !window(r.start, r.end, hhmm) || i >= r.wanted(pop.rain) || kept.get(&ri).is_none_or(|at| now - *at > tuning::CROWD_LINGER_SECS.get());
        if far || (unwanted && !watched(b.entity)) {
            drop.push((ri, i, b.entity, b.place));
        }
    }
    for (ri, i, e, place) in drop {
        commands.entity(e).try_despawn();
        if let Some(p) = place {
            stations.release(p);
        }
        pop.crowd.remove(&(ri, i));
        pop.stats.crowd_removed += 1;
    }
    if eyes.is_empty() {
        return;
    }
    // Fill the nearest wanted rows first, a few bodies per pass.
    let mut wanted: Vec<(f32, usize)> = pop.crowd_rows.iter().enumerate().filter(|(i, _)| reach[*i]).map(|(i, r)| (ground_dist(r), i)).collect();
    wanted.sort_by(|a, b| a.0.total_cmp(&b.0));
    let tick = timeline.tick().0;
    let mut budget = 12;
    for (_, ri) in wanted {
        // A row with a location waits (up to `npc.crowd_station_wait_secs`) for the station markers
        // there to load: filled before, its members stood in circles and never sat down (living-npcs:
        // the Great Hall at dinner was all standing talkers).
        // rc184 (`stations::fill_ahead`): a place whose stations are already known fills now, and a
        // row that waited out the limit is not made to wait again (the wait restarted every 20 s:
        // one 12-body pass per 20 s).
        let row = &pop.crowd_rows[ri];
        let ahead = crate::stations::fill_ahead();
        let known = ahead && row.loc.is_some_and(|loc| !pop.stations_of(loc, &stations).is_empty());
        let waits = !row.wander && !known && row.loc.is_some() && settings.world.as_ref().is_some_and(|w| !stations.settled_at(w, row.center));
        if waits {
            let since = *waiting.entry(ri).or_insert(now);
            if now - since < tuning::CROWD_STATION_WAIT_SECS.get() {
                continue;
            }
            if !ahead {
                waiting.remove(&ri);
            }
        } else {
            waiting.remove(&ri);
        }
        for i in 0..pop.crowd_rows[ri].wanted(pop.rain) {
            if budget == 0 || pop.crowd.len() >= pop.max_crowd {
                return;
            }
            if pop.crowd.contains_key(&(ri, i)) || refused.contains_key(&(ri, i)) {
                continue;
            }
            let row = &pop.crowd_rows[ri];
            let id = crowd_member_id(row, i);
            let h = hash(&id, 1);
            // A station of the row's location, else a spot of its volume.
            let mut place = None;
            if !row.wander
                && let Some(loc) = row.loc
            {
                let cands = pop.stations_of(loc, &stations);
                place = stations.claim(&cands, Holder::Crowd(ri, i), h);
            }
            let (feet, yaw, task) = match place {
                Some((si, slot)) => {
                    let (p, yaw) = stations.slot_pose(si, slot);
                    // A seated place stays at HL's station point, the seat clip's root (polish seat validation,
                    // `crate::seats`): the ground ray from above it hit the bench top / desk first.
                    let seated_place = stations.all[si].task.seated() && crate::seats::validate_on();
                    let g = if seated_place { p } else { nav::snap_to_ground(&spatial, &filter, p, 0.5).filter(|g| (g.y - p.y).abs() < 0.45).unwrap_or(p) };
                    (g, yaw, stations.all[si].task)
                }
                None if row.wander => {
                    let a = (h % 3600) as f32 / 3600.0 * std::f32::consts::TAU;
                    let rr = ((h >> 16) % 1000) as f32 / 1000.0;
                    let p = row.center + Vec3::new(a.cos(), 0.0, a.sin()) * rr.sqrt() * row.radius * 0.8;
                    let Some(g) = nav::snap_to_ground(&spatial, &filter, p, 2.5) else { continue };
                    (g, ((h >> 24) % 628) as f32 / 100.0, NpcTask::Drift)
                }
                // No station: conversation circles of three (HL's crowds stand in groups talking,
                // never alone in the open), each member facing the circle's centre.
                None => {
                    let group = i / 3;
                    let gh = hash(&format!("{}:g{group}", row.key), 9);
                    let a = (gh % 3600) as f32 / 3600.0 * std::f32::consts::TAU;
                    let rr = ((gh >> 16) % 1000) as f32 / 1000.0;
                    let c = row.center + Vec3::new(a.cos(), 0.0, a.sin()) * rr.sqrt() * row.radius * 0.75;
                    let m = (i % 3) as f32 / 3.0 * std::f32::consts::TAU + a;
                    let p = c + Vec3::new(m.cos(), 0.0, m.sin()) * 0.65;
                    let Some(g) = nav::snap_to_ground(&spatial, &filter, p, 2.5) else { continue };
                    let face = f32::atan2(-(c - p).x, -(c - p).z);
                    (g, face, NpcTask::Talk)
                }
            };
            // rc94: in the Grand Staircase only on real floor: off the flights (built or not) and
            // their approaches, never on a rail's top or in geometry. A circle member takes the
            // nearest good floor; a standing station there is given up; tried again in 5 s.
            let feet = if row.wander || (place.is_some() && task.seated()) {
                feet
            } else {
                match crowd_spot(&spatial, &filter, stair_rule.then_some(&*flights), feet, place.is_some()) {
                    Some(f) => f,
                    None => {
                        if let Some(p) = place {
                            stations.release(p);
                        }
                        refused.insert((ri, i), now + 5.0);
                        continue;
                    }
                }
            };
            // rc183 (`OPENHL_NPC_PLACE_EXCLUSIVE`): never inside another body (a circle spot on a
            // station's place, a named NPC standing there); tried again in 5 s.
            if !row.wander && occupied.iter().any(|o| o.with_y(0.0).distance(feet.with_y(0.0)) < crate::stations::PLACE_CLEARANCE && (o.y - feet.y).abs() < 1.0) {
                if let Some(p) = place {
                    stations.release(p);
                }
                refused.insert((ri, i), now + 5.0);
                continue;
            }
            if crate::stations::places_exclusive() {
                occupied.push(feet);
            }
            let female = row.female.unwrap_or(h & 1 == 0);
            let house = row.house.unwrap_or(House::ALL[((h >> 4) % 4) as usize]);
            let look = (row.kind == NpcKind::Ghost).then(|| pop.crowd_ghost_look(&id, female));
            let name = format!("{} {}", row.subtype, i + 1);
            let seated = place.is_some() && task.seated();
            let body = feet + Vec3::Y * (FLOAT_HEIGHT + 0.05);
            let mut appearance = appearance_for(&id, female, house, row.kind);
            if distinct_looks() && row.kind != NpcKind::Ghost {
                // The least-repeated face among the neighbours, from a few re-rolls of the same capped variety.
                let near: Vec<u64> = faces.iter().filter(|(p, _)| p.distance(body) < TWIN_M).map(|f| f.1).collect();
                let twins = |a: &Appearance| near.iter().filter(|&&k| k == look_key(None, a)).count();
                let mut best = twins(&appearance);
                for k in 1..24 {
                    if best == 0 {
                        break;
                    }
                    let alt = appearance_for(&format!("{id}~{k}"), female, house, row.kind);
                    let t = twins(&alt);
                    if t < best {
                        (appearance, best) = (alt, t);
                    }
                }
                faces.push((body, look_key(None, &appearance)));
            }
            let rot = Quat::from_rotation_y(yaw);
            let cell = settings.world.as_ref().and_then(|w| w.cell_at(feet));
            let e = commands
                .spawn((
                    Name::new(format!("Crowd {name}")),
                    PlayerName(name),
                    Npc { character: id.clone(), activity: row.activity.clone(), kind: row.kind, task, look },
                    appearance,
                    Transform::from_translation(body).with_rotation(rot),
                    Position(body),
                    Rotation(rot),
                    LinearVelocity::ZERO,
                    NetLoco { tick, grounded: true, seated, ..default() },
                    CrowdMember { row: ri, i },
                    rooms.player_rooms(cell),
                    Replicate::to_clients(NetworkTarget::All),
                ))
                .id();
            let wander = row.wander;
            // Free-time standing members (at a station or in a conversation circle): a share of
            // them stroll between stations (their first move comes soon, so a street is already
            // moving when you arrive).
            let stroller = !wander && !task.seated() && row.activity == "FreeTime" && ((h >> 32) % 1000) as f32 / 1000.0 < tuning::CROWD_STROLL_SHARE.get();
            let next_pick = if stroller { now + 2.0 + (h % 11) as f32 } else { now + (h % 7) as f32 };
            pop.crowd.insert((ri, i), CrowdBody { entity: e, place, home: feet, pos: feet, target: feet, next_pick, wander, stroller, walk: None, react: None });
            pop.stats.crowd_spawned += 1;
            budget -= 1;
        }
    }
}

/// rc94: where a new standing crowd member goes, its grounded spot `feet` given. In the Grand
/// Staircase (`flights`, `OPENHL_NPC_STAIRS`) only real floor off the flights, rails and walls
/// (`npc_stairs::spot_ok`): a conversation-circle member takes the nearest such floor within 1.5 m,
/// a station there is refused (`None`). Without `flights`: `feet` as it is (rc93, which stood
/// members on a flight a player had built, or on a balustrade's top rail).
pub(crate) fn crowd_spot(spatial: &SpatialQuery, filter: &SpatialQueryFilter, flights: Option<&FlightGround>, feet: Vec3, station: bool) -> Option<Vec3> {
    let Some(fg) = flights else { return Some(feet) };
    if crate::npc_stairs::spot_ok(spatial, filter, fg, feet) {
        return Some(feet);
    }
    if station { None } else { crate::npc_stairs::nearest_ok(spatial, filter, fg, feet, 1.5) }
}

/// Wandering crowd bodies (ghosts) drift between points of their place, through walls if need
/// be — they are ghosts. Their state is re-stamped every frame they move (remote interpolation).
fn drift_crowd(
    time: Res<Time<Real>>,
    timeline: Res<LocalTimeline>,
    mut pop: ResMut<Population>,
    mut q: Query<(&CrowdMember, &mut Position, &mut Rotation, &mut Transform, &mut LinearVelocity, &mut NetLoco)>,
) {
    let now = time.elapsed_secs();
    let dt = time.delta_secs().min(0.1);
    let tick = timeline.tick().0;
    let pop = &mut *pop;
    for (m, mut pos, mut rot, mut tf, mut vel, mut net) in &mut q {
        let Some(b) = pop.crowd.get_mut(&(m.row, m.i)) else { continue };
        if !b.wander {
            continue;
        }
        let row = &pop.crowd_rows[m.row];
        if now >= b.next_pick || (b.pos.distance(b.target) < 0.3 && now + 4.0 >= b.next_pick) {
            let h = hash(&crowd_member_id(row, m.i), (now / 9.0) as u64);
            let a = (h % 3600) as f32 / 3600.0 * std::f32::consts::TAU;
            let rr = ((h >> 16) % 1000) as f32 / 1000.0;
            b.target = b.home + Vec3::new(a.cos(), 0.0, a.sin()) * rr.sqrt() * row.radius.min(10.0);
            b.next_pick = now + 9.0 + (h % 9) as f32;
        }
        let d = (b.target - b.pos).with_y(0.0);
        let len = d.length();
        if len < 0.05 {
            if vel.0 != Vec3::ZERO {
                vel.0 = Vec3::ZERO;
                net.tick = tick;
            }
            continue;
        }
        let step = (tuning::GHOST_SPEED.get() * dt).min(len);
        let dir = d / len;
        b.pos += dir * step;
        let body = b.pos + Vec3::Y * (FLOAT_HEIGHT + 0.05);
        pos.0 = body;
        tf.translation = body;
        let r = Quat::from_rotation_y(f32::atan2(-dir.x, -dir.z));
        rot.0 = r;
        tf.rotation = r;
        vel.0 = dir * tuning::GHOST_SPEED.get();
        net.tick = tick;
    }
}

/// How long a named ghost hovers at a spot of its haunt before drifting on (s, min / max).
const GHOST_HOVER_SECS: (f32, f32) = (3.0, 9.0);
/// A ghost's next spot at least this far from where it hovers (m), when its haunt has one.
const GHOST_MIN_DRIFT_M: f32 = 3.0;

/// Where a named ghost drifts next in its haunt `l` (HL's ghosts float about the place their round has
/// them at): one of HL's own station points there (`spots`: on the floor, inside the room), else a
/// point of the location's volume, else of its spread radius. A spot at least [`GHOST_MIN_DRIFT_M`]
/// from `from` is preferred, so every drift is a visible move. `h` picks (stable per ghost and time).
fn haunt_point(l: &Loc, spots: &[Vec3], from: Vec3, h: u64) -> Vec3 {
    let far: Vec<Vec3> = spots.iter().copied().filter(|s| s.distance(from) >= GHOST_MIN_DRIFT_M).collect();
    if !far.is_empty() {
        return far[(h % far.len() as u64) as usize];
    }
    let (u, w) = (((h >> 8) % 1000) as f32 / 999.0 * 2.0 - 1.0, ((h >> 24) % 1000) as f32 / 999.0 * 2.0 - 1.0);
    match l.vol {
        // Inverse of `Vol::contains`'s local frame; at the location's floor height.
        Some(v) => {
            let (lx, lz) = (u * v.half.x * 0.85, w * v.half.y * 0.85);
            let (s, c) = v.rot.sin_cos();
            Vec3::new(v.center.x + lx * c - lz * s, l.feet.y, v.center.z + lx * s + lz * c)
        }
        None => {
            let a = u * std::f32::consts::PI;
            l.feet + Vec3::new(a.cos(), 0.0, a.sin()) * w.abs().sqrt() * l.radius.max(GHOST_MIN_DRIFT_M)
        }
    }
}

/// Named ghosts glide (HL's ghosts pass through walls and doors): straight at `npc.ghost_speed` to
/// their brain's goal, no physics body, no path. Their state is re-stamped each frame they move
/// (remote interpolation), as the crowd's ghosts' is ([`drift_crowd`]).
#[allow(clippy::type_complexity)]
fn glide_ghosts(
    time: Res<Time<Real>>,
    timeline: Res<LocalTimeline>,
    mut pop: ResMut<Population>,
    mut q: Query<(&mut Position, &mut Rotation, &mut Transform, &mut LinearVelocity, &mut NetLoco, &mut NpcBrain), (Without<Character>, Without<CrowdMember>)>,
) {
    let dt = time.delta_secs().min(0.1);
    let tick = timeline.tick().0;
    let speed = tuning::GHOST_SPEED.get();
    for (mut pos, mut rot, mut tf, mut vel, mut net, mut brain) in &mut q {
        if net.tick == 0 {
            net.tick = tick;
        }
        if brain.arrived || brain.needs_path {
            if vel.0 != Vec3::ZERO {
                vel.0 = Vec3::ZERO;
                net.tick = tick;
            }
            continue;
        }
        let body = brain.goal + Vec3::Y * (FLOAT_HEIGHT + 0.05);
        let (next, v, done) = glide_step(pos.0, body, speed, dt);
        pos.0 = next;
        tf.translation = next;
        vel.0 = v;
        let flat = v.with_y(0.0);
        let yaw = if done { brain.face_yaw } else if flat.length() > 1e-3 { f32::atan2(-flat.x, -flat.z) } else { rot.0.to_euler(EulerRot::YXZ).0 };
        let r = Quat::from_rotation_y(yaw);
        rot.0 = r;
        tf.rotation = r;
        net.tick = tick;
        if done {
            brain.arrived = true;
            // A goal with no floor near it is a room the world export lacks: in it goes (dissolves).
            brain.inside = brain.indoor;
            pop.stats.arrivals += 1;
        }
    }
}

/// One frame of a ghost's glide from `at` toward `to` at `speed` (m/s) over `dt`: the new position, the
/// velocity, and whether it is there.
fn glide_step(at: Vec3, to: Vec3, speed: f32, dt: f32) -> (Vec3, Vec3, bool) {
    let d = to - at;
    let len = d.length();
    if len <= speed * dt || len < 0.02 {
        return (to, Vec3::ZERO, true);
    }
    let dir = d / len;
    (at + dir * speed * dt, dir * speed, false)
}

/// Is the straight walk `from` → `to` (feet) on the ground and clear? Every ~0.75 m the ground
/// is found under the line and each step is swept knee- and chest-high (`nav::passable`); a gap,
/// a drop or a rise of more than a stair's worth between samples, or a wall, refuses it. The
/// first and last [`STROLL_STATION_REACH`] are not swept: a station's own furniture (the stall,
/// the table it leans on, the bench beside it) stands right at its spot.
///
/// rc94: with `flights` the Grand Staircase's flights are ground whether built or not
/// (`npc_stairs::walk_ground`): the walker waits at one for it to stand.
fn clear_walk(spatial: &SpatialQuery, filter: &SpatialQueryFilter, flights: Option<&FlightGround>, from: Vec3, to: Vec3) -> bool {
    let len = (to - from).with_y(0.0).length();
    let n = (len / 0.75).ceil().max(1.0) as usize;
    let mut prev = from;
    for k in 1..=n {
        let t = k as f32 / n as f32;
        let guess = from.lerp(to, t);
        let at = guess.with_y(prev.y.max(guess.y));
        let ground = match flights {
            Some(fg) => crate::npc_stairs::walk_ground(spatial, filter, fg, at, 1.0).map(|(g, _)| g),
            None => nav::snap_to_ground(spatial, filter, at, 1.0),
        };
        let Some(g) = ground else { return false };
        let (d0, d1) = (len * (k - 1) as f32 / n as f32, len * t);
        let swept = d0 >= STROLL_STATION_REACH && d1 <= len - STROLL_STATION_REACH;
        let extra = flights.map(|fg| fg.extra());
        if (g.y - prev.y).abs() > 0.45 || (swept && !nav::passable_with(spatial, filter, extra.as_deref().map_or(&[], |v| v.as_slice()), prev, g)) {
            return false;
        }
        prev = g;
    }
    (prev.y - to.y).abs() < 0.5
}

/// See [`clear_walk`].
const STROLL_STATION_REACH: f32 = 1.2;

/// Strolling crowd members ([`CrowdBody::stroller`]): after a while at their station they claim
/// another free standing station of their place, walk there in a straight line over checked
/// ground (looking where they go, task `Idle` so the body plays HL's walk), turn to the
/// station's facing and take up its task. HL's free-time seat fillers move between stations the
/// same way; this is what puts people on the move in a village street. Like the ghosts' drift,
/// their state is re-stamped every frame they move (remote interpolation).
fn stroll_crowd(
    time: Res<Time<Real>>,
    timeline: Res<LocalTimeline>,
    mut pop: ResMut<Population>,
    mut stations: ResMut<Stations>,
    spatial: SpatialQuery,
    characters: Query<Entity, With<Character>>,
    mut q: Query<(&CrowdMember, &mut Position, &mut Rotation, &mut Transform, &mut LinearVelocity, &mut NetLoco, &mut Npc), Without<Collider>>,
    // Collision/placement agent (additive): players the walkers yield to (`nav::yield_to_bodies`).
    players: Query<&Position, (With<crate::ServerPlayer>, With<Collider>)>,
    // trailer2: named NPC bodies the walkers keep out of.
    named: Query<(Entity, &Position), (With<NpcBrain>, With<Collider>, Without<CrowdMember>)>,
    flights: Res<FlightGround>,
    mut stair_waits: Local<HashMap<(usize, u16), f32>>,
    mut taken_waits: Local<HashMap<(usize, u16), f32>>,
    mut cache: ResMut<nav::NavCache>,
    mut searches: Local<HashMap<(usize, u16), StrollSearch>>,
    mut arrive_waits: Local<HashMap<(usize, u16), f32>>,
) {
    let now = time.elapsed_secs();
    let dt = time.delta_secs().min(0.1);
    let tick = timeline.tick().0;
    let pop = &mut *pop;
    let bodies: Vec<Vec3> = players.iter().map(|p| p.0 - Vec3::Y * FLOAT_HEIGHT).collect();
    // trailer2: the NPCs a walker keeps out of (`nav::separate`), when any crowd member is walking.
    let others: Vec<(Vec3, u64)> = if npc_separation() && pop.crowd.values().any(|b| b.walk.is_some()) { npc_bodies(named.iter().map(|(e, p)| (e, p.0)), pop) } else { vec![] };
    // rc94: the flights as ground at any phase, the live stair colliders out of the queries.
    let fg = crate::npc_stairs::enabled().then_some(&*flights);
    stair_waits.retain(|k, _| pop.crowd.get(k).is_some_and(|b| b.walk.is_some()));
    taken_waits.retain(|k, _| pop.crowd.get(k).is_some_and(|b| b.walk.is_some()));
    arrive_waits.retain(|k, _| pop.crowd.get(k).is_some_and(|b| b.walk.is_some()));
    // rc94: strolls in the Grand Staircase may search a path (up a flight to another landing) where
    // the straight line is refused; searches whose member is gone or busy give their station back.
    let path_budget = if fg.is_some() { tuning::CROWD_PATH_BUDGET.get() as usize } else { 0 };
    if let Some(fg) = fg {
        cache.set_extra(fg.extra());
    }
    searches.retain(|k, s| {
        let keep = pop.crowd.get(k).is_some_and(|b| b.walk.is_none() && b.react.is_none());
        if !keep {
            stations.release(s.place);
        }
        keep
    });
    let mut filter: Option<SpatialQueryFilter> = None;
    // rc94: everything solid for the body (the live stair colliders in), for the sidestep below.
    let mut solid_filter: Option<SpatialQueryFilter> = None;
    // Plans (ground + sweep checks) per frame, so a filling street doesn't spike one frame.
    let mut plans = 3;
    // Walks just started whose stroller takes a companion along.
    let mut pairs: Vec<(usize, u16)> = vec![];
    for (m, mut pos, mut rot, mut tf, mut vel, mut net, mut npc) in &mut q {
        let key = (m.row, m.i);
        let Some(b) = pop.crowd.get(&key) else { continue };
        // Strollers, and companions on a walk with one (or anyone clearing away from a spell).
        if !b.stroller && b.walk.is_none() {
            continue;
        }
        let filter = filter.get_or_insert_with(|| match fg {
            Some(fg) => fg.filter(characters.iter()),
            None => SpatialQueryFilter::from_excluded_entities(characters.iter().collect::<Vec<_>>()),
        });
        let row = &pop.crowd_rows[m.row];
        let id_hash = hash(&crowd_member_id(row, m.i), 23);
        let Some(walk) = &b.walk else {
            if now < b.next_pick || plans == 0 || b.react.is_some() || searches.contains_key(&key) {
                continue;
            }
            let (from, old) = (b.pos, b.place);
            // Not the moment a neighbour sets off: a little later.
            if setting_off_near(from, now, pop.crowd.iter().filter(|(k, _)| **k != key).filter_map(|(_, c)| c.walk.as_ref().map(|w| (c.pos, w.start)))) {
                pop.crowd.get_mut(&key).unwrap().next_pick = now + SET_OFF_GAP_SECS;
                continue;
            }
            plans -= 1;
            let seed = hash(&crowd_member_id(row, m.i), (now / 5.0) as u64 + 3);
            let Some(loc) = row.loc else {
                pop.crowd.get_mut(&key).unwrap().stroller = false;
                continue;
            };
            let (lo, hi) = (tuning::CROWD_STROLL_MIN_M.get(), tuning::CROWD_STROLL_MAX_M.get());
            let cands: Vec<usize> = pop
                .stations_of(loc, &stations)
                .into_iter()
                .filter(|&s| {
                    let st = &stations.all[s];
                    let d = st.pos.with_y(0.0).distance(from.with_y(0.0));
                    old.is_none_or(|p| p.0 != s) && !st.task.seated() && (lo..=hi).contains(&d)
                })
                .collect();
            // Up to three stations tried per plan (nearest first is not wanted: any of them).
            let mut cands = cands;
            let (mut claimed, mut next, mut tried) = (None, None, false);
            // rc94: the first station that is good floor but has no straight walk, kept claimed for a
            // path search in the Grand Staircase if no straight walk turns up.
            let mut by_path: Option<StrollSearch> = None;
            let may_path = path_budget > 0 && fg.is_some_and(|fg| fg.in_volume(from));
            for k in 0..3u64 {
                let Some((si, slot)) = stations.claim(&cands, Holder::Crowd(m.row, m.i), seed.wrapping_add(k * 7919)) else { break };
                tried = true;
                let (p, yaw) = stations.slot_pose(si, slot);
                let to = nav::snap_to_ground(&spatial, filter, p, 0.5).filter(|g| (g.y - p.y).abs() < 0.45).unwrap_or(p);
                let floor = fg.is_none_or(|fg| crate::npc_stairs::spot_ok(&spatial, filter, fg, to));
                if floor && clear_walk(&spatial, filter, fg, from, to) {
                    claimed = Some((si, slot));
                    next = Some(CrowdWalk { to, yaw, task: stations.all[si].task, hurry: 1.0, via: vec![], start: now });
                    break;
                }
                cands.retain(|&c| c != si);
                if floor && may_path && by_path.is_none() {
                    let walk = CrowdWalk { to, yaw, task: stations.all[si].task, hurry: 1.0, via: vec![], start: now };
                    by_path = Some(StrollSearch { search: nav::Search::new(from, to), walk, place: (si, slot) });
                    continue;
                }
                stations.release((si, slot));
            }
            if let Some(s) = by_path {
                if next.is_some() {
                    stations.release(s.place);
                } else {
                    // The walk starts once the search has found the way (below).
                    pop.crowd.get_mut(&key).unwrap().next_pick = now + 30.0;
                    searches.insert(key, s);
                    continue;
                }
            }
            let b = pop.crowd.get_mut(&key).unwrap();
            match next {
                Some(w) => {
                    pop.stats.stroll_walks += 1;
                    // Part of the time, someone standing nearby comes along.
                    if ((seed >> 40) as f32 / (1u64 << 24) as f32) < tuning::CROWD_PAIR_SHARE.get() {
                        pairs.push(key);
                    }
                    if let Some(p) = old {
                        stations.release(p);
                    }
                    b.place = claimed;
                    b.walk = Some(w);
                    if npc.task != NpcTask::Idle {
                        npc.task = NpcTask::Idle;
                    }
                }
                None => {
                    if tried {
                        pop.stats.stroll_refused += 1;
                    } else {
                        pop.stats.stroll_no_station += 1;
                    }
                    let b = pop.crowd.get_mut(&key).unwrap();
                    b.next_pick = now + 4.0 + (seed % 6) as f32;
                }
            }
            continue;
        };
        // rc94: a pathed walk heads for its next waypoint first (`to` below is the leg's end).
        let pathed = !walk.via.is_empty();
        let (to, face, task, hurry) = (walk.via.first().copied().unwrap_or(walk.to), walk.yaw, walk.task, walk.hurry);
        // In the rain an outdoor place's walkers hurry (`npc.rain_thin` faster at full rain).
        let rain_hurry = if rain_reactions() && row.exposed && pop.rain >= tuning::RAIN_SHELTER.get() { 1.0 + pop.rain.clamp(0.0, 1.0) * tuning::RAIN_THIN.get() } else { 1.0 };
        let b = pop.crowd.get_mut(&key).unwrap();
        let d = (to - b.pos).with_y(0.0);
        let len = d.length();
        if pathed && len < 0.3 && (to.y - b.pos.y).abs() < 1.2 {
            if let Some(w) = b.walk.as_mut() {
                w.via.remove(0);
            }
            continue;
        }
        let cur = rot.0.to_euler(EulerRot::YXZ).0;
        let turn_to = |want: f32, max: f32| {
            let diff = (want - cur + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI;
            (cur + diff.clamp(-max, max), diff.abs())
        };
        if len < 0.05 && !pathed {
            // There: turn to the station's facing, then take up its task.
            let (yaw, left) = turn_to(face, 4.0 * dt);
            let r = Quat::from_rotation_y(yaw);
            rot.0 = r;
            tf.rotation = r;
            vel.0 = Vec3::ZERO;
            net.tick = tick;
            if left < 0.05 {
                b.walk = None;
                let dwell = tuning::CROWD_STROLL_DWELL_SECS.get();
                b.next_pick = now + dwell + (id_hash.wrapping_add((now * 10.0) as u64) % 1000) as f32 / 1000.0 * dwell;
                if npc.task != task {
                    npc.task = task;
                }
            }
            continue;
        }
        // Not off yet (a companion a moment after its stroller), or someone in the way of its last
        // metre (`nav::arrival_blocked`): stand. A spot still blocked after `ARRIVE_WAIT_SECS` is given
        // up and another picked soon after.
        let waiting = now < b.walk.as_ref().map_or(0.0, |w| w.start);
        let blocked = !waiting && !pathed && len <= 1.0 && nav::arrival_blocked(b.pos, to, crowd_key(m.row, m.i), &others);
        if !blocked {
            arrive_waits.remove(&key);
        }
        if waiting || blocked {
            if vel.0 != Vec3::ZERO {
                vel.0 = Vec3::ZERO;
                net.tick = tick;
            }
            if blocked && now - *arrive_waits.entry(key).or_insert(now) >= ARRIVE_WAIT_SECS {
                arrive_waits.remove(&key);
                if let Some(p) = b.place.take() {
                    stations.release(p);
                }
                b.walk = None;
                b.next_pick = now + 1.0;
            }
            continue;
        }
        // Collision/placement agent (additive): sidestep a player in the way, wait short of a
        // taken spot (`nav::yield_to_bodies`); a sidestep into a wall waits instead.
        let steer = nav::yield_to_bodies(b.pos, to, &bodies);
        let steer = if steer.yielding && steer.speed > 0.0 && !nav::passable(&spatial, filter, b.pos, b.pos + steer.dir * 0.5) { nav::Steer { speed: 0.0, ..steer } } else { steer };
        // rc94: a pathed walker kept waiting by a player on its next waypoint (a flight's foot) gives
        // that waypoint up after `npc.stair_wait_secs` and heads for the one after (as `steer`).
        if pathed && steer.yielding && steer.speed <= 0.0 {
            if now - *taken_waits.entry(key).or_insert(now) > tuning::STAIR_WAIT_SECS.get() {
                taken_waits.remove(&key);
                if let Some(w) = b.walk.as_mut() {
                    w.via.remove(0);
                }
                continue;
            }
        } else {
            taken_waits.remove(&key);
        }
        // trailer2: each walker at its own pace (±6 %, from its id), so a stroller and the companion
        // that set off with it don't stride in step.
        let pace = 1.0 + ((id_hash >> 20) % 1000) as f32 / 1000.0 * 0.12 - 0.06;
        let dir = if steer.yielding { steer.dir } else { d / len };
        // ... and out of every other NPC (`nav::separate`), never into a wall; the last metre to its own
        // spot straight on, only slowed (it must reach it).
        let apart = if !others.is_empty() {
            let floor: &SpatialQueryFilter = filter;
            let a = nav::separate(b.pos, dir, crowd_key(m.row, m.i), &others, |s| nav::passable(&spatial, floor, b.pos, b.pos + s * 0.5));
            if len > 1.0 { a } else { nav::Apart { dir, speed: a.speed } }
        } else {
            nav::Apart { dir, speed: 1.0 }
        };
        let dir = apart.dir;
        let speed = tuning::CROWD_STROLL_SPEED.get() * steer.speed * apart.speed * hurry.max(rain_hurry) * pace;
        let step = (speed * dt).min(len);
        // rc94: the next steps are onto a flight that is not standing: wait at its edge (this
        // close, the walker is building it: `ambient::drive_staircases`), at most
        // `npc.stair_wait_secs`, then go on (only an escape keeps a flight from building).
        if let Some(fg) = fg
            && fg.blocking(b.pos, b.pos + dir * 0.4).is_some()
            && now - *stair_waits.entry(key).or_insert(now) < tuning::STAIR_WAIT_SECS.get()
        {
            if vel.0 != Vec3::ZERO {
                vel.0 = Vec3::ZERO;
                net.tick = tick;
            }
            continue;
        }
        let mut feet = b.pos + dir * step;
        let ground = match fg {
            Some(fg) => crate::npc_stairs::walk_ground(&spatial, filter, fg, feet, 0.6).map(|(g, _)| g),
            None => nav::snap_to_ground(&spatial, filter, feet, 0.6),
        };
        feet.y = match ground {
            Some(g) => g.y,
            None => b.pos.y + (to.y - b.pos.y) * (step / len),
        };
        if !steer.yielding && len - step < 0.05 {
            feet = to;
        }
        // rc94: in the Grand Staircase a step that would put the body into geometry (a flight's side
        // at its foot, a rail post: the path's sweeps are a few spheres) sidesteps up to 0.3 m.
        if let Some(fg) = fg
            && fg.in_volume(feet)
        {
            let solid = solid_filter.get_or_insert_with(|| SpatialQueryFilter::from_excluded_entities(characters.iter().collect::<Vec<_>>()));
            let body_cap = Collider::capsule(0.2, 0.7);
            let blocked = |p: Vec3| !spatial.shape_intersections(&body_cap, p + Vec3::Y, Quat::IDENTITY, solid).is_empty();
            if blocked(feet) {
                let side = Vec3::new(-dir.z, 0.0, dir.x);
                if let Some(p) = [0.15, -0.15, 0.3, -0.3]
                    .into_iter()
                    .filter_map(|s| crate::npc_stairs::walk_ground(&spatial, filter, fg, feet + side * s, 0.4).map(|(g, _)| g))
                    .find(|p| !blocked(*p))
                {
                    feet = p;
                }
            }
        }
        b.pos = feet;
        let body = feet + Vec3::Y * (FLOAT_HEIGHT + 0.05);
        pos.0 = body;
        tf.translation = body;
        let (yaw, _) = turn_to(f32::atan2(-dir.x, -dir.z), 6.0 * dt);
        let r = Quat::from_rotation_y(yaw);
        rot.0 = r;
        tf.rotation = r;
        vel.0 = dir * speed;
        net.tick = tick;
    }
    // rc94: advance the strolls' path searches, `npc.crowd_path_budget` grid expansions a frame for
    // all of them (sharing the named NPCs' nav cache and its flight ground). A path found: the walk
    // starts along it (the old place given up, the new one taken); none, or past
    // `npc.crowd_path_max`: that station is given back.
    if !searches.is_empty() && path_budget > 0 {
        let t0 = std::time::Instant::now();
        let filter = filter.get_or_insert_with(|| match fg {
            Some(fg) => fg.filter(characters.iter()),
            None => SpatialQueryFilter::from_excluded_entities(characters.iter().collect::<Vec<_>>()),
        });
        let mut budget = path_budget;
        let mut done: Vec<((usize, u16), Option<nav::NavPath>)> = vec![];
        for (key, s) in searches.iter_mut() {
            if budget == 0 {
                break;
            }
            let before = s.search.expansions;
            let r = s.search.step(&mut cache, &spatial, filter, budget.min(400));
            budget = budget.saturating_sub((s.search.expansions - before).max(1));
            match r {
                Some(p) => done.push((*key, Some(p))),
                None if s.search.expansions > tuning::CROWD_PATH_MAX.get() as usize => done.push((*key, None)),
                None => {}
            }
        }
        for (key, path) in done {
            let Some(mut s) = searches.remove(&key) else { continue };
            let Some(b) = pop.crowd.get_mut(&key) else {
                stations.release(s.place);
                continue;
            };
            match path.filter(|p| p.complete && !p.points.is_empty()) {
                Some(p) => {
                    s.walk.via = p.points[..p.points.len() - 1].to_vec();
                    if let Some(old) = b.place.replace(s.place) {
                        stations.release(old);
                    }
                    b.walk = Some(s.walk);
                    pop.stats.stroll_walks += 1;
                    crate::npc_stairs::STROLL_PATHS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if let Ok((.., mut npc)) = q.get_mut(b.entity)
                        && npc.task != NpcTask::Idle
                    {
                        npc.task = NpcTask::Idle;
                    }
                }
                None => {
                    stations.release(s.place);
                    pop.stats.stroll_refused += 1;
                    b.next_pick = now + 6.0;
                }
            }
        }
        crate::npc_stairs::COST_US.fetch_add(t0.elapsed().as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
    }
    if pairs.is_empty() {
        return;
    }
    let filter = filter.unwrap_or_else(|| SpatialQueryFilter::from_excluded_entities(characters.iter().collect::<Vec<_>>()));
    for lead in pairs {
        let Some((from, to)) = pop.crowd.get(&lead).and_then(|b| b.walk.as_ref().map(|w| (b.pos, w.to))) else { continue };
        // The nearest crowd member standing (not seated, not on a walk, not a ghost) within reach.
        let reach = tuning::CROWD_PAIR_REACH.get();
        let Some(mate) = pop
            .crowd
            .iter()
            .filter(|(k, c)| **k != lead && c.walk.is_none() && c.react.is_none() && !c.wander && c.pos.distance(from) < reach && !c.place.is_some_and(|p| stations.all[p.0].task.seated()))
            .min_by(|a, b| a.1.pos.distance(from).total_cmp(&b.1.pos.distance(from)))
            .map(|(k, _)| *k)
        else {
            continue;
        };
        let Some(c) = pop.crowd.get(&mate) else { continue };
        let Some(spot) = pair_spot(from, to, c.pos, |sign, spot| {
            nav::snap_to_ground(&spatial, &filter, spot, 0.6)
                .filter(|g| (g.y - spot.y).abs() < 0.45 && fg.is_none_or(|fg| crate::npc_stairs::spot_ok(&spatial, &filter, fg, *g)) && clear_walk(&spatial, &filter, fg, c.pos, *g))
                .map(|g| (sign, g))
        }) else {
            continue;
        };
        let (entity, old) = (c.entity, c.place);
        // At the new place the two face each other and talk.
        let to_lead = (to - spot).with_y(0.0);
        if let Some(c) = pop.crowd.get_mut(&mate) {
            c.place = None;
            // ... a moment after the stroller, not in step with it.
            c.walk = Some(CrowdWalk { to: spot, yaw: f32::atan2(-to_lead.x, -to_lead.z), task: NpcTask::Talk, hurry: 1.0, via: vec![], start: now + SET_OFF_GAP_SECS });
        }
        if let Some(p) = old {
            stations.release(p);
        }
        if let Some(w) = pop.crowd.get_mut(&lead).and_then(|b| b.walk.as_mut()) {
            w.yaw = f32::atan2(to_lead.x, to_lead.z);
            w.task = NpcTask::Talk;
        }
        if let Ok((.., mut npc)) = q.get_mut(entity)
            && npc.task != NpcTask::Idle
        {
            npc.task = NpcTask::Idle;
        }
        pop.stats.stroll_pairs += 1;
    }
}

/// Where a stroller's companion walks to: `npc.crowd_pair_gap` beside the stroller's new spot `to`
/// (across its walk from `from`), on the side the companion `mate` already stands, else the other;
/// `check(sign, spot)` grounds and clears a candidate.
fn pair_spot(from: Vec3, to: Vec3, mate: Vec3, mut check: impl FnMut(f32, Vec3) -> Option<(f32, Vec3)>) -> Option<Vec3> {
    let dir = (to - from).with_y(0.0).normalize_or_zero();
    if dir == Vec3::ZERO {
        return None;
    }
    let side = Vec3::new(-dir.z, 0.0, dir.x);
    let s = if (mate - from).dot(side) >= 0.0 { 1.0 } else { -1.0 };
    [s, -s].into_iter().find_map(|sign| check(sign, to + side * tuning::CROWD_PAIR_GAP.get() * sign)).map(|(_, g)| g)
}

/// The server weather's rain, for the rain reactions (students shelter, outdoor crowds thin).
fn follow_weather(weather: Option<Res<crate::weather::WeatherDirector>>, mut pop: ResMut<Population>) {
    let r = weather.map_or(0.0, |w| w.state.rain);
    if (pop.rain - r).abs() > 0.01 {
        pop.rain = r;
    }
}

/// Where someone at `from` steps to, clearing away from a spell landing at `impact`: `npc.spell_step_m`
/// from it, straight away first, then turned up to 80 degrees either side; `ok` grounds and checks a spot.
fn clear_spot(impact: Vec3, from: Vec3, mut ok: impl FnMut(Vec3) -> Option<Vec3>) -> Option<Vec3> {
    let away = (from - impact).with_y(0.0).normalize_or(Vec3::X);
    let step = tuning::SPELL_STEP_M.get();
    [0.0f32, 40.0, -40.0, 80.0, -80.0].into_iter().find_map(|a| ok(impact.with_y(from.y) + Quat::from_rotation_y(a.to_radians()) * away * step))
}

/// Standing NPCs clear the area round a spell's impact (or a cone spell's reach): they step back to
/// `npc.spell_step_m` from it, turn to face it, stand `npc.spell_react_secs`, then go back to what
/// they were doing. Seated NPCs, ghosts and walkers carry on. Movement only (replicated as usual);
/// no combat state is touched (`OPENHL_NPC_SPELL_REACT=0` off). Round 2: first they hold still
/// `npc.spell_flinch_secs` with task `NpcTask::React` (the client plays one of HL's reaction clips),
/// then step back (`OPENHL_NPC_REACT_CLIPS=0`: they step back at once, round 1).
fn spell_clear(
    time: Res<Time<Real>>,
    mut hits: MessageReader<crate::combat::WorldSpellHit>,
    mut cones: MessageReader<crate::combat::WorldSpellCone>,
    settings: Res<ServerSettings>,
    room_graph: Res<nav::RoomGraph>,
    mut pop: ResMut<Population>,
    stations: Res<Stations>,
    spatial: SpatialQuery,
    characters: Query<Entity, With<Character>>,
    mut named: Query<(&Position, &mut NpcBrain, &mut Npc), Without<CrowdMember>>,
    mut crowd_pose: Query<(&Rotation, &mut Npc, &mut LinearVelocity, &mut NetLoco), (With<CrowdMember>, Without<Collider>)>,
    timeline: Res<LocalTimeline>,
    flights: Res<FlightGround>,
) {
    let now = time.elapsed_secs();
    let flinch = if react_clips() { tuning::SPELL_FLINCH_SECS.get() } else { 0.0 };
    let mut impacts: Vec<Vec3> = hits.read().map(|h| h.pos).collect();
    impacts.extend(cones.read().map(|c| c.origin + c.dir.normalize_or_zero() * c.range.clamp(0.0, 8.0) * 0.5));
    let pop = &mut *pop;
    let hold = tuning::SPELL_REACT_SECS.get();
    // Round 2: the reaction clip's beat is over, the step back starts (task back to `Idle`).
    for b in pop.crowd.values_mut() {
        if let Some(r) = &mut b.react
            && now >= r.step_at
            && let Some(step) = r.step.take()
        {
            b.walk = Some(step);
            if let Ok((_, mut npc, ..)) = crowd_pose.get_mut(b.entity)
                && npc.task != NpcTask::Idle
            {
                npc.task = NpcTask::Idle;
            }
        }
    }
    for (pos, mut brain, mut npc) in &mut named {
        if now >= brain.flinch_until
            && let Some((to, yaw)) = brain.react_step.take()
        {
            let feet = pos.0 - Vec3::Y * FLOAT_HEIGHT;
            let goal_loc = brain.goal_loc;
            brain.go(to, yaw, settings.world.as_deref(), &room_graph, feet);
            brain.goal_loc = goal_loc;
            brain.react_until = now + hold;
            if npc.task == NpcTask::React {
                npc.task = NpcTask::Idle;
            }
        }
    }
    // Back from a reaction: crowd members walk back to their place, named bodies to their goal.
    for b in pop.crowd.values_mut() {
        if b.walk.is_none()
            && let Some(r) = b.react.take_if(|r| now >= r.until)
        {
            b.walk = Some(CrowdWalk { to: r.back, yaw: r.yaw, task: r.task, hurry: 1.0, via: vec![], start: now });
            b.next_pick = b.next_pick.max(now + tuning::CROWD_STROLL_DWELL_SECS.get());
        }
    }
    for (pos, mut brain, _) in &mut named {
        if brain.arrived
            && brain.react_step.is_none()
            && now >= brain.react_until
            && let Some((back, yaw)) = brain.react_back.take()
        {
            let feet = pos.0 - Vec3::Y * FLOAT_HEIGHT;
            let goal_loc = brain.goal_loc;
            brain.go(back, yaw, settings.world.as_deref(), &room_graph, feet);
            brain.goal_loc = goal_loc;
        }
    }
    if impacts.is_empty() || !spell_reactions() {
        return;
    }
    let reach = tuning::SPELL_CLEAR_M.get();
    let fg = crate::npc_stairs::enabled().then_some(&*flights);
    let filter = match fg {
        Some(fg) => fg.filter(characters.iter()),
        None => SpatialQueryFilter::from_excluded_entities(characters.iter().collect::<Vec<_>>()),
    };
    let near = |p: Vec3| impacts.iter().copied().find(|i| (i.y - p.y).abs() < 2.5 && i.with_y(0.0).distance(p.with_y(0.0)) < reach);
    // Diagnostics (`RUST_LOG=openhl_server::population=debug`): how close the nearest NPC stood.
    for i in &impacts {
        let d = pop.crowd.values().map(|b| b.pos).chain(named.iter().map(|(p, ..)| p.0 - Vec3::Y * FLOAT_HEIGHT)).map(|p| p.distance(*i)).fold(f32::INFINITY, f32::min);
        debug!("population: spell impact at ({:.1}, {:.1}, {:.1}): nearest NPC {d:.1} m", i.x, i.y, i.z);
    }
    let mut moved = 0u32;
    for b in pop.crowd.values_mut() {
        if b.wander || b.react.is_some() || b.place.is_some_and(|p| stations.all.get(p.0).is_some_and(|s| s.task.seated())) {
            continue;
        }
        let Some(impact) = near(b.pos) else { continue };
        let (back, yaw, task) = match &b.walk {
            Some(w) => (w.to, w.yaw, w.task),
            None => crowd_pose.get(b.entity).map(|(r, n, ..)| (b.pos, r.0.to_euler(EulerRot::YXZ).0, n.task)).unwrap_or((b.pos, 0.0, NpcTask::Idle)),
        };
        // A body startled mid-reaction-return keeps the place it was going back to.
        let task = if task == NpcTask::React { NpcTask::Idle } else { task };
        let from = b.pos;
        let to = clear_spot(impact, from, |p| {
            nav::snap_to_ground(&spatial, &filter, p, 0.8)
                .filter(|g| (g.y - from.y).abs() < 0.6 && fg.is_none_or(|fg| crate::npc_stairs::spot_ok(&spatial, &filter, fg, *g)) && clear_walk(&spatial, &filter, fg, from, *g))
        })
        .unwrap_or(from);
        let look = (impact - to).with_y(0.0);
        let travel = to.distance(from) / (tuning::CROWD_STROLL_SPEED.get() * 1.8);
        let (step_at, until) = react_schedule(now, flinch, travel, hold);
        let step = CrowdWalk { to, yaw: f32::atan2(-look.x, -look.z), task: NpcTask::Idle, hurry: 1.8, via: vec![], start: now };
        if flinch > 0.0 {
            // Held where it stands under the reaction clip, then the step back.
            b.react = Some(CrowdReact { until, back, yaw, task, step: Some(step), step_at });
            b.walk = None;
            // Stopped where it stands (a stroller's walk velocity would read as walking).
            if let Ok((_, mut npc, mut vel, mut net)) = crowd_pose.get_mut(b.entity) {
                npc.task = NpcTask::React;
                vel.0 = Vec3::ZERO;
                net.tick = timeline.tick().0;
            }
        } else {
            b.react = Some(CrowdReact { until, back, yaw, task, step: None, step_at });
            b.walk = Some(step);
        }
        moved += 1;
    }
    for (pos, mut brain, mut npc) in &mut named {
        let n = brain.idx;
        if !brain.arrived || brain.react_back.is_some() || pop.npcs[n].kind == NpcKind::Ghost || pop.state[n].task.seated() || pop.state[n].seat.is_some() {
            continue;
        }
        let feet = pos.0 - Vec3::Y * FLOAT_HEIGHT;
        let Some(impact) = near(feet) else { continue };
        let Some(to) = clear_spot(impact, feet, |p| nav::snap_to_ground(&spatial, &filter, p, 0.8).filter(|g| (g.y - feet.y).abs() < 0.6 && nav::passable(&spatial, &filter, feet, *g))) else { continue };
        let look = (impact - to).with_y(0.0);
        let back = (brain.goal, brain.face_yaw);
        let face = f32::atan2(-look.x, -look.z);
        brain.react_back = Some(back);
        if flinch > 0.0 {
            // Held under the reaction clip; the step back starts at `flinch_until` (above).
            let (step_at, until) = react_schedule(now, flinch, 0.0, hold);
            brain.flinch_until = step_at;
            brain.react_until = until;
            brain.react_step = Some((to, face));
            npc.task = NpcTask::React;
        } else {
            let goal_loc = brain.goal_loc;
            brain.go(to, face, settings.world.as_deref(), &room_graph, feet);
            brain.goal_loc = goal_loc;
            brain.react_until = now + hold;
        }
        moved += 1;
    }
    if moved > 0 {
        info!("population: {moved} NPC(s) cleared away from a spell");
    }
}

/// Interest rooms follow each body's region (like players').
fn npc_rooms(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    settings: Res<ServerSettings>,
    rooms: Res<CellRooms>,
    mut q: Query<(Entity, &Position, &mut NpcBrain)>,
) {
    let Some(w) = &settings.world else { return };
    if time.elapsed_secs() < *next {
        return;
    }
    *next = time.elapsed_secs() + 0.5;
    for (e, pos, mut brain) in &mut q {
        let cell = w.cell_at(pos.0 - Vec3::Y * FLOAT_HEIGHT);
        if cell != brain.cell {
            brain.cell = cell;
            commands.entity(e).insert(rooms.player_rooms(cell));
        }
    }
}

/// How close walking NPCs come to each other (`/npcs audit`): the closest pair so far and the
/// pair-seconds under [`CLOSE_WALKERS_M`]. Walking: a named body on its path, a crowd member on a walk.
fn walker_spacing(time: Res<Time<Real>>, mut pop: ResMut<Population>, named: Query<(&Position, &NpcBrain)>, crowd: Query<(&Position, &CrowdMember)>) {
    let walkers: Vec<Vec3> = named
        .iter()
        .filter(|(_, b)| !b.arrived && !b.path.is_empty())
        .map(|(p, _)| p.0)
        .chain(crowd.iter().filter(|(_, m)| pop.crowd.get(&(m.row, m.i)).is_some_and(|b| b.walk.is_some())).map(|(p, _)| p.0))
        .collect();
    let dt = time.delta_secs().min(0.1);
    for (i, a) in walkers.iter().enumerate() {
        for b in &walkers[i + 1..] {
            if (a.y - b.y).abs() > 1.0 {
                continue;
            }
            let d = a.with_y(0.0).distance(b.with_y(0.0));
            let s = &mut pop.stats;
            s.closest_walkers = Some(s.closest_walkers.map_or(d, |c| c.min(d)));
            if d < CLOSE_WALKERS_M {
                s.close_walker_secs += dt;
            }
        }
    }
}

fn log_population(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    clock: Res<GameClock>,
    pop: Res<Population>,
    bodies: Query<(&NpcBrain, &Npc)>,
    crowd: Query<&Npc, With<CrowdMember>>,
    doors: Option<Res<crate::doors::Doors>>,
    seats: Option<Res<crate::seats::Seats>>,
    stations: Res<Stations>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 10.0;
    let awake = pop.state.iter().filter(|s| s.doing != Doing::Asleep).count();
    let count = |a: Act| pop.state.iter().filter(|s| matches!(&s.doing, Doing::At { act, .. } if *act == a)).count();
    let (walking, arrived) = bodies.iter().fold((0, 0), |(w, a), (b, _)| if b.arrived { (w, a + 1) } else { (w + 1, a) });
    let mut tasks: HashMap<String, usize> = HashMap::new();
    // Walking bodies count as `Walk` (their task reads `Idle` while moving); `Idle` left in the
    // histogram is someone standing idle in the open (should stay ~0, docs §3).
    for (b, n) in &bodies {
        let k = if !b.arrived && n.task == NpcTask::Idle { "Walk".to_owned() } else { format!("{:?}", n.task) };
        *tasks.entry(k).or_default() += 1;
    }
    for n in &crowd {
        *tasks.entry(format!("{:?}", n.task)).or_default() += 1;
    }
    let mut tasks: Vec<_> = tasks.into_iter().collect();
    tasks.sort();
    let ghosts = bodies.iter().filter(|(_, n)| n.kind == NpcKind::Ghost).count() + crowd.iter().filter(|n| n.kind == NpcKind::Ghost).count();
    let s = &pop.stats;
    info!(
        "population: {} | {awake}/{} up ({} in class, {} at meals, {} at clubs) | bodies {} ({walking} walking, {arrived} there), crowd {} ({} strollers, {} walking, strolls {}/{} no station/{} refused/{} in pairs; {} rows near, {} spawned, {} removed), ghosts {ghosts} | tasks {} | embodied {} dissolved {} | paths {} ({} complete, cpu mean {:.1} ms, wall max {:.0} ms) | arrivals {} warps {} retargets {} | went inside {} out of doors {} | doors {} | seats {} | stations {} known, {} held, {} taken",
        clock.label(),
        pop.npcs.len(),
        count(Act::Class),
        count(Act::Meal),
        count(Act::Club),
        walking + arrived,
        pop.crowd.len(),
        pop.crowd.values().filter(|b| b.stroller).count(),
        pop.crowd.values().filter(|b| b.walk.is_some()).count(),
        s.stroll_walks,
        s.stroll_no_station,
        s.stroll_refused,
        s.stroll_pairs,
        {
            let mut rows: Vec<usize> = pop.crowd.keys().map(|k| k.0).collect();
            rows.sort_unstable();
            rows.dedup();
            rows.len()
        },
        s.crowd_spawned,
        s.crowd_removed,
        tasks.iter().map(|(k, v)| format!("{k} {v}")).collect::<Vec<_>>().join(", "),
        s.embodied,
        s.disembodied,
        s.paths,
        s.paths_complete,
        if s.paths > 0 { s.path_ms / s.paths as f32 } else { 0.0 },
        s.path_ms_max,
        s.arrivals,
        s.warps,
        s.retargets,
        s.went_inside,
        s.from_doors,
        doors.map_or("-".into(), |d| {
            let (known, open, opened) = crate::doors::door_stats(&d);
            format!("{known} known, {open} open, {opened} openings")
        }),
        seats.map_or("-".into(), |s| {
            let (classrooms, total, occupied) = s.totals();
            format!("{classrooms} classroom(s), {occupied}/{total} occupied")
        }),
        stations.count("station"),
        stations.held_count(),
        s.stations_taken,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn abody(character: &str, named: bool, x: f32, task: NpcTask) -> AuditBody {
        AuditBody { character: character.into(), name: character.into(), named, feet: Vec3::new(x, 0.0, 0.0), task, seated: task.seated(), moving: false, look: hash(character, 1), ghost: false, place: None, area: "Halls" }
    }

    /// rc183: `/npcs audit` counts each defect class a player sees, and nothing on a clean scene.
    #[test]
    fn audit_counts_each_defect() {
        let clean = vec![
            abody("Sebastian", true, 0.0, NpcTask::Talk),
            abody("Ominis", true, 1.2, NpcTask::Talk),
            AuditBody { place: Some((Vec3::new(5.0, 0.0, 0.0), "BP_StationBrowsingShelvesLow_C".into())), ..abody("SF:Lib:0", false, 5.1, NpcTask::Browse) },
            AuditBody { place: Some((Vec3::new(8.0, 0.0, 0.0), "BP_Bench2x2PStation_C".into())), ..abody("SF:Lib:1", false, 8.0, NpcTask::Sit) },
            abody("SF:Lib:2", false, 11.0, NpcTask::Idle),
        ];
        let a = audit(&clean);
        assert_eq!((a.named, a.crowd), (2, 3));
        assert_eq!((a.dup_ids, a.dup_names, a.stacked, a.twins, a.seated_standing, a.off_station, a.planter, a.at_site), (0, 0, 0, 0, 0, 0, 0, 0), "{a:?}");
        let mut bad = clean.clone();
        bad.push(abody("Sebastian", true, 30.0, NpcTask::Idle)); // the same character twice
        bad.push(AuditBody { feet: Vec3::new(1.3, 0.0, 0.1), ..abody("SF:Lib:3", false, 0.0, NpcTask::Talk) }); // inside Ominis
        bad.push(AuditBody { look: clean[0].look, ..abody("SF:Lib:4", false, 4.0, NpcTask::Talk) }); // Sebastian's face again
        bad.push(AuditBody { seated: false, ..abody("SF:Lib:5", false, 14.0, NpcTask::Eat) }); // eating standing up
        bad.push(AuditBody { place: Some((Vec3::new(20.0, 0.0, 0.0), "BP_Station_StandWallLean_1p_C".into())), ..abody("SF:Lib:6", false, 22.0, NpcTask::Lean) }); // 2 m off its wall
        bad.push(abody("SF:Lib:7", false, 26.0, NpcTask::Browse)); // the planter loop in the open
        bad.push(AuditBody { place: Some((Vec3::new(40.0, 0.0, 0.0), "BP_Station_C".into())), ..abody("SF:Lib:8", false, 40.0, NpcTask::Idle) });
        let b = audit(&bad);
        assert_eq!((b.dup_ids, b.dup_names, b.stacked, b.twins, b.seated_standing, b.off_station, b.planter, b.at_site), (1, 2, 1, 1, 1, 2, 1, 1), "{b:?}");
        assert!(b.line().contains("dup ids 1"));
    }

    /// rc183: a station's clip only at its station; seated clips only seated; idle and talk anywhere.
    #[test]
    fn station_clips_stay_at_their_station() {
        let place = Vec3::new(3.0, 1.0, 0.0);
        assert!(station_task_here(NpcTask::Lean, place + Vec3::new(0.5, 0.0, 0.0), place, false));
        assert!(!station_task_here(NpcTask::Lean, place + Vec3::new(1.5, 0.0, 0.0), place, false), "1.5 m off its wall");
        assert!(!station_task_here(NpcTask::Browse, place + Vec3::new(0.0, 3.0, 0.0), place, false), "another storey");
        assert!(!station_task_here(NpcTask::Eat, place, place, false), "eating standing up");
        assert!(station_task_here(NpcTask::Eat, place, place, true));
        assert!(station_task_here(NpcTask::Idle, Vec3::ZERO, place, false) && station_task_here(NpcTask::Talk, Vec3::ZERO, place, false));
    }

    /// rc183: crowd faces: the key tells twins by face and hair, not skin or hair colour; a named
    /// character's own HL look is its own.
    #[test]
    fn look_keys_tell_twins() {
        let a = appearance_for("SF:x:1", true, House::Gryffindor, NpcKind::Student);
        let mut b = a.clone();
        b.skin = b.skin % 3 + 1;
        b.hair_color = b.hair_color % 6 + 1;
        b.house = House::Slytherin;
        assert_eq!(look_key(None, &a), look_key(None, &b), "same face and hair = twins");
        b.hair_style = b.hair_style % 5 + 1;
        assert_ne!(look_key(None, &a), look_key(None, &b));
        assert_ne!(look_key(Some("cc;def=/Game/Data/CC/Student/DA_SebastianSallow"), &a), look_key(None, &a));
    }

    /// rc183: HL's roster with the player's game DB: townsfolk and the professor with a Year are no
    /// students; named students keep their own HL day (one place, then gone); every named id once.
    #[test]
    fn hl_roster_and_own_days() {
        let Some(db) = test_db() else {
            eprintln!("no game DB; skipping");
            return;
        };
        crate::props_cfg::register_all();
        let pop = Population::load_roster(&db, [354430.0, -443246.0, -83000.0], 40, 90, true).unwrap();
        let find = |id: &str| pop.npcs.iter().position(|d| d.id == id);
        let mut ids: Vec<&str> = pop.npcs.iter().map(|d| d.id.as_str()).collect();
        let n = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), n, "a named character loaded twice");
        for id in ["AnneSallow", "SolomonSallow", "PatrickRedding", "ThaddeusTravers", "Sirona", "EleazarFig", "ExtraCalibrationGuy"] {
            // Anne is a `Student` in HL's registry, at home in Feldcroft by her own rows.
            assert!(find(id).is_none_or(|i| !pop.npcs[i].student || pop.npcs[i].own_day), "{id} is no student on the synthesized week");
        }
        let at = |id: &str, day: u8, t: u16| find(id).and_then(|n| match pop.resolve(n, day, t, None, None) {
            Doing::At { loc, act, .. } => Some((pop.locs[loc].id.clone(), act)),
            Doing::Asleep => None,
        });
        // Nobody of them sits a castle lesson on a Monday morning.
        for id in ["AnneSallow", "PatrickRedding", "ThaddeusTravers", "EleazarFig"] {
            assert!(!matches!(at(id, 1, 1015), Some((_, Act::Class))), "{id}: {:?}", at(id, 1, 1015));
        }
        // HL's own day: Sebastian at the DADA Tower at noon, gone at 03:00.
        let seb = find("SebastianSallow").expect("Sebastian");
        assert!(pop.npcs[seb].student && pop.npcs[seb].own_day);
        assert_eq!(at("SebastianSallow", 1, 1200).map(|x| x.0), Some("HOG_DADATower".to_owned()));
        assert_eq!(at("SebastianSallow", 1, 300), None);
        // The synthesized week is still there for the students HL gives no day.
        let t3 = find("T3StudentGryffindorMale1").expect("T3 student");
        assert!(pop.npcs[t3].student && !pop.npcs[t3].own_day);
        assert!(matches!(at("T3StudentGryffindorMale1", 1, 1015), Some((_, Act::Class))), "{:?}", at("T3StudentGryffindorMale1", 1, 1015));
        // The old rule (escape) still sends Anne to school.
        let old = Population::load_roster(&db, [354430.0, -443246.0, -83000.0], 40, 90, false).unwrap();
        assert!(old.npcs.iter().any(|d| d.id == "AnneSallow" && d.student && !d.own_day));
    }

    /// rc183: an extra curfew prefect has a body only on a patrol; HL's own generic prefect always may.
    #[test]
    fn prefect_copies_only_on_duty() {
        if !clones_on_duty_only() {
            return;
        }
        let mut ov = ScheduleOverrides::default();
        assert!(off_duty_clone("GenericGryffindorPrefectBoy#2", Some(&ov)));
        assert!(off_duty_clone("GenericGryffindorPrefectBoy#2", None));
        assert!(!off_duty_clone("GenericGryffindorPrefectBoy", Some(&ov)));
        ov.0.insert("GenericGryffindorPrefectBoy#2".into(), ("HOG_QuadCourtyard".into(), "NightPatrol".into()));
        assert!(!off_duty_clone("GenericGryffindorPrefectBoy#2", Some(&ov)));
    }

    /// rc183 route sanity: on a floor split by a wall with one doorway, the grid search's path goes
    /// through the doorway (no leg crosses the wall) and the crowd's straight-walk check refuses the
    /// line through the wall.
    #[test]
    fn routes_go_round_walls() {
        use bevy::{asset::AssetPlugin, ecs::system::RunSystemOnce, time::TimeUpdateStrategy, transform::TransformPlugin};
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default(), TransformPlugin, PhysicsPlugins::default()))
            .insert_resource(TimeUpdateStrategy::ManualDuration(std::time::Duration::from_secs_f64(1.0 / 60.0)));
        app.init_asset::<Mesh>();
        app.finish();
        app.cleanup();
        // Floor 40 x 40 at y 0; a wall along x = 0 from z -20 to z 6, a doorway z 6..8, wall on to z 20.
        for (c, at) in [
            (Collider::cuboid(40.0, 1.0, 40.0), Vec3::new(0.0, -0.5, 0.0)),
            (Collider::cuboid(0.4, 4.0, 26.0), Vec3::new(0.0, 2.0, -7.0)),
            (Collider::cuboid(0.4, 4.0, 12.0), Vec3::new(0.0, 2.0, 14.0)),
        ] {
            app.world_mut().spawn((RigidBody::Static, c, Transform::from_translation(at)));
        }
        for _ in 0..4 {
            app.update();
        }
        let (path, straight) = app
            .world_mut()
            .run_system_once(|spatial: SpatialQuery| {
                let filter = SpatialQueryFilter::default();
                let (from, to) = (Vec3::new(-5.0, 0.0, -2.0), Vec3::new(5.0, 0.0, -2.0));
                let mut cache = nav::NavCache::default();
                let mut s = nav::Search::new(from, to);
                let mut path = None;
                for _ in 0..200 {
                    if let Some(p) = s.step(&mut cache, &spatial, &filter, 2000) {
                        path = Some(p);
                        break;
                    }
                }
                (path, clear_walk(&spatial, &filter, None, from, to))
            })
            .unwrap();
        let path = path.expect("the search finishes");
        assert!(path.complete, "a way through the doorway exists");
        assert!(!straight, "the straight line through the wall is refused");
        let mut prev = Vec3::new(-5.0, 0.0, -2.0);
        for p in &path.points {
            // A leg crossing x = 0 does so in the doorway (z 6..8).
            if (prev.x < 0.0) != (p.x < 0.0) {
                let t = prev.x / (prev.x - p.x);
                let z = prev.z + (p.z - prev.z) * t;
                assert!((5.6..=8.4).contains(&z), "a leg crosses the wall at z {z:.1}: {:?}", path.points);
            }
            prev = *p;
        }
    }

    /// rc155: a traveller in a dungeon (or the Room of Requirement) is no eye for the Overland's NPCs and crowds.
    #[test]
    fn only_overland_players_pull_npcs_in() {
        use shared::net::PlayerWorld;
        assert!(overland_eye(None) && overland_eye(Some(&PlayerWorld::Overland)));
        let d = PlayerWorld::Dungeon("DADA_Forgotten_Dungeon".into());
        assert_eq!(overland_eye(Some(&d)), !shared::social::env_on("OPENHL_POP_OVERLAND_EYES"));
    }

    /// rc155: `embody` and `crowd` with the world in their player query still initialise.
    #[test]
    fn eyes_systems_initialise() {
        let mut world = World::new();
        let mut s = Schedule::default();
        s.add_systems((embody, crowd));
        s.initialize(&mut world).expect("population eyes systems initialise");
    }

    /// rc158: `/tpnpc` takes a player inside a dungeon out by the way out (live rc158 a1: `/tpnpc Ava Penny` from
    /// Cairn_Dungeon_8 was held 20 s and put back); an Overland player moves as before. `commands_in` still initialises.
    #[test]
    fn tpnpc_takes_a_dungeon_player_out() {
        use shared::net::PlayerWorld;
        assert_eq!(tpnpc_leaves_dungeon(Some(&PlayerWorld::Dungeon("Cairn_Dungeon_8".into()))), shared::social::env_on("OPENHL_TPNPC_LEAVES_DUNGEON"));
        assert!(!tpnpc_leaves_dungeon(Some(&PlayerWorld::Overland)) && !tpnpc_leaves_dungeon(None));
        let mut world = World::new();
        let mut s = Schedule::default();
        s.add_systems(commands_in);
        s.initialize(&mut world).expect("commands_in initialises");
    }

    #[test]
    fn shopkeepers_with_a_year_are_not_students() {
        assert!(!is_student(4, "Vendor"), "Gerbold Ollivander keeps his shop");
        assert!(is_student(4, "T3Student"));
        assert!(is_student(3, "Townsperson"));
        assert!(!is_student(0, "Student"));
    }

    /// rc79: a shopkeeper's counter hours as the resolver picks entries: HL's Tomes and Scrolls rows
    /// (`HM_TScrolls_VendorHours` 0000-2400, `GoToBed` 2200-0600 at priority 0) open 06:00-22:00.
    #[test]
    fn vendor_hours_follow_the_resolver() {
        let e = |start, end, act, activity: &str| Entry { start, end, days: 0x7f, priority: 0, loc: 0, activity: activity.into(), act };
        let mut d = NpcDef { id: "ThomasBrown".into(), name: "Thomas Brown".into(), student: false, kind: NpcKind::Vendor, look: None, appearance: Appearance::default(), entries: vec![], friends: 0, year: 0, own_day: false };
        d.entries = vec![e(0, 2400, Act::Free, "HM_TScrolls_VendorHours"), e(2200, 600, Act::Sleep, "GoToBed")];
        let at = |d: &NpcDef| vendor_window((0..144u16).map(|i| add_min(0, i * 10)).map(|t| (t, best_entry(d, 6, t).is_some_and(|e| e.act != Act::Sleep && e.activity.contains("VendorHours")))));
        assert_eq!(at(&d), Some((600, 2200)));
        d.entries.truncate(1);
        assert_eq!(at(&d), Some((0, 2400)), "no bedtime: always open");
        d.entries.clear();
        assert_eq!(at(&d), None);
    }

    /// render-132 TOUR: a player hovering on a broom inside the Great Hall pulled no diners in
    /// (`riding` struck it from the eyes), and with a second player at spawn that read like a
    /// two-client replication gap. Only a rider actually travelling is "passing by".
    #[test]
    fn hovering_rider_still_pulls_bodies_in() {
        use shared::flight::MoveMode;
        let on = |mode: MoveMode| Locomotion { mode, ..Locomotion::IDLE };
        let v = |s: f32| LinearVelocity(Vec3::new(s, 0.0, 0.0));
        // Hovering / idling on a broom: a watcher.
        assert!(!passing_by(Some(&on(MoveMode::Broom)), Some(&v(0.1))));
        assert!(!passing_by(Some(&on(MoveMode::Broom)), Some(&v(2.9))));
        // Flying past: no new bodies.
        assert!(passing_by(Some(&on(MoveMode::Broom)), Some(&v(8.0))));
        assert!(passing_by(Some(&on(MoveMode::MountFly)), Some(&v(6.0))));
        assert!(passing_by(Some(&on(MoveMode::MountGround)), Some(&v(4.0))));
        // On foot at any speed, or with no locomotion / velocity known yet: a watcher.
        assert!(!passing_by(Some(&on(MoveMode::Ground)), Some(&v(8.0))));
        assert!(!passing_by(None, Some(&v(8.0))));
        assert!(!passing_by(Some(&on(MoveMode::Broom)), None));
        assert!(riding(Some(&on(MoveMode::Broom))) && !riding(Some(&on(MoveMode::Ground))));
    }

    #[test]
    fn event_hold_lapses() {
        let mut held: HashMap<String, f32> = HashMap::new();
        // The `hold_for_event` rule: the latest end wins, and an entry only counts before its end.
        for (id, until) in [("SirGarethSeaford", 50.0f32), ("SirGarethSeaford", 40.0)] {
            let e = held.entry(id.to_owned()).or_insert(until);
            *e = e.max(until);
        }
        assert_eq!(held["SirGarethSeaford"], 50.0);
        assert!(held.get("SirGarethSeaford").is_some_and(|u| 49.0 < *u));
        held.retain(|_, u| 51.0 < *u);
        assert!(held.is_empty());
    }

    /// RC18 (render-126 part 6): a staged character always gets a body at the director's spot.
    /// `/stage AesopSharp 9 1 -40 90` was accepted but never embodied: the schedule's 2.5 m
    /// ground search found nothing there, and that `continue`d the embodiment every pass.
    #[test]
    fn staged_body_always_appears_at_the_spot() {
        let at = Vec3::new(9.0, 1.0, -40.0);
        // Ground right under the spot: stand on it.
        assert_eq!(staged_feet(at, |p| Some(p.with_y(0.98))), (Vec3::new(9.0, 0.98, -40.0), true));
        // No ground under the spot itself (inside a collider's footprint): the nearest ground beside it.
        let (f, grounded) = staged_feet(at, |p| (p.distance(at) > 0.4).then_some(p.with_y(1.0)));
        assert!(grounded && (f.distance(at) - 0.5).abs() < 1e-4, "{f}");
        // No ground anywhere near: the spot as given, never no body.
        assert_eq!(staged_feet(at, |_| None), (at, false));
        // Only `/stage` overrides count (a curfew patrol's override is a normal schedule spot).
        let mut ov = ScheduleOverrides::default();
        ov.0.insert("AesopSharp".into(), (format!("{STAGE_PREFIX}AesopSharp"), "Staged".into()));
        ov.0.insert("Filch".into(), ("HOG_Patrol_3".into(), "Patrol".into()));
        assert!(is_staged(Some(&ov), "AesopSharp"));
        assert!(!is_staged(Some(&ov), "Filch"));
        assert!(!is_staged(Some(&ov), "Someone"));
        assert!(!is_staged(None, "AesopSharp"));
    }

    /// RC18 retest: a staged body with no server ground under it is held at the spot (it fell
    /// to y -3.8 through the floor the clients draw); `stage_in` (now with the pin query) runs.
    #[test]
    fn staged_pin_holds_the_body() {
        let mut w = World::new();
        let spot = Vec3::new(9.0, 1.0 + FLOAT_HEIGHT + 0.05, -40.0);
        let e = w.spawn((StagedPin(spot), Position(spot - Vec3::Y * 4.8), LinearVelocity(Vec3::new(0.0, -9.0, 0.0)))).id();
        let mut s = IntoSystem::into_system(pin_staged);
        s.initialize(&mut w);
        let _ = s.run((), &mut w);
        assert_eq!(w.get::<Position>(e).unwrap().0, spot);
        assert_eq!(w.get::<LinearVelocity>(e).unwrap().0, Vec3::ZERO);
        let mut st = IntoSystem::into_system(stage_in);
        st.initialize(&mut w);
    }

    /// `/stage` parsing: place, place + walk, off, and the malformed forms.
    #[test]
    fn stage_parse() {
        assert_eq!(
            parse_stage("/stage AesopSharp 1 -2.5 3 90"),
            Ok(StageCmd::Place { who: "AesopSharp".into(), at: Vec3::new(1.0, -2.5, 3.0), yaw_deg: 90.0, walk_to: None })
        );
        assert_eq!(
            parse_stage("/stage sharp 1 2 3 -45 walk-to 7 8"),
            Ok(StageCmd::Place { who: "sharp".into(), at: Vec3::new(1.0, 2.0, 3.0), yaw_deg: -45.0, walk_to: Some((7.0, 8.0)) })
        );
        assert_eq!(parse_stage("/stage AesopSharp off"), Ok(StageCmd::Off { who: "AesopSharp".into() }));
        for bad in ["/stage", "/stage x", "/stage x 1 2 3", "/stage x 1 2 3 nan", "/stage x 1 2 3 0 walk-to 1", "/stage x 1 2 3 0 run 1 2", "/stagex a 1 2 3 4"] {
            assert!(parse_stage(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn wrap_windows() {
        let e = Entry { start: 2200, end: 700, days: 0x7f, priority: 0, loc: 0, activity: String::new(), act: Act::Free };
        assert!(e.active(1, 2300) && e.active(1, 600) && !e.active(1, 1200));
        assert_eq!(e.span(), 900);
    }

    #[test]
    fn hhmm_minutes() {
        assert_eq!(add_min(720, 45), 805);
        assert_eq!(add_min(2350, 20), 10);
        assert!(window(2000, 545, 300) && !window(600, 1930, 1945));
    }

    #[test]
    fn volumes() {
        let v = Vol { center: Vec3::ZERO, half: Vec2::new(4.0, 1.0), half_y: 1.0, rot: std::f32::consts::FRAC_PI_2 };
        // Rotated a quarter turn: the long side runs along z.
        assert!(v.contains(Vec3::new(0.0, 0.0, 3.5), 0.0));
        assert!(!v.contains(Vec3::new(3.5, 0.0, 0.0), 0.0));
    }

    #[test]
    fn stations_filter() {
        assert!(usable_station("BP_Station_Table_GreatHall_Propless_1p_C"));
        assert!(!usable_station("BP_StationBed_C"));
        assert!(!usable_station("BP_StationCustom_DW_Guard_BlockPath_1p_C"));
    }

    #[test]
    fn talk_circle() {
        let yaw_to = |d: Vec3| f32::atan2(-d.x, -d.z);
        // A pair faces each other.
        let (a, b) = (Vec3::ZERO, Vec3::new(1.1, 0.0, 0.0));
        assert!((talk_face(a, &[a, b]).unwrap() - yaw_to(b - a)).abs() < 1e-4);
        assert!(talk_face(a, &[a]).is_none());
        // A three faces its middle.
        let c = Vec3::new(0.55, 0.0, 0.95);
        let mid = (a + b + c) / 3.0;
        assert!((talk_face(c, &[a, b, c]).unwrap() - yaw_to(mid - c)).abs() < 1e-4);
        // A second joiner from the same side stands clear of the first.
        let first = join_spot(Vec3::ZERO, Vec3::X, &[]);
        let second = join_spot(Vec3::ZERO, Vec3::X, &[first]);
        assert!(second.distance(first) > 0.9 && (second.length() - 1.1).abs() < 1e-3);
    }

    #[test]
    fn spiral_waypoints_need_the_storey() {
        assert!(waypoint_reached(0.3, 0.2, false, false));
        // The same footprint one turn up a spiral stair: not reached.
        assert!(!waypoint_reached(0.3, 4.7, false, false));
        assert!(!waypoint_reached(0.6, 0.0, true, false));
        // A landing before the next flight is met closely.
        assert!(!waypoint_reached(0.5, 0.0, false, true));
        assert!(waypoint_reached(0.25, 0.0, false, true));
    }

    #[test]
    fn walking_groups_pace() {
        let goal = Vec3::new(0.0, 0.0, -50.0);
        let (me, friend, other) = (Vec3::new(0.0, 0.0, -10.0), Vec3::new(0.5, 0.0, -6.0), Vec3::new(0.0, 0.0, -3.0));
        // Ahead of a friend by 4 m: wait; the friend walks on; strangers and far friends don't count.
        let w = vec![(7, goal, me), (7, goal, friend), (9, goal, other)];
        assert_eq!(group_pace(7, goal, me, &w), GroupPace::Wait);
        assert_eq!(group_pace(7, goal, friend, &w), GroupPace::With);
        assert_eq!(group_pace(9, goal, other, &w), GroupPace::Alone);
        assert_eq!(group_pace(0, goal, me, &w), GroupPace::Alone);
        let far = vec![(7, goal, me), (7, goal, Vec3::new(0.0, 0.0, 20.0))];
        assert_eq!(group_pace(7, goal, me, &far), GroupPace::Alone);
        // A different goal: not walking together.
        let apart = vec![(7, goal, me), (7, Vec3::new(30.0, 0.0, 0.0), friend)];
        assert_eq!(group_pace(7, goal, me, &apart), GroupPace::Alone);
    }

    /// Friends walking together take sides: a pair at ±half the spacing, three at -1/0/+1 spacing,
    /// the same answer for every member; alone or with strangers on the path itself.
    #[test]
    fn walking_side_by_side() {
        let goal = Vec3::new(0.0, 0.0, -50.0);
        let sp = tuning::WALK_GROUP_SPACING.get();
        let w = vec![(7, goal, Vec3::ZERO, 3), (7, goal, Vec3::X, 9), (5, goal, Vec3::Z, 4)];
        assert_eq!(side_slot(7, goal, Vec3::ZERO, 3, &w), -0.5 * sp);
        assert_eq!(side_slot(7, goal, Vec3::X, 9, &w), 0.5 * sp);
        assert_eq!(side_slot(5, goal, Vec3::Z, 4, &w), 0.0);
        assert_eq!(side_slot(0, goal, Vec3::Z, 4, &w), 0.0);
        let three = vec![(7, goal, Vec3::ZERO, 1), (7, goal, Vec3::X, 2), (7, goal, Vec3::Z, 3)];
        let offs: Vec<f32> = (1..=3).map(|i| side_slot(7, goal, three[i - 1].2, i, &three)).collect();
        assert_eq!(offs, [-sp, 0.0, sp]);
    }

    /// A stroller's companion walks to a spot beside the stroller's new place, on its own side if
    /// that is clear, else the other; nothing when neither is.
    #[test]
    fn pair_spot_sides() {
        let (from, to) = (Vec3::ZERO, Vec3::new(0.0, 0.0, -10.0));
        let gap = tuning::CROWD_PAIR_GAP.get();
        let right_mate = Vec3::new(0.8, 0.0, 0.0);
        let left_mate = Vec3::new(-0.8, 0.0, 0.0);
        let a = pair_spot(from, to, right_mate, |s, p| Some((s, p))).unwrap();
        let b = pair_spot(from, to, left_mate, |s, p| Some((s, p))).unwrap();
        assert!((a.distance(to) - gap).abs() < 1e-4 && (b.distance(to) - gap).abs() < 1e-4);
        assert!(a.x * b.x < 0.0, "each on its own side: {a} {b}");
        // Its own side blocked: the other.
        let c = pair_spot(from, to, right_mate, |s, p| (p.x < 0.0).then_some((s, p))).unwrap();
        assert!(c.x < 0.0);
        assert!(pair_spot(from, to, right_mate, |_, _| None).is_none());
        assert!(pair_spot(from, from, right_mate, |s, p| Some((s, p))).is_none());
    }

    #[test]
    fn steer_initialises() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(steer);
        s.initialize(&mut w);
        let mut l = IntoSystem::into_system(log_stalls);
        l.initialize(&mut w);
    }

    /// Neighbours don't set off together: a walker beside `from` that left, or leaves, within
    /// `SET_OFF_GAP_SECS` holds the pick back; one further off, long gone, or on another storey does not.
    #[test]
    fn neighbours_set_off_apart() {
        let from = Vec3::ZERO;
        assert!(setting_off_near(from, 10.0, [(Vec3::new(0.3, 0.0, 0.0), 10.0)].into_iter()), "same moment");
        assert!(setting_off_near(from, 10.0, [(Vec3::new(0.3, 0.0, 0.0), 10.0 + SET_OFF_GAP_SECS * 0.5)].into_iter()), "a companion about to leave");
        assert!(!setting_off_near(from, 10.0, [(Vec3::new(0.3, 0.0, 0.0), 8.0)].into_iter()), "left a while ago");
        assert!(!setting_off_near(from, 10.0, [(Vec3::new(2.0, 0.0, 0.0), 10.0)].into_iter()), "further off");
        assert!(!setting_off_near(from, 10.0, [(Vec3::new(0.3, 3.0, 0.0), 10.0)].into_iter()), "another storey");
    }

    #[test]
    fn npc_tasks_initialises() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(npc_tasks);
        s.initialize(&mut w);
    }

    /// The crowd stroll shares the frame with avian's `SpatialQuery` (which reads every
    /// collider's `Position` / `Rotation`): its body query must stay disjoint (no B0001 panic).
    #[test]
    fn stroll_crowd_initialises() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(stroll_crowd);
        s.initialize(&mut w);
    }

    /// The player's game DB for the census tests (`OPENHL_TEST_GAMEDB`, else the newest in the
    /// OpenHL cache); `None` on a machine without one (the tests then skip).
    fn test_db() -> Option<PathBuf> {
        std::env::var_os("OPENHL_TEST_GAMEDB").map(PathBuf::from).or_else(|| {
            let cache = shared::paths::openhl_home()?.join("cache");
            std::fs::read_dir(cache).ok()?.flatten().map(|e| e.path().join("PhoenixGameData.sqlite")).filter(|p| p.is_file()).max_by_key(|p| p.metadata().and_then(|m| m.modified()).ok())
        })
    }

    /// A game day of the real schedule (the player's game DB) against bands from HL's data: every
    /// named character resolved at hh:15 of a Monday and a Saturday, by area, plus HL's seat-filler
    /// counts active per area. Prints the table (`cargo test -p server census_day -- --nocapture`).
    /// - nobody's free time puts a student in a professor's office / bedroom, a portrait, the
    ///   kitchens, another house's common room or a hamlet (the owner's "wrong area");
    /// - curfew: no student in the castle 22:30-06:00 (HL's student seat fillers end by 20:00);
    /// - weekday classes hold most of the school; breakfast / dinner fill the hall;
    /// - free time spreads over many places, common rooms at 20:15;
    /// - rain sends the free time indoors; at weekends some Years 3+ are in Hogsmeade.
    #[test]
    fn census_day() {
        let Some(db) = test_db() else {
            eprintln!("no game DB; skipping");
            return;
        };
        crate::props_cfg::register_all();
        let mut pop = Population::load(&db, [354430.0, -443246.0, -83000.0], 40, 90).unwrap();
        let castle = |c: &Census| c.areas.iter().filter(|(a, _)| !matches!(**a, "Elsewhere" | "Hogsmeade")).map(|(_, v)| v.0).sum::<u32>();
        let area = |c: &Census, a: &str| c.areas.get(a).map_or(0, |v| v.0);
        for (day, label) in [(1u8, "Mon"), (6u8, "Sat")] {
            eprintln!("== {label}: named students / other named / HL crowd count, by area");
            for h in 0..24u16 {
                let hhmm = h * 100 + 15;
                let c = pop.census(day, hhmm);
                eprintln!("{label} {hhmm:04} {}", c.line());
                if !hl_freetime() {
                    continue;
                }
                assert_eq!(c.misplaced, 0, "{label} {hhmm:04}: students' free time in a wrong area");
                if !(600..2230).contains(&hhmm) {
                    assert_eq!(castle(&c), 0, "{label} {hhmm:04}: students up in the castle after curfew");
                }
                // Outside lessons and meals (most of the school free): spread over many places.
                if (900..1900).contains(&hhmm) && (c.class + c.meal) * 2 < c.students {
                    // rc183: HL's roster leaves ~90 synthesized students (was 159): at least one place per 8 (at least 10, at most the old 25).
                    assert!(c.student_places >= (c.students / 8).clamp(10, 25), "{label} {hhmm:04}: free time bunched in {} places", c.student_places);
                }
            }
            let evening = pop.census(day, 2015);
            assert!(area(&evening, "CommonRooms") * 10 >= evening.students_up * 8, "{label} 20:15: common rooms {} of {}", area(&evening, "CommonRooms"), evening.students_up);
            let breakfast = pop.census(day, 815);
            let dinner = pop.census(day, 1815);
            assert!(area(&breakfast, "GreatHall") * 10 >= breakfast.students * 4 && area(&dinner, "GreatHall") * 10 >= dinner.students * 4, "{label}: meals {} / {} of {}", area(&breakfast, "GreatHall"), area(&dinner, "GreatHall"), dinner.students);
        }
        let class = pop.census(1, 1115);
        // rc183: three in four (was four in five before HL's own-day students left the synthesized week: 76 of 98).
        assert!(class.class * 4 >= class.students * 3, "Mon 11:15: {} of {} students in class", class.class, class.students);
        if !hl_freetime() {
            return;
        }
        let sat = (11..15).map(|h| area(&pop.census(6, h * 100 + 15), "Hogsmeade")).max().unwrap();
        assert!((10..=60).contains(&sat), "Sat: {sat} students in Hogsmeade at most");
        // Rain: free time indoors, outdoor seat fillers thinned, the village's shops and pubs fuller.
        let dry = pop.census(6, 1315).free_outdoors;
        pop.rain = 1.0;
        let wet = pop.census(6, 1315).free_outdoors;
        eprintln!("Sat 13:15 free time outdoors: dry {dry}, rain {wet}");
        let plaza = pop.crowd_rows.iter().find(|r| r.key == "HM_ThePlazaDay_T4").expect("HL's plaza row");
        let pub_ = pop.crowd_rows.iter().find(|r| r.key == "HM_ThreeBroomsticksT4Day").expect("HL's Three Broomsticks row");
        assert!(plaza.exposed && !pub_.exposed && pub_.indoor_village);
        assert_eq!(plaza.wanted(0.0), plaza.count);
        if rain_reactions() {
            assert!(dry > 5 && wet == 0, "rain shelter: dry {dry}, wet {wet}");
            assert!(plaza.wanted(1.0) < plaza.count && pub_.wanted(1.0) > pub_.count, "plaza {} pub {}", plaza.wanted(1.0), pub_.wanted(1.0));
        }
    }

    /// rc180 (owner rc178: the Fat Lady stood on the floor beside her frame): HL's painted subtypes are
    /// told apart from walkers (case as HL's `Registry` writes it, or not).
    #[test]
    fn painted_subtypes_are_not_walkers() {
        for s in ["PortraitCharacter", "AmbientPortrait", "portraitcharacter"] {
            assert!(is_painted_subtype(s), "{s}");
        }
        for s in ["Professor", "Student", "Ghost", "Townsperson", "Vendor", "Staff", "SortingHatCharacter", ""] {
            assert!(!is_painted_subtype(s), "{s}");
        }
    }

    /// rc180: with the player's game DB, no painted character is in the population (the Fat Lady and
    /// the 13 other `PortraitCharacter`s with `Main` rows), and the walkers are still there.
    #[test]
    fn painted_characters_stay_in_their_frames() {
        let Some(db) = test_db() else {
            eprintln!("no game DB; skipping");
            return;
        };
        crate::props_cfg::register_all();
        let pop = Population::load(&db, [354430.0, -443246.0, -83000.0], 40, 90).unwrap();
        for id in ["FatLady", "SirCadogan", "LibrarianPortrait", "OgleThePortrait", "EldritchDiggory", "Guardian1"] {
            assert!(!pop.npcs.iter().any(|d| d.id == id), "{id} spawned as a walker");
        }
        assert!(pop.npcs.iter().any(|d| d.id == "PercivalPippin"), "walkers still load");
    }

    /// rc123: Pippin asleep at Tue 01:00 = his shop is closed (with its opening time); at noon it is not.
    #[test]
    fn sleeping_shopkeeper_closes_the_shop() {
        let Some(db) = test_db() else {
            eprintln!("no game DB; skipping");
            return;
        };
        crate::props_cfg::register_all();
        let mut pop = Population::load(&db, [354430.0, -443246.0, -83000.0], 40, 90).unwrap();
        let mut at = |hhmm: u16| {
            pop.last_resolved = Some((2, hhmm));
            for n in 0..pop.npcs.len() {
                pop.state[n].doing = pop.resolve(n, 2, hhmm, None, None);
            }
            pop.closed_until("PercivalPippin")
        };
        let night = at(100);
        assert!(matches!(night, Some(Some(h)) if (300..=1200).contains(&h)), "Tue 01:00: {night:?}");
        assert_eq!(at(1200), None, "Tue 12:00");
    }

    /// rc125: Penny at work inside her shop (no body) keeps a counter at her spot and its doorway; not while her
    /// body is out, on her way there, held by an event or asleep.
    #[test]
    fn shopkeeper_inside_her_shop_keeps_a_counter() {
        let Some(db) = test_db() else {
            eprintln!("no game DB; skipping");
            return;
        };
        crate::props_cfg::register_all();
        let mut pop = Population::load(&db, [354430.0, -443246.0, -83000.0], 40, 90).unwrap();
        let n = pop.npcs.iter().position(|d| d.id == "Penny").expect("Penny");
        let set = |pop: &mut Population, hhmm: u16| {
            pop.last_resolved = Some((2, hhmm));
            pop.state[n].doing = pop.resolve(n, 2, hhmm, None, None);
        };
        let work = (0..144u16).map(|i| add_min(0, i * 10)).find(|&t| {
            set(&mut pop, t);
            matches!(&pop.state[n].doing, Doing::At { activity, .. } if activity.contains("Vendor"))
        });
        let work = work.expect("Penny keeps her shop on a Tuesday");
        set(&mut pop, work);
        let Doing::At { loc, .. } = pop.state[n].doing.clone() else { unreachable!() };
        let spot = pop.spot(n, loc);
        let up = Vec3::Y * FLOAT_HEIGHT;
        (pop.state[n].from, pop.state[n].to, pop.state[n].body) = (spot, spot, None);
        let shop = pop.locs[loc].feet;
        assert_eq!(pop.counter_points("Penny"), Some((pop.npcs[n].kind, vec![spot + up, shop + up])), "her spot and the client's prompt point");
        let door = spot + Vec3::new(1.0, 0.0, 0.0);
        pop.doors.insert(loc, door);
        assert_eq!(pop.counter_points("Penny").map(|c| c.1), Some(vec![spot + up, shop + up, door + up]), "her doorway too");
        pop.state[n].body = Some(Entity::PLACEHOLDER);
        assert_eq!(pop.counter_points("Penny"), None, "embodied: her body is the counter");
        pop.state[n].body = None;
        (pop.state[n].from, pop.state[n].depart) = (spot + Vec3::new(200.0, 0.0, 0.0), pop.clock);
        assert_eq!(pop.counter_points("Penny"), None, "still on her way");
        pop.state[n].from = spot;
        pop.hold_for_event("Penny", pop.clock + 60.0);
        assert_eq!(pop.counter_points("Penny"), None, "held by an event");
        pop.held.clear();
        pop.state[n].doing = Doing::Asleep;
        assert_eq!(pop.counter_points("Penny"), None, "asleep: the shop is closed");
        assert_eq!(pop.counter_points("NoSuchKeeper"), None);
    }

    /// The resolver's day for one student: asleep at night, up at a staggered time, in class on a
    /// weekday morning, at the house table for a meal, in the own common room at 20:15, in bed
    /// before curfew; free time holds one place for a block and moves on after it.
    #[test]
    fn student_day_by_hour() {
        let Some(db) = test_db() else {
            eprintln!("no game DB; skipping");
            return;
        };
        if !hl_freetime() {
            return;
        }
        crate::props_cfg::register_all();
        let pop = Population::load(&db, [354430.0, -443246.0, -83000.0], 40, 90).unwrap();
        // A synthesized student (no HL Main rows of their own).
        let n = (0..pop.npcs.len())
            .find(|&n| pop.npcs[n].student && pop.npcs[n].entries.iter().all(|e| matches!(e.act, Act::Class | Act::Meal | Act::Club) || e.activity.ends_with("_CommonRoom")))
            .unwrap();
        let d = &pop.npcs[n];
        let house = d.appearance.house.key_name();
        let at = |day: u8, t: u16| match pop.resolve(n, day, t, None, None) {
            Doing::At { loc, act, .. } => Some((pop.locs[loc].id.clone(), act)),
            Doing::Asleep => None,
        };
        assert_eq!(at(1, 300), None, "asleep at 03:00");
        assert_eq!(at(1, 2300), None, "in bed before curfew");
        let (bed, wake) = bed_wake(d.friends);
        assert!(bed <= tuning::BEDTIME.get() && sub_min(tuning::BEDTIME.get(), tuning::BED_STAGGER_MINS.get()) <= bed, "bed {bed}");
        assert!(wake >= tuning::WAKE.get() && wake <= add_min(tuning::WAKE.get(), tuning::BED_STAGGER_MINS.get()), "wake {wake}");
        assert!(matches!(at(2, 1015), Some((_, Act::Class))), "Tue 10:15 {:?}", at(2, 1015));
        assert_eq!(at(2, 2015).map(|x| x.0), Some(format!("HOG_{house}_CommonRoom")));
        let meal = (700..1000u16).step_by(5).filter(|t| t % 100 < 60).find_map(|t| at(2, t).filter(|x| x.1 == Act::Meal));
        assert_eq!(meal.map(|x| x.0), Some(format!("HOG_GreatHall_{house}")), "breakfast at the house table");
        // Saturday free time: a place held for a block, never a private room.
        let free: Vec<(u16, String)> = (1100..1700u16).step_by(5).filter(|t| t % 100 < 60).filter_map(|t| at(6, t).filter(|x| x.1 == Act::Free).map(|x| (t, x.0))).collect();
        let moves = free.windows(2).filter(|w| w[0].1 != w[1].1).count();
        assert!(moves <= 6, "Sat free time moved {moves} times in 6 h: {free:?}");
        assert!(free.iter().all(|(_, l)| !matches!(area_of(l), "Private" | "Elsewhere")), "{free:?}");
    }

    /// Free-time places come from HL's student seat-filler rows only; house places only for that house.
    #[test]
    fn free_spots_are_hl_student_places() {
        let Some(db) = test_db() else {
            eprintln!("no game DB; skipping");
            return;
        };
        crate::props_cfg::register_all();
        let pop = Population::load(&db, [354430.0, -443246.0, -83000.0], 40, 90).unwrap();
        assert!(pop.student_spots.len() > 60, "{} places", pop.student_spots.len());
        for s in &pop.student_spots {
            let id = &pop.locs[s.loc].id;
            assert!(!matches!(area_of(id), "Private" | "Elsewhere"), "{id}");
            if id.contains("CommonRoom") || id.starts_with("HOG_GreatHall_") {
                assert!(s.house.is_some_and(|h| id.contains(h.key_name())), "{id} {:?}", s.house);
            }
        }
        assert!(pop.student_spots.iter().any(|s| s.village) && pop.student_spots.iter().any(|s| s.outdoor));
    }

    #[test]
    fn outdoor_places() {
        for id in ["HOG_TransfigurationCourtyard", "HOG_ViaductBridge", "HOG_GroundsQ_Plaza", "HM_ThePlaza", "HM_LowerHighStreet", "HM_HogsheadAlley", "HM_Zonkos_NPCTraffic"] {
            assert!(outdoor(id), "{id}");
        }
        for id in ["HOG_Library", "HOG_Gryffindor_CommonRoom", "HOG_QuadNorthHall", "HOG_GreatHall_Slytherin", "HM_ThreeBroomsticks", "HM_Hogshead", "HM_Zonkos", "HM_Honeydukes"] {
            assert!(!outdoor(id), "{id}");
        }
        assert_eq!(area_of("HOG_Office_AesopSharp"), "Private");
        assert_eq!(area_of("HOG_Portrait_SirCadogan"), "Private");
        assert_eq!(area_of("HOG_Slytherin_CMN_Seatfillers_A"), "CommonRooms");
        assert_eq!(area_of("HM_ThePlaza"), "Hogsmeade");
    }

    #[test]
    fn stagger_helpers() {
        assert_eq!(sub_min(2130, 45), 2045);
        assert_eq!(sub_min(15, 30), 2345);
        assert_eq!(hhmm_min(2130), 1290);
        let keys: Vec<u64> = (0..200u64).map(|k| mix(k, 9)).collect();
        let beds: std::collections::HashSet<u16> = keys.iter().map(|&k| bed_wake(k).0).collect();
        assert!(beds.len() > 20, "bedtimes spread over {} minutes", beds.len());
        let evenings: Vec<(u16, u16)> = keys.iter().map(|&k| evening(k)).collect();
        assert!(evenings.iter().all(|(s, e)| (1940..=2015).contains(s) && s < e), "{evenings:?}");
    }

    /// Clearing away from a spell: straight away from the impact when that spot is fine, else turned.
    #[test]
    fn clear_spot_steps_away() {
        let step = tuning::SPELL_STEP_M.get();
        let impact = Vec3::ZERO;
        let from = Vec3::new(1.0, 0.0, 0.0);
        let to = clear_spot(impact, from, Some).unwrap();
        assert!((to - Vec3::new(step, 0.0, 0.0)).length() < 1e-4, "{to}");
        // Straight away blocked (a wall at +x): a turned spot, still the step's distance out.
        let to = clear_spot(impact, from, |p| (p.x < step - 0.1).then_some(p)).unwrap();
        assert!((to.length() - step).abs() < 1e-3 && to.z.abs() > 1.0, "{to}");
        assert!(clear_spot(impact, from, |_| None).is_none());
    }

    #[test]
    fn spell_clear_initialises() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(spell_clear);
        s.initialize(&mut w);
        let mut s = IntoSystem::into_system(follow_weather);
        s.initialize(&mut w);
    }

    #[test]
    fn ghost_looks() {
        assert_eq!(ghost_look("FatFriar", false), "SK_Ghost_FatFriar_Master");
        assert!(ghost_look("T3GhostFemale1", true).contains("_F_"));
    }

    /// Owner report (1.0.5, Clock Tower): the Fat Friar hung in place. A ghost's haunt points are spread
    /// over its location (HL's station spots there, else its volume), each a visible drift away.
    #[test]
    fn ghost_haunt_points_move() {
        // HL's `HOG_ClockTower`: a 8.4 x 26.5 m volume turned 117 degrees.
        let vol = Vol { center: Vec3::new(10.0, 2.4, -20.0), half: Vec2::new(4.2, 13.25), half_y: 2.4, rot: 117f32.to_radians() };
        let l = Loc { id: "HOG_ClockTower".into(), feet: Vec3::new(10.0, 0.0, -20.0), yaw: 0.0, radius: 2.5, vol: Some(vol), siblings: vec![] };
        let from = l.feet;
        let pts: Vec<Vec3> = (0..64u64).map(|k| haunt_point(&l, &[], from, hash("FatFriar", k))).collect();
        for p in &pts {
            assert!(vol.contains(*p, 0.01), "{p} outside the haunt");
            assert_eq!(p.y, 0.0);
        }
        let span = pts.iter().flat_map(|a| pts.iter().map(move |b| a.distance(*b))).fold(0.0, f32::max);
        assert!(span > 15.0, "the haunt's points span only {span:.1} m");
        // HL's spots win, and never the one the ghost hovers at.
        let spots = [from + Vec3::new(1.0, 0.0, 0.0), from + Vec3::new(8.0, 0.0, 3.0), from + Vec3::new(-6.0, 0.0, -9.0)];
        for k in 0..16u64 {
            let p = haunt_point(&l, &spots, from, hash("FatFriar", k));
            assert!(spots[1..].contains(&p), "{p}");
        }
        // Only a spot beside it: a point of the volume instead.
        assert!(haunt_point(&l, &spots[..1], from, 7).distance(from) > 0.0);
    }

    #[test]
    fn ghost_glides_through_to_its_goal() {
        let (mut at, to) = (Vec3::ZERO, Vec3::new(6.0, 0.5, -8.0));
        let mut secs = 0.0;
        loop {
            let (next, v, done) = glide_step(at, to, 0.7, 0.05);
            secs += 0.05;
            if done {
                assert_eq!((next, v), (to, Vec3::ZERO));
                break;
            }
            assert!((v.length() - 0.7).abs() < 1e-4 && next.distance(at) <= 0.7 * 0.05 + 1e-4);
            at = next;
            assert!(secs < 30.0, "never arrived");
        }
        assert!((secs - to.length() / 0.7).abs() < 0.1, "{secs}");
    }

    #[test]
    fn glide_ghosts_initialises() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(glide_ghosts);
        s.initialize(&mut w);
    }
}
