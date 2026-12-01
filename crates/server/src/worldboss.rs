//! rc102 (progression.md §2.1, §4.2, §6.2, §6.4; economy.md §2.3): **world bosses**, HL's own Infamous Foes.
//!
//! - **Who**: HL's Infamous Foes (`EnemyDefinitionNamed` rows with a kill lock, the collection HL counts) whose
//!   body is one of [`FAMILIES`] (the doc's "troll chieftains and named dark wizards"). The body is the foe's own
//!   `ObjectClass` (an ordinary enemy of `enemies`, its AI and combat untouched), the name HL's own (its string
//!   table, read at run time; a split of the id until it is in).
//! - **Where**: one slot per Contested region ([`crate::gathering::CONTESTED_REGIONS`]) that has a lair, each on its
//!   own timer (§6.4: each zone process owns its own: `world_state` `worldboss:<region>`, kept per realm). A lair is
//!   the foe's own HL spot when that is Contested, else one of HL's spawn volumes of its family in the region
//!   (HL puts its trolls and dark wizards in the Wilds and the castle's valley, the new-player ring).
//! - **When**: [`SPAWN_MIN_S`]-[`SPAWN_MAX_S`] after the last kill (2-4 h), the first [`FIRST_S`] after a fresh start
//!   (staggered by slot). Up until defeated. [`WARN_S`] before, the foe is named; everyone online is told (HL's
//!   happening toast), a player who joins meanwhile too, "What next?" points at the lair (Years from
//!   [`GUIDE_YEAR`]) and the kill makes the Prophet.
//! - **The fight**: the lair is a one-body spawner; it wakes like any volume and scales for everyone of its world
//!   within [`PARTY_M`] then ([`scale`]: §6.2's HP × (1 + 0.75 (n − 1)), damage × (1 + 0.1 (n − 1)), on top of
//!   [`HP_MUL`] / [`DMG_MUL`], at least [`HP_MIN`] health solo), and enrages at half health like HL's named bosses.
//!   §6.2's n is who fights: a contributor past that count raises it ([`rescale`], [`RESCALE`]; never down, the
//!   health fraction kept, up to [`PARTY_MAX`]).
//! - **Credit** ([`credited`], §2.1): everyone who dealt [`CREDIT_SHARE`] of its max health ([`CREDIT_SHARE_CROWD`]
//!   past [`CROWD_AT`] contributors) and was still there at the kill (within [`CREDIT_RADIUS_M`], or hit it in the
//!   last [`RECENT_S`]: a fighter knocked out to the Hospital Wing keeps it). A tag, or a fight left early, is nothing.
//!   Health healed or shielded on an ally in the fight counts as damage at [`SUPPORT_RATE`] ([`support_credit`]).
//! - **Rewards**, per credited character: [`RANK`] × kill XP (§2.1, the group share as any kill), [`HOUSE_POINTS`]
//!   (§4.2, inside the weekly cap), and personal loot (§6.4) once per foe a week ([`LOOT_WEEKLY`]): [`DROPS`] of the
//!   body's HL drop, and HL's own `E_NamedEnemy` roll (an Epic or Legendary piece), counted against the account's
//!   daily Epic-or-better allowance (`dungeon.rare_daily`, past it a Rare piece). No gold.
//!
//! Off by default ([`ENABLED`]): the announcements and the guide send players onto Contested ground, where the open
//! new-player questions (the Forest permit, new-player protection) are the owner's. Console: `/worldboss`.

#![allow(clippy::type_complexity, clippy::too_many_arguments)]

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::Path,
    sync::{Mutex, RwLock, mpsc},
};

use avian3d::prelude::Position;
use bevy::prelude::*;
use lightyear::prelude::{MessageSender, server::ClientOf};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use shared::{
    combat::{PlayerId, Vitals},
    enemy::Creature,
    inventory::Rarity,
    net::{PlayerName, PlayerWorld, ReliableChannel},
    quests::{NoticeKind, QuestNotice, Suggestion, Txt},
    school::{SchoolEvent, SchoolEventKind},
};

use crate::{
    ServerPlayer,
    persist::Persisted,
    quests::Quester,
    school::{SchoolData, Student, house::HouseLedger, xp::CombatXp},
    store::{Store, now, quests::QuestOp},
};

pub mod tuning {
    shared::tunables! {
        prefix = "worldboss";
        /// World bosses (HL's Infamous Foes on Contested ground). Off: none spawn, a boss up is retired.
        #[prop()]
        pub static ENABLED: bool = false;
        /// The client kinds a foe's body may be (progression §6.4: trolls and dark wizards), comma-separated.
        #[prop()]
        pub static FAMILIES: String = "troll,darkwizard".to_owned();
        /// Shortest wait after a kill before the slot's next foe (s).
        #[prop(unit = "s", min = 60.0)]
        pub static SPAWN_MIN_S: u32 = 7200;
        /// Longest wait after a kill (s).
        #[prop(unit = "s", min = 60.0)]
        pub static SPAWN_MAX_S: u32 = 14400;
        /// A slot with no record (a fresh world) first spawns this long after start, times its place in the list (s).
        #[prop(unit = "s", min = 0.0)]
        pub static FIRST_S: u32 = 900;
        /// The foe is named and everyone told this long before it appears (s; 0: only when it appears).
        #[prop(unit = "s", min = 0.0)]
        pub static WARN_S: u32 = 600;
        /// Health over the body's own HL health, before the group scaling.
        #[prop(min = 1.0, max = 20.0)]
        pub static HP_MUL: f32 = 3.0;
        /// A solo world boss has at least this much health (HL's named dark wizards are 45-hp bodies; a troll 500).
        #[prop(min = 0.0, max = 20000.0)]
        pub static HP_MIN: f32 = 900.0;
        /// Melee damage over the body's own, before the group scaling (casts aren't scaled: docs/design/enemies.md §8).
        #[prop(min = 0.5, max = 5.0)]
        pub static DMG_MUL: f32 = 1.2;
        /// Everyone of its world within this of the lair when it wakes counts for its scaling (m).
        #[prop(unit = "m", min = 0.0)]
        pub static PARTY_M: f32 = 80.0;
        /// Most participants a world boss scales for.
        #[prop(min = 1.0, max = 64.0)]
        pub static PARTY_MAX: u32 = 10;
        /// The lair wakes when a player comes this close (m).
        #[prop(unit = "m", min = 10.0, max = 120.0)]
        pub static WAKE_M: f32 = 50.0;
        /// Credit: this share of its max health dealt (progression §2.1).
        #[prop(min = 0.0, max = 1.0)]
        pub static CREDIT_SHARE: f32 = 0.10;
        /// Credit past `worldboss.crowd_at` contributors.
        #[prop(min = 0.0, max = 1.0)]
        pub static CREDIT_SHARE_CROWD: f32 = 0.03;
        /// More contributors than this: the crowd share.
        #[prop(min = 1.0)]
        pub static CROWD_AT: u32 = 10;
        /// Credit needs the fighter within this of the kill (m) ...
        #[prop(unit = "m", min = 0.0)]
        pub static CREDIT_RADIUS_M: f32 = 100.0;
        /// ... or a hit on it this recently (s): a fighter knocked out mid-fight keeps the credit.
        #[prop(unit = "s", min = 0.0)]
        pub static RECENT_S: f32 = 120.0;
        /// Credit: each point of health healed or shielded on an ally in the fight counts as this much damage (0: none).
        #[prop(min = 0.0, max = 10.0)]
        pub static SUPPORT_RATE: f32 = 2.0;
        /// An ally is in the fight while their last hit on the boss is this recent (s).
        #[prop(unit = "s", min = 1.0)]
        pub static ENGAGED_S: f32 = 30.0;
        /// Health follows the fighters: a contributor past the count it was scaled for raises it (never lowers it).
        #[prop()]
        pub static RESCALE: bool = true;
        /// Kill XP multiplier (progression §2.1: world boss 40).
        #[prop(min = 0.0, max = 100.0)]
        pub static RANK: f32 = 40.0;
        /// House points per credit (progression §4.2), inside the weekly cap (0: none).
        #[prop(min = 0.0, max = 50.0)]
        pub static HOUSE_POINTS: i32 = 10;
        /// Units of the body's HL drop (`EnemyDefinition.Drop1`) in each credited character's loot (0: none).
        #[prop(min = 0.0, max = 20.0)]
        pub static DROPS: u32 = 3;
        /// HL's own named-enemy gear roll (`E_NamedEnemy`) in the loot.
        #[prop()]
        pub static GEAR: bool = true;
        /// Loot once per foe per character a real week (XP and house points every kill).
        #[prop()]
        pub static LOOT_WEEKLY: bool = true;
        /// "What next?" names a world boss to students from this Year.
        #[prop(min = 1.0, max = 7.0)]
        pub static GUIDE_YEAR: u32 = 3;
    }
}
pub use tuning::*;

/// The `world_state` key prefix (per realm: `store::realm::local_key`).
pub const WS_PREFIX: &str = "worldboss:";
/// Quest counters: the week a character last looted a foe (+1), and their world-boss credits.
pub fn loot_key(foe: &str) -> String {
    format!("worldboss:{foe}")
}
pub const KILLS_KEY: &str = "worldboss:kills";
/// The `economy_daily` allowance the gear counts against (the dungeons' Epic-or-better finds).
const RARE_TALLY: &str = crate::dungeon_loot::RARE_TALLY;

