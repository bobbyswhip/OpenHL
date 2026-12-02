//! M4b enemies (docs/design/M4b-enemies.md): HL's hostile creatures, server-authoritative.
//!
//! - **Who** (game DB, read once): `EnemyDefinition` (level, size, melee / ranged,
//!   aggressiveness, accuracy, drops), `NPCLevelScaling` (health), `EnemyAttackData` +
//!   `EnemyDamageLevels` (each attack's damage, reach and approach band, weight,
//!   blockability). Only enemy types with art on the client roster are spawned (dark
//!   wizards / poachers, trolls, wolves, spiders); the rest are counted and skipped.
//! - **Where**: HL's placed spawn volumes (`DynamicObjectVolume` actors, swept from the
//!   cooked levels by `hlassets::export::encounters`): their `ItemsToSpawn` enemy rows and
//!   `SpawnGroups` counts, inside the volume. A volume wakes when a player comes within its
//!   trigger distance (clamped), spawns its group, goes dormant again (bodies removed) when
//!   everyone has left, and respawns `--enemy-respawn` seconds after it was cleared.
//! - **Bandit camps** (docs/properties/env-escapes.md "Bandit camps"): HL's 47 `BanditCampLocations` are populated by
//!   the same volumes. A camp's spawners (its `EncounterLocationCreator`'s renamed DOVs, found by the
//!   sweep since 2026-10-21) spawn their groups at HL's placed `SpawnLocations` and patrol their
//!   station's `Locations` volume (`BanditCampPatrol`); any volume at a camp is tagged with it and
//!   repopulates on `enemy.camp_respawn_s`. `OPENHL_BANDIT_CAMPS=0`: none of this (pre-pass).
//! - **Bodies** are ordinary `Character`s driven through `PlayerInput` (the M4a pattern)
//!   with the M6 combat components, so players' spells hit them lag-compensated, crowd
//!   control and Protego work on them, and their own spells go through the same validated
//!   cast pipeline (`combat::ServerCasts`). Melee lands through `combat::MeleeHits`.
//! - **Brain** (10 Hz think + per-frame steering): idle / patrol inside the volume → perceive
//!   (aggro range by HL's aggressiveness, line of sight, or being hurt) → alert the group →
//!   engage (casters hold HL's approach band and strafe, cast with lead and HL's accuracy,
//!   raise Protego / dodge against incoming bolts; melee closes to reach and strikes on the
//!   attack's hit frame) → flee to regroup at low health (by family courage) → return home and
//!   heal when the target is lost or it is leashed → defeat (loot hook, corpse, respawn timer).

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::{collections::HashMap, path::Path};

use avian3d::prelude::*;
use bevy::prelude::*;
use lightyear::prelude::*;
use rusqlite::{Connection, OpenFlags, types::ValueRef};
use shared::{
    Character, PlayerInput,
    combat::{CastSpell, CombatState, Cooldowns, Delivery, PlayerId, Projectile, Spell, Status, Vitals},
    enemy::{
        ACTION_APPARATE_IN, ACTION_APPARATE_OUT, ACTION_BUFF, ACTION_BURROW, ACTION_BURROW_STRIKE, ACTION_COUNTER_FWD, ACTION_COUNTER_L, ACTION_COUNTER_R, ACTION_EMERGE, ACTION_SPAWN, ACTION_SUMMON, ACTION_TAUNT, CREATURE_ID_TAG, CS_BUFFED,
        CS_CAST, CS_HIDDEN, CS_LURK, CS_PERSIST, CS_RECOVER, CS_UNBLOCKABLE, Creature, CreatureState, Faction, HitBody, LastAttacker, Phase,
    },
    movement::{FLOAT_HEIGHT, GaitSpeeds},
    net::{NetLoco, PlayerName, PlayerWorld},
};

use crate::{
    CellRooms, ServerPlayer, ServerSettings,
    combat::{KnockedOut, MeleeHit, MeleeHits, ServerCasts, ShieldDeflects},
    dungeons::{DungeonInstances, DungeonRooms, layer_of, world_mask, OVERLAND_LAYER},
    enemy_ai::{self, AI_APPARATE, AI_BUFFS, AI_CAST_WINDUP, AI_COUNTERS, AI_FLANK, AI_PERCEPTION, AI_STATUS, AI_SUMMONS, AI_TICKETS, CounterDef, CounterKind, TicketBoard, TicketCond},
    enemy_barks::{Bark, BarkQueue},
    nav,
};

/// HL's health / damage numbers are on a 200-hp player scale (`PlayerHealthLevelMap`
/// level 1); ours is 100.
pub const HL_SCALE: f32 = 0.5;
/// This module's tunables as `enemy.*` properties (docs/properties/enemy.md; docs/design/plugins.md §12).
pub mod tuning {
    shared::tunables! {
        prefix = "enemy";
        /// A volume never wakes from further than this, nor closer than [`WAKE_MIN_M`].
        #[prop(unit = "m", min = 0.0)]
        pub static WAKE_MAX_M: f32 = 70.0;
        /// A volume always wakes when a player is this close, whatever its own wake radius.
        #[prop(unit = "m", min = 0.0)]
        pub static WAKE_MIN_M: f32 = 30.0;
        /// Bodies are removed once no player has been within wake + this for [`SLEEP_SECS`].
        #[prop(unit = "m", min = 0.0)]
        pub static SLEEP_EXTRA_M: f32 = 25.0;
        /// How long no player must be within wake + enemy.sleep_extra_m before a volume's bodies are removed.
        #[prop(unit = "s", min = 0.0)]
        pub static SLEEP_SECS: f32 = 15.0;
        /// Beyond this from home an enemy gives up and walks back (HL leashes its enemies to
        /// their encounter).
        #[prop(unit = "m", min = 0.0)]
        pub static LEASH_M: f32 = 45.0;
        /// A returning enemy that gets no closer to home for this long is put back at its spawn point
        /// (healed, as on arrival): a blocked body never sits stuck on its way home.
        #[prop(unit = "s", min = 0.0)]
        pub static RETURN_STUCK_S: f32 = 6.0;
        /// No walk home lasts longer than this: the body is then put back at its spawn point, healed.
        #[prop(unit = "s", min = 0.0)]
        pub static RETURN_MAX_S: f32 = 60.0;
        /// Group-combat scaling (docs/design/enemies.md "group combat"): counted this far beyond a
        /// volume's wake radius, so a group already converging when it wakes still counts.
        #[prop(unit = "m", min = 0.0)]
        pub static GROUP_SCALE_EXTRA_M: f32 = 15.0;
        /// Per extra player beyond the first (capped at [`GROUP_SCALE_MAX_EXTRA`]), both health and a
        /// body's outgoing damage scale up by this fraction: solo 1.0x, 2 players 1.3x, 3 1.6x, 4+ 1.9x.
        #[prop(min = 0.0)]
        pub static GROUP_SCALE_PER_PLAYER: f32 = 0.3;
        /// Most extra players group scaling counts (4+ players scale like 4 at the default).
        #[prop(min = 0.0)]
        pub static GROUP_SCALE_MAX_EXTRA: u32 = 3;
        /// Named-boss phases (docs/design/enemies.md §7): below this fraction of max hp, a boss enrages.
        #[prop(min = 0.0)]
        pub static ENRAGE_HP_FRAC: f32 = 0.5;
        /// Enraged attack cooldowns are multiplied by this (lower = faster).
        #[prop(min = 0.0)]
        pub static ENRAGE_TEMPO_MUL: f32 = 0.6;
        /// Open-world dungeons (docs/design/dungeons-open-world.md §2): a shared dungeon's ordinary
        /// volumes come back on this timer (s) instead of `--enemy-respawn` (an Overland camp's), so a
        /// busy dungeon stays dangerous without a clear-and-camp loop; its bosses on the longer one.
        /// `OPENHL_DUNGEON_RESPAWN=<trash>,<boss>` overrides both (tests).
        #[prop(unit = "s", min = 0.0)]
        pub static DUNGEON_TRASH_RESPAWN_S: f32 = 240.0;
        /// A shared dungeon's boss volumes come back on this timer.
        #[prop(unit = "s", min = 0.0)]
        pub static DUNGEON_BOSS_RESPAWN_S: f32 = 900.0;
        /// A dungeon boss counts every player of its world within this of its volume (m) as a
        /// participant when it wakes (progression.md §6.2: HP × (1 + 0.75 (n − 1)), damage ×
        /// (1 + 0.1 (n − 1)), n capped at 5).
        #[prop(unit = "m", min = 0.0)]
        pub static BOSS_PARTY_M: f32 = 80.0;
        /// Most participants a dungeon boss scales for (enemy.boss_party_m).
        #[prop(min = 0.0)]
        pub static BOSS_PARTY_MAX: u32 = 5;
        /// A defeated body stays (KO pose) this long before it is removed.
        #[prop(unit = "s", min = 0.0)]
        pub static CORPSE_SECS: f32 = 6.0;
        /// An Overland spawn volume repopulates this long after it was cleared. --enemy-respawn sets it.
        #[prop(unit = "s", min = 0.0)]
        pub static RESPAWN_S: f32 = 180.0;
        /// A bandit camp's volumes (docs/properties/env-escapes.md "Bandit camps") repopulate this long after the
        /// camp's group was cleared: longer than an ordinary volume, so a cleared camp stays
        /// cleared for a while for everyone (HL saves its camps' bodies as persistent).
        #[prop(unit = "s", min = 0.0)]
        pub static CAMP_RESPAWN_S: f32 = 600.0;
        /// A volume whose centre is within this of one of HL's `BanditCampLocations` belongs to that camp.
        #[prop(unit = "m", min = 0.0)]
        pub static CAMP_RADIUS_M: f32 = 45.0;
        /// Camp scope (docs/properties/env-escapes.md "Bandit camps"): drop class-found (renamed) spawners
        /// that HL only loads for a mission: in a `*_Mission*` sublevel, or named after one of HL's
        /// `MissionDefinition` ids (`COM_14`, `HER_01`, `SNS_03`). Enemies and wildlife.
        #[prop(reload = Restart)]
        pub static CAMP_SCOPE_MISSIONS: bool = true;
        /// Camp scope: drop class-found spawners of bandit-tent interiors (`*TentInterior*` levels, placed
        /// ~300 m under their camps, so their bodies would stand inside the terrain).
        #[prop(reload = Restart)]
        pub static CAMP_SCOPE_INTERIORS: bool = true;
        /// Camp scope: drop the later waves (`*Wave2`, `DOV_Wave_3`, ...) of HL's scripted wave chains, which
        /// HL only spawns after the previous wave fell; wave 1 stays as the spot's ambient group.
        #[prop(reload = Restart)]
        pub static CAMP_SCOPE_WAVES: bool = true;
        /// Gap (m) an enemy keeps between its body and any player's: it closes to melee reach
        /// but never steers (approach, strafe, lunge) into a player's capsule. A press shoves a
        /// body its player's client can't see (no creature colliders), so every one mispredicts
        /// (gameplay v8). 0 = touch.
        #[prop(unit = "m", min = 0.0)]
        pub static STANDOFF_M: f32 = 0.3;
        /// Longest a woken volume (or a world boss's lair) waits for its streamed ground before giving up on the
        /// members it could not place; never spawned into unloaded ground (a cold load took 19.7 s).
        #[prop(unit = "s", min = 0.0)]
        pub static GROUND_WAIT_S: f32 = 120.0;
        /// rc139: a member whose spot in HL's volume has no ground within 4 m (the volume floats over its floor; HL's
        /// dungeons put ~1 in 6 of their volumes 4-11 m up) stands on the first walkable floor straight down from the
        /// volume's top, at most this far under the volume's bottom. 0 = the 4 m search alone (rc138).
        #[prop(unit = "m", min = 0.0)]
        pub static SPAWN_DROP_M: f32 = 12.0;
        /// rc161: in a dungeon, a volume within [`DUNGEON_WAKE_CLUSTER_M`] of other awake volumes holding this many
        /// bodies (standing or still to place) waits to wake until they fall below it, so a room of clustered
        /// volumes comes in waves the size of the rest of the dungeon's groups (Castle_Dungeon_1's final room woke
        /// up to 12 goblins at once). Bosses and world bosses never wait. 0 = every volume wakes on its radius alone.
        #[prop(min = 0.0)]
        pub static DUNGEON_WAKE_CAP: u32 = 4;
        /// rc161: centre-to-centre reach (m) of [`DUNGEON_WAKE_CAP`]'s cluster.
        #[prop(unit = "m", min = 0.0)]
        pub static DUNGEON_WAKE_CLUSTER_M: f32 = 25.0;
        /// A body walking straight for its goal stops at an edge with no floor within this far below the step ahead,
        /// and looks for a way round instead (Cav_Dungeon_06's spiders walked into a 14 m pit after the player).
        /// 0 = off (the default: in play it cut falls by two thirds but did not stop them; `fall_reset_m` does).
        #[prop(unit = "m", min = 0.0)]
        pub static LEDGE_DROP_M: f32 = 0.0;
        /// A body that falls further than this (knocked off a ledge, slid into a pit) is put back at its spawn point
        /// when it lands, still in its fight. 0 = off.
        #[prop(unit = "m", min = 0.0)]
        pub static FALL_RESET_M: f32 = 4.0;
    }
}
#[allow(unused_imports)]
pub use self::tuning::*;

fn dungeon_respawn() -> (f32, f32) {
    static V: std::sync::OnceLock<Option<(f32, f32)>> = std::sync::OnceLock::new();
    V.get_or_init(|| std::env::var("OPENHL_DUNGEON_RESPAWN").ok().and_then(|v| v.split_once(',').and_then(|(a, b)| Some((a.trim().parse().ok()?, b.trim().parse().ok()?)))))
        .unwrap_or_else(|| (DUNGEON_TRASH_RESPAWN_S.get(), DUNGEON_BOSS_RESPAWN_S.get()))
}

/// `OPENHL_BANDIT_CAMPS=0`: bandit camps as before 2026-10-21 (renamed camp spawners dropped, no
/// spawn points / station areas, no camp tag or camp respawn timer). Shared with the sweep
/// (`hlassets::export::encounters::camp_volumes_on`).
pub fn bandit_camps_on() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(hlassets::export::encounters::camp_volumes_on)
}

/// A swept volume found by its actor name (every volume before the camp pass); camp spawners are
/// renamed after their station (`HS_AG_GC_S_1_LOC_Patrol_1_DOV_0`).
fn named_volume(name: &str) -> bool {
    name.contains("ObjectVolume") || name.contains("EncounterVolume")
}

/// Camp scope (docs/properties/env-escapes.md "Bandit camps"): the 2026-10-21 class-based sweep also
/// found renamed spawners HL only loads for missions, tent interiors and scripted wave chains. This
/// keeps class-found (renamed) volumes to legitimate ambient ones; name-found volumes (the pre-pass
/// set) are never touched. `OPENHL_CAMP_SCOPE=0`: everything the class sweep found, as on 2026-10-21;
/// the `enemy.camp_scope_*` properties switch each rule.
#[derive(Default)]
pub struct CampScope {
    /// HL's `MissionDefinition` ids, upper case. Empty with the escape set (no rule applies).
    missions: std::collections::HashSet<String>,
    on: bool,
}

impl CampScope {
    pub fn load(db: &Path) -> CampScope {
        if !env_on("OPENHL_CAMP_SCOPE") {
            return CampScope::default();
        }
        let mut missions = std::collections::HashSet::new();
        if let Ok(c) = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)
            && let Ok(mut st) = c.prepare("SELECT MissionID FROM MissionDefinition")
            && let Ok(mut rows) = st.query([])
        {
            while let Ok(Some(r)) = rows.next() {
                if let Some(id) = r.get_ref(0).ok().and_then(get_s) {
                    missions.insert(id.to_ascii_uppercase());
                }
            }
        }
        CampScope { missions, on: true }
    }

    /// Why a swept volume is not ambient (`None`: keep it). Only class-found (renamed) volumes are judged.
    pub fn drop_reason(&self, d: &hlassets::export::encounters::Dov) -> Option<&'static str> {
        if !self.on || named_volume(&d.name) {
            return None;
        }
        let leaf = d.level.rsplit('/').next().unwrap_or(&d.level).to_ascii_lowercase();
        if CAMP_SCOPE_MISSIONS.get() {
            if leaf.contains("_mission") {
                return Some("mission sublevel");
            }
            if [&d.name, &d.camp, &d.station].iter().any(|s| mission_tokens(s).any(|t| self.missions.contains(&t))) {
                return Some("mission-scripted");
            }
        }
        if CAMP_SCOPE_INTERIORS.get() && d.level.to_ascii_lowercase().contains("tentinterior") {
            return Some("tent interior");
        }
        if CAMP_SCOPE_WAVES.get() && wave_number(&d.name).is_some_and(|w| w >= 2) {
            return Some("later wave");
        }
        None
    }
}

/// HL mission-id shaped tokens in a name (`HS_AH_HER01_Patrol3` -> `HER_01`, `COM_14_GoblinEvent` ->
/// `COM_14`): a whole run of 2-4 letters, an optional `_`, then exactly two digits.
fn mission_tokens(s: &str) -> impl Iterator<Item = String> + '_ {
    let b = s.as_bytes();
    (0..b.len()).filter_map(move |i| {
        if !b[i].is_ascii_alphabetic() || (i > 0 && b[i - 1].is_ascii_alphabetic()) {
            return None;
        }
        let run = b[i..].iter().take_while(|c| c.is_ascii_alphabetic()).count();
        if !(2..=4).contains(&run) {
            return None;
        }
        let mut j = i + run;
        if b.get(j) == Some(&b'_') {
            j += 1;
        }
        let digits = b[j.min(b.len())..].iter().take_while(|c| c.is_ascii_digit()).count();
        (digits == 2).then(|| format!("{}_{}", &s[i..i + run], &s[j..j + 2]).to_ascii_uppercase())
    })
}

/// A scripted wave chain's wave number (`DOV_Wave_2`, `DOV_dugs_wave1`, `DOV_WaveA1`, `Wave1`).
fn wave_number(name: &str) -> Option<u32> {
    let l = name.to_ascii_lowercase();
    let at = l.find("wave")? + 4;
    let mut rest = l[at..].strip_prefix('_').unwrap_or(&l[at..]);
    if rest.as_bytes().first().is_some_and(|c| c.is_ascii_alphabetic()) && rest.as_bytes().get(1).is_some_and(|c| c.is_ascii_digit()) {
        rest = &rest[1..];
    }
    let n: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    n.parse().ok()
}

/// HL's camp markers (`BanditCampLocations`: `BC_SM_T_HS_AG_F_X=282591 Y=-341912 Z=-87575`, UE cm)
/// and the station volumes camp spawners patrol (`Locations` rows of `WorldID` `CampLocation`:
/// origin, half extents, yaw).
#[derive(Default)]
struct CampTables {
    camps: Vec<(String, [f64; 3])>,
    stations: HashMap<String, ([f64; 3], [f64; 2], f64)>,
}

impl CampTables {
    fn load(db: &Path) -> CampTables {
        let mut t = CampTables::default();
        let Ok(c) = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY) else { return t };
        if let Ok(mut st) = c.prepare("SELECT Name, XPos, YPos, ZPos FROM BanditCampLocations")
            && let Ok(mut rows) = st.query([])
        {
            while let Ok(Some(r)) = rows.next() {
                let g = |i: usize| r.get_ref(i).ok();
                if let (Some(n), Some(x), Some(y), Some(z)) = (g(0).and_then(get_s), g(1).and_then(get_f), g(2).and_then(get_f), g(3).and_then(get_f)) {
                    t.camps.push((camp_short(&n).to_owned(), [x, y, z]));
                }
            }
        }
        if let Ok(mut st) = c.prepare("SELECT LocationID, VolumeOriginX, VolumeOriginY, VolumeOriginZ, VolumeExtentX, VolumeExtentY, VolumeRotZ FROM Locations WHERE WorldID = 'CampLocation' AND VolumeExtentX IS NOT NULL")
            && let Ok(mut rows) = st.query([])
        {
            while let Ok(Some(r)) = rows.next() {
                let f = |i: usize| r.get_ref(i).ok().and_then(get_f);
                if let (Some(id), Some(x), Some(y), Some(z), Some(ex), Some(ey)) = (r.get_ref(0).ok().and_then(get_s), f(1), f(2), f(3), f(4), f(5)) {
                    t.stations.insert(id.to_ascii_lowercase(), ([x, y, z], [ex, ey], f(6).unwrap_or(0.0)));
                }
            }
        }
        t
    }

    /// The camp whose marker is nearest `ue` (UE cm) within `radius_m`.
    fn camp_at(&self, ue: [f64; 3], radius_m: f32) -> Option<&str> {
        let d = |c: &[f64; 3]| ((c[0] - ue[0]).powi(2) + (c[1] - ue[1]).powi(2) + (c[2] - ue[2]).powi(2)).sqrt() / 100.0;
        self.camps.iter().map(|(n, c)| (d(c), n)).filter(|(m, _)| *m <= radius_m as f64).min_by(|a, b| a.0.total_cmp(&b.0)).map(|(_, n)| n.as_str())
    }
}

/// `BC_SM_T_HS_AG_F_X=282591 Y=-341912 Z=-87575` -> `BC_SM_T_HS_AG_F`.
fn camp_short(name: &str) -> &str {
    name.split("_X=").next().unwrap_or(name)
}

/// A bandit camp's spawner (docs/properties/env-escapes.md "Bandit camps").
#[derive(Clone, Debug, Default)]
struct Camp {
    /// HL's camp marker (`BC_SM_T_HS_AG_F`), else the camp creator's name (`HS_AG_GC_S_1`).
    name: String,
    /// Per member type: HL's placed `SpawnLocations` (Bevy feet-ish), used in turn.
    points: Vec<(usize, Vec<Vec3>)>,
    /// This wake's spawns so far per member type (which point is next).
    used: Vec<(usize, u32)>,
}

impl Camp {
    /// The next placed spawn point for a member of type `def` this wake, if it has any.
    fn next_point(&mut self, def: usize) -> Option<Vec3> {
        let pts = &self.points.iter().find(|p| p.0 == def)?.1;
        if pts.is_empty() {
            return None;
        }
        let k = match self.used.iter_mut().find(|u| u.0 == def) {
            Some(u) => {
                u.1 += 1;
                u.1 - 1
            }
            None => {
                self.used.push((def, 1));
                0
            }
        };
        Some(pts[k as usize % pts.len()])
    }
}

/// A boss-rank enemy (`dungeon_world::dungeon_loot_is_boss`'s rule plus the named kinds).
fn boss_def(d: &EnemyDef) -> bool {
    matches!(d.kind, "tombprotector_boss" | "goblin_ranrok" | "rookwood") || crate::dungeon_world::dungeon_loot_is_boss(&d.id)
}

/// Boss group scaling (progression.md §6.2) for `n` participants: (health, outgoing damage).
pub fn boss_scale(n: u32) -> (f32, f32) {
    let n = n.clamp(1, BOSS_PARTY_MAX.get()) as f32;
    (1.0 + 0.75 * (n - 1.0), 1.0 + 0.1 * (n - 1.0))
}

#[derive(Clone, Debug)]
pub struct EnemiesConfig {
    pub db: std::path::PathBuf,
    pub volumes: Vec<hlassets::export::encounters::Dov>,
    pub max_enemies: usize,
    /// Real `DungeonEntrances` world keys (docs/design/dungeons.md), so a swept volume whose
    /// level path merely *looks* like a separate world (`dungeon_key_for_level`'s heuristic) is
    /// only routed there when it is one of ours — everything else stays skipped, as before.
    pub dungeon_keys: std::collections::HashSet<String>,
}

/// Console lines for this module (`/enemies`, `/spawn`, `/killenemies`, `/hurt`, `/enemygod`),
/// forwarded by main's console.
#[derive(Resource, Default)]
pub struct EnemyCommands(pub Vec<String>);

/// Test-harness operations that need `&mut Vitals` (queued by `commands_in`, applied by
/// [`debug_ops`], which can hold the mutable query `commands_in` can't).
enum DebugOp {
    /// Enemy hp := fraction of max (optionally only names containing the substring).
    Hurt(f32, Option<String>),
    /// Keep this player's hp / mana full (true) or stop (false).
    God(String, bool),
}

#[derive(Resource, Default)]
struct DebugOps(Vec<DebugOp>);

/// Players kept alive by `/enemygod` (lower-case names).
#[derive(Resource, Default)]
struct Gods(std::collections::HashSet<String>);

