//! Magical beasts in the world (docs/design/potions-gathering.md, part B): HL's beast dens
//! with their wild Mooncalves, Puffskeins, Kneazles, Nifflers, Fwoopers, Jobberknolls,
//! Diricawls, Giant Purple Toads, Unicorns, Hippogriffs, Graphorns and Thestrals, as cheap
//! server agents (the M4b wildlife model: kinematic, 10 Hz, a few rays a second each), plus
//! HL's Nab-Sack capture.
//!
//! - **Where**: the game DB's `BeastDenLocations` (56 dens with positions) merged with the
//!   den actors the level sweep found (`BP_<Beast>Den_C`, `BP_BeastDen_Marker_C`;
//!   `hlassets::export::gathering`). Dens in dungeons / missions are skipped.
//! - **When**: a den's beasts appear when a player comes within [`WAKE_M`] and are culled
//!   past [`CULL_M`]; Mooncalves only come out at night (HL's moonlit dens), by the server's
//!   game clock. A captured beast's den refills after [`DEN_REFILL_S`].
//! - **Behaviour**: forage / stand, amble about the den, bolt from players who come close
//!   (per-species radius and speed); HL's aggressive species (Graphorn, Hippogriff, Giant
//!   Purple Toad, Niffler per `CreatureDefinition.isAgressive`) stand their ground and watch you.
//!   The adult Graphorn (the one wild beast with HL combat clips, `GRAP_CMBT_*`) gives its warning
//!   and, if you stay close, charges: an enemy body of its kind replaces it (`enemies::WildAggro`,
//!   2026-10-15 hostile beasts; `OPENHL_HOSTILE_BEASTS=0` keeps it staring).
//! - **Capture** (`GatherAction::Capture`, routed here by `gathering.rs`): HL's
//!   `CreatureDefinition` rules — `CanBeCaptured`, `CapturingDistanceMax`, `CapturingTime`, and
//!   `OnlyCapturableWhenNearDeathKneeling` (adult Graphorns: refused, beasts can't be fought
//!   down yet). The beast holds still while the capturer stays in range; [`BeingCaptured`] is
//!   replicated so everyone sees it happen; on success it joins the player's collection.

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::collections::HashMap;

use avian3d::prelude::*;
use bevy::prelude::*;
use lightyear::prelude::*;
use rusqlite::{Connection, OpenFlags};
use shared::{
    Character,
    combat::PlayerId,
    enemy::{Creature, CreatureState, Phase},
    gathering::{Beast, BeingCaptured},
    net::{NetLoco, PlayerName, PlayerWorld},
};

use crate::{
    CellRooms, ServerPlayer, ServerSettings,
    gathering::{CaptureOutcome, CaptureStart, CraftCatalog},
    nav,
};

/// This module's tunables as `beasts.*` properties (docs/properties/beasts.md; docs/design/plugins.md §12).
pub mod tuning {
    shared::tunables! {
        prefix = "beasts";
        /// A den's beasts appear within this of a player (m) ...
        #[prop(unit = "m", min = 0.0)]
        pub static WAKE_M: f32 = 70.0;
        /// ... and are culled beyond this (m).
        #[prop(unit = "m", min = 0.0)]
        pub static CULL_M: f32 = 100.0;
        /// A den refills this long after one of its beasts was captured (s).
        #[prop(unit = "s", min = 0.0)]
        pub static DEN_REFILL_S: f32 = 300.0;
        /// Dens closer than this with the same species are one den (m).
        #[prop(unit = "m", min = 0.0)]
        pub static MERGE_M: f32 = 25.0;
    }
}
#[allow(unused_imports)]
pub use self::tuning::*;

/// Per-species behaviour and art (ours; HL drives these through its creature AI blueprints).
#[derive(Clone, Copy, Debug)]
pub struct Spec {
    /// The client's creature-table kind (`assets/creatures.ron`).
    pub art: &'static str,
    pub display: &'static str,
    pub walk: f32,
    pub run: f32,
    pub flee_m: f32,
    pub count: (u32, u32),
    pub night_only: bool,
}

pub fn spec(species: &str) -> Option<Spec> {
    let s = |art, display, walk, run, flee_m, count| Spec { art, display, walk, run, flee_m, count, night_only: false };
    Some(match species {
        "Mooncalf" => Spec { night_only: true, ..s("mooncalf", "Mooncalf", 1.0, 5.0, 12.0, (2, 4)) },
        "Puffskein" => s("puffskein", "Puffskein", 0.8, 3.5, 6.0, (2, 4)),
        "Kneazle" => s("kneazle", "Kneazle", 0.8, 4.5, 8.0, (2, 3)),
        "Niffler" => s("niffler", "Niffler", 0.9, 5.0, 10.0, (1, 3)),
        "Fwooper" => s("fwooper", "Fwooper", 0.7, 3.0, 8.0, (2, 4)),
        "Jobberknoll" => s("jobberknoll", "Jobberknoll", 0.7, 3.0, 8.0, (2, 4)),
        "Diricawl" => s("diricawl", "Diricawl", 0.8, 4.0, 9.0, (2, 4)),
        "GiantPurpleToad" => s("purpletoad", "Giant Purple Toad", 0.6, 2.5, 7.0, (1, 3)),
        "Unicorn" => s("unicorn", "Unicorn", 1.4, 9.0, 16.0, (1, 1)),
        "Hippogriff" => s("hippogriff", "Hippogriff", 1.5, 9.0, 14.0, (1, 2)),
        "Graphorn" => s("graphorn", "Graphorn", 1.3, 7.0, 12.0, (1, 2)),
        "Thestral" => s("thestral", "Thestral", 1.5, 9.0, 14.0, (1, 2)),
        _ => return None,
    })
}

const SPECIES: &[&str] = &["Mooncalf", "Puffskein", "Kneazle", "Niffler", "Fwooper", "Jobberknoll", "Diricawl", "GiantPurpleToad", "Unicorn", "Hippogriff", "Graphorn", "Thestral"];

/// `Mooncalf_CO_AG_F_X=...` / `FwooperDen_COAS_...` / `BP_JobberKnollTreeDen_COASTAL_C` → species.
pub fn species_of(name: &str) -> Option<&'static str> {
    let n = name.strip_prefix("BP_").unwrap_or(name).to_ascii_lowercase();
    SPECIES.iter().copied().find(|s| n.starts_with(&s.to_ascii_lowercase()))
}

