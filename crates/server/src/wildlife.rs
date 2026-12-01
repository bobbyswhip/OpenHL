//! M4b ambient wildlife (docs/design/M4b-enemies.md): HL's deer, hares, owls and cats as
//! cheap server agents — no physics body, no combat, a few rays a second each.
//!
//! - **Where** (game DB + the swept spawn volumes): HL's ambient spawn areas
//!   (`DEV_AmbientCreatureSpawnLocations` "Spawn" boxes with a creature group →
//!   `AmbientCreatureGroupDefinition` frequency → `AmbientCreatureFrequencyDefinition`
//!   density per hectare; cluster sizes and spawn / cull ranges from
//!   `AmbientCreatureDefinition`), plus the placed volumes whose `ItemsToSpawn` name a
//!   creature (a camp's deer, the Astronomy Tower's owl).
//! - **When**: a herd appears when a player comes within the creature's HL spawn range and
//!   is culled beyond its cull range (HL's own numbers, e.g. deer 70 / 100 m).
//! - **Behaviour**: graze / stand, amble about the herd's spot, bolt away from players who
//!   come close (per-kind flee radius and speed); owls circle above their spot.
//! - **Replication**: `Position` / `Rotation` / `LinearVelocity` + `NetLoco` stamped only
//!   when an agent moves (and a keep-alive each second), so a grazing herd costs almost no
//!   bandwidth; clients interpolate them like remote players.

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::collections::HashMap;

use avian3d::prelude::*;
use bevy::prelude::*;
use lightyear::prelude::*;
use rusqlite::{Connection, OpenFlags, types::ValueRef};
use shared::{
    Character,
    enemy::{Creature, CreatureState, Phase},
    net::{NetLoco, PlayerName},
};

use crate::{CellRooms, ServerPlayer, ServerSettings, nav};

#[derive(Clone, Debug)]
pub struct WildlifeConfig {
    pub db: std::path::PathBuf,
    pub volumes: Vec<hlassets::export::encounters::Dov>,
    pub max_agents: usize,
}

/// Per-kind behaviour (ours; HL drives these through its creature AI blueprints).
#[derive(Clone, Copy, Debug)]
struct KindSpec {
    kind: &'static str,
    display: &'static str,
    variants: u8,
    walk: f32,
    run: f32,
    flee_m: f32,
    flies: bool,
    /// Plays HL's foraging / eating clip (client `forage` overlay, action 0) when it stops to graze.
    forages: bool,
    /// Flyers' orbit radius and height above the ground (m).
    orbit: f32,
    alt: f32,
}

const fn ks(kind: &'static str, display: &'static str, variants: u8, walk: f32, run: f32, flee_m: f32) -> KindSpec {
    KindSpec { kind, display, variants, walk, run, flee_m, flies: false, forages: true, orbit: 8.0, alt: 9.0 }
}

fn kind_of(creature: &str) -> Option<KindSpec> {
    Some(match creature {
        "Deer" => KindSpec { forages: false, ..ks("deer", "Deer", 2, 1.3, 9.0, 16.0) },
        "Hare" => KindSpec { forages: false, ..ks("rabbit", "Hare", 1, 0.9, 6.5, 9.0) },
        "GreyCat" | "Kneazle" => KindSpec { forages: false, ..ks("cat", "Cat", 1, 0.8, 4.5, 4.0) },
        "Owl" => KindSpec { flies: true, forages: false, ..ks("owl", "Owl", 1, 5.5, 9.0, 0.0) },
        // HL's other ambient species (AmbientCreatureDefinition): livestock graze and shuffle off from
        // players, small animals dart away, birds scatter; the golden eagle soars high over its area.
        "Sheep" => ks("sheep", "Sheep", 1, 1.0, 6.5, 7.0),
        "Cow" => ks("cow", "Cow", 1, 1.1, 6.0, 8.0),
        "Chicken" => ks("chicken", "Chicken", 1, 0.7, 4.0, 4.0),
        "Grouse" => ks("grouse", "Grouse", 1, 0.8, 4.5, 8.0),
        "Squirrel" => ks("squirrel", "Squirrel", 1, 0.8, 5.5, 6.0),
        "Rat" => ks("rat", "Rat", 1, 0.8, 5.0, 4.0),
        "Toad" => ks("purpletoad", "Toad", 1, 0.6, 2.5, 3.0),
        "GoldenEagle" => KindSpec { flies: true, forages: false, orbit: 45.0, alt: 40.0, ..ks("eagle", "Golden Eagle", 1, 9.0, 12.0, 0.0) },
        // Beasts the world events place (their art / anim sets are the potion-gathering ones).
        "Mooncalf" => ks("mooncalf", "Mooncalf", 1, 0.8, 3.5, 6.0),
        "Puffskein" => ks("puffskein", "Puffskein", 1, 0.6, 3.0, 4.0),
        "Kestrel" => KindSpec { flies: true, forages: false, orbit: 22.0, alt: 22.0, ..ks("kestrel", "Kestrel", 1, 7.0, 10.0, 0.0) },
        _ => return None,
    })
}