fn debug_ops(
    mut ops: ResMut<DebugOps>,
    mut gods: ResMut<Gods>,
    mut enemies: Query<(&PlayerName, &Creature, &mut Vitals), With<EnemyBrain>>,
    mut players: Query<(&PlayerName, &mut Vitals, Option<&crate::combat::MaxHealth>, &mut shared::combat::CombatState), (With<ServerPlayer>, Without<EnemyBrain>)>,
) {
    for op in std::mem::take(&mut ops.0) {
        match op {
            DebugOp::Hurt(frac, name) => {
                let mut n = 0;
                for (pn, c, mut v) in &mut enemies {
                    if name.as_ref().is_none_or(|s| pn.0.to_ascii_lowercase().contains(s)) {
                        // `/hurt 0` defeats it outright (open-world dungeon tests: a boss kill).
                        v.hp = if frac <= 0.0 { 0.0 } else { (c.max_hp * frac).max(1.0) };
                        n += 1;
                    }
                }
                println!("hurt {n} enemies to {:.0}% hp", frac * 100.0);
            }
            DebugOp::God(who, on) => {
                if on {
                    gods.0.insert(who.clone());
                } else {
                    gods.0.remove(&who);
                }
                println!("enemygod {who}: {}", if on { "on" } else { "off" });
            }
        }
    }
    if !gods.0.is_empty() {
        for (n, mut v, max_health, mut st) in &mut players {
            if gods.0.contains(&n.0.to_ascii_lowercase()) {
                v.hp = crate::combat::max_hp(max_health);
                v.mana = shared::combat::MAX_MANA.get();
                // A test fight must stay castable: god mode also lifts stun and disarm
                // (polish-31/32: every windowed cast was refused "can't cast now").
                if st.stun_until != 0 || st.disarm_until != 0 {
                    st.stun_until = 0;
                    st.disarm_until = 0;
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Data
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
enum Strike {
    /// Swing / bite: lands at `hit` s into the attack if the target is within `reach` m and
    /// in front; the whole move takes `secs`. `lunge` m/s carries the body forward.
    Melee { reach: f32, hit: f32, secs: f32, shove: f32, lunge: f32 },
    /// A spell through the M6 pipeline (dark wizards; a spider's spit).
    Cast(Spell),
    /// HL `Goblin_Attack_Buff`: a goblin mage's damage buff on the goblins around it (no damage).
    Buff,
    /// HL `Spider_Attack_Summon`: an acromantula calls spiderlings (no damage).
    Summon,
    /// HL `Spider_Attack_Burrow_Strike` (`ABL_Spider_Attack_BurrowStrike`): dig in, travel hidden,
    /// burst out under the target: a blow on everything within `reach` of where it surfaces.
    Burrow { reach: f32, hit: f32, secs: f32, shove: f32 },
}

impl Strike {
    /// A blow's numbers (reach, hit frame, whole move, lunge, shove): a melee strike or a burrow's
    /// surfacing.
    fn blow(self) -> Option<(f32, f32, f32, f32, f32)> {
        match self {
            Strike::Melee { reach, hit, secs, shove, lunge } => Some((reach, hit, secs, lunge, shove)),
            Strike::Burrow { reach, hit, secs, shove } => Some((reach, hit, secs, 0.0, shove)),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
struct AttackDef {
    id: String,
    strike: Strike,
    /// Our damage (HL's `EnemyDamageLevels` value × [`HL_SCALE`]); spells use their own.
    damage: f32,
    /// Usable when the target is between these (m; HL `AttackDistMin/Max`).
    min_m: f32,
    max_m: f32,
    /// Preferred distance while this attack is pending (HL `ApproachDistMin/Max`).
    approach: (f32, f32),
    weight: f32,
    unblockable: bool,
    /// Client animation action (`attack<N>` overlay of the kind's anim set).
    anim: u8,
    /// HL `EnemyAttackData.AttackTicket` (index into `enemy_ai::AiTables::tickets`).
    ticket: u16,
    /// That ticket's condition (a `TargetInCC` follow-up only on a crowd-controlled target).
    cond: TicketCond,
}

impl AttackDef {
    /// A heavy spell (longer telegraphed wind-up): red, or a big blast.
    fn heavy(&self) -> bool {
        self.unblockable || matches!(self.strike, Strike::Cast(Spell::Confringo | Spell::Bombarda | Spell::Petrificus | Spell::Expelliarmus))
    }
}

#[derive(Clone, Debug)]
struct EnemyDef {
    id: String,
    name: String,
    kind: &'static str,
    faction: Faction,
    level: u8,
    max_hp: f32,
    aggro_m: f32,
    /// Aim error (degrees) from HL's `Accuracy`.
    aim_err_deg: f32,
    /// Seconds between attack decisions from HL's `Aggressiveness`.
    tempo: f32,
    /// Chance to break off at low health (family courage).
    flee_chance: f32,
    /// Casters raise Protego / dodge against incoming bolts.
    defends: bool,
    /// HL `EnemyDefenseParams.DefenseLevel` as a `shared::combat::SHIELD_*` (0 = no shield).
    shield: u8,
    /// HL `RecoverTimeInReaction`: seconds a broken shield stays down.
    shield_recover: f32,
    /// HL `ProtegoConsecutiveDeflectLimit`: bounces in a row before the shield gives (G02).
    shield_deflects: u8,
    gaits: GaitSpeeds,
    hit: HitBody,
    attacks: Vec<AttackDef>,
    drops: Vec<String>,
    variants: u8,
    /// HL's behaviour numbers for this enemy (tickets, agility, positioning, get-up).
    ai: enemy_ai::Profile,
    /// HL's counter-attacks (`CounterAttack*` rows), each with its ticket.
    counters: Vec<CounterDef>,
    /// HL `DW_ApparateAttack` (Rookwood): an apparate-and-cast chain while enraged.
    apparate_attack: bool,
    /// A fixed mesh variant (trolls: [`troll_mesh`]); None = a random one of `variants`.
    mesh: Option<u8>,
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
        ValueRef::Text(t) => std::str::from_utf8(t).ok().map(str::to_owned).filter(|s| !s.is_empty()),
        ValueRef::Integer(i) => Some(i.to_string()),
        _ => None,
    }
}

/// Art + family for an HL enemy id: (client kind, faction, mesh variants). `None` = no art yet.
/// rc102 (`crate::worldboss`): the client kind an HL enemy id is drawn as (`troll`, `darkwizard`, ...), if it has art.
pub fn kind_of(id: &str) -> Option<&'static str> {
    family(id).map(|f| f.0)
}

fn family(id: &str) -> Option<(&'static str, Faction, u8)> {
    let l = id.to_ascii_lowercase();
    if l == "dw_wolf" {
        return Some(("wolf", Faction::DarkWizards, 1));
    }
    // Named boss: Victor Rookwood has his own unique mesh (`SK_AM_DarkWizardCharacter_
    // VictorRookwood_Master`), not one of the 3 generic `darkwizard` skins — checked before the
    // generic `dw_` rule below so he doesn't fall into it.
    if l == "dw_victorrookwood" {
        return Some(("rookwood", Faction::DarkWizards, 1));
    }
    if l.starts_with("dw_") && !l.contains("boss") {
        return Some(("darkwizard", Faction::DarkWizards, 3));
    }
    if l.starts_with("troll_") {
        return Some(("troll", Faction::Trolls, 1));
    }
    // A wild adult Graphorn that turned on a player (`beasts.rs`, `wild_enemy_def`): HL's own
    // `SK_Graphorn` under the den beast's kind, so its replacement looks the same.
    if l == "graphorn" {
        return Some(("graphorn", Faction::Beasts, 1));
    }
    if l.starts_with("wolf") || l == "animaguswolf" {
        return Some(("wolf", Faction::Beasts, 1));
    }
    if (l.starts_with("spidervenomous") || l.starts_with("spiderwoodlouse")) && l.contains("baby") {
        // HL's hatchlings: their own small mesh (`SK_Spider_Venomous_Hatchling_Master`) and body
        // (`shared::enemy::hit_body_for("spiderling")`); summoned by acromantulas, hatched by egg sacs.
        return Some(("spiderling", Faction::Spiders, 1));
    }
    if l.starts_with("spidervenomous") || l.starts_with("spiderwoodlouse") {
        // Egg sacs are world objects (`worldfx`), not bodies.
        return (!l.contains("eggsac")).then_some(("spider", Faction::Spiders, 1));
    }
    if l.starts_with("spideraccromantula") {
        // Corrupted shares the same mesh/attacks (a colour/VFX reskin in HL); same kind.
        return Some(("acromantula", Faction::Spiders, 1));
    }
    if l == "inferius" {
        // HL's 6 `SK_Inferi_Body01..06_Master` meshes stand in for individual variety.
        return Some(("inferi", Faction::Undead, 6));
    }
    if l.starts_with("dugbog") && !l.contains("baby") {
        // Base / Coast / Lake / Marsh share one small/coastal/marsh mesh trio.
        return Some(("dugbog", Faction::Beasts, 3));
    }
    // Goblins (Ranrok's loyalists): each archetype is its own mesh/animset (its own kind),
    // not a mesh variant of one shared "goblin" like dark wizards (docs/design/enemies.md).
    match l.as_str() {
        // 3 weapon loadouts (small sword / battle axe / katar; assets/creature_weapons.ron) picked by the
        // replicated variant — one mesh, so the mesh clamp keeps variant 0's body.
        "goblinmelee" => return Some(("goblin_melee", Faction::Goblins, 3)),
        "goblinassassin" => return Some(("goblin_assassin", Faction::Goblins, 1)),
        "goblinchieftain" => return Some(("goblin_chieftain", Faction::Goblins, 1)),
        "goblinmage" => return Some(("goblin_mage", Faction::Goblins, 1)),
        "goblinsniper" => return Some(("goblin_sniper", Faction::Goblins, 1)),
        // The riot-shield guard (HL's Gringotts goblin guards): mapped as "armoured" per the
        // brief; no EnemyAttackData rows of its own in HL's DB (`strike_of` hand-authors one).
        "goblinshielded" => return Some(("goblin_shielded", Faction::Goblins, 1)),
        // Named boss: Ranrok, his own mesh (`SK_GOB_M_CMBH_Ranrak_Master`) and anim subfolder
        // (`Goblin_RanrakBoss/`). `Ranrak` (the overworld NPC id) and `RanrakBoss` (the fight)
        // are the same model; both map here.
        "ranrak" | "ranrakboss" => return Some(("goblin_ranrok", Faction::Goblins, 1)),
        _ => {}
    }
    // Pensieve / Tomb Protectors (docs/design/enemies.md §7): animated golem guardians from the
    // Ancient Magic trial dungeons. `TombProtector1..5` and `TombProtectorMini` have
    // `EnemyDefinition` rows but **no** `EnemyAttackData`/`NPCLevelScaling` rows at all in HL's
    // DB (unlike `GoblinShielded`, not hand-authored here — no confirmed moveset to base one
    // on) — only the four with real data are spawnable.
    if l == "tombprotectorboss" {
        return Some(("tombprotector_boss", Faction::Guardians, 1));
    }
    if l == "tombprotectorgruntmelee" || l == "tombprotectorgruntranged" {
        return Some(("tombprotector_grunt", Faction::Guardians, 1));
    }
    if l == "tombprotectorminion" {
        return Some(("tombprotector_minion", Faction::Guardians, 1));
    }
    None
}

/// The troll mesh of an HL troll id (`assets/creatures.ron` `troll` meshes, in this order): 0 Forest,
/// 1 Armored, 2 Armored_2, 3 Armored_3, 4 Death, 5 Mountain, 6 River. HL's `DA_Troll_Crate`
/// (`/Game/Data/CC/Troll/`) dresses the Mountain master (`DA_Troll_Mountain_Master`), so a crate
/// troll is a Mountain troll. `OPENHL_TROLL_VARIANTS=0`: all Forest.
fn troll_mesh(id: &str) -> Option<u8> {
    if !troll_variants_on() {
        return None;
    }
    Some(match id.to_ascii_lowercase().as_str() {
        "troll_forest" => 0,
        "troll_armored" => 1,
        "troll_armored_2" => 2,
        "troll_armored_3" => 3,
        "troll_death" => 4,
        "troll_mountain" | "troll_crate" => 5,
        "troll_river" => 6,
        _ => return None,
    })
}

/// The wild adult Graphorn's moves (no `EnemyAttackData` rows: HL drives it through its creature
/// blueprint and the `IDA_Graphorn*` reactions `GraphornCharge`, `GraphornHeavyAttack`,
/// `GraphornLightAttack`). Its own `GRAP_CMBT_*` clips (`graphorn_wild.ron` overlays: 2 gore A,
/// 3 gore B, 4 charge, 5 pounce; 0 / 1 stay the den beast's forage / alert); damage from HL's
/// `EnemyDamageLevels`; the charge and pounce are red (dodge, don't block), like HL's troll charge.
fn graphorn_attacks(dmg_levels: &HashMap<String, f32>) -> Vec<AttackDef> {
    let dmg = |k: &str, d: f32| dmg_levels.get(k).copied().unwrap_or(d) * HL_SCALE;
    let a = |id: &str, strike: Strike, damage: f32, max_m: f32, approach: (f32, f32), weight: f32, unblockable: bool, anim: u8| AttackDef {
        id: id.into(),
        strike,
        damage,
        min_m: 0.0,
        max_m,
        approach,
        weight,
        unblockable,
        anim,
        ticket: 0,
        cond: TicketCond::None,
    };
    vec![
        a("Graphorn_Attack_Light", Strike::Melee { reach: 3.0, hit: 0.55, secs: 1.4, shove: 7.0, lunge: 1.5 }, dmg("Dmg3_Moderate_1Low", 55.0), 4.0, (2.0, 3.0), 1.0, false, 2),
        a("Graphorn_Attack_Heavy", Strike::Melee { reach: 3.2, hit: 0.7, secs: 1.6, shove: 9.0, lunge: 1.5 }, dmg("Dmg4_Large_1Low", 75.0), 4.2, (2.0, 3.0), 0.8, false, 3),
        a("Graphorn_Attack_Charge", Strike::Melee { reach: 3.5, hit: 0.8, secs: 2.0, shove: 12.0, lunge: 9.0 }, dmg("Dmg4_Large_1Low", 75.0), 9.0, (8.0, 14.0), 1.2, true, 4),
        a("Graphorn_Attack_Pounce", Strike::Melee { reach: 3.2, hit: 0.65, secs: 1.5, shove: 10.0, lunge: 6.0 }, dmg("Dmg4_Large_1Low", 75.0), 6.8, (4.0, 7.0), 0.8, true, 5),
    ]
}

/// HL's attack ids → what our bodies do with them (None = not mapped yet).
fn strike_of(kind: &str, attack: &str) -> Option<(Strike, u8)> {
    let a = attack.to_ascii_lowercase();
    // Every goblin archetype draws from the same `Goblin_Attack_*` id vocabulary in HL's DB
    // (`EnemyAttackData.EnemyID` varies, `AttackID` doesn't), so one `if` serves all six kinds —
    // but each kind has its own dedicated animset (`goblin_<kind>.ron`: the movesets differ too
    // much to share one small overlay table), so the anim index below is only ever looked up
    // within that one kind's own file: safe to reuse 0.. per kind, no global index space needed.
    if kind.starts_with("goblin") {
        return Some(if a.contains("dash") {
            // Assassin: a fast closing dash-strike (HL's `Gob_Cmbt_Assassin_Dash`).
            (Strike::Melee { reach: 2.5, hit: 0.3, secs: 0.8, shove: 3.0, lunge: 9.0 }, 0)
        } else if a.contains("shieldpunch") {
            (Strike::Melee { reach: 2.0, hit: 0.35, secs: 0.8, shove: 6.0, lunge: 1.5 }, 0)
        } else if a.contains("aoe") {
            (Strike::Cast(Spell::Confringo), 0)
        } else if a.contains("fireball") {
            // Incendio's 7 m cone doesn't fit a *ranged* fireball (HL's `AttackDistMax` is 28 m);
            // Confringo is a 40 m projectile with its own explosion, the better match.
            (Strike::Cast(Spell::Confringo), 0)
        } else if a.contains("crossbow") {
            (Strike::Cast(Spell::BasicCast), 0)
        } else if a.contains("melee") && !a.contains("spin") {
            (Strike::Melee { reach: 2.2, hit: 0.5, secs: 1.0, shove: 5.0, lunge: 2.0 }, 0)
        } else if a.contains("jumpslam") {
            (Strike::Melee { reach: 3.5, hit: 0.5, secs: 1.3, shove: 8.0, lunge: 5.0 }, 1)
        } else if a.contains("throwdagger") {
            // No bespoke dagger-throw projectile art yet; rides Basic Cast's bolt
            // (docs/design/enemies.md "goblins" gap). Index 3 for the chieftain (whose 0..2
            // are already AOE/jump-slam/overhead-slam), else 1.
            (Strike::Cast(Spell::BasicCast), if kind == "goblin_chieftain" { 3 } else { 1 })
        } else if a.contains("overheadslam") || a.contains("melee_spin") {
            (Strike::Melee { reach: 2.6, hit: 0.6, secs: 1.1, shove: 6.0, lunge: 1.0 }, 2)
        } else if a.contains("tooclose") {
            (Strike::Melee { reach: 1.5, hit: 0.3, secs: 0.6, shove: 4.0, lunge: 0.0 }, 3)
        } else if a.contains("buff") && kind == "goblin_mage" {
            // HL `ABL_Goblin_Attack_Buff` (`Gob_Wrlk_Cmbt_BuffOthers`): the `buff` overlay.
            (Strike::Buff, 0)
        } else {
            // `CounterAttack*` rows are counters (`enemy_ai::CounterKind`, read apart in `Data::load`).
            return None;
        });
    }
    Some(match kind {
        // Rookwood (docs/design/enemies.md §7, named boss) draws from the same `DW_Extortionist`
        // attack-id vocabulary as the generic dark wizards, plus his own `Petrificus` (a full
        // bind, his unique "signature" move — generic dark wizards never roll it).
        "darkwizard" | "rookwood" => {
            if a.starts_with("closeatk") {
                (Strike::Melee { reach: 2.2, hit: 0.45, secs: 1.0, shove: 5.0, lunge: 2.5 }, 0)
            } else if a.starts_with("smatk") || a.starts_with("rangedatk") {
                (Strike::Cast(Spell::BasicCast), 0)
            } else if a.starts_with("medatk") {
                (Strike::Cast(Spell::Stupefy), 0)
            } else if a.starts_with("lgatk") || a.starts_with("dw_aoe") {
                (Strike::Cast(Spell::Confringo), 0)
            } else if a.starts_with("followatk") {
                (Strike::Cast(Spell::Levioso), 0)
            } else if a.starts_with("gamechanger") {
                (Strike::Cast(Spell::Expelliarmus), 0)
            } else if a.starts_with("comboatk") {
                (Strike::Cast(Spell::Depulso), 0)
            } else if a == "petrificus" {
                (Strike::Cast(Spell::Petrificus), 0)
            } else {
                // `DW_ApparateAttack`/`CounterAttack*`: no teleport / parry-react system yet.
                return None;
            }
        }
        "troll" => {
            if a.contains("swing") {
                (Strike::Melee { reach: 4.0, hit: 0.95, secs: 2.0, shove: 7.0, lunge: 1.0 }, 0)
            } else if a.contains("smash") {
                (Strike::Melee { reach: 3.6, hit: 1.25, secs: 2.4, shove: 10.0, lunge: 0.5 }, 1)
            } else if a.contains("charge") {
                (Strike::Melee { reach: 3.0, hit: 0.9, secs: 1.8, shove: 9.0, lunge: 7.0 }, 2)
            } else if a.contains("rock") {
                // Thrown boulder: no bespoke prop/projectile art yet, rides Basic Cast's bolt.
                (Strike::Cast(Spell::BasicCast), 3)
            } else {
                return None;
            }
        }
        "wolf" => {
            if a.contains("jump") || a.contains("charge") {
                (Strike::Melee { reach: 3.2, hit: 0.5, secs: 1.2, shove: 4.0, lunge: 8.0 }, 1)
            } else {
                (Strike::Melee { reach: 2.2, hit: 0.35, secs: 0.9, shove: 2.0, lunge: 2.0 }, 0)
            }
        }
        "spider" => {
            if a.contains("spit") {
                (Strike::Cast(Spell::BasicCast), 1)
            } else if a.contains("bite") {
                (Strike::Melee { reach: 2.4, hit: 0.4, secs: 1.0, shove: 3.0, lunge: 3.0 }, 0)
            } else if a.contains("burrow") {
                // `SPD_Cmbt_Atk_Burrow_Strike`: it bursts out 0.3 s into the clip.
                (Strike::Burrow { reach: 2.6, hit: 0.3, secs: 1.1, shove: 7.0 }, 0)
            } else {
                return None;
            }
        }
        // `acromantula.ron`'s overlays: attack0 spit, attack1 lunge (its own dash), attack2 strike
        // (before 2026-10-15 the lunge played the spit and the spit the lunge).
        "acromantula" => {
            if a.contains("spit") {
                (Strike::Cast(Spell::BasicCast), 0)
            } else if a.contains("lunge") {
                (Strike::Melee { reach: 3.2, hit: 0.5, secs: 1.1, shove: 6.0, lunge: 6.0 }, 1)
            } else if a.contains("strike") {
                (Strike::Melee { reach: 2.8, hit: 0.45, secs: 1.0, shove: 4.0, lunge: 1.5 }, 2)
            } else if a.contains("summon") {
                // HL `ABL_Spider_Attack_Summon` (`SPD_Cmbt_Atk_Spawn`): the `summon` overlay.
                (Strike::Summon, 0)
            } else {
                return None;
            }
        }
        // HL's hatchlings (`SpiderVenomousBaby` / `SpiderWoodlouseBaby`, 2 hp): a leaping bite
        // (`Spider_Attack_Jump`, the spider set's bite) and the spit.
        "spiderling" => {
            if a.contains("spit") {
                (Strike::Cast(Spell::BasicCast), 1)
            } else if a.contains("jump") || a.contains("bite") {
                (Strike::Melee { reach: 1.6, hit: 0.35, secs: 0.8, shove: 1.5, lunge: 5.0 }, 0)
            } else {
                return None;
            }
        }
        "inferi" => {
            if a.contains("runat") {
                // A sudden sprinting rush (HL's `Inf_BM_Sprint`) into a grab/bite.
                (Strike::Melee { reach: 2.2, hit: 0.4, secs: 0.9, shove: 4.0, lunge: 8.0 }, 1)
            } else {
                (Strike::Melee { reach: 1.8, hit: 0.4, secs: 0.9, shove: 3.0, lunge: 1.0 }, 0)
            }
        }
        "dugbog" => {
            if a.contains("stealth") || a.contains("hide") {
                // Camouflaged ambush lunge from the reeds (HL's `Dgbg_Cmbt_Hide_Lunge_Start`).
                (Strike::Melee { reach: 3.0, hit: 0.5, secs: 1.2, shove: 7.0, lunge: 9.0 }, 3)
            } else if a.contains("lunge") {
                (Strike::Melee { reach: 2.8, hit: 0.45, secs: 1.0, shove: 6.0, lunge: 6.0 }, 1)
            } else if a.contains("bite") {
                (Strike::Melee { reach: 1.8, hit: 0.35, secs: 0.8, shove: 4.0, lunge: 1.5 }, 0)
            } else if a.contains("whip") {
                // The tongue-whip: a short-range pull-style lash (HL's `Dgbg_Cmbt_Atk_TongueStrike`).
                (Strike::Melee { reach: 3.5, hit: 0.5, secs: 1.1, shove: 3.0, lunge: 0.0 }, 2)
            } else {
                return None;
            }
        }
        "tombprotector_boss" => {
            if a.contains("mace") {
                (Strike::Melee { reach: 3.2, hit: 0.6, secs: 1.4, shove: 9.0, lunge: 1.0 }, 0)
            } else if a.contains("aoe") {
                (Strike::Cast(Spell::Confringo), 1)
            } else if a.contains("stomp") {
                (Strike::Melee { reach: 4.5, hit: 0.75, secs: 1.5, shove: 11.0, lunge: 0.0 }, 2)
            } else if a.contains("throw") {
                // The orb throw: no bespoke projectile art yet, rides Basic Cast's bolt.
                (Strike::Cast(Spell::BasicCast), 3)
            } else {
                return None;
            }
        }
        "tombprotector_grunt" => {
            if a.contains("swing") {
                (Strike::Melee { reach: 2.2, hit: 0.5, secs: 1.0, shove: 5.0, lunge: 1.0 }, 0)
            } else if a.contains("jump") {
                (Strike::Melee { reach: 3.2, hit: 0.5, secs: 1.1, shove: 8.0, lunge: 6.0 }, 1)
            } else if a.contains("throw") {
                (Strike::Cast(Spell::BasicCast), 2)
            } else {
                return None;
            }
        }
        "tombprotector_minion" => {
            if a.contains("jab") {
                (Strike::Melee { reach: 1.8, hit: 0.3, secs: 0.7, shove: 4.0, lunge: 0.0 }, 3)
            } else if a.contains("jump") {
                (Strike::Melee { reach: 3.2, hit: 0.5, secs: 1.1, shove: 8.0, lunge: 6.0 }, 1)
            } else if a.contains("smash") {
                (Strike::Melee { reach: 2.4, hit: 0.5, secs: 1.0, shove: 6.0, lunge: 1.0 }, 4)
            } else {
                return None;
            }
        }
        _ => return None,
    })
}

/// Ranrok has no `EnemyAttackData` rows at all (his real boss-fight data is under
/// `RanrakDragon`, a dragon mount — a whole separate dragon-combat feature, out of scope here);
/// hand-authored like `GoblinShielded`'s shield punch, reusing the Chieftain's commander-style
/// moveset on his own `Goblin_RanrakBoss/` anim subfolder.
fn ranrok_attacks(dmg_levels: &HashMap<String, f32>) -> Vec<AttackDef> {
    let dmg = |k: &str, d: f32| dmg_levels.get(k).copied().unwrap_or(d) * HL_SCALE;
    vec![
        AttackDef {
            id: "Ranrok_GroundPound".into(),
            strike: Strike::Melee { reach: 4.0, hit: 0.6, secs: 1.3, shove: 10.0, lunge: 0.0 },
            damage: dmg("Dmg4_Large_1Low", 75.0),
            min_m: 0.0,
            max_m: 4.5,
            approach: (2.0, 4.0),
            weight: 1.0,
            unblockable: true,
            anim: 0,
            ticket: 0,
            cond: TicketCond::None,
        },
        AttackDef {
            id: "Ranrok_FastCast".into(),
            strike: Strike::Cast(Spell::BasicCast),
            damage: 0.0,
            min_m: 0.0,
            max_m: 20.0,
            approach: (8.0, 14.0),
            weight: 1.0,
            unblockable: false,
            anim: 1,
            ticket: 0,
            cond: TicketCond::None,
        },
        AttackDef {
            id: "Ranrok_PowerCast".into(),
            strike: Strike::Cast(Spell::Confringo),
            damage: 0.0,
            min_m: 0.0,
            max_m: 25.0,
            approach: (8.0, 16.0),
            weight: 0.6,
            unblockable: false,
            anim: 2,
            ticket: 0,
            cond: TicketCond::None,
        },
    ]
}

struct Data {
    defs: Vec<EnemyDef>,
    by_id: HashMap<String, usize>,
    /// Enemy ids the volumes ask for that have no art yet (with counts).
    unsupported: HashMap<String, u32>,
    /// HL's AI tables (tickets, behaviour profiles; `enemy_ai`).
    ai: enemy_ai::AiTables,
}

impl Data {
    fn load(db: &Path) -> Result<Data, String> {
        let c = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| format!("{}: {e}", db.display()))?;
        let err = |e: rusqlite::Error| e.to_string();
        let mut dmg_levels: HashMap<String, f32> = HashMap::new();
        {
            let mut st = c.prepare("SELECT DamageLevel, DamageValue FROM EnemyDamageLevels").map_err(err)?;
            let mut rows = st.query([]).map_err(err)?;
            while let Some(r) = rows.next().map_err(err)? {
                if let (Some(k), Some(v)) = (r.get_ref(0).ok().and_then(get_s), r.get_ref(1).ok().and_then(get_f)) {
                    dmg_levels.insert(k, v as f32);
                }
            }
        }
        let mut health: HashMap<String, f32> = HashMap::new();
        {
            let mut st = c.prepare("SELECT CharacterID, Health FROM NPCLevelScaling").map_err(err)?;
            let mut rows = st.query([]).map_err(err)?;
            while let Some(r) = rows.next().map_err(err)? {
                if let (Some(k), Some(v)) = (r.get_ref(0).ok().and_then(get_s), r.get_ref(1).ok().and_then(get_f)) {
                    health.insert(k, v as f32);
                }
            }
        }
        let mut attacks: HashMap<String, Vec<AttackDef>> = HashMap::new();
        // HL's counter rows (`CounterAttack*`) and apparate attacks (`DW_ApparateAttack`), per enemy.
        let mut counters: HashMap<String, Vec<(CounterDef, String)>> = HashMap::new();
        let mut apparate_attack: std::collections::HashSet<String> = std::collections::HashSet::new();
        {
            let mut st = c
                .prepare("SELECT EnemyID, AttackID, BaseWeight, DamageLevel, UnblockableByPlayer, AttackDistMin, AttackDistMax, ApproachDistMin, ApproachDistMax FROM EnemyAttackData")
                .map_err(err)?;
            let mut rows = st.query([]).map_err(err)?;
            while let Some(r) = rows.next().map_err(err)? {
                let g = |i: usize| r.get_ref(i).ok();
                let (Some(eid), Some(aid)) = (g(0).and_then(get_s), g(1).and_then(get_s)) else { continue };
                let Some((kind, ..)) = family(&eid) else { continue };
                if let Some(ck) = CounterKind::from_attack_id(&aid) {
                    let weight = g(2).and_then(get_f).unwrap_or(0.0) as f32;
                    let unblockable = g(4).and_then(get_f).unwrap_or(0.0) != 0.0;
                    // HL's own damage for the counter's cast (`DamageLevel`), scaled like the attacks.
                    let damage = g(3).and_then(get_s).and_then(|l| dmg_levels.get(&l).copied()).unwrap_or(0.0).max(0.0) * HL_SCALE;
                    counters.entry(eid).or_default().push((CounterDef { kind: ck, weight, unblockable, ticket: 0, damage }, aid));
                    continue;
                }
                if aid.eq_ignore_ascii_case("DW_ApparateAttack") {
                    // Rookwood's (`BaseWeight` 0: HL scripts it; ours fires while he is enraged).
                    apparate_attack.insert(eid);
                    continue;
                }
                let Some((strike, anim)) = strike_of(kind, &aid) else { continue };
                let cm = |i: usize| g(i).and_then(get_f).unwrap_or(-1.0) as f32;
                let (dmin, dmax, amin, amax) = (cm(5), cm(6), cm(7), cm(8));
                let reach = match strike {
                    Strike::Melee { reach, .. } => reach,
                    Strike::Cast(s) => s.def().range,
                    // HL's 35 m (`AttackDistMax`) for a buff / summon: they need no line to the target.
                    Strike::Buff | Strike::Summon => 35.0,
                    // HL's 28 m: it travels underground to the target.
                    Strike::Burrow { .. } => 28.0,
                };
                let max_m = if dmax > 0.0 { (dmax / 100.0).min(reach.max(dmax / 100.0)) } else { reach };
                let damage = g(3).and_then(get_s).and_then(|l| dmg_levels.get(&l).copied()).unwrap_or(35.0).max(0.0) * HL_SCALE;
                attacks.entry(eid).or_default().push(AttackDef {
                    id: aid,
                    strike,
                    damage: if damage <= 0.0 { 10.0 } else { damage },
                    min_m: (dmin.max(0.0) / 100.0).min(max_m),
                    max_m: match strike {
                        Strike::Melee { reach, lunge, .. } => reach + lunge * 0.6,
                        Strike::Cast(s) => max_m.min(s.def().range),
                        Strike::Buff | Strike::Summon | Strike::Burrow { .. } => max_m,
                    },
                    approach: if amin > 0.0 { (amin / 100.0, (amax / 100.0).max(amin / 100.0)) } else { (2.0, 4.0) },
                    weight: g(2).and_then(get_f).unwrap_or(1.0).max(0.1) as f32,
                    unblockable: g(4).and_then(get_f).unwrap_or(0.0) != 0.0,
                    anim,
                    ticket: 0,
                    cond: TicketCond::None,
                });
            }
        }
        // `EnemyDefenseParams`: the coloured shield type + how long a broken one takes to come back.
        let mut shields: HashMap<String, (u8, f32, u8)> = HashMap::new();
        {
            let mut st = c.prepare("SELECT EnemyID, DefenseLevel, RecoverTimeInReaction, ProtegoConsecutiveDeflectLimit FROM EnemyDefenseParams").map_err(err)?;
            let mut rows = st.query([]).map_err(err)?;
            while let Some(r) = rows.next().map_err(err)? {
                let g = |i: usize| r.get_ref(i).ok();
                if let (Some(k), Some(l)) = (g(0).and_then(get_s), g(1).and_then(get_s)) {
                    let t = shared::combat::shield_from_hl(&l);
                    if t != 0 {
                        let limit = g(3).and_then(get_f).unwrap_or(4.0).clamp(1.0, 255.0) as u8;
                        shields.insert(k, (t, g(2).and_then(get_f).unwrap_or(3.0) as f32, limit));
                    }
                }
            }
        }
        let mut defs = vec![];
        let mut by_id = HashMap::new();
        // Each def's counter attack ids (for their tickets below).
        let mut counter_ids: Vec<Vec<String>> = vec![];
        {
            let mut st = c.prepare("SELECT EnemyID, Level, Size, Melee, Ranged, Aggressiveness, Accuracy, Drop1, Drop2, Drop3 FROM EnemyDefinition").map_err(err)?;
            let mut rows = st.query([]).map_err(err)?;
            while let Some(r) = rows.next().map_err(err)? {
                let g = |i: usize| r.get_ref(i).ok();
                let Some(id) = g(0).and_then(get_s) else { continue };
                let Some((kind, faction, variants)) = family(&id) else { continue };
                let shield_of = shields.get(&id).copied().unwrap_or((0, 3.0, 4));
                let mut atk = attacks.remove(&id).unwrap_or_default();
                let mut my_counters: Vec<(CounterDef, String)> = counters.remove(&id).unwrap_or_default();
                // HL's riot-shield goblin (`BP_Goblin_Shielded_ProtegoSpell`: `ChooseCounterAttackSplit`,
                // a reflect-and-counter shield) has no `EnemyAttackData` rows: its counter is its shield
                // punch straight after a block.
                if kind == "goblin_shielded" && my_counters.is_empty() {
                    my_counters.push((CounterDef { kind: CounterKind::Retaliate, weight: 1.0, unblockable: false, ticket: 0, damage: 0.0 }, "CounterAttackRetaliate".into()));
                }
                // GoblinShielded has no `EnemyAttackData` rows at all in HL's DB (its riot
                // shield is a block, not an attack pattern); hand-author its one strike (the
                // confirmed `Gob_Cmbt_Atk_ShieldPunch` clip) rather than drop it as unsupported.
                if atk.is_empty() && kind == "goblin_shielded" {
                    atk.push(AttackDef {
                        id: "Goblin_Attack_ShieldPunch".into(),
                        strike: Strike::Melee { reach: 2.0, hit: 0.35, secs: 0.8, shove: 6.0, lunge: 1.5 },
                        damage: dmg_levels.get("Dmg2_Small_1Low").copied().unwrap_or(35.0) * HL_SCALE,
                        min_m: 0.0,
                        max_m: 2.0,
                        approach: (1.0, 1.8),
                        weight: 1.0,
                        unblockable: false,
                        anim: 0,
                        ticket: 0,
                        cond: TicketCond::None,
                    });
                }
                // Ranrok (docs/design/enemies.md §7, named boss): no `EnemyAttackData` rows at
                // all (see `ranrok_attacks`'s doc comment).
                if atk.is_empty() && kind == "goblin_ranrok" {
                    atk = ranrok_attacks(&dmg_levels);
                }
                if atk.is_empty() {
                    continue;
                }
                let level = g(1).and_then(get_f).unwrap_or(1.0) as u8;
                let size = g(2).and_then(get_s).unwrap_or_default();
                let aggr = g(5).and_then(get_s).unwrap_or_default();
                let acc = g(6).and_then(get_s).unwrap_or_default();
                // Each id's own `NPCLevelScaling.Health` row. A missing row falls back to 90 (a
                // loyalist-grunt-sized body) *loudly*: that fallback once looked like a
                // placeholder stat on the Chieftain/Mage/Sniper (docs/design/enemies.md §6 —
                // they really are 90 in HL's DB, base health before HL's level scaling).
                let hp = match health.get(&id) {
                    Some(h) => *h,
                    None => {
                        warn!("enemies: {id} has no NPCLevelScaling.Health row; using 90 (the grunt baseline)");
                        90.0
                    }
                } * HL_SCALE;
                // Bodies live in `shared::enemy::hit_body_for` (the client's collision proxies read
                // the same table); only the gaits are server-side.
                let hit = shared::enemy::hit_body_for(kind, size == "Large");
                let gaits = match kind {
                    "troll" => GaitSpeeds { walk: 1.3, jog: 3.4, sprint: 6.0 },
                    "wolf" => GaitSpeeds { walk: 1.6, jog: 5.0, sprint: 9.0 },
                    "spider" => GaitSpeeds { walk: 1.5, jog: 4.5, sprint: 7.0 },
                    "acromantula" => GaitSpeeds { walk: 1.6, jog: 4.5, sprint: 7.5 },
                    // HL's hatchlings scuttle (`DA_SpiderBaby_MobilityData_*`), the spider set's gaits.
                    "spiderling" => GaitSpeeds { walk: 1.5, jog: 4.5, sprint: 7.0 },
                    // Shambles, but its `RunAt` attack is a sudden sprinting lunge (HL's Inferi).
                    "inferi" => GaitSpeeds { walk: 1.0, jog: 2.0, sprint: 5.5 },
                    // The lunge/whip attacks carry their own burst.
                    "dugbog" => GaitSpeeds { walk: 1.2, jog: 3.0, sprint: 4.5 },
                    // Slower than a troll.
                    "tombprotector_boss" => GaitSpeeds { walk: 1.0, jog: 2.5, sprint: 4.0 },
                    "tombprotector_grunt" => GaitSpeeds { walk: 1.5, jog: 4.2, sprint: 6.0 },
                    "tombprotector_minion" => GaitSpeeds { walk: 1.4, jog: 3.8, sprint: 5.5 },
                    // HL's Graphorn gaits (`graphorn_wild.ron`: walk 1.3, trot 3.5, gallop 7).
                    "graphorn" => GaitSpeeds { walk: 1.3, jog: 3.5, sprint: 7.0 },
                    // A tankier goblin boss (300 hp vs. a loyalist's 90).
                    "goblin_ranrok" => GaitSpeeds { walk: 1.4, jog: 4.0, sprint: 6.0 },
                    _ if kind.starts_with("goblin") => GaitSpeeds { walk: 1.4, jog: 4.0, sprint: 6.5 },
                    _ => GaitSpeeds { walk: 1.56, jog: 4.5, sprint: 5.8 },
                };
                let drops = (7..10).filter_map(|i| g(i).and_then(get_s)).collect();
                let mesh = if kind == "troll" { troll_mesh(&id) } else { None };
                by_id.insert(id.clone(), defs.len());
                let my_apparate_attack = apparate_attack.contains(&id);
                defs.push(EnemyDef {
                    name: shared::enemy::default_name(&id),
                    id,
                    kind,
                    faction,
                    level,
                    max_hp: hp.max(5.0),
                    aggro_m: match aggr.as_str() {
                        "Low" => 12.0,
                        "High" | "Very High" => 24.0,
                        _ => 18.0,
                    } + if kind == "troll" { 4.0 } else { 0.0 },
                    aim_err_deg: match acc.as_str() {
                        "Very High" => 1.0,
                        "High" => 2.0,
                        "Low" | "Very Low" => 8.0,
                        _ => 4.5,
                    },
                    tempo: match aggr.as_str() {
                        "Low" => 3.2,
                        "High" | "Very High" => 1.6,
                        _ => 2.3,
                    },
                    flee_chance: match kind {
                        "troll" => 0.0,
                        "wolf" => 0.35,
                        "spider" | "acromantula" => 0.15,
                        // Mindless undead: HL's Inferi never break off; nor do hatchlings.
                        "inferi" | "spiderling" => 0.0,
                        "dugbog" => 0.3,
                        "goblin_chieftain" | "goblin_shielded" => 0.2,
                        // Animated guardians (and a boss fight) never break off.
                        "tombprotector_boss" | "tombprotector_grunt" | "tombprotector_minion" | "goblin_ranrok" | "rookwood" => 0.0,
                        _ => 0.45,
                    },
                    shield: shield_of.0,
                    shield_recover: shield_of.1,
                    shield_deflects: shield_of.2,
                    defends: matches!(kind, "darkwizard" | "rookwood" | "goblin_mage" | "goblin_shielded" | "tombprotector_grunt"),
                    gaits,
                    hit,
                    attacks: atk,
                    drops,
                    variants,
                    ai: enemy_ai::Profile::default(),
                    counters: my_counters.iter().map(|c| c.0).collect(),
                    apparate_attack: my_apparate_attack,
                    mesh,
                });
                counter_ids.push(my_counters.into_iter().map(|c| c.1).collect::<Vec<String>>());
            }
        }
        // The wild adult Graphorn (2026-10-15 hostile beasts): no `EnemyDefinition` row (HL spawns it
        // from its beast den, not an encounter volume); its health is its `NPCLevelScaling` row.
        if hostile_beasts_on() && !by_id.contains_key("Graphorn") {
            let hp = health.get("Graphorn").copied().unwrap_or(500.0) * HL_SCALE;
            by_id.insert("Graphorn".to_owned(), defs.len());
            defs.push(EnemyDef {
                id: "Graphorn".into(),
                name: "Graphorn".into(),
                kind: "graphorn",
                faction: Faction::Beasts,
                level: 1,
                max_hp: hp.max(5.0),
                aggro_m: 18.0,
                aim_err_deg: 4.5,
                tempo: 2.3,
                // HL's Graphorn fights until it is subdued.
                flee_chance: 0.0,
                defends: false,
                shield: 0,
                shield_recover: 3.0,
                shield_deflects: 4,
                gaits: GaitSpeeds { walk: 1.3, jog: 3.5, sprint: 7.0 },
                hit: shared::enemy::hit_body_for("graphorn", false),
                attacks: graphorn_attacks(&dmg_levels),
                drops: vec![],
                variants: 1,
                ai: enemy_ai::Profile::default(),
                counters: vec![],
                apparate_attack: false,
                mesh: None,
            });
            counter_ids.push(vec![]);
        }
        // HL's AI tables: each attack's ticket, each enemy's behaviour profile.
        let ai = enemy_ai::AiTables::load(&c);
        for (d, cids) in defs.iter_mut().zip(&counter_ids) {
            d.ai = ai.profile(&d.id);
            for a in &mut d.attacks {
                a.ticket = ai.ticket_of(&d.id, &a.id);
                a.cond = ai.ticket(a.ticket).cond;
            }
            // HL's `CounterAttack` ticket (0.05 s rest: a counter is a reaction, not a turn).
            for (c, id) in d.counters.iter_mut().zip(cids) {
                c.ticket = ai.ticket_of(&d.id, id);
            }
        }
        info!("enemies: HL AI tables: {}", ai.summary());
        Ok(Data { defs, by_id, unsupported: HashMap::new(), ai })
    }
}

// ---------------------------------------------------------------------------
// Spawners
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum SpawnState {
    Dormant,
    Active { since: f32, empty_since: Option<f32> },
    Cleared { until: f32 },
}

struct Spawner {
    name: String,
    level: String,
    /// Which world this volume's bodies belong to (M4b dungeon enemies): `Overland`, by far the
    /// common case, or a specific dungeon's `world_key`. Every player/body distance and target
    /// check is filtered by this, since a dungeon's own local frame sits near the same raw
    /// coordinates as the Overland's origin (docs/design/dungeons.md §3) — two spawners can share
    /// numeric space while belonging to entirely different worlds.
    world: PlayerWorld,
    /// Feet-ish centre (Bevy) and half extents on the ground plane.
    center: Vec3,
    half: Vec2,
    /// rc139: HL's volume half-height (m; `StoredVolumeExtents` z), 0 for spawners that are not one of HL's
    /// volumes. A member's ground is searched over the volume's whole height ([`spawn_spot`]).
    half_y: f32,
    yaw: f32,
    wake_m: f32,
    /// (def index, min, max).
    members: Vec<(usize, u32, u32)>,
    state: SpawnState,
    bodies: Vec<Entity>,
    /// Members still to place (ground not loaded yet).
    pending: Vec<usize>,
    defeated: u32,
    /// Group-combat scaling (docs/design/enemies.md): health + outgoing damage multiplier for
    /// this wake, fixed at the moment the volume wakes from the number of players within
    /// `wake_m` + [`GROUP_SCALE_EXTRA_M`] of it then (not re-evaluated mid-fight, so a player
    /// leaving or joining mid-fight can't be exploited to re-trivialize or re-inflate a fight
    /// already in progress).
    group_mul: f32,
    /// Open-world dungeons: outgoing-damage multiplier when it differs from `group_mul` (a
    /// boss's party scaling, `boss_scale`); `None` = same as `group_mul`.
    dmg_mul: Option<f32>,
    /// Holds a boss-rank member (open-world dungeons: party scaling, the long respawn).
    boss: bool,
    /// At one of HL's bandit camps (its spawn points, its respawn timer).
    camp: Option<Camp>,
    /// rc145: any other volume's groups' placed `SpawnLocations` (unnamed), where a member stands when its spot in
    /// the volume has no ground (CO_BA_Dungeon_01's Inferi: HL's boxes sit 6-9 m under the floor their points are on).
    placed: Option<Camp>,
    /// rc102 (`crate::worldboss`): a world boss's lair (one of HL's Infamous Foes): its name on the body, the
    /// world-boss group scaling, no respawn of its own and personal loot instead of the kill's drops.
    foe: Option<crate::worldboss::FoeTag>,
    /// rc160 (`dungeon.champion_from_band`): a dungeon's champion, one body beside its final volume ([`place_champions`]).
    champion: bool,
}

#[derive(Default, Debug)]
struct Stats {
    spawned: u32,
    despawned: u32,
    wakes: u32,
    sleeps: u32,
    engagements: u32,
    casts: u32,
    swings: u32,
    melee_landed: u32,
    defeats: u32,
    flees: u32,
    returns: u32,
    protegos: u32,
    dodges: u32,
    counters: u32,
    escapes: u32,
    apparates: u32,
    buffs: u32,
    summons: u32,
    hatched: u32,
    think_ms: f32,
    think_runs: u32,
    think_ms_max: f32,
}

#[derive(Resource)]
pub struct Enemies {
    data: Data,
    spawners: Vec<Spawner>,
    max_enemies: usize,
    next_id: u64,
    rng: u64,
    stats: Stats,
    /// Spiderlings to hatch (an acromantula's summon, a destroyed egg sac), placed by `spawners`.
    summons: Vec<Summon>,
    /// Group alerts raised outside `think` (hatchlings joining a fight), merged on its next pass.
    queued_alerts: Vec<(usize, Entity)>,
    /// `worldfx` egg sacs destroyed after this tick are still to hatch.
    eggsac_tick: u32,
    /// Volumes with a body that is alert, engaged or fleeing, as of the last tick ([`Enemies::cleared_at`]).
    fighting: std::collections::HashSet<usize>,
    /// Economy Stage G (`crate::worldloop`): the market events' patrol groups (tag, spawner), the
    /// signature of the orders they were placed for, and retired groups still finishing a fight.
    event_groups: Vec<(String, usize)>,
    event_key: String,
    event_retired: Vec<usize>,
    /// Lore-loop §6 (`quests::isidora`): open-world dungeon volumes that were just cleared (world key,
    /// volume index), drained by the Keepers' trail (at most 64 kept).
    pub volume_clears: Vec<(String, usize)>,
    /// rc102 (`crate::worldboss`): the world bosses' lairs placed (order key, spawner).
    boss_groups: Vec<(String, usize)>,
    /// rc160 (`dungeon.champion_from_band`): dungeon world keys whose champion has been decided ([`place_champions`]).
    champions_done: std::collections::HashSet<String>,
}

/// Spiderlings to hatch at `at` (HL `Spider_Attack_Summon` / `BP_EggSackA.SpawnEnemySpiders`).
#[derive(Clone, Debug)]
struct Summon {
    /// The summoner's group (None: a new one-off group at the egg sac).
    spawner: Option<usize>,
    at: Vec3,
    world: PlayerWorld,
    count: u32,
    /// Who they go for.
    target: Option<Entity>,
}

impl Enemies {
    /// rc150 (`dungeons::quiet_arrival`): the enemy volumes of dungeon world `key`, as (centre, wake radius) — a player
    /// nearer a centre than its radius wakes that group.
    pub(crate) fn wake_spheres(&self, key: &str) -> Vec<(Vec3, f32)> {
        self.spawners.iter().filter(|s| matches!(&s.world, PlayerWorld::Dungeon(k) if k.eq_ignore_ascii_case(key))).map(|s| (s.center, s.wake_m)).collect()
    }

    /// rc148 (the quest guide): the Overland's enemy groups that aren't cleared, one row per member type: (volume centre,
    /// HL enemy id, art kind, the group's health: its members' most bodies x their health). A "Defeat" step points at one
    /// when no body is awake nearby (volumes sleep until a player comes within their wake range). HL's `Level` is 1 for
    /// every Overland enemy, so health is the measure. World bosses' lairs are left out. rc149: and the range it wakes
    /// from (a fight there wakes the groups whose range covers it).
    pub fn overland_groups(&self) -> impl Iterator<Item = (Vec3, &str, &'static str, u32, f32)> + '_ {
        let defs = &self.data.defs;
        self.spawners
            .iter()
            .filter(|s| s.foe.is_none() && crate::dungeons::in_overland(&s.world) && !matches!(s.state, SpawnState::Cleared { .. }))
            .flat_map(move |s| {
                let top = s.members.iter().map(|(d, _, n)| (defs[*d].max_hp.max(0.0) * *n as f32) as u32).sum::<u32>();
                s.members.iter().map(move |(d, _, _)| (s.center, defs[*d].id.as_str(), defs[*d].kind, top, s.wake_m))
            })
    }

    /// rc170 (the quest guide): the Overland's cleared groups that will respawn, one row per member type: (volume centre,
    /// HL enemy id, art kind). A "Defeat" step with no group near waits at one rather than leading far away.
    pub fn overland_respawns(&self) -> impl Iterator<Item = (Vec3, &str, &'static str)> + '_ {
        let defs = &self.data.defs;
        self.spawners
            .iter()
            .filter(|s| s.foe.is_none() && crate::dungeons::in_overland(&s.world) && matches!(s.state, SpawnState::Cleared { until } if until.is_finite()))
            .flat_map(move |s| s.members.iter().map(move |(d, _, _)| (s.center, defs[*d].id.as_str(), defs[*d].kind)))
    }

    /// Open-world dungeons: where `world_key`'s boss volumes sit (its boss caches are the chests
    /// near them — `crate::dungeon_world`).
    pub fn boss_spots(&self, world_key: &str) -> Vec<Vec3> {
        self.spawners.iter().filter(|s| s.boss && matches!(&s.world, PlayerWorld::Dungeon(k) if k == world_key)).map(|s| s.center).collect()
    }

    /// An enemy type's name as its body is called (`GoblinChieftain` → "Goblin Chieftain").
    pub fn display_name(&self, id: &str) -> Option<&str> {
        self.data.by_id.get(id).copied().or_else(|| self.data.defs.iter().position(|d| d.id == id)).map(|d| self.data.defs[d].name.as_str())
    }

    /// `dungeon.guardian_cache`: where `world_key`'s final volume sits ([`final_volume`]: the one farthest from
    /// `arrival`; `None` with a boss or no volumes). Its chest is the guardian's cache (`crate::dungeon_world`).
    pub fn guardian_spot(&self, world_key: &str, arrival: Vec3) -> Option<Vec3> {
        let vols: Vec<(usize, Vec3, bool)> =
            self.spawners.iter().enumerate().filter(|(_, s)| matches!(&s.world, PlayerWorld::Dungeon(k) if k == world_key) && s.foe.is_none() && !s.champion && !s.members.is_empty()).map(|(i, s)| (i, s.center, s.boss)).collect();
        final_volume(&vols, arrival).map(|i| self.spawners[i].center)
    }

    /// Every volume of `world_key` at `spot` (a final volume and its champion) is cleared, and no volume within
    /// `room` metres of it has a body still fighting (alert, engaged or fleeing). An idle straggler, or a group
    /// behind a wall that never noticed anyone, does not hold the cache shut.
    pub fn cleared_at(&self, world_key: &str, spot: Vec3, room: f32) -> bool {
        let here = |s: &&Spawner| matches!(&s.world, PlayerWorld::Dungeon(k) if k == world_key);
        let mut at = self.spawners.iter().filter(here).filter(|s| s.center.distance(spot) < 0.5).peekable();
        at.peek().is_some()
            && at.all(|s| matches!(s.state, SpawnState::Cleared { .. }))
            && !self.spawners.iter().enumerate().any(|(i, s)| here(&s) && s.center.distance(spot) <= room && matches!(s.state, SpawnState::Active { .. }) && self.fighting.contains(&i))
    }

    /// rc102 (`crate::worldboss`): a world boss's fight grew to `party` (latecomers): its health scale × `hp_k` (the
    /// enrage line and the heal home follow) and its damage × `dmg_k`.
    pub fn rescale_world_boss(&mut self, brain: &mut EnemyBrain, party: u32, hp_k: f32, dmg_k: f32) {
        let s = &mut self.spawners[brain.spawner];
        s.group_mul *= hp_k;
        if let Some(d) = s.dmg_mul.as_mut() {
            *d *= dmg_k;
        }
        if let Some(t) = s.foe.as_mut() {
            t.party = party;
        }
        brain.dmg_mul *= dmg_k;
        brain.last_hp *= hp_k;
    }

    /// A body's full health: its HL health × its volume's group scale (what `spawn_enemy` gave it; a world boss's
    /// rescale moves both). rc104: the heal home, enrage and flee lines all use it; they used the unscaled body.
    fn full_hp(&self, brain: &EnemyBrain) -> f32 {
        self.data.defs[brain.def].max_hp * self.spawners[brain.spawner].group_mul
    }

    /// rc102 (`crate::worldboss`): HL's own Overland spawn volumes (not event patrols, camps' extra groups or lairs):
    /// (volume name, centre, the client kinds of its members).
    pub fn overland_volumes(&self) -> Vec<(String, Vec3, Vec<&'static str>)> {
        self.spawners
            .iter()
            .filter(|s| s.world == PlayerWorld::Overland && s.foe.is_none() && s.level != "worldloop" && !s.members.is_empty())
            .map(|s| {
                let mut kinds: Vec<&'static str> = s.members.iter().map(|(d, ..)| self.data.defs[*d].kind).collect();
                kinds.dedup();
                (s.name.clone(), s.center, kinds)
            })
            .collect()
    }

    /// rc102: has `id` (an HL enemy id) a body here?
    pub fn has_body(&self, id: &str) -> bool {
        self.data.by_id.contains_key(id)
    }

    /// Lore-loop §6: how many spawn volumes `world_key` (an open-world dungeon) has.
    pub fn dungeon_volumes(&self, world_key: &str) -> usize {
        self.spawners.iter().filter(|s| matches!(&s.world, PlayerWorld::Dungeon(k) if k == world_key)).count()
    }

    fn rand(&mut self) -> f32 {
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        (self.rng.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 40) as f32 / (1u64 << 24) as f32
    }
}

/// Server-owned hook (combat round 2, 2026-10-30): a bandit camp's volume was cleared (HL's
/// `Challenge_Progress_BanditCamps`). The combat-XP system (`school::xp::pvm`) takes the entries
/// and pays the camp-clear bonus (`school.xp_camp_clear`) to the players of that world near it.
#[derive(Resource, Default)]
pub struct CampClears(pub Vec<CampCleared>);

#[derive(Clone, Debug)]
pub struct CampCleared {
    pub camp: String,
    /// The volume's centre and the radius (m) a player must be inside to share the bonus.
    pub center: Vec3,
    pub radius: f32,
    pub world: PlayerWorld,
    pub defeated: u32,
}

/// Server-owned loot hook: what a defeated enemy dropped and for whom (HL's
/// `EnemyDefinition.Drop1..3`). `inventory::drain_enemy_loot` reads it with a cursor and gives
/// each drop to its taker; the log keeps every drop since start.
#[derive(Resource, Default)]
pub struct LootDrops(pub Vec<LootDrop>);

#[derive(Clone, Debug)]
pub struct LootDrop {
    pub enemy: String,
    /// Client art kind (`Creature::kind`) and HL level, so a kill event doesn't need to
    /// re-derive them from `enemy`'s id string (the progression system's combat-XP hook).
    /// Not read anywhere in this crate yet — the consumer is the other agent's progression
    /// system (docs/design/progression.md); `allow` so that doesn't warn until it lands.
    #[allow(dead_code)]
    pub kind: String,
    #[allow(dead_code)]
    pub level: u8,
    pub items: Vec<String>,
    pub feet: Vec3,
    /// `PlayerId` of the last attacker (0 = unknown).
    pub credit: u64,
    /// School life (combat XP, docs/design/progression.md §2.1): this creature's own `PlayerId`,
    /// so the kill can be matched to its `DamageEvent`s (credit ≥ 10 % max HP) and its body.
    pub instance: u64,
    /// Which world the creature died in (open-world dungeons: a boss kill opens its cache).
    pub world: PlayerWorld,
}

/// Server-owned combat-XP hook (docs/design/progression.md, built by another agent):
/// non-fatal damage a *player* (never another creature; no EvE XP) deals to an enemy,
/// pushed the moment the brain notices the hp drop (`think`'s hurt detection). The final,
/// fatal point of damage is **not** here — that's [`LootDrops`], which already carries the
/// kill's credit — so a creature's full combat lifetime is: some `DamageEvent`s, then one
/// `LootDrop`. Never touched by `combat.rs`: both are enemies.rs-only, so no PvP code path
/// changes to get them.
#[derive(Resource, Default)]
pub struct CombatXpEvents(pub Vec<DamageEvent>);

// Not read anywhere in this crate yet — the consumer is the other agent's progression system
// (docs/design/progression.md); `allow` so that doesn't warn until it lands.
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct DamageEvent {
    /// `PlayerId` of whoever dealt it.
    pub attacker: u64,
    pub enemy: String,
    pub kind: String,
    pub level: u8,
    pub amount: f32,
    /// School life (combat XP): the damaged creature's `PlayerId` (see [`LootDrop::instance`]).
    pub instance: u64,
}

// ---------------------------------------------------------------------------
// Bodies
// ---------------------------------------------------------------------------

/// Current attack: which, when it hits, when it ends.
#[derive(Clone, Copy, Debug)]
struct Swing {
    attack: usize,
    hit_at: f32,
    end_at: f32,
    landed: bool,
}

#[derive(Component, Default)]
pub struct EnemyBrain {
    def: usize,
    spawner: usize,
    home: Vec3,
    phase: Phase,
    phase_since: f32,
    target: Option<Entity>,
    target_seen: f32,
    next_think: f32,
    /// Where to go (feet) and how fast.
    goal: Option<(Vec3, Gait)>,
    /// Face this point while moving (combat strafing).
    face: Option<Vec3>,
    swing: Option<Swing>,
    next_attack: f32,
    /// Attack picked for the next swing (melee approach).
    pending: Option<usize>,
    strafe: f32,
    strafe_until: f32,
    protego_until: f32,
    /// Coloured shield (HL `DefenseLevel`): down until this time after a break.
    shield_down_until: f32,
    /// The shield was up (and asked for) on the previous `act`: a drop without our say is a break.
    shield_wanted: bool,
    shield_since: f32,
    dodge_until: f32,
    seen_bolts: Vec<(u64, u32)>,
    fled: bool,
    defeated_at: Option<f32>,
    last_hp: f32,
    /// Group-combat scaling (docs/design/enemies.md): this body's outgoing-damage multiplier,
    /// fixed at spawn from how many players were near its volume when it woke (`Spawner::group_mul`).
    dmg_mul: f32,
    /// Named-boss phases (docs/design/enemies.md §7, `tombprotector_boss`/`goblin_ranrok`/
    /// `rookwood` only): 1.0 normally, [`ENRAGE_TEMPO_MUL`] below [`ENRAGE_HP_FRAC`] of max hp
    /// (faster attacks — recomputed every think tick from current hp, so it drops the instant
    /// the boss crosses the threshold and never un-enrages on a heal). Read by both `think`
    /// (cast tempo) and `act` (melee tempo); kept here instead of re-deriving in `act` since
    /// that system has no `Vitals` in its query.
    tempo_mul: f32,
    enraged: bool,
    cell: Option<usize>,
    patrol_wait: f32,
    /// Detour around an obstacle: a nav path and where it leads.
    path: Vec<Vec3>,
    wp: usize,
    search: Option<nav::Search>,
    blocked_since: Option<f32>,
    /// The walk home: (the Return's `phase_since`, closest to home so far, when it last got closer).
    ret: Option<(f32, f32, f32)>,
    // --- HL combat AI (`enemy_ai`) ---
    /// HL target sense: 0..1 (half = "sensed something", 1 = aggro), and of whom.
    awareness: f32,
    aware_of: Option<Entity>,
    sensed: bool,
    /// The attack ticket held: (target, ticket type).
    ticket: Option<(Entity, u16)>,
    /// A spell winding up: (attack, release time).
    cast: Option<(usize, f32)>,
    /// Crowd-controlled on the previous think, its statuses then, and when it may act again.
    cc: bool,
    statuses: u32,
    recover_until: f32,
    /// When this body started fighting its current target (HL `MinMoveTimePriorToAttack`).
    engaged_since: f32,
    /// Last hurt (and by whom): HL `AttackedTicketsAdd`, new-spot-after-damage.
    hurt_at: f32,
    hurt_by: u64,
    /// HL agility: next positioning roll, and the current spot offset (deg) around the fan slot.
    next_reposition: f32,
    spot_jitter: f32,
    /// Between attacks: next taunt chance.
    next_taunt: f32,
    /// The target's crowd-control bits on the previous think (`target_flags`), for reactions.
    target_flags: u8,
    /// Lost its target earlier this fight (a re-sighting is HL's `ReacquireAggro`).
    lost_target: bool,
    /// Where the target was last seen or heard (HL `BTT_MoveToLastKnownTargetLoc`).
    last_seen: Vec3,
    // --- HL counters, apparate, buffs (2026-10-15) ---
    /// Deflects in a row on its guard (HL `CounterAttackDeflectLimit`).
    guard: enemy_ai::Guard,
    /// Recent hit times (HL `EscapeHitLimit` / `EscapeHitTime`).
    hits: Vec<f32>,
    /// A counter cast to release: (when, spell, red, HL damage; 0 = the spell table's).
    counter: Option<(f32, Spell, bool, f32)>,
    /// An apparate hop in progress, and the hops still to make in this chain (each ends in a cast).
    hop: Option<Hop>,
    hops_left: u8,
    /// No non-counter hop before this.
    next_hop: f32,
    /// A goblin mage's damage buff on this body runs out at this time.
    buff_until: f32,
    /// Spoke HL's `VO_Enemy_levitated_sustained` for the current float.
    lift_barked: bool,
    /// An apparate hop's landing (body position), applied by [`teleport_hops`].
    teleport: Option<Vec3>,
    /// Lying in wait (2026-10-15 creature gap pass, `CS_LURK`): a buried inferius or a hidden dugbog.
    lurk: Option<Lurk>,
}

/// How a body lies in wait until something comes close (HL's ambushers).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lurk {
    /// An inferius under the ground: not drawn; it rises (HL
    /// `Inf_BM_Spawn_Ground_Stand_01`, [`ACTION_EMERGE`]) when a player comes within
    /// [`INFERI_EMERGE_M`], it is hurt, or its group is alerted.
    Buried,
    /// A dugbog in its camouflage pose (HL `Dgbg_Cmbt_Hide`): it springs its stealth lunge
    /// (`Dugbog_Attack_Stealth`, `Dgbg_Cmbt_Hide_Lunge_Start`) at a player within [`DUGBOG_AMBUSH_M`].
    Hidden,
}

/// A player this close wakes a buried inferius (m; HL's inferi rise as you walk among them).
pub const INFERI_EMERGE_M: f32 = 9.0;
/// How long the rise takes before it fights (s): HL's `Inf_BM_Spawn_Ground_Stand_01` is 6.000 s
/// (181 frames at 30 fps; `SequenceLength`, measured with `hlassets` example `creature_gap_probe anim`).
pub const INFERI_EMERGE_S: f32 = 6.0;
/// A player this close springs a hidden dugbog's ambush (m: its stealth lunge's reach + carry).
pub const DUGBOG_AMBUSH_M: f32 = 5.5;

fn env_on(var: &str) -> bool {
    std::env::var(var).map_or(true, |v| v != "0")
}

/// `OPENHL_INFERI_EMERGE=0`: inferi spawn standing (the pre-2026-10-15 behaviour).
pub fn inferi_emerge_on() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| env_on("OPENHL_INFERI_EMERGE"))
}

/// `OPENHL_DUGBOG_HIDE=0`: dugbogs spawn awake and roll the stealth lunge like any attack (pre-2026-10-15).
pub fn dugbog_hide_on() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| env_on("OPENHL_DUGBOG_HIDE"))
}

/// `OPENHL_TROLL_VARIANTS=0`: every troll draws as the Forest troll (pre-2026-10-15).
pub fn troll_variants_on() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| env_on("OPENHL_TROLL_VARIANTS"))
}

