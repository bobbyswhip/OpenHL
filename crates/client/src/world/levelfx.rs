//! Level-placed VFX (research missing-content #1): HL's `NiagaraComponent`s and WorldFX presets
//! placed in the levels themselves — the Forbidden Forest's fireflies, bees, pollen and dust
//! motes of the `_VFX` sublevels, waterfall and cliff mist, grounded leaves, bird and bat
//! swarms, fountain streams, drips, steam — from each tier's `vfx.json` layer
//! (`hlassets::export::levelfx`). They play through HL's own Niagara runtime
//! (`crate::spellvfx`: HL's compiled scripts, renderers, materials), never a stand-in; Cascade
//! (`P_*`: the waterfalls, mist, drips, steam, fountains) through `hlassets::cascade`'s CPU
//! simulation on the same renderers. A system the runtime cannot run is listed in the log, not
//! drawn (with `OPENHL_CASCADE=0`, every Cascade one).
//!
//! - **Loading**: a tier's Niagara systems are asked of the spell library on demand
//!   (`spellvfx::late::LateSystems`), so only the systems near the player are compiled.
//! - **Culling like HL**: a component plays while the camera is within its reach — the preset's
//!   `*CullingDistanceMeters` or the component's max draw distance, else [`DEFAULT_REACH_M`]
//!   (clamped to [`MIN_REACH_M`]..[`MAX_REACH_M`]) — and stops beyond reach × [`HYSTERESIS`].
//!   HL's own scalability then applies per system inside the runtime (its effect type's max
//!   distance / instance count, distance-reduced ticking).
//! - **Rules**: WorldFX preset rules (`OnlyNight`, `OnlyDay,NoWinter`, `SpringOrSummer`,
//!   `OnlyDayAndNoRain`, ...) follow our day/night, season and weather.
//! - **Cost cap**: at most [`MAX_PLAYING`] at once (nearest first, atmosphere — fireflies, mist,
//!   dust, pollen, moths — weighted ahead), at most [`STARTS_PER_TICK`] new ones per 0.25 s, and
//!   a frame-time governor that lowers the cap while frames run long ([`Governor`]).
//! - **No doubles**: a component the objects layer already draws (its own HL Niagara or CPU
//!   emitter on the same spot, `objects::ambient_fx` / `objects::vfx`) is left to it.
//!
//! - **Ambient volumes** (`k: "volume"`, HL's `BP_VFX_Trigger_Volume_C`: the pollen, dust,
//!   flies and leaves that drift around the player): while the player is inside a volume's box,
//!   its systems play on an anchor that rides the player, moved every [`VOLUME_OFFSET_TICK_S`]
//!   to the player's position + velocity x the volume's `Offset Amount` (HL's `BP_VFX_Container`
//!   "Offset Postiion" timer); on leaving, they are deactivated where they stand and finish their
//!   particles. No day/night rule (HL has none on these; `User.controlByWeather` is the
//!   systems' own weather hook). At most [`VOLUMES_MAX`] volumes at once (nearest box centre
//!   first); the A/B test switches them with the rest of the layer.
//!
//! `OPENHL_LEVEL_VFX=0` turns the layer off (export and client); `OPENHL_LEVEL_VFX_MAX=<n>` sets
//! the cap. `OPENHL_AMB_VOLUMES=0` turns the ambient volumes off (export and client),
//! `OPENHL_AMB_VOLUMES_MAX=<n>` sets their cap, `OPENHL_AMB_VOLUMES_LOG=1` logs each enter / exit.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use bevy::{
    prelude::*,
    tasks::{AsyncComputeTaskPool, Task, block_on, futures_lite::future},
};
use serde::Deserialize;

use super::tier::{LayerReady, LoadLayer, TierId, TierLayerAppExt, UnloadLayer};

pub const LAYER_FILE: &str = "vfx.json";
/// Reach of a component with no culling distance of its own (m).
pub const DEFAULT_REACH_M: f32 = 50.0;
pub const MIN_REACH_M: f32 = 15.0;
/// Farthest anything plays (HL's bird swarms cull at 200-300 m; their cost is not worth it).
pub const MAX_REACH_M: f32 = 150.0;
/// Stop beyond reach × this (no flicker at the edge).
pub const HYSTERESIS: f32 = 1.15;
/// Most level effects playing at once (`OPENHL_LEVEL_VFX_MAX`).
pub const MAX_PLAYING: usize = 32;
/// Fewest the governor leaves.
const MIN_PLAYING: usize = 8;
/// New effects started per tick (spreads spawn and pipeline cost).
pub const STARTS_PER_TICK: usize = 4;
const TICK_S: f32 = 0.25;
/// An objects-layer emitter this close (m) draws the component itself.
const OBJECT_DEDUPE_M: f32 = 0.35;
/// Ambient volumes active at once (`OPENHL_AMB_VOLUMES_MAX`).
pub const VOLUMES_MAX: usize = 4;
/// HL's `BP_VFX_Container` moves to player + velocity x `Offset Amount` on this timer (s).
pub const VOLUME_OFFSET_TICK_S: f32 = 0.3;
/// Leaving needs this much (m) past the box (UE's capsule-vs-box overlap ends a capsule radius
/// out; no flicker at the edge).
const VOLUME_EXIT_MARGIN_M: f32 = 0.5;
/// Player speeds above this (m/s) are teleports / respawns, not movement.
const VOLUME_MAX_SPEED: f32 = 40.0;

/// `OPENHL_AMB_VOLUMES=0` turns HL's ambient trigger volumes off.
pub fn volumes_enabled() -> bool {
    hlassets::decode::level::vfx_volumes_enabled()
}

/// `OPENHL_LEVEL_VFX_AB_VOLUMES=1`: the A/B switches the ambient volumes only.
fn ab_volumes_only() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_LEVEL_VFX_AB_VOLUMES").is_ok_and(|v| v == "1"))
}

fn volumes_max() -> usize {
    std::env::var("OPENHL_AMB_VOLUMES_MAX").ok().and_then(|v| v.parse().ok()).unwrap_or(VOLUMES_MAX)
}

pub fn enabled() -> bool {
    hlassets::export::levelfx::enabled()
}

// ---------------------------------------------------------------------------
// Data
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct VfxJson {
    #[serde(default)]
    vfx: Vec<VfxRec>,
}

#[derive(Deserialize)]
struct VfxRec {
    k: String,
    s: String,
    t: Vec<f32>,
    #[serde(default)]
    q: Vec<f32>,
    #[serde(default)]
    c: f32,
    #[serde(default)]
    r: Option<String>,
    #[serde(default)]
    u: BTreeMap<String, Vec<serde_json::Number>>,
    /// Owner actor class.
    #[serde(default)]
    a: String,
    /// The owner's objects-layer family, when the objects layer runs that actor.
    #[serde(default)]
    o: Option<String>,
    /// `<level>:<actor>.<component | volume entry>`.
    #[serde(default)]
    src: String,
    /// Ambient volume records (`k: "volume"`): the system's kind, the Box's unscaled half extent
    /// (UE cm), `Offset Amount` (s).
    #[serde(default)]
    vk: Option<String>,
    #[serde(default)]
    b: Vec<f32>,
    #[serde(default)]
    off: Option<f32>,
}