struct Herd {
    creature: String,
    spec: KindSpec,
    center: Vec3,
    radius: f32,
    count: (u32, u32),
    wake_m: f32,
    cull_m: f32,
    source: &'static str,
    /// HL's ambient spawn area the herd belongs to (centre, half extents on the ground):
    /// anyone inside it (plus a margin) wakes the area's herds, as HL spawns ambient
    /// creatures around a player who is in one.
    area: Option<(Vec3, Vec2)>,
    agents: Vec<Entity>,
    /// World events retire / revive their herds (conditions: night only, not raining, ...).
    enabled: bool,
}

/// This module's tunables as `wildlife.*` properties (docs/properties/wildlife.md; docs/design/plugins.md §12).
pub mod tuning {
    shared::tunables! {
        prefix = "wildlife";
        /// Margin around an ambient area inside which its herds stay awake (m).
        #[prop(unit = "m", min = 0.0)]
        pub static AREA_MARGIN_M: f32 = 25.0;
    }
}
#[allow(unused_imports)]
pub use self::tuning::*;

impl Herd {
    fn in_area(&self, p: Vec3) -> bool {
        self.area.is_some_and(|(c, h)| (p.x - c.x).abs() < h.x + AREA_MARGIN_M.get() && (p.z - c.z).abs() < h.y + AREA_MARGIN_M.get() && (p.y - c.y).abs() < 60.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Doing {
    Graze { until: f32 },
    Amble { to: Vec3 },
    Flee { until: f32, dir: Vec3 },
    Circle { angle: f32 },
    /// Owls only: landed on a real surface found by a downward raycast from mid-circle (a
    /// roof edge, chimney or tree canopy — whatever the collision under the circle actually
    /// is, not a guessed perch list). Holds at `at` until `until`, then resumes circling.
    Perch { at: Vec3, until: f32 },
    /// Deer / cats: a player at the edge of its flight distance: it stops and looks up (HL's
    /// `DEER_BM_Alert` / `KNEA_BM_Alert`, the client's `alert` overlay, action 1) before it bolts.
    Alert { until: f32 },
}

/// Deer and cats notice a player this many times their flight distance away (2026-10-15 creature
/// gap pass); `OPENHL_WILDLIFE_ALERT=0` turns the alert stop off (they just bolt, as before).
const NOTICE_MUL: f32 = 1.7;
/// No second alert stop within this of the last (s).
const ALERT_GAP_S: f32 = 8.0;

fn alerts_on() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_WILDLIFE_ALERT").map_or(true, |v| v != "0"))
}

/// Kinds whose anim sets carry HL's alert clip (`assets/animsets/deer.ron`, `cat.ron`).
fn alerts(kind: &str) -> bool {
    matches!(kind, "deer" | "cat")
}

#[derive(Component)]
pub struct WildBrain {
    herd: usize,
    doing: Doing,
    cell: Option<usize>,
    stamped: f32,
    /// No alert stop before this.
    next_alert: f32,
}

#[derive(Default, Debug)]
struct Stats {
    spawned: u32,
    culled: u32,
    flees: u32,
    rays: u32,
    ms: f32,
    runs: u32,
    ms_max: f32,
}

#[derive(Resource)]
pub struct Wildlife {
    herds: Vec<Herd>,
    max_agents: usize,
    rng: u64,
    stats: Stats,
}

impl Wildlife {
    /// Registers a herd at run time (a world event's creatures at its locator) and returns its index. `None` when
    /// the creature is not one the wildlife module draws.
    pub fn add_herd(&mut self, creature: &str, center: Vec3, radius: f32, count: (u32, u32), wake_m: f32, cull_m: f32) -> Option<usize> {
        let spec = kind_of(creature)?;
        let count = (count.0.max(1), count.1.max(count.0.max(1)));
        self.herds.push(Herd { creature: creature.into(), spec, center, radius: radius.max(2.0), count, wake_m, cull_m: cull_m.max(wake_m + 10.0), source: "world event", area: None, agents: vec![], enabled: true });
        Some(self.herds.len() - 1)
    }

    /// Whether the wildlife module can draw this creature id.
    pub fn knows(creature: &str) -> bool {
        kind_of(creature).is_some()
    }

    /// Shows or hides a herd (its agents are culled on the next sweep while hidden).
    pub fn set_herd_enabled(&mut self, idx: usize, on: bool) {
        if let Some(h) = self.herds.get_mut(idx) {
            h.enabled = on;
        }
    }

    fn rand(&mut self) -> f32 {
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        (self.rng.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 40) as f32 / (1u64 << 24) as f32
    }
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
        _ => None,
    }
}

fn hash(s: &str, salt: u64) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325 ^ salt, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3))
}