/// `OPENHL_HOSTILE_BEASTS=0`: wild Graphorns only stand and stare (pre-2026-10-15); no `Graphorn` enemy type.
pub fn hostile_beasts_on() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| env_on("OPENHL_HOSTILE_BEASTS"))
}

/// How a freshly spawned body of `kind` lies in wait (None: it stands about).
fn lurk_for(kind: &str) -> Option<Lurk> {
    match kind {
        "inferi" if inferi_emerge_on() => Some(Lurk::Buried),
        "dugbog" if dugbog_hide_on() => Some(Lurk::Hidden),
        _ => None,
    }
}

/// HL's dugbog ambush (`Dugbog_Attack_Stealth`): only sprung from hiding while hiding is on.
fn ambush_only(kind: &str, attack_id: &str) -> bool {
    kind == "dugbog" && dugbog_hide_on() && attack_id.to_ascii_lowercase().contains("stealth")
}

/// A wild beast that turns on a player (`beasts.rs`): the enemy brain replaces its body with an
/// enemy of the same replicated `Creature` kind at the same spot.
#[derive(Clone, Debug)]
pub struct WildProvoke {
    pub body: Entity,
    /// HL enemy id of the fighting beast (`Graphorn`).
    pub def: String,
    /// Its feet, and its den (it walks back there when the fight is over).
    pub feet: Vec3,
    pub home: Vec3,
    pub target: Entity,
}

/// Wild beasts handed to the enemy brain (written by `beasts.rs`, drained by `spawners`). Inserted
/// only while the enemies module runs, so without it beasts keep to staring.
#[derive(Resource, Default)]
pub struct WildAggro(pub Vec<WildProvoke>);

/// HL's wild beasts that fight (2026-10-15 hostile beasts): `CreatureDefinition.isAgressive` with HL
/// combat clips. Only the adult Graphorn has them (`GRAP_CMBT_*`, `IDA_Graphorn_Aggressive`); HL's
/// Hippogriff and Thestral rigs have no attack clips at all (stunned / protective reactions only;
/// the Thestral isn't even `isAgressive`), so they keep to watching and bolting.
pub fn wild_enemy_def(species: &str) -> Option<&'static str> {
    (hostile_beasts_on() && species == "Graphorn").then_some("Graphorn")
}

/// One apparate hop (HL `ABL_DW_ApparateOut` → `ApparateWait` → `ApparateIn`).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Hop {
    stage: HopStage,
    /// The current stage ends.
    until: f32,
    /// Where it lands (feet).
    dest: Vec3,
    /// The cast after landing: (spell, red, HL damage; 0 = the spell table's); None = a plain reposition.
    then: Option<(Spell, bool, f32)>,
    /// A spider's burrow (HL `ABL_Spider_Attack_BurrowStrike`): it surfaces with this attack's blow.
    burrow: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HopStage {
    /// Disapparating (`apparate_out` plays): still there, already untouchable.
    Out,
    /// Gone (`CS_HIDDEN`), already moved.
    Gone,
    /// Reappeared (`apparate_in` plays).
    In,
}

impl EnemyBrain {
    /// rc169-accept: where this body spawned (its feet on the ground; the guide ignores a body sunk far below it).
    pub fn home(&self) -> Vec3 {
        self.home
    }

    /// The spawn volume this body belongs to (its group).
    pub fn spawner(&self) -> usize {
        self.spawner
    }
}

/// Candidate flags: the target is crowd-controlled / levitated / petrified (`TicketCond`s, reactions).
const TF_CC: u8 = 1;
const TF_LIFTED: u8 = 2;
const TF_PETRIFIED: u8 = 4;

fn target_flags(st: &CombatState, tick: u32) -> u8 {
    let mut f = 0;
    if enemy_ai::in_cc(st, tick) {
        f |= TF_CC;
    }
    if st.has(Status::Levitated, tick) {
        f |= TF_LIFTED;
    }
    if st.has(Status::Petrified, tick) {
        f |= TF_PETRIFIED;
    }
    f
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Gait {
    Walk,
    Jog,
    Sprint,
}

pub struct EnemiesPlugin(pub EnemiesConfig);

impl Plugin for EnemiesPlugin {
    fn build(&self, app: &mut App) {
        let cfg = &self.0;
        let t0 = std::time::Instant::now();
        let mut data = match Data::load(&cfg.db) {
            Ok(d) => d,
            Err(e) => {
                warn!("enemies: disabled ({e})");
                return;
            }
        };
        let origin = app.world().resource::<ServerSettings>().world.as_ref().map_or([354430.0, -443246.0, -83000.0], |w| w.origin_ue_cm);
        let to_overland = |ue: [f64; 3]| Vec3::new((ue[0] - origin[0] as f64) as f32, (ue[2] - origin[2] as f64) as f32, (ue[1] - origin[1] as f64) as f32) * 0.01;
        // A separate world's own local frame has no Overland origin to subtract (its origin is
        // [0,0,0] — docs/design/dungeons.md §1), the same formula `dungeons::data::ue_to_bevy`
        // uses for that case.
        let to_local = |ue: [f64; 3]| Vec3::new(ue[0] as f32, ue[2] as f32, ue[1] as f32) * 0.01;
        let mut volumes = vec![];
        let mut skipped_levels = 0;
        let mut dungeon_volumes = 0;
        let camps_on = bandit_camps_on();
        let camp_tables = if camps_on { CampTables::load(&cfg.db) } else { CampTables::default() };
        let scope = if camps_on { CampScope::load(&cfg.db) } else { CampScope::default() };
        let mut scoped: HashMap<&'static str, usize> = HashMap::new();
        for d in &cfg.volumes {
            // `OPENHL_BANDIT_CAMPS=0`: only the volumes the name-based sweep found (pre-pass).
            if !camps_on && !named_volume(&d.name) {
                continue;
            }
            // Camp scope: class-found spawners HL only loads for missions, tent interiors, later waves.
            if let Some(why) = scope.drop_reason(d) {
                if d.items.iter().any(|it| it.ty == "EnemyDefinition" && data.by_id.contains_key(&it.name)) {
                    *scoped.entry(why).or_default() += 1;
                }
                continue;
            }
            // Mission scripting and world events (placed at run time, their volumes sit at the
            // origin) are never ours. Everything else is either an Overland volume, or — M4b
            // dungeon enemies — a real separate world's own volume (`dungeon_key_for_level`'s
            // candidate key, confirmed against `cfg.dungeon_keys` so a merely dungeon-shaped path
            // can't be routed to a world that doesn't exist). HL's combat challenges
            // (`Environment/Challenges/Combat_Challenges`, scripted arena waves, found by the
            // 2026-10-21 class-based sweep) are mission scripting too.
            let l = d.level.to_ascii_lowercase();
            let world = if l.contains("/missions/") || l.contains("/worldevents/") || l.contains("/challenges/") {
                None
            } else if l.starts_with("/game/levels/overland") || (l.starts_with("/game/environment/") && !l.contains("dungeon")) {
                Some((PlayerWorld::Overland, to_overland(d.center_ue)))
            } else {
                hlassets::worldindex::dungeon_key_for_level(&d.level)
                    .filter(|k| cfg.dungeon_keys.contains(k))
                    // Worlds whose maps sit in a differently named folder (`Sanctum_Dungeon_Cavern/
                    // Sub_Sanctum_Dungeon_Cavern2_*`, docs/design/dungeons-open-world.md §1.3): by the
                    // sublevel's own `Sub_<key>_` name.
                    .or_else(|| {
                        let n = d.level.rsplit('/').next().unwrap_or("").to_ascii_lowercase();
                        cfg.dungeon_keys.iter().find(|k| n.starts_with(&format!("sub_{}_", k.to_ascii_lowercase())) || n == k.to_ascii_lowercase()).cloned()
                    })
                    .map(|k| (PlayerWorld::Dungeon(k), to_local(d.center_ue)))
            };
            let Some((world, center)) = world else {
                skipped_levels += 1;
                continue;
            };
            let mut members = vec![];
            for it in &d.items {
                if it.ty != "EnemyDefinition" {
                    continue;
                }
                match data.by_id.get(&it.name) {
                    Some(&i) => members.push((i, it.min.max(1), it.max.max(it.min.max(1)))),
                    None => *data.unsupported.entry(it.name.clone()).or_default() += 1,
                }
            }
            if members.is_empty() {
                continue;
            }
            if matches!(world, PlayerWorld::Dungeon(_)) {
                dungeon_volumes += 1;
            }
            let mut half = Vec2::new(d.extent_ue[0] as f32, d.extent_ue[1] as f32) * 0.01;
            let mut center = center;
            let mut yaw = (d.yaw_deg as f32).to_radians();
            // Bandit camps (docs/properties/env-escapes.md "Bandit camps"): a camp spawner's 2 m box is only where HL's
            // tool put it; its group patrols the station's `Locations` volume (`BanditCampPatrol`)
            // and spawns at the group's placed `SpawnLocations`.
            let mut camp = None;
            if camps_on && world == PlayerWorld::Overland {
                if let Some(&(o, e, rz)) = camp_tables.stations.get(&d.station.to_ascii_lowercase())
                    && half.max_element() < 3.0
                {
                    center = to_overland(o);
                    // HL's patrol volumes run to ~60 m; kept within 15 m so a group stays one camp.
                    half = (Vec2::new(e[0] as f32, e[1] as f32) * 0.01).min(Vec2::splat(15.0));
                    yaw = (rz as f32).to_radians();
                }
                let name = camp_tables.camp_at(d.center_ue, CAMP_RADIUS_M.get()).map(str::to_owned).or_else(|| (!d.camp.is_empty()).then(|| d.camp.clone()));
                if let Some(name) = name {
                    let mut points: Vec<(usize, Vec<Vec3>)> = vec![];
                    for it in d.items.iter().filter(|it| it.ty == "EnemyDefinition" && !it.points.is_empty()) {
                        if let Some(&i) = data.by_id.get(&it.name) {
                            points.push((i, it.points.iter().map(|p| to_overland(*p)).collect()));
                        }
                    }
                    camp = Some(Camp { name, points, used: vec![] });
                }
            }
            let mut placed = None;
            if camp.is_none() {
                let at = |p: [f64; 3]| if world == PlayerWorld::Overland { to_overland(p) } else { to_local(p) };
                let points: Vec<(usize, Vec<Vec3>)> = d
                    .items
                    .iter()
                    .filter(|it| it.ty == "EnemyDefinition" && !it.points.is_empty())
                    .filter_map(|it| data.by_id.get(&it.name).map(|&i| (i, it.points.iter().map(|p| at(*p)).collect())))
                    .collect();
                if !points.is_empty() {
                    placed = Some(Camp { name: String::new(), points, used: vec![] });
                }
            }
            volumes.push(Spawner {
                name: d.name.clone(),
                level: d.level.rsplit('/').next().unwrap_or(&d.level).to_owned(),
                world,
                center,
                half: half.clamp(Vec2::splat(1.5), Vec2::splat(25.0)),
                half_y: (d.extent_ue[2] as f32 * 0.01).max(0.0),
                yaw,
                wake_m: (d.trigger_cm / 100.0).clamp(WAKE_MIN_M.get(), WAKE_MAX_M.get()),
                members,
                state: SpawnState::Dormant,
                bodies: vec![],
                pending: vec![],
                defeated: 0,
                group_mul: 1.0,
                dmg_mul: None,
                boss: false,
                camp,
                foe: None,
                placed,
                champion: false,
            });
        }
        for v in &mut volumes {
            v.boss = v.members.iter().any(|m| boss_def(&data.defs[m.0]));
        }
        if scope.on {
            let mut s: Vec<_> = scoped.iter().map(|(k, v)| format!("{v} {k}")).collect();
            s.sort();
            info!(
                "enemies: camp scope: {} class-found enemy volumes left out ({}; enemy.camp_scope_*, OPENHL_CAMP_SCOPE=0 keeps them)",
                scoped.values().sum::<usize>(),
                if s.is_empty() { "none".to_owned() } else { s.join(", ") }
            );
        }
        if camps_on && !camp_tables.camps.is_empty() {
            let (held, empty) = camp_coverage(&camp_tables.camps, volumes.iter().filter_map(|v| v.camp.as_ref().map(|c| c.name.as_str())));
            info!(
                "enemies: bandit camps: {} of {} of HL's camps have enemies ({} camp volumes, {} with placed spawn points); empty: {}",
                held,
                camp_tables.camps.len(),
                volumes.iter().filter(|v| v.camp.is_some()).count(),
                volumes.iter().filter(|v| v.camp.as_ref().is_some_and(|c| !c.points.is_empty())).count(),
                if empty.is_empty() { "none".to_owned() } else { empty.join(", ") }
            );
        }
        let mut unsupported: Vec<_> = data.unsupported.iter().map(|(k, v)| (k.clone(), *v)).collect();
        unsupported.sort_by_key(|u| std::cmp::Reverse(u.1));
        info!(
            "enemies: {} enemy types with art ({}), {} spawn volumes ({} in dungeons) ({} of {} swept volumes elsewhere: missions / world events / unreached dungeons); no art yet for {} types ({}) ; loaded in {:.0} ms",
            data.defs.len(),
            data.defs.iter().map(|d| d.id.as_str()).collect::<Vec<_>>().join(", "),
            volumes.len(),
            dungeon_volumes,
            skipped_levels,
            cfg.volumes.len(),
            unsupported.len(),
            unsupported.iter().take(12).map(|(k, v)| format!("{k} x{v}")).collect::<Vec<_>>().join(", "),
            t0.elapsed().as_secs_f32() * 1000.0
        );
        for d in &data.defs {
            info!(
                "enemy type {} \"{}\": {} lvl {} hp {:.0} aggro {:.0} m, attacks {}",
                d.id,
                d.name,
                d.kind,
                d.level,
                d.max_hp,
                d.aggro_m,
                d.attacks
                    .iter()
                    .map(|a| format!(
                        "{}({}, {:.0}-{:.0} m{})",
                        a.id,
                        match a.strike {
                            Strike::Melee { .. } => format!("melee {:.0}", a.damage),
                            Strike::Cast(s) => s.name().to_owned(),
                            Strike::Buff => "ally buff".to_owned(),
                            Strike::Summon => "summon".to_owned(),
                            Strike::Burrow { .. } => format!("burrow {:.0}", a.damage),
                        },
                        a.min_m,
                        a.max_m,
                        if a.unblockable { ", unblockable" } else { "" }
                    ))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        app.insert_resource(Enemies {
            data,
            spawners: volumes,
            max_enemies: cfg.max_enemies,
            next_id: 1,
            fighting: default(),
            rng: 0x9E37_79B9_7F4A_7C15,
            stats: Stats::default(),
            summons: vec![],
            queued_alerts: vec![],
            eggsac_tick: 0,
            event_groups: vec![],
            event_key: String::new(),
            event_retired: vec![],
            volume_clears: vec![],
            boss_groups: vec![],
            champions_done: Default::default(),
        })
            .init_resource::<EnemyCommands>()
            .init_resource::<LootDrops>()
            .init_resource::<CampClears>()
            .init_resource::<CombatXpEvents>()
            .init_resource::<nav::NavCache>()
            .init_resource::<DebugOps>()
            .init_resource::<Gods>()
            .init_resource::<TicketBoard>()
            .init_resource::<BarkQueue>()
            .init_resource::<WildAggro>()
            .add_systems(Update, (commands_in, debug_ops, spawners, think, teleport_hops, act, creature_rooms, log_enemies).chain());
    }
}

/// How many of HL's camps hold at least one enemy volume, and the empty ones' names.
fn camp_coverage<'a>(camps: &[(String, [f64; 3])], held: impl Iterator<Item = &'a str>) -> (usize, Vec<String>) {
    let held: std::collections::HashSet<&str> = held.collect();
    let empty: Vec<String> = camps.iter().filter(|(n, _)| !held.contains(n.as_str())).map(|(n, _)| n.clone()).collect();
    (camps.len() - empty.len(), empty)
}

/// rc139: where a member sampled at `p` (in the volume, at its centre's height) stands; `down(from, max)` is the
/// first surface straight down (distance, |normal.y|), the server's solid ray. First the 4 m search as before
/// (`nav::snap_to_ground`: any surface within 4 m up or down); else the first surface down from the volume's top
/// (`centre_y + half_y`), when it is walkable and at most [`SPAWN_DROP_M`] under the volume's bottom. A top inside a
/// solid (a ray from in it hits at 0 m) tries again from the centre, then the bottom.
/// rc145: a sample whose column a solid fills (all four 4 m starts in it: a gate or statue on HL's floor) first takes
/// the 4 m search halfway to the volume's centre (`centre`), then at the centre, when that finds a walkable floor
/// within the volume's own height; only then the drop, which from in there passed under the floor the solid stands
/// on (Pensieve tombs: 2-3 m under the arena floor).
fn spawn_spot(down: impl Fn(Vec3, f32) -> Option<(f32, f32)>, centre: Vec3, half_y: f32, p: Vec3) -> Option<Vec3> {
    spawn_spot_with(down, centre, half_y, p, spawn_floor_on())
}

/// rc160: `OPENHL_SPAWN_FLOOR=0`: the 4 m search takes the first surface down from 4 m above the sample, as before.
fn spawn_floor_on() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| env_on("OPENHL_SPAWN_FLOOR"))
}

/// rc160: the headroom a member needs over the spot the 4 m search finds (m).
const SPAWN_HEADROOM_M: f32 = 1.7;

/// [`spawn_spot`] with the rc160 floor rule on or off (`floor`). rc160: the 4 m search took the first surface down from
/// 4 m above the sample, so under a low ceiling or beside a rock it put a member on the rock's top or a wall's ledge
/// 4 m up (Cav_Dungeon_05's spiders 5-7 m over the floor the player stands on, in the rock; 225 of its 613 sampled spots
/// had no headroom, a steep surface or a floor under them, `enemies_ground::spawn_heights`). With `floor`, of the four
/// starts' surfaces it takes the one nearest the sample's height that is walkable with [`SPAWN_HEADROOM_M`] free above;
/// when none is, the first surface as before.
fn spawn_spot_with(down: impl Fn(Vec3, f32) -> Option<(f32, f32)>, centre: Vec3, half_y: f32, p: Vec3, floor: bool) -> Option<Vec3> {
    let window = 4.0;
    let stands = |f: Vec3, n: f32| n >= shared::movement::WALKABLE_NORMAL_Y && down(f + Vec3::Y * SPAWN_HEADROOM_M, SPAWN_HEADROOM_M).is_none_or(|(h, _)| h >= SPAWN_HEADROOM_M - 0.05);
    // (spot and |normal.y|, whether every start was inside a solid)
    let near = |q: Vec3| {
        let mut filled = true;
        let (mut first, mut best): (Option<(Vec3, f32)>, Option<(Vec3, f32)>) = (None, None);
        for up in [window, window * 0.5, 0.6, 0.25] {
            let from = q + Vec3::Y * up;
            match down(from, up + window) {
                Some((d, n)) if d > 1e-4 => {
                    let f = from - Vec3::Y * d;
                    if !floor {
                        return (Some((f, n)), false);
                    }
                    first = first.or(Some((f, n)));
                    if stands(f, n) && best.is_none_or(|(b, _)| (f.y - q.y).abs() < (b.y - q.y).abs()) {
                        best = Some((f, n));
                    }
                }
                Some(_) => {}
                None => filled = false,
            }
        }
        match best.or(first) {
            Some(s) => (Some(s), false),
            None => (None, filled),
        }
    };
    let (spot, filled) = near(p);
    if let Some((f, _)) = spot {
        return Some(f);
    }
    if filled {
        let c = Vec3::new(centre.x, p.y, centre.z);
        let fits = |&(f, n): &(Vec3, f32)| n >= shared::movement::WALKABLE_NORMAL_Y && (f.y - centre.y).abs() <= half_y;
        if let Some((f, _)) = [p.lerp(c, 0.5), c].into_iter().find_map(|q| near(q).0.filter(fits)) {
            return Some(f);
        }
    }
    let drop = SPAWN_DROP_M.get();
    if drop <= 0.0 {
        return None;
    }
    let centre_y = centre.y;
    let deepest = centre_y - half_y - drop;
    for y in [centre_y + half_y, centre_y, centre_y - half_y] {
        let from = Vec3::new(p.x, y, p.z);
        match down(from, y - deepest) {
            Some((d, _)) if d <= 1e-4 => continue,
            Some((d, n)) if n >= shared::movement::WALKABLE_NORMAL_Y => return Some(from - Vec3::Y * d),
            _ => return None,
        }
    }
    None
}

/// Where a member of type `def` sampled at `p` stands: [`spawn_spot`] in its volume, else (rc145) at the next of the
/// volume's placed points for its type (`Spawner::placed`, `jitter` apart), as a camp's members do.
fn member_spot(down: impl Fn(Vec3, f32) -> Option<(f32, f32)> + Copy, s: &mut Spawner, def: usize, p: Vec3, jitter: Vec3) -> Option<Vec3> {
    spawn_spot(down, s.center, s.half_y, p).or_else(|| {
        let pt = s.placed.as_mut()?.next_point(def)?;
        spawn_spot(down, pt, 0.0, pt + jitter)
    })
}

/// rc147: where a `/spawn` group beside a player stands: walked out from `feet` towards `want` a metre at a time
/// over walkable floor (each step's surface found straight down from a metre above the last one, at most 1.5 m
/// under it, walkable, `clear` of walls from the last), stopping before a hole, a drop or a wall; `feet` itself
/// when even the first step fails. `None` when there is no floor under `feet` (a flyer, ground not loaded yet).
/// rc146 snapped a point 12 m ahead from 5 m above it: in a mine tunnel that ray starts in the rock and lands on
/// the tunnel's roof or a ledge, and over a hole (GobMine_Dungeon_06's arrival) on nothing; the group fell through.
fn walk_out(down: impl Fn(Vec3, f32) -> Option<(f32, f32)>, clear: impl Fn(Vec3, Vec3) -> bool, feet: Vec3, want: Vec3) -> Option<Vec3> {
    let floor = |at: Vec3, q: Vec3| {
        let from = Vec3::new(q.x, at.y + 1.0, q.z);
        down(from, 2.5).filter(|&(d, n)| d > 1e-4 && n >= shared::movement::WALKABLE_NORMAL_Y).map(|(d, _)| from - Vec3::Y * d)
    };
    let mut at = floor(feet, feet)?;
    let flat = (want - feet).with_y(0.0);
    let len = flat.length();
    if len < 0.5 {
        return Some(at);
    }
    let dir = flat / len;
    for i in 1..=len.ceil() as usize {
        let q = feet + dir * (i as f32).min(len);
        match floor(at, q) {
            Some(next) if clear(at, next) => at = next,
            _ => break,
        }
    }
    Some(at)
}

/// Ground point inside a spawner's volume (the volume's own shape, rotated).
fn spot_in(s: &Spawner, u: f32, v: f32) -> Vec3 {
    let local = Vec2::new((u * 2.0 - 1.0) * s.half.x, (v * 2.0 - 1.0) * s.half.y) * 0.8;
    let rot = Vec2::from_angle(-s.yaw);
    let w = rot.rotate(local);
    s.center + Vec3::new(w.x, 0.0, w.y)
}

fn spawn_enemy(
    commands: &mut Commands,
    en: &mut Enemies,
    rooms: &CellRooms,
    settings: &ServerSettings,
    instances: &DungeonInstances,
    dungeon_rooms: &mut DungeonRooms,
    alloc: &mut RoomAllocator,
    def_ix: usize,
    spawner: usize,
    feet: Vec3,
    now: f32,
) -> Entity {
    let id = CREATURE_ID_TAG | en.next_id;
    en.next_id += 1;
    let variant = (en.rand() * 255.0) as u8;
    let yaw = en.rand() * std::f32::consts::TAU;
    en.stats.spawned += 1;
    let d = en.data.defs[def_ix].clone();
    let world = en.spawners[spawner].world.clone();
    let spawner_name = en.spawners[spawner].name.clone();
    // Group combat (docs/design/enemies.md): this wake's health + outgoing-damage scale.
    let group_mul = en.spawners[spawner].group_mul;
    let max_hp = d.max_hp * group_mul;
    let body = feet + Vec3::Y * (FLOAT_HEIGHT + 0.05);
    let rot = Quat::from_rotation_y(yaw);
    // Overland bodies keep the Overland's own cell-based room/LOD; a dungeon's bodies share its
    // players' one room and physics layer (`dungeons::DungeonInstances`/`DungeonRooms` — same
    // isolation a travelling player gets in `dungeons::advance`). A dungeon whose instance was
    // never built (nobody's entered it yet) falls back to the Overland's default layer: harmless,
    // since nothing is in that frame to collide with it either.
    let (cell, room, layer) = match &world {
        PlayerWorld::Overland => {
            let cell = settings.world.as_ref().and_then(|w| w.cell_at(feet));
            (cell, rooms.player_rooms(cell), layer_of(OVERLAND_LAYER))
        }
        PlayerWorld::Dungeon(key) => (None, Rooms::single(dungeon_rooms.room(key, alloc)), instances.layer(key).unwrap_or_else(|| layer_of(OVERLAND_LAYER))),
    };
    // HL's ambushers lie in wait (`Lurk`). A buried inferius's capsule is a `Sensor` until it rises
    // (no contact response: players walk through it; its float spring still holds it up, and the
    // movement sweeps already skip sensors). Not `RigidBodyDisabled` / `ColliderDisabled`: toggling
    // those on a body spawned the same tick panicked the solver (`prepare_contact_constraints` index
    // out of bounds, avian3d 0.7, creature gap sim3). `OPENHL_INFERI_SENSOR=0`: a solid capsule.
    let lurk = lurk_for(d.kind);
    let mut ec = commands.spawn_empty();
    if lurk == Some(Lurk::Buried) && env_on("OPENHL_INFERI_SENSOR") {
        ec.insert(Sensor);
    }
    let e = ec
        .insert((
            Name::new(format!("Enemy {}", d.name)),
            PlayerName(d.name.clone()),
            Creature { kind: d.kind.into(), def: d.id.clone(), variant: d.mesh.unwrap_or(variant % d.variants.max(1)), hostile: true, level: d.level, max_hp },
            CreatureState { flags: if lurk.is_some() { CS_LURK } else { 0 }, ..default() },
            Transform::from_translation(body).with_rotation(rot),
            Position(body),
            Rotation(rot),
            NetLoco::default(),
            Character,
            d.gaits,
            d.hit,
            d.faction,
            LastAttacker::default(),
            (crate::combat::creature_combat(id, max_hp, d.shield), crate::combat::ShieldDeflects { limit: d.shield_deflects, count: 0 }),
        ))
        .insert((
            EnemyBrain {
                def: def_ix,
                spawner,
                home: feet,
                phase: Phase::Idle,
                phase_since: now,
                target: None,
                target_seen: 0.0,
                next_think: now + 0.1 * (id % 10) as f32 * 0.1,
                goal: None,
                face: None,
                swing: None,
                next_attack: 0.0,
                pending: None,
                strafe: if id.is_multiple_of(2) { 1.0 } else { -1.0 },
                strafe_until: 0.0,
                protego_until: 0.0,
                shield_down_until: 0.0,
                shield_wanted: false,
                shield_since: 0.0,
                dodge_until: 0.0,
                seen_bolts: vec![],
                fled: false,
                defeated_at: None,
                last_hp: max_hp,
                dmg_mul: en.spawners[spawner].dmg_mul.unwrap_or(group_mul),
                tempo_mul: 1.0,
                enraged: false,
                cell,
                patrol_wait: now + 2.0,
                path: vec![],
                wp: 0,
                search: None,
                blocked_since: None,
                ret: None,
                awareness: 0.0,
                aware_of: None,
                sensed: false,
                ticket: None,
                cast: None,
                cc: false,
                statuses: 0,
                recover_until: 0.0,
                engaged_since: now,
                hurt_at: -100.0,
                hurt_by: 0,
                next_reposition: now + 3.0,
                spot_jitter: 0.0,
                next_taunt: now + 6.0,
                target_flags: 0,
                lost_target: false,
                last_seen: feet,
                guard: enemy_ai::Guard::default(),
                hits: vec![],
                counter: None,
                hop: None,
                hops_left: 0,
                next_hop: now + 4.0,
                buff_until: 0.0,
                lift_barked: false,
                teleport: None,
                lurk,
            },
            world,
            room,
            layer,
            Replicate::to_clients(NetworkTarget::All),
        ))
        .id();
    // rc102: a world boss wears HL's Infamous Foe's name (the existing replicated `PlayerName`) and a server-only tag.
    let foe = en.spawners[spawner].foe.clone();
    if let Some(tag) = &foe {
        commands.entity(e).insert((PlayerName(tag.name.clone()), Name::new(format!("Enemy {} ({})", tag.name, d.name)), crate::worldboss::WorldBoss(tag.clone())));
    }
    // rc160 (`dungeon.champion_from_band`): a champion wears its rank on its name.
    let champion = en.spawners[spawner].champion.then(|| format!("Champion {}", d.name));
    if let Some(n) = &champion {
        commands.entity(e).insert((PlayerName(n.clone()), Name::new(format!("Enemy {n}"))));
    }
    info!(
        "enemy {} (lvl {}, hp {:.0}{}{}{}) spawned at ({:.1}, {:.1}, {:.1}) [{spawner_name}]",
        foe.as_ref().map_or(champion.as_deref().unwrap_or(&d.name), |t| t.name.as_str()),
        d.level,
        max_hp,
        d.mesh.map(|m| format!(", mesh {m}")).unwrap_or_default(),
        match lurk {
            Some(Lurk::Buried) => ", buried",
            Some(Lurk::Hidden) => ", hidden",
            None => "",
        },
        if group_mul > 1.0 { format!(", x{group_mul:.2} group scale") } else { String::new() },
        feet.x,
        feet.y,
        feet.z
    );
    e
}