/// One of HL's ambient trigger volumes (see the module doc).
pub struct Volume {
    /// Box centre (Bevy m).
    pub pos: Vec3,
    pub rot_ue: [f32; 4],
    /// Half extent along the box's own axes, scale applied (UE axes, m).
    pub half_m: Vec3,
    pub offset_s: f32,
    /// `<level>:<actor>`.
    pub name: String,
    systems: Vec<(Arc<str>, Arc<Vec<(String, Vec<f32>)>>)>,
    active: Option<ActiveVolume>,
}

struct ActiveVolume {
    anchor: Entity,
    effects: Vec<Entity>,
}

impl Volume {
    /// `p` (Bevy m) in the box's local frame (UE axes, m).
    pub fn local(&self, p: Vec3) -> Vec3 {
        let d = p - self.pos;
        let q = Quat::from_array(self.rot_ue);
        let q = if q.is_finite() && q.length_squared() > 1e-6 { q.normalize() } else { Quat::IDENTITY };
        q.inverse() * Vec3::new(d.x, d.z, d.y)
    }

    /// Whether `p` is inside the box grown by `margin` m on every side.
    pub fn contains(&self, p: Vec3, margin: f32) -> bool {
        let l = self.local(p).abs();
        l.x <= self.half_m.x + margin && l.y <= self.half_m.y + margin && l.z <= self.half_m.z + margin
    }
}

/// Whether a component of an actor of `class` (objects-layer `family`) is the level's to play:
/// HL's plain FX actors (`WorldFXPresetActor`, `WorldFXActor`, `NiagaraActor`, Cascade `Emitter`)
/// and VFX Blueprints (`VFX_BP_*`: fountains, classroom lights); an objects-layer actor only when
/// it is pure dressing (family `vfx`; what that layer draws itself is skipped on the spot). Every
/// other Blueprint's FX belong to its gameplay (torches lit by state, spider eggs, dive spots,
/// collectibles, puzzle beacons): left to the systems that run it.
pub fn plays_actor(class: &str, family: Option<&str>) -> bool {
    match family {
        Some(f) => f == "vfx",
        None => matches!(class, "WorldFXPresetActor" | "WorldFXActor" | "NiagaraActor" | "Emitter" | "") || class.starts_with("VFX_BP_"),
    }
}

/// A WorldFX preset rule (`DT_WorldFXPreset_*` `Rule.Name`), parsed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rule {
    pub day_only: bool,
    pub night_only: bool,
    pub no_winter: bool,
    pub spring_or_summer: bool,
    pub no_rain: bool,
    /// A token we do not know (plays; listed once).
    pub unknown: bool,
}

impl Rule {
    /// `OnlyDay,NoWinter`, `OnlyNightAndSpringOrSummer`, `OnlyDayAndNoRain`, `NotWinter`, ...
    pub fn parse(s: &str) -> Rule {
        let mut r = Rule::default();
        for tok in s.split(',').flat_map(|t| t.split("And")).map(str::trim).filter(|t| !t.is_empty()) {
            match tok.to_ascii_lowercase().as_str() {
                "none" => {}
                "onlyday" => r.day_only = true,
                "onlynight" => r.night_only = true,
                "notwinter" | "nowinter" => r.no_winter = true,
                "springorsummer" => r.spring_or_summer = true,
                "norain" => r.no_rain = true,
                // HL's arachnophobia mode is not a setting here: its spiders always show.
                "notarachnophobiamode" => {}
                _ => r.unknown = true,
            }
        }
        r
    }

    pub fn passes(&self, night: bool, season: super::seasons::Season, raining: bool) -> bool {
        use super::seasons::Season;
        !(self.day_only && night)
            && !(self.night_only && !night)
            && !(self.no_winter && season == Season::Winter)
            && !(self.spring_or_summer && !matches!(season, Season::Spring | Season::Summer))
            && !(self.no_rain && raining)
    }
}

/// How far (m) a component with HL culling distance `cull_m` (0 = none) plays.
pub fn reach_of(cull_m: f32) -> f32 {
    if cull_m > 0.0 { cull_m.clamp(MIN_REACH_M, MAX_REACH_M) } else { DEFAULT_REACH_M }
}

/// Atmosphere first: these systems' distance counts for less when choosing what plays (waterfalls:
/// what the player sees most of the level effects).
pub fn weight_of(system: &str) -> f32 {
    let n = system.rsplit('/').next().unwrap_or(system).to_ascii_lowercase();
    if ["firefl", "mist", "fog", "dust", "pollen", "moth", "mote", "grotto", "waterfall", "streamfall"].iter().any(|k| n.contains(k)) { 1.6 } else { 1.0 }
}

/// Whether the layer plays records of this kind (`niagara`, or `cascade` unless `OPENHL_CASCADE=0`).
fn plays_kind(kind: &str) -> bool {
    kind == "niagara" || (kind == "cascade" && hlassets::cascade::enabled())
}