/// A world boss's lair and body (on the spawner and the body).
#[derive(Clone, Debug, PartialEq)]
pub struct FoeTag {
    /// The slot (its Contested region).
    pub slot: String,
    /// HL's `EnemyDefinitionNamed.RegistryID`.
    pub foe: String,
    pub name: String,
    /// The slot's spawn number (ids the kill: house point idempotency, the loot claim).
    pub spawn: u64,
    /// The participants its health is scaled for (set at the wake, raised by latecomers).
    pub party: u32,
}

/// On a world boss's body (server only, never replicated).
#[derive(Component, Clone, Debug)]
pub struct WorldBoss(pub FoeTag);

/// What `enemies` places: a lair per boss up.
#[derive(Clone, Debug, PartialEq)]
pub struct Order {
    pub key: String,
    pub class: String,
    pub center: Vec3,
    pub tag: FoeTag,
}

static ORDERS: RwLock<Vec<Order>> = RwLock::new(Vec::new());
/// "What next?" lines: (text, why, lair).
static GUIDE: RwLock<Vec<(String, String, Vec3)>> = RwLock::new(Vec::new());

/// The lairs `enemies` should hold now.
pub fn orders() -> Vec<Order> {
    ORDERS.read().map(|o| o.clone()).unwrap_or_default()
}

fn publish(orders: Vec<Order>, guide: Vec<(String, String, Vec3)>) {
    if let Ok(mut o) = ORDERS.write() {
        *o = orders;
    }
    if let Ok(mut g) = GUIDE.write() {
        *g = guide;
    }
}

/// "What next?": the nearest world boss up (or about to be), for a student of `year` at `pos`.
pub fn suggestion(year: u8, pos: Vec3) -> Option<Suggestion> {
    if (year as u32) < GUIDE_YEAR.get() {
        return None;
    }
    let g = GUIDE.read().ok()?;
    let (text, why, at) = g.iter().min_by(|a, b| a.2.distance(pos).total_cmp(&b.2.distance(pos)))?;
    Some(Suggestion { text: text.clone(), why: format!("{why}, {:.0} m away", at.distance(pos)), at: Some(*at), quest: None })
}

/// Progression §6.2 for `n` participants, capped: health × (1 + 0.75 (n − 1)), damage × (1 + 0.1 (n − 1)).
fn group(n: u32) -> (f32, f32) {
    let n = n.clamp(1, PARTY_MAX.get().max(1)) as f32;
    (1.0 + 0.75 * (n - 1.0), 1.0 + 0.1 * (n - 1.0))
}

/// Health and outgoing-damage multipliers for `n` participants (progression §6.2 on top of the base) of a body with
/// `body_hp` health of its own.
pub fn scale(n: u32, body_hp: f32) -> (f32, f32) {
    let base = HP_MUL.get().max(HP_MIN.get() / body_hp.max(1.0));
    let (h, d) = group(n);
    (base * h, DMG_MUL.get() * d)
}

/// Latecomers: a boss scaled for `party` that now has `n` contributors is raised to (participants, health ×,
/// damage ×); `None` when that is no more (never down; capped at [`PARTY_MAX`]).
pub fn rescale(party: u32, n: u32) -> Option<(u32, f32, f32)> {
    let cap = PARTY_MAX.get().max(1);
    let (from, to) = (party.clamp(1, cap), n.min(cap));
    (to > from).then(|| {
        let (a, b) = (group(from), group(to));
        (to, b.0 / a.0, b.1 / a.1)
    })
}

// ---------------------------------------------------------------------------
// HL's foes and the lairs
// ---------------------------------------------------------------------------

/// One of HL's Infamous Foes.
#[derive(Clone, Debug, PartialEq)]
pub struct Foe {
    pub id: String,
    /// The body (`ObjectClass`).
    pub class: String,
    /// The body's client kind (`troll`, `darkwizard`).
    pub kind: &'static str,
    pub name: String,
    /// HL's Overland spawn spot (Bevy metres), if it has one.
    pub home: Option<Vec3>,
    /// HL's loot roll: (rarity, weight).
    pub gear: Vec<(Rarity, f32)>,
    /// The body's HL drop (`EnemyDefinition.Drop1`).
    pub drop: Option<String>,
}

/// `Named_Troll_Armored_1` → "Armored Troll", `TempesteThorne` → "Tempeste Thorne" (until HL's own name is in).
pub fn fallback_name(id: &str) -> String {
    if let Some(rest) = id.strip_prefix("Named_") {
        let parts: Vec<&str> = rest.split('_').filter(|p| !p.chars().all(|c| c.is_ascii_digit())).collect();
        return match parts.as_slice() {
            [fam, rest @ ..] if !rest.is_empty() => format!("{} {fam}", rest.join(" ")),
            _ => parts.join(" "),
        };
    }
    let mut out = String::new();
    for (i, c) in id.chars().enumerate() {
        if i > 0 && c.is_uppercase() && !out.ends_with(' ') {
            out.push(' ');
        }
        out.push(if c == '_' { ' ' } else { c });
    }
    out
}

/// `ForbiddenForestRegion` → "Forbidden Forest".
pub fn region_name(key: &str) -> String {
    fallback_name(key.strip_suffix("Region").unwrap_or(key))
}

fn parse_loc(s: &str) -> Option<[f64; 3]> {
    let mut v = [0.0; 3];
    for (i, part) in s.split('_').enumerate().take(3) {
        v[i] = part.split_once('=')?.1.parse().ok()?;
    }
    Some(v)
}

/// HL's Infamous Foes from the game DB, bodies `kind` maps (`enemies::kind_of`), homes in Bevy metres.
pub fn load_roster(db: &Path, origin: [f32; 3], kind: impl Fn(&str) -> Option<&'static str>) -> Vec<Foe> {
    let Ok(c) = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY) else { return vec![] };
    let rows: Vec<(String, String, Option<String>, Option<String>)> = c
        .prepare("SELECT n.RegistryID, n.ObjectClass, n.LootDrop, e.Drop1 FROM EnemyDefinitionNamed n LEFT JOIN EnemyDefinition e ON e.EnemyID = n.ObjectClass WHERE n.KilledLockID IS NOT NULL ORDER BY n.RegistryID")
        .and_then(|mut s| s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect())
        .unwrap_or_default();
    let mut out = vec![];
    for (id, class, loot, drop) in rows {
        let Some(k) = kind(&class) else { continue };
        // HL's Overland spot: not a dungeon, mission, tent interior or other sublevel world.
        let home = c
            .prepare("SELECT UMap, Location FROM DEV_CharacterSpawnLocations WHERE Character = ?1 ORDER BY UMap, Location")
            .and_then(|mut s| s.query_map([&id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?.collect::<Result<Vec<_>, _>>())
            .unwrap_or_default()
            .into_iter()
            .filter(|(m, _)| {
                let l = m.to_ascii_lowercase();
                !l.contains("dungeon") && !l.contains("interior") && !l.contains("mission") && !l.starts_with("sub_")
            })
            .find_map(|(_, l)| parse_loc(&l))
            .map(|u| Vec3::new((u[0] - origin[0] as f64) as f32, (u[2] - origin[2] as f64) as f32, (u[1] - origin[1] as f64) as f32) * 0.01);
        let gear: Vec<(Rarity, f32)> = loot
            .map(|cat| {
                c.prepare("SELECT ContainerID, ContainerRandomWeight FROM LootContainerContents WHERE LootCategoryID = ?1 ORDER BY ContainerID")
                    .and_then(|mut s| s.query_map([&cat], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?)))?.collect::<Result<Vec<_>, _>>())
                    .unwrap_or_default()
            })
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(cid, w)| ["Legendary", "Epic", "Rare"].iter().find(|r| cid.ends_with(*r)).map(|r| (Rarity::from_db(r), w as f32)))
            .collect();
        out.push(Foe { name: fallback_name(&id), id, class, kind: k, home, gear, drop: drop.filter(|d| !d.is_empty()) });
    }
    out
}

/// A Contested spawn volume a foe can stand at.
#[derive(Clone, Debug, PartialEq)]
pub struct Lair {
    pub region: String,
    pub center: Vec3,
    pub kinds: Vec<&'static str>,
}

/// The lairs: HL's Overland volumes on Contested ground (`region_of`: the Contested region at a point, if any).
pub fn lairs(volumes: &[(String, Vec3, Vec<&'static str>)], region_of: impl Fn(Vec3) -> Option<String>) -> Vec<Lair> {
    volumes.iter().filter_map(|(_, c, k)| region_of(*c).map(|region| Lair { region, center: *c, kinds: k.clone() })).collect()
}

/// The foes a region's slot can hold (indices into `roster`): a lair of their kind there.
pub fn slot_roster(roster: &[Foe], lairs: &[Lair], region: &str, families: &[&str]) -> Vec<usize> {
    (0..roster.len()).filter(|&i| families.contains(&roster[i].kind) && lairs.iter().any(|l| l.region == region && l.kinds.contains(&roster[i].kind))).collect()
}

/// Where foe `f` stands for the slot's spawn `n`: its own HL spot when that is in the region, else one of the
/// region's lairs of its kind (in turn).
pub fn lair_for(f: &Foe, lairs: &[Lair], region: &str, n: u64, home_region: Option<&str>) -> Option<Vec3> {
    if let (Some(h), Some(r)) = (f.home, home_region)
        && r == region
    {
        return Some(h);
    }
    let mine: Vec<&Lair> = lairs.iter().filter(|l| l.region == region && l.kinds.contains(&f.kind)).collect();
    (!mine.is_empty()).then(|| mine[(n as usize) % mine.len()].center)
}

/// The slot's next foe: the rotation from spawn `n`, skipping foes up in another slot.
pub fn pick(slot_roster: &[usize], n: u64, busy: &HashSet<usize>) -> Option<usize> {
    let k = slot_roster.len();
    (0..k).map(|j| slot_roster[(n as usize + j) % k]).find(|i| !busy.contains(i))
}

// ---------------------------------------------------------------------------
// The schedule
// ---------------------------------------------------------------------------

/// A boss up (or named, about to be).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Up {
    pub foe: String,
    pub at: [f32; 3],
    pub spawn: u64,
    /// Unix seconds it appeared (0: only named so far).
    pub since: i64,
}

/// One slot's record (`world_state` `worldboss:<region>`).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Slot {
    /// Unix seconds the next foe appears.
    pub next: i64,
    /// The foe named ahead of time, or up.
    pub up: Option<Up>,
    /// Spawns so far (the rotation).
    pub n: u64,
    pub kills: u64,
    /// The last kill: (foe, unix, credited names).
    #[serde(default)]
    pub last: Option<(String, i64, Vec<String>)>,
}