/// A wild beast turns on a player (2026-10-15 hostile beasts, `beasts.rs`): an enemy body of its
/// kind replaces it where it stands (its own one-body group at its den, which goes back to sleep with the
/// rest when everyone has left), it gives HL's warning (`GRAP_CMBT_Warning`, the `taunt`) and fights.
fn adopt_wild(
    commands: &mut Commands,
    en: &mut Enemies,
    rooms: &CellRooms,
    settings: &ServerSettings,
    instances: &DungeonInstances,
    dungeon_rooms: &mut DungeonRooms,
    alloc: &mut RoomAllocator,
    w: WildProvoke,
    now: f32,
) {
    let Some(&def) = en.data.by_id.get(&w.def) else {
        warn!("enemies: wild {} has no enemy type; it stays a beast", w.def);
        return;
    };
    let sp = en.spawners.len();
    en.spawners.push(Spawner {
        name: format!("wild {} {sp}", w.def),
        level: "beastden".into(),
        world: PlayerWorld::Overland,
        center: w.home,
        half: Vec2::splat(4.0),
        half_y: 0.0,
        yaw: 0.0,
        wake_m: 0.0,
        members: vec![],
        state: SpawnState::Active { since: now, empty_since: None },
        bodies: vec![],
        pending: vec![],
        defeated: 0,
        group_mul: 1.0,
        dmg_mul: None,
        boss: false,
        camp: None,
        foe: None,
        placed: None,
        champion: false,
    });
    // A fresh enemy body in the beast's place (the beast goes): `Creature` is replicated once, so
    // re-inserting it on the den beast never reached clients (no `hostile`, no health bar, no
    // telegraph, no lock-on: creature gap GPU run). HL's warning (`taunt`) opens the fight.
    let e = spawn_enemy(commands, en, rooms, settings, instances, dungeon_rooms, alloc, def, sp, w.feet, now);
    commands.entity(w.body).try_despawn();
    commands.entity(e).try_insert(CreatureState { phase: Phase::Alert, action: ACTION_TAUNT, action_seq: 1, ..default() });
    en.spawners[sp].bodies.push(e);
    en.queued_alerts.push((sp, w.target));
    info!("enemies: a wild {} turns on {:?} at ({:.1}, {:.1}, {:.1})", w.def, w.target, w.feet.x, w.feet.y, w.feet.z);
}

/// Spiderlings hatch (HL `Spider_Attack_Summon`, `BP_EggSackA.SpawnEnemySpiders`): an
/// acromantula's summons (into its own group) and every spider egg sac destroyed since the last
/// pass (into a new group at the sac); each brood goes for its summoner's target or the nearest
/// player.
fn hatch(
    commands: &mut Commands,
    en: &mut Enemies,
    rooms: &CellRooms,
    settings: &ServerSettings,
    spatial: &SpatialQuery,
    players: &Query<(&Position, &ServerPlayer, &PlayerWorld, Entity)>,
    characters: &Query<Entity, With<Character>>,
    instances: &DungeonInstances,
    dungeon_rooms: &mut DungeonRooms,
    alloc: &mut RoomAllocator,
    react: Option<&crate::worldfx::ReactWorld>,
    tick: u32,
    now: f32,
) {
    if !enemy_ai::on(&AI_SUMMONS) {
        en.summons.clear();
        return;
    }
    if let Some(rw) = react {
        // The first pass only marks the time (egg sacs gone for good load as long gone).
        if en.eggsac_tick != 0 {
            for (id, at) in rw.burst_eggsacs(en.eggsac_tick, tick) {
                let target = players.iter().filter(|p| p.1.placed && *p.2 == PlayerWorld::Overland && p.0.0.distance(at) < 25.0).min_by(|a, b| a.0.0.distance(at).total_cmp(&b.0.0.distance(at))).map(|p| p.3);
                info!("enemies: egg sac {id} destroyed at ({:.1}, {:.1}, {:.1}); {} spiderlings hatch", at.x, at.y, at.z, enemy_ai::EGGSAC_SPIDERS.get());
                en.summons.push(Summon { spawner: None, at, world: PlayerWorld::Overland, count: enemy_ai::EGGSAC_SPIDERS.get(), target });
            }
        }
        en.eggsac_tick = tick.max(1);
    }
    if en.summons.is_empty() {
        return;
    }
    let babies: Vec<usize> = ["SpiderVenomousBaby", "SpiderWoodlouseBaby"].iter().filter_map(|id| en.data.by_id.get(*id).copied()).collect();
    if babies.is_empty() {
        warn!("enemies: no spiderling enemy type loaded; {} summons dropped", en.summons.len());
        en.summons.clear();
        return;
    }
    let base_filter = SpatialQueryFilter::from_excluded_entities(characters.iter().collect::<Vec<_>>());
    let mut alive = en.spawners.iter().map(|s| s.bodies.len()).sum::<usize>();
    for sm in std::mem::take(&mut en.summons) {
        let sp = match sm.spawner {
            Some(sp) if sp < en.spawners.len() => sp,
            _ => {
                let sp = en.spawners.len();
                en.spawners.push(Spawner {
                    name: format!("spider brood {sp}"),
                    level: "eggsac".into(),
                    world: sm.world.clone(),
                    center: sm.at,
                    half: Vec2::splat(3.0),
                    half_y: 0.0,
                    yaw: 0.0,
                    wake_m: 0.0,
                    members: vec![],
                    state: SpawnState::Active { since: now, empty_since: None },
                    bodies: vec![],
                    pending: vec![],
                    defeated: 0,
                    group_mul: 1.0,
                    dmg_mul: None,
                    boss: false,
                    camp: None,
                    foe: None,
                    placed: None,
                    champion: false,
                });
                sp
            }
        };
        let filter = base_filter.clone().with_mask(world_mask(&sm.world, instances));
        let mut n = 0;
        for k in 0..sm.count {
            if alive >= en.max_enemies {
                break;
            }
            let a = k as f32 / sm.count.max(1) as f32 * std::f32::consts::TAU + en.rand();
            let p = sm.at + Vec3::new(a.cos(), 0.0, a.sin()) * (1.5 + 2.0 * en.rand());
            let Some(feet) = nav::snap_to_ground(spatial, &filter, p, 4.0) else { continue };
            let def = babies[(en.rand() * babies.len() as f32) as usize % babies.len()];
            let e = spawn_enemy(commands, en, rooms, settings, instances, dungeon_rooms, alloc, def, sp, feet, now);
            // HL `ABL_Spider_Spawn_Baby` (`BirthSpawn`): clients play the hatch on first sight.
            commands.entity(e).insert(CreatureState { action: ACTION_SPAWN, action_seq: 1, ..default() });
            en.spawners[sp].bodies.push(e);
            en.stats.hatched += 1;
            alive += 1;
            n += 1;
        }
        if n > 0
            && let Some(t) = sm.target
        {
            en.queued_alerts.push((sp, t));
        }
    }
}

/// rc156: the streamed (Overland) collision for a volume in `world`: none for a dungeon's, whose floor is its instance's,
/// built whole (`dungeons::overland_eye`; before, a dungeon volume read the Overland regions around its local centre).
fn streamed<'a>(wc: Option<&'a shared::worldcol::WorldCollision>, world: &PlayerWorld) -> Option<&'a shared::worldcol::WorldCollision> {
    wc.filter(|_| crate::dungeons::overland_eye(Some(world)))
}

/// rc102: a world boss's lair with a player at it stays asleep while the streamed ground there (`ground`: whether
/// it is in; `None`: no streamed world) is still on its way, up to [`GROUND_WAIT_S`] held so far.
/// rc161: spawner `i` (dormant, in a dungeon) waits for its wave: other awake volumes of its world within `cluster_m`
/// of its centre hold at least `cap` bodies (`standing`) or members still to place. A boss / world-boss volume never
/// waits; `cap` 0 = off.
fn wave_holds(spawners: &[Spawner], i: usize, cap: u32, cluster_m: f32, standing: impl Fn(Entity) -> bool) -> bool {
    let me = &spawners[i];
    if cap == 0 || me.boss || me.foe.is_some() {
        return false;
    }
    let awake: usize = spawners
        .iter()
        .enumerate()
        .filter(|(j, s)| *j != i && s.world == me.world && matches!(s.state, SpawnState::Active { .. }) && s.center.distance(me.center) <= cluster_m)
        .map(|(_, s)| s.bodies.iter().filter(|b| standing(**b)).count() + s.pending.len())
        .sum();
    awake >= cap as usize
}

fn lair_waits(held_s: f32, ground: Option<bool>) -> bool {
    held_s < GROUND_WAIT_S.get() && ground == Some(false)
}

/// A woken volume gives up on members it still could not place on the ground after this long when the ground there
/// is in (a bad spot) or nothing streams (s).
const NO_SPOT_S: f32 = 20.0;

/// rc104: whether a woken volume gives up on its unplaced members `waited_s` after it woke. While the streamed ground
/// at it is still on its way (`ground` false) they wait up to [`GROUND_WAIT_S`] (it used to be 20 s; a cold load
/// took 19.7 s); otherwise [`NO_SPOT_S`] as before. Never placed in the air: given up means not spawned, and a volume
/// nobody is near any more goes back to sleep (its next wake re-scales and retries).
fn ground_wait_over(waited_s: f32, ground: Option<bool>) -> bool {
    waited_s > if ground == Some(false) { GROUND_WAIT_S.get() } else { NO_SPOT_S }
}

/// rc118: a dungeon volume's outgoing-damage scale (`None` = its `group_mul`, as before) after its band's
/// `dungeon.band_enemy_damage` share `k`: group and boss scaling first, then the band.
fn band_damage(dmg_mul: Option<f32>, group_mul: f32, k: f32) -> Option<f32> {
    if k == 1.0 { dmg_mul } else { Some(dmg_mul.unwrap_or(group_mul) * k) }
}

/// rc160: a dungeon volume's (health scale, outgoing-damage scale) after its band's `dungeon.band_enemy_health` share
/// `k` and, for a champion, its (health, damage) factors: the health scale grows, the damage keeps what it was (group,
/// boss and band damage), times the champion's. At 1.0 and no champion nothing changes.
fn band_health(group_mul: f32, dmg_mul: Option<f32>, k: f32, champion: Option<(f32, f32)>) -> (f32, Option<f32>) {
    let (hp_k, dmg_k) = champion.unwrap_or((1.0, 1.0));
    if k * hp_k == 1.0 && dmg_k == 1.0 {
        return (group_mul, dmg_mul);
    }
    (group_mul * k * hp_k, Some(dmg_mul.unwrap_or(group_mul) * dmg_k))
}

/// rc160 (`dungeon.champion_from_band`): a dungeon's final volume, the one farthest from where its players arrive, of
/// its volumes (index, centre, holds a boss). None when it has none, or a boss volume (HL's own final fight).
fn final_volume(vols: &[(usize, Vec3, bool)], arrival: Vec3) -> Option<usize> {
    if vols.iter().any(|v| v.2) {
        return None;
    }
    vols.iter().max_by(|a, b| a.1.distance_squared(arrival).total_cmp(&b.1.distance_squared(arrival))).map(|v| v.0)
}

/// rc160: a champion's enemy type: the member of `members` with the most HL health (the first of equals).
fn toughest(members: &[(usize, u32, u32)], hp: impl Fn(usize) -> f32) -> Option<usize> {
    members.iter().map(|m| m.0).fold(None, |best: Option<usize>, d| match best {
        Some(b) if hp(b) >= hp(d) => Some(b),
        _ => Some(d),
    })
}

/// rc160: a champion's drops: its HL drops `n` times over.
fn champion_drops(drops: &[String], n: u32) -> Vec<String> {
    (0..n).flat_map(|_| drops.iter().cloned()).collect()
}

/// rc160 (`dungeon.champion_from_band`): the first time a player is in a dungeon of a champion band, one champion
/// spawner joins its final volume ([`final_volume`]): the same box and wake range, one body of its toughest type,
/// scaled when it wakes (`dungeon.champion_health` / `_damage`), on the dungeon's trash respawn timer.
fn place_champions<'a>(en: &mut Enemies, worlds: impl Iterator<Item = &'a PlayerWorld>, instances: &DungeonInstances) {
    if crate::dungeon_loot::CHAMPION_FROM_BAND.get() == 0 {
        return;
    }
    let mut keys: Vec<String> = vec![];
    for w in worlds {
        if let PlayerWorld::Dungeon(k) = w
            && !en.champions_done.contains(k)
            && !keys.contains(k)
        {
            keys.push(k.clone());
        }
    }
    if keys.is_empty() {
        return;
    }
    let loot = crate::dungeon_loot::LootConfig::load_or_default();
    for key in keys {
        en.champions_done.insert(key.clone());
        let band = loot.band_of(&key);
        if !crate::dungeon_loot::has_champion(band) {
            continue;
        }
        let vols: Vec<(usize, Vec3, bool)> =
            en.spawners.iter().enumerate().filter(|(_, s)| matches!(&s.world, PlayerWorld::Dungeon(k) if *k == key) && s.foe.is_none() && !s.members.is_empty()).map(|(i, s)| (i, s.center, s.boss)).collect();
        let arrival = instances.arrival_of(&key);
        let Some(v) = final_volume(&vols, arrival) else {
            info!("enemies: {key} (T{band}): no champion ({})", if vols.is_empty() { "no spawn volumes" } else { "it has a boss" });
            continue;
        };
        let defs = &en.data.defs;
        let Some(def) = toughest(&en.spawners[v].members, |d| defs[d].max_hp) else { continue };
        let s = &en.spawners[v];
        let champ = Spawner {
            name: format!("champion {}", s.name),
            level: s.level.clone(),
            world: s.world.clone(),
            center: s.center,
            half: s.half,
            half_y: s.half_y,
            yaw: s.yaw,
            wake_m: s.wake_m,
            members: vec![(def, 1, 1)],
            state: SpawnState::Dormant,
            bodies: vec![],
            pending: vec![],
            defeated: 0,
            group_mul: 1.0,
            dmg_mul: None,
            boss: false,
            camp: None,
            foe: None,
            placed: s.placed.clone().map(|c| Camp { used: vec![], ..c }),
            champion: true,
        };
        info!(
            "enemies: {key} (T{band}): champion {} in volume {v} {} at ({:.1}, {:.1}, {:.1}), {:.0} m from the arrival",
            en.data.defs[def].name,
            s.name,
            s.center.x,
            s.center.y,
            s.center.z,
            s.center.distance(arrival)
        );
        en.spawners.push(champ);
    }
}

/// Wake volumes near players, place their groups, put empty ones back to sleep, respawn
/// cleared ones on their timer.
pub(crate) fn spawners(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    settings: Res<ServerSettings>,
    rooms: Res<CellRooms>,
    mut en: ResMut<Enemies>,
    spatial: SpatialQuery,
    players: Query<(&Position, &ServerPlayer, &PlayerWorld, Entity)>,
    characters: Query<Entity, With<Character>>,
    brains: Query<&EnemyBrain>,
    instances: Res<DungeonInstances>,
    mut dungeon_rooms: ResMut<DungeonRooms>,
    mut alloc: ResMut<RoomAllocator>,
    // Spider egg sacs (`worldfx`), the server tick, and wild beasts turning on players (`beasts`).
    (react, timeline, wild): (Option<Res<crate::worldfx::ReactWorld>>, Res<LocalTimeline>, Option<ResMut<WildAggro>>),
    mut clears: ResMut<CampClears>,
    // rc102: world boss lairs held for their ground (spawner → since), and the streamed collision.
    (mut lair_held, wc): (Local<HashMap<usize, f32>>, Option<Res<shared::worldcol::WorldCollision>>),
) {
    let now = time.elapsed_secs();
    if let Some(mut wild) = wild
        && !wild.0.is_empty()
    {
        for w in std::mem::take(&mut wild.0) {
            adopt_wild(&mut commands, &mut en, &rooms, &settings, &instances, &mut dungeon_rooms, &mut alloc, w, now);
        }
    }
    hatch(&mut commands, &mut en, &rooms, &settings, &spatial, &players, &characters, &instances, &mut dungeon_rooms, &mut alloc, react.as_deref(), timeline.tick().0, now);
    if now < *next {
        return;
    }
    *next = now + 0.5;
    event_patrols(&mut en);
    world_bosses(&mut en);
    // Each eye tagged with its own world: a dungeon's local frame shares raw coordinates with the
    // Overland's own origin and every other dungeon (docs/design/dungeons.md §3), so "nearest
    // player" must never cross worlds.
    let eyes: Vec<(Vec3, &PlayerWorld)> = players.iter().filter(|(_, sp, _, _)| sp.placed).map(|(p, _, w, _)| (p.0, w)).collect();
    place_champions(&mut en, eyes.iter().map(|e| e.1), &instances);
    let filter = SpatialQueryFilter::from_excluded_entities(characters.iter().collect::<Vec<_>>());
    let mut alive = en.spawners.iter().map(|s| s.bodies.len()).sum::<usize>();
    let overland_respawn = RESPAWN_S.get();
    let (dungeon_trash, dungeon_boss) = dungeon_respawn();
    // rc118: each dungeon world's danger band (`dungeon.band_enemy_damage`, rc160 `_health`), looked up once a pass.
    let mut band_of: HashMap<String, u8> = HashMap::new();
    let max = en.max_enemies;
    // rc161: bodies spawned earlier in this pass (their brains arrive with the deferred commands) still stand.
    let mut fresh: Vec<Entity> = vec![];
    for i in 0..en.spawners.len() {
        // rc161: a dungeon volume clustered with awake ones waits for its wave (`enemy.dungeon_wake_cap`).
        let wave_held = matches!(en.spawners[i].state, SpawnState::Dormant)
            && matches!(en.spawners[i].world, PlayerWorld::Dungeon(_))
            && wave_holds(&en.spawners, i, DUNGEON_WAKE_CAP.get(), DUNGEON_WAKE_CLUSTER_M.get(), |b| brains.get(b).is_ok() || fresh.contains(&b));
        // Bodies that are gone (defeated and removed).
        let s = &mut en.spawners[i];
        s.bodies.retain(|b| brains.get(*b).is_ok());
        // Open-world dungeons: shared-world timers, and ground probes that only see this
        // world's colliders (a dungeon's frame overlaps the castle's).
        let respawn = match (&s.world, s.boss) {
            // rc102: a world boss's lair never refills itself; `crate::worldboss` places the next one.
            _ if s.foe.is_some() => f32::INFINITY,
            (PlayerWorld::Overland, _) if s.camp.is_some() => CAMP_RESPAWN_S.get(),
            (PlayerWorld::Overland, _) => overland_respawn,
            (_, false) => dungeon_trash,
            (_, true) => dungeon_boss,
        };
        let world_filter = filter.clone().with_mask(world_mask(&s.world, &instances));
        let nearest = eyes.iter().filter(|(_, w)| **w == s.world).map(|(e, _)| e.distance(s.center)).fold(f32::INFINITY, f32::min);
        if !(s.foe.is_some() && s.state == SpawnState::Dormant && nearest < s.wake_m) {
            lair_held.remove(&i);
        }
        match s.state.clone() {
            SpawnState::Cleared { until } if now >= until => {
                info!("spawner {} ({}): respawn timer done", s.name, s.level);
                s.state = SpawnState::Dormant;
            }
            // rc102: a world boss's lair wakes once the ground under it is in (collision streams in after a start
            // or a long trip; the first wake used to give up after 20 s and the boss only came on the next one).
            SpawnState::Dormant
                if nearest < s.wake_m
                    && s.foe.is_some()
                    && lair_waits(now - *lair_held.entry(i).or_insert(now), streamed(wc.as_deref(), &s.world).map(|wc| wc.ground_ready(s.center))) =>
            {
                if lair_held[&i] == now {
                    info!("spawner {} ({}): waiting for the ground at the lair ({})", s.name, s.level, streamed(wc.as_deref(), &s.world).map(|wc| wc.ground_pending(s.center).join(", ")).unwrap_or_default());
                }
            }
            SpawnState::Dormant if nearest < s.wake_m && alive < max && !wave_held => {
                if let Some(t0) = lair_held.remove(&i)
                    && now > t0
                {
                    let ready = streamed(wc.as_deref(), &s.world).is_none_or(|wc| wc.ground_ready(s.center));
                    info!("spawner {} ({}): {} after {:.1} s", s.name, s.level, if ready { "the ground at the lair is in" } else { "woken without the ground at the lair" }, now - t0);
                }
                let mut list = vec![];
                let members = s.members.clone();
                let (name, level) = (s.name.clone(), s.level.clone());
                // Owned copies (not `s` itself) so this doesn't extend `s`'s borrow across the
                // `en.rand()` calls just below (NLL would otherwise see them as overlapping).
                let (world, center, wake_m) = (s.world.clone(), s.center, s.wake_m);
                // rc102: a world boss is one body, never surged.
                let foe = s.foe.is_some();
                for (d, min, max) in members {
                    let n = min + ((en.rand() * (max - min + 1) as f32) as u32).min(max - min);
                    // OpenHL patch (economy Stage G, `crate::worldloop`): a market event's family wakes
                    // with more members in the Overland (Troll Season, Goblin Unrest); `OPENHL_EVENT_SPAWNS=0`: none.
                    let n = if world == PlayerWorld::Overland && !foe {
                        let r = en.rand();
                        crate::worldloop::surge_count(&en.data.defs[d].id, n, r)
                    } else {
                        n
                    };
                    list.extend(std::iter::repeat_n(d, n as usize));
                }
                let nearby_players = eyes.iter().filter(|(_, w)| **w == world).filter(|(e, _)| e.distance(center) < wake_m + GROUP_SCALE_EXTRA_M.get()).count() as u32;
                let mut group_mul = 1.0 + GROUP_SCALE_PER_PLAYER.get() * nearby_players.saturating_sub(1).min(GROUP_SCALE_MAX_EXTRA.get()) as f32;
                let mut dmg_mul = None;
                // A dungeon boss is a shared encounter: everyone of its world nearby is in it.
                if en.spawners[i].boss && matches!(world, PlayerWorld::Dungeon(_)) {
                    let party = eyes.iter().filter(|(_, w)| **w == world).filter(|(e, _)| e.distance(center) < BOSS_PARTY_M.get()).count() as u32;
                    let (hp, dmg) = boss_scale(party);
                    group_mul = hp;
                    dmg_mul = Some(dmg);
                    info!("spawner {name} ({level}): boss encounter for {party} participant(s): hp x{hp:.2}, damage x{dmg:.2}");
                }
                // rc102: a world boss scales for everyone of its world near its lair when it wakes.
                if en.spawners[i].foe.is_some() {
                    let party = eyes.iter().filter(|(_, w)| **w == world).filter(|(e, _)| e.distance(center) < crate::worldboss::PARTY_M.get()).count() as u32;
                    let body_hp = en.spawners[i].members.first().map_or(100.0, |m| en.data.defs[m.0].max_hp);
                    let (hp, dmg) = crate::worldboss::scale(party, body_hp);
                    group_mul = hp;
                    dmg_mul = Some(dmg);
                    if let Some(tag) = en.spawners[i].foe.as_mut() {
                        tag.party = party.clamp(1, crate::worldboss::PARTY_MAX.get().max(1));
                    }
                    info!("spawner {name} ({level}): world boss for {party} participant(s): hp x{hp:.2}, damage x{dmg:.2}");
                }
                // rc118: a dungeon's danger band tunes its enemies' damage (`dungeon.band_enemy_damage`).
                if let PlayerWorld::Dungeon(key) = &world {
                    let band = *band_of.entry(key.clone()).or_insert_with(|| crate::dungeon_loot::LootConfig::load_or_default().band_of(key));
                    dmg_mul = band_damage(dmg_mul, group_mul, crate::dungeon_loot::band_enemy_damage(band));
                    // rc160: the band's health share (`dungeon.band_enemy_health`) and a champion's factors.
                    let champion = en.spawners[i].champion.then(|| (crate::dungeon_loot::CHAMPION_HEALTH.get(), crate::dungeon_loot::CHAMPION_DAMAGE.get()));
                    (group_mul, dmg_mul) = band_health(group_mul, dmg_mul, crate::dungeon_loot::band_enemy_health(band), champion);
                }
                let s = &mut en.spawners[i];
                s.pending = list;
                s.defeated = 0;
                for c in s.camp.iter_mut().chain(s.placed.iter_mut()) {
                    c.used.clear();
                }
                s.group_mul = group_mul;
                s.dmg_mul = dmg_mul;
                s.state = SpawnState::Active { since: now, empty_since: None };
                en.stats.wakes += 1;
                info!(
                    "spawner {name} ({level}): woken by a player {nearest:.0} m away ({nearby_players} nearby, x{group_mul:.2} scale{}); {} to spawn",
                    dmg_mul.map(|d| format!(", damage x{d:.2}")).unwrap_or_default(),
                    en.spawners[i].pending.len()
                );
            }
            SpawnState::Active { since, empty_since } => {
                // Place pending members once the ground under them is loaded.
                let pending = std::mem::take(&mut en.spawners[i].pending);
                let mut left = vec![];
                for d in pending {
                    if alive >= max {
                        left.push(d);
                        continue;
                    }
                    let (u, v) = (en.rand(), en.rand());
                    // A camp member stands at HL's placed spawn point for its group (a little
                    // scatter so two of one group never share a spot), else anywhere in the volume.
                    let placed = en.spawners[i].camp.as_mut().and_then(|c| c.next_point(d));
                    let p = match placed {
                        Some(pt) => pt + Vec3::new(u - 0.5, 0.0, v - 0.5) * 1.2,
                        None => spot_in(&en.spawners[i], u, v),
                    };
                    let down = |from: Vec3, max: f32| spatial.cast_ray(from, Dir3::NEG_Y, max, true, &world_filter).map(|h| (h.distance, h.normal.y.abs()));
                    match member_spot(down, &mut en.spawners[i], d, p, Vec3::new(u - 0.5, 0.0, v - 0.5) * 1.2) {
                        Some(feet) => {
                            let e = spawn_enemy(&mut commands, &mut en, &rooms, &settings, &instances, &mut dungeon_rooms, &mut alloc, d, i, feet, now);
                            en.spawners[i].bodies.push(e);
                            fresh.push(e);
                            alive += 1;
                        }
                        None => left.push(d),
                    }
                }
                let Enemies { spawners, fighting: fight_set, .. } = &mut *en;
                let s = &mut spawners[i];
                if !left.is_empty() && ground_wait_over(now - since, streamed(wc.as_deref(), &s.world).map(|wc| wc.ground_ready(s.center))) {
                    warn!("spawner {} ({}): no ground in the volume after {:.0} s; {} not spawned", s.name, s.level, now - since, left.len());
                    left.clear();
                }
                s.pending = left;
                let fighting = s.bodies.iter().any(|b| brains.get(*b).is_ok_and(|br| matches!(br.phase, Phase::Alert | Phase::Engage | Phase::Flee)));
                if fighting {
                    fight_set.insert(i);
                } else {
                    fight_set.remove(&i);
                }
                if s.bodies.is_empty() && s.pending.is_empty() {
                    if s.defeated > 0 {
                        s.state = SpawnState::Cleared { until: now + respawn };
                        info!("spawner {} ({}): cleared ({} defeated); respawns in {respawn:.0} s", s.name, s.level, s.defeated);
                        if let PlayerWorld::Dungeon(k) = &s.world {
                            let k = k.clone();
                            en.volume_clears.push((k, i));
                            if en.volume_clears.len() > 64 {
                                en.volume_clears.drain(..32);
                            }
                        }
                        let s = &mut en.spawners[i];
                        if s.camp.is_some() {
                            clears.0.push(CampCleared { camp: s.name.clone(), center: s.center, radius: s.wake_m + GROUP_SCALE_EXTRA_M.get(), world: s.world.clone(), defeated: s.defeated });
                            if clears.0.len() > 64 {
                                clears.0.drain(..32);
                            }
                        }
                    } else {
                        s.state = SpawnState::Dormant;
                    }
                } else if nearest > s.wake_m + SLEEP_EXTRA_M.get() && !fighting {
                    let t0 = empty_since.unwrap_or(now);
                    if now - t0 >= SLEEP_SECS.get() {
                        let gone: Vec<Entity> = std::mem::take(&mut s.bodies);
                        for b in &gone {
                            commands.entity(*b).despawn();
                        }
                        en.stats.despawned += gone.len() as u32;
                        let s = &mut en.spawners[i];
                        info!("spawner {} ({}): nobody near for {:.0} s; back to sleep", s.name, s.level, SLEEP_SECS.get());
                        s.pending.clear();
                        s.state = SpawnState::Dormant;
                        en.stats.sleeps += 1;
                    } else {
                        s.state = SpawnState::Active { since, empty_since: Some(t0) };
                    }
                } else if empty_since.is_some() {
                    s.state = SpawnState::Active { since, empty_since: None };
                }
            }
            _ => {}
        }
    }
}