struct Den {
    species: &'static str,
    spec: Spec,
    center: Vec3,
    radius: f32,
    agents: Vec<Entity>,
    refill_at: f32,
    source: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Doing {
    Graze { until: f32 },
    Amble { to: Vec3 },
    Flee { until: f32, dir: Vec3 },
    /// Aggressive species: stand and watch whoever came close.
    Watch { until: f32 },
    /// Held by a Nab-Sack capture.
    Held,
    /// Turned on a player: handed to the enemy brain (`enemies::WildAggro`), which replaces it with an enemy body.
    Provoked,
}

/// A wild hostile beast that has stared this long at a player within [`PROVOKE_M`] attacks (s; HL's
/// `GRAP_CMBT_Warning` stand-off before the charge).
const PROVOKE_S: f32 = 1.5;
/// ... closer than this (m) it attacks after the stare; within [`PROVOKE_NOW_M`] at once.
const PROVOKE_M: f32 = 9.0;
const PROVOKE_NOW_M: f32 = 4.5;

#[derive(Component)]
pub struct BeastBrain {
    den: usize,
    doing: Doing,
    cell: Option<usize>,
    stamped: f32,
    capture: Option<(Entity, f32, f32)>,
    /// When it started staring at the current threat (hostile beasts).
    watch_since: Option<f32>,
}

#[derive(Resource)]
pub struct Beasts {
    dens: Vec<Den>,
    max_agents: usize,
    rng: u64,
    next_id: u64,
    spawned: u32,
    captured: u32,
}

impl Beasts {
    /// Tests: a herd of dens and nothing else.
    #[cfg(test)]
    pub(crate) fn test_dens(dens: &[(&'static str, Vec3)]) -> Beasts {
        let dens = dens.iter().filter_map(|(sp, at)| Some(Den { species: sp, spec: spec(sp)?, center: *at, radius: 7.0, agents: vec![], refill_at: 0.0, source: "test" })).collect();
        Beasts { dens, max_agents: 8, rng: 1, next_id: 1, spawned: 0, captured: 0 }
    }

    /// Economy Stage C (`crate::vivarium` raids): every den's (species, centre).
    pub fn den_centers(&self) -> Vec<(&'static str, Vec3)> {
        self.dens.iter().map(|d| (d.species, d.center)).collect()
    }

    fn rand(&mut self) -> f32 {
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        (self.rng.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 40) as f32 / (1u64 << 24) as f32
    }
}

pub struct BeastsConfig {
    pub db: std::path::PathBuf,
    pub points: Vec<hlassets::export::gathering::Point>,
    pub max_agents: usize,
}

fn load_dens(cfg: &BeastsConfig, origin: [f32; 3]) -> Result<Vec<Den>, String> {
    let to_bevy = |x: f64, y: f64, z: f64| Vec3::new((x - origin[0] as f64) as f32, (z - origin[2] as f64) as f32, (y - origin[1] as f64) as f32) * 0.01;
    let mut dens: Vec<Den> = vec![];
    let add = |dens: &mut Vec<Den>, species: &'static str, at: Vec3, source: &'static str| {
        let Some(spec) = spec(species) else { return };
        if dens.iter().any(|d| d.species == species && d.center.distance(at) < MERGE_M.get()) {
            return;
        }
        dens.push(Den { species, spec, center: at, radius: 7.0, agents: vec![], refill_at: 0.0, source });
    };
    let c = Connection::open_with_flags(&cfg.db, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| format!("{}: {e}", cfg.db.display()))?;
    let rows: Vec<(String, f64, f64, f64)> = c
        .prepare("SELECT Name, XPos, YPos, ZPos FROM BeastDenLocations")
        .and_then(|mut s| s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect())
        .map_err(|e| e.to_string())?;
    for (name, x, y, z) in rows {
        if let Some(sp) = species_of(&name) {
            add(&mut dens, sp, to_bevy(x, y, z), "game DB");
        }
    }
    for p in cfg.points.iter().filter(|p| p.category == hlassets::export::gathering::Category::Den) {
        let l = p.level.to_ascii_lowercase();
        if l.contains("dungeon") || l.contains("/missions/") || l.contains("/worldevents/") || l.contains("sanctuary") {
            continue;
        }
        if let Some(sp) = species_of(&p.class) {
            add(&mut dens, sp, to_bevy(p.ue[0], p.ue[1], p.ue[2]), "level sweep");
        }
    }
    Ok(dens)
}

pub struct BeastsPlugin(pub BeastsConfig);

impl Plugin for BeastsPlugin {
    fn build(&self, app: &mut App) {
        let origin = app.world().resource::<ServerSettings>().world.as_ref().map_or([354430.0, -443246.0, -83000.0], |w| w.origin_ue_cm);
        match load_dens(&self.0, origin) {
            Ok(dens) => {
                let mut by: HashMap<&str, usize> = HashMap::new();
                for d in &dens {
                    *by.entry(d.species).or_default() += 1;
                }
                let mut by: Vec<_> = by.into_iter().collect();
                by.sort();
                info!(
                    "beasts: {} dens ({} from the game DB, {} more from the level sweep): {:?}",
                    dens.len(),
                    dens.iter().filter(|d| d.source == "game DB").count(),
                    dens.iter().filter(|d| d.source != "game DB").count(),
                    by
                );
                app.insert_resource(Beasts { dens, max_agents: self.0.max_agents, rng: 0x9e37_79b9_7f4a_7c15, next_id: 1, spawned: 0, captured: 0 })
                    .add_systems(Update, (den_spawns, behave, captures, log_beasts).chain());
            }
            Err(e) => warn!("beasts: disabled ({e})"),
        }
    }
}

/// rc147 (two students at one den): a capture's start and hold are guarded so a contested den never
/// loses its beast for nothing. `OPENHL_CAPTURE_GUARDS=0`: rc146 (a player may hold several beasts,
/// full pens are found only when the Nab-Sack's time is up, a den culls a beast mid-capture, and a
/// capturer who left the Overland keeps holding it).
fn guards() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_CAPTURE_GUARDS"))
}

/// Does a den with live beasts empty now? Never while one of them is being captured: the capture
/// finishes or is cancelled first (a Mooncalf at dawn, the last onlooker walking off).
fn den_culls(near: f32, out_of_hours: bool, held: bool) -> bool {
    (near > CULL_M.get() || out_of_hours) && !held
}

/// Why `player` may not start a capture (rc147): one Nab-Sack at a time, and a beast they could not
/// keep is refused before it is held (it used to vanish for everyone when the time was up). With the
/// Room closed a full collection rescues the beast instead (`gathering::capture_outcomes`), so that
/// one still goes ahead (`rescue`).
fn start_refusal(capturing: bool, keep: Result<(), String>, rescue: bool) -> Option<String> {
    if capturing {
        return Some("you are already capturing one".into());
    }
    match keep {
        Err(why) if !rescue => Some(why),
        _ => None,
    }
}

fn is_night(clock: Option<&crate::clock::GameClock>) -> bool {
    clock.is_none_or(|c| !(5.0 * 60.0..20.0 * 60.0).contains(&c.minutes))
}

/// Dens fill near players and empty far from them.
fn den_spawns(
    mut commands: Commands,
    time: Res<Time<Real>>,
    timeline: Res<LocalTimeline>,
    mut next: Local<f32>,
    settings: Res<ServerSettings>,
    rooms: Res<CellRooms>,
    clock: Option<Res<crate::clock::GameClock>>,
    mut bs: ResMut<Beasts>,
    spatial: SpatialQuery,
    players: Query<(&Position, &ServerPlayer, &PlayerWorld)>,
    characters: Query<Entity, With<Character>>,
    (lock, mut released): (Option<Res<crate::vivarium::DenLock>>, Local<u32>),
    brains: Query<&BeastBrain>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 1.0;
    // Economy Stage C: a cleared poacher camp's dens refill at once.
    if let Some(l) = lock.as_deref()
        && l.released != *released
    {
        *released = l.released;
        if let Some((c, r)) = l.last {
            for d in bs.dens.iter_mut().filter(|d| d.center.with_y(0.0).distance(c.with_y(0.0)) <= r) {
                d.refill_at = 0.0;
            }
        }
    }
    let eyes: Vec<Vec3> = players.iter().filter(|(_, sp, w)| sp.placed && crate::dungeons::in_overland(w)).map(|(p, ..)| p.0).collect();
    let filter = SpatialQueryFilter::from_excluded_entities(characters.iter().collect::<Vec<_>>());
    let night = is_night(clock.as_deref());
    let mut alive: usize = bs.dens.iter().map(|d| d.agents.len()).sum();
    let tick = timeline.tick().0;
    for i in 0..bs.dens.len() {
        let near = eyes.iter().map(|e| e.distance(bs.dens[i].center)).fold(f32::INFINITY, f32::min);
        let out_of_hours = bs.dens[i].spec.night_only && !night;
        let held = guards() && bs.dens[i].agents.iter().any(|a| brains.get(*a).is_ok_and(|b| b.capture.is_some()));
        if !bs.dens[i].agents.is_empty() && den_culls(near, out_of_hours, held) {
            for a in std::mem::take(&mut bs.dens[i].agents) {
                commands.entity(a).try_despawn();
            }
            continue;
        }
        if !bs.dens[i].agents.is_empty() || near > WAKE_M.get() || out_of_hours || now < bs.dens[i].refill_at || alive >= bs.max_agents {
            continue;
        }
        let (spec, center, radius, species) = (bs.dens[i].spec, bs.dens[i].center, bs.dens[i].radius, bs.dens[i].species);
        let (cmin, cmax) = spec.count;
        let n = cmin + ((bs.rand() * (cmax - cmin + 1) as f32) as u32).min(cmax - cmin);
        for k in 0..n {
            if alive >= bs.max_agents {
                break;
            }
            let (a, r) = (bs.rand() * std::f32::consts::TAU, radius * bs.rand().sqrt());
            let p = center + Vec3::new(a.cos() * r, 0.0, a.sin() * r);
            let Some(ground) = nav::snap_to_ground(&spatial, &filter, p, 12.0) else { continue };
            let rot = Quat::from_rotation_y(bs.rand() * std::f32::consts::TAU);
            let cell = settings.world.as_ref().and_then(|w| w.cell_at(ground));
            let id = bs.next_id;
            bs.next_id += 1;
            let until = now + 2.0 + 6.0 * bs.rand();
            let e = commands
                .spawn((
                    Name::new(format!("Beast {}", spec.display)),
                    PlayerName(spec.display.into()),
                    Creature { kind: spec.art.into(), def: species.into(), variant: 0, hostile: false, level: 0, max_hp: 0.0 },
                    CreatureState::default(),
                    Beast { id, species: species.into() },
                    Transform::from_translation(ground).with_rotation(rot),
                    Position(ground),
                    Rotation(rot),
                    LinearVelocity::ZERO,
                    NetLoco { tick, grounded: true, ..default() },
                    BeastBrain { den: i, doing: Doing::Graze { until }, cell, stamped: now, capture: None, watch_since: None },
                    rooms.player_rooms(cell),
                    Replicate::to_clients(NetworkTarget::All),
                ))
                .id();
            bs.dens[i].agents.push(e);
            bs.spawned += 1;
            alive += 1;
            if k == 0 {
                info!("beasts: {} x{n} at their den ({:.1}, {:.1}, {:.1}), nearest player {near:.0} m", spec.display, ground.x, ground.y, ground.z);
            }
        }
    }
}

/// 10 Hz: forage, amble, bolt or stand ground; held still while being captured.
fn behave(
    time: Res<Time<Real>>,
    timeline: Res<LocalTimeline>,
    mut next: Local<f32>,
    settings: Res<ServerSettings>,
    rooms: Res<CellRooms>,
    cat: Res<CraftCatalog>,
    mut commands: Commands,
    mut bs: ResMut<Beasts>,
    mut set: ParamSet<(SpatialQuery, Query<(Entity, &mut Position, &mut Rotation, &mut Transform, &mut LinearVelocity), With<BeastBrain>>)>,
    players: Query<(Entity, &Position, &ServerPlayer, Option<&PlayerWorld>, Option<&shared::combat::CombatState>), Without<BeastBrain>>,
    characters: Query<Entity, With<Character>>,
    mut agents: Query<(Entity, &Beast, &mut NetLoco, &mut BeastBrain, &mut CreatureState)>,
    mut wild: Option<ResMut<crate::enemies::WildAggro>>,
    lock: Option<Res<crate::vivarium::DenLock>>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    let dt = 0.1;
    *next = now + dt;
    let tick = timeline.tick().0;
    let filter = SpatialQueryFilter::from_excluded_entities(characters.iter().collect::<Vec<_>>());
    let eyes: Vec<Vec3> = players.iter().filter(|(_, _, sp, ..)| sp.placed).map(|(_, p, ..)| p.0).collect();
    // Who a hostile beast may turn on: placed Overland players it can see (HL's enemies lose a stealthed player).
    let prey: Vec<(Entity, Vec3)> = players
        .iter()
        .filter(|(_, _, sp, w, st)| sp.placed && w.is_none_or(|w| crate::dungeons::in_overland(w)) && st.is_none_or(|st| !st.stealthed(tick) && !st.knocked_out(tick)))
        .map(|(e, p, ..)| (e, p.0))
        .collect();
    let mut here_of: HashMap<Entity, Vec3> = HashMap::new();
    for (e, p, ..) in &set.p1() {
        here_of.insert(e, p.0);
    }
    let mut moves: Vec<(Entity, Vec3, Vec3, Option<Vec3>)> = vec![];
    for (e, beast, mut net, mut brain, mut cs) in &mut agents {
        let Some(&here) = here_of.get(&e) else { continue };
        let Some(den) = bs.dens.get(brain.den) else { continue };
        let (spec, center, radius) = (den.spec, den.center, den.radius);
        let aggressive = cat.creatures.get(&beast.species).is_some_and(|c| c.aggressive);
        let threat = eyes.iter().filter(|p| p.distance(here) < spec.flee_m).min_by(|a, b| a.distance(here).total_cmp(&b.distance(here))).copied();
        let mut face: Option<Vec3> = None;
        // HL's hostile wild beast (the adult Graphorn): after its warning stare, a player who stays
        // close is charged. The enemy brain replaces it with an enemy body; this module lets it go.
        if let (Some(def), Some(wild)) = (crate::enemies::wild_enemy_def(&beast.species), wild.as_deref_mut())
            && aggressive
            && brain.capture.is_none()
            && !matches!(brain.doing, Doing::Held | Doing::Provoked)
            && let Some((target, d)) = prey.iter().map(|(pe, pp)| (*pe, pp.distance(here))).min_by(|a, b| a.1.total_cmp(&b.1))
            && (d <= PROVOKE_NOW_M || (d <= PROVOKE_M && brain.watch_since.is_some_and(|t| now - t >= PROVOKE_S)))
        {
            brain.doing = Doing::Provoked;
            if let Some(den) = bs.dens.get_mut(brain.den) {
                den.agents.retain(|a| *a != e);
                den.refill_at = now + lock.as_deref().map_or(DEN_REFILL_S.get(), |l| l.refill_s(den.center, DEN_REFILL_S.get()));
            }
            wild.0.push(crate::enemies::WildProvoke { body: e, def: def.to_owned(), feet: here, home: center, target });
            info!("beasts: a {} turns on a player {d:.1} m away", beast.species);
            continue;
        }
        if matches!(brain.doing, Doing::Provoked) {
            continue;
        }
        let doing = match brain.doing {
            Doing::Held if brain.capture.is_some() => Doing::Held,
            Doing::Held => Doing::Flee { until: now + 3.0, dir: (here - threat.unwrap_or(center)).with_y(0.0).normalize_or(Vec3::X) },
            Doing::Flee { until, dir } if now < until => Doing::Flee { until, dir },
            Doing::Watch { until } if now < until && threat.is_some() => Doing::Watch { until },
            _ if threat.is_some() && aggressive => {
                if !matches!(brain.doing, Doing::Watch { .. }) {
                    // HL's alert: the beast rears up / stares (the `alert` overlay).
                    cs.action = 1;
                    cs.action_seq = cs.action_seq.wrapping_add(1);
                }
                Doing::Watch { until: now + 2.0 }
            }
            _ if threat.is_some() => {
                let away = (here - threat.unwrap_or(here)).with_y(0.0).normalize_or(Vec3::X);
                let jitter = (bs.rand() - 0.5) * 0.8;
                Doing::Flee { until: now + 2.5 + bs.rand() * 1.5, dir: Quat::from_rotation_y(jitter) * away }
            }
            Doing::Flee { .. } | Doing::Watch { .. } => Doing::Graze { until: now + 3.0 + 5.0 * bs.rand() },
            Doing::Graze { until } if now >= until => {
                if bs.rand() < 0.35 {
                    // HL's foraging idle (the `forage` overlay), then another rest.
                    cs.action = 0;
                    cs.action_seq = cs.action_seq.wrapping_add(1);
                    Doing::Graze { until: now + 4.0 + 4.0 * bs.rand() }
                } else {
                    let (a, r) = (bs.rand() * std::f32::consts::TAU, radius * bs.rand().sqrt());
                    Doing::Amble { to: center + Vec3::new(a.cos() * r, 0.0, a.sin() * r) }
                }
            }
            Doing::Amble { to } if to.with_y(0.0).distance(here.with_y(0.0)) < 0.6 => Doing::Graze { until: now + 4.0 + 8.0 * bs.rand() },
            d => d,
        };
        brain.doing = doing;
        if matches!(doing, Doing::Watch { .. }) {
            brain.watch_since.get_or_insert(now);
        } else {
            brain.watch_since = None;
        }
        let (want, phase) = match doing {
            Doing::Graze { .. } => (Vec3::ZERO, Phase::Idle),
            Doing::Held | Doing::Provoked => (Vec3::ZERO, Phase::Alert),
            Doing::Watch { .. } => {
                face = threat;
                (Vec3::ZERO, Phase::Alert)
            }
            Doing::Amble { to } => ((to - here).with_y(0.0).normalize_or_zero() * spec.walk, Phase::Patrol),
            Doing::Flee { dir, .. } => (dir * spec.run, Phase::Flee),
        };
        let mut new = here;
        if want.length_squared() > 1e-4 {
            let step = want * dt;
            let spatial = set.p0();
            let dir = Dir3::new(step).unwrap_or(Dir3::X);
            if spatial.cast_ray(here + Vec3::Y * 0.5, dir, step.length() + 0.4, true, &filter).is_some() {
                brain.doing = match brain.doing {
                    Doing::Flee { until, dir } => Doing::Flee { until, dir: Quat::from_rotation_y(if bs.rand() < 0.5 { 1.1 } else { -1.1 }) * dir },
                    _ => Doing::Graze { until: now + 1.0 + 2.0 * bs.rand() },
                };
            } else {
                match nav::snap_to_ground(&spatial, &filter, here + step, 1.5) {
                    // Don't wander off: a den's beasts keep within ~3x its radius.
                    Some(g) if g.with_y(0.0).distance(center.with_y(0.0)) < radius * 3.0 + 8.0 => new = g,
                    _ => {
                        brain.doing = match brain.doing {
                            Doing::Flee { until, .. } => Doing::Flee { until, dir: (center - here).with_y(0.0).normalize_or(Vec3::X) },
                            _ => Doing::Graze { until: now + 1.0 },
                        }
                    }
                }
            }
        }
        let moved = new.distance(here) > 1e-3;
        let v = if moved { (new - here) / dt } else { Vec3::ZERO };
        moves.push((e, new, v, face));
        if moved || now - brain.stamped > 1.0 || cs.phase != phase {
            *net = NetLoco { tick, grounded: true, ..default() };
            brain.stamped = now;
        }
        if cs.phase != phase {
            cs.phase = phase;
        }
        if let Some(w) = &settings.world {
            let cell = w.cell_at(new);
            if cell != brain.cell {
                brain.cell = cell;
                commands.entity(e).insert(rooms.player_rooms(cell));
            }
        }
    }
    let mut q = set.p1();
    for (e, new, v, face) in moves {
        let Ok((_, mut pos, mut rot, mut tf, mut vel)) = q.get_mut(e) else { continue };
        if pos.0 != new {
            pos.0 = new;
            tf.translation = new;
        }
        let look = face.map(|f| f - new).unwrap_or(v).with_y(0.0);
        if look.length() > 0.05 {
            let r = Quat::from_rotation_y(f32::atan2(-look.x, -look.z));
            rot.0 = r;
            tf.rotation = r;
        }
        if vel.0 != v {
            vel.0 = v;
        }
    }
}

/// Nab-Sack captures: start (validated against HL's `CreatureDefinition`), hold, finish.
fn captures(
    mut commands: Commands,
    time: Res<Time<Real>>,
    timeline: Res<LocalTimeline>,
    cat: Res<CraftCatalog>,
    mut starts: MessageReader<CaptureStart>,
    mut outcomes: MessageWriter<CaptureOutcome>,
    mut bs: ResMut<Beasts>,
    mut players: Query<
        (&Position, &PlayerId, Option<&shared::net::PlayerWorld>, Option<&mut crate::gathering::Crafting>, Option<&mut crate::inventory::Inventory>, Option<&mut crate::persist::Persisted>),
        With<ServerPlayer>,
    >,
    mut agents: Query<(Entity, &Beast, &Position, &Creature, &mut BeastBrain)>,
    lock: Option<Res<crate::vivarium::DenLock>>,
    rules: Option<Res<crate::plots::HusbandryRules>>,
    store: Option<Res<crate::store::Store>>,
    mut seq: Local<u32>,
) {
    let now = time.elapsed_secs();
    let tick = timeline.tick().0;
    let rescue = !shared::ror::enabled() && shared::social::env_on("OPENHL_HIDE_CLOSED_ROOM");
    for s in starts.read() {
        // M01/M07: the beasts live in the Overland; a dungeon's frame overlaps its coordinates.
        if players.get(s.player).is_ok_and(|p| p.2.is_some_and(|w| !crate::dungeons::in_overland(w))) {
            info!("beasts: {:#x}'s capture refused (not in the Overland)", s.player_id);
            outcomes.write(CaptureOutcome::Refused { player: s.player, why: "not here".into() });
            continue;
        }
        let refuse = |why: &str| CaptureOutcome::Refused { player: s.player, why: why.into() };
        let capturing = guards() && agents.iter().any(|a| a.4.capture.is_some_and(|c| c.0 == s.player));
        let Some((e, beast, bpos, creature, mut brain)) = agents.iter_mut().find(|a| a.1.id == s.beast) else {
            outcomes.write(refuse("that beast is gone"));
            continue;
        };
        let Some(row) = cat.creatures.get(&beast.species) else {
            outcomes.write(refuse("not a beast"));
            continue;
        };
        if !row.capturable {
            outcomes.write(refuse("this beast can't be captured"));
            continue;
        }
        if row.only_kneeling {
            outcomes.write(refuse(&format!("a wild {} must be subdued before it can be captured", beast.species)));
            continue;
        }
        if brain.capture.is_some_and(|c| c.0 != s.player) {
            outcomes.write(refuse("someone is already capturing it"));
            continue;
        }
        // Economy Stage C: a poacher raid's dens (`crate::vivarium::DenLock`).
        if let (Some(l), Some(den)) = (lock.as_deref(), bs.dens.get(brain.den))
            && l.holds(den.center)
        {
            outcomes.write(refuse("poachers have the beasts here spooked: clear their camp first"));
            continue;
        }
        let Ok((ppos, _, _, craft, ..)) = players.get(s.player) else { continue };
        let d = ppos.0.distance(bpos.0);
        if d > row.capture_m {
            outcomes.write(refuse(&format!("too far ({d:.1} m; the Nab-Sack reaches {:.1} m)", row.capture_m)));
            continue;
        }
        let keep = match (guards(), craft, rules.as_deref()) {
            (true, Some(c), Some(r)) => crate::vivarium::can_keep(c, &beast.species, r),
            _ => Ok(()),
        };
        if let Some(why) = start_refusal(capturing || (!guards() && brain.capture.is_some()), keep, rescue) {
            outcomes.write(refuse(&why));
            continue;
        }
        // rc98 (progression §7.1, Beast Husbandry 25): a skilled keeper bags beasts faster.
        let secs = crate::crafts::capture_secs(craft.map(|c| &c.skills), row.capture_s).max(0.5);
        brain.capture = Some((s.player, now + secs, row.capture_m * 1.3));
        brain.doing = Doing::Held;
        commands.entity(e).insert(BeingCaptured { by: s.player_id, start_tick: tick, end_tick: tick + shared::combat::ticks(secs) });
        info!("beasts: {:#x} starts capturing a {} ({secs:.1} s)", s.player_id, creature.def);
        outcomes.write(CaptureOutcome::Started { player: s.player, species: beast.species.clone(), secs });
    }
    // Held ones: finish, or let go when the capturer strays / leaves.
    let fallback = crate::plots::HusbandryRules::default();
    let keep_rules = rules.as_deref().unwrap_or(&fallback);
    for (e, beast, bpos, creature, mut brain) in &mut agents {
        let Some((player, end, max_m)) = brain.capture else { continue };
        // rc147: a capturer taken out of the Overland (a dungeon's frame overlaps its coordinates) lets go too.
        // rc148: and one without a collection to keep it in (not loaded, or gone) never takes it from its den.
        let ok = players.get(player).is_ok_and(|(p, _, w, c, i, _)| {
            p.0.distance(bpos.0) <= max_m && (!guards() || w.is_none_or(crate::dungeons::in_overland)) && c.is_some() && i.is_some()
        });
        let let_go = |brain: &mut BeastBrain, commands: &mut Commands, outcomes: &mut MessageWriter<CaptureOutcome>, why: String| {
            brain.capture = None;
            commands.entity(e).remove::<BeingCaptured>();
            outcomes.write(CaptureOutcome::Cancelled { player, why });
        };
        if !ok {
            let_go(&mut brain, &mut commands, &mut outcomes, format!("the {} broke free", beast.species));
            continue;
        }
        if now < end {
            continue;
        }
        let Ok((_, _, _, Some(mut c), Some(mut inv), persisted)) = players.get_mut(player) else { continue };
        // rc148: a collection that filled up during the hold leaves the beast in its den (rc147: it got
        // away for everyone). With the Room closed it is a rescue, as at the start.
        if guards()
            && !rescue
            && let Err(why) = crate::vivarium::can_keep(&c, &beast.species, keep_rules)
        {
            let_go(&mut brain, &mut commands, &mut outcomes, format!("{why}; the {} got away", beast.species));
            continue;
        }
        // rc148: the collection grant (and its store commit) happens in this pass, with the despawn: the
        // beast is either the player's or still in its den, never neither (it used to be granted by
        // `gathering::capture_outcomes`, unordered against this, so a player gone in between lost it).
        let (kept, text, gained) = crate::gathering::keep_captured(&cat, store.as_deref(), keep_rules, (&mut *inv, &mut *c, persisted.map(|p| p.into_inner())), &mut seq, &beast.species, creature.variant);
        let den = brain.den;
        if let Some(d) = bs.dens.get_mut(den) {
            d.agents.retain(|a| *a != e);
            d.refill_at = now + lock.as_deref().map_or(DEN_REFILL_S.get(), |l| l.refill_s(d.center, DEN_REFILL_S.get()));
        }
        bs.captured += 1;
        commands.entity(e).try_despawn();
        info!("beasts: a {} was captured", creature.def);
        outcomes.write(CaptureOutcome::Captured { player, species: beast.species.clone(), ok: kept, text, gained });
    }
}

fn log_beasts(time: Res<Time<Real>>, mut next: Local<f32>, bs: Res<Beasts>, agents: Query<&Beast>) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 10.0;
    if bs.spawned == 0 {
        return;
    }
    let mut by: HashMap<&str, u32> = HashMap::new();
    for a in &agents {
        *by.entry(a.species.as_str()).or_default() += 1;
    }
    info!("beasts: {} live {:?} | spawned {} captured {}", agents.iter().count(), by, bs.spawned, bs.captured);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn den_names() {
        assert_eq!(species_of("Mooncalf_CO_AG_F_X=428434 Y=-229661 Z=-88770"), Some("Mooncalf"));
        assert_eq!(species_of("FwooperDen_COAS_CO_BI_X=520651"), Some("Fwooper"));
        assert_eq!(species_of("JobberKnollTreeDen_COAS_CO_AT_F"), Some("Jobberknoll"));
        assert_eq!(species_of("BP_MoonCalfDen_DarkForest_C"), Some("Mooncalf"));
        assert_eq!(species_of("BP_GiantPurpleToadDen_C"), Some("GiantPurpleToad"));
        assert_eq!(species_of("BP_BeastDen_Marker_C"), None);
        assert!(spec("Mooncalf").is_some_and(|s| s.night_only));
    }