/// The wait after a kill: uniform in [min, max] by the slot's seed.
pub fn next_gap(seed: &str, min: u32, max: u32) -> i64 {
    let (lo, hi) = (min.min(max) as i64, min.max(max) as i64);
    let h = shared::gathering::stable_id(seed);
    lo + (h % (hi - lo + 1) as u64) as i64
}

/// What a slot does at `now`.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Wait,
    /// Name the next foe (the warning).
    Name,
    /// It appears.
    Appear,
}

pub fn step(s: &Slot, now: i64, warn_s: i64) -> Step {
    match &s.up {
        Some(u) if u.since > 0 => Step::Wait,
        Some(_) if now >= s.next => Step::Appear,
        Some(_) => Step::Wait,
        None if now >= s.next => Step::Appear,
        None if warn_s > 0 && now >= s.next - warn_s => Step::Name,
        None => Step::Wait,
    }
}

/// The slot after its boss fell at `now`: the next one in [`next_gap`].
pub fn after_kill(s: &mut Slot, region: &str, now: i64, names: Vec<String>) {
    if let Some(u) = s.up.take() {
        s.last = Some((u.foe, now, names));
    }
    s.kills += 1;
    s.next = now + next_gap(&format!("{region}#{}", s.n), SPAWN_MIN_S.get(), SPAWN_MAX_S.get());
}

// ---------------------------------------------------------------------------
// Credit and loot
// ---------------------------------------------------------------------------

/// Who is credited for a kill (progression §2.1): `damage` by attacker = (dealt, last hit, real s); `present`: still
/// there at the kill. The share falls to the crowd share past `crowd_at` contributors.
pub fn credited(damage: &HashMap<u64, (f32, f32)>, max_hp: f32, present: &HashSet<u64>, now: f32) -> Vec<u64> {
    let share = if damage.len() as u32 > CROWD_AT.get() { CREDIT_SHARE_CROWD.get() } else { CREDIT_SHARE.get() };
    let need = share * max_hp.max(1.0);
    let mut v: Vec<u64> = damage.iter().filter(|(id, (d, last))| *d >= need && (present.contains(id) || now - last <= RECENT_S.get())).map(|(id, _)| *id).collect();
    v.sort_unstable();
    v
}

/// Health `amount` healed or shielded on player `to` by player `by`. Whatever heals or shields another player
/// writes it to [`SupportEvents`] (HL's own healing and Protego are the caster's own, so nothing does yet).
#[derive(Clone, Debug, PartialEq)]
pub struct Support {
    pub by: u64,
    pub to: u64,
    pub amount: f32,
}

/// This frame's [`Support`], drained by [`track`].
#[derive(Resource, Default)]
pub struct SupportEvents(pub Vec<Support>);

/// Progression §2.1's support credit: health healed or shielded on an ally who hit this boss in the last
/// [`ENGAGED_S`] (`hit`: player → last hit, real s), as damage at [`SUPPORT_RATE`]. Never for oneself.
pub fn support_credit(hit: &HashMap<u64, f32>, s: &Support, now: f32) -> f32 {
    let engaged = hit.get(&s.to).is_some_and(|last| now - last <= ENGAGED_S.get());
    if s.by == s.to || !engaged { 0.0 } else { s.amount.max(0.0) * SUPPORT_RATE.get() }
}

/// Loot is due for a character whose counter says `last` (the week looted + 1; 0: never), in `week`.
pub fn loot_due(last: u64, week: i64, weekly: bool) -> bool {
    !weekly || last != (week + 1) as u64
}

/// HL's weighted rarity roll (`u` in [0, 1)).
pub fn roll_rarity(gear: &[(Rarity, f32)], u: f32) -> Option<Rarity> {
    let total: f32 = gear.iter().map(|g| g.1.max(0.0)).sum();
    if total <= 0.0 {
        return None;
    }
    let mut x = u.clamp(0.0, 0.999_999) * total;
    for (r, w) in gear {
        if x < w.max(0.0) {
            return Some(*r);
        }
        x -= w.max(0.0);
    }
    gear.last().map(|g| g.0)
}

/// An Epic-or-better piece past the account's daily allowance comes out Rare.
pub fn capped(r: Rarity, rare_left: u32) -> Rarity {
    if matches!(r, Rarity::Epic | Rarity::Legendary) && rare_left == 0 { Rarity::Rare } else { r }
}

/// A seeded uniform in [0, 1) (splitmix64 over the id's hash: short seeds differ in their low bits only).
fn u01(seed: &str) -> f32 {
    let mut z = shared::gathering::stable_id(seed).wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    ((z ^ (z >> 31)) >> 40) as f32 / (1u64 << 24) as f32
}

// ---------------------------------------------------------------------------
// State and systems
// ---------------------------------------------------------------------------

/// One boss's fight: its max health, contributions by player (credit, last contribution), last hits by player.
#[derive(Default)]
struct Fight {
    max_hp: f32,
    by: HashMap<u64, (f32, f32)>,
    hit: HashMap<u64, f32>,
}

/// A boss that fell, for [`reward`].
#[derive(Clone, Debug)]
pub struct Kill {
    pub tag: FoeTag,
    /// HL's tier of the body (`Creature::level`) and where it fell (the XP band).
    pub tier: u8,
    pub feet: Vec3,
    pub credited: Vec<u64>,
    pub contributors: usize,
}

#[derive(Resource, Default)]
pub struct WorldBosses {
    pub roster: Vec<Foe>,
    pub lairs: Option<Vec<Lair>>,
    /// Region of each foe's HL home (if Contested).
    home_regions: Vec<Option<String>>,
    pub slots: BTreeMap<String, Slot>,
    pub loaded: bool,
    loading: Option<Mutex<mpsc::Receiver<anyhow::Result<Vec<(String, String)>>>>>,
    names: Option<Mutex<mpsc::Receiver<HashMap<String, String>>>>,
    /// Boss body (`PlayerId`) → its fight.
    damage: HashMap<u64, Fight>,
    dmg_cursor: usize,
    loot_cursor: usize,
    pub kills: Vec<Kill>,
    told: HashSet<Entity>,
    /// Announcements to send: (header, text, to a newcomer only).
    toasts: Vec<(String, String)>,
    pub paid: u64,
}

impl WorldBosses {
    fn foe(&self, id: &str) -> Option<(usize, &Foe)> {
        self.roster.iter().enumerate().find(|(_, f)| f.id == id)
    }
    fn name_of(&self, id: &str) -> String {
        self.foe(id).map_or_else(|| fallback_name(id), |(_, f)| f.name.clone())
    }
    fn save(&self, store: Option<&Store>, region: &str) {
        let (Some(store), Some(s)) = (store, self.slots.get(region)) else { return };
        let (k, v) = (format!("{WS_PREFIX}{region}"), serde_json::to_string(s).unwrap_or_default());
        store.save("world boss", move |r| r.set_world_state(&k, Some(&v), now()));
    }
}

static CONSOLE: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Console `/worldboss` (main.rs forwards it).
pub fn push_console(line: String) {
    if let Ok(mut c) = CONSOLE.lock() {
        c.push(line);
    }
}

pub struct WorldBossPlugin {
    pub db: Option<std::path::PathBuf>,
    pub provider: Option<std::sync::Arc<hlassets::provider::Provider>>,
}

impl Plugin for WorldBossPlugin {
    fn build(&self, app: &mut App) {
        let origin = app.world().get_resource::<crate::ServerSettings>().and_then(|s| s.world.as_ref().map(|w| w.origin_ue_cm)).unwrap_or([354430.0, -443246.0, -83000.0]);
        let roster = self.db.as_deref().map(|db| load_roster(db, origin, crate::enemies::kind_of)).unwrap_or_default();
        info!("worldboss: {} of HL's Infamous Foes ({}){}", roster.len(), roster.iter().map(|f| format!("{} as {}", f.id, f.class)).collect::<Vec<_>>().join(", "), if ENABLED.get() { "" } else { "; off (worldboss.enabled)" });
        // HL's own names for them, from its string table (the RegistryID is the key).
        let names = self.provider.clone().filter(|_| !roster.is_empty()).map(|p| {
            let (tx, rx) = mpsc::channel();
            let ids: Vec<String> = roster.iter().map(|f| f.id.clone()).collect();
            std::thread::spawn(move || {
                if let Ok(d) = hlassets::decode::loc::load(&p, "enus") {
                    let _ = tx.send(ids.iter().filter_map(|i| d.map.get(i).filter(|s| !s.trim().is_empty()).map(|s| (i.clone(), s.trim().to_owned()))).collect());
                }
            });
            Mutex::new(rx)
        });
        app.insert_resource(WorldBosses { roster, names, ..default() }).init_resource::<SupportEvents>().add_systems(Update, (tick, (track, reward).chain()));
    }
}