/// OpenHL patch (economy Stage G, `crate::worldloop`): places the market events' patrol groups as
/// ordinary Overland volumes (dormant until a player comes near, the usual respawn), off HL's camps
/// of the anchor family (goblins) or its volumes (trolls), and retires them when the event ends
/// (members cleared; a group still in a fight finishes it, then never wakes again).
fn event_patrols(en: &mut Enemies) {
    let orders = crate::worldloop::patrol_orders();
    let key = format!("{orders:?}|{}|{}", crate::worldloop::PATROL_GROUPS.get(), crate::worldloop::PATROL_OFFSET_M.get());
    // Retired groups whose fight is over stop for good.
    let mut still = vec![];
    for i in std::mem::take(&mut en.event_retired) {
        let s = &mut en.spawners[i];
        if s.bodies.is_empty() && s.pending.is_empty() {
            s.state = SpawnState::Cleared { until: f32::INFINITY };
        } else {
            still.push(i);
        }
    }
    en.event_retired = still;
    if key == en.event_key {
        return;
    }
    en.event_key = key;
    let mine: std::collections::HashSet<usize> = en.event_groups.iter().map(|g| g.1).collect();
    let anchors: Vec<(String, Vec3, Vec<&'static str>)> = en
        .spawners
        .iter()
        .enumerate()
        .filter(|(i, s)| s.world == PlayerWorld::Overland && !mine.contains(i) && !s.members.is_empty() && s.foe.is_none())
        .map(|(_, s)| {
            let mut fams: Vec<&'static str> = s.members.iter().filter_map(|(d, ..)| crate::worldloop::enemy_family(&en.data.defs[*d].id)).filter(|f| *f != "goblin" || s.camp.is_some()).collect();
            fams.dedup();
            (s.name.clone(), s.center, fams)
        })
        .filter(|a| !a.2.is_empty())
        .collect();
    let plan = crate::worldloop::plan_patrols(&anchors, &orders, crate::worldloop::PATROL_GROUPS.get(), crate::worldloop::PATROL_OFFSET_M.get());
    // Retire the groups no longer wanted.
    let (keep, retire): (Vec<(String, usize)>, Vec<(String, usize)>) = std::mem::take(&mut en.event_groups).into_iter().partition(|(tag, _)| plan.iter().any(|p| p.tag == *tag));
    for (tag, i) in retire {
        let s = &mut en.spawners[i];
        s.members.clear();
        s.pending.clear();
        if s.bodies.is_empty() {
            s.state = SpawnState::Cleared { until: f32::INFINITY };
        } else {
            en.event_retired.push(i);
        }
        info!("enemies: event patrol {tag} retired");
    }
    en.event_groups = keep;
    // Place the new ones.
    for p in plan {
        if en.event_groups.iter().any(|g| g.0 == p.tag) {
            continue;
        }
        let members: Vec<(usize, u32, u32)> = p.members.iter().filter_map(|(id, n)| en.data.by_id.get(id.as_str()).map(|d| (*d, *n, *n))).collect();
        if members.is_empty() {
            continue;
        }
        let i = en.spawners.len();
        en.spawners.push(Spawner {
            name: format!("event patrol {}", p.tag),
            level: "worldloop".into(),
            world: PlayerWorld::Overland,
            center: p.center,
            half: Vec2::splat(12.0),
            half_y: 0.0,
            yaw: 0.0,
            wake_m: 60.0,
            members,
            state: SpawnState::Dormant,
            bodies: vec![],
            pending: vec![],
            defeated: 0,
            group_mul: 1.0,
            dmg_mul: None,
            boss: false,
            camp: None,
            foe: None,
            placed: None,
            champion: false,
        });
        info!("enemies: event patrol {} placed at ({:.0}, {:.0}, {:.0})", p.tag, p.center.x, p.center.y, p.center.z);
        en.event_groups.push((p.tag, i));
    }
}

/// rc102 (`crate::worldboss`): places the world bosses' lairs the scheduler orders (one body each, dormant until a
/// player comes near) and retires the ones it no longer wants (a fight in progress finishes first). A retired lair's
/// spawner is reused for the next one, so the list never grows past the slots.
fn world_bosses(en: &mut Enemies) {
    let orders = crate::worldboss::orders();
    let (keep, retire): (Vec<(String, usize)>, Vec<(String, usize)>) = std::mem::take(&mut en.boss_groups).into_iter().partition(|(k, _)| orders.iter().any(|o| o.key == *k));
    for (key, i) in retire {
        let s = &mut en.spawners[i];
        s.members.clear();
        s.pending.clear();
        if s.bodies.is_empty() {
            s.state = SpawnState::Cleared { until: f32::INFINITY };
        } else {
            en.event_retired.push(i);
        }
        info!("enemies: world boss lair {key} retired");
    }
    en.boss_groups = keep;
    for o in orders {
        if en.boss_groups.iter().any(|g| g.0 == o.key) {
            continue;
        }
        let Some(&d) = en.data.by_id.get(o.class.as_str()) else {
            warn!("enemies: world boss {} ({}): no body for {}", o.tag.name, o.key, o.class);
            continue;
        };
        let spawner = Spawner {
            name: format!("world boss {}", o.key),
            level: "worldboss".into(),
            world: PlayerWorld::Overland,
            center: o.center,
            half: Vec2::splat(2.0),
            half_y: 0.0,
            yaw: 0.0,
            wake_m: crate::worldboss::WAKE_M.get(),
            members: vec![(d, 1, 1)],
            state: SpawnState::Dormant,
            bodies: vec![],
            pending: vec![],
            defeated: 0,
            group_mul: 1.0,
            dmg_mul: None,
            boss: false,
            camp: None,
            foe: Some(o.tag.clone()),
            placed: None,
            champion: false,
        };
        let held: std::collections::HashSet<usize> = en.boss_groups.iter().map(|g| g.1).chain(en.event_retired.iter().copied()).collect();
        let free = (0..en.spawners.len()).find(|i| !held.contains(i) && en.spawners[*i].foe.is_some() && en.spawners[*i].members.is_empty() && en.spawners[*i].bodies.is_empty() && en.spawners[*i].pending.is_empty());
        let i = match free {
            Some(i) => {
                en.spawners[i] = spawner;
                i
            }
            None => {
                en.spawners.push(spawner);
                en.spawners.len() - 1
            }
        };
        info!("enemies: world boss {} ({}) waits at ({:.0}, {:.0}, {:.0}) as {}", o.tag.name, o.key, o.center.x, o.center.y, o.center.z, o.class);
        en.boss_groups.push((o.key, i));
    }
}

/// Is `b` visible from `a` (eye to chest; characters don't block)?
fn sees(spatial: &SpatialQuery, filter: &SpatialQueryFilter, a: Vec3, b: Vec3) -> bool {
    let (from, to) = (a + Vec3::Y * 0.6, b + Vec3::Y * 0.35);
    let d = to - from;
    let Ok(dir) = Dir3::new(d) else { return true };
    spatial.cast_ray(from, dir, d.length(), true, filter).is_none()
}

fn hostile(a: Faction, b: Faction) -> bool {
    a != b && !matches!((a, b), (Faction::DarkWizards, Faction::Goblins) | (Faction::Goblins, Faction::DarkWizards))
}

/// A potential target: entity, body position, velocity, faction (None = player), id, world (see
/// [`Spawner::world`] — a new-target *search* must stay inside one world; looking an already-
/// acquired target back up by its unique entity/id does not), crowd-control flags (`TF_*`), and the
/// player an imperiused creature now fights for.
type Candidate = (Entity, Vec3, Vec3, Option<Faction>, u64, PlayerWorld, u8, Option<u64>);

/// May a body of `faction` (fighting for `master` while imperiused) pick `c` as a target?
fn may_target(faction: Faction, master: Option<u64>, c: &Candidate) -> bool {
    match master {
        // Imperius (the spell agent's status): only creatures, never the master or its other thralls.
        Some(m) => c.3.is_some() && c.4 != m && c.7 != Some(m),
        // An imperiused creature is everyone's enemy; players always; creatures by faction.
        None => c.7.is_some() || c.3.is_none_or(|f| hostile(faction, f)),
    }
}

/// HL's casting: lead the target, then the enemy's accuracy as an aim error.
fn aim_cast(en: &mut Enemies, spell: Spell, from: Vec3, tp: Vec3, tv: Vec3, err_deg: f32) -> Vec3 {
    let speed = match spell.def().delivery {
        Delivery::Projectile { speed, .. } => speed,
        Delivery::Cone { .. } | Delivery::SelfBuff => f32::INFINITY,
    };
    let origin = shared::combat::cast_origin(from, tp - from);
    let chest = tp + Vec3::Y * 0.35;
    let lead = tv.with_y(0.0) * (chest.distance(origin) / speed).min(0.8);
    let dir = (chest + lead - origin).normalize_or_zero();
    let err = err_deg.to_radians();
    let (ex, ey) = ((en.rand() - 0.5) * 2.0 * err, (en.rand() - 0.5) * 2.0 * err * 0.5);
    Quat::from_rotation_y(ex) * (Quat::from_axis_angle(dir.cross(Vec3::Y).normalize_or(Vec3::X), ey) * dir)
}

/// 10 Hz per enemy (staggered): perception, phase changes and attack decisions.
fn think(
    mut commands: Commands,
    time: Res<Time<Real>>,
    timeline: Res<LocalTimeline>,
    mut en: ResMut<Enemies>,
    mut casts: ResMut<ServerCasts>,
    mut loot: ResMut<LootDrops>,
    mut xp: ResMut<CombatXpEvents>,
    spatial: SpatialQuery,
    characters: Query<Entity, With<Character>>,
    players: Query<(Entity, &Position, &LinearVelocity, &ServerPlayer, &PlayerId, &CombatState, &PlayerWorld), Without<EnemyBrain>>,
    mut bodies: Query<(Entity, &Position, &LinearVelocity, &PlayerName, &PlayerId, &Faction, &mut EnemyBrain, &mut CreatureState, &mut Vitals, &mut CombatState, &LastAttacker, &PlayerWorld, &Rotation, &mut Cooldowns)>,
    projectiles: Query<&Projectile>,
    instances: Res<DungeonInstances>,
    (mut board, mut barks, mut kos): (ResMut<TicketBoard>, ResMut<BarkQueue>, MessageReader<KnockedOut>),
    // HL counters: coloured-shield bounces (`combat::ShieldDeflects`), and Ancient Magic bolts already remarked on.
    (deflects, mut am_seen, mut falls): (Query<&ShieldDeflects>, Local<Vec<(u64, u32)>>, Local<HashMap<Entity, (f32, Option<f32>)>>),
) {
    let t0 = std::time::Instant::now();
    let now = time.elapsed_secs();
    let tick = timeline.tick().0;
    let (tickets_on, perception_on, windup_on, status_on, flank_on) = (enemy_ai::on(&AI_TICKETS), enemy_ai::on(&AI_PERCEPTION), enemy_ai::on(&AI_CAST_WINDUP), enemy_ai::on(&AI_STATUS), enemy_ai::on(&AI_FLANK));
    let (counters_on, apparate_on, buffs_on, summons_on) = (enemy_ai::on(&AI_COUNTERS), enemy_ai::on(&AI_APPARATE), enemy_ai::on(&AI_BUFFS), enemy_ai::on(&AI_SUMMONS));
    let filter = SpatialQueryFilter::from_excluded_entities(characters.iter().collect::<Vec<_>>());
    // Everyone who can be fought.
    let mut cands: Vec<Candidate> = players
        .iter()
        // Invisibility potion / Disillusionment (docs/design/potions-gathering.md): HL's
        // enemies "immediately lose sight" of a stealthed player and can't pick them up again.
        .filter(|(_, _, _, sp, _, st, _)| sp.placed && !st.knocked_out(tick) && !st.stealthed(tick))
        .map(|(e, p, v, _, id, st, w)| (e, p.0, v.0, None, id.0, w.clone(), target_flags(st, tick), None))
        .collect();
    cands.extend(bodies.iter().filter(|b| !b.9.knocked_out(tick)).map(|b| (b.0, b.1.0, b.2.0, Some(*b.5), b.4.0, b.11.clone(), target_flags(b.9, tick), enemy_ai::imperio_master(b.9, tick))));
    // Who is fighting whom (positions), for keeping apart from teammates.
    let fighters: Vec<(Entity, Vec3, Option<Entity>, usize)> = bodies.iter().filter(|b| b.6.phase == Phase::Engage).map(|b| (b.0, b.1.0, b.6.target, b.6.spawner)).collect();
    // Players knocked out by an enemy: its gloat (HL `VO_enemy_kills_avatar`).
    for ko in kos.read() {
        if let Some(k) = ko.killer
            && bodies.contains(k)
            && players.contains(ko.victim)
        {
            barks.push(k, Bark::KilledPlayer);
        }
    }
    // A player's Ancient Magic in flight: the nearest fighting enemy remarks on it (HL
    // `VO_Enemy_Witness_Avatar_AMSpell`).
    for p in projectiles.iter().filter(|p| shared::combat::category(p.spell) == shared::combat::SpellCategory::Ancient && !shared::enemy::is_creature_id(p.caster)) {
        let key = (p.caster, p.cast_id);
        if am_seen.contains(&key) {
            continue;
        }
        am_seen.push(key);
        let at = p.pos_at(tick as f32);
        if let Some(f) = fighters.iter().filter(|f| f.1.distance(at) < 25.0).min_by(|a, b| a.1.distance(at).total_cmp(&b.1.distance(at))) {
            barks.push(f.0, Bark::WitnessAncient);
        }
    }
    if falls.len() > 512 {
        let live: std::collections::HashSet<Entity> = bodies.iter().map(|b| b.0).collect();
        falls.retain(|e, _| live.contains(e));
    }
    if am_seen.len() > 64 {
        am_seen.drain(..32);
    }
    // Goblins (for a mage's buff: who is around and not yet buffed) and each group's living
    // spiderlings (an acromantula's summon cap).
    let goblins: Vec<(Entity, Vec3, PlayerWorld, bool)> = bodies
        .iter()
        .filter(|b| *b.5 == Faction::Goblins && b.6.defeated_at.is_none())
        .map(|b| (b.0, b.1.0, b.11.clone(), b.6.buff_until > now))
        .collect();
    let mut spiderlings: HashMap<usize, u32> = HashMap::new();
    for b in bodies.iter().filter(|b| b.6.defeated_at.is_none() && en.data.defs[b.6.def].kind == "spiderling") {
        *spiderlings.entry(b.6.spawner).or_default() += 1;
    }
    // Alerts raised this pass: (spawner, target); allies fallen: (spawner, where).
    let mut alerts: Vec<(usize, Entity)> = std::mem::take(&mut en.queued_alerts);
    let mut fallen: Vec<(usize, Vec3)> = vec![];
    // Goblin mage buffs released this pass: (caster, where, world).
    let mut buffs: Vec<(Entity, Vec3, PlayerWorld)> = vec![];
    let mut world_filters: HashMap<PlayerWorld, SpatialQueryFilter> = HashMap::new();
    let mut ran = 0u32;
    for (e, pos, vel, name, pid, faction, mut brain, mut cs, mut vit, mut st, la, world, rot, mut cd) in &mut bodies {
        if now < brain.next_think {
            continue;
        }
        let dt = (now - brain.next_think + 0.1).clamp(0.05, 0.5);
        brain.next_think = now + 0.1;
        ran += 1;
        // Line of sight only against this body's own world (open-world dungeons).
        let filter = world_filters.entry(world.clone()).or_insert_with(|| filter.clone().with_mask(world_mask(world, &instances))).clone();
        let d = en.data.defs[brain.def].clone();
        let feet = pos.0 - Vec3::Y * FLOAT_HEIGHT;
        let boss = boss_def(&d);
        // Named-boss phases (docs/design/enemies.md §7): enrage below half health. Recomputed
        // from current hp every think tick (not sticky once crossed, but hp only falls while
        // fighting, so in practice it stays enraged — reads cleanly either way).
        // rc102: a world boss enrages too, at half of its scaled health (rc104: every boss at its scaled health).
        let world_boss = en.spawners[brain.spawner].foe.is_some();
        if matches!(d.kind, "tombprotector_boss" | "goblin_ranrok" | "rookwood") || world_boss {
            let full = en.full_hp(&brain);
            let enrage = vit.hp < full * ENRAGE_HP_FRAC.get();
            brain.tempo_mul = if enrage { ENRAGE_TEMPO_MUL.get() } else { 1.0 };
            if enrage && !brain.enraged {
                info!("enemy {} enrages at {:.0}/{:.0} hp", name.0, vit.hp, full);
                barks.push(e, Bark::BossEscape);
            }
            brain.enraged = enrage;
        }
        // Defeat.
        if st.knocked_out(tick) || vit.hp <= 0.0 {
            match brain.defeated_at {
                None => {
                    brain.defeated_at = Some(now);
                    brain.goal = None;
                    brain.swing = None;
                    brain.cast = None;
                    brain.counter = None;
                    board.forfeit(e);
                    brain.ticket = None;
                    brain.hop = None;
                    brain.hops_left = 0;
                    brain.buff_until = 0.0;
                    cs.phase = Phase::Defeated;
                    cs.flags = 0;
                    cs.windup_cs = 0;
                    en.stats.defeats += 1;
                    let sp = brain.spawner;
                    en.spawners[sp].defeated += 1;
                    fallen.push((sp, feet));
                    let credit = la.0;
                    let who = match cands.iter().find(|c| c.4 == credit) {
                        Some((_, _, _, None, ..)) => format!("player {credit:#x}"),
                        Some((_, _, _, Some(f), ..)) => format!("a {f:?} creature"),
                        None => "unknown".into(),
                    };
                    info!("enemy {} defeated at ({:.1}, {:.1}, {:.1}) by {who}", name.0, feet.x, feet.y, feet.z);
                    if !d.drops.is_empty() {
                        info!("loot: {} drops {:?} at ({:.1}, {:.1}, {:.1}) for {who}", name.0, d.drops, feet.x, feet.y, feet.z);
                    }
                    // rc102: a world boss's loot is personal (`crate::worldboss`), not the killer's drop.
                    let items = if en.spawners[sp].foe.is_some() {
                        vec![]
                    } else if en.spawners[sp].champion {
                        // rc160: a champion drops its HL drops `dungeon.champion_drops` times (ingredients, no gold).
                        champion_drops(&d.drops, crate::dungeon_loot::CHAMPION_DROPS.get())
                    } else {
                        d.drops.clone()
                    };
                    loot.0.push(LootDrop { enemy: d.id.clone(), kind: d.kind.into(), level: d.level, items, feet, credit, instance: pid.0, world: world.clone() });
                    if loot.0.len() > 256 {
                        loot.0.drain(..128);
                    }
                }
                Some(t) if now - t > CORPSE_SECS.get() => {
                    commands.entity(e).despawn();
                }
                _ => {}
            }
            continue;
        }
        // A goblin mage's buff runs out.
        if brain.buff_until > 0.0 && now >= brain.buff_until {
            brain.buff_until = 0.0;
            cs.flags &= !CS_BUFFED;
        }
        // HL apparate (counters, escapes, Rookwood's attack, a stuck hop): out, gone, in.
        if let Some(mut hop) = brain.hop {
            brain.goal = None;
            if hop.burrow.is_none() {
                brain.swing = None;
            }
            brain.pending = None;
            let mut finished = false;
            if now >= hop.until {
                match hop.stage {
                    HopStage::Out => {
                        // Moved at once while gone (`teleport_hops`); clients hide it and play HL's disapparate.
                        brain.teleport = Some(hop.dest + Vec3::Y * (FLOAT_HEIGHT + 0.05));
                        cs.flags = CS_HIDDEN | (cs.flags & CS_PERSIST);
                        cs.windup_cs = 0;
                        hop.stage = HopStage::Gone;
                        hop.until = now + enemy_ai::APPARATE_TRAVEL_S.get();
                    }
                    HopStage::Gone => {
                        cs.flags &= CS_PERSIST;
                        cs.action_seq = cs.action_seq.wrapping_add(1);
                        match hop.burrow.and_then(|i| d.attacks.get(i).map(|a| (i, a))) {
                            // A spider bursts out under its target, the blow already falling.
                            Some((i, a)) => {
                                let (_, hit, secs, ..) = a.strike.blow().unwrap_or((2.5, 0.3, 1.1, 0.0, 6.0));
                                brain.swing = Some(Swing { attack: i, hit_at: now + hit, end_at: now + secs, landed: false });
                                cs.action = ACTION_BURROW_STRIKE;
                                cs.windup_cs = (hit * 100.0).round().clamp(1.0, 255.0) as u8;
                                cs.flags = if a.unblockable { CS_UNBLOCKABLE } else { 0 } | (cs.flags & CS_PERSIST);
                                en.stats.swings += 1;
                                hop.stage = HopStage::In;
                                hop.until = now;
                            }
                            None => {
                                cs.action = ACTION_APPARATE_IN;
                                hop.stage = HopStage::In;
                                hop.until = now + 0.35;
                            }
                        }
                    }
                    HopStage::In => finished = true,
                }
            }
            if finished {
                brain.hop = None;
                brain.blocked_since = None;
                brain.path.clear();
                match hop.then {
                    // A burrow's blow is under way (`act` lands it); its ticket goes back after it.
                    _ if hop.burrow.is_some() => {}
                    // The cast out of the landing (HL `Counter_Attack_Fwd`).
                    Some((spell, red, dmg)) if !st.has(Status::Disarmed, tick) => {
                        let tp = brain.target.and_then(|t| cands.iter().find(|c| c.0 == t)).map(|c| c.1);
                        start_counter_cast(&mut brain, &mut cs, spell, red, dmg, now, tp.map(|t| t.distance(pos.0)), if has_counter_anims(d.kind) { ACTION_COUNTER_FWD } else { d.attacks.iter().find(|a| a.strike == Strike::Cast(spell)).map_or(0, |a| a.anim) });
                    }
                    _ => {
                        brain.hops_left = 0;
                        let r = en.rand();
                        if brain.ticket.is_some() {
                            finish_attack(&mut en, &mut brain, &mut board, &d, e, now, r, tickets_on);
                        }
                    }
                }
            } else {
                brain.hop = Some(hop);
                if cs.phase != brain.phase {
                    cs.phase = brain.phase;
                }
                continue;
            }
        }
        let master = enemy_ai::imperio_master(&st, tick);
        // Hurt: aggro on the attacker (whoever they are), and a combat-XP event (players only —
        // no EvE XP — for whatever non-fatal damage they just dealt; the fatal hit is credited
        // by the `LootDrop` above instead, next time this body's hp reads <= 0).
        let hurt = vit.hp < brain.last_hp - 0.01;
        if hurt
            && let Some(att) = cands.iter().find(|c| c.4 == la.0)
            && att.3.is_none()
        {
            xp.0.push(DamageEvent { attacker: la.0, enemy: d.id.clone(), kind: d.kind.into(), level: d.level, amount: brain.last_hp - vit.hp, instance: pid.0 });
            if xp.0.len() > 512 {
                xp.0.drain(..256);
            }
        }
        brain.last_hp = vit.hp;
        // HL counters: deflects in a row on its guard, and recent hits (escape).
        let shield_count = deflects.get(e).map_or(0, |d| d.count);
        brain.guard.note(st.counter_until, shield_count, hurt, now);
        if hurt {
            brain.hits.push(now);
            if brain.hits.len() > 32 {
                brain.hits.drain(..16);
            }
        }
        if hurt {
            brain.hurt_at = now;
            brain.hurt_by = la.0;
            // HL's duel technique `BlowUpGoblinCasterWhileCharging`: any blow breaks a mage's buff.
            let buffing = brain.cast.is_some_and(|(i, _)| d.attacks[i].strike == Strike::Buff);
            // HL hit reaction: a blow can stagger a (non-boss) spell off before it leaves the wand.
            if brain.cast.is_some() && !boss && (buffing || en.rand() < enemy_ai::HIT_INTERRUPT_CHANCE.get()) {
                brain.cast = None;
                brain.counter = None;
                cs.windup_cs = 0;
                cs.flags &= CS_PERSIST;
                board.forfeit(e);
                brain.ticket = None;
                debug!("enemy {}: wind-up staggered off", name.0);
            }
            // HL agility: after damage, a better chance to pick a new spot.
            if en.rand() < d.ai.newloc_chance + d.ai.newloc_dmg_add {
                brain.next_reposition = now;
            }
        }
        if hurt
            && let Some(att) = cands.iter().find(|c| c.4 == la.0)
            && brain.target != Some(att.0)
            && !matches!(brain.phase, Phase::Flee)
            && master.is_none_or(|m| att.4 != m)
            && hit_reengages(&brain, feet)
        {
            if brain.target.is_none() {
                info!("enemy {}: hurt by {:#x}; engaging", name.0, la.0);
                en.stats.engagements += 1;
                barks.push(e, Bark::Aggro);
            }
            brain.target = Some(att.0);
            brain.target_seen = now;
            brain.last_seen = att.1;
            brain.awareness = 1.0;
            if matches!(brain.phase, Phase::Idle | Phase::Patrol | Phase::Return | Phase::Alert) {
                brain.phase = Phase::Engage;
                brain.phase_since = now;
                brain.engaged_since = now;
                alerts.push((brain.spawner, att.0));
            }
        }
        // HL's ambushers (2026-10-15): a buried inferius / hidden dugbog waits until a player comes
        // close, it is hurt (the block above set its target), or its group is alerted.
        if let Some(lurk) = brain.lurk {
            let near = cands
                .iter()
                .filter(|c| c.0 != e && c.3.is_none() && c.5 == *world && may_target(*faction, master, c))
                .map(|c| (c.1.distance(pos.0), c.0, c.1))
                .min_by(|a, b| a.0.total_cmp(&b.0));
            let wake_m = if lurk == Lurk::Buried { INFERI_EMERGE_M } else { DUGBOG_AMBUSH_M };
            // Never on the think it was spawned in: the body (and its sensor) settles one physics step first.
            let settled = now - brain.engaged_since >= 0.25;
            let woken = brain.target.or_else(|| near.filter(|n| n.0 <= wake_m).map(|n| n.1)).filter(|_| settled);
            let Some(target) = woken else {
                brain.goal = None;
                brain.face = None;
                brain.phase = Phase::Idle;
                if cs.phase != Phase::Idle {
                    cs.phase = Phase::Idle;
                }
                continue;
            };
            brain.lurk = None;
            cs.flags &= !CS_LURK;
            let tc = cands.iter().find(|c| c.0 == target).map(|c| (c.1, c.1.distance(pos.0)));
            brain.target = Some(target);
            brain.target_seen = now;
            brain.awareness = 1.0;
            brain.face = tc.map(|t| t.0);
            if let Some((tp, _)) = tc {
                brain.last_seen = tp;
            }
            alerts.push((brain.spawner, target));
            en.stats.engagements += 1;
            barks.push(e, Bark::Aggro);
            match lurk {
                Lurk::Buried => {
                    // HL `Inf_BM_Spawn_Ground_Stand_01`: it claws its way up, then fights; solid again.
                    commands.entity(e).try_remove::<Sensor>();
                    cs.action = ACTION_EMERGE;
                    cs.action_seq = cs.action_seq.wrapping_add(1);
                    cs.windup_cs = 0;
                    cs.flags &= CS_PERSIST;
                    brain.recover_until = now + INFERI_EMERGE_S;
                    // Seen all through the rise (no lost-target countdown while it climbs out).
                    brain.target_seen = brain.recover_until;
                    brain.next_attack = brain.next_attack.max(brain.recover_until + 0.3);
                    brain.phase = Phase::Alert;
                    brain.phase_since = brain.recover_until - 0.6;
                    cs.phase = Phase::Alert;
                    info!("enemy {}: rises from the ground ({:.1} m)", name.0, tc.map_or(-1.0, |t| t.1));
                    continue;
                }
                Lurk::Hidden => {
                    // HL `Dugbog_Attack_Stealth` (`Dgbg_Cmbt_Hide_Lunge_Start`): sprung at a player in reach.
                    let ambush = d.attacks.iter().position(|a| ambush_only(d.kind, &a.id)).filter(|_| tc.is_some_and(|t| t.1 <= DUGBOG_AMBUSH_M));
                    brain.phase = Phase::Engage;
                    brain.phase_since = now;
                    brain.engaged_since = now;
                    cs.phase = Phase::Engage;
                    if let Some(i) = ambush {
                        let a = &d.attacks[i];
                        let (_, hit, secs, ..) = a.strike.blow().unwrap_or((3.0, 0.5, 1.2, 9.0, 7.0));
                        brain.swing = Some(Swing { attack: i, hit_at: now + hit, end_at: now + secs, landed: false });
                        brain.pending = None;
                        brain.goal = None;
                        cs.action = a.anim;
                        cs.action_seq = cs.action_seq.wrapping_add(1);
                        cs.windup_cs = (hit * 100.0).round().clamp(1.0, 255.0) as u8;
                        cs.flags = if a.unblockable { CS_UNBLOCKABLE } else { 0 } | (cs.flags & CS_PERSIST);
                        en.stats.swings += 1;
                        info!("enemy {}: springs its ambush ({:.1} m)", name.0, tc.map_or(-1.0, |t| t.1));
                        continue;
                    }
                    // Woken from afar (hurt / the group): out of hiding with its hiss.
                    cs.action = ACTION_TAUNT;
                    cs.action_seq = cs.action_seq.wrapping_add(1);
                    cs.windup_cs = 0;
                    cs.flags &= CS_PERSIST;
                    brain.next_attack = now + 0.6;
                    info!("enemy {}: breaks cover", name.0);
                }
            }
        }
        // Statuses on itself (the spell agent's API): reactions on their edges, and crowd
        // control pauses everything (then HL's get-up).
        let ss = st.statuses(tick).0;
        let (gained, lost) = (ss & !brain.statuses, brain.statuses & !ss);
        let bit = |s: Status| 1u32 << s as u8;
        for (s, b) in [(Status::Levitated, Bark::Levitated), (Status::Disarmed, Bark::Disarmed), (Status::Tortured, Bark::Tortured), (Status::Imperiused, Bark::Imperiused)] {
            if gained & bit(s) != 0 {
                barks.push(e, b);
            }
        }
        if gained & bit(Status::KnockedBack) != 0 && st.reacting_to(tick) == Some(Spell::Flipendo) {
            barks.push(e, Bark::Flipped);
        }
        for (s, b) in [(Status::Frozen, Bark::Thawed), (Status::Imperiused, Bark::ImperioFree), (Status::Transformed, Bark::Untransformed)] {
            if lost & bit(s) != 0 {
                barks.push(e, b);
            }
        }
        brain.statuses = ss;
        // HL `CounterAttackEscape` (captains, bosses): hit `EscapeHitLimit` times inside
        // `EscapeHitTime`, it breaks out of a juggle, apparates away and fires its large attack.
        if counters_on
            && apparate_on
            && can_apparate(&d)
            && master.is_none()
            && let Some(esc) = d.counters.iter().find(|c| c.kind == CounterKind::Escape).copied()
            && enemy_ai::escape_due(&mut brain.hits, now, d.ai.escape_hits, d.ai.escape_window_s)
            && let Some(target) = brain.target
            && let Some(tc) = cands.iter().find(|c| c.0 == target)
            && (!enemy_ai::incapacitated(&st, tick) || break_juggle(&mut st, tick))
        {
            brain.hits.clear();
            let tp = tc.1;
            let r = en.rand();
            let dist = enemy_ai::APPARATE_MIN_M.get() + (enemy_ai::APPARATE_MAX_M.get() - enemy_ai::APPARATE_MIN_M.get()).max(0.0) * r;
            if let Some(dest) = hop_dest(&spatial, &filter, pos.0, tp, dist) {
                // Its large attack out of the landing, if the target gives it a turn (HL `CounterAttack` ticket).
                let t = en.data.ai.ticket(esc.ticket).clone();
                let max_total = d.ai.num_tickets as usize + d.ai.attacked_add as usize;
                board.forfeit(e);
                brain.ticket = None;
                let turn = !tickets_on || board.request(target, e, esc.ticket, &t, now, max_total);
                if turn && tickets_on {
                    brain.ticket = Some((target, esc.ticket));
                }
                let then = turn.then(|| large_spell(&d)).flatten().map(|s| (s, esc.unblockable, esc.damage));
                brain.cc = false;
                brain.recover_until = 0.0;
                brain.hops_left = d.ai.apparate_hops.saturating_sub(1);
                start_hop(&mut brain, &mut cs, &mut st, dest, then, now, tick);
                en.stats.escapes += 1;
                en.stats.apparates += 1;
                info!("enemy {}: escapes ({} hits in {:.0} s): apparates {:.1} m{}", name.0, d.ai.escape_hits, d.ai.escape_window_s, dest.distance(pos.0), if then.is_some() { " and counters" } else { "" });
                if boss {
                    barks.push(e, Bark::BossEscape);
                }
                continue;
            }
        }
        if status_on && enemy_ai::incapacitated(&st, tick) {
            if !brain.cc {
                brain.cc = true;
                debug!("enemy {}: crowd-controlled; acting stops", name.0);
            }
            // A long float: HL's `VO_Enemy_levitated_sustained`.
            if st.has(Status::Levitated, tick) && tick.saturating_sub(st.control_since) > shared::combat::ticks(2.0) && !brain.lift_barked {
                brain.lift_barked = true;
                barks.push(e, Bark::LevitatedSustained);
            }
            brain.swing = None;
            brain.pending = None;
            brain.cast = None;
            brain.counter = None;
            brain.goal = None;
            brain.protego_until = 0.0;
            brain.dodge_until = 0.0;
            board.forfeit(e);
            brain.ticket = None;
            cs.windup_cs = 0;
            cs.flags &= CS_PERSIST;
            if cs.phase != brain.phase {
                cs.phase = brain.phase;
            }
            continue;
        }
        brain.lift_barked = false;
        if brain.cc {
            // HL: get up (`GetUpTimeSinceLastAttack`), maybe guarding (`GetupCounterVsShieldChance`).
            brain.cc = false;
            brain.recover_until = now + d.ai.getup_s.max(0.0) * enemy_ai::RECOVER_MUL.get();
            cs.flags = CS_RECOVER | (cs.flags & CS_PERSIST);
            cs.windup_cs = 0;
            if d.defends && en.rand() < d.ai.getup_counter {
                brain.protego_until = brain.recover_until + 0.8;
                en.stats.protegos += 1;
                barks.push(e, Bark::Protego);
            }
            brain.next_attack = brain.next_attack.max(brain.recover_until + 0.2);
        }
        if now < brain.recover_until {
            brain.goal = None;
            if cs.phase != brain.phase {
                cs.phase = brain.phase;
            }
            continue;
        }
        if cs.flags & CS_RECOVER != 0 {
            cs.flags &= !CS_RECOVER;
        }
        // Imperius: no old target that is now a friend.
        if let (Some(m), Some(t)) = (master, brain.target)
            && cands.iter().find(|c| c.0 == t).is_some_and(|c| !may_target(*faction, Some(m), c))
        {
            brain.target = None;
            board.forfeit(e);
            brain.ticket = None;
            if brain.phase == Phase::Engage {
                brain.phase = Phase::Return;
                brain.phase_since = now;
            }
        }
        // Perception: the nearest hostile in aggro range and in sight.
        let target_c = brain.target.and_then(|t| cands.iter().find(|c| c.0 == t)).cloned();
        let target_pos = target_c.as_ref().map(|c| (c.1, c.2));
        if brain.target.is_some() && target_pos.is_none() {
            // Gone or knocked out.
            brain.target = None;
            board.forfeit(e);
            brain.ticket = None;
        }
        if brain.target.is_none() && matches!(brain.phase, Phase::Idle | Phase::Patrol) {
            let facing = rot.0 * Vec3::NEG_Z;
            let mut found: Option<(f32, &Candidate)> = None;
            if perception_on {
                // HL target sense: build awareness of the best-sensed hostile.
                let mut best: Option<(f32, f32, &Candidate)> = None;
                for c in cands.iter().filter(|c| c.0 != e && c.5 == *world && may_target(*faction, master, c)) {
                    let dist = c.1.distance(pos.0);
                    if dist > enemy_ai::SIGHT_M.get().max(enemy_ai::HEARING_M.get()) {
                        continue;
                    }
                    let seen = enemy_ai::in_fov(facing, c.1 - pos.0) && sees(&spatial, &filter, pos.0, c.1);
                    let gain = enemy_ai::awareness_gain(dist, seen, dt);
                    if gain > 0.0 && best.is_none_or(|b| gain > b.0) {
                        best = Some((gain, dist, c));
                    }
                }
                match best {
                    Some((gain, dist, c)) => {
                        brain.awareness = (brain.awareness + gain).min(1.0);
                        brain.aware_of = Some(c.0);
                        if brain.awareness >= 0.5 && !brain.sensed {
                            // HL "sense something": stop and look before the fight.
                            brain.sensed = true;
                            brain.goal = None;
                            brain.face = Some(c.1);
                            barks.push(e, Bark::Sense);
                        }
                        if brain.awareness >= 1.0 {
                            found = Some((dist, c));
                        }
                    }
                    None => {
                        let before = brain.awareness;
                        brain.awareness = (brain.awareness - dt / enemy_ai::REMEMBER_S.get().max(0.1)).max(0.0);
                        if before > 0.0 && brain.awareness == 0.0 && brain.sensed {
                            brain.sensed = false;
                            brain.face = None;
                            barks.push(e, Bark::LoseAware);
                        }
                    }
                }
                if brain.sensed && found.is_none() {
                    brain.face = brain.aware_of.and_then(|t| cands.iter().find(|c| c.0 == t)).map(|c| c.1);
                }
            } else {
                found = cands
                    .iter()
                    .filter(|c| c.0 != e && c.5 == *world && may_target(*faction, master, c))
                    .map(|c| (c.1.distance(pos.0), c))
                    .filter(|(dist, c)| *dist < d.aggro_m && (*dist < 6.0 || sees(&spatial, &filter, pos.0, c.1)))
                    .min_by(|a, b| a.0.total_cmp(&b.0));
            }
            if let Some((dist, c)) = found {
                let who = match c.3 {
                    None => format!("player {:#x}", c.4),
                    Some(f) => format!("a {f:?} creature"),
                };
                info!("enemy {}: spots {who} at {dist:.1} m; alerting", name.0);
                brain.target = Some(c.0);
                brain.target_seen = now;
                brain.last_seen = c.1;
                brain.phase = Phase::Alert;
                brain.phase_since = now;
                brain.goal = None;
                brain.awareness = 1.0;
                cs.action = ACTION_TAUNT;
                cs.action_seq = cs.action_seq.wrapping_add(1);
                cs.windup_cs = 0;
                cs.flags &= CS_PERSIST;
                barks.push(e, if brain.lost_target { Bark::Reacquire } else { Bark::Aggro });
                alerts.push((brain.spawner, c.0));
                en.stats.engagements += 1;
            }
        }
        // The target's crowd control: follow-up tickets, and remarks on it.
        let tflags = target_c.as_ref().map_or(0, |c| c.6);
        if brain.phase == Phase::Engage && target_c.as_ref().is_some_and(|c| c.3.is_none()) {
            let new = tflags & !brain.target_flags;
            if new & TF_LIFTED != 0 {
                barks.push(e, Bark::PlayerLevitated);
            } else if new & TF_PETRIFIED != 0 {
                barks.push(e, Bark::PlayerPetrified);
            }
        }
        brain.target_flags = tflags;
        // A body that fell further than `enemy.fall_reset_m` (off a ledge, into a pit) is put back at its spawn point
        // when it lands, still in its fight.
        let (prev_y, start) = falls.get(&e).copied().unwrap_or((feet.y, None));
        let (start, fell) = fall_step(start, prev_y, feet.y, vel.0.y, FALL_RESET_M.get());
        falls.insert(e, (feet.y, start));
        if let Some(depth) = fell {
            info!("enemy {}: fell {depth:.1} m at ({:.1}, {:.1}, {:.1}); back at its spawn point", name.0, feet.x, feet.y, feet.z);
            brain.teleport = Some(brain.home + Vec3::Y * (FLOAT_HEIGHT + 0.05));
            brain.path.clear();
            brain.search = None;
            brain.blocked_since = None;
            brain.goal = None;
        }
        // Phase machine.
        let home_d = feet.distance(brain.home);
        match brain.phase {
            Phase::Idle | Phase::Patrol => {
                if brain.sensed {
                    // Looking toward what it sensed.
                    brain.goal = None;
                } else {
                    // Wander inside the volume, pausing between strolls.
                    let arrived = brain.goal.is_none_or(|(g, _)| g.with_y(0.0).distance(feet.with_y(0.0)) < 0.8);
                    if arrived && brain.goal.is_some() {
                        brain.goal = None;
                        brain.phase = Phase::Idle;
                        brain.patrol_wait = now + 3.0 + 6.0 * en.rand();
                        if en.rand() < 0.15 {
                            barks.push(e, Bark::Patrol);
                        }
                    } else if brain.goal.is_none() && now >= brain.patrol_wait {
                        let (u, v) = (en.rand(), en.rand());
                        let s = &en.spawners[brain.spawner];
                        let p = spot_in(s, u, v);
                        brain.goal = Some((p.with_y(feet.y), Gait::Walk));
                        brain.phase = Phase::Patrol;
                    }
                }
            }
            Phase::Alert => {
                brain.face = target_pos.map(|t| t.0);
                if now - brain.phase_since > 0.9 {
                    brain.phase = Phase::Engage;
                    brain.phase_since = now;
                    brain.engaged_since = now;
                    brain.next_attack = now + 0.3 + 0.6 * en.rand();
                }
            }
            Phase::Engage => {
                let Some((tp, tv)) = target_pos else {
                    brain.phase = Phase::Return;
                    brain.phase_since = now;
                    board.forfeit(e);
                    brain.ticket = None;
                    continue;
                };
                let target = brain.target.unwrap_or(Entity::PLACEHOLDER);
                board.engage(target, e, now);
                let dist = tp.distance(pos.0);
                // Seen, or (HL target sense) heard close by.
                if sees(&spatial, &filter, pos.0, tp) || (perception_on && dist <= enemy_ai::HEARING_M.get()) {
                    brain.target_seen = now;
                    brain.last_seen = tp;
                }
                // Lost: out of sight for long, or dragged too far from home.
                let remember = if perception_on { enemy_ai::REMEMBER_S.get() } else { 8.0 };
                if now - brain.target_seen > remember || home_d > LEASH_M.get() {
                    let leashed = home_d > LEASH_M.get();
                    info!("enemy {}: {}; returning home", name.0, if leashed { "leashed" } else { "lost its target" });
                    brain.target = None;
                    brain.phase = Phase::Return;
                    brain.phase_since = now;
                    brain.cast = None;
                    brain.counter = None;
                    brain.lost_target = true;
                    brain.awareness = 0.0;
                    brain.sensed = false;
                    board.forfeit(e);
                    brain.ticket = None;
                    cs.windup_cs = 0;
                    cs.flags &= CS_PERSIST;
                    barks.push(e, if leashed { Bark::LoseInterest } else { Bark::TargetLost });
                    en.stats.returns += 1;
                    continue;
                }
                // Regroup at low health (once).
                let full = en.full_hp(&brain);
                if !brain.fled && vit.hp < full * 0.3 && d.flee_chance > 0.0 {
                    brain.fled = true;
                    if en.rand() < d.flee_chance {
                        info!("enemy {}: hp {:.0}/{:.0}; breaking off to regroup", name.0, vit.hp, full);
                        brain.phase = Phase::Flee;
                        brain.phase_since = now;
                        brain.swing = None;
                        brain.cast = None;
                        brain.counter = None;
                        board.forfeit(e);
                        brain.ticket = None;
                        cs.windup_cs = 0;
                        cs.flags &= CS_PERSIST;
                        en.stats.flees += 1;
                        continue;
                    }
                }
                // Out of sight for a moment: HL goes to where it last saw the target (no attacks
                // meanwhile) and only gives up after its memory runs out (above).
                if perception_on && now - brain.target_seen > 1.5 && brain.cast.is_none() && brain.swing.is_none() {
                    if brain.pending.is_some() || brain.ticket.is_some() {
                        brain.pending = None;
                        board.forfeit(e);
                        brain.ticket = None;
                    }
                    let to = brain.last_seen - Vec3::Y * FLOAT_HEIGHT;
                    brain.goal = (to.with_y(0.0).distance(feet.with_y(0.0)) > 1.0).then_some((to, Gait::Jog));
                    brain.face = None;
                    if cs.phase != brain.phase {
                        cs.phase = brain.phase;
                    }
                    continue;
                }
                brain.face = Some(tp);
                // Defend against bolts heading this way (casters).
                if d.defends {
                    for p in projectiles.iter().filter(|p| p.caster != pid.0) {
                        let key = (p.caster, p.cast_id);
                        let at = p.pos_at(tick as f32);
                        let to_me = pos.0 - at;
                        if brain.seen_bolts.contains(&key) || to_me.length() > 14.0 || to_me.normalize_or_zero().dot(p.dir) < 0.92 {
                            continue;
                        }
                        brain.seen_bolts.push(key);
                        // Not while committed to a spell (HL: the wind-up is the opening).
                        if brain.cast.is_some() {
                            continue;
                        }
                        let r = en.rand();
                        if r < 0.3 {
                            brain.protego_until = now + 0.9;
                            en.stats.protegos += 1;
                            barks.push(e, Bark::Protego);
                        } else if r < 0.5 {
                            brain.dodge_until = now + 0.15;
                            en.stats.dodges += 1;
                            barks.push(e, Bark::Dodged);
                        }
                    }
                    if brain.seen_bolts.len() > 32 {
                        brain.seen_bolts.drain(..16);
                    }
                }
                // A counter's cast (out of a roll, a retaliation or an apparate landing).
                if let Some((release, spell, red, dmg)) = brain.counter {
                    if now < release {
                        continue;
                    }
                    brain.counter = None;
                    fire_cast(&mut en, &mut casts, &mut cd, &mut vit, e, pos.0, tp, tv, spell, &d, tick);
                    // HL's counter-attack damage (`CounterAttack*` `DamageLevel`), scaled like the attacks.
                    if dmg > 0.0 && enemy_ai::COUNTER_HL_DAMAGE.get() {
                        casts.damage(e, en.stats.casts, dmg * brain.dmg_mul);
                    }
                    if red {
                        casts.flag(e, en.stats.casts, shared::combat::Projectile::UNBLOCKABLE);
                    }
                    // The next hop of an apparate chain (HL `ApparateAttackCount`).
                    if brain.hops_left > 0 && apparate_on {
                        brain.hops_left -= 1;
                        let r = en.rand();
                        if let Some(dest) = hop_dest(&spatial, &filter, pos.0, tp, hop_dist(r)) {
                            start_hop(&mut brain, &mut cs, &mut st, dest, Some((spell, red, dmg)), now, tick);
                            en.stats.apparates += 1;
                            continue;
                        }
                        brain.hops_left = 0;
                    }
                    let r = en.rand();
                    finish_attack(&mut en, &mut brain, &mut board, &d, e, now, r, tickets_on);
                    continue;
                }
                // HL counter-attack: `CounterAttackDeflectLimit` of the target's attacks in a row
                // deflected by its guard (Protego, a coloured shield), it answers at once.
                if counters_on
                    && !d.counters.is_empty()
                    && brain.cast.is_none()
                    && brain.swing.is_none()
                    && brain.guard.due(d.ai.counter_deflects, now)
                    && let Some(c) = enemy_ai::pick_counter(&d.counters, apparate_on && can_apparate(&d), en.rand())
                {
                    brain.guard.spend();
                    let t = en.data.ai.ticket(c.ticket).clone();
                    // A counter answers the target's own attacks: it may take the fighting-back slot.
                    let max_total = d.ai.num_tickets as usize + d.ai.attacked_add as usize;
                    let held = brain.ticket.is_some_and(|tk| tk.0 == target);
                    let turn = !tickets_on || held || board.request(target, e, c.ticket, &t, now, max_total);
                    if turn {
                        if tickets_on && !held {
                            brain.ticket = Some((target, c.ticket));
                        }
                        brain.pending = None;
                        let spell = if st.has(Status::Disarmed, tick) { None } else { counter_spell(&d) };
                        let anims = has_counter_anims(d.kind);
                        let fallback = spell.and_then(|sp| d.attacks.iter().find(|a| a.strike == Strike::Cast(sp))).map_or(0, |a| a.anim);
                        let started = match c.kind {
                            CounterKind::Apparate => {
                                let r = en.rand();
                                match (spell, hop_dest(&spatial, &filter, pos.0, tp, hop_dist(r))) {
                                    (Some(sp), Some(dest)) => {
                                        brain.hops_left = d.ai.apparate_hops.saturating_sub(1);
                                        start_hop(&mut brain, &mut cs, &mut st, dest, Some((sp, c.unblockable, c.damage)), now, tick);
                                        en.stats.apparates += 1;
                                        true
                                    }
                                    _ => false,
                                }
                            }
                            CounterKind::DodgeRoll => match spell {
                                Some(sp) => {
                                    // HL `Counter_RollAttack_Left/Right`: roll aside, cast out of it.
                                    let left = en.rand() < 0.5;
                                    let right = (tp - pos.0).with_y(0.0).normalize_or_zero().cross(Vec3::Y);
                                    brain.dodge_until = now + 0.2;
                                    brain.goal = Some((feet + right * if left { -3.0 } else { 3.0 }, Gait::Sprint));
                                    let action = if !anims {
                                        fallback
                                    } else if left {
                                        ACTION_COUNTER_L
                                    } else {
                                        ACTION_COUNTER_R
                                    };
                                    start_counter_cast(&mut brain, &mut cs, sp, c.unblockable, c.damage, now, Some(dist), action);
                                    en.stats.dodges += 1;
                                    true
                                }
                                None => false,
                            },
                            CounterKind::Retaliate => match spell {
                                Some(sp) => {
                                    start_counter_cast(&mut brain, &mut cs, sp, c.unblockable, c.damage, now, Some(dist), if anims { ACTION_COUNTER_FWD } else { fallback });
                                    true
                                }
                                // No spell (the riot-shield goblin): its blow, straight out of the block.
                                None => match d.attacks.iter().position(|a| matches!(a.strike, Strike::Melee { .. })) {
                                    Some(i) => match d.attacks[i].strike {
                                        Strike::Melee { reach, hit, secs, .. } if dist <= reach + 0.6 => {
                                            brain.swing = Some(Swing { attack: i, hit_at: now + hit, end_at: now + secs, landed: false });
                                            cs.action = d.attacks[i].anim;
                                            cs.action_seq = cs.action_seq.wrapping_add(1);
                                            cs.windup_cs = (hit * 100.0).round().clamp(1.0, 255.0) as u8;
                                            cs.flags = if c.unblockable { CS_UNBLOCKABLE } else { 0 } | (cs.flags & CS_PERSIST);
                                            en.stats.swings += 1;
                                            true
                                        }
                                        _ => false,
                                    },
                                    None => false,
                                },
                            },
                            CounterKind::Escape => false,
                        };
                        if started {
                            en.stats.counters += 1;
                            info!("enemy {}: counter-attacks ({:?}{}) after {} deflect(s)", name.0, c.kind, if c.unblockable { ", red" } else { "" }, d.ai.counter_deflects);
                            continue;
                        }
                        if tickets_on && !held {
                            board.forfeit(e);
                            brain.ticket = None;
                        }
                    }
                }
                // A spell winding up: let it go once the wind-up is over.
                if let Some((i, release)) = brain.cast {
                    if now < release {
                        continue;
                    }
                    brain.cast = None;
                    brain.counter = None;
                    let a = d.attacks[i].clone();
                    match a.strike {
                        Strike::Cast(spell) => {
                            fire_cast(&mut en, &mut casts, &mut cd, &mut vit, e, pos.0, tp, tv, spell, &d, tick);
                            // Combat (2026-10-30): the attack's own HL damage (`EnemyAttackData.DamageLevel`), group-scaled.
                            casts.damage(e, en.stats.casts, a.damage * brain.dmg_mul);
                            // Spell gameplay (additive): HL's red attacks get past Protego.
                            if a.unblockable {
                                casts.flag(e, en.stats.casts, shared::combat::Projectile::UNBLOCKABLE);
                            }
                        }
                        // HL `NpcDamageBuff`: the goblins around it (applied after this pass).
                        Strike::Buff => {
                            buffs.push((e, pos.0, world.clone()));
                            en.stats.buffs += 1;
                        }
                        // HL `Spider_Attack_Summon`: spiderlings hatch around it (`spawners` places them).
                        Strike::Summon => {
                            en.summons.push(Summon { spawner: Some(brain.spawner), at: feet, world: world.clone(), count: enemy_ai::SUMMON_COUNT.get(), target: Some(target) });
                            en.stats.summons += 1;
                            info!("enemy {}: summons {} spiderlings", name.0, enemy_ai::SUMMON_COUNT.get());
                        }
                        Strike::Melee { .. } | Strike::Burrow { .. } => {}
                    }
                    let r = en.rand();
                    finish_attack(&mut en, &mut brain, &mut board, &d, e, now, r, tickets_on);
                    continue;
                }
                if brain.swing.is_some() {
                    continue;
                }
                // The ticket of a finished melee swing goes back (its rest starts now).
                if brain.pending.is_none() && brain.ticket.is_some() {
                    let r = en.rand();
                    finish_attack(&mut en, &mut brain, &mut board, &d, e, now, r, tickets_on);
                }
                let disarmed = st.has(Status::Disarmed, tick);
                // Rookwood's apparate attack (HL `DW_ApparateAttack`, `ApparateAttackCount` 5 hops,
                // each ending in a cast), while he is enraged.
                if apparate_on
                    && d.apparate_attack
                    && brain.enraged
                    && brain.pending.is_none()
                    && now >= brain.next_attack
                    && now >= brain.next_hop
                    && !disarmed
                    && let Some(sp) = counter_spell(&d)
                {
                    brain.next_hop = now + enemy_ai::APPARATE_COOLDOWN_S.get();
                    let r = en.rand();
                    if let Some(dest) = hop_dest(&spatial, &filter, pos.0, tp, hop_dist(r)) {
                        let ticket = en.data.ai.ticket_of(&d.id, "DW_ApparateAttack");
                        let t = en.data.ai.ticket(ticket).clone();
                        if !tickets_on || board.request(target, e, ticket, &t, now, d.ai.num_tickets as usize) {
                            if tickets_on {
                                brain.ticket = Some((target, ticket));
                            }
                            brain.hops_left = d.ai.apparate_hops.saturating_sub(1);
                            start_hop(&mut brain, &mut cs, &mut st, dest, Some((sp, false, 0.0)), now, tick);
                            en.stats.apparates += 1;
                            info!("enemy {}: apparate attack ({} hops)", name.0, d.ai.apparate_hops.max(1));
                            continue;
                        }
                    }
                }
                // Stuck on the way (blocked for `enemy.apparate_stuck_s` with no detour): a dark
                // wizard apparates (HL `bCanApparateToMove`, `bAllowApparateMoveWithInvalidMoveLoc`).
                if apparate_on
                    && can_apparate(&d)
                    && brain.pending.is_none()
                    && brain.ticket.is_none()
                    && now >= brain.next_hop
                    && brain.blocked_since.is_some_and(|t| now - t > enemy_ai::APPARATE_STUCK_S.get())
                {
                    brain.next_hop = now + enemy_ai::APPARATE_COOLDOWN_S.get();
                    let r = en.rand();
                    if let Some(dest) = hop_dest(&spatial, &filter, pos.0, tp, hop_dist(r)) {
                        brain.hops_left = 0;
                        start_hop(&mut brain, &mut cs, &mut st, dest, None, now, tick);
                        en.stats.apparates += 1;
                        info!("enemy {}: stuck; apparates {:.1} m", name.0, dest.distance(feet));
                        continue;
                    }
                }
                // Pick the next attack among those whose window fits (weighted).
                if brain.pending.is_none() && now >= brain.next_attack && (!tickets_on || now - brain.engaged_since >= d.ai.min_move_s) {
                    let fits: Vec<usize> = (0..d.attacks.len())
                        .filter(|&i| {
                            let a = &d.attacks[i];
                            if ambush_only(d.kind, &a.id) {
                                return false;
                            }
                            let cond_ok = !tickets_on
                                || match a.cond {
                                    TicketCond::None => true,
                                    TicketCond::TargetInCc => tflags & TF_CC != 0,
                                    TicketCond::TargetLevitated => tflags & TF_LIFTED != 0,
                                };
                            cond_ok
                                && match a.strike {
                                    Strike::Melee { .. } => dist < a.approach.1.max(a.max_m) + 12.0,
                                    Strike::Cast(_) => !disarmed && dist >= a.min_m && dist <= a.max_m,
                                    // HL's mage buffs goblins around it that aren't buffed yet.
                                    Strike::Buff => {
                                        buffs_on && !disarmed && goblins.iter().any(|g| g.0 != e && g.2 == *world && !g.3 && g.1.distance(pos.0) <= enemy_ai::GOBLIN_BUFF_RANGE_M.get())
                                    }
                                    Strike::Summon => summons_on && dist <= a.max_m && spiderlings.get(&brain.spawner).copied().unwrap_or(0) < enemy_ai::SUMMON_MAX_ALIVE.get(),
                                    // Worth digging in only from a distance (HL `ApproachDist` 7-8 m).
                                    Strike::Burrow { .. } => enemy_ai::on(&enemy_ai::AI_BURROW) && dist >= a.approach.0.min(6.0) && dist <= a.max_m,
                                }
                        })
                        .collect();
                    let total: f32 = fits.iter().map(|&i| d.attacks[i].weight).sum();
                    let mut r = en.rand() * total;
                    let mut pick = None;
                    for i in fits {
                        r -= d.attacks[i].weight;
                        if r <= 0.0 {
                            pick = Some(i);
                            break;
                        }
                    }
                    if let Some(i) = pick {
                        if tickets_on {
                            // HL tickets: ask the target for a turn; a refusal holds position.
                            let a = &d.attacks[i];
                            let fighting_back = brain.hurt_by != 0 && cands.iter().any(|c| c.0 == target && c.4 == brain.hurt_by) && now - brain.hurt_at < 3.0;
                            let max_total = d.ai.num_tickets as usize + if fighting_back { d.ai.attacked_add as usize } else { 0 };
                            let t = en.data.ai.ticket(a.ticket).clone();
                            if board.request(target, e, a.ticket, &t, now, max_total) {
                                brain.ticket = Some((target, a.ticket));
                                brain.pending = Some(i);
                            } else {
                                brain.next_attack = now + 0.25 + 0.35 * en.rand();
                            }
                        } else {
                            brain.pending = Some(i);
                        }
                    }
                }
                let preferred = brain.pending.map(|i| d.attacks[i].approach).unwrap_or_else(|| d.attacks.iter().map(|a| a.approach).fold((f32::INFINITY, 0.0), |acc, a| (acc.0.min(a.0), acc.1.max(a.1))));
                if let Some(i) = brain.pending {
                    let a = d.attacks[i].clone();
                    match a.strike {
                        Strike::Cast(spell) => {
                            if disarmed {
                                brain.pending = None;
                                board.forfeit(e);
                                brain.ticket = None;
                            } else if dist > a.max_m {
                                brain.goal = Some((tp - Vec3::Y * FLOAT_HEIGHT, Gait::Jog));
                            } else if windup_on {
                                // HL's telegraphed wind-up: the indicator over the caster, then the spell.
                                let windup = if a.heavy() { enemy_ai::CAST_WINDUP_HEAVY_S.get() } else { enemy_ai::CAST_WINDUP_S.get() } * if brain.enraged { 0.75 } else { 1.0 };
                                let flight = match spell.def().delivery {
                                    Delivery::Projectile { speed, .. } => dist / speed.max(1.0),
                                    _ => 0.0,
                                };
                                brain.cast = Some((i, now + windup));
                                brain.pending = None;
                                brain.goal = None;
                                cs.action = a.anim;
                                cs.action_seq = cs.action_seq.wrapping_add(1);
                                cs.windup_cs = ((windup + flight) * 100.0).round().clamp(1.0, 255.0) as u8;
                                cs.flags = CS_CAST | if a.unblockable { CS_UNBLOCKABLE } else { 0 } | (cs.flags & CS_PERSIST);
                                barks.push(e, if a.id.to_ascii_lowercase().starts_with("lgatk") || a.id.to_ascii_lowercase().contains("gamechanger") { Bark::Special } else { Bark::Cast(spell) });
                                continue;
                            } else {
                                fire_cast(&mut en, &mut casts, &mut cd, &mut vit, e, pos.0, tp, tv, spell, &d, tick);
                                // Combat (2026-10-30): the attack's own HL damage (`EnemyAttackData.DamageLevel`), group-scaled.
                                casts.damage(e, en.stats.casts, a.damage * brain.dmg_mul);
                                // Spell gameplay (additive): HL's red attacks get past Protego.
                                if a.unblockable {
                                    casts.flag(e, en.stats.casts, shared::combat::Projectile::UNBLOCKABLE);
                                }
                                brain.pending = None;
                                if a.anim != 0 || d.kind != "darkwizard" {
                                    cs.action = a.anim;
                                    cs.action_seq = cs.action_seq.wrapping_add(1);
                                }
                                let r = en.rand();
                                finish_attack(&mut en, &mut brain, &mut board, &d, e, now, r, tickets_on);
                            }
                        }
                        Strike::Burrow { .. } => {
                            // Dig in now; surface beside the target after the travel.
                            let r = en.rand();
                            match hop_dest(&spatial, &filter, pos.0, tp, 1.2 + 0.6 * r) {
                                Some(dest) => {
                                    start_hop(&mut brain, &mut cs, &mut st, dest, None, now, tick);
                                    if let Some(h) = brain.hop.as_mut() {
                                        h.burrow = Some(i);
                                        h.until = now + enemy_ai::BURROW_S.get();
                                    }
                                    cs.action = ACTION_BURROW;
                                    st.iframes_until = st.iframes_until.max(tick + shared::combat::ticks(enemy_ai::BURROW_S.get() + enemy_ai::APPARATE_TRAVEL_S.get() + 0.2));
                                    info!("enemy {}: burrows toward its target ({dist:.1} m)", name.0);
                                    continue;
                                }
                                None => {
                                    brain.pending = None;
                                    board.forfeit(e);
                                    brain.ticket = None;
                                    brain.next_attack = now + 0.5;
                                }
                            }
                        }
                        Strike::Buff | Strike::Summon => {
                            // A goblin mage's buff / an acromantula's call: no telegraph (it threatens
                            // nobody), it holds still for HL's animation, then it happens.
                            let (windup, action) = if a.strike == Strike::Buff { (enemy_ai::GOBLIN_BUFF_WINDUP_S.get(), ACTION_BUFF) } else { (enemy_ai::SUMMON_WINDUP_S.get(), ACTION_SUMMON) };
                            brain.cast = Some((i, now + windup));
                            brain.pending = None;
                            brain.goal = None;
                            cs.action = action;
                            cs.action_seq = cs.action_seq.wrapping_add(1);
                            cs.windup_cs = 0;
                            cs.flags &= CS_PERSIST;
                            continue;
                        }
                        Strike::Melee { reach, hit, secs, .. } => {
                            if dist <= reach + 0.2 {
                                brain.swing = Some(Swing { attack: i, hit_at: now + hit, end_at: now + secs, landed: false });
                                brain.pending = None;
                                brain.goal = None;
                                cs.action = a.anim;
                                cs.action_seq = cs.action_seq.wrapping_add(1);
                                cs.windup_cs = (hit * 100.0).round().clamp(1.0, 255.0) as u8;
                                cs.flags = if a.unblockable { CS_UNBLOCKABLE } else { 0 } | (cs.flags & CS_PERSIST);
                                en.stats.swings += 1;
                                debug!("enemy {}: {} at {dist:.1} m", name.0, a.id);
                                continue;
                            }
                            // Close in (sprinting from afar, jogging near).
                            let gait = if dist > 10.0 { Gait::Sprint } else { Gait::Jog };
                            // Stop short of the target's capsule (enemy.standoff_m), yet in reach.
                            let keep = standoff(d.hit.radius);
                            let stop = (tp - pos.0).with_y(0.0).normalize_or_zero() * (reach * 0.6).max(keep).min(reach);
                            brain.goal = Some((tp - Vec3::Y * FLOAT_HEIGHT - stop, gait));
                            if now - brain.phase_since > 1.0 && now > brain.next_attack + 6.0 {
                                // Can't get there: pick again.
                                brain.pending = None;
                                board.forfeit(e);
                                brain.ticket = None;
                                brain.next_attack = now + 0.5;
                            }
                        }
                    }
                }
                // Waiting for a turn (or a caster between shots): hold HL's approach band, fanned out
                // around the target and apart from teammates; taunt now and then.
                if brain.pending.is_none_or(|i| !matches!(d.attacks[i].strike, Strike::Melee { .. })) {
                    let melee_only = d.attacks.iter().all(|a| matches!(a.strike, Strike::Melee { .. }));
                    let band = if melee_only && tickets_on {
                        // A melee body without a turn circles just outside its reach.
                        let r = d.ai.target_gap_m.max(preferred.1 + 1.0);
                        (r, r + 1.5)
                    } else {
                        (preferred.0.max(2.0), preferred.1.max(preferred.0 + 1.0))
                    };
                    let flat = (pos.0 - tp).with_y(0.0).normalize_or(Vec3::X);
                    let (want, gait) = if flank_on {
                        if now >= brain.next_reposition {
                            // HL agility: now and then a new spot, a few tens of degrees round.
                            brain.next_reposition = now + 3.0;
                            if en.rand() < d.ai.move_chance.max(d.ai.newloc_chance) {
                                let span = (d.ai.newloc_max_deg - d.ai.newloc_min_deg).max(0.0);
                                let step = d.ai.newloc_min_deg + span * en.rand();
                                brain.spot_jitter = (brain.spot_jitter + if en.rand() < 0.5 { step } else { -step }).clamp(-60.0, 60.0);
                            }
                        }
                        let (k, _) = board.slot(target, e, now);
                        let base = (brain.home - tp).with_y(0.0).normalize_or(flat);
                        let angle = enemy_ai::slot_angle_deg(k, enemy_ai::FLANK_STEP_DEG.get()) + brain.spot_jitter;
                        let r = dist.clamp(band.0, band.1);
                        let mates = fighters.iter().filter(|m| m.0 != e && m.2 == brain.target).map(|m| m.1);
                        let push = enemy_ai::teammate_push(pos.0, mates, d.ai.teammate_gap_m);
                        let spot = enemy_ai::flank_spot(tp, base, angle, r) + push * 2.0;
                        let off = spot.with_y(0.0).distance(pos.0.with_y(0.0));
                        let gait = if off > 8.0 { Gait::Sprint } else if off > 2.0 || dist < band.0 { Gait::Jog } else { Gait::Walk };
                        // In place: a slow strafe keeps it moving like HL's casters.
                        let spot = if off < 1.0 {
                            if now >= brain.strafe_until {
                                brain.strafe = if en.rand() < 0.5 { 1.0 } else { -1.0 };
                                brain.strafe_until = now + 1.5 + 2.0 * en.rand();
                            }
                            pos.0 + flat.cross(Vec3::Y) * brain.strafe * 1.5
                        } else {
                            spot
                        };
                        (spot, gait)
                    } else {
                        if now >= brain.strafe_until {
                            brain.strafe = if en.rand() < 0.5 { 1.0 } else { -1.0 };
                            brain.strafe_until = now + 1.5 + 2.0 * en.rand();
                        }
                        let side = flat.cross(Vec3::Y) * brain.strafe;
                        let want = if dist < band.0 {
                            pos.0 + flat * 3.0 + side
                        } else if dist > band.1 {
                            tp + flat * band.1 * 0.9
                        } else {
                            pos.0 + side * 2.5
                        };
                        (want, if dist > band.1 + 8.0 { Gait::Sprint } else if dist < band.0 { Gait::Jog } else { Gait::Walk })
                    };
                    brain.goal = Some((want - Vec3::Y * FLOAT_HEIGHT, gait));
                    // Taunts between turns (HL `VO_Enemy_Taunt`; the roar / taunt overlay by
                    // `EnemyIdle.Taunt` chance).
                    if brain.ticket.is_none() && brain.cast.is_none() && now >= brain.next_taunt {
                        brain.next_taunt = now + 6.0 + 8.0 * en.rand();
                        barks.push(e, Bark::Taunt);
                        if en.rand() < d.ai.taunt_chance {
                            cs.action = ACTION_TAUNT;
                            cs.action_seq = cs.action_seq.wrapping_add(1);
                            cs.windup_cs = 0;
                            cs.flags &= CS_PERSIST;
                        }
                    }
                }
            }
            Phase::Flee => {
                // Away from the target, towards home / the group; then back in.
                let away = target_pos.map_or(Vec3::ZERO, |(tp, _)| (pos.0 - tp).with_y(0.0).normalize_or_zero());
                let toward_home = (brain.home - feet).with_y(0.0).normalize_or_zero();
                let dir = (away * 1.0 + toward_home * 0.6).normalize_or(away);
                brain.goal = Some((feet + dir * 8.0, Gait::Sprint));
                brain.face = None;
                if now - brain.phase_since > 3.5 {
                    info!("enemy {}: regrouped; back into the fight", name.0);
                    brain.phase = if brain.target.is_some() { Phase::Engage } else { Phase::Return };
                    brain.phase_since = now;
                    brain.engaged_since = now;
                }
            }
            Phase::Return => {
                brain.face = None;
                brain.goal = Some((brain.home, Gait::Jog));
                if home_d < 1.5 {
                    let full = en.full_hp(&brain);
                    heal_home(&mut brain, &mut vit, full, now);
                } else if return_stalled(&mut brain, home_d, now) {
                    let full = en.full_hp(&brain);
                    let seen = watched(cands.iter().filter(|c| c.3.is_none() && c.5 == *world).map(|c| c.1), pos.0, brain.home);
                    match way_home(apparate_on && can_apparate(&d), seen, return_capped(&brain, now)) {
                        WayHome::Apparate => {
                            info!("enemy {}: stuck {:.1} m from home; apparates to its spawn point", name.0, home_d);
                            apparate_home(&mut brain, &mut cs, &mut st, &mut vit, full, now, tick);
                        }
                        WayHome::Snap => {
                            info!("enemy {}: stuck {:.1} m from home; back at its spawn point", name.0, home_d);
                            put_home(&mut brain, &mut vit, full, now);
                        }
                        WayHome::Walk => {}
                    }
                }
            }
            Phase::Defeated => {}
        }
        if cs.phase != brain.phase {
            cs.phase = brain.phase;
        }
    }
    // Group alert: the rest of a spawner's group joins the fight.
    for (sp, target) in alerts {
        for (_, _, _, name, _, _, mut brain, mut cs, ..) in &mut bodies {
            if brain.spawner == sp && brain.target.is_none() && matches!(brain.phase, Phase::Idle | Phase::Patrol) {
                brain.target = Some(target);
                brain.target_seen = now;
                if let Some(c) = cands.iter().find(|c| c.0 == target) {
                    brain.last_seen = c.1;
                }
                brain.phase = Phase::Alert;
                brain.phase_since = now;
                brain.goal = None;
                brain.awareness = 1.0;
                cs.phase = Phase::Alert;
                debug!("enemy {}: joins the group's fight", name.0);
            }
        }
    }
    // Goblin mage buffs (HL `NpcDamageBuff`): every other goblin near the mage, for HL's 30 s.
    for (caster, at, w) in buffs {
        let mut n = 0;
        for (be, bpos, _, _, _, faction, mut brain, mut cs, ..) in &mut bodies {
            if be != caster
                && *faction == Faction::Goblins
                && brain.defeated_at.is_none()
                && bpos.0.distance(at) <= enemy_ai::GOBLIN_BUFF_RANGE_M.get()
                && goblins.iter().any(|g| g.0 == be && g.2 == w)
            {
                brain.buff_until = now + enemy_ai::GOBLIN_BUFF_S.get();
                cs.flags |= CS_BUFFED;
                n += 1;
            }
        }
        info!("enemies: a goblin mage buffs {n} goblin(s) for {:.0} s (damage x{:.2})", enemy_ai::GOBLIN_BUFF_S.get(), enemy_ai::GOBLIN_BUFF_DMG_MUL.get());
    }
    // An ally fell: one of the group remarks on it; the faint-hearted may break off.
    for (sp, at) in fallen {
        let mut nearest: Option<(f32, Entity)> = None;
        for (e, pos, _, name, _, _, mut brain, mut cs, vit, ..) in &mut bodies {
            if brain.spawner != sp || brain.defeated_at.is_some() || !matches!(brain.phase, Phase::Engage | Phase::Alert) {
                continue;
            }
            let dd = pos.0.distance(at);
            if nearest.is_none_or(|n| dd < n.0) {
                nearest = Some((dd, e));
            }
            let (flee, max_hp) = (en.data.defs[brain.def].flee_chance, en.full_hp(&brain));
            if !brain.fled && flee > 0.0 && vit.hp < max_hp * 0.6 && en.rand() < flee * 0.5 {
                brain.fled = true;
                brain.phase = Phase::Flee;
                brain.phase_since = now;
                brain.swing = None;
                brain.cast = None;
                brain.counter = None;
                board.forfeit(e);
                brain.ticket = None;
                cs.windup_cs = 0;
                cs.flags &= CS_PERSIST;
                cs.phase = Phase::Flee;
                en.stats.flees += 1;
                info!("enemy {}: an ally fell; breaking off", name.0);
            }
        }
        if let Some((_, e)) = nearest {
            barks.push(e, Bark::ComradeDown);
        }
    }
    board.prune(now);
    if ran > 0 {
        let ms = t0.elapsed().as_secs_f32() * 1000.0;
        en.stats.think_ms += ms;
        en.stats.think_runs += 1;
        en.stats.think_ms_max = en.stats.think_ms_max.max(ms);
    }
}

/// Dark wizards apparate (HL `ABL_DW_ApparateOut/In`; goblins and spiders have their own
/// apparate abilities in HL, not wired here).
fn can_apparate(d: &EnemyDef) -> bool {
    matches!(d.kind, "darkwizard" | "rookwood")
}

/// Kinds whose anim sets carry the counter overlays (`counter_l` / `counter_r` / `counter_fwd`).
fn has_counter_anims(kind: &str) -> bool {
    matches!(kind, "darkwizard" | "rookwood" | "goblin_melee" | "goblin_sniper" | "goblin_chieftain" | "goblin_mage")
}

/// A counter's spell: HL's counters fire the enemy's small attack (`DA_SmallAttack_DW_*`: our
/// Basic Cast), else its first spell.
fn counter_spell(d: &EnemyDef) -> Option<Spell> {
    let casts = || d.attacks.iter().filter_map(|a| if let Strike::Cast(s) = a.strike { Some(s) } else { None });
    casts().find(|s| *s == Spell::BasicCast).or_else(|| casts().next())
}

/// An escape's spell: HL's large attack (`DA_LargeAttack_DW_*`: `LgAtk` → Confringo).
fn large_spell(d: &EnemyDef) -> Option<Spell> {
    d.attacks
        .iter()
        .find(|a| {
            let l = a.id.to_ascii_lowercase();
            (l.starts_with("lgatk") || l.starts_with("dw_aoe")) && matches!(a.strike, Strike::Cast(_))
        })
        .and_then(|a| if let Strike::Cast(s) = a.strike { Some(s) } else { None })
        .or_else(|| counter_spell(d))
}

/// A hop's distance from the target (`enemy.apparate_min_m..max_m`; `r` in 0..1).
fn hop_dist(r: f32) -> f32 {
    let (lo, hi) = (enemy_ai::APPARATE_MIN_M.get(), enemy_ai::APPARATE_MAX_M.get());
    lo + (hi - lo).max(0.0) * r
}

/// A hop's landing stands at most this far above or below its target's feet (m). It was 4 m, and the ground snap
/// (first surface down from 4 m up) put burrowing spiders on rock tops 4 m over the player (Hogsmeade_Dungeon_02).
const HOP_RISE_M: f32 = 2.0;

/// Where an apparate hop lands (feet): the first of [`enemy_ai::apparate_spots`] around the target
/// (bodies, `me` and `target`) with ground under it, within [`HOP_RISE_M`] of its height and a clear line to it.
fn hop_dest(spatial: &SpatialQuery, filter: &SpatialQueryFilter, me: Vec3, target: Vec3, dist: f32) -> Option<Vec3> {
    let (me_f, t_f) = (me - Vec3::Y * FLOAT_HEIGHT, target - Vec3::Y * FLOAT_HEIGHT);
    enemy_ai::apparate_spots(t_f, me_f, dist, 6)
        .into_iter()
        .filter_map(|p| nav::snap_to_ground(spatial, filter, p, 4.0))
        .find(|f| (f.y - t_f.y).abs() < HOP_RISE_M && sees(spatial, filter, *f + Vec3::Y * FLOAT_HEIGHT, target))
}

/// rc109: whether a hit pulls this body (back) into the fight. A body walking home from past its leash keeps
/// walking: before, the hit set it to Engage and the leash check sent it home again on the same think, every hit,
/// so it never fought back and a player kiting it just past `enemy.leash_m` killed it at no risk (rc109's duels: a
/// Forest Troll, 4 swings in 42 kills). `OPENHL_LEASH_HOLD=0`: every hit re-engages, as before.
fn hit_reengages(brain: &EnemyBrain, feet: Vec3) -> bool {
    static HOLD: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    !(*HOLD.get_or_init(|| env_on("OPENHL_LEASH_HOLD")) && brain.phase == Phase::Return && feet.distance(brain.home) > LEASH_M.get())
}

/// Back home: heal to `full` (HL resets a disengaged enemy) and stand idle.
fn heal_home(brain: &mut EnemyBrain, vit: &mut Vitals, full: f32, now: f32) {
    vit.hp = full;
    brain.last_hp = full;
    brain.fled = false;
    brain.goal = None;
    brain.phase = Phase::Idle;
    brain.phase_since = now;
    brain.patrol_wait = now + 2.0;
    brain.lost_target = false;
}

/// A walk home that has got no closer (by 1 m) for [`RETURN_STUCK_S`], or has lasted [`RETURN_MAX_S`].
fn return_stalled(brain: &mut EnemyBrain, home_d: f32, now: f32) -> bool {
    let since = brain.phase_since;
    let (best, at) = match brain.ret {
        Some((s, best, at)) if s == since => (best, at),
        _ => (home_d, now),
    };
    let (best, at) = if home_d < best - 1.0 { (home_d, now) } else { (best, at) };
    brain.ret = Some((since, best, at));
    now - at > RETURN_STUCK_S.get() || now - since > RETURN_MAX_S.get()
}

/// How a stalled walk home ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WayHome {
    /// A dark wizard apparates home (HL's disapparate and apparate-in play on clients, as in combat).
    Apparate,
    /// Moved to the spawn point at once: nobody can see it, or the walk hit [`RETURN_MAX_S`].
    Snap,
    /// A player would see a body that cannot apparate vanish: it keeps walking.
    Walk,
}