    /// `behave` (now also handing hostile beasts to the enemy brain) initialises in a World.
    #[test]
    fn behave_initialises() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(behave);
        s.initialize(&mut w);
    }

    /// Economy Stage C proof (docs/design/economy.md §10): a poacher raid holds its den — the beast
    /// there can't be captured, and a den emptied while the raid stands refills after the raid's
    /// `refill_s` (3,600 s), not `beasts.den_refill_s` (300 s). Outside the raid's radius nothing changes.
    #[test]
    fn a_raid_blocks_a_dens_refill() {
        use bevy::ecs::message::Messages;
        use lightyear::prelude::{LocalTimeline, PeerId};
        let den_at = Vec3::new(10.0, 0.0, 10.0);
        // Runs one capture of the den's beast under `lock`: (refused?, the den's refill time after the capture).
        let run = |lock: Option<crate::vivarium::DenLock>, finish: bool| -> (Vec<String>, f32) {
            let mut w = World::new();
            w.insert_resource(Time::<Real>::default());
            w.init_resource::<LocalTimeline>();
            let mut cat = CraftCatalog::default();
            cat.creatures.insert("Mooncalf".into(), crate::gathering::CreatureRow { capturable: true, capture_s: 0.5, capture_m: 5.0, ..Default::default() });
            w.insert_resource(cat);
            w.init_resource::<Messages<CaptureStart>>();
            w.init_resource::<Messages<CaptureOutcome>>();
            if let Some(l) = lock {
                w.insert_resource(l);
            }
            let spec = spec("Mooncalf").unwrap();
            w.insert_resource(Beasts { dens: vec![Den { species: "Mooncalf", spec, center: den_at, radius: 7.0, agents: vec![], refill_at: 0.0, source: "test" }], max_agents: 8, rng: 1, next_id: 2, spawned: 0, captured: 0 });
            let player = w
                .spawn((
                    crate::ServerPlayer { link: Entity::PLACEHOLDER, peer: PeerId::Netcode(1), placed: true, spawned_at: 0.0, cell: None },
                    PlayerId(1),
                    Position(den_at),
                    crate::gathering::Crafting::default(),
                    crate::inventory::Inventory::default(),
                ))
                .id();
            let beast = w
                .spawn((
                    Beast { id: 1, species: "Mooncalf".into() },
                    Position(den_at),
                    Creature { kind: "mooncalf".into(), def: "Mooncalf".into(), variant: 0, hostile: false, level: 0, max_hp: 0.0 },
                    BeastBrain { den: 0, doing: Doing::Graze { until: 0.0 }, cell: None, stamped: 0.0, capture: None, watch_since: None },
                ))
                .id();
            w.resource_mut::<Beasts>().dens[0].agents.push(beast);
            w.resource_mut::<Messages<CaptureStart>>().write(CaptureStart { player, player_id: 1, beast: 1 });
            let mut sched = Schedule::default();
            sched.add_systems(captures);
            sched.run(&mut w);
            if finish {
                // The Nab-Sack's time is up (the capture ends on the next pass once `end` is reached).
                if let Some(mut b) = w.get_mut::<BeastBrain>(beast)
                    && let Some(c) = b.capture.as_mut()
                {
                    c.1 = 0.0;
                }
                sched.run(&mut w);
            }
            let outs: Vec<String> = w
                .resource_mut::<Messages<CaptureOutcome>>()
                .drain()
                .map(|o| match o {
                    CaptureOutcome::Started { .. } => "started".to_owned(),
                    CaptureOutcome::Captured { .. } => "captured".to_owned(),
                    CaptureOutcome::Refused { why, .. } | CaptureOutcome::Cancelled { why, .. } => why,
                })
                .collect();
            (outs, w.resource::<Beasts>().dens[0].refill_at)
        };
        // No raid: captured; the den refills after 300 s.
        let (outs, refill) = run(None, true);
        assert_eq!(outs, vec!["started", "captured"]);
        assert_eq!(refill, DEN_REFILL_S.get());
        // A raid camp 30 m away: refused, the den keeps its beast.
        let lock = crate::vivarium::DenLock { center: Some(den_at + Vec3::X * 30.0), radius: 150.0, refill_s: 3600.0, ..Default::default() };
        let (outs, _) = run(Some(lock.clone()), false);
        assert!(outs[0].contains("poachers"), "{outs:?}");
        // Emptied while the raid stands (a beast provoked or caught before the camp went up): 3,600 s.
        assert_eq!(lock.refill_s(den_at, DEN_REFILL_S.get()), 3600.0);
        // A raid elsewhere changes nothing here.
        let far = crate::vivarium::DenLock { center: Some(den_at + Vec3::X * 500.0), ..lock };
        let (outs, refill) = run(Some(far), true);
        assert_eq!((outs.len(), refill), (2, DEN_REFILL_S.get()));
        println!("stage C proof: raid den lock — no raid: captured, refill {} s; raid: \"poachers have the beasts here spooked\", refill {} s; raid 500 m away: captured, refill {} s", DEN_REFILL_S.get(), 3600, DEN_REFILL_S.get());
    }