fn load_herds(cfg: &WildlifeConfig, origin: [f32; 3]) -> Result<Vec<Herd>, String> {
    let c = Connection::open_with_flags(&cfg.db, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| format!("{}: {e}", cfg.db.display()))?;
    let err = |e: rusqlite::Error| e.to_string();
    let to_bevy = |x: f64, y: f64, z: f64| Vec3::new((x - origin[0] as f64) as f32, (z - origin[2] as f64) as f32, (y - origin[1] as f64) as f32) * 0.01;
    // Per creature: (min spawn, max spawn, cull, cluster min, max, radius), cm.
    let mut defs: HashMap<String, (f32, f32, f32, u32, u32, f32)> = HashMap::new();
    {
        let mut st = c.prepare("SELECT CreatureID, MinSpawnRange, MaxSpawnRange, CullRange, MinClusterSize, MaxClusterSize, ClusterRadius FROM AmbientCreatureDefinition").map_err(err)?;
        let mut rows = st.query([]).map_err(err)?;
        while let Some(r) = rows.next().map_err(err)? {
            let g = |i: usize| r.get_ref(i).ok().and_then(get_f).unwrap_or(0.0);
            if let Some(id) = r.get_ref(0).ok().and_then(get_s) {
                defs.insert(id, (g(1) as f32, g(2) as f32, g(3) as f32, g(4) as u32, g(5) as u32, g(6) as f32));
            }
        }
    }
    let mut density: HashMap<String, f32> = HashMap::new();
    {
        let mut st = c.prepare("SELECT Frequency, NumPerHectare FROM AmbientCreatureFrequencyDefinition").map_err(err)?;
        let mut rows = st.query([]).map_err(err)?;
        while let Some(r) = rows.next().map_err(err)? {
            if let (Some(k), Some(v)) = (r.get_ref(0).ok().and_then(get_s), r.get_ref(1).ok().and_then(get_f)) {
                density.insert(k, v as f32);
            }
        }
    }
    let mut groups: HashMap<String, Vec<(String, f32)>> = HashMap::new();
    {
        let mut st = c.prepare("SELECT GroupID, CreatureID, Frequency FROM AmbientCreatureGroupDefinition").map_err(err)?;
        let mut rows = st.query([]).map_err(err)?;
        while let Some(r) = rows.next().map_err(err)? {
            let g = |i: usize| r.get_ref(i).ok().and_then(get_s);
            if let (Some(gr), Some(cr), Some(f)) = (g(0), g(1), g(2)) {
                groups.entry(gr).or_default().push((cr, density.get(&f).copied().unwrap_or(1.0)));
            }
        }
    }
    let range = |cr: &str| defs.get(cr).copied().unwrap_or((4000.0, 6000.0, 9000.0, 1, 2, 600.0));
    let mut herds = vec![];
    // HL's ambient spawn areas.
    {
        let mut st = c.prepare("SELECT Name, Type, CreatureGroup, XPos, YPos, ZPos, XExt, YExt FROM DEV_AmbientCreatureSpawnLocations").map_err(err)?;
        let mut rows = st.query([]).map_err(err)?;
        while let Some(r) = rows.next().map_err(err)? {
            let gs = |i: usize| r.get_ref(i).ok().and_then(get_s).unwrap_or_default();
            let gf = |i: usize| r.get_ref(i).ok().and_then(get_f).unwrap_or(0.0);
            if gs(1) != "Spawn" {
                continue;
            }
            let (name, group) = (gs(0), gs(2));
            let center = to_bevy(gf(3), gf(4), gf(5));
            let (ex, ey) = (gf(6) as f32 * 0.01, gf(7) as f32 * 0.01);
            let hectares = (4.0 * ex * ey / 10_000.0).max(0.05);
            for (creature, per_ha) in groups.get(&group).cloned().unwrap_or_default() {
                let Some(spec) = kind_of(&creature) else { continue };
                let (_, max_r, cull, cmin, cmax, cr) = range(&creature);
                let avg = ((cmin + cmax) as f32 * 0.5).max(1.0);
                let n = ((per_ha * hectares / avg) * 0.5).round().clamp(1.0, 4.0) as u32;
                for k in 0..n {
                    let h = hash(&name, k as u64 ^ hash(&creature, 3));
                    let (u, v) = ((h % 1000) as f32 / 1000.0, ((h >> 20) % 1000) as f32 / 1000.0);
                    let p = center + Vec3::new((u * 2.0 - 1.0) * ex * 0.8, 0.0, (v * 2.0 - 1.0) * ey * 0.8);
                    herds.push(Herd {
                        creature: creature.clone(),
                        spec,
                        center: p,
                        radius: (cr * 0.01).max(3.0),
                        count: if spec.flies { (1, 1) } else { (cmin.max(1), cmax.max(cmin.max(1))) },
                        wake_m: (max_r * 0.01).max(25.0),
                        cull_m: (cull * 0.01).max(max_r * 0.01 + 10.0),
                        source: "ambient area",
                        area: Some((center, Vec2::new(ex, ey))),
                        agents: vec![],
                        enabled: true,
                    });
                }
            }
        }
    }
    // Placed volumes naming a creature. Camp scope (`crate::enemies::CampScope`): class-found
    // (renamed) creature volumes HL only loads for a mission are left out too.
    let scope = if crate::enemies::bandit_camps_on() { crate::enemies::CampScope::load(&cfg.db) } else { crate::enemies::CampScope::default() };
    for d in &cfg.volumes {
        let l = d.level.to_ascii_lowercase();
        if l.contains("dungeon") || l.contains("/missions/") || l.contains("/worldevents/") || scope.drop_reason(d).is_some() {
            continue;
        }
        for it in &d.items {
            if it.ty != "CreatureDefinition" {
                continue;
            }
            let Some(spec) = kind_of(&it.name) else { continue };
            let (_, max_r, cull, ..) = range(&it.name);
            herds.push(Herd {
                creature: it.name.clone(),
                spec,
                center: to_bevy(d.center_ue[0], d.center_ue[1], d.center_ue[2]),
                radius: ((d.extent_ue[0].min(d.extent_ue[1])) as f32 * 0.01).clamp(2.0, 25.0),
                count: (it.min.max(1), it.max.max(it.min.max(1))),
                wake_m: (max_r * 0.01).max(30.0),
                cull_m: (cull * 0.01).max(max_r * 0.01 + 10.0),
                source: "spawn volume",
                area: None,
                agents: vec![],
                enabled: true,
            });
        }
    }
    Ok(herds)
}