fn way_home(can_apparate: bool, watched: bool, capped: bool) -> WayHome {
    match (can_apparate, watched, capped) {
        (true, ..) => WayHome::Apparate,
        (false, false, _) | (false, true, true) => WayHome::Snap,
        (false, true, false) => WayHome::Walk,
    }
}

/// The walk home has lasted [`RETURN_MAX_S`].
fn return_capped(brain: &EnemyBrain, now: f32) -> bool {
    now - brain.phase_since > RETURN_MAX_S.get()
}

/// Is any of `players` within sight range (`enemy.sight_m`) of the body at `body` or of its spawn point `home`?
fn watched(players: impl IntoIterator<Item = Vec3>, body: Vec3, home: Vec3) -> bool {
    let r = enemy_ai::SIGHT_M.get();
    players.into_iter().any(|p| p.distance(body) <= r || p.distance(home) <= r)
}

/// A dark wizard's stalled walk home: an apparate hop to its spawn point (the combat hop, no cast after), healed
/// as on arrival.
#[allow(clippy::too_many_arguments)]
fn apparate_home(brain: &mut EnemyBrain, cs: &mut CreatureState, st: &mut CombatState, vit: &mut Vitals, full: f32, now: f32, tick: u32) {
    let home = brain.home;
    start_hop(brain, cs, st, home, None, now, tick);
    brain.hops_left = 0;
    brain.path.clear();
    brain.search = None;
    brain.blocked_since = None;
    brain.ret = None;
    heal_home(brain, vit, full, now);
}

/// A stalled walk home ends as an arrival does: at the spawn point (moved by [`teleport_hops`]), healed.
fn put_home(brain: &mut EnemyBrain, vit: &mut Vitals, full: f32, now: f32) {
    brain.teleport = Some(brain.home + Vec3::Y * (FLOAT_HEIGHT + 0.05));
    brain.path.clear();
    brain.search = None;
    brain.blocked_since = None;
    brain.ret = None;
    heal_home(brain, vit, full, now);
}

/// Starts an apparate hop to `dest` (feet), with `then` cast on landing: HL's disapparate plays,
/// the body is untouchable until it has landed (dodge i-frames, honoured by every hit).
fn start_hop(brain: &mut EnemyBrain, cs: &mut CreatureState, st: &mut CombatState, dest: Vec3, then: Option<(Spell, bool, f32)>, now: f32, tick: u32) {
    let out = enemy_ai::APPARATE_OUT_S.get();
    brain.hop = Some(Hop { stage: HopStage::Out, until: now + out, dest, then, burrow: None });
    brain.goal = None;
    brain.cast = None;
    brain.counter = None;
    brain.pending = None;
    brain.swing = None;
    brain.protego_until = 0.0;
    cs.action = ACTION_APPARATE_OUT;
    cs.action_seq = cs.action_seq.wrapping_add(1);
    cs.windup_cs = 0;
    cs.flags &= CS_PERSIST;
    st.iframes_until = st.iframes_until.max(tick + shared::combat::ticks(out + enemy_ai::APPARATE_TRAVEL_S.get() + 0.4));
    st.protego = false;
}

/// A counter's cast leaves the wand after [`enemy_ai::COUNTER_WINDUP_S`], telegraphed like any
/// attack (red when the row is `UnblockableByPlayer`). No `CS_CAST`: the counter's own overlay
/// plays on a wand carrier (the wand cast itself comes with the spell).
#[allow(clippy::too_many_arguments)]
fn start_counter_cast(brain: &mut EnemyBrain, cs: &mut CreatureState, spell: Spell, red: bool, damage: f32, now: f32, dist: Option<f32>, action: u8) {
    let windup = enemy_ai::COUNTER_WINDUP_S.get();
    brain.counter = Some((now + windup, spell, red, damage));
    brain.pending = None;
    let flight = dist.map_or(0.0, |d| match spell.def().delivery {
        Delivery::Projectile { speed, .. } => d / speed.max(1.0),
        _ => 0.0,
    });
    cs.action = action;
    cs.action_seq = cs.action_seq.wrapping_add(1);
    cs.windup_cs = ((windup + flight) * 100.0).round().clamp(1.0, 255.0) as u8;
    cs.flags = if red { CS_UNBLOCKABLE } else { 0 } | (cs.flags & CS_PERSIST);
}

/// HL's escape breaks a juggle (levitated, knocked back, stunned by a blow) but not a bind
/// (petrified, frozen, transformed, cursed, imperiused, knocked out). True when it is free now.
fn break_juggle(st: &mut CombatState, tick: u32) -> bool {
    if [Status::KnockedOut, Status::Petrified, Status::Frozen, Status::Transformed, Status::Tortured, Status::Imperiused].iter().any(|s| st.has(*s, tick)) {
        return false;
    }
    st.stun_until = st.stun_until.min(tick);
    st.knock_until = st.knock_until.min(tick);
    if st.lifted(tick) || st.arrested(tick) {
        st.control_until = st.control_until.min(tick);
    }
    st.react_until = st.react_until.min(tick);
    !enemy_ai::incapacitated(st, tick)
}

/// One enemy spell into the M6 pipeline: the enemy's own wind-up / tickets are its tempo, so the
/// player-side mana and per-spell cooldown never refuse it (the cause of enemies "standing there":
/// a refused cast was silently counted as fired).
fn fire_cast(en: &mut Enemies, casts: &mut ServerCasts, cd: &mut Cooldowns, vit: &mut Vitals, e: Entity, from: Vec3, tp: Vec3, tv: Vec3, spell: Spell, d: &EnemyDef, tick: u32) {
    if !enemy_ai::legacy() {
        vit.mana = vit.mana.max(spell.def().mana + 1.0);
        cd.spell_ready[spell.index()] = 0;
        cd.global_ready = 0;
    }
    let dir = aim_cast(en, spell, from, tp, tv, d.aim_err_deg);
    casts.0.push((e, CastSpell { spell, cast_id: en.stats.casts.wrapping_add(1), aim_dir: dir, view_tick: tick, target: 0 }));
    en.stats.casts += 1;
}

/// An attack is over: hand the ticket back (its rest starts) and schedule the next decision
/// (HL `AttackExecuteCooldown*` with tickets, the enemy's tempo without).
fn finish_attack(en: &mut Enemies, brain: &mut EnemyBrain, board: &mut TicketBoard, d: &EnemyDef, e: Entity, now: f32, r: f32, tickets_on: bool) {
    if let Some((target, ticket)) = brain.ticket.take() {
        let t = en.data.ai.ticket(ticket).clone();
        board.release(target, e, &t, now, r);
    }
    brain.next_attack = if tickets_on {
        let pause = if en.rand() < d.ai.exec_cd_chance { d.ai.exec_cd_min + (d.ai.exec_cd_max - d.ai.exec_cd_min).max(0.0) * en.rand() } else { 0.0 };
        now + 0.3 + pause * brain.tempo_mul
    } else {
        now + d.tempo * brain.tempo_mul * (0.7 + 0.6 * en.rand())
    };
}