    /// rc147: two students at one den. A world with one den of `species` (`n` beasts at its centre) and
    /// students A and B beside it.
    struct Contest {
        w: World,
        sched: Schedule,
        a: Entity,
        b: Entity,
        beasts: Vec<Entity>,
    }

    impl Contest {
        fn new(species: &'static str, n: u64) -> Contest {
            use bevy::ecs::message::Messages;
            use lightyear::prelude::{LocalTimeline, PeerId};
            let den_at = Vec3::new(10.0, 0.0, 10.0);
            let mut w = World::new();
            w.insert_resource(Time::<Real>::default());
            w.init_resource::<LocalTimeline>();
            let mut cat = CraftCatalog::default();
            cat.creatures.insert(species.into(), crate::gathering::CreatureRow { capturable: true, capture_s: 3.0, capture_m: 5.0, ..Default::default() });
            w.insert_resource(cat);
            w.insert_resource(crate::plots::HusbandryRules { needs: false, ..Default::default() });
            w.init_resource::<Messages<CaptureStart>>();
            w.init_resource::<Messages<CaptureOutcome>>();
            w.insert_resource(Beasts { dens: vec![Den { species, spec: spec(species).unwrap(), center: den_at, radius: 7.0, agents: vec![], refill_at: 0.0, source: "test" }], max_agents: 8, rng: 1, next_id: n + 1, spawned: 0, captured: 0 });
            let student = |w: &mut World, id: u64, x: f32| {
                w.spawn((crate::ServerPlayer { link: Entity::PLACEHOLDER, peer: PeerId::Netcode(id), placed: true, spawned_at: 0.0, cell: None }, PlayerId(id), Position(den_at + Vec3::X * x), PlayerWorld::Overland, crate::gathering::Crafting::default(), crate::inventory::Inventory::default())).id()
            };
            let (a, b) = (student(&mut w, 1, 1.0), student(&mut w, 2, -1.0));
            let beasts: Vec<Entity> = (1..=n)
                .map(|id| {
                    w.spawn((
                        Beast { id, species: species.into() },
                        Position(den_at),
                        Creature { kind: species.to_ascii_lowercase(), def: species.into(), variant: 0, hostile: false, level: 0, max_hp: 0.0 },
                        BeastBrain { den: 0, doing: Doing::Graze { until: 0.0 }, cell: None, stamped: 0.0, capture: None, watch_since: None },
                    ))
                    .id()
                })
                .collect();
            w.resource_mut::<Beasts>().dens[0].agents = beasts.clone();
            let mut sched = Schedule::default();
            sched.add_systems(captures);
            Contest { w, sched, a, b, beasts }
        }