/// Once a second: the stored slots, HL's names, the lairs, the schedule, the orders, the announcements.
pub fn tick(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    mut wb: ResMut<WorldBosses>,
    store: Option<Res<Store>>,
    (enemies, regions, rules): (Option<Res<crate::enemies::Enemies>>, Option<Res<crate::gathering::RegionIndex>>, Option<Res<crate::gathering::NodeRules>>),
    players: Query<(Entity, &ServerPlayer)>,
    mut notices: Query<&mut MessageSender<QuestNotice>, With<ClientOf>>,
) {
    let t = time.elapsed_secs();
    let wb = &mut *wb;
    console(wb, store.as_deref());
    if t < *next {
        return;
    }
    *next = t + 1.0;
    // The stored slots (once).
    if !wb.loaded {
        match (store.as_deref(), wb.loading.take()) {
            (None, _) => wb.loaded = true,
            (Some(s), None) => wb.loading = Some(Mutex::new(s.call(|r| r.world_state()))),
            (Some(_), Some(rx)) => match rx.lock().map(|r| r.try_recv()).unwrap_or(Err(mpsc::TryRecvError::Disconnected)) {
                Err(mpsc::TryRecvError::Empty) => wb.loading = Some(rx),
                Ok(Ok(rows)) => {
                    for (k, v) in rows {
                        if let (Some(region), Ok(s)) = (k.strip_prefix(WS_PREFIX), serde_json::from_str::<Slot>(&v)) {
                            info!("worldboss: {region}: {} kill(s), {}", s.kills, slot_line(&s, now(), fallback_name));
                            wb.slots.insert(region.to_owned(), s);
                        }
                    }
                    wb.loaded = true;
                }
                other => {
                    error!("worldboss: loading world_state failed ({:?}); no world bosses", other.err());
                    return;
                }
            },
        }
        if !wb.loaded {
            return;
        }
    }
    if let Some(rx) = wb.names.take() {
        let got = rx.lock().map(|r| r.try_recv()).unwrap_or(Err(mpsc::TryRecvError::Disconnected));
        match got {
            Ok(names) => {
                for f in &mut wb.roster {
                    if let Some(n) = names.get(&f.id) {
                        f.name = n.clone();
                    }
                }
                info!("worldboss: HL's names for {} foe(s)", names.len());
            }
            Err(mpsc::TryRecvError::Empty) => wb.names = Some(rx),
            Err(_) => {}
        }
    }
    // The lairs, once the volumes and the region outlines are in.
    if wb.lairs.is_none()
        && let (Some(en), Some(regions)) = (enemies.as_deref(), regions.as_deref())
    {
        let vols = en.overland_volumes();
        if !vols.is_empty() {
            let rules = rules.as_deref().copied().unwrap_or_else(crate::gathering::NodeRules::env);
            let contested = |p: Vec3| match regions.zone_at(p, &rules) {
                (crate::gathering::Zone::Contested, Some(r)) => Some(r.to_owned()),
                _ => None,
            };
            let lairs = lairs(&vols, contested);
            wb.home_regions = wb.roster.iter().map(|f| f.home.and_then(contested)).collect();
            let mut by: BTreeMap<&str, usize> = BTreeMap::new();
            for l in &lairs {
                *by.entry(l.region.as_str()).or_default() += 1;
            }
            info!("worldboss: {} Contested lair volume(s) {:?}", lairs.len(), by);
            wb.roster.retain(|f| en.has_body(&f.class));
            wb.lairs = Some(lairs);
        }
    }
    let Some(lairs) = wb.lairs.clone() else { return };
    if !ENABLED.get() {
        publish(vec![], vec![]);
        return;
    }
    let unix = now();
    let fams: Vec<String> = FAMILIES.get().split(',').map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).collect();
    let fams: Vec<&str> = fams.iter().map(String::as_str).collect();
    let regions: Vec<String> = crate::gathering::CONTESTED_REGIONS.get();
    let mut orders = vec![];
    let mut guide = vec![];
    for (ix, region) in regions.iter().enumerate() {
        let roster = slot_roster(&wb.roster, &lairs, region, &fams);
        if roster.is_empty() {
            continue;
        }
        if !wb.slots.contains_key(region) {
            wb.slots.insert(region.clone(), Slot { next: unix + FIRST_S.get() as i64 * (ix as i64 + 1), ..default() });
            wb.save(store.as_deref(), region);
        }
        let busy: HashSet<usize> = wb.slots.iter().filter(|(r, _)| *r != region).filter_map(|(_, s)| s.up.as_ref()).filter_map(|u| wb.foe(&u.foe).map(|f| f.0)).collect();
        let s = wb.slots[region].clone();
        let place = region_name(region);
        let mut changed = false;
        let mut slot = s.clone();
        match step(&s, unix, WARN_S.get() as i64) {
            Step::Wait => {}
            st => {
                if slot.up.is_none()
                    && let Some(i) = pick(&roster, slot.n, &busy)
                    && let Some(at) = lair_for(&wb.roster[i], &lairs, region, slot.n, wb.home_regions.get(i).and_then(|r| r.as_deref()))
                {
                    slot.up = Some(Up { foe: wb.roster[i].id.clone(), at: at.to_array(), spawn: slot.n, since: 0 });
                    slot.n += 1;
                    changed = true;
                    if st == Step::Name {
                        let name = wb.roster[i].name.clone();
                        let mins = ((slot.next - unix).max(60) + 30) / 60;
                        info!("worldboss: {region}: {name} named, appears in {mins} min");
                        wb.toasts.push(("Infamous Foe".into(), format!("{name} is on the way to the {place}: in about {mins} min. Fight together; everyone who fights is credited.")));
                    }
                }
                if st == Step::Appear
                    && let Some(u) = slot.up.as_mut()
                    && u.since == 0
                {
                    u.since = unix;
                    changed = true;
                    let name = wb.name_of(&u.foe);
                    info!("worldboss: {region}: {name} ({}) appears at ({:.0}, {:.0}, {:.0}), spawn {}", u.foe, u.at[0], u.at[1], u.at[2], u.spawn);
                    wb.toasts.push(("Infamous Foe".into(), format!("{name} has appeared in the {place}. Contested ground: other students may attack you there.")));
                }
            }
        }
        if changed {
            wb.slots.insert(region.clone(), slot.clone());
            wb.save(store.as_deref(), region);
        }
        if let Some(u) = &slot.up
            && let Some((_, f)) = wb.foe(&u.foe)
        {
            let at = Vec3::from_array(u.at);
            if u.since > 0 {
                let tag = FoeTag { slot: region.clone(), foe: f.id.clone(), name: f.name.clone(), spawn: u.spawn, party: 0 };
                orders.push(Order { key: format!("{region}#{}", u.spawn), class: f.class.clone(), center: at, tag });
                guide.push((format!("Face {} in the {place}", f.name), "Infamous Foe on Contested ground".to_owned(), at));
            } else {
                let mins = ((slot.next - unix).max(0) + 59) / 60;
                guide.push((format!("{} comes to the {place}", f.name), format!("Infamous Foe in {mins} min, Contested ground"), at));
            }
        }
    }
    publish(orders, guide);
    // Toasts to everyone online; what's on to a player who just joined.
    let toasts = std::mem::take(&mut wb.toasts);
    let up: Vec<(String, String)> = wb
        .slots
        .iter()
        .filter_map(|(r, s)| s.up.as_ref().filter(|u| u.since > 0).map(|u| ("Infamous Foe".to_owned(), format!("{} is in the {}.", wb.name_of(&u.foe), region_name(r)))))
        .collect();
    let mut seen = HashSet::new();
    for (e, sp) in &players {
        if !sp.placed {
            continue;
        }
        seen.insert(e);
        let Ok(mut tx) = notices.get_mut(sp.link) else { continue };
        let fresh = wb.told.insert(e);
        for (h, x) in toasts.iter().chain(up.iter().filter(|_| fresh)) {
            tx.send::<ReliableChannel>(QuestNotice { kind: NoticeKind::Happening, header: Txt::en(h.clone()), text: Txt::en(x.clone()), have: 0, need: 0, quest: None });
        }
    }
    wb.told.retain(|e| seen.contains(e));
}