pub struct WildlifePlugin(pub WildlifeConfig);

impl Plugin for WildlifePlugin {
    fn build(&self, app: &mut App) {
        let origin = app.world().resource::<ServerSettings>().world.as_ref().map_or([354430.0, -443246.0, -83000.0], |w| w.origin_ue_cm);
        match load_herds(&self.0, origin) {
            Ok(list) => {
                let mut by: HashMap<&str, usize> = HashMap::new();
                for h in &list {
                    *by.entry(h.spec.kind).or_default() += 1;
                }
                info!(
                    "wildlife: {} herds ({} from HL's ambient spawn areas, {} from spawn volumes): {:?}",
                    list.len(),
                    list.iter().filter(|h| h.source == "ambient area").count(),
                    list.iter().filter(|h| h.source == "spawn volume").count(),
                    by
                );
                app.insert_resource(Wildlife { herds: list, max_agents: self.0.max_agents, rng: 0x517c_c1b7_2722_0a95, stats: Stats::default() })
                    .add_systems(Update, (herds, behave, log_wildlife).chain());
            }
            Err(e) => warn!("wildlife: disabled ({e})"),
        }
    }
}

/// Herds appear near players and are culled far from them.
pub(crate) fn herds(
    mut commands: Commands,
    time: Res<Time<Real>>,
    timeline: Res<LocalTimeline>,
    mut next: Local<f32>,
    settings: Res<ServerSettings>,
    rooms: Res<CellRooms>,
    mut wl: ResMut<Wildlife>,
    spatial: SpatialQuery,
    players: Query<(&Position, &ServerPlayer, Option<&shared::net::PlayerWorld>), Without<WildBrain>>,
    characters: Query<Entity, With<Character>>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 1.0;
    // rc156: only players in the Overland (`dungeons::overland_eye`).
    let eyes: Vec<Vec3> = players.iter().filter(|(_, sp, w)| sp.placed && crate::dungeons::overland_eye(*w)).map(|(p, ..)| p.0).collect();
    let filter = SpatialQueryFilter::from_excluded_entities(characters.iter().collect::<Vec<_>>());
    let mut alive: usize = wl.herds.iter().map(|h| h.agents.len()).sum();
    let tick = timeline.tick().0;
    for i in 0..wl.herds.len() {
        if !wl.herds[i].enabled {
            if !wl.herds[i].agents.is_empty() {
                let gone = std::mem::take(&mut wl.herds[i].agents);
                wl.stats.culled += gone.len() as u32;
                for a in gone {
                    commands.entity(a).despawn();
                }
            }
            continue;
        }
        let near = eyes.iter().map(|e| e.distance(wl.herds[i].center)).fold(f32::INFINITY, f32::min);
        let in_area = eyes.iter().any(|e| wl.herds[i].in_area(*e));
        if !wl.herds[i].agents.is_empty() && near > wl.herds[i].cull_m && !in_area {
            let gone = std::mem::take(&mut wl.herds[i].agents);
            for a in &gone {
                commands.entity(*a).despawn();
            }
            wl.stats.culled += gone.len() as u32;
            debug!("wildlife: {} herd culled ({near:.0} m)", wl.herds[i].creature);
            continue;
        }
        if !wl.herds[i].agents.is_empty() || (near > wl.herds[i].wake_m && !in_area) || alive >= wl.max_agents {
            continue;
        }
        let (cmin, cmax) = wl.herds[i].count;
        let n = cmin + ((wl.rand() * (cmax - cmin + 1) as f32) as u32).min(cmax - cmin);
        let (spec, center, radius, creature) = (wl.herds[i].spec, wl.herds[i].center, wl.herds[i].radius, wl.herds[i].creature.clone());
        for k in 0..n {
            if alive >= wl.max_agents {
                break;
            }
            let (a, r) = (wl.rand() * std::f32::consts::TAU, radius * wl.rand().sqrt());
            let p = center + Vec3::new(a.cos() * r, 0.0, a.sin() * r);
            // (HL's ambient areas are boxes whose height is only roughly the ground's.)
            let window = if wl.herds[i].area.is_some() { 20.0 } else { 6.0 };
            let Some(ground) = nav::snap_to_ground(&spatial, &filter, p, window) else { continue };
            let feet = if spec.flies { ground + Vec3::Y * (spec.alt + 4.0 * wl.rand()) } else { ground };
            let yaw = wl.rand() * std::f32::consts::TAU;
            let rot = Quat::from_rotation_y(yaw);
            let variant = (wl.rand() * spec.variants as f32) as u8;
            let cell = settings.world.as_ref().and_then(|w| w.cell_at(ground));
            let doing = if spec.flies { Doing::Circle { angle: a } } else { Doing::Graze { until: now + 2.0 + 6.0 * wl.rand() } };
            let e = commands
                .spawn((
                    Name::new(format!("Wildlife {}", spec.display)),
                    PlayerName(spec.display.into()),
                    Creature { kind: spec.kind.into(), def: creature.clone(), variant, hostile: false, level: 0, max_hp: 0.0 },
                    CreatureState { flying: spec.flies, ..default() },
                    Transform::from_translation(feet).with_rotation(rot),
                    Position(feet),
                    Rotation(rot),
                    LinearVelocity::ZERO,
                    NetLoco { tick, grounded: !spec.flies, ..default() },
                    WildBrain { herd: i, doing, cell, stamped: now, next_alert: 0.0 },
                    rooms.player_rooms(cell),
                    Replicate::to_clients(NetworkTarget::All),
                ))
                .id();
            wl.herds[i].agents.push(e);
            wl.stats.spawned += 1;
            alive += 1;
            if k == 0 {
                info!("wildlife: {} x{n} appear at ({:.1}, {:.1}, {:.1}) ({}, nearest player {near:.0} m)", spec.display, ground.x, ground.y, ground.z, wl.herds[i].source);
            }
        }
    }
}