        fn start(&mut self, who: Entity, beast: u64) {
            let pid = self.w.get::<PlayerId>(who).unwrap().0;
            self.w.resource_mut::<bevy::ecs::message::Messages<CaptureStart>>().write(CaptureStart { player: who, player_id: pid, beast });
        }

        /// One server pass: (player, outcome) in order.
        fn tick(&mut self) -> Vec<(Entity, String)> {
            self.sched.run(&mut self.w);
            self.w
                .resource_mut::<bevy::ecs::message::Messages<CaptureOutcome>>()
                .drain()
                .map(|o| match o {
                    CaptureOutcome::Started { player, .. } => (player, "started".to_owned()),
                    CaptureOutcome::Captured { player, .. } => (player, "captured".to_owned()),
                    CaptureOutcome::Refused { player, why } | CaptureOutcome::Cancelled { player, why } => (player, why),
                })
                .collect()
        }

        /// The Nab-Sack's time is up for every held beast (the next pass finishes them).
        fn time_up(&mut self) {
            for &e in &self.beasts {
                if let Some(mut b) = self.w.get_mut::<BeastBrain>(e)
                    && let Some(c) = b.capture.as_mut()
                {
                    c.1 = 0.0;
                }
            }
        }

        fn refill_at(&self) -> f32 {
            self.w.resource::<Beasts>().dens[0].refill_at
        }