/// Apparate hops land: the body is moved to its new spot at once (while it is hidden). Apart from
/// `think`, whose `SpatialQuery` reads every `Position`.
fn teleport_hops(mut q: Query<(&mut EnemyBrain, &mut Position, &mut LinearVelocity)>) {
    for (mut brain, mut pos, mut lv) in &mut q {
        if let Some(to) = brain.teleport.take() {
            pos.0 = to;
            lv.0 = Vec3::ZERO;
        }
    }
}

/// Every frame: swings land on their hit frame, bodies steer toward their goal (a nav
/// detour when the straight line is blocked), face their target, defend.
fn act(
    time: Res<Time<Real>>,
    mut en: ResMut<Enemies>,
    mut melee: ResMut<MeleeHits>,
    mut cache: ResMut<nav::NavCache>,
    spatial: SpatialQuery,
    characters: Query<Entity, With<Character>>,
    targets: Query<&Position, With<Character>>,
    mut bodies: Query<(Entity, &Position, &mut PlayerInput, &mut EnemyBrain, &CombatState, &PlayerWorld, Option<&HitBody>)>,
    players: Query<(&Position, &PlayerWorld), With<ServerPlayer>>,
    instances: Res<DungeonInstances>,
    // Open-world dungeons: each dungeon's walkable grid apart from the Overland's (same raw
    // coordinates, different worlds).
    mut dungeon_nav: Local<HashMap<String, nav::NavCache>>,
    // HL combat AI: how a blow met its target (barks), and the server tick.
    (target_states, mut barks, timeline): (Query<(&CombatState, &Rotation), With<Character>>, ResMut<BarkQueue>, Res<LocalTimeline>),
) {
    let now = time.elapsed_secs();
    let tick = timeline.tick().0;
    let base_filter = SpatialQueryFilter::from_excluded_entities(characters.iter().collect::<Vec<_>>());
    let mut budget = 1500usize;
    // M08: an unloaded dungeon's grid goes with it (rebuilt on the next visit).
    dungeon_nav.retain(|k, _| instances.is_loaded(k));
    for (e, pos, mut input, mut brain, st, world, hb) in &mut bodies {
        let filter = base_filter.clone().with_mask(world_mask(world, &instances));
        let cache: &mut nav::NavCache = match world {
            PlayerWorld::Overland => &mut cache,
            PlayerWorld::Dungeon(k) => dungeon_nav.entry(k.clone()).or_default(),
        };
        let feet = pos.0 - Vec3::Y * FLOAT_HEIGHT;
        let mut next = PlayerInput { seq: input.seq, yaw: input.yaw, ..default() };
        let tempo = en.data.defs[brain.def].tempo;
        if brain.defeated_at.is_some() {
            if *input != next {
                next.seq = input.seq.wrapping_add(1);
                *input = next;
            }
            continue;
        }
        // Apparating (HL `ABL_DW_ApparateOut/In`): no input at all; `think` moves the body.
        if brain.hop.is_some() {
            if *input != next {
                next.seq = input.seq.wrapping_add(1);
                *input = next;
            }
            continue;
        }
        let tpos = brain.target.and_then(|t| targets.get(t).ok()).map(|p| p.0);
        // HL combat AI: crowd-controlled or getting up: no input at all; winding up a spell:
        // planted, facing the target.
        if brain.cc || now < brain.recover_until || (brain.cast.is_some() && tpos.is_some()) {
            if brain.cast.is_some()
                && !brain.cc
                && let Some(tp) = tpos
            {
                let f = (tp - pos.0).with_y(0.0);
                if f.length() > 0.1 {
                    next.yaw = f32::atan2(-f.x, -f.z);
                }
                next.aim = true;
            }
            next.protego = now < brain.protego_until && !brain.cc;
            if *input != next {
                next.seq = input.seq.wrapping_add(1);
                *input = next;
            }
            continue;
        }
        // A swing in progress: face, lunge, land on the hit frame.
        if let Some(mut sw) = brain.swing {
            let a = en.data.defs[brain.def].attacks[sw.attack].clone();
            if let (Some(tp), Some((reach, hit, _, lunge, shove))) = (tpos, a.strike.blow()) {
                let to = (tp - pos.0).with_y(0.0);
                next.yaw = f32::atan2(-to.x, -to.z);
                next.aim = true;
                // The lunge before the blow.
                if lunge > 2.5 && now < sw.hit_at && to.length() > reach * 0.5 {
                    next.move_dir = Vec2::Y;
                    next.sprint = true;
                }
                if !sw.landed && now >= sw.hit_at {
                    sw.landed = true;
                    let dist = tp.distance(pos.0);
                    let fwd = Quat::from_rotation_y(next.yaw) * Vec3::NEG_Z;
                    // A burrow's burst hits all round it.
                    let in_front = to.normalize_or_zero().dot(fwd) > 0.45 || dist < 1.2 || matches!(a.strike, Strike::Burrow { .. });
                    if dist <= reach + 0.6 && in_front {
                        if let Some(t) = brain.target {
                            // Group combat (docs/design/enemies.md): melee hits harder with more
                            // players fighting this body's volume. Casts keep their fixed,
                            // player-equivalent damage (`CastSpell` carries no multiplier) — a
                            // documented gap.
                            // A goblin mage's buff (HL `NpcDamageBuff`, `enemy.goblin_buff_dmg_mul`).
                            let buff = if brain.buff_until > now { enemy_ai::GOBLIN_BUFF_DMG_MUL.get() } else { 1.0 };
                            melee.0.push(MeleeHit { attacker: e, target: t, damage: a.damage * brain.dmg_mul * buff, unblockable: a.unblockable, shove, origin: None });
                            en.stats.melee_landed += 1;
                            // How it met the target (HL's remarks): blocked, rolled out of, or landed.
                            if let Ok((ts, trot)) = target_states.get(t) {
                                let facing = trot.0 * Vec3::NEG_Z;
                                if ts.protego && !a.unblockable && facing.dot(-to.normalize_or_zero()) > 0.0 {
                                    barks.push(e, Bark::Blocked);
                                } else if ts.iframes_until > tick {
                                    barks.push(e, Bark::PlayerDodged);
                                } else if en.rand() < 0.5 {
                                    barks.push(e, Bark::PlayerHurt);
                                }
                            }
                        }
                    } else {
                        debug!("enemy swing missed ({dist:.1} m, {hit:.2} s)");
                        if en.rand() < 0.5 {
                            barks.push(e, Bark::AttackFail);
                        }
                    }
                }
            }
            brain.swing = Some(sw);
            if now >= sw.end_at {
                brain.swing = None;
                brain.next_attack = now + tempo * brain.tempo_mul * (0.5 + 0.5 * en.rand());
            }
        } else if let Some((goal, gait)) = brain.goal {
            let flat = (goal - feet).with_y(0.0);
            if flat.length() > 0.6 {
                // Straight if clear, else along a nav detour.
                let mut aim_at = goal;
                // No floor ahead (`enemy.ledge_drop_m`): stand at the edge until a detour is found.
                let mut edge = false;
                if !brain.path.is_empty() && brain.wp < brain.path.len() {
                    let wp = brain.path[brain.wp];
                    if (wp - feet).with_y(0.0).length() < 0.8 {
                        brain.wp += 1;
                    }
                    if let Some(&wp) = brain.path.get(brain.wp) {
                        aim_at = wp;
                    } else {
                        brain.path.clear();
                    }
                } else {
                    let probe = Collider::sphere(0.3);
                    let dir = Dir3::new(flat).unwrap_or(Dir3::NEG_Z);
                    let wall = spatial
                        .cast_shape(&probe, feet + Vec3::Y * 0.9, Quat::IDENTITY, dir, &ShapeCastConfig::from_max_distance(flat.length().min(3.0)), &filter)
                        .is_some();
                    let drop = LEDGE_DROP_M.get();
                    edge = drop > 0.0 && !floor_ahead(|from, max| spatial.cast_ray(from, Dir3::NEG_Y, max, true, &filter).map(|h| (h.distance, h.normal.y.abs())), feet, *dir, drop);
                    let blocked = wall || edge;
                    if blocked {
                        let since = *brain.blocked_since.get_or_insert(now);
                        if now - since > 0.6 && brain.search.is_none() {
                            brain.search = Some(nav::Search::new(feet, goal));
                        }
                    } else {
                        brain.blocked_since = None;
                    }
                }
                if let Some(search) = brain.search.as_mut()
                    && budget > 0
                {
                    let before = search.expansions;
                    let done = search.step(cache, &spatial, &filter, budget.min(600));
                    budget = budget.saturating_sub((search.expansions - before).max(1));
                    if let Some(p) = done {
                        brain.path = p.points;
                        brain.wp = 0;
                        brain.search = None;
                        brain.blocked_since = None;
                    }
                }
                let to = (aim_at - feet).with_y(0.0);
                let move_yaw = f32::atan2(-to.x, -to.z);
                next.walk = gait == Gait::Walk;
                next.sprint = gait == Gait::Sprint;
                if let Some(face) = brain.face {
                    // Strafing: face the target, move in world space.
                    let f = (face - pos.0).with_y(0.0);
                    let yaw = f32::atan2(-f.x, -f.z);
                    let local = Quat::from_rotation_y(-yaw) * to.normalize_or_zero();
                    next.yaw = yaw;
                    next.move_dir = Vec2::new(local.x, -local.z);
                    next.aim = true;
                } else {
                    next.yaw = move_yaw;
                    next.move_dir = Vec2::Y;
                }
                if edge && brain.path.is_empty() {
                    next.move_dir = Vec2::ZERO;
                }
            } else {
                brain.goal = None;
                brain.path.clear();
            }
        } else if let Some(face) = brain.face.or(tpos) {
            let f = (face - pos.0).with_y(0.0);
            if f.length() > 0.1 && matches!(brain.phase, Phase::Alert | Phase::Engage) {
                next.yaw = f32::atan2(-f.x, -f.z);
                next.aim = true;
            }
        }
        // A shielded enemy keeps its coloured shield raised through a fight (down while it
        // swings); a break (the shield dropped under us) keeps it down for HL's recover time.
        let (shield, recover) = {
            let d = &en.data.defs[brain.def];
            (d.shield, d.shield_recover)
        };
        let mut shield_up = false;
        if shield != 0 {
            if brain.shield_wanted && !st.protego && now - brain.shield_since > 0.3 {
                brain.shield_down_until = now + recover;
                info!("enemy {}: shield broken; down for {recover:.0} s", e);
            }
            shield_up = brain.phase == Phase::Engage && brain.swing.is_none() && brain.pending.is_none() && now >= brain.shield_down_until;
            if shield_up && !brain.shield_wanted {
                brain.shield_since = now;
            }
            brain.shield_wanted = shield_up;
        }
        next.protego = now < brain.protego_until || shield_up;
        next.dodge = now < brain.dodge_until;
        if now < brain.protego_until {
            if let Some(tp) = tpos {
                let f = (tp - pos.0).with_y(0.0);
                next.yaw = f32::atan2(-f.x, -f.z);
            }
            next.move_dir = Vec2::ZERO;
        }
        // Gameplay v8: never steer into a player's capsule (enemy.standoff_m).
        let keep = standoff(hb.map_or(shared::movement::CAPSULE_RADIUS, |h| h.radius));
        next.move_dir = keep_off(pos.0, next.yaw, next.move_dir, keep, players.iter().filter(|(_, w)| *w == world).map(|(p, _)| p.0));
        if *input != next {
            next.seq = input.seq.wrapping_add(1);
            *input = next;
        }
    }
}

/// A body falling faster than this (m/s down) is in a fall ([`fall_step`]); a walk down a steep slope stays under it.
const FALL_SPEED: f32 = 7.0;

/// One think of a body's fall: `start` is the feet height where its current fall began, `prev_y` its feet height at
/// the last think, `y` now, `vy` its vertical speed. Returns the fall's new start and, when a fall deeper than `max`
/// just ended (0 = off), its depth.
fn fall_step(start: Option<f32>, prev_y: f32, y: f32, vy: f32, max: f32) -> (Option<f32>, Option<f32>) {
    if vy < -FALL_SPEED {
        return (Some(start.unwrap_or(prev_y)), None);
    }
    match start {
        Some(s) if max > 0.0 && s - y > max => (None, Some(s - y)),
        _ => (None, None),
    }
}

/// How far ahead of its feet a walking body looks for floor ([`floor_ahead`], m).
const LEDGE_LOOK_M: f32 = 1.0;

/// Whether the step [`LEDGE_LOOK_M`] ahead of `feet` along `dir` (flat, unit) has floor within `max_drop` below it:
/// `down(from, max)` is the first surface straight down (distance, |normal.y|). A start inside a solid (a wall or
/// rock ahead) counts as floor: the wall check deals with it. Only a walkable surface counts: a steep slope into a pit
/// does not.
fn floor_ahead(down: impl Fn(Vec3, f32) -> Option<(f32, f32)>, feet: Vec3, dir: Vec3, max_drop: f32) -> bool {
    let lift = 0.6;
    match down(feet + dir * LEDGE_LOOK_M + Vec3::Y * lift, lift + max_drop) {
        Some((d, _)) if d <= 1e-4 => true,
        Some((_, n)) => n >= shared::movement::WALKABLE_NORMAL_Y,
        None => false,
    }
}

/// Centre-to-centre distance an enemy of capsule radius `radius` keeps from a player.
fn standoff(radius: f32) -> f32 {
    radius + shared::movement::CAPSULE_RADIUS + STANDOFF_M.get()
}

/// `move_dir` (local to `yaw`, as `PlayerInput`) minus any part heading into a player closer
/// than `keep` (flat); unchanged otherwise.
fn keep_off(pos: Vec3, yaw: f32, move_dir: Vec2, keep: f32, players: impl Iterator<Item = Vec3>) -> Vec2 {
    if move_dir == Vec2::ZERO {
        return move_dir;
    }
    let rot = Quat::from_rotation_y(yaw);
    let mv = rot * Vec3::new(move_dir.x, 0.0, -move_dir.y);
    let mut w = mv;
    for pp in players {
        let to = (pp - pos).with_y(0.0);
        let d = to.length();
        if d < keep && d > 1e-3 && (pp.y - pos.y).abs() < 3.0 {
            let into = w.dot(to / d);
            if into > 0.0 {
                w -= to / d * into;
            }
        }
    }
    if w == mv {
        return move_dir;
    }
    let local = rot.inverse() * w;
    Vec2::new(local.x, -local.z)
}

/// Interest rooms follow each creature's region (like players').
fn creature_rooms(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    settings: Res<ServerSettings>,
    rooms: Res<CellRooms>,
    mut q: Query<(Entity, &Position, &mut EnemyBrain, &PlayerWorld)>,
) {
    let Some(w) = &settings.world else { return };
    if time.elapsed_secs() < *next {
        return;
    }
    *next = time.elapsed_secs() + 0.5;
    for (e, pos, mut brain, world) in &mut q {
        // Dungeon-world creatures keep the one shared-instance room `spawn_enemy` gave them (no
        // per-cell subdivision inside a dungeon, unlike the Overland); re-deriving a cell from
        // raw position here would otherwise bounce them onto an Overland room every 0.5 s, since a
        // dungeon's local frame overlaps the Overland's own coordinates (docs/design/dungeons.md
        // §3) — found while wiring M4b dungeon enemies.
        if !matches!(world, PlayerWorld::Overland) {
            continue;
        }
        let cell = w.cell_at(pos.0 - Vec3::Y * FLOAT_HEIGHT);
        if cell != brain.cell {
            brain.cell = cell;
            commands.entity(e).insert(rooms.player_rooms(cell));
        }
    }
}

fn commands_in(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut cmds: ResMut<EnemyCommands>,
    mut en: ResMut<Enemies>,
    settings: Res<ServerSettings>,
    rooms: Res<CellRooms>,
    spatial: SpatialQuery,
    characters: Query<Entity, With<Character>>,
    players: Query<(&PlayerName, &Position, &PlayerWorld, &PlayerInput), With<ServerPlayer>>,
    bodies: Query<(&PlayerName, &Position, &EnemyBrain, &Vitals)>,
    instances: Res<DungeonInstances>,
    mut dungeon_rooms: ResMut<DungeonRooms>,
    mut alloc: ResMut<RoomAllocator>,
    mut dbg: ResMut<DebugOps>,
    brain_ents: Query<Entity, With<EnemyBrain>>,
) {
    for line in std::mem::take(&mut cmds.0) {
        let w: Vec<&str> = line.split_whitespace().collect();
        match w.first().copied() {
            // Test-harness commands (docs/design/enemies.md §10, scratchpad/enemies/): one enemy
            // at a time, a player who can't die, bosses pushed below the enrage line.
            // `/killenemies`: despawn every enemy body and park every volume so none re-wakes.
            Some("/killenemies") => {
                let n = brain_ents.iter().count();
                for e in &brain_ents {
                    commands.entity(e).despawn();
                }
                let (now, respawn) = (time.elapsed_secs(), RESPAWN_S.get());
                for s in &mut en.spawners {
                    s.bodies.clear();
                    s.pending.clear();
                    s.defeated = s.defeated.max(1);
                    s.state = SpawnState::Cleared { until: now + respawn };
                }
                println!("killed {n} enemy bodies; all volumes parked for {respawn:.0} s");
            }
            // `/hurt <fraction of max hp> [name substring]`: sets matching enemies' hp.
            Some("/hurt") => {
                let Some(frac) = w.get(1).and_then(|s| s.parse::<f32>().ok()) else {
                    println!("usage: /hurt <hp fraction 0..1> [enemy name substring]");
                    continue;
                };
                dbg.0.push(DebugOp::Hurt(frac.clamp(0.0, 1.0), w.get(2).map(|s| s.to_ascii_lowercase())));
            }
            // `/enemygod <player> [on|off]`: keeps a player's hp/mana full (so a test fight can't KO them).
            Some("/enemygod") => {
                let Some(name) = w.get(1) else {
                    println!("usage: /enemygod <player> [on|off]");
                    continue;
                };
                dbg.0.push(DebugOp::God(name.to_ascii_lowercase(), w.get(2).is_none_or(|s| *s != "off")));
            }
            // rc159 (test tooling, dungeon-clear measurement): `/enemies volumes <dungeon world key>`: every spawn volume
            // of that dungeon, one `volume` line each (index, centre, state, members), for a scripted clear's route.
            Some("/enemies") if w.get(1) == Some(&"volumes") => {
                let Some(key) = w.get(2) else {
                    println!("usage: /enemies volumes <dungeon world key>");
                    continue;
                };
                let mut n = 0;
                for (i, s) in en.spawners.iter().enumerate().filter(|(_, s)| matches!(&s.world, PlayerWorld::Dungeon(k) if k.eq_ignore_ascii_case(key))) {
                    let who: Vec<String> = s.members.iter().map(|(d, a, b)| format!("{}x{a}-{b}", en.data.defs[*d].id)).collect();
                    let state = match s.state {
                        SpawnState::Cleared { .. } => "cleared",
                        _ if s.bodies.is_empty() => "idle",
                        _ => "awake",
                    };
                    println!("volume {i} {:.2} {:.2} {:.2} {state} bodies {} defeated {} boss {} {} [{}]", s.center.x, s.center.y, s.center.z, s.bodies.len(), s.defeated, s.boss, s.name, who.join(","));
                    n += 1;
                }
                println!("volumes {key}: {n}");
            }
            Some("/enemies") => {
                let near = players.iter().next().map(|p| p.1.0);
                println!("{} enemy types, {} spawn volumes, {} bodies:", en.data.defs.len(), en.spawners.len(), bodies.iter().count());
                for (n, p, b, v) in &bodies {
                    println!("  {:<24} {:?} hp {:.0} at ({:.1}, {:.1}, {:.1}) [{}]", n.0, b.phase, v.hp, p.x, p.y - FLOAT_HEIGHT, p.z, en.spawners[b.spawner].name);
                }
                if let Some(me) = near {
                    let mut v: Vec<(f32, usize)> = en.spawners.iter().enumerate().map(|(i, s)| (s.center.distance(me), i)).collect();
                    v.sort_by(|a, b| a.0.total_cmp(&b.0));
                    println!("nearest spawn volumes:");
                    for (dist, i) in v.into_iter().take(8) {
                        let s = &en.spawners[i];
                        let who: Vec<String> = s.members.iter().map(|(d, a, b)| format!("{} x{a}-{b}", en.data.defs[*d].id)).collect();
                        let camp = s.camp.as_ref().map(|c| format!(" [camp {}]", c.name)).unwrap_or_default();
                        println!("  {dist:>6.0} m  {} / {}{camp} at ({:.1}, {:.1}, {:.1}) {:?}: {}", s.level, s.name, s.center.x, s.center.y, s.center.z, s.state, who.join(", "));
                    }
                }
            }
            // `/spawn <enemy id> [n] [player]`: a test group 12 m in front of a player.
            Some("/spawn") => {
                let Some(id) = w.get(1) else {
                    println!("usage: /spawn <EnemyID> [count] [player]");
                    continue;
                };
                let Some(def) = en.data.by_id.get(*id).copied().or_else(|| en.data.defs.iter().position(|d| d.id.eq_ignore_ascii_case(id))) else {
                    println!("/spawn: no enemy type {id} with art (have: {})", en.data.defs.iter().map(|d| d.id.as_str()).collect::<Vec<_>>().join(", "));
                    continue;
                };
                let n: usize = w.get(2).and_then(|s| s.parse().ok()).unwrap_or(1);
                let filter = SpatialQueryFilter::from_excluded_entities(characters.iter().collect::<Vec<_>>());
                // OpenHL patch (economy Stage C, `crate::vivarium` poacher raids): `at:<x>,<y>,<z>` in place
                // of the player puts the group at that Overland point (feet, Bevy space).
                let at: Option<Vec3> = w.get(3).and_then(|s| s.strip_prefix("at:")).and_then(|s| {
                    let v: Vec<f32> = s.split(',').filter_map(|x| x.trim().parse().ok()).collect();
                    (v.len() == 3).then(|| Vec3::new(v[0], v[1], v[2]))
                });
                let (world, center, anchor) = match at {
                    Some(p) => (PlayerWorld::Overland, p, None),
                    None => {
                        let Some((_, me, world, input)) = w.get(3).and_then(|n| players.iter().find(|p| p.0.0.eq_ignore_ascii_case(n))).or_else(|| players.iter().next()) else {
                            println!("/spawn: no player");
                            continue;
                        };
                        // 4th arg: distance in metres (default 12) — a close fixed offset frames a screenshot.
                        // With a distance given the group goes straight ahead along the player's CAMERA yaw
                        // (`PlayerInput::yaw`, which is what a third-person camera behind them looks along —
                        // the body's own `Rotation` follows movement, not the camera, and put enemies 90 degrees
                        // off the shot in enemies-4); without one, 12 m along -z as before.
                        let dist: Option<f32> = w.get(4).and_then(|s| s.parse().ok());
                        let ahead = match dist {
                            Some(d) => (Quat::from_rotation_y(input.yaw) * Vec3::NEG_Z) * d,
                            None => Vec3::new(0.0, 0.0, -12.0),
                        };
                        let feet = me.0 - Vec3::Y * FLOAT_HEIGHT;
                        (world.clone(), feet + ahead, Some(feet))
                    }
                };
                // rc147: beside a player, the group walks out from their feet over walkable floor (`walk_out`);
                // `OPENHL_SPAWN_WALK=0`: the point ahead snapped from 5 m above, as rc146.
                let world_filter = filter.clone().with_mask(world_mask(&world, &instances));
                let down = |from: Vec3, max: f32| spatial.cast_ray(from, Dir3::NEG_Y, max, true, &world_filter).map(|h| (h.distance, h.normal.y.abs()));
                let clear = |a: Vec3, b: Vec3| nav::passable(&spatial, &world_filter, a, b);
                let walked = anchor.filter(|_| env_on("OPENHL_SPAWN_WALK")).and_then(|feet| walk_out(down, clear, feet, center));
                let center = walked.unwrap_or(center);
                // A one-off spawner for the group (never respawns), in whichever world the target
                // player is currently in (M4b dungeon enemies: `/spawn` from inside a dungeon
                // spawns there, not back in the Overland).
                let sp = en.spawners.len();
                en.spawners.push(Spawner {
                    name: format!("console spawn {}", sp),
                    level: "console".into(),
                    world,
                    center,
                    half: Vec2::splat(3.0),
                    half_y: 0.0,
                    yaw: 0.0,
                    wake_m: 0.0,
                    members: vec![],
                    state: SpawnState::Active { since: time.elapsed_secs(), empty_since: None },
                    bodies: vec![],
                    pending: vec![],
                    defeated: 0,
                    // A `/spawn` test group is never group-scaled (predictable numbers to test against).
                    group_mul: 1.0,
                    dmg_mul: None,
                    boss: false,
                    camp: None,
                    foe: None,
                    placed: None,
                    champion: false,
                });
                // Combat (2026-10-30): a member with no ground loaded under it yet waits as a volume's do
                // (placed in the spawner's 3 m square once it loads) instead of falling through the
                // world; `OPENHL_SPAWN_WAIT_GROUND=0`: spawned where it is, as before.
                static WAIT_GROUND: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
                let wait_ground = *WAIT_GROUND.get_or_init(|| !std::env::var("OPENHL_SPAWN_WAIT_GROUND").is_ok_and(|v| v.trim() == "0"));
                let mut waiting = 0;
                for k in 0..n {
                    let a = k as f32 * 2.4;
                    let p = center + Vec3::new(a.cos(), 0.0, a.sin()) * (1.5 * k as f32).min(4.0);
                    let walked_feet = walked.and_then(|c| walk_out(down, clear, c, p));
                    let feet = match walked_feet {
                        Some(f) => f,
                        None => match nav::snap_to_ground(&spatial, &world_filter, p, 5.0) {
                            Some(f) => f,
                            None if wait_ground => {
                                en.spawners[sp].pending.push(def);
                                waiting += 1;
                                continue;
                            }
                            None => p,
                        },
                    };
                    let e = spawn_enemy(&mut commands, &mut en, &rooms, &settings, &instances, &mut dungeon_rooms, &mut alloc, def, sp, feet, time.elapsed_secs());
                    en.spawners[sp].bodies.push(e);
                }
                println!("spawned {n} x {id}{}", if waiting > 0 { format!(" ({waiting} waiting for the ground to load)") } else { String::new() });
            }
            _ => {}
        }
    }
}

fn log_enemies(time: Res<Time<Real>>, mut next: Local<f32>, mut en: ResMut<Enemies>, loot: Res<LootDrops>, bodies: Query<&EnemyBrain>) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 10.0;
    let mut by_phase: HashMap<String, u32> = HashMap::new();
    for b in &bodies {
        *by_phase.entry(format!("{:?}", b.phase)).or_default() += 1;
    }
    if bodies.is_empty() && en.stats.spawned == 0 {
        return;
    }
    let active = en.spawners.iter().filter(|s| matches!(s.state, SpawnState::Active { .. })).count();
    let s = &en.stats;
    let mut phases: Vec<_> = by_phase.into_iter().collect();
    phases.sort();
    info!(
        "enemies: {} bodies {:?} | volumes active {active} (woken {} slept {}) | spawned {} removed {} | engagements {} casts {} swings {} melee hits {} | defeats {} flees {} returns {} | protego {} dodges {} | counters {} escapes {} apparates {} buffs {} summons {} hatched {} | think cpu mean {:.2} ms max {:.2} ms",
        bodies.iter().count(),
        phases,
        s.wakes,
        s.sleeps,
        s.spawned,
        s.despawned,
        s.engagements,
        s.casts,
        s.swings,
        s.melee_landed,
        s.defeats,
        s.flees,
        s.returns,
        s.protegos,
        s.dodges,
        s.counters,
        s.escapes,
        s.apparates,
        s.buffs,
        s.summons,
        s.hatched,
        if s.think_runs > 0 { s.think_ms / s.think_runs as f32 } else { 0.0 },
        s.think_ms_max,
    );
    if let Some(line) = loot_line(&loot) {
        info!("{line}");
    }
    en.stats.think_ms_max = 0.0;
}

/// rc155: the loot hook's periodic line. The drops are the kills' log since start (`inventory::drain_enemy_loot` gives
/// each to its taker as it lands); rc154 said "waiting for a consumer" of drops already in the players' bags.
fn loot_line(loot: &LootDrops) -> Option<String> {
    let l = loot.0.last()?;
    Some(format!("loot hook: {} enemy drop(s) since start; latest {} -> {:?} at ({:.1}, {:.1}, {:.1}) credit {:#x}", loot.0.len(), l.enemy, l.items, l.feet.x, l.feet.y, l.feet.z, l.credit))
}

#[cfg(test)]
#[path = "enemies_ground.rs"]
mod ground;

#[cfg(test)]
mod god_tests {
    use super::*;

    /// rc155: the loot hook's line counts the kills' drops; it never says they wait (they are in the bags).
    #[test]
    fn the_loot_line_does_not_say_the_drops_wait() {
        assert_eq!(loot_line(&LootDrops::default()), None);
        let d = LootDrop { enemy: "SpiderWoodlouse".into(), kind: String::new(), level: 1, items: vec!["Spider_Fang".into()], feet: Vec3::new(1.0, 2.0, 3.0), credit: 0x10, instance: 7, world: PlayerWorld::Overland };
        let l = loot_line(&LootDrops(vec![d.clone(), d])).unwrap();
        assert_eq!(l, "loot hook: 2 enemy drop(s) since start; latest SpiderWoodlouse -> [\"Spider_Fang\"] at (1.0, 2.0, 3.0) credit 0x10");
        assert!(!l.contains("waiting"));
    }

    /// B0001: `/enemygod`'s system (which now also writes the player's `CombatState`) initialises.
    #[test]
    fn debug_ops_initialises() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(debug_ops);
        s.initialize(&mut w);
    }
}

#[cfg(test)]
mod standoff_tests {
    use super::*;

    /// Gameplay v8: an enemy never steers into a player's capsule; motion away or past is kept.
    #[test]
    fn keep_off_removes_motion_into_players() {
        let me = Vec3::ZERO;
        let player = Vec3::new(0.0, 0.0, -1.0); // straight ahead at yaw 0
        let keep = 1.2;
        assert_eq!(keep_off(me, 0.0, Vec2::Y, keep, [player].into_iter()).length(), 0.0, "straight in");
        assert_eq!(keep_off(me, 0.0, -Vec2::Y, keep, [player].into_iter()), -Vec2::Y, "backing off");
        assert_eq!(keep_off(me, 0.0, Vec2::Y, keep, [Vec3::new(0.0, 0.0, -2.0)].into_iter()), Vec2::Y, "outside keep");
        let diag = keep_off(me, 0.0, Vec2::new(1.0, 1.0), keep, [player].into_iter());
        assert!(diag.abs_diff_eq(Vec2::new(1.0, 0.0), 1e-5), "slides sideways: {diag}");
        // Turned 90° left (facing -X), the player at -X: forward is into it.
        let left = keep_off(me, std::f32::consts::FRAC_PI_2, Vec2::Y, keep, [Vec3::new(-1.0, 0.0, 0.0)].into_iter());
        assert!(left.length() < 1e-5, "{left}");
    }

    /// `act` (now reading players' positions) initialises in a World.
    #[test]
    fn act_initialises() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(act);
        s.initialize(&mut w);
    }

    /// `think` (HL combat AI: tickets, barks, KO messages, cooldowns) initialises in a World.
    #[test]
    fn think_initialises() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(think);
        s.initialize(&mut w);
    }
}

/// rc147: a `/spawn` group beside a player in GobMine_Dungeon_06 fell through the mine (spawned 6 m ahead of the
/// arrival, over a hole, snapped from 5 m above onto the tunnel's roof or a ledge) and no client saw it.
#[cfg(test)]
mod spawn_walk_tests {
    use super::*;

    /// A mine tunnel: floor at y 0 from z +2 to z -4 (a hole beyond), a roof 3 m up whose top face is at 4 m
    /// (the rock above), a wall across the tunnel at z -9 when `wall`.
    fn mine(hole_at: f32) -> impl Fn(Vec3, f32) -> Option<(f32, f32)> + Copy {
        move |from: Vec3, max: f32| {
            let mut hits = vec![];
            if from.y > 4.0 {
                hits.push(from.y - 4.0); // the roof's top face, from in the rock
            }
            if from.y > 0.0 && from.z >= hole_at && from.z <= 2.0 {
                hits.push(from.y);
            }
            hits.into_iter().filter(|d| *d <= max).min_by(f32::total_cmp).map(|d| (d, 1.0))
        }
    }

    /// Cachecheck (Cav_Dungeon_06): spiders chasing the player walked straight into a pit and fell 14 m to the level
    /// below. A body stops where the step ahead has no floor within `enemy.ledge_drop_m`.
    #[test]
    fn a_body_does_not_walk_off_an_edge() {
        // Floor at y 0 from z +2 to z -4, a hole beyond; the level below 14 m down everywhere.
        let pit = |from: Vec3, max: f32| {
            let floor = if from.z >= -4.0 && from.z <= 2.0 { 0.0 } else { -14.0 };
            let d = from.y - floor;
            (d >= 0.0 && d <= max).then_some((d, 1.0))
        };
        let fwd = Vec3::NEG_Z;
        assert!(floor_ahead(pit, Vec3::ZERO, fwd, 3.0), "the floor goes on");
        assert!(!floor_ahead(pit, Vec3::new(0.0, 0.0, -3.5), fwd, 3.0), "the pit's edge: stop");
        assert!(floor_ahead(pit, Vec3::new(0.0, 0.0, -3.5), fwd, 20.0), "a drop allowed that deep");
        // A 2 m step down, a wall ahead (the ray starts in it), a sheer face.
        let step = |from: Vec3, max: f32| {
            let d = from.y + if from.z < -1.0 { 2.0 } else { 0.0 };
            (d <= max).then_some((d, 1.0))
        };
        assert!(floor_ahead(step, Vec3::ZERO, fwd, 3.0), "a step down within reach");
        assert!(floor_ahead(|_: Vec3, _: f32| Some((0.0, 0.0)), Vec3::ZERO, fwd, 3.0), "in a wall: the wall check's");
        assert!(!floor_ahead(|from: Vec3, _: f32| Some((from.y, 0.1)), Vec3::ZERO, fwd, 3.0), "a sheer face is no floor");
        assert!(!floor_ahead(|from: Vec3, _: f32| Some((from.y, 0.5)), Vec3::ZERO, fwd, 3.0), "too steep to walk");
        assert!(LEDGE_DROP_M.get() == 0.0 && FALL_RESET_M.get() > 0.0, "the guard is opt-in; the fall reset is on");
    }

    /// The other half: a body that falls anyway (a slide, a knock-back) is put back at its spawn point on landing.
    #[test]
    fn a_long_fall_ends_at_the_spawn_point() {
        let max = 4.0;
        // Walking down a slope: never a fall.
        assert_eq!(fall_step(None, 0.0, -0.4, -4.0, max), (None, None));
        // A 14 m drop: the start is where it left the floor; it ends when it lands.
        let (s, f) = fall_step(None, 0.0, -0.9, -9.0, max);
        assert_eq!((s, f), (Some(0.0), None));
        let (s, f) = fall_step(s, -0.9, -8.0, -15.0, max);
        assert_eq!((s, f), (Some(0.0), None));
        assert_eq!(fall_step(s, -8.0, -14.0, 0.0, max), (None, Some(14.0)));
        // A short hop down a step: no reset.
        assert_eq!(fall_step(Some(0.0), -2.0, -2.5, 0.0, max), (None, None));
        // Off: never.
        assert_eq!(fall_step(Some(0.0), -8.0, -14.0, 0.0, 0.0), (None, None));
        assert!(FALL_RESET_M.get() > 0.0, "default on");
    }

    #[test]
    fn a_spawn_beside_a_player_walks_out_over_the_floor() {
        let feet = Vec3::ZERO;
        let want = Vec3::new(0.0, 0.0, -6.0);
        let open = |_: Vec3, _: Vec3| true;
        // The rc146 rule: snapped from 5 m above the point ahead (`nav::snap_to_ground`'s first start) lands on the roof.
        let down = mine(-4.0);
        let from = want + Vec3::Y * 5.0;
        assert_eq!(down(from, 10.0).map(|(d, _)| from.y - d), Some(4.0));
        // Walked out: on the floor, stopped before the hole at z -4.
        assert_eq!(walk_out(down, open, feet, want), Some(Vec3::new(0.0, 0.0, -4.0)));
        // A whole floor: the full distance.
        assert_eq!(walk_out(mine(-50.0), open, feet, want), Some(want));
        // A wall (nav::passable false) past z -2: stops in front of it.
        assert_eq!(walk_out(mine(-50.0), |_: Vec3, b: Vec3| b.z > -2.5, feet, want), Some(Vec3::new(0.0, 0.0, -2.0)));
        // A hole right in front: the player's own feet.
        assert_eq!(walk_out(mine(-0.5), open, feet, want), Some(feet));
        // No floor under the player (a flyer, ground not in): no walk, the old rule decides.
        assert_eq!(walk_out(mine(-4.0), open, Vec3::new(0.0, 10.0, 0.0), want), None);
        // Stairs up (0.3 m a metre) are walked; a 2 m drop is not.
        let stairs = |from: Vec3, max: f32| {
            let y = (-from.z).max(0.0).floor() * 0.3;
            (from.y > y && from.y - y <= max).then_some((from.y - y, 1.0))
        };
        assert!(walk_out(stairs, open, feet, want).is_some_and(|p| (p.z + 6.0).abs() < 1e-4 && (p.y - 1.8).abs() < 1e-4));
        let ledge = |from: Vec3, max: f32| {
            let y = if from.z < -3.0 { -2.0 } else { 0.0 };
            (from.y > y && from.y - y <= max).then_some((from.y - y, 1.0))
        };
        assert_eq!(walk_out(ledge, open, feet, want), Some(Vec3::new(0.0, 0.0, -3.0)));
        // Steep ground (|normal.y| under HL's walkable limit) is not stood on.
        let steep = |from: Vec3, max: f32| (from.y > 0.0 && from.y <= max).then_some((from.y, if from.z < -1.5 { 0.3 } else { 1.0 }));
        assert_eq!(walk_out(steep, open, feet, want), Some(Vec3::new(0.0, 0.0, -1.0)));
    }

    /// `commands_in` (now walking the group out) initialises in a World.
    #[test]
    fn commands_in_initialises() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(commands_in);
        s.initialize(&mut w);
    }
}

#[cfg(test)]
mod ai_tests {
    use super::*;

    fn cand(faction: Option<Faction>, id: u64, master: Option<u64>) -> Candidate {
        (Entity::from_bits(1 << 32 | id), Vec3::ZERO, Vec3::ZERO, faction, id, PlayerWorld::Overland, 0, master)
    }