/// 10 Hz: graze, amble, bolt from players, circle (owls); moves are integrated at 10 Hz
/// and clients interpolate between them with the replicated velocity.
pub(crate) fn behave(
    time: Res<Time<Real>>,
    timeline: Res<LocalTimeline>,
    mut next: Local<f32>,
    settings: Res<ServerSettings>,
    rooms: Res<CellRooms>,
    mut commands: Commands,
    mut wl: ResMut<Wildlife>,
    // SpatialQuery reads every Position, so the bodies' transforms are written through a ParamSet.
    mut set: ParamSet<(SpatialQuery, Query<(Entity, &mut Position, &mut Rotation, &mut Transform, &mut LinearVelocity), With<WildBrain>>)>,
    players: Query<(&Position, &ServerPlayer, Option<&shared::net::PlayerWorld>), Without<WildBrain>>,
    characters: Query<Entity, With<Character>>,
    mut agents: Query<(Entity, &mut NetLoco, &mut WildBrain, &mut CreatureState)>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    let dt = 0.1;
    *next = now + dt;
    let t0 = std::time::Instant::now();
    let tick = timeline.tick().0;
    let filter = SpatialQueryFilter::from_excluded_entities(characters.iter().collect::<Vec<_>>());
    // Positions: every player's and every agent's, before anyone moves.
    // rc156: only players in the Overland (`dungeons::overland_eye`).
    let eyes: Vec<Vec3> = players.iter().filter(|(_, sp, w)| sp.placed && crate::dungeons::overland_eye(*w)).map(|(p, ..)| p.0).collect();
    let mut here_of: HashMap<Entity, Vec3> = HashMap::new();
    {
        let q = set.p1();
        for (e, p, ..) in &q {
            here_of.insert(e, p.0);
        }
    }
    let mut moves: Vec<(Entity, Vec3, Vec3)> = vec![];
    let mut rays = 0u32;
    for (e, mut net, mut brain, mut cs) in &mut agents {
        let Some(&here) = here_of.get(&e) else { continue };
        let Some(herd) = wl.herds.get(brain.herd) else { continue };
        let (spec, center, radius) = (herd.spec, herd.center, herd.radius);
        let threat = eyes.iter().filter(|p| p.distance(here) < spec.flee_m).min_by(|a, b| a.distance(here).total_cmp(&b.distance(here))).copied();
        // Decide.
        let doing = match brain.doing {
            // Owls: an occasional downward raycast from mid-circle (mean ~once every 25 s) —
            // if it lands in the roof/treetop band (above the ground snap, below circling
            // altitude), perch there for a while instead of landing on the bare ground or
            // flying through a roof. A miss (open sky under this point in the circle, or a
            // hit too close to the ground / too high) just keeps circling.
            Doing::Circle { angle } if spec.flies && spec.orbit < 20.0 && wl.rand() < dt * 0.004 => {
                rays += 1;
                let hit = set.p0().cast_ray(here, Dir3::NEG_Y, 30.0, true, &filter);
                match hit {
                    Some(hit) if (center.y + 1.5..center.y + 9.0).contains(&(here.y - hit.distance)) => {
                        Doing::Perch { at: here - Vec3::Y * (hit.distance - 0.05), until: now + 8.0 + 12.0 * wl.rand() }
                    }
                    _ => Doing::Circle { angle: angle + dt * spec.walk / spec.orbit },
                }
            }
            Doing::Circle { angle } => Doing::Circle { angle: angle + dt * spec.walk / spec.orbit },
            Doing::Perch { until, .. } if now >= until => Doing::Circle { angle: wl.rand() * std::f32::consts::TAU },
            Doing::Flee { until, dir } if now < until => Doing::Flee { until, dir },
            _ if threat.is_some() => {
                let away = (here - threat.unwrap_or(here)).with_y(0.0).normalize_or(Vec3::X);
                let jitter = (wl.rand() - 0.5) * 0.8;
                wl.stats.flees += 1;
                Doing::Flee { until: now + 2.5 + wl.rand() * 1.5, dir: Quat::from_rotation_y(jitter) * away }
            }
            Doing::Flee { .. } => Doing::Graze { until: now + 3.0 + 5.0 * wl.rand() },
            Doing::Alert { until } if now < until => Doing::Alert { until },
            Doing::Alert { .. } => Doing::Graze { until: now + 2.0 + 3.0 * wl.rand() },
            Doing::Graze { .. } | Doing::Amble { .. }
                if alerts_on() && alerts(spec.kind) && now >= brain.next_alert && eyes.iter().any(|p| p.distance(here) < spec.flee_m * NOTICE_MUL) =>
            {
                brain.next_alert = now + ALERT_GAP_S;
                cs.action = 1;
                cs.action_seq = cs.action_seq.wrapping_add(1);
                Doing::Alert { until: now + 1.6 + 0.8 * wl.rand() }
            }
            Doing::Graze { until } if now >= until => {
                let (a, r) = (wl.rand() * std::f32::consts::TAU, radius * wl.rand().sqrt());
                Doing::Amble { to: center + Vec3::new(a.cos() * r, 0.0, a.sin() * r) }
            }
            Doing::Amble { to } if to.with_y(0.0).distance(here.with_y(0.0)) < 0.6 => Doing::Graze { until: now + 4.0 + 8.0 * wl.rand() },
            d => d,
        };
        let was_grazing = matches!(brain.doing, Doing::Graze { .. });
        brain.doing = doing;
        // Stopping to graze plays HL's forage / eating clip once (replicated as a one-shot action).
        if spec.forages && !was_grazing && matches!(doing, Doing::Graze { .. }) {
            cs.action = 0;
            cs.action_seq = cs.action_seq.wrapping_add(1);
        }
        // Move.
        let (want, phase) = match doing {
            Doing::Graze { .. } => (Vec3::ZERO, Phase::Idle),
            Doing::Alert { .. } => (Vec3::ZERO, Phase::Alert),
            Doing::Amble { to } => ((to - here).with_y(0.0).normalize_or_zero() * spec.walk, Phase::Patrol),
            Doing::Flee { dir, .. } => (dir * spec.run, Phase::Flee),
            Doing::Circle { angle } => {
                let r = spec.orbit;
                let goal = center + Vec3::new(angle.cos() * r, 0.0, angle.sin() * r);
                ((goal - here).with_y(0.0).normalize_or_zero() * spec.walk, Phase::Patrol)
            }
            Doing::Perch { at, .. } => {
                let to = at - here;
                if to.length() > 0.6 { (to.normalize_or_zero() * spec.walk, Phase::Patrol) } else { (Vec3::ZERO, Phase::Idle) }
            }
        };
        let perching = matches!(doing, Doing::Perch { .. });
        let mut new = here;
        if want.length_squared() > 1e-4 {
            let step = want * dt;
            let spatial = set.p0();
            // Don't walk into walls / off cliffs: a chest-high ray and the ground under the step.
            let dir = Dir3::new(step).unwrap_or(Dir3::X);
            rays += 1;
            let blocked = !spec.flies && spatial.cast_ray(here + Vec3::Y * 0.5, dir, step.length() + 0.4, true, &filter).is_some();
            if blocked {
                // Something in the way: veer (a bolting animal swerves; an ambling one stops).
                brain.doing = match brain.doing {
                    Doing::Flee { until, dir } => Doing::Flee { until, dir: Quat::from_rotation_y(if wl.rand() < 0.5 { 1.1 } else { -1.1 }) * dir },
                    _ => Doing::Graze { until: now + 1.0 + 2.0 * wl.rand() },
                };
            } else if spec.flies {
                new = here + step;
                if !perching {
                    // Circling/fleeing: the want vector is horizontal-only, so hold altitude
                    // with a small idle bob instead of drifting on dt rounding.
                    new.y = here.y + (now * 0.7 + e.index().index() as f32).sin() * 0.05;
                }
                // Perching: `want` already has its own y (descending/climbing to `at`), so the
                // owl actually lands on what the raycast found instead of staying at circling
                // altitude.
            } else {
                rays += 1;
                match nav::snap_to_ground(&spatial, &filter, here + step, 1.5) {
                    Some(g) => new = g,
                    None => {
                        brain.doing = match brain.doing {
                            Doing::Flee { until, dir } => Doing::Flee { until, dir: -dir },
                            _ => Doing::Graze { until: now + 1.0 },
                        }
                    }
                }
            }
        }
        let moved = new.distance(here) > 1e-3;
        let v = if moved { (new - here) / dt } else { Vec3::ZERO };
        moves.push((e, new, v));
        // Stamp the state when it changed (and once a second as a keep-alive).
        if moved || now - brain.stamped > 1.0 || cs.phase != phase {
            *net = NetLoco { tick, grounded: !spec.flies, ..default() };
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
    for (e, new, v) in moves {
        let Ok((_, mut pos, mut rot, mut tf, mut vel)) = q.get_mut(e) else { continue };
        if pos.0 != new {
            pos.0 = new;
            tf.translation = new;
        }
        let flat = v.with_y(0.0);
        if flat.length() > 0.05 {
            let r = Quat::from_rotation_y(f32::atan2(-flat.x, -flat.z));
            rot.0 = r;
            tf.rotation = r;
        }
        if vel.0 != v {
            vel.0 = v;
        }
    }
    let ms = t0.elapsed().as_secs_f32() * 1000.0;
    let s = &mut wl.stats;
    s.rays += rays;
    s.ms += ms;
    s.runs += 1;
    s.ms_max = s.ms_max.max(ms);
}

fn log_wildlife(time: Res<Time<Real>>, mut next: Local<f32>, mut wl: ResMut<Wildlife>, agents: Query<&WildBrain>) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 10.0;
    if wl.stats.spawned == 0 {
        return;
    }
    let mut by: HashMap<&str, u32> = HashMap::new();
    for a in &agents {
        if let Some(h) = wl.herds.get(a.herd) {
            *by.entry(h.spec.kind).or_default() += 1;
        }
    }
    let s = &wl.stats;
    info!(
        "wildlife: {} agents {:?} | spawned {} culled {} | flees {} | {:.0} rays/s | cpu mean {:.2} ms max {:.2} ms per 10 Hz step",
        agents.iter().count(),
        by,
        s.spawned,
        s.culled,
        s.flees,
        s.rays as f32 / 10.0,
        if s.runs > 0 { s.ms / s.runs as f32 } else { 0.0 },
        s.ms_max
    );
    wl.stats.rays = 0;
    wl.stats.ms_max = 0.0;
}

#[cfg(test)]
mod alert_tests {
    use super::*;

    /// Deer and cats stop and look up (HL's alert clips) before they bolt; nobody else does.
    #[test]
    fn alert_kinds() {
        assert!(alerts("deer") && alerts("cat"));
        assert!(!alerts("owl") && !alerts("sheep"));
        assert!(kind_of("Deer").is_some_and(|k| k.flee_m * NOTICE_MUL > k.flee_m));
    }

    #[test]
    fn behave_initialises() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(behave);
        s.initialize(&mut w);
    }
}