        fn den_agents(&self) -> usize {
            self.w.resource::<Beasts>().dens[0].agents.len()
        }
    }

    /// Same tick: both Nab-Sacks reach the server in one pass. The first message wins, the second is
    /// told someone is capturing it; one Unicorn is captured, the den's refill starts once, and the
    /// loser's later try finds it gone. Nothing is spent by a refused start (a capture costs no item).
    #[test]
    fn two_students_one_unicorn_same_tick() {
        let mut c = Contest::new("Unicorn", 1);
        let (a, b) = (c.a, c.b);
        c.start(a, 1);
        c.start(b, 1);
        assert_eq!(c.tick(), vec![(a, "started".into()), (b, "someone is already capturing it".into())]);
        assert!(c.w.get::<BeingCaptured>(c.beasts[0]).is_some_and(|bc| bc.by == 1));
        c.time_up();
        assert_eq!(c.tick(), vec![(a, "captured".into())]);
        assert_eq!((c.refill_at(), c.den_agents(), c.w.resource::<Beasts>().captured), (DEN_REFILL_S.get(), 0, 1));
        c.start(b, 1);
        assert_eq!(c.tick(), vec![(b, "that beast is gone".into())]);
        assert_eq!(c.w.resource::<Beasts>().captured, 1);
        // B's order is the other way round in the next test world: the first message wins, not the first entity.
        let mut c = Contest::new("Unicorn", 1);
        let (a, b) = (c.a, c.b);
        c.start(b, 1);
        c.start(a, 1);
        assert_eq!(c.tick(), vec![(b, "started".into()), (a, "someone is already capturing it".into())]);
    }