    /// Target choice, including the spell agent's Imperius: a thrall fights creatures for its
    /// master, never the master; everyone else may turn on the thrall.
    #[test]
    fn targets_respect_imperius() {
        let player = cand(None, 7, None);
        let wolf = cand(Some(Faction::Beasts), 20, None);
        let ally = cand(Some(Faction::DarkWizards), 21, None);
        let thrall = cand(Some(Faction::DarkWizards), 22, Some(7));
        assert!(may_target(Faction::DarkWizards, None, &player));
        assert!(may_target(Faction::DarkWizards, None, &wolf));
        assert!(!may_target(Faction::DarkWizards, None, &ally));
        assert!(may_target(Faction::DarkWizards, None, &thrall), "an imperiused ally is fair game");
        assert!(!may_target(Faction::DarkWizards, Some(7), &player), "never the master");
        assert!(may_target(Faction::DarkWizards, Some(7), &ally), "a thrall fights its own side");
        assert!(!may_target(Faction::DarkWizards, Some(7), &cand(Some(Faction::Goblins), 23, Some(7))), "nor the master's other thralls");
        assert!(!may_target(Faction::DarkWizards, Some(7), &cand(None, 8, None)), "a thrall leaves other players alone");
    }

    fn atk(id: &str, strike: Strike) -> AttackDef {
        AttackDef { id: id.into(), strike, damage: 1.0, min_m: 0.0, max_m: 10.0, approach: (1.0, 2.0), weight: 1.0, unblockable: false, anim: 0, ticket: 0, cond: TicketCond::None }
    }

    fn def(kind: &'static str, attacks: Vec<AttackDef>) -> EnemyDef {
        EnemyDef {
            id: "X".into(),
            name: "X".into(),
            kind,
            faction: Faction::DarkWizards,
            level: 1,
            max_hp: 50.0,
            aggro_m: 18.0,
            aim_err_deg: 4.0,
            tempo: 2.0,
            flee_chance: 0.0,
            defends: true,
            shield: 0,
            shield_recover: 3.0,
            shield_deflects: 4,
            gaits: GaitSpeeds { walk: 1.0, jog: 3.0, sprint: 5.0 },
            hit: HitBody::default(),
            attacks,
            drops: vec![],
            variants: 1,
            ai: enemy_ai::Profile::default(),
            counters: vec![],
            apparate_attack: false,
            mesh: None,
        }
    }

    /// HL's 2026-10-15 rows: the mage's buff, the acromantula's summon (and its overlays in
    /// `acromantula.ron` order), the hatchlings, and counters kept out of the attack table.
    #[test]
    fn new_hl_attacks_map() {
        assert_eq!(strike_of("goblin_mage", "Goblin_Attack_Buff"), Some((Strike::Buff, 0)));
        assert_eq!(strike_of("goblin_melee", "Goblin_Attack_Buff"), None, "only the mage buffs");
        assert_eq!(strike_of("goblin_mage", "CounterAttackDodgeRoll"), None);
        assert_eq!(strike_of("darkwizard", "CounterAttackApperate"), None);
        assert_eq!(strike_of("acromantula", "Spider_Attack_Summon"), Some((Strike::Summon, 0)));
        assert_eq!(strike_of("acromantula", "Spider_Attack_Spit_Backup").map(|s| s.1), Some(0), "attack0 = spit");
        assert!(matches!(strike_of("acromantula", "Spider_Attack_Lunge"), Some((Strike::Melee { .. }, 1))), "attack1 = lunge");
        assert!(matches!(strike_of("acromantula", "Spider_Attack_Strike"), Some((Strike::Melee { .. }, 2))), "attack2 = strike");
        assert!(matches!(strike_of("spiderling", "Spider_Attack_Jump"), Some((Strike::Melee { .. }, 0))));
        assert_eq!(strike_of("spiderling", "Spider_Attack_Spit_Backup"), Some((Strike::Cast(Spell::BasicCast), 1)));
        assert_eq!(family("SpiderVenomousBaby").map(|f| f.0), Some("spiderling"));
        assert_eq!(family("SpiderWoodlouseBaby").map(|f| f.0), Some("spiderling"));
        assert_eq!(family("SpiderVenomousEggsac"), None, "egg sacs are world objects");
        assert_eq!(family("SpiderVenomous").map(|f| f.0), Some("spider"));
        // HL's burrow strike: a blow all round where it surfaces.
        let (b, anim) = strike_of("spider", "Spider_Attack_Burrow_Strike").unwrap();
        assert!(matches!(b, Strike::Burrow { .. }) && anim == 0);
        assert_eq!(b.blow().map(|x| x.3), Some(0.0), "no lunge");
        assert!(Strike::Melee { reach: 2.0, hit: 0.3, secs: 1.0, shove: 3.0, lunge: 4.0 }.blow().is_some());
        assert!(Strike::Cast(Spell::BasicCast).blow().is_none() && Strike::Buff.blow().is_none());
    }

    #[test]
    fn counter_and_escape_spells() {
        let d = def("darkwizard", vec![atk("MedAtk_DW", Strike::Cast(Spell::Stupefy)), atk("SmAtk_DW", Strike::Cast(Spell::BasicCast)), atk("LgAtk_DW", Strike::Cast(Spell::Confringo))]);
        assert_eq!(counter_spell(&d), Some(Spell::BasicCast), "HL's counters fire the small attack");
        assert_eq!(large_spell(&d), Some(Spell::Confringo), "escapes fire the large one");
        let g = def("goblin_mage", vec![atk("Goblin_Attack_Fireball", Strike::Cast(Spell::Confringo)), atk("Goblin_Attack_Buff", Strike::Buff)]);
        assert_eq!(counter_spell(&g), Some(Spell::Confringo));
        let s = def("goblin_shielded", vec![atk("Goblin_Attack_ShieldPunch", Strike::Melee { reach: 2.0, hit: 0.35, secs: 0.8, shove: 6.0, lunge: 1.5 })]);
        assert_eq!(counter_spell(&s), None, "a melee retaliation instead");
        assert!(can_apparate(&d) && !can_apparate(&g));
        assert!(has_counter_anims("rookwood") && !has_counter_anims("troll"));
        assert!((hop_dist(0.0) - enemy_ai::APPARATE_MIN_M.get()).abs() < 1e-4 && (hop_dist(1.0) - enemy_ai::APPARATE_MAX_M.get()).abs() < 1e-4);
    }

    /// HL's counter rows carry their own damage (`CounterAttack*` `DamageLevel` × 0.5): the poacher
    /// soldier's dodge-roll `Dmg3_Moderate_1Low` 27.5, the captain's escape `Dmg4_Large_1Low` 37.5.
    /// Reads the owner's HL data cache; skipped where it isn't installed.
    #[test]
    fn counter_rows_carry_hl_damage() {
        let Some(db) = std::env::var_os("LOCALAPPDATA").map(|d| Path::new(&d).join("OpenHL/cache/20773316/PhoenixGameData.sqlite")).filter(|p| p.exists()) else {
            return;
        };
        let data = Data::load(&db).expect("HL data");
        let counters = |id: &str| data.by_id.get(id).map(|&i| data.defs[i].counters.clone()).unwrap_or_default();
        let soldier = counters("DW_Poacher_Soldier");
        assert!(soldier.iter().any(|c| c.kind == CounterKind::DodgeRoll && (c.damage - 27.5).abs() < 1e-3), "{soldier:?}");
        let captain = counters("DW_Poacher_Captain");
        assert!(captain.iter().any(|c| c.kind == CounterKind::Escape && (c.damage - 37.5).abs() < 1e-3), "{captain:?}");
        assert!(captain.iter().filter(|c| c.kind != CounterKind::Escape).all(|c| (c.damage - 27.5).abs() < 1e-3), "{captain:?}");
    }

    /// HL's escape breaks a juggle, never a bind.
    #[test]
    fn escape_breaks_juggles_not_binds() {
        let tick = 100;
        let mut lifted = CombatState { control_until: 200, control_spell: Spell::Levioso as u8, stun_until: 150, ..default() };
        assert!(enemy_ai::incapacitated(&lifted, tick));
        assert!(break_juggle(&mut lifted, tick), "Levioso juggle broken");
        assert!(!enemy_ai::incapacitated(&lifted, tick));
        let mut knocked = CombatState { knock_until: 130, ..default() };
        assert!(break_juggle(&mut knocked, tick));
        let mut frozen = CombatState { control_until: 200, control_spell: Spell::Glacius as u8, ..default() };
        assert!(!break_juggle(&mut frozen, tick), "Glacius holds");
        assert_eq!(frozen.control_until, 200);
        let mut petrified = CombatState { stun_until: 200, react_spell: Spell::Petrificus as u8, react_until: 200, ..default() };
        assert!(!break_juggle(&mut petrified, tick), "Petrificus holds");
        assert_eq!(petrified.stun_until, 200);
    }

    /// An apparate hop: HL's disapparate, untouchable from the start, the buff bit kept; a counter
    /// cast: telegraphed (red when the row is), no `CS_CAST` so the counter overlay plays.
    #[test]
    fn hops_and_counter_casts() {
        let mut brain = EnemyBrain { cast: Some((0, 5.0)), protego_until: 9.0, ..default() };
        let mut cs = CreatureState { flags: CS_BUFFED | CS_CAST, ..default() };
        let mut st = CombatState { protego: true, ..default() };
        start_hop(&mut brain, &mut cs, &mut st, Vec3::new(5.0, 0.0, 0.0), Some((Spell::BasicCast, true, 0.0)), 1.0, 10);
        assert_eq!(brain.hop.map(|h| h.stage), Some(HopStage::Out));
        assert!(brain.cast.is_none() && brain.protego_until == 0.0 && !st.protego);
        assert_eq!((cs.action, cs.flags), (ACTION_APPARATE_OUT, CS_BUFFED), "an action reset keeps the buff");
        assert!(st.invulnerable(10) && st.invulnerable(10 + shared::combat::ticks(enemy_ai::APPARATE_OUT_S.get() + enemy_ai::APPARATE_TRAVEL_S.get())));
        let seq = cs.action_seq;
        start_counter_cast(&mut brain, &mut cs, Spell::BasicCast, true, 27.5, 2.0, Some(10.0), ACTION_COUNTER_L);
        assert_eq!(brain.counter, Some((2.0 + enemy_ai::COUNTER_WINDUP_S.get(), Spell::BasicCast, true, 27.5)));
        assert_eq!(cs.action_seq, seq.wrapping_add(1));
        assert_eq!(cs.flags, CS_UNBLOCKABLE | CS_BUFFED);
        assert!(cs.windup_cs as f32 / 100.0 > enemy_ai::COUNTER_WINDUP_S.get(), "wind-up plus the bolt's flight");
    }

    #[test]
    fn teleport_hops_initialises_and_moves() {
        let mut w = World::new();
        let e = w.spawn((EnemyBrain { teleport: Some(Vec3::new(1.0, 2.0, 3.0)), ..default() }, Position(Vec3::ZERO), LinearVelocity(Vec3::ONE))).id();
        let mut s = IntoSystem::into_system(teleport_hops);
        s.initialize(&mut w);
        let _ = s.run((), &mut w);
        assert_eq!(w.get::<Position>(e).unwrap().0, Vec3::new(1.0, 2.0, 3.0));
        assert_eq!(w.get::<LinearVelocity>(e).unwrap().0, Vec3::ZERO);
        assert!(w.get::<EnemyBrain>(e).unwrap().teleport.is_none());
    }

    /// Camp scope: mission sublevels / mission ids, tent interiors and later waves are left out.
    #[test]
    fn camp_scope_rules() {
        let toks = |s: &str| mission_tokens(s).collect::<Vec<_>>();
        assert_eq!(toks("HS_AH_HER01_Patrol3_LOC_Common_1_DOV_0"), vec!["HER_01"]);
        assert!(toks("HS_AH_GC_COM_14_GoblinEvent_LOC_Common_1_DOV_2").contains(&"COM_14".to_owned()));
        assert!(toks("OL_JerpointCastle_Ai_3_LOC_Guard_1_DOV_0").is_empty());
        assert_eq!(wave_number("DOV_Wave_2"), Some(2));
        assert_eq!(wave_number("DOV_dugs_wave1"), Some(1));
        assert_eq!(wave_number("DOV_WaveA1"), Some(1));
        assert_eq!(wave_number("DOV_EnemyLair_Spiders_Wave3"), Some(3));
        assert_eq!(wave_number("Wave1"), Some(1));
        assert_eq!(wave_number("HS_AG_GC_S_1_LOC_Patrol_1_DOV_0"), None);
        let dov = |level: &str, name: &str, camp: &str| hlassets::export::encounters::Dov {
            level: level.into(),
            name: name.into(),
            class: "DynamicObjectVolume".into(),
            guid: String::new(),
            center_ue: [0.0; 3],
            yaw_deg: 0.0,
            extent_ue: [100.0; 3],
            trigger_cm: 0.0,
            items: vec![],
            camp: camp.into(),
            station: String::new(),
        };
        let s = CampScope { missions: ["COM_14".to_owned(), "HER_01".to_owned()].into_iter().collect(), on: true };
        let o = "/Game/Levels/Overland/SubLevels/HS/HS_AH/";
        assert_eq!(s.drop_reason(&dov(&format!("{o}HS_AH_Mission"), "HS_AH_INF01_A_LOC_Patrol_1_DOV_0", "HS_AH_INF01_A")), Some("mission sublevel"));
        assert_eq!(s.drop_reason(&dov(&format!("{o}HS_AH_Tech"), "HS_AH_HER01_Patrol3_LOC_Common_1_DOV_0", "")), Some("mission-scripted"));
        assert_eq!(s.drop_reason(&dov("/Game/Environment/BanditCamps/CampA/Maps_TentInterior/X/BanditCampA_TentInterior_05_Tech", "AI_Loc_Guards_1_LOC_Guard_1_DOV_0", "")), Some("tent interior"));
        assert_eq!(s.drop_reason(&dov(&format!("{o}HS_AZ_Tech"), "DOV_Wave_2", "")), Some("later wave"));
        assert_eq!(s.drop_reason(&dov(&format!("{o}HS_AZ_Tech"), "DOV_Wave_1", "")), None);
        assert_eq!(s.drop_reason(&dov("/Game/Levels/Overland/Features/Castle_Jerpoint/Castle_Jerpoint_Tech", "OL_JerpointCastle_Ai_3_LOC_Guard_1_DOV_0", "OL_JerpointCastle_Ai_3")), None);
        // Name-found volumes (the pre-pass set) are never judged, and the escape keeps everything.
        assert_eq!(s.drop_reason(&dov(&format!("{o}HS_AH_Mission"), "DynamicObjectVolume12", "")), None);
        assert_eq!(CampScope::default().drop_reason(&dov(&format!("{o}HS_AH_Mission"), "X_DOV_0", "")), None);
    }

    /// Bandit camps (docs/properties/env-escapes.md "Bandit camps"): marker names, the nearest-camp tag, coverage and
    /// HL's placed spawn points used in turn.
    #[test]
    fn bandit_camp_tables() {
        assert_eq!(camp_short("BC_SM_T_HS_AG_F_X=282591 Y=-341912 Z=-87575"), "BC_SM_T_HS_AG_F");
        assert_eq!(camp_short("BC_LT_G_TU_BB"), "BC_LT_G_TU_BB");
        let t = CampTables { camps: vec![("A".into(), [282591.0, -341912.0, -87575.0]), ("B".into(), [287265.0, -335902.0, -84769.0])], stations: HashMap::new() };
        // HL's `HS_AG_GC_S_1_LOC_Patrol_1_DOV_0` sits ~4 m from camp A's marker.
        assert_eq!(t.camp_at([282451.97, -341438.72, -87566.81], 45.0), Some("A"));
        assert_eq!(t.camp_at([282451.97, -341438.72, -87566.81], 3.0), None);
        assert_eq!(t.camp_at([0.0, 0.0, 0.0], 45.0), None);
        let (n, empty) = camp_coverage(&t.camps, ["A", "A"].into_iter());
        assert_eq!((n, empty), (1, vec!["B".to_owned()]));
        let mut c = Camp { name: "A".into(), points: vec![(3, vec![Vec3::X, Vec3::Z])], used: vec![] };
        assert_eq!(c.next_point(3), Some(Vec3::X));
        assert_eq!(c.next_point(3), Some(Vec3::Z));
        assert_eq!(c.next_point(3), Some(Vec3::X));
        assert_eq!(c.next_point(4), None);
        assert!(named_volume("DynamicObjectVolume32") && named_volume("EncounterVolume_1"));
        assert!(!named_volume("HS_AG_GC_S_1_LOC_Patrol_1_DOV_0"));
    }

    /// rc145: a volume that is no camp spawns a member at its group's placed `SpawnLocations` only when its own spot
    /// has no ground (CO_BA_Dungeon_01: HL's boxes 6-9 m under the floor its points stand on), in turn.
    #[test]
    fn placed_points_when_the_volume_has_no_ground() {
        let mut en = one_volume("darkwizard", 1.0, false);
        let s = &mut en.spawners[0];
        s.center = Vec3::new(0.0, -8.0, 0.0);
        s.half_y = 2.0;
        s.placed = Some(Camp { name: String::new(), points: vec![(0, vec![Vec3::new(5.0, 0.0, 0.0), Vec3::new(9.0, 0.0, 0.0)])], used: vec![] });
        // A floor at y 0 for x >= 4 only (nothing under the volume).
        let floor = |from: Vec3, max: f32| (from.x >= 4.0 && from.y > 0.0 && from.y <= max).then_some((from.y, 1.0));
        let p = Vec3::new(0.0, -8.0, 0.0);
        assert_eq!(member_spot(floor, s, 0, p, Vec3::ZERO), Some(Vec3::new(5.0, 0.0, 0.0)));
        assert_eq!(member_spot(floor, s, 0, p, Vec3::ZERO), Some(Vec3::new(9.0, 0.0, 0.0)), "the next point");
        assert_eq!(member_spot(floor, s, 1, p, Vec3::ZERO), None, "a type without points");
        // Ground in the volume: its own spot, the points untouched.
        let everywhere = |from: Vec3, max: f32| (from.y > -9.0 && from.y + 9.0 <= max).then_some((from.y + 9.0, 1.0));
        assert_eq!(member_spot(everywhere, s, 0, p, Vec3::ZERO).map(|f| f.y), Some(-9.0));
        assert_eq!(s.placed.as_ref().map(|c| c.used.clone()), Some(vec![(0, 2)]));
    }

    /// The spawner system (now also hatching spiderlings from summons and egg sacs) initialises.
    #[test]
    fn spawners_initialises() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(spawners);
        s.initialize(&mut w);
    }

    /// rc102: a world boss's lair waits for its streamed ground (never spawning into the air), not forever.
    #[test]
    fn a_lair_waits_for_its_ground() {
        assert!(lair_waits(0.0, Some(false)), "the ground is still streaming in");
        assert!(lair_waits(GROUND_WAIT_S.get() - 1.0, Some(false)));
        assert!(!lair_waits(0.0, Some(true)), "the ground is in: wake");
        assert!(!lair_waits(0.0, None), "no streamed world (tests, flat ground): wake");
        assert!(!lair_waits(GROUND_WAIT_S.get(), Some(false)), "held long enough: wake as before");
    }

    /// rc161: a dungeon volume clustered with awake ones waits until fewer than the cap stand there (Castle_Dungeon_1's
    /// final room: six volumes within ~22 m woke 12 goblins at once); far volumes, other worlds, bosses and cap 0 never
    /// wait, and a body that fell no longer counts.
    #[test]
    fn clustered_dungeon_volumes_wake_in_waves() {
        let vol = |x: f32, world: &str, state: SpawnState, bodies: Vec<Entity>, pending: Vec<usize>, boss: bool| {
            let mut s = one_volume("goblin", 1.0, boss).spawners.remove(0);
            s.world = PlayerWorld::Dungeon(world.into());
            s.center = Vec3::new(x, 0.0, 0.0);
            s.state = state;
            s.bodies = bodies;
            s.pending = pending;
            s
        };
        let active = || SpawnState::Active { since: 0.0, empty_since: None };
        let (a, b, c) = (Entity::from_bits(1 << 32 | 1), Entity::from_bits(1 << 32 | 2), Entity::from_bits(1 << 32 | 3));
        let all = |_: Entity| true;
        // Two awake volumes 9-13 m away hold 3 bodies + 1 to place: the cap (4) is reached.
        let make = || vec![vol(0.0, "d", SpawnState::Dormant, vec![], vec![], false), vol(9.0, "d", active(), vec![a, b], vec![], false), vol(-13.0, "d", active(), vec![c], vec![0], false)];
        let sp = make();
        assert!(wave_holds(&sp, 0, 4, 25.0, all), "four bodies awake beside it: wait");
        assert!(!wave_holds(&sp, 0, 5, 25.0, all), "under a higher cap: wake");
        assert!(!wave_holds(&sp, 0, 0, 25.0, all), "cap 0: off");
        assert!(!wave_holds(&sp, 0, 4, 10.0, all), "the 13 m volume is outside a 10 m cluster");
        assert!(!wave_holds(&sp, 0, 4, 25.0, |e| e != a), "one of them fell: three left, wake");
        let mut boss = make();
        boss[0].boss = true;
        assert!(!wave_holds(&boss, 0, 4, 25.0, all), "a boss never waits");
        let mut other = make();
        other[1].world = PlayerWorld::Dungeon("e".into());
        other[2].world = PlayerWorld::Overland;
        assert!(!wave_holds(&other, 0, 4, 25.0, all), "other worlds don't count");
    }

    /// One volume of 50-hp bodies woken at `group_mul` (`boss`: a dungeon boss volume).
    fn one_volume(kind: &'static str, group_mul: f32, boss: bool) -> Enemies {
        let spawner = Spawner {
            name: "camp".into(),
            level: "test".into(),
            world: if boss { PlayerWorld::Dungeon("d".into()) } else { PlayerWorld::Overland },
            center: Vec3::ZERO,
            half: Vec2::splat(3.0),
            half_y: 0.0,
            yaw: 0.0,
            wake_m: 30.0,
            members: vec![(0, 1, 1)],
            state: SpawnState::Dormant,
            bodies: vec![],
            pending: vec![],
            defeated: 0,
            group_mul,
            dmg_mul: None,
            boss,
            camp: None,
            foe: None,
            placed: None,
            champion: false,
        };
        Enemies {
            data: Data { defs: vec![def(kind, vec![])], by_id: HashMap::new(), unsupported: HashMap::new(), ai: default() },
            spawners: vec![spawner],
            max_enemies: 10,
            next_id: 1,
            fighting: default(),
            rng: 1,
            stats: Stats::default(),
            summons: vec![],
            queued_alerts: vec![],
            eggsac_tick: 0,
            event_groups: vec![],
            event_key: String::new(),
            event_retired: vec![],
            volume_clears: vec![],
            boss_groups: vec![],
            champions_done: Default::default(),
        }
    }

    /// rc104: a group-scaled camp enemy (woken for 3: x1.6) that leashes home heals to its scaled 80 hp, not its
    /// body's unscaled 50.
    #[test]
    fn a_scaled_enemy_heals_home_to_its_scaled_health() {
        let en = one_volume("darkwizard", 1.6, false);
        let mut brain = EnemyBrain { phase: Phase::Return, fled: true, ..default() };
        let mut vit = Vitals { hp: 20.0, ..default() };
        let full = en.full_hp(&brain);
        heal_home(&mut brain, &mut vit, full, 3.0);
        assert!((vit.hp - 80.0).abs() < 1e-3, "healed to {}", vit.hp);
        assert_eq!(brain.last_hp, vit.hp);
        assert!(brain.phase == Phase::Idle && !brain.fled);
        assert_eq!(one_volume("darkwizard", 1.0, false).full_hp(&brain), 50.0, "solo: unscaled");
        // A dungeon boss (scaled for 3: x2.5) enrages at half of its 125 hp.
        assert!((one_volume("rookwood", 2.5, true).full_hp(&brain) - 125.0).abs() < 1e-3);
    }

    /// rc118: a dungeon band's damage share multiplies the group (or boss) scale; at 1.0 nothing changes.
    #[test]
    fn band_damage_scales_on_top_of_group_and_boss() {
        assert_eq!(band_damage(None, 1.6, 1.0), None, "1.0: the group scale as before");
        assert_eq!(band_damage(Some(1.2), 2.5, 1.0), Some(1.2), "1.0: a boss's damage as before");
        assert!((band_damage(None, 1.6, 0.5).unwrap() - 0.8).abs() < 1e-6, "group x band");
        assert!((band_damage(Some(1.2), 2.5, 0.5).unwrap() - 0.6).abs() < 1e-6, "boss damage x band, not its hp");
        assert_eq!(band_damage(None, 1.3, crate::dungeon_loot::band_enemy_damage(1)), None, "default T1: unchanged");
    }

    /// rc160: a band's health share grows the health scale and leaves the damage where it was (group, boss or band
    /// damage); a champion multiplies both; at the defaults nothing changes.
    #[test]
    fn band_health_and_champions_scale_a_volume() {
        for band in 1..=5 {
            let k = crate::dungeon_loot::band_enemy_health(band);
            assert_eq!(band_health(1.3, None, k, None), (1.3, None), "default T{band}: unchanged");
            assert_eq!(band_health(2.5, Some(1.2), k, None), (2.5, Some(1.2)), "default T{band} boss: unchanged");
            assert!(!crate::dungeon_loot::has_champion(band), "no champions by default (T{band})");
        }
        let (hp, dmg) = band_health(1.3, None, 3.0, None);
        assert!((hp - 3.9).abs() < 1e-5 && (dmg.unwrap() - 1.3).abs() < 1e-6, "health x3, damage stays the group's: {hp} {dmg:?}");
        let (hp, dmg) = band_health(1.0, Some(1.5), 2.0, Some((8.0, 2.0)));
        assert!((hp - 16.0).abs() < 1e-5 && (dmg.unwrap() - 3.0).abs() < 1e-6, "champion on a band: {hp} {dmg:?}");
        let (hp, dmg) = band_health(1.0, None, 1.0, Some((1.0, 2.0)));
        assert!(hp == 1.0 && dmg == Some(2.0), "damage-only champion");
    }

    /// rc160: the champion's volume is the one farthest from the arrival (none beside a boss), its type the toughest
    /// member, its drops its HL drops n times.
    #[test]
    fn a_champion_joins_the_final_volume() {
        let vols = [(3, Vec3::new(5.0, 0.0, 0.0), false), (7, Vec3::new(0.0, -2.0, 60.0), false), (9, Vec3::new(-30.0, 0.0, 0.0), false)];
        assert_eq!(final_volume(&vols, Vec3::ZERO), Some(7));
        assert_eq!(final_volume(&vols, Vec3::new(0.0, 0.0, 70.0)), Some(9), "from where players arrive, not the origin");
        assert_eq!(final_volume(&[vols[0], (4, Vec3::ZERO, true)], Vec3::ZERO), None, "a boss is the final fight");
        assert_eq!(final_volume(&[], Vec3::ZERO), None);
        let hp = [45.0, 250.0, 45.0, 250.0];
        assert_eq!(toughest(&[(0, 2, 3), (1, 1, 1), (2, 1, 1), (3, 1, 1)], |d| hp[d]), Some(1), "most health, first of equals");
        assert_eq!(toughest(&[], |d| hp[d]), None);
        assert_eq!(champion_drops(&["Spider_Fang".into()], 3), vec!["Spider_Fang".to_owned(); 3]);
        assert!(champion_drops(&[], 3).is_empty(), "a goblin drops nothing, champion or not");
    }

    /// `dungeon.guardian_cache`: a bossless dungeon's guardian is its final volume (champions and other worlds left
    /// out); it counts as beaten once every volume at that spot (its champion too) is cleared.
    #[test]
    fn the_final_volume_is_the_guardian() {
        let at = |x: f32, world: &str, boss: bool, champion: bool| {
            let mut s = one_volume("goblin", 1.0, true).spawners.remove(0);
            (s.center, s.world, s.boss, s.champion) = (Vec3::new(x, 0.0, 0.0), PlayerWorld::Dungeon(world.into()), boss, champion);
            s
        };
        let mut en = one_volume("goblin", 1.0, true);
        en.spawners = vec![at(5.0, "d", false, false), at(60.0, "d", false, false), at(60.0, "d", false, true), at(90.0, "e", false, false)];
        assert_eq!(en.guardian_spot("d", Vec3::ZERO), Some(Vec3::new(60.0, 0.0, 0.0)));
        assert_eq!(en.guardian_spot("d", Vec3::new(70.0, 0.0, 0.0)), Some(Vec3::new(5.0, 0.0, 0.0)), "from the arrival");
        assert_eq!(en.guardian_spot("x", Vec3::ZERO), None, "no volumes");
        let spot = Vec3::new(60.0, 0.0, 0.0);
        assert!(!en.cleared_at("d", spot, 25.0), "dormant");
        en.spawners[1].state = SpawnState::Cleared { until: 100.0 };
        assert!(!en.cleared_at("d", spot, 25.0), "its champion still stands");
        en.spawners[2].state = SpawnState::Cleared { until: 100.0 };
        assert!(en.cleared_at("d", spot, 25.0) && !en.cleared_at("e", spot, 25.0));
        // A group still fighting in the same room keeps the cache shut; an awake one that is idle does not.
        en.spawners[0].state = SpawnState::Active { since: 0.0, empty_since: None };
        assert!(en.cleared_at("d", spot, 60.0), "awake but idle");
        en.fighting.insert(0);
        assert!(en.cleared_at("d", spot, 25.0) && !en.cleared_at("d", spot, 60.0));
        en.spawners[0].state = SpawnState::Dormant;
        assert!(en.cleared_at("d", spot, 60.0));
        en.spawners.push(at(5.0, "d", true, false));
        assert_eq!(en.guardian_spot("d", Vec3::ZERO), None, "a boss guards its own caches");
    }

    /// rc109: a body walking home from past its leash is not pulled back by a hit (it flipped Engage / Return every
    /// hit and never fought); inside the leash, or in any other phase, a hit engages as before.
    #[test]
    fn a_leashed_body_keeps_walking_home_when_hit() {
        let home = Vec3::new(5.0, 1.0, -3.0);
        let past = home + Vec3::X * (LEASH_M.get() + 5.0);
        let inside = home + Vec3::X * (LEASH_M.get() - 5.0);
        let returning = EnemyBrain { phase: Phase::Return, home, ..default() };
        assert!(!hit_reengages(&returning, past), "past the leash: keeps walking home");
        assert!(hit_reengages(&returning, inside), "back inside the leash: fights again");
        for phase in [Phase::Idle, Phase::Patrol, Phase::Alert, Phase::Engage] {
            assert!(hit_reengages(&EnemyBrain { phase, home, ..default() }, past), "{phase:?} engages wherever it stands");
        }
    }

    /// rc106: a returning body blocked 20 m from home (rc105 saw one sit ~60 s) is put at its spawn point at its
    /// scaled full health within `enemy.return_stuck_s`.
    #[test]
    fn a_blocked_return_ends_at_home_healed() {
        let en = one_volume("darkwizard", 1.6, false);
        let home = Vec3::new(5.0, 1.0, -3.0);
        let mut brain = EnemyBrain { phase: Phase::Return, phase_since: 10.0, home, fled: true, ..default() };
        let mut vit = Vitals { hp: 36.0, ..default() };
        let mut now = 10.0;
        while !return_stalled(&mut brain, 20.0, now) {
            now += 0.1;
            assert!(now - 10.0 < RETURN_STUCK_S.get() + 0.5, "still stuck at {now}");
        }
        let full = en.full_hp(&brain);
        put_home(&mut brain, &mut vit, full, now);
        assert_eq!(brain.teleport, Some(home + Vec3::Y * (FLOAT_HEIGHT + 0.05)));
        assert!((vit.hp - 80.0).abs() < 1e-3, "healed to {}", vit.hp);
        assert!(brain.phase == Phase::Idle && !brain.fled && brain.goal.is_none());
        // A later Return starts its own clock: no instant teleport.
        brain.phase = Phase::Return;
        brain.phase_since = now + 30.0;
        assert!(!return_stalled(&mut brain, 20.0, now + 30.0));
    }

    /// rc107: a stalled dark wizard apparates home (the combat hop's disapparate, untouchable, healed); a beast only
    /// snaps home unseen, and a watched one keeps walking until the hard cap.
    #[test]
    fn a_stalled_return_apparates_or_waits_unseen() {
        assert_eq!(way_home(true, true, false), WayHome::Apparate);
        assert_eq!(way_home(true, false, false), WayHome::Apparate);
        assert_eq!(way_home(false, false, false), WayHome::Snap);
        assert_eq!(way_home(false, true, false), WayHome::Walk);
        assert_eq!(way_home(false, true, true), WayHome::Snap, "the hard cap still ends it");
        let (body, home) = (Vec3::new(0.0, 1.0, 0.0), Vec3::new(50.0, 1.0, 0.0));
        let r = enemy_ai::SIGHT_M.get();
        assert!(!watched([], body, home));
        assert!(watched([Vec3::new(-r + 1.0, 1.0, 0.0)], body, home), "near the body");
        assert!(watched([Vec3::new(50.0 + r - 1.0, 1.0, 0.0)], body, home), "near its spawn point");
        assert!(!watched([Vec3::new(-r - 1.0, 1.0, 0.0), Vec3::new(50.0, 1.0, r + 1.0)], body, home));
        let brain = EnemyBrain { phase: Phase::Return, phase_since: 10.0, ..default() };
        assert!(!return_capped(&brain, 10.0 + RETURN_MAX_S.get() - 1.0) && return_capped(&brain, 10.0 + RETURN_MAX_S.get() + 1.0));
        // The dark wizard's hop home.
        let en = one_volume("darkwizard", 1.6, false);
        let mut brain = EnemyBrain { phase: Phase::Return, phase_since: 10.0, home, fled: true, path: vec![Vec3::ONE], ..default() };
        let (mut cs, mut st, mut vit) = (CreatureState::default(), CombatState::default(), Vitals { hp: 36.0, ..default() });
        let full = en.full_hp(&brain);
        apparate_home(&mut brain, &mut cs, &mut st, &mut vit, full, 17.0, 100);
        let hop = brain.hop.expect("a hop");
        assert_eq!((hop.stage, hop.dest, hop.then), (HopStage::Out, home, None));
        assert_eq!(cs.action, ACTION_APPARATE_OUT);
        assert!(st.invulnerable(100), "untouchable while it goes");
        assert!(brain.teleport.is_none(), "moved by the hop, not snapped");
        assert!((vit.hp - 80.0).abs() < 1e-3 && brain.phase == Phase::Idle && brain.path.is_empty());
    }

    /// rc106: a body walking home (3 m/s from 44 m) is never teleported; one that crawls is, by `enemy.return_max_s`.
    #[test]
    fn a_progressing_return_is_not_teleported() {
        let mut brain = EnemyBrain { phase: Phase::Return, phase_since: 0.0, ..default() };
        let (mut now, mut d) = (0.0f32, 44.0f32);
        while d > 1.5 {
            assert!(!return_stalled(&mut brain, d, now), "teleported at {d:.1} m");
            now += 0.1;
            d -= 0.3;
        }
        // 1 m every 5 s: progress, but past the hard cap.
        let mut brain = EnemyBrain { phase: Phase::Return, phase_since: 0.0, ..default() };
        let (mut now, mut d) = (0.0f32, 44.0f32);
        while !return_stalled(&mut brain, d, now) {
            now += 0.1;
            d -= 0.021;
            assert!(now < RETURN_MAX_S.get() + 0.5, "never capped");
        }
        assert!(now > RETURN_MAX_S.get() - 0.5, "capped early at {now}");
    }

    /// rc104: a volume's ground still streaming in at 30 s (a cold load took 19.7 s) keeps its members waiting; ground
    /// that is in but still unplaceable, or none streamed at all, gives up as before.
    #[test]
    fn a_spawn_waits_for_late_ground() {
        assert!(!ground_wait_over(30.0, Some(false)), "the ground is still on its way");
        assert!(!ground_wait_over(GROUND_WAIT_S.get() - 1.0, Some(false)));
        assert!(ground_wait_over(GROUND_WAIT_S.get() + 0.5, Some(false)), "not forever");
        assert!(!ground_wait_over(10.0, Some(true)));
        assert!(ground_wait_over(20.5, Some(true)), "ground in, no spot found: as before");
        assert!(ground_wait_over(20.5, None), "no streamed world: as before");
    }

    /// 2026-10-15 creature gap pass: HL's troll masters per id, the wild Graphorn's moves (red
    /// charge / pounce on their own overlays 2..5), and who lies in wait.
    #[test]
    fn creature_gap_tables() {
        assert_eq!(troll_mesh("Troll_Forest"), Some(0));
        assert_eq!(troll_mesh("Troll_Armored_3"), Some(3));
        assert_eq!(troll_mesh("Troll_Death"), Some(4));
        assert_eq!(troll_mesh("Troll_Crate"), troll_mesh("Troll_Mountain"), "HL's DA_Troll_Crate dresses the Mountain master");
        assert_eq!(troll_mesh("Troll_River"), Some(6));
        assert_eq!(family("Graphorn").map(|f| f.0), Some("graphorn"));
        let g = graphorn_attacks(&HashMap::new());
        assert_eq!(g.iter().map(|a| a.anim).collect::<Vec<_>>(), vec![2, 3, 4, 5], "overlays 0/1 stay the den beast's forage/alert");
        assert!(g.iter().filter(|a| a.unblockable).all(|a| a.id.contains("Charge") || a.id.contains("Pounce")));
        assert!(g.iter().all(|a| matches!(a.strike, Strike::Melee { .. }) && a.damage > 0.0));
        assert_eq!(wild_enemy_def("Graphorn"), Some("Graphorn"));
        assert_eq!(wild_enemy_def("Hippogriff"), None, "HL's hippogriff has no attack clips");
        assert_eq!(wild_enemy_def("Thestral"), None);
        assert_eq!(lurk_for("inferi"), Some(Lurk::Buried));
        assert_eq!(lurk_for("dugbog"), Some(Lurk::Hidden));
        assert_eq!(lurk_for("troll"), None);
        assert!(ambush_only("dugbog", "Dugbog_Attack_Stealth"));
        assert!(!ambush_only("dugbog", "Dugbog_Attack_Lunge"));
        assert!(!ambush_only("inferi", "Stealth"));
    }

    /// `adopt_wild`'s caller and the lurk branch live in `spawners` / `think`: both still initialise
    /// with the `WildAggro` resource present.
    #[test]
    fn wild_aggro_systems_initialise() {
        let mut w = World::new();
        w.init_resource::<WildAggro>();
        let mut s = IntoSystem::into_system(spawners);
        s.initialize(&mut w);
        let mut t = IntoSystem::into_system(think);
        t.initialize(&mut w);
    }

    #[test]
    fn heavy_spells_wind_up_longer() {
        let a = |strike, unblockable| AttackDef { id: "x".into(), strike, damage: 1.0, min_m: 0.0, max_m: 10.0, approach: (1.0, 2.0), weight: 1.0, unblockable, anim: 0, ticket: 0, cond: TicketCond::None };
        assert!(!a(Strike::Cast(Spell::BasicCast), false).heavy());
        assert!(a(Strike::Cast(Spell::BasicCast), true).heavy(), "red is heavy");
        assert!(a(Strike::Cast(Spell::Confringo), false).heavy());
    }
}