/// Damage on world bosses (`enemies::CombatXpEvents`) and their kills (`enemies::LootDrops`), read with cursors;
/// support on their fighters ([`SupportEvents`]); latecomers raise their health ([`rescale`]).
pub fn track(
    time: Res<Time<Real>>,
    mut wb: ResMut<WorldBosses>,
    store: Option<Res<Store>>,
    (dmg, loot, support, mut en): (Option<Res<crate::enemies::CombatXpEvents>>, Option<Res<crate::enemies::LootDrops>>, Option<ResMut<SupportEvents>>, Option<ResMut<crate::enemies::Enemies>>),
    mut bosses: Query<(&PlayerId, &mut WorldBoss, &mut Creature, Option<&mut Vitals>, Option<&mut crate::enemies::EnemyBrain>)>,
    players: Query<(&PlayerId, &PlayerName, &Position, &PlayerWorld), With<ServerPlayer>>,
) {
    let t = time.elapsed_secs();
    let wb = &mut *wb;
    if let Some(dmg) = dmg {
        let start = cursor(&mut wb.dmg_cursor, dmg.0.len(), 256);
        for ev in &dmg.0[start..] {
            let Some((_, _, c, ..)) = bosses.iter().find(|b| b.0.0 == ev.instance) else { continue };
            let f = wb.damage.entry(ev.instance).or_default();
            f.max_hp = c.max_hp;
            let a = f.by.entry(ev.attacker).or_insert((0.0, t));
            a.0 += ev.amount.max(0.0);
            a.1 = t;
            f.hit.insert(ev.attacker, t);
        }
        wb.dmg_cursor = dmg.0.len();
    }
    if let Some(mut sup) = support.filter(|s| !s.0.is_empty()) {
        for s in std::mem::take(&mut sup.0) {
            for f in wb.damage.values_mut() {
                let k = support_credit(&f.hit, &s, t);
                if k > 0.0 {
                    let a = f.by.entry(s.by).or_insert((0.0, t));
                    a.0 += k;
                    a.1 = t;
                }
            }
        }
    }
    if RESCALE.get() {
        for (pid, mut boss, mut c, vit, brain) in &mut bosses {
            let Some(f) = wb.damage.get_mut(&pid.0) else { continue };
            let Some((to, hp_k, dmg_k)) = rescale(boss.0.party, f.by.len() as u32) else { continue };
            let from = c.max_hp;
            c.max_hp *= hp_k;
            f.max_hp = c.max_hp;
            if let Some(mut v) = vit {
                v.hp *= hp_k;
            }
            if let (Some(en), Some(mut brain)) = (en.as_deref_mut(), brain) {
                en.rescale_world_boss(&mut brain, to, hp_k, dmg_k);
            }
            info!("worldboss: {} rescaled for {to} fighter(s) (was {}): max hp {from:.0} -> {:.0}, damage x{dmg_k:.2}", boss.0.name, boss.0.party.max(1), c.max_hp);
            boss.0.party = to;
        }
    }
    let Some(loot) = loot else { return };
    let start = cursor(&mut wb.loot_cursor, loot.0.len(), 128);
    for drop in &loot.0[start..] {
        let Some((_, tag, c, ..)) = bosses.iter().find(|b| b.0.0 == drop.instance) else { continue };
        let Fight { max_hp, by, .. } = wb.damage.remove(&drop.instance).unwrap_or(Fight { max_hp: c.max_hp, ..default() });
        let present: HashSet<u64> = players.iter().filter(|p| *p.3 == drop.world && p.2.0.distance(drop.feet) <= CREDIT_RADIUS_M.get()).map(|p| p.0.0).collect();
        let who = credited(&by, max_hp, &present, t);
        let names: Vec<String> = who.iter().filter_map(|id| players.iter().find(|p| p.0.0 == *id).map(|p| p.1.0.clone())).collect();
        info!(
            "worldboss: {} ({}) defeated in {} (spawn {}): {} contributor(s) {:?}, {} credited {:?}",
            tag.0.name,
            tag.0.foe,
            tag.0.slot,
            tag.0.spawn,
            by.len(),
            by.iter().map(|(id, (d, _))| format!("{id:#x} {d:.0}/{max_hp:.0}")).collect::<Vec<_>>(),
            who.len(),
            names
        );
        let unix = now();
        if let Some(s) = wb.slots.get_mut(&tag.0.slot)
            && s.up.as_ref().is_some_and(|u| u.spawn == tag.0.spawn)
        {
            after_kill(s, &tag.0.slot, unix, names.clone());
            info!("worldboss: {}: next foe in {} s", tag.0.slot, s.next - unix);
            wb.save(store.as_deref(), &tag.0.slot);
        }
        let place = region_name(&tag.0.slot);
        if !names.is_empty() {
            crate::prophet::note_cleared(format!("{}'s lair in the {place}", tag.0.name), names.clone());
        }
        wb.toasts.push(("Infamous Foe".into(), if names.is_empty() { format!("{} fell in the {place}.", tag.0.name) } else { format!("{} was defeated in the {place} by {}.", tag.0.name, names.join(", ")) }));
        wb.kills.push(Kill { tag: tag.0.clone(), tier: c.level, feet: drop.feet, credited: who, contributors: by.len() });
    }
    wb.loot_cursor = loot.0.len();
    // Bosses that slept or left: forget their damage.
    let live: HashSet<u64> = bosses.iter().map(|b| b.0.0).collect();
    wb.damage.retain(|id, _| live.contains(id));
}

fn cursor(cur: &mut usize, len: usize, half: usize) -> usize {
    if len < *cur {
        *cur = cur.saturating_sub(half).min(len);
    }
    *cur
}

/// The credited characters' rewards: XP, house points, the weekly loot.
pub fn reward(
    mut wb: ResMut<WorldBosses>,
    (mut xp, data, store, mut ledger, mut daily): (Option<ResMut<CombatXp>>, Option<Res<SchoolData>>, Option<Res<Store>>, Option<ResMut<HouseLedger>>, Option<ResMut<crate::economy::EconomyDaily>>),
    mut students: Query<(Entity, &PlayerId, &PlayerName, &ServerPlayer, &mut Student, Option<&mut Quester>, Option<&Persisted>)>,
    mut events: Query<&mut MessageSender<SchoolEvent>, With<ClientOf>>,
    mut claims: MessageWriter<crate::persist::ChestClaimed>,
    (objects, mut conn, mut pools, gear_cat): (Option<Res<crate::collectibles::WorldObjects>>, Local<Option<Connection>>, Local<Option<crate::dungeon_loot::GearPools>>, Option<Res<crate::inventory::GearCatalog>>),
) {
    if wb.kills.is_empty() {
        return;
    }
    if pools.is_none() && GEAR.get() {
        if conn.is_none()
            && let Some(p) = objects.as_ref().and_then(|d| d.db_path.clone())
        {
            *conn = Connection::open_with_flags(p, OpenFlags::SQLITE_OPEN_READ_ONLY).ok();
        }
        if let Some(c) = conn.as_ref() {
            *pools = Some(crate::dungeon_loot::GearPools::load(c));
        }
    }
    let castle = data.as_deref().and_then(|d| d.great_hall.map(|i| d.places[i].feet)).unwrap_or(Vec3::ZERO);
    let unix = now();
    let week = shared::school::utc_week(unix);
    for k in std::mem::take(&mut wb.kills) {
        let foe = wb.foe(&k.tag.foe).map(|f| f.1.clone());
        let dist = Vec3::new(k.feet.x - castle.x, 0.0, k.feet.z - castle.z).length();
        let level = crate::school::xp::enemy_level(dist, false, k.tier);
        let n = k.credited.len();
        for id in &k.credited {
            let Some((e, _, name, sp, mut st, qs, persisted)) = students.iter_mut().find(|s| s.1.0 == *id) else { continue };
            let cid = st.ids.map_or(0, |i| i.1);
            let mut parts = vec![];
            if let Some(xp) = xp.as_deref_mut() {
                let got = crate::school::xp::award_world_boss(xp, store.as_deref(), &mut events, (name, sp, &mut st), level, RANK.get(), n, &k.tag.name);
                if got > 0 {
                    parts.push(format!("+{got} combat XP"));
                }
            }
            let mut ops = vec![];
            let points = HOUSE_POINTS.get();
            if points > 0
                && let Some(l) = ledger.as_deref_mut()
            {
                ops.push(l.award(&mut st, points, "worldboss", &k.tag.foe, format!("worldboss:{}:{}:{cid}", k.tag.slot, k.tag.spawn)));
                parts.push(format!("+{points} for your house"));
            }
            crate::school::commit(store.as_deref(), &st, None, ops);
            // The loot: once per foe a week (the quest store's counters: a restart can't pay it twice).
            let mut items: Vec<String> = vec![];
            match qs.filter(|q| q.loaded) {
                Some(mut qs) => {
                    let (lk, kills) = (loot_key(&k.tag.foe), qs.book.counter(KILLS_KEY) + 1);
                    let due = loot_due(qs.book.counter(&lk), week, LOOT_WEEKLY.get());
                    if due && let Some(f) = &foe {
                        if let (Some(d), true) = (&f.drop, DROPS.get() > 0) {
                            items.push(format!("{d} x{}", DROPS.get()));
                        }
                        let seed = format!("{}#{}#{id}", k.tag.slot, k.tag.spawn);
                        // rc167: the foe's tier is its level's band + 1 (`gear.drops`), not HL's flat E_NamedEnemy roll;
                        // `gear.rolls = false`: HL's roll (rc166).
                        let rolls = crate::gear::ROLLS.get();
                        let tier = crate::gear::band_of_level(level) + 1;
                        let rarity = if rolls { crate::gear::tier(tier).rarity(u01(&seed)) } else { roll_rarity(&f.gear, u01(&seed)) };
                        if GEAR.get()
                            && let Some(r) = rarity
                        {
                            let account = crate::economy::account_key(persisted, *id);
                            let left = daily.as_deref_mut().map_or(1, |d| crate::dungeon_loot::RARE_DAILY.get().saturating_sub(d.tally(account, RARE_TALLY)));
                            let r = capped(r, left);
                            let piece = match gear_cat.as_deref() {
                                Some(cat) if rolls => crate::gear::pick(cat, crate::gear::names(), None, r, tier, &seed, false),
                                _ => pools.as_ref().and_then(|p| p.pick(r, &seed)),
                            };
                            if let Some(piece) = piece {
                                if matches!(r, Rarity::Epic | Rarity::Legendary)
                                    && let Some(d) = daily.as_deref_mut()
                                {
                                    d.add_tally(store.as_deref(), account, RARE_TALLY, 1);
                                }
                                items.push(format!("{piece} x1"));
                            }
                        }
                    }
                    qs.book.counters.insert(KILLS_KEY.into(), kills);
                    let mut qops = vec![QuestOp::Counter { key: KILLS_KEY.into(), value: kills as i64 }];
                    if due {
                        qs.book.counters.insert(lk.clone(), (week + 1) as u64);
                        qops.push(QuestOp::Counter { key: lk, value: week + 1 });
                    }
                    if let Some(store) = store.as_deref().filter(|_| cid > 0) {
                        store.save("world boss tally", move |r| r.commit_quests(cid, &qops, now()));
                    }
                    if !due {
                        parts.push("no loot: you had this foe's this week".into());
                    }
                }
                None => info!("worldboss: {}: quests not loaded; no loot this time", name.0),
            }
            if !items.is_empty() {
                // rc167: by HL's names, not ids.
                let label = |i: &String| i.rsplit_once(" x").map_or_else(|| i.clone(), |(id, n)| format!("{} ×{n}", crate::quests::model::item_label(id)));
                parts.push(items.iter().map(label).collect::<Vec<_>>().join(", "));
                claims.write(crate::persist::ChestClaimed { player: e, id: format!("worldboss:{}:{}", k.tag.slot, k.tag.spawn), items: items.clone(), tier: crate::gear::band_of_level(level) + 1 });
            }
            wb.paid += 1;
            info!("worldboss: {} credited for {} (spawn {}, {n} of {} fighters credited, level {level}): {}", name.0, k.tag.name, k.tag.spawn, k.contributors, parts.join("; "));
            crate::school::event(&mut events, sp.link, SchoolEventKind::Info, format!("{} defeated: {}", k.tag.name, parts.join("; ")), points);
        }
    }
}