    /// One tick apart, and a second student arriving mid-capture: refused each pass while A holds it;
    /// A's capture is not disturbed (its end time is kept) and finishes once.
    #[test]
    fn two_students_one_unicorn_later_ticks() {
        let mut c = Contest::new("Unicorn", 1);
        let (a, b) = (c.a, c.b);
        c.start(a, 1);
        assert_eq!(c.tick(), vec![(a, "started".into())]);
        let end = c.w.get::<BeastBrain>(c.beasts[0]).unwrap().capture.unwrap().1;
        c.start(b, 1);
        assert_eq!(c.tick(), vec![(b, "someone is already capturing it".into())]);
        for _ in 0..3 {
            c.start(b, 1);
            assert_eq!(c.tick(), vec![(b, "someone is already capturing it".into())]);
        }
        let held = c.w.get::<BeastBrain>(c.beasts[0]).unwrap().capture.unwrap();
        assert_eq!((held.0, held.1), (a, end));
        // A pressing again does not restart (or steal) the hold.
        c.start(a, 1);
        assert_eq!(c.tick(), vec![(a, "you are already capturing one".into())]);
        assert_eq!(c.w.get::<BeastBrain>(c.beasts[0]).unwrap().capture.unwrap().1, end);
        c.time_up();
        c.start(b, 1);
        // The finishing pass: B's start is read first (refused), then A's capture completes.
        assert_eq!(c.tick(), vec![(b, "someone is already capturing it".into()), (a, "captured".into())]);
        assert_eq!((c.refill_at(), c.den_agents()), (DEN_REFILL_S.get(), 0));
    }

    /// One student disconnecting mid-capture: the Unicorn is let go at once (no capture, no refill
    /// timer, still in its den), and the other student can then capture it.
    #[test]
    fn a_capturer_disconnecting_lets_the_beast_go() {
        let mut c = Contest::new("Unicorn", 1);
        let (a, b) = (c.a, c.b);
        c.start(a, 1);
        c.tick();
        c.w.despawn(a);
        assert_eq!(c.tick(), vec![(a, "the Unicorn broke free".into())]);
        let beast = c.beasts[0];
        assert!(c.w.get::<BeingCaptured>(beast).is_none() && c.w.get::<BeastBrain>(beast).unwrap().capture.is_none());
        assert_eq!((c.refill_at(), c.den_agents()), (0.0, 1));
        c.start(b, 1);
        assert_eq!(c.tick(), vec![(b, "started".into())]);
        c.time_up();
        assert_eq!(c.tick(), vec![(b, "captured".into())]);
        assert_eq!((c.refill_at(), c.w.resource::<Beasts>().captured), (DEN_REFILL_S.get(), 1));
        // A capturer taken into a dungeon lets go too (its frame overlaps the Overland's coordinates).
        let mut c = Contest::new("Unicorn", 1);
        let a = c.a;
        c.start(a, 1);
        c.tick();
        c.w.entity_mut(a).insert(PlayerWorld::Dungeon("GobMine_Dungeon_06".into()));
        assert_eq!(c.tick(), vec![(a, "the Unicorn broke free".into())]);
        assert_eq!(c.den_agents(), 1);
    }

    /// A den of several: both students get one each, but one student can't hold two at once (that held
    /// a second beast, or a second den, from everyone else for nothing).
    #[test]
    fn one_nab_sack_at_a_time() {
        let mut c = Contest::new("Puffskein", 3);
        let (a, b) = (c.a, c.b);
        c.start(a, 1);
        c.start(a, 2);
        c.start(b, 2);
        assert_eq!(c.tick(), vec![(a, "started".into()), (a, "you are already capturing one".into()), (b, "started".into())]);
        c.time_up();
        assert_eq!(c.tick(), vec![(a, "captured".into()), (b, "captured".into())]);
        assert_eq!((c.den_agents(), c.w.resource::<Beasts>().captured), (1, 2));
    }