/// A user-parameter value from the layer: floats as numbers, ints / bools as their bits (u64).
fn user_value(n: &serde_json::Number) -> f32 {
    match n.as_u64() {
        Some(b) if n.is_u64() && b > (1 << 24) => f32::from_bits(b as u32),
        _ => n.as_f64().unwrap_or(0.0) as f32,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Idle,
    Playing,
    /// The library could not load the system (listed, not retried).
    Unavailable,
}

struct Placed {
    system: Arc<str>,
    pos: Vec3,
    rot_ue: [f32; 4],
    scale_ue: [f32; 3],
    reach: f32,
    weight: f32,
    rule: Rule,
    user: Arc<Vec<(String, Vec<f32>)>>,
    state: State,
    live: Vec<Entity>,
    /// Not restarted before this time (its effect ended by itself: HL's scalability culled it, or
    /// a one-shot system finished).
    retry_at: f32,
}

struct TierFx {
    tier: TierId,
    task: Option<Task<anyhow::Result<VfxJson>>>,
    placed: Vec<Placed>,
    volumes: Vec<Volume>,
    /// Its systems were asked of the spell library.
    requested: bool,
}

#[derive(Resource, Default)]
struct LevelFx {
    tiers: Vec<TierFx>,
    /// Cascade systems seen with the Cascade runtime off (`OPENHL_CASCADE=0`): system → components.
    cascade: BTreeMap<String, usize>,
    /// Systems the library could not load (Niagara, or Cascade needing what is not built):
    /// system → components.
    unavailable: BTreeMap<String, usize>,
    unknown_rules: BTreeMap<String, usize>,
    /// Components left to their actor's gameplay ([`plays_actor`]): actor class → components.
    gameplay: BTreeMap<String, usize>,
    governor: Governor,
    /// Last summary logged (to log only on change).
    last_log: String,
    /// Dev A/B ([`ab_test`]): playback held off for this phase.
    ab_off: bool,
}

/// Dev A/B (`OPENHL_LEVEL_VFX_AB=<secs>`): playback alternates off / on every `secs` (starting
/// off), each phase's frame times are logged (`levelfx A/B:` mean / p50 / p95 / p99 ms, frames,
/// effects playing), and with `OPENHL_LEVEL_VFX_SHOTS=<dir>` a screenshot is taken 80 % into
/// every phase (`<dir>/ab_<n>_<on|off>.png`). `OPENHL_LEVEL_VFX_AB_PHASES=<n>` ends the test after
/// n phases with playback on (later `--views` shots then see the effects).
/// `OPENHL_LEVEL_VFX_AB_VOLUMES=1` switches only the ambient volumes (placed effects keep playing),
/// so the phases measure the volumes alone. Inert unless set.
#[derive(Default)]
struct AbTest {
    period: Option<f32>,
    phases: Option<u32>,
    phase: u32,
    phase_start: f32,
    frames: Vec<f32>,
    shot_taken: bool,
}

/// Lowers the playing cap while frames run long, raises it back when they are short again
/// (owner rule: no frame drops for atmosphere). Smoothed over ~1 s of frames.
#[derive(Debug, Clone)]
pub struct Governor {
    pub cap: usize,
    pub max: usize,
    ema_ms: f32,
    cooldown: f32,
}

impl Default for Governor {
    fn default() -> Self {
        let max = std::env::var("OPENHL_LEVEL_VFX_MAX").ok().and_then(|v| v.parse().ok()).unwrap_or(MAX_PLAYING);
        Governor { cap: max, max, ema_ms: 0.0, cooldown: 0.0 }
    }
}

impl Governor {
    /// Frames slower than this (ms, smoothed) shrink the cap; faster than `GROW_MS` grow it.
    pub const SHRINK_MS: f32 = 25.0;
    pub const GROW_MS: f32 = 18.0;

    pub fn frame(&mut self, dt_s: f32) {
        let ms = dt_s * 1000.0;
        // Ignore single hitches (loading): they are not the effects' steady cost.
        let ms = if self.ema_ms > 0.0 { ms.min(self.ema_ms * 3.0) } else { ms };
        self.ema_ms = if self.ema_ms <= 0.0 { ms } else { self.ema_ms + (ms - self.ema_ms) * 0.05 };
        self.cooldown -= dt_s;
        if self.cooldown > 0.0 {
            return;
        }
        if self.ema_ms > Self::SHRINK_MS && self.cap > MIN_PLAYING.min(self.max) {
            self.cap = (self.cap.saturating_sub(4)).max(MIN_PLAYING.min(self.max));
            self.cooldown = 2.0;
        } else if self.ema_ms < Self::GROW_MS && self.cap < self.max {
            self.cap = (self.cap + 2).min(self.max);
            self.cooldown = 2.0;
        }
    }
}

pub(super) fn build(app: &mut App) {
    if !enabled() {
        info!("levelfx: OPENHL_LEVEL_VFX=0 — level-placed VFX off");
        return;
    }
    app.init_resource::<LevelFx>()
        .add_message::<LayerReady>()
        .register_tier_layer(LAYER_FILE)
        .add_observer(on_load)
        .add_observer(on_unload)
        .add_systems(Update, (poll, ab_test, drive, drive_volumes).chain())
        .add_systems(Update, feed_environment_globals);
}

/// `OPENHL_NPC_ENV_GLOBALS=0` leaves HL's `NPC_EnvironmentalGlobals` collection unset for Niagara.
pub fn env_globals_enabled() -> bool {
    !std::env::var("OPENHL_NPC_ENV_GLOBALS").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off"))
}

/// The day/night and season values of HL's `NPC_EnvironmentalGlobals` Niagara parameter collection
/// (`[(name, value)]`): `DayNightLerp` = `Day` = our day rig weight (1 = day), `Night` = 1 - it,
/// `Season` / `SeasonSmooth` = HL's season index (Fall 1, Winter 2, Spring 3, Summer 4) and the
/// `SeasonIs<X>` flags. The ambient systems' weather spawn module (`VFX_NMS_Weather_Spawn`, on
/// when a volume sets `Use weather system`) multiplies the spawn rate by
/// `clamp(DayNightLerp) x (1 - storm ramp)`, and by 0 in Winter for butterflies; unset, the cooked
/// 0 stopped every weather-controlled spawn. `NP_Weather_Surface.StormIntensity` comes from the
/// live weather (`crate::weather`).
pub fn environment_globals(dayness: f32, season: super::seasons::Season) -> Vec<(String, f32)> {
    use super::seasons::Season;
    let d = dayness.clamp(0.0, 1.0);
    let idx = season.hl_index();
    let mut v = vec![
        ("NPC.NPC_EnvironmentalGlobals.DayNightLerp".to_owned(), d),
        ("NPC.NPC_EnvironmentalGlobals.Day".to_owned(), d),
        ("NPC.NPC_EnvironmentalGlobals.Night".to_owned(), 1.0 - d),
        ("NPC.NPC_EnvironmentalGlobals.Season".to_owned(), idx),
        ("NPC.NPC_EnvironmentalGlobals.SeasonSmooth".to_owned(), idx),
    ];
    for (s, n) in [(Season::Fall, "Fall"), (Season::Winter, "Winter"), (Season::Spring, "Spring"), (Season::Summer, "Summer")] {
        v.push((format!("NPC.NPC_EnvironmentalGlobals.SeasonIs{n}"), if s == season { 1.0 } else { 0.0 }));
    }
    v
}

/// Mirrors [`environment_globals`] into HL's Niagara runtime (twice a second), and every frame the
/// player's `PlayerPosition` (UE cm) / `PlayerSpeed` (cm/s) and the `CameraPosition` (the
/// kick-up pollen spawns around a moving player).
fn feed_environment_globals(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    mut last: Local<Option<Vec3>>,
    daynight: Option<Res<crate::daynight::DayNight>>,
    season: Option<Res<super::seasons::SeasonState>>,
    player: Query<&GlobalTransform, With<crate::camera::LocalPlayer>>,
    cams: Query<(&GlobalTransform, &Camera), (With<Camera3d>, Without<crate::camera::LocalPlayer>)>,
) {
    if !env_globals_enabled() {
        return;
    }
    let cam = cams.iter().find(|(_, c)| c.is_active).map(|(g, _)| g.translation());
    if let Some(p) = player.iter().next().map(|g| g.translation()).or(cam) {
        let dt = time.delta_secs();
        let speed = match *last {
            Some(l) if dt > 0.0 => ((p - l).length() / dt * 100.0).min(VOLUME_MAX_SPEED * 100.0),
            _ => 0.0,
        };
        *last = Some(p);
        hlassets::niagara::sim::set_npc("NPC.NPC_EnvironmentalGlobals.PlayerPosition", &crate::spellvfx::to_ue(p));
        hlassets::niagara::sim::set_npc("NPC.NPC_EnvironmentalGlobals.PlayerSpeed", &[speed]);
    }
    if let Some(c) = cam {
        hlassets::niagara::sim::set_npc("NPC.NPC_EnvironmentalGlobals.CameraPosition", &crate::spellvfx::to_ue(c));
    }
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 0.5;
    let dayness = daynight.as_ref().map_or(1.0, |d| d.dayness);
    for (n, x) in environment_globals(dayness, season.as_ref().map(|s| s.season).unwrap_or_default()) {
        hlassets::niagara::sim::set_npc(&n, &[x]);
    }
}

fn ab_test(mut commands: Commands, time: Res<Time<Real>>, mut fx: ResMut<LevelFx>, mut ab: Local<AbTest>, effects: Query<(), With<crate::spellvfx::Effect>>) {
    let period = *ab.period.get_or_insert_with(|| std::env::var("OPENHL_LEVEL_VFX_AB").ok().and_then(|v| v.parse::<f32>().ok()).filter(|v| *v > 0.0).unwrap_or(-1.0));
    if period <= 0.0 {
        return;
    }
    let phases = *ab.phases.get_or_insert_with(|| std::env::var("OPENHL_LEVEL_VFX_AB_PHASES").ok().and_then(|v| v.parse().ok()).unwrap_or(u32::MAX));
    if ab.phase >= phases {
        fx.ab_off = false;
        return;
    }
    let now = time.elapsed_secs();
    if ab.phase == 0 && ab.phase_start == 0.0 {
        ab.phase_start = now;
        fx.ab_off = true;
    }
    ab.frames.push(time.delta_secs() * 1000.0);
    let t = now - ab.phase_start;
    if !ab.shot_taken && t > period * 0.8 {
        ab.shot_taken = true;
        if let Some(dir) = std::env::var_os("OPENHL_LEVEL_VFX_SHOTS") {
            let path = PathBuf::from(dir).join(format!("ab_{:02}_{}.png", ab.phase, if fx.ab_off { "off" } else { "on" }));
            crate::shot::request(&mut commands, path, |_| {});
        }
    }
    if t < period {
        return;
    }
    let mut f = std::mem::take(&mut ab.frames);
    f.sort_by(f32::total_cmp);
    let pct = |p: f32| f.get(((f.len() as f32 - 1.0) * p).round() as usize).copied().unwrap_or(0.0);
    let mean = f.iter().sum::<f32>() / f.len().max(1) as f32;
    let playing: usize = fx.tiers.iter().flat_map(|t| &t.placed).filter(|p| p.state == State::Playing).count();
    let volumes: usize = fx.tiers.iter().flat_map(|t| &t.volumes).filter(|v| v.active.is_some()).count();
    info!(
        "levelfx A/B: phase {} {}{}: {} frames, mean {mean:.2} ms, p50 {:.2}, p95 {:.2}, p99 {:.2}, max {:.2}; level effects playing {playing} (cap {}), ambient volumes active {volumes}, HL effect entities {}",
        ab.phase,
        if fx.ab_off { "OFF" } else { "ON" },
        if ab_volumes_only() { " (volumes only)" } else { "" },
        f.len(),
        pct(0.5),
        pct(0.95),
        pct(0.99),
        f.last().copied().unwrap_or(0.0),
        fx.governor.cap,
        effects.iter().count()
    );
    ab.phase += 1;
    ab.phase_start = now;
    ab.shot_taken = false;
    fx.ab_off = !fx.ab_off;
}

fn on_load(ev: On<LoadLayer>, mut fx: ResMut<LevelFx>, mut ready: MessageWriter<LayerReady>) {
    if ev.name != LAYER_FILE {
        return;
    }
    let file: PathBuf = ev.file.clone();
    let task = AsyncComputeTaskPool::get().spawn(async move { Ok(serde_json::from_slice::<VfxJson>(&std::fs::read(&file)?)?) });
    fx.tiers.retain(|t| t.tier != ev.tier);
    fx.tiers.push(TierFx { tier: ev.tier, task: Some(task), placed: vec![], volumes: vec![], requested: false });
    // Atmosphere never holds a tier back.
    ready.write(LayerReady { tier: ev.tier, name: LAYER_FILE.to_owned() });
}

fn on_unload(ev: On<UnloadLayer>, mut commands: Commands, mut fx: ResMut<LevelFx>) {
    if ev.name != LAYER_FILE {
        return;
    }
    // Effects are not tier members: stop this tier's ones here.
    for t in fx.tiers.iter_mut().filter(|t| t.tier == ev.tier) {
        for p in &mut t.placed {
            for e in p.live.drain(..) {
                commands.entity(e).try_despawn();
            }
        }
        for v in &mut t.volumes {
            if let Some(a) = v.active.take() {
                for e in a.effects {
                    commands.entity(e).try_despawn();
                }
                commands.entity(a.anchor).try_despawn();
            }
        }
    }
    fx.tiers.retain(|t| t.tier != ev.tier);
}

/// Turns finished layer reads into placed components (Cascade ones only counted when its runtime
/// is off).
fn poll(mut fx: ResMut<LevelFx>) {
    let fx = &mut *fx;
    for t in fx.tiers.iter_mut() {
        let Some(task) = t.task.as_mut() else { continue };
        let Some(res) = block_on(future::poll_once(task)) else { continue };
        t.task = None;
        let list = match res {
            Ok(j) => j.vfx,
            Err(e) => {
                warn!("levelfx: tier {:?}: {e:#}", t.tier);
                continue;
            }
        };
        for r in list {
            if r.k == "volume" {
                let kind = r.vk.as_deref().unwrap_or("niagara");
                if !volumes_enabled() || r.t.len() != 10 || r.b.len() != 3 {
                    continue;
                }
                if !plays_kind(kind) {
                    *fx.cascade.entry(r.s).or_default() += 1;
                    continue;
                }
                let name = r.src.rsplit_once('.').map_or(r.src.as_str(), |(a, _)| a).to_owned();
                let user: Vec<(String, Vec<f32>)> = r.u.iter().map(|(n, v)| (n.clone(), v.iter().map(user_value).collect())).collect();
                let sys = (Arc::from(r.s.as_str()), Arc::new(user));
                // Records of one volume are consecutive (one per entry, same Box).
                if let Some(v) = t.volumes.last_mut().filter(|v| v.name == name) {
                    v.systems.push(sys);
                    continue;
                }
                // glTF scale (x, z, y of UE) back to UE axes; the extent is cm.
                let scale = Vec3::new(r.t[7], r.t[9], r.t[8]).abs();
                t.volumes.push(Volume {
                    pos: Vec3::new(r.t[0], r.t[1], r.t[2]),
                    rot_ue: if r.q.len() == 4 { [r.q[0], r.q[1], r.q[2], r.q[3]] } else { [0.0, 0.0, 0.0, 1.0] },
                    half_m: Vec3::new(r.b[0], r.b[1], r.b[2]) * scale / 100.0,
                    offset_s: r.off.unwrap_or(1.0),
                    name,
                    systems: vec![sys],
                    active: None,
                });
                continue;
            }
            if !plays_actor(&r.a, r.o.as_deref()) {
                *fx.gameplay.entry(r.a).or_default() += 1;
                continue;
            }
            if !plays_kind(&r.k) {
                *fx.cascade.entry(r.s).or_default() += 1;
                continue;
            }
            if r.t.len() != 10 {
                continue;
            }
            let rule = r.r.as_deref().map(Rule::parse).unwrap_or_default();
            if rule.unknown {
                *fx.unknown_rules.entry(r.r.clone().unwrap_or_default()).or_default() += 1;
            }
            let rot_ue = if r.q.len() == 4 { [r.q[0], r.q[1], r.q[2], r.q[3]] } else { [0.0, 0.0, 0.0, 1.0] };
            let user: Vec<(String, Vec<f32>)> = r.u.iter().map(|(n, v)| (n.clone(), v.iter().map(user_value).collect())).collect();
            t.placed.push(Placed {
                weight: weight_of(&r.s),
                system: Arc::from(r.s.as_str()),
                pos: Vec3::new(r.t[0], r.t[1], r.t[2]),
                rot_ue,
                // glTF scale (x, z, y of UE) back to UE axes.
                scale_ue: [r.t[7], r.t[9], r.t[8]],
                reach: reach_of(r.c),
                rule,
                user: Arc::new(user),
                state: State::Idle,
                live: vec![],
                retry_at: 0.0,
            });
        }
    }
}

/// Requests systems, then starts / stops effects by distance, rule and cap (4 times a second).
fn drive(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    mut fx: ResMut<LevelFx>,
    lib: Option<Res<crate::spellvfx::Library>>,
    late: Option<ResMut<crate::spellvfx::late::LateSystems>>,
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
    objects_fx: Query<&GlobalTransform, Or<(With<crate::objects::ambient_fx::AmbientNiagara>, With<crate::objects::vfx::VfxEmitter>, With<crate::objects::ambient_fx::ParkedEmitter>)>>,
    daynight: Option<Res<crate::daynight::DayNight>>,
    season: Option<Res<super::seasons::SeasonState>>,
    weather: Option<Res<crate::weather::Weather>>,
    mut log_at: Local<f32>,
    alive: Query<(), With<crate::spellvfx::Effect>>,
) {
    let fx = &mut *fx;
    fx.governor.frame(time.delta_secs());
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + TICK_S;
    let (Some(lib), Some(mut late)) = (lib.filter(|l| l.ready()), late) else { return };
    // 1. Systems of newly read tiers go to the library (after its startup load, so what it
    //    already holds is not loaded twice).
    for t in fx.tiers.iter_mut().filter(|t| t.task.is_none() && !t.requested) {
        t.requested = true;
        late.request(&lib, now, t.placed.iter().map(|p| &*p.system).chain(t.volumes.iter().flat_map(|v| v.systems.iter().map(|s| &*s.0))));
    }
    let Some(cam) = cams.iter().find(|(_, c)| c.is_active).map(|(t, _)| t.translation()) else { return };
    let night = daynight.as_ref().is_some_and(|d| d.night);
    let season_now = season.as_ref().map(|s| s.season).unwrap_or_default();
    let raining = weather.as_ref().is_some_and(|w| crate::weather::liquid_rain(&w.0) > 0.1);
    let loading = late.pending() > 0;
    // The objects layer's emitters near the camera (they draw their components themselves).
    let taken: Vec<Vec3> = objects_fx.iter().map(|g| g.translation()).filter(|p| p.distance_squared(cam) < (MAX_REACH_M * HYSTERESIS).powi(2)).collect();
    let is_taken = |p: Vec3| taken.iter().any(|o| o.distance_squared(p) < OBJECT_DEDUPE_M * OBJECT_DEDUPE_M);
    // 2. What should play: nearest first (playing ones and atmosphere favoured), capped.
    let mut want: Vec<(f32, usize, usize)> = vec![];
    let ab_off = fx.ab_off && !ab_volumes_only();
    for (ti, t) in fx.tiers.iter_mut().enumerate().filter(|_| !ab_off) {
        for (pi, p) in t.placed.iter_mut().enumerate() {
            if p.state == State::Unavailable || p.retry_at > now {
                continue;
            }
            let d = p.pos.distance(cam);
            let reach = if p.state == State::Playing { p.reach * HYSTERESIS } else { p.reach };
            if d > reach || !p.rule.passes(night, season_now, raining) || is_taken(p.pos) {
                continue;
            }
            if crate::spellvfx::extra_emitters(&lib, &p.system).is_none() {
                if !loading {
                    // Asked for and not loaded: the runtime cannot run it.
                    p.state = State::Unavailable;
                    *fx.unavailable.entry(p.system.to_string()).or_default() += 1;
                }
                continue;
            }
            let bias = if p.state == State::Playing { 0.85 } else { 1.0 };
            want.push((d / p.weight * bias, ti, pi));
        }
    }
    want.sort_by(|a, b| a.0.total_cmp(&b.0));
    want.truncate(fx.governor.cap);
    let keep: std::collections::HashSet<(usize, usize)> = want.iter().map(|w| (w.1, w.2)).collect();
    // 3. Stop what no longer should play.
    let mut playing = 0;
    for (ti, t) in fx.tiers.iter_mut().enumerate() {
        for (pi, p) in t.placed.iter_mut().enumerate() {
            if p.state != State::Playing {
                continue;
            }
            if !p.live.iter().any(|e| alive.contains(*e)) {
                // Ended by itself: rest before trying again (no spawn / cull churn).
                p.live.clear();
                p.state = State::Idle;
                p.retry_at = now + 20.0;
                continue;
            }
            if keep.contains(&(ti, pi)) {
                playing += 1;
                continue;
            }
            for e in p.live.drain(..) {
                commands.entity(e).try_insert(crate::spellvfx::StopEffect);
            }
            p.state = State::Idle;
        }
    }
    // 4. Start the best new ones, a few per tick.
    let mut started = 0;
    for (_, ti, pi) in &want {
        if started >= STARTS_PER_TICK {
            break;
        }
        let p = &mut fx.tiers[*ti].placed[*pi];
        if p.state != State::Idle {
            continue;
        }
        let played = crate::spellvfx::late::play_placed(&mut commands, &lib, &p.system, p.pos, p.rot_ue, p.scale_ue, &p.user);
        if played.visual() {
            p.live = played.effects;
            p.state = State::Playing;
            started += 1;
            playing += 1;
        } else {
            p.state = State::Unavailable;
            *fx.unavailable.entry(p.system.to_string()).or_default() += 1;
        }
    }
    // 5. A summary when it changes (at most every 20 s).
    if now >= *log_at {
        *log_at = now + 20.0;
        let placed: usize = fx.tiers.iter().map(|t| t.placed.len()).sum();
        let s = format!(
            "levelfx: {placed} components in {} tiers, {playing} playing (cap {} of {}), systems late-loaded {} / failed {}; not drawn: {} Cascade components ({} systems, OPENHL_CASCADE=0), {} components ({} systems) the runtime cannot load",
            fx.tiers.len(),
            fx.governor.cap,
            fx.governor.max,
            late.loaded,
            late.failed,
            fx.cascade.values().sum::<usize>(),
            fx.cascade.len(),
            fx.unavailable.values().sum::<usize>(),
            fx.unavailable.len()
        );
        if s != fx.last_log {
            info!("{s}");
            let top = |m: &BTreeMap<String, usize>| {
                let mut v: Vec<(&String, &usize)> = m.iter().collect();
                v.sort_by(|a, b| b.1.cmp(a.1));
                v.iter().take(12).map(|(k, n)| format!("{} x{n}", k.rsplit('/').next().unwrap_or(k))).collect::<Vec<_>>().join(", ")
            };
            if !fx.cascade.is_empty() {
                info!("levelfx: Cascade (runtime off, not drawn): {}", top(&fx.cascade));
            }
            if !fx.unavailable.is_empty() {
                info!("levelfx: systems the runtime could not load (not drawn): {}", top(&fx.unavailable));
            }
            if !fx.gameplay.is_empty() {
                info!("levelfx: left to their actors' gameplay / the objects layer: {}", top(&fx.gameplay));
            }
            if !fx.unknown_rules.is_empty() {
                info!("levelfx: unknown WorldFX rules (played): {:?}", fx.unknown_rules);
            }
            fx.last_log = s;
        }
    }
}

/// The player's track for the ambient volumes: HL's container offset (velocity x `Offset
/// Amount`), resampled every [`VOLUME_OFFSET_TICK_S`].
#[derive(Default)]
struct VolumeTrack {
    last: Option<Vec3>,
    velocity: Vec3,
    next_offset: f32,
    next_test: f32,
    log: Option<bool>,
    next_count_log: f32,
}

/// Starts / stops HL's ambient trigger volumes around the player (see the module doc).
fn drive_volumes(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut fx: ResMut<LevelFx>,
    mut track: Local<VolumeTrack>,
    lib: Option<Res<crate::spellvfx::Library>>,
    late: Option<Res<crate::spellvfx::late::LateSystems>>,
    player: Query<&GlobalTransform, With<crate::camera::LocalPlayer>>,
    cams: Query<(&GlobalTransform, &Camera), (With<Camera3d>, Without<crate::camera::LocalPlayer>)>,
    mut anchors: Query<&mut Transform>,
    alive: Query<(), With<crate::spellvfx::Effect>>,
    live: Query<&crate::spellvfx::Effect>,
) {
    let fx = &mut *fx;
    if fx.tiers.iter().all(|t| t.volumes.is_empty()) {
        return;
    }
    let log = *track.log.get_or_insert_with(|| std::env::var("OPENHL_AMB_VOLUMES_LOG").is_ok_and(|v| v == "1"));
    let (Some(lib), Some(late)) = (lib.filter(|l| l.ready()), late) else { return };
    // HL tests the player (`Biped_Player`); without one (menus, free camera), the camera.
    let Some(p) = player.iter().next().map(|g| g.translation()).or_else(|| cams.iter().find(|(_, c)| c.is_active).map(|(g, _)| g.translation())) else { return };
    let now = time.elapsed_secs();
    let dt = time.delta_secs();
    if let Some(last) = track.last
        && dt > 0.0
    {
        let v = (p - last) / dt;
        // Smoothed over ~0.1 s (frame jitter); teleports read as standing still.
        track.velocity = if v.length() > VOLUME_MAX_SPEED { Vec3::ZERO } else { track.velocity.lerp(v, (dt / 0.1).min(1.0)) };
    }
    track.last = Some(p);
    let resample = now >= track.next_offset;
    if resample {
        track.next_offset = now + VOLUME_OFFSET_TICK_S;
    }
    let test = now >= track.next_test;
    if test {
        track.next_test = now + 0.1;
    }
    let off = !volumes_enabled() || fx.ab_off;
    // Proof of life (`OPENHL_AMB_VOLUMES_LOG=1`, every 2 s): each active volume's systems, their
    // live particles per emitter (HL's runtime snapshot) and the emitters it cannot run.
    if log && now >= track.next_count_log {
        track.next_count_log = now + 2.0;
        for v in fx.tiers.iter().flat_map(|t| &t.volumes) {
            let Some(a) = &v.active else { continue };
            for e in &a.effects {
                let Ok(fx) = live.get(*e) else { continue };
                let em: Vec<String> = fx
                    .sys
                    .compiled
                    .emitters
                    .iter()
                    .enumerate()
                    .map(|(i, ce)| format!("{}{}:{}{}", ce.emitter.name.trim_start_matches("VFX_NE_"), if ce.emitter.gpu { "(gpu)" } else { "" }, fx.view.count(i), if ce.runnable() { "" } else { " NOT RUN" }))
                    .collect();
                let total: usize = (0..fx.sys.compiled.emitters.len()).map(|i| fx.view.count(i)).sum();
                info!(
                    "levelfx: ambient volume {} {}: {total} particles [{}]{}{} at age {:.1} s",
                    v.name,
                    fx.sys.path.rsplit('/').next().unwrap_or(""),
                    em.join(", "),
                    if fx.culled { ", CULLED by HL scalability" } else { "" },
                    if fx.stopping { ", stopping" } else { "" },
                    fx.age
                );
            }
        }
    }
    // 1. Active volumes: follow the player, stop on leaving.
    let mut active = 0;
    for t in fx.tiers.iter_mut() {
        for v in t.volumes.iter_mut() {
            if v.active.is_none() {
                continue;
            }
            let leave = off || (test && !v.contains(p, VOLUME_EXIT_MARGIN_M));
            let Some(a) = v.active.as_mut() else { continue };
            a.effects.retain(|e| alive.contains(*e));
            if leave {
                // HL `Off`: detach and deactivate; the particles finish where they are.
                for e in a.effects.drain(..) {
                    commands.entity(e).try_insert(crate::spellvfx::StopEffect);
                }
                commands.entity(a.anchor).try_despawn();
                v.active = None;
                if log {
                    info!("levelfx: ambient volume left: {}", v.name);
                }
                continue;
            }
            active += 1;
            if let Ok(mut tf) = anchors.get_mut(a.anchor) {
                // Attached to the player (snap), moved ahead on HL's timer.
                let ahead = tf.translation - p;
                let ahead = if resample { track.velocity * v.offset_s } else { ahead };
                tf.translation = p + ahead;
            }
        }
    }
    if off || !test {
        return;
    }
    // 2. Volumes the player is in, nearest centre first, up to the cap.
    let cap = volumes_max();
    let mut enter: Vec<(f32, usize, usize)> = vec![];
    for (ti, t) in fx.tiers.iter().enumerate() {
        for (vi, v) in t.volumes.iter().enumerate() {
            if v.active.is_none() && v.contains(p, 0.0) {
                enter.push((v.pos.distance_squared(p), ti, vi));
            }
        }
    }
    if enter.is_empty() || active >= cap {
        return;
    }
    let loading = late.pending() > 0;
    enter.sort_by(|a, b| a.0.total_cmp(&b.0));
    for (_, ti, vi) in enter.into_iter().take(cap - active) {
        let v = &mut fx.tiers[ti].volumes[vi];
        // Wait for the library to hold the systems (late-loaded with the tier).
        let ready: Vec<&(Arc<str>, Arc<Vec<(String, Vec<f32>)>>)> = v.systems.iter().filter(|s| crate::spellvfx::extra_emitters(&lib, &s.0).is_some()).collect();
        // r157: a tier read this frame has not had its systems requested yet (`drive` asks on
        // its 4 Hz tick), so "nothing loading" did not mean "tried and failed": the Great Hall
        // volume entered with 0 systems right after the teleport and stayed empty until left.
        let unasked = v.systems.iter().any(|s| crate::spellvfx::extra_emitters(&lib, &s.0).is_none() && !late.requested(&s.0));
        if ready.len() < v.systems.len() && (loading || unasked) {
            continue;
        }
        let at = p + track.velocity * v.offset_s;
        let anchor = commands.spawn((Name::new(format!("HL ambient volume {}", v.name)), Transform::from_translation(at))).id();
        let mut effects = vec![];
        for (sys, user) in ready {
            effects.extend(crate::spellvfx::late::play_placed_following(&mut commands, &lib, sys, at, [0.0, 0.0, 0.0, 1.0], [1.0; 3], user, Some(anchor)).effects);
        }
        if effects.is_empty() {
            for (sys, _) in &v.systems {
                *fx.unavailable.entry(sys.to_string()).or_default() += 1;
            }
        }
        if log {
            info!("levelfx: ambient volume entered: {} ({} systems: {})", v.name, effects.len(), v.systems.iter().map(|s| s.0.rsplit('/').next().unwrap_or("")).collect::<Vec<_>>().join(", "));
        }
        v.active = Some(ActiveVolume { anchor, effects });
    }
}

#[cfg(test)]
mod tests {
    use super::super::seasons::Season;
    use super::*;

    #[test]
    fn rules_follow_hl_names() {
        let r = Rule::parse("OnlyDay,NoWinter");
        assert!(r.passes(false, Season::Fall, false));
        assert!(!r.passes(true, Season::Fall, false), "day only");
        assert!(!r.passes(false, Season::Winter, false), "no winter");
        let r = Rule::parse("OnlyNightAndSpringOrSummer");
        assert!(r.passes(true, Season::Summer, false));
        assert!(!r.passes(true, Season::Fall, false));
        assert!(!r.passes(false, Season::Spring, false));
        let r = Rule::parse("OnlyDayAndNoRain");
        assert!(r.passes(false, Season::Spring, false));
        assert!(!r.passes(false, Season::Spring, true));
        assert!(Rule::parse("None").passes(true, Season::Winter, true));
        let r = Rule::parse("NotArachnophobiaMode");
        assert!(!r.unknown && r.passes(true, Season::Winter, true));
        assert!(Rule::parse("NotWinter").no_winter);
        assert!(Rule::parse("SomethingNew").unknown);
    }

    #[test]
    fn actor_policy() {
        assert!(plays_actor("WorldFXPresetActor", None));
        assert!(plays_actor("Emitter", None));
        assert!(plays_actor("VFX_BP_HW_CT_FountainStatue_C", None));
        assert!(!plays_actor("BP_SpiderEggs_C", None), "gameplay");
        assert!(!plays_actor("BP_Torch_C", Some("light")), "the objects layer runs it");
        assert!(plays_actor("BP_HW_Fountain_C", Some("vfx")));
    }

    #[test]
    fn reach_and_weight() {
        assert_eq!(reach_of(0.0), DEFAULT_REACH_M);
        assert_eq!(reach_of(30.0), 30.0);
        assert_eq!(reach_of(1.0), MIN_REACH_M);
        assert_eq!(reach_of(300.0), MAX_REACH_M);
        assert!(weight_of("/Game/VFX/Niagara/AmbientFX/VFX_NS_Fireflies") > 1.0);
        assert!(weight_of("/Game/VFX/Niagara/AmbientFX/AmbientVolumeEffects/VFX_NS_AMB_Dust") > 1.0);
        assert_eq!(weight_of("/Game/VFX/X/VFX_NS_SwarmingBirds"), 1.0);
    }

    #[test]
    fn user_values_keep_bits() {
        let n = |s: &str| serde_json::from_str::<serde_json::Number>(s).unwrap();
        assert_eq!(user_value(&n("50.0")), 50.0);
        assert_eq!(user_value(&n("3")), 3.0, "small whole numbers are values");
        assert_eq!(user_value(&n(&u32::MAX.to_string())).to_bits(), u32::MAX, "bool true mask");
    }

    #[test]
    fn governor_sheds_and_recovers() {
        let mut g = Governor { cap: 32, max: 32, ema_ms: 0.0, cooldown: 0.0 };
        for _ in 0..600 {
            g.frame(0.033);
        }
        assert_eq!(g.cap, MIN_PLAYING, "30 fps for 20 s sheds to the floor");
        for _ in 0..3000 {
            g.frame(0.010);
        }
        assert_eq!(g.cap, 32, "100 fps recovers");
        // One long hitch does not shed.
        let mut g = Governor { cap: 32, max: 32, ema_ms: 0.0, cooldown: 0.0 };
        for i in 0..300 {
            g.frame(if i == 100 { 0.5 } else { 0.010 });
        }
        assert_eq!(g.cap, 32);
    }

    #[test]
    fn layer_records_parse() {
        let j = r#"{"format":1,"version":2,"vfx":[{"k":"niagara","s":"/Game/VFX/A","t":[1,2,3,0,0,0,1,1,2,3],"q":[0,0,0,1],"c":30,"r":"OnlyNight","u":{"User.B":[4294967295]},"src":"x"},{"k":"cascade","s":"/Game/VFX/P_Waterfall_Base","t":[0,0,0,0,0,0,1,1,1,1],"q":[0,0,0,1],"c":125,"u":{"SplashWidth":[450.0]},"src":"y"},{"k":"other","s":"/Game/VFX/X","t":[0,0,0,0,0,0,1,1,1,1],"q":[0,0,0,1],"c":0,"src":"z"}]}"#;
        let v: VfxJson = serde_json::from_str(j).unwrap();
        assert_eq!(v.vfx.len(), 3);
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        let mut fx = LevelFx::default();
        fx.tiers.push(TierFx { tier: TierId(1), task: Some(AsyncComputeTaskPool::get().spawn(async move { Ok(v) })), placed: vec![], volumes: vec![], requested: false });
        app.insert_resource(fx).add_systems(Update, poll);
        for _ in 0..50 {
            app.update();
            if app.world().resource::<LevelFx>().tiers[0].task.is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let fx = app.world().resource::<LevelFx>();
        let p = &fx.tiers[0].placed;
        assert_eq!(p.len(), 2, "Niagara and Cascade are placed, an unknown kind is listed");
        assert_eq!(fx.cascade.get("/Game/VFX/X"), Some(&1));
        assert_eq!(&*p[1].system, "/Game/VFX/P_Waterfall_Base");
        assert_eq!(p[1].user[0], ("SplashWidth".to_owned(), vec![450.0]), "Cascade instance parameters keep their names");
        assert!(p[1].weight > 1.0, "waterfalls rank with the atmosphere");
        assert_eq!(p[0].scale_ue, [1.0, 3.0, 2.0], "glTF scale back to UE axes");
        assert_eq!(p[0].reach, 30.0);
        assert!(p[0].rule.night_only);
        assert_eq!(p[0].user[0].1[0].to_bits(), u32::MAX);
    }

    #[test]
    fn environment_globals_follow_day_and_season() {
        use super::super::seasons::Season;
        let g = environment_globals(1.0, Season::Fall);
        let get = |g: &[(String, f32)], k: &str| g.iter().find(|(n, _)| n.ends_with(k)).map(|x| x.1);
        assert_eq!(get(&g, ".DayNightLerp"), Some(1.0), "1 = day");
        assert_eq!(get(&g, ".Night"), Some(0.0));
        assert_eq!(get(&g, ".Season"), Some(1.0), "HL: Fall 1");
        assert_eq!(get(&g, ".SeasonIsFall"), Some(1.0));
        let g = environment_globals(0.0, Season::Winter);
        assert_eq!(get(&g, ".DayNightLerp"), Some(0.0));
        assert_eq!(get(&g, ".Season"), Some(2.0), "HL: Winter 2");
        assert_eq!(get(&g, ".SeasonIsFall"), Some(0.0));
    }

    #[test]
    fn volume_records_group_and_contain() {
        let j = r#"{"format":1,"version":3,"vfx":[
            {"k":"volume","vk":"niagara","s":"/Game/VFX/Niagara/AmbientFX/AmbientVolumeEffects/VFX_NS_AMB_Pollen","t":[10,2,30,0,0,0,1,2,1,1],"q":[0,0,0.7071068,0.7071068],"c":0,"u":{"User.Spawnrate":[10.0]},"a":"BP_VFX_Trigger_Volume_C","src":"HN_AN_VFX:VFX_Trigger_Volume_Pollen.0","b":[1500,2000,200],"off":1.0},
            {"k":"volume","vk":"niagara","s":"/Game/VFX/Niagara/AmbientFX/AmbientVolumeEffects/VFX_NS_AMB_Dust","t":[10,2,30,0,0,0,1,2,1,1],"q":[0,0,0.7071068,0.7071068],"c":0,"a":"BP_VFX_Trigger_Volume_C","src":"HN_AN_VFX:VFX_Trigger_Volume_Pollen.1","b":[1500,2000,200],"off":1.0},
            {"k":"volume","vk":"niagara","s":"/Game/VFX/Niagara/AmbientFX/AmbientVolumeEffects/VFX_NS_AMB_Dust","t":[0,0,0,0,0,0,1,1,1,1],"q":[0,0,0,1],"c":0,"a":"BP_VFX_Trigger_Volume_C","src":"HN_AN_VFX:VFXTrigger_Volume2.0","b":[300,300,200],"off":5.0}]}"#;
        let v: VfxJson = serde_json::from_str(j).unwrap();
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        let mut fx = LevelFx::default();
        fx.tiers.push(TierFx { tier: TierId(1), task: Some(AsyncComputeTaskPool::get().spawn(async move { Ok(v) })), placed: vec![], volumes: vec![], requested: false });
        app.insert_resource(fx).add_systems(Update, poll);
        for _ in 0..50 {
            app.update();
            if app.world().resource::<LevelFx>().tiers[0].task.is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let fx = app.world().resource::<LevelFx>();
        let t = &fx.tiers[0];
        assert!(t.placed.is_empty(), "volume records are never placed effects");
        assert_eq!(t.volumes.len(), 2);
        let a = &t.volumes[0];
        assert_eq!(a.systems.len(), 2, "one volume's entries group");
        assert_eq!(a.name, "HN_AN_VFX:VFX_Trigger_Volume_Pollen");
        // UE scale (2, 1, 1): x half extent 15 m x 2.
        assert_eq!(a.half_m, Vec3::new(30.0, 20.0, 2.0));
        assert_eq!(a.systems[0].1[0], ("User.Spawnrate".to_owned(), vec![10.0]));
        // Yaw 90 deg (UE z): the box's x axis lies along UE y = Bevy z.
        let c = a.pos;
        assert!(a.contains(c + Vec3::new(0.0, 0.0, 29.0), 0.0), "along its x (30 m)");
        assert!(!a.contains(c + Vec3::new(29.0, 0.0, 0.0), 0.0), "along its y (20 m)");
        assert!(a.contains(c + Vec3::new(19.0, 1.9, 0.0), 0.0));
        assert!(!a.contains(c + Vec3::new(0.0, 2.5, 0.0), 0.0), "2 m high");
        assert!(a.contains(c + Vec3::new(0.0, 2.3, 0.0), 0.5), "exit margin");
        assert_eq!(t.volumes[1].offset_s, 5.0);
        assert_eq!(t.volumes[1].half_m, Vec3::new(3.0, 3.0, 2.0));
    }

    /// The layer's systems initialise together in a World (overlapping queries: `drive` reads
    /// cameras and the objects layer's emitters, `poll` the resource).
    #[test]
    fn levelfx_systems_initialise_in_world() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.init_resource::<LevelFx>().add_systems(Update, ((poll, ab_test, drive, drive_volumes).chain(), feed_environment_globals));
        app.update();
        app.update();
    }
}