fn slot_line(s: &Slot, unix: i64, name: impl Fn(&str) -> String) -> String {
    match &s.up {
        Some(u) if u.since > 0 => format!("{} up since {} s at ({:.1}, {:.1}, {:.1}), spawn {}", name(&u.foe), unix - u.since, u.at[0], u.at[1], u.at[2], u.spawn),
        Some(u) => format!("{} named, appears in {} s at ({:.1}, {:.1}, {:.1})", name(&u.foe), s.next - unix, u.at[0], u.at[1], u.at[2]),
        None => format!("next foe in {} s", s.next - unix),
    }
}

/// `/worldboss`: the slots; `/worldboss spawn <region|all>`: the next foe now (tests, operators).
fn console(wb: &mut WorldBosses, store: Option<&Store>) {
    let lines: Vec<String> = CONSOLE.lock().map(|mut c| std::mem::take(&mut *c)).unwrap_or_default();
    for line in lines {
        let args: Vec<&str> = line.split_whitespace().skip(1).collect();
        let unix = now();
        match args.as_slice() {
            ["spawn", which] => {
                let keys: Vec<String> = wb.slots.keys().filter(|k| *which == "all" || k.eq_ignore_ascii_case(which)).cloned().collect();
                for k in &keys {
                    if let Some(s) = wb.slots.get_mut(k) {
                        s.next = unix;
                    }
                    wb.save(store, k);
                }
                println!("worldboss: next foe now in {keys:?}");
            }
            _ => {
                println!(
                    "world bosses ({}; {} foe(s), {} lair(s), {} credit(s) paid since start):",
                    if ENABLED.get() { "on" } else { "off" },
                    wb.roster.len(),
                    wb.lairs.as_ref().map_or(0, Vec::len),
                    wb.paid
                );
                for (r, s) in &wb.slots {
                    println!("  {r}: {} kill(s); {}", s.kills, slot_line(s, unix, |id| wb.name_of(id)));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn foe(id: &str, kind: &'static str) -> Foe {
        Foe { id: id.into(), class: format!("{kind}_class"), kind, name: fallback_name(id), home: None, gear: vec![(Rarity::Epic, 50.0), (Rarity::Legendary, 50.0)], drop: None }
    }

    fn lair(region: &str, x: f32, kinds: &[&'static str]) -> Lair {
        Lair { region: region.into(), center: Vec3::new(x, 0.0, 0.0), kinds: kinds.to_vec() }
    }

    #[test]
    fn names_from_hls_ids() {
        assert_eq!(fallback_name("Named_Troll_Armored_1"), "Armored Troll");
        assert_eq!(fallback_name("Named_Troll_River_1"), "River Troll");
        assert_eq!(fallback_name("TempesteThorne"), "Tempeste Thorne");
        assert_eq!(region_name("ForbiddenForestRegion"), "Forbidden Forest");
        assert_eq!(region_name("NorthSwamp"), "North Swamp");
        assert_eq!(parse_loc("X=452736_Y=-543786_Z=-81848"), Some([452736.0, -543786.0, -81848.0]));
    }

    /// Progression §6.2's group scaling on top of the base, capped at `worldboss.party_max`.
    #[test]
    fn scaling_follows_the_group() {
        // A troll (500 hp here): its own health × the base.
        let (h1, d1) = scale(1, 500.0);
        assert_eq!((h1, d1), (HP_MUL.get(), DMG_MUL.get()));
        let (h2, d2) = scale(2, 500.0);
        assert!((h2 - HP_MUL.get() * 1.75).abs() < 1e-5 && (d2 - DMG_MUL.get() * 1.1).abs() < 1e-5);
        assert_eq!(scale(0, 500.0), scale(1, 500.0), "an empty wake scales as one");
        assert_eq!(scale(PARTY_MAX.get() + 20, 500.0), scale(PARTY_MAX.get(), 500.0), "capped");
        // A 45-hp dark wizard: lifted to the solo floor.
        assert!((scale(1, 45.0).0 * 45.0 - HP_MIN.get()).abs() < 1e-3);
        assert!((scale(3, 45.0).0 * 45.0 - HP_MIN.get() * 2.5).abs() < 1e-2);
    }

    /// Each Contested region's slot: its own timer, a warning, the foe, the 2-4 h wait after a kill.
    #[test]
    fn the_schedule_names_spawns_and_waits() {
        let mut s = Slot { next: 1_000, ..default() };
        assert_eq!(step(&s, 100, 600), Step::Wait);
        assert_eq!(step(&s, 400, 600), Step::Name, "named 10 min ahead");
        assert_eq!(step(&s, 400, 0), Step::Wait, "no warning");
        s.up = Some(Up { foe: "TempesteThorne".into(), at: [0.0; 3], spawn: 0, since: 0 });
        assert_eq!(step(&s, 900, 600), Step::Wait, "named, not yet");
        assert_eq!(step(&s, 1_000, 600), Step::Appear);
        s.up.as_mut().unwrap().since = 1_000;
        assert_eq!(step(&s, 99_999, 600), Step::Wait, "up until defeated");
        after_kill(&mut s, "ForbiddenForestRegion", 5_000, vec!["Ga".into()]);
        assert!(s.up.is_none() && s.kills == 1);
        let gap = s.next - 5_000;
        assert!((SPAWN_MIN_S.get() as i64..=SPAWN_MAX_S.get() as i64).contains(&gap), "{gap}");
        assert_eq!(s.last, Some(("TempesteThorne".into(), 5_000, vec!["Ga".into()])));
        assert_eq!(next_gap("a", 7200, 14400), next_gap("a", 7200, 14400), "the same seed, the same wait");
        let gaps: HashSet<i64> = (0..20).map(|i| next_gap(&format!("x#{i}"), 7200, 14400)).collect();
        assert!(gaps.len() > 10, "spread");
    }

    #[test]
    fn rotation_lairs_and_families() {
        let roster = vec![foe("Named_Troll_Armored_1", "troll"), foe("TempesteThorne", "darkwizard"), foe("Anak", "goblin_mage"), foe("IonaMorgan", "darkwizard")];
        let lairs = vec![lair("ForbiddenForestRegion", 1.0, &["troll"]), lair("ForbiddenForestRegion", 2.0, &["darkwizard"]), lair("ForbiddenForestRegion", 3.0, &["darkwizard"]), lair("NorthSwamp", 4.0, &["darkwizard"])];
        let fams = ["troll", "darkwizard"];
        assert_eq!(slot_roster(&roster, &lairs, "ForbiddenForestRegion", &fams), vec![0, 1, 3], "no goblins: not a doc family");
        assert_eq!(slot_roster(&roster, &lairs, "NorthSwamp", &fams), vec![1, 3], "no troll lair in the bog");
        assert!(slot_roster(&roster, &lairs, "SouthSwampRegion", &fams).is_empty());
        let r = [0usize, 1, 3];
        assert_eq!(pick(&r, 0, &HashSet::new()), Some(0));
        assert_eq!(pick(&r, 4, &HashSet::new()), Some(1));
        assert_eq!(pick(&r, 1, &HashSet::from([1])), Some(3), "a foe up elsewhere is skipped");
        assert_eq!(pick(&[1], 0, &HashSet::from([1])), None);
        // The lair: the foe's own spot when it is Contested here, else the region's volumes of its kind in turn.
        let mut tt = roster[1].clone();
        assert_eq!(lair_for(&tt, &lairs, "ForbiddenForestRegion", 0, None), Some(Vec3::new(2.0, 0.0, 0.0)));
        assert_eq!(lair_for(&tt, &lairs, "ForbiddenForestRegion", 1, None), Some(Vec3::new(3.0, 0.0, 0.0)));
        tt.home = Some(Vec3::splat(9.0));
        assert_eq!(lair_for(&tt, &lairs, "ForbiddenForestRegion", 1, Some("ForbiddenForestRegion")), Some(Vec3::splat(9.0)));
        assert_eq!(lair_for(&tt, &lairs, "NorthSwamp", 1, Some("ForbiddenForestRegion")), Some(Vec3::new(4.0, 0.0, 0.0)));
        // Contested volumes only.
        let vols = vec![("a".to_owned(), Vec3::X, vec!["troll"]), ("b".to_owned(), Vec3::Y, vec!["troll"])];
        assert_eq!(lairs_of(&vols).len(), 1);
    }

    fn lairs_of(vols: &[(String, Vec3, Vec<&'static str>)]) -> Vec<Lair> {
        lairs(vols, |p| (p == Vec3::X).then(|| "NorthSwamp".to_owned()))
    }

    /// Progression §2.1: everyone over 10 % of max health (3 % in a crowd of more than 10) who was still there.
    #[test]
    fn credit_needs_the_share_and_staying() {
        let mut d: HashMap<u64, (f32, f32)> = HashMap::from([(1, (300.0, 50.0)), (2, (150.0, 95.0)), (3, (40.0, 99.0)), (4, (200.0, 10.0))]);
        let here = HashSet::from([1, 2, 3]);
        // max 1000: 10 % = 100. Ga (1) and Gb (2) fought and stayed; Gc (3) tagged; Gd (4) fought and left long ago.
        assert_eq!(credited(&d, 1000.0, &here, 300.0), vec![1, 2]);
        // Gd was knocked out 30 s ago, far away: a recent hit keeps it.
        d.get_mut(&4).unwrap().1 = 270.0;
        assert_eq!(credited(&d, 1000.0, &here, 300.0), vec![1, 2, 4]);
        // A crowd of 12: 3 % (30) and Gc's 40 counts.
        for i in 10..18 {
            d.insert(i, (1.0, 99.0));
        }
        assert_eq!(credited(&d, 1000.0, &here, 300.0), vec![1, 2, 3, 4]);
        assert!(credited(&HashMap::new(), 1000.0, &here, 300.0).is_empty(), "nobody fought: nobody");
    }

    /// Progression §2.1: healing or shielding an ally who is fighting the boss counts, at the property's rate; oneself,
    /// or someone not fighting it (or who stopped a while ago), doesn't.
    #[test]
    fn support_counts_for_allies_in_the_fight() {
        let hit = HashMap::from([(1u64, 100.0f32)]);
        let s = |by: u64, to: u64| Support { by, to, amount: 50.0 };
        assert_eq!(support_credit(&hit, &s(2, 1), 110.0), 50.0 * SUPPORT_RATE.get(), "an ally in the fight");
        assert_eq!(support_credit(&hit, &s(1, 1), 110.0), 0.0, "oneself");
        assert_eq!(support_credit(&hit, &s(2, 3), 110.0), 0.0, "someone not fighting it");
        assert_eq!(support_credit(&hit, &s(2, 1), 100.0 + ENGAGED_S.get() + 1.0), 0.0, "out of the fight");
        assert_eq!(support_credit(&hit, &Support { amount: -5.0, ..s(2, 1) }, 110.0), 0.0);
    }

    /// §6.2's n follows the fighters: up when a contributor past the count joins, never down, capped.
    #[test]
    fn latecomers_raise_the_scaling() {
        assert_eq!(rescale(1, 1), None);
        assert_eq!(rescale(3, 2), None, "never down");
        let (to, h, d) = rescale(1, 3).unwrap();
        assert!(to == 3 && (h - 2.5).abs() < 1e-5 && (d - 1.2).abs() < 1e-5, "{h} {d}");
        let (to, h, _) = rescale(2, 3).unwrap();
        assert!(to == 3 && (h - 2.5 / 1.75).abs() < 1e-5);
        assert_eq!(rescale(0, 2).map(|r| r.0), Some(2), "an unscaled tag counts as one");
        let cap = PARTY_MAX.get();
        assert_eq!(rescale(2, cap + 7).map(|r| r.0), Some(cap), "capped");
        assert_eq!(rescale(cap, cap + 7), None);
        // Raised in steps or at once: the same health as a wake with them all there.
        let body = 500.0;
        let (a, _, _) = rescale(1, 2).unwrap();
        let (_, b, _) = rescale(a, 4).unwrap();
        let (_, h4, _) = rescale(1, 4).unwrap();
        assert!((scale(1, body).0 * h4 - scale(4, body).0).abs() < 1e-3 && (h4 - rescale(1, 2).unwrap().1 * b).abs() < 1e-5);
    }

    #[test]
    fn loot_once_a_week_per_foe() {
        let week = shared::school::utc_week(1_800_000_000);
        assert!(loot_due(0, week, true), "never looted");
        assert!(!loot_due((week + 1) as u64, week, true), "this week");
        assert!(loot_due(week as u64, week, true), "last week");
        assert!(loot_due((week + 1) as u64, week, false), "weekly lockout off");
    }

    /// HL's `E_NamedEnemy`: Epic or Legendary by weight; past the account's daily allowance, Rare.
    #[test]
    fn gear_rolls_hls_table_under_the_allowance() {
        let g = [(Rarity::Epic, 50.0), (Rarity::Legendary, 50.0)];
        assert_eq!(roll_rarity(&g, 0.1), Some(Rarity::Epic));
        assert_eq!(roll_rarity(&g, 0.6), Some(Rarity::Legendary));
        assert_eq!(roll_rarity(&g, 1.0), Some(Rarity::Legendary));
        assert_eq!(roll_rarity(&[], 0.3), None);
        let n = 4000;
        let leg = (0..n).filter(|i| roll_rarity(&g, u01(&format!("s#{i}"))) == Some(Rarity::Legendary)).count() as f32 / n as f32;
        assert!((0.45..0.55).contains(&leg), "{leg}");
        assert_eq!(capped(Rarity::Legendary, 0), Rarity::Rare);
        assert_eq!(capped(Rarity::Epic, 2), Rarity::Epic);
        assert_eq!(capped(Rarity::Rare, 0), Rarity::Rare);
    }

    /// The slot record survives a restart as JSON (`world_state`), the kill timer included.
    #[test]
    fn slots_survive_as_json() {
        let s = Slot { next: 1_800_003_600, up: Some(Up { foe: "IonaMorgan".into(), at: [1.0, 2.0, 3.0], spawn: 4, since: 1_800_000_000 }), n: 5, kills: 3, last: Some(("TempesteThorne".into(), 1_799_990_000, vec!["Ga".into(), "Gb".into()])) };
        let v = serde_json::to_string(&s).unwrap();
        assert_eq!(serde_json::from_str::<Slot>(&v).unwrap(), s);
        assert_eq!(serde_json::from_str::<Slot>(r#"{"next":5,"up":null,"n":0,"kills":0}"#).unwrap().next, 5, "an older record");
        assert!(crate::store::realm::local_key(&format!("{WS_PREFIX}ForbiddenForestRegion")), "each realm runs its own");
    }

    /// HL's own rows (install DB, read-only): the troll and dark-wizard Infamous Foes and their loot table.
    #[test]
    fn hl_foes_load_from_the_game_data() {
        let Some(db) = shared::paths::openhl_home().and_then(|h| std::fs::read_dir(h.join("cache")).ok()?.flatten().map(|e| e.path().join("PhoenixGameData.sqlite")).find(|p| p.is_file())) else {
            println!("no HL data on this machine; skipped");
            return;
        };
        let r = load_roster(&db, [354430.0, -443246.0, -83000.0], crate::enemies::kind_of);
        let fams = ["troll", "darkwizard"];
        let mine: Vec<&Foe> = r.iter().filter(|f| fams.contains(&f.kind)).collect();
        println!("{:#?}", mine.iter().map(|f| (&f.id, &f.class, f.kind, f.home, &f.gear, &f.drop)).collect::<Vec<_>>());
        assert!(mine.iter().filter(|f| f.kind == "troll").count() >= 2, "HL's named trolls");
        assert!(mine.iter().filter(|f| f.kind == "darkwizard").count() >= 5, "HL's named dark wizards");
        assert!(!r.iter().any(|f| f.id == "WantedCriminal" || f.id.starts_with("Quest_")), "only the Infamous Foes (a kill lock)");
        assert!(mine.iter().all(|f| f.gear.iter().map(|g| g.0).collect::<HashSet<_>>() == HashSet::from([Rarity::Epic, Rarity::Legendary])), "HL's E_NamedEnemy roll");
        assert!(mine.iter().filter(|f| f.kind == "troll").all(|f| f.drop.as_deref() == Some("TrollMucus")));
        assert!(mine.iter().any(|f| f.id == "TempesteThorne" && f.home.is_some()), "an Overland spot");
    }

    fn app() -> App {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.add_message::<crate::persist::ChestClaimed>();
        app.insert_resource(WorldBosses { roster: vec![foe("TempesteThorne", "darkwizard")], lairs: Some(vec![lair("ForbiddenForestRegion", 5.0, &["darkwizard"])]), loaded: true, ..default() });
        app.add_systems(Update, (tick, (track, reward).chain()));
        app
    }

    /// The systems initialise and run in a World (their queries don't overlap), with and without the enemies hooks.
    #[test]
    fn worldboss_systems_initialise() {
        let mut app = app();
        app.update();
        app.init_resource::<crate::enemies::CombatXpEvents>().init_resource::<crate::enemies::LootDrops>().init_resource::<CombatXp>().init_resource::<SchoolData>().init_resource::<HouseLedger>();
        app.update();
    }

    /// A kill in the World: the two who fought are credited (XP, house points, the loot claim), the third who only
    /// tagged it gets nothing, the slot waits 2-4 h; the same foe again this week pays no loot.
    #[test]
    fn a_kill_credits_the_fighters_in_the_world() {
        use crate::enemies::{CombatXpEvents, DamageEvent, LootDrop, LootDrops};
        let mut app = app();
        app.init_resource::<CombatXpEvents>().init_resource::<LootDrops>().init_resource::<CombatXp>().init_resource::<SchoolData>().init_resource::<HouseLedger>();
        app.world_mut().resource_mut::<WorldBosses>().slots.insert("ForbiddenForestRegion".into(), Slot { next: 0, up: Some(Up { foe: "TempesteThorne".into(), at: [5.0, 0.0, 0.0], spawn: 7, since: 1 }), n: 8, ..default() });
        let tag = FoeTag { slot: "ForbiddenForestRegion".into(), foe: "TempesteThorne".into(), name: "Tempeste Thorne".into(), spawn: 7, party: 0 };
        app.world_mut().spawn((PlayerId(900), WorldBoss(tag), Creature { kind: "darkwizard".into(), def: "DW_Poacher_Captain".into(), variant: 0, hostile: true, level: 1, max_hp: 1000.0 }));
        let sp = |n: u64| ServerPlayer { link: Entity::PLACEHOLDER, peer: lightyear::prelude::PeerId::Netcode(n), placed: true, spawned_at: 0.0, cell: None };
        let mut ids = vec![];
        for (pid, name) in [(1u64, "Ga"), (2, "Gb"), (3, "Gc")] {
            let mut st = Student::new(shared::appearance::House::Gryffindor, false, None);
            st.year = 3;
            let mut q = Quester::new(None);
            q.loaded = true;
            ids.push(app.world_mut().spawn((PlayerId(pid), PlayerName(name.into()), sp(pid), st, q, Position(Vec3::new(5.0 + pid as f32, 0.0, 0.0)), PlayerWorld::Overland)).id());
        }
        app.update();
        let ev = |attacker: u64, amount: f32| DamageEvent { attacker, enemy: "DW_Poacher_Captain".into(), kind: "darkwizard".into(), level: 1, amount, instance: 900 };
        app.world_mut().resource_mut::<CombatXpEvents>().0.extend([ev(1, 400.0), ev(2, 350.0), ev(3, 20.0), ev(1, 200.0)]);
        app.update();
        app.world_mut().resource_mut::<LootDrops>().0.push(LootDrop { enemy: "DW_Poacher_Captain".into(), kind: "darkwizard".into(), level: 1, items: vec![], feet: Vec3::new(5.0, 0.0, 0.0), credit: 2, instance: 900, world: PlayerWorld::Overland });
        app.update();
        let w = app.world();
        let hp = |i: usize| w.get::<Student>(ids[i]).unwrap().hp_week;
        assert_eq!((hp(0), hp(1), hp(2)), (HOUSE_POINTS.get(), HOUSE_POINTS.get(), 0), "Ga and Gb credited, Gc only tagged");
        assert!(w.get::<Student>(ids[0]).unwrap().xp > 0 || w.get::<Student>(ids[0]).unwrap().cl > 1, "combat XP");
        assert_eq!(w.get::<Student>(ids[2]).unwrap().xp, 0);
        let week = shared::school::utc_week(now());
        let looted = |i: usize| w.get::<Quester>(ids[i]).unwrap().book.counter(&loot_key("TempesteThorne"));
        assert_eq!((looted(0), looted(1), looted(2)), ((week + 1) as u64, (week + 1) as u64, 0));
        let s = &w.resource::<WorldBosses>().slots["ForbiddenForestRegion"];
        assert!(s.up.is_none() && s.kills == 1 && s.next - now() >= SPAWN_MIN_S.get() as i64 - 5, "{s:?}");
        assert_eq!(s.last.as_ref().map(|l| l.2.clone()), Some(vec!["Ga".to_owned(), "Gb".to_owned()]));
        assert_eq!(w.resource::<WorldBosses>().paid, 2);
    }

    /// The fight in a World with a boss and players: `party` the boss was scaled for at its wake.
    fn fight(party: u32, players: &[(u64, &str)]) -> (App, Entity, Vec<Entity>) {
        use crate::enemies::{CombatXpEvents, LootDrops};
        let mut app = app();
        app.init_resource::<CombatXpEvents>().init_resource::<LootDrops>().init_resource::<CombatXp>().init_resource::<SchoolData>().init_resource::<HouseLedger>().init_resource::<SupportEvents>();
        app.world_mut().resource_mut::<WorldBosses>().slots.insert("ForbiddenForestRegion".into(), Slot { next: 0, up: Some(Up { foe: "TempesteThorne".into(), at: [5.0, 0.0, 0.0], spawn: 7, since: 1 }), n: 8, ..default() });
        let tag = FoeTag { slot: "ForbiddenForestRegion".into(), foe: "TempesteThorne".into(), name: "Tempeste Thorne".into(), spawn: 7, party };
        let boss = app.world_mut().spawn((PlayerId(900), WorldBoss(tag), Creature { kind: "darkwizard".into(), def: "DW_Poacher_Captain".into(), variant: 0, hostile: true, level: 1, max_hp: 1000.0 }, Vitals { hp: 500.0, ..default() })).id();
        let sp = |n: u64| ServerPlayer { link: Entity::PLACEHOLDER, peer: lightyear::prelude::PeerId::Netcode(n), placed: true, spawned_at: 0.0, cell: None };
        let mut ids = vec![];
        for &(pid, name) in players {
            let mut st = Student::new(shared::appearance::House::Gryffindor, false, None);
            st.year = 3;
            let mut q = Quester::new(None);
            q.loaded = true;
            ids.push(app.world_mut().spawn((PlayerId(pid), PlayerName(name.into()), sp(pid), st, q, Position(Vec3::new(5.0 + pid as f32, 0.0, 0.0)), PlayerWorld::Overland)).id());
        }
        app.update();
        (app, boss, ids)
    }

    fn hits(app: &mut App, evs: &[(u64, f32)]) {
        use crate::enemies::{CombatXpEvents, DamageEvent};
        let ev = |attacker: u64, amount: f32| DamageEvent { attacker, enemy: "DW_Poacher_Captain".into(), kind: "darkwizard".into(), level: 1, amount, instance: 900 };
        app.world_mut().resource_mut::<CombatXpEvents>().0.extend(evs.iter().map(|&(a, d)| ev(a, d)));
    }

    fn kill(app: &mut App) {
        use crate::enemies::{LootDrop, LootDrops};
        app.world_mut().resource_mut::<LootDrops>().0.push(LootDrop { enemy: "DW_Poacher_Captain".into(), kind: "darkwizard".into(), level: 1, items: vec![], feet: Vec3::new(5.0, 0.0, 0.0), credit: 1, instance: 900, world: PlayerWorld::Overland });
        app.update();
    }

    /// A healer in the World: Gd heals Ga while Ga fights and is credited without a hit; Gc's own potion and Ge's heal
    /// on Gf (who never fought) count for nothing.
    #[test]
    fn a_healer_is_credited_in_the_world() {
        let (mut app, _, ids) = fight(3, &[(1, "Ga"), (3, "Gc"), (4, "Gd"), (5, "Ge"), (6, "Gf")]);
        hits(&mut app, &[(1, 500.0), (3, 20.0), (1, 400.0)]);
        app.update();
        let heals = [Support { by: 4, to: 1, amount: 60.0 }, Support { by: 3, to: 3, amount: 100.0 }, Support { by: 5, to: 6, amount: 100.0 }];
        app.world_mut().resource_mut::<SupportEvents>().0.extend(heals);
        app.update();
        assert!(app.world().resource::<SupportEvents>().0.is_empty(), "drained");
        kill(&mut app);
        let w = app.world();
        let hp = |i: usize| w.get::<Student>(ids[i]).unwrap().hp_week;
        assert_eq!((hp(0), hp(1), hp(2), hp(3), hp(4)), (HOUSE_POINTS.get(), 0, HOUSE_POINTS.get(), 0, 0), "Ga fought, Gd healed her");
        assert_eq!(w.resource::<WorldBosses>().slots["ForbiddenForestRegion"].last.as_ref().map(|l| l.2.clone()), Some(vec!["Ga".to_owned(), "Gd".to_owned()]));
    }

    /// Latecomers in the World: a boss woken for one gains health as two more join (its fraction kept), never loses it.
    #[test]
    fn latecomers_raise_a_boss_in_the_world() {
        let (mut app, boss, _) = fight(1, &[(1, "Ga"), (2, "Gb"), (3, "Gc")]);
        hits(&mut app, &[(1, 10.0)]);
        app.update();
        let hp = |app: &App| (app.world().get::<Creature>(boss).unwrap().max_hp, app.world().get::<Vitals>(boss).unwrap().hp, app.world().get::<WorldBoss>(boss).unwrap().0.party);
        assert_eq!(hp(&app), (1000.0, 500.0, 1), "alone: as woken");
        hits(&mut app, &[(2, 10.0), (3, 10.0)]);
        app.update();
        let (max, now, party) = hp(&app);
        assert!((max - 2500.0).abs() < 0.1 && (now - 1250.0).abs() < 0.1 && party == 3, "{max} {now} {party}");
        hits(&mut app, &[(1, 10.0)]);
        app.update();
        assert_eq!(hp(&app).0, max, "the same fighters: no change");
    }
}