    /// A student whose collection is full is refused before the beast is held (rc146: held for the whole
    /// Nab-Sack time, then "got away", the den emptied for everyone). With the Room closed the capture
    /// goes ahead as a rescue (`gathering::capture_outcomes`).
    #[test]
    fn a_full_collection_is_refused_at_the_start() {
        let full: Result<(), String> = Err("your collection is full (24 beasts)".into());
        assert_eq!(start_refusal(false, full.clone(), false).as_deref(), Some("your collection is full (24 beasts)"));
        assert_eq!(start_refusal(false, full, true), None);
        assert_eq!(start_refusal(true, Ok(()), true).as_deref(), Some("you are already capturing one"));
        assert_eq!(start_refusal(false, Ok(()), false), None);
        // In the world: B's collection is full (the Room-open rule decides from `ror.enabled`).
        let mut c = Contest::new("Unicorn", 1);
        let b = c.b;
        let max = crate::gathering::MAX_BEASTS.get();
        c.w.get_mut::<crate::gathering::Crafting>(b).unwrap().beasts = (0..max as i64).map(|id| crate::store::BeastRow { id, species: "Puffskein".into(), ..Default::default() }).collect();
        c.start(b, 1);
        let out = c.tick();
        if shared::ror::enabled() || !shared::social::env_on("OPENHL_HIDE_CLOSED_ROOM") {
            assert_eq!(out, vec![(b, format!("your collection is full ({max} beasts)"))]);
            assert!(c.w.get::<BeastBrain>(c.beasts[0]).unwrap().capture.is_none());
        } else {
            assert_eq!(out, vec![(b, "started".into())]);
        }
    }

    /// A den never empties under a capture: the capture finishes or is cancelled first.
    #[test]
    fn a_den_keeps_a_beast_being_captured() {
        assert!(den_culls(CULL_M.get() + 1.0, false, false));
        assert!(den_culls(0.0, true, false));
        assert!(!den_culls(0.0, true, true));
        assert!(!den_culls(CULL_M.get() + 1.0, false, true));
        assert!(!den_culls(0.0, false, false));
    }

    /// rc148: the collection grant is in the pass that takes the beast from its den. A player gone right
    /// after that pass (before `gathering::capture_outcomes` answers) keeps the beast: it is in the
    /// store. A player gone before it, or one whose collection is not loaded, leaves it in its den.
    #[test]
    fn a_capture_is_saved_or_stays_in_its_den() {
        let dir = crate::store::tests::scratch("rc148-capture");
        std::fs::create_dir_all(&dir).unwrap();
        let (store, thread) = crate::store::Store::open(&dir.join("store.db")).unwrap();
        let (account, character) = store
            .call_blocking(|r| {
                let a = r.create_account("ava", "h", 1).unwrap().unwrap();
                (a.id, r.save_character(a.id, "Ava", &shared::appearance::Appearance::default(), 1).unwrap().unwrap())
            })
            .unwrap();
        let saved = |store: &crate::store::Store| store.call_blocking(move |r| r.load_crafting(character).unwrap().beasts.iter().map(|b| b.species.clone()).collect::<Vec<_>>()).unwrap();
        let mut c = Contest::new("Unicorn", 1);
        c.w.insert_resource(store.clone());
        let a = c.a;
        let mut p = crate::persist::Persisted::new(account, character, 0.0, None, 60.0);
        p.test_restored(&crate::inventory::Inventory::default());
        c.w.entity_mut(a).insert(p);
        c.start(a, 1);
        assert_eq!(c.tick(), vec![(a, "started".into())]);
        c.time_up();
        c.sched.run(&mut c.w);
        // The player's entity goes in exactly this window.
        c.w.despawn(a);
        let mut answer = Schedule::default();
        answer.add_systems(crate::gathering::capture_outcomes);
        answer.run(&mut c.w);
        let outs: Vec<_> = c.w.resource_mut::<bevy::ecs::message::Messages<CaptureOutcome>>().drain().collect();
        assert!(matches!(outs.as_slice(), [CaptureOutcome::Captured { ok: true, text, .. }] if text == "captured a Unicorn"), "{outs:?}");
        assert_eq!((c.den_agents(), c.w.resource::<Beasts>().captured), (0, 1));
        assert!(c.w.get_entity(c.beasts[0]).is_err(), "the beast left its den once");
        assert_eq!(saved(&store), vec!["Unicorn"], "saved to the character");
        // Gone in the pass before: still in its den, nothing saved.
        let mut c = Contest::new("Unicorn", 1);
        let a = c.a;
        c.start(a, 1);
        c.tick();
        c.time_up();
        c.w.despawn(a);
        assert_eq!(c.tick(), vec![(a, "the Unicorn broke free".into())]);
        assert_eq!((c.den_agents(), c.w.resource::<Beasts>().captured), (1, 0));
        // A capturer whose collection isn't there (not loaded) never takes it from its den.
        let mut c = Contest::new("Unicorn", 1);
        let a = c.a;
        c.start(a, 1);
        c.tick();
        c.w.entity_mut(a).remove::<crate::inventory::Inventory>();
        c.time_up();
        assert_eq!(c.tick(), vec![(a, "the Unicorn broke free".into())]);
        assert_eq!(c.den_agents(), 1);
        assert_eq!(saved(&store), vec!["Unicorn"], "one beast, not two");
        drop((store, thread));
    }

    /// rc148: a collection that filled while the Nab-Sack ran leaves the beast in its den (rc147: it got
    /// away for everyone). With the Room closed it is the rc76 rescue instead.
    #[test]
    fn a_collection_full_at_the_finish_leaves_the_beast() {
        let mut c = Contest::new("Unicorn", 1);
        let a = c.a;
        c.start(a, 1);
        assert_eq!(c.tick(), vec![(a, "started".into())]);
        let max = crate::gathering::MAX_BEASTS.get();
        c.w.get_mut::<crate::gathering::Crafting>(a).unwrap().beasts = (0..max as i64).map(|id| crate::store::BeastRow { id, species: "Puffskein".into(), ..Default::default() }).collect();
        c.time_up();
        let out = c.tick();
        if shared::ror::enabled() || !shared::social::env_on("OPENHL_HIDE_CLOSED_ROOM") {
            assert_eq!(out, vec![(a, format!("your collection is full ({max} beasts); the Unicorn got away"))]);
            assert_eq!((c.den_agents(), c.refill_at()), (1, 0.0));
            assert!(c.w.get::<BeingCaptured>(c.beasts[0]).is_none());
        } else {
            assert_eq!(out, vec![(a, "captured".into())]);
            assert_eq!(c.w.get::<crate::gathering::Crafting>(a).unwrap().beasts.len(), max as usize);
        }
    }

    /// Economy Stage C: `den_spawns` and `captures` read the raid's den lock.
    #[test]
    fn den_systems_initialise() {
        let mut w = World::new();
        let mut s = Schedule::default();
        s.add_systems((den_spawns, captures).chain());
        s.initialize(&mut w).unwrap();
    }
}
