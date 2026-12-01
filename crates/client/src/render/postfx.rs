//! HL's post-process stack at runtime (docs/design/visuals.md, "HL post-process & grading"):
//! the volumes of [`super::ppv`] blended for the active camera every frame ([`PostFx`]), the
//! grading LUT rebaked when the blend changes (UE's CombineLUTs, [`super::grade`]), and the
//! non-colour settings applied to the cameras (exposure bias / curve / metering, bloom,
//! vignette, chromatic aberration).
//!
//! Without extracted volumes (or with `OPENHL_PPV=0`) the level's `atmosphere.json` post
//! settings ([`HlLook::post`]) act as one unbound volume, so levels keep HL's resolved look.
//!
//! Dev switches: `OPENHL_PPV=0`, `OPENHL_SEASON_GRADE=fall|winter|spring|summer` (grading
//! only; the world's season is `--season`), `OPENHL_OVERCAST=<0..1>` (pins the weather
//! overcast HL's overcast volume and haze blend with; default: the season's expected value
//! over HL's weather rotation), `OPENHL_GRADE=0` (neutral grade: UE's film curve only).

use std::collections::BTreeMap;
use std::sync::Arc;

use bevy::{
    core_pipeline::tonemapping::TonemappingLuts,
    pbr::ScreenSpaceAmbientOcclusion,
    post_process::{
        auto_exposure::{AutoExposure, AutoExposureCompensationCurve},
        bloom::Bloom,
        effect_stack::{ChromaticAberration, FilmGrain, Vignette},
    },
    prelude::*,
    tasks::{AsyncComputeTaskPool, Task, block_on, poll_once},
};

use super::{
    BaseGrading, ExposureMode, HlLook, RenderSettings,
    grade::{self, Grade},
    ppv::{self, BlendContext, PostFx, PpVal, PpVolumes},
};

/// The weather's overcast (0 clear .. 1 heavy), HL's `WeatherCustomBlendDomainOvercast`.
///
/// Driven by the replicated weather (`crate::weather` writes `overcast`). Until that writes,
/// it holds the season's expected value over HL's rotation ([`ppv::climate_overcast`]): HL never
/// runs clear weather in it (`D_WeatherSequences`: Overcast 0.2 / Overcast_Windy 0.5 /
/// Overcast_Heavy, LightRain, Misty 1.0). `OPENHL_OVERCAST` pins it.
#[derive(Resource, Clone, Copy, Debug, PartialEq)]
pub struct Weather {
    pub overcast: f32,
    /// Weather height-fog density ratio against the clear day (>= 1): HL `D_Fog_WeatherDefinitions`
    /// (`Rainy` / storm `FogDensity` 0.03, `Misty` 0.022, against the level`s 0.02), written by `weather::bridge_postfx`.
    pub fog_ratio: f32,
    /// Weather height-fog falloff ratio against the level's 0.1: HL `Misty` 0.025 (x0.25), written by
    /// `weather::bridge_postfx` (`OPENHL_WEATHER_FOG_DEFS=0` = 1).
    pub fog_falloff_ratio: f32,
    /// HL's `MP_Weather_Surface.SurfaceFogIntensity` (eased), the ground-fog cards' weather gate:
    /// written by `weather::bridge_postfx` from the weather kind (`weather::surface_fog_intensity`).
    pub surface_fog: f32,
    /// Pinned by `OPENHL_OVERCAST` (the climate default doesn't move it).
    pub pinned: bool,
}

impl Default for Weather {
    fn default() -> Self {
        match super::sky::dev_f("OPENHL_OVERCAST").or_else(crate::weather::pinned_preview_overcast) {
            Some(o) => Weather { overcast: o.clamp(0.0, 1.0), fog_ratio: 1.0, fog_falloff_ratio: 1.0, surface_fog: 0.0, pinned: true },
            None => Weather { overcast: 0.0, fog_ratio: 1.0, fog_falloff_ratio: 1.0, surface_fog: 0.0, pinned: false },
        }
    }
}

/// The season's expected overcast (see [`Weather`]).
///
/// The weather module (`crate::weather::bridge_postfx`) writes the replicated `WeatherState`'s
/// overcast into [`Weather::overcast`]; the first write that isn't ours hands the field over to
/// it for good (no per-frame tug of war, which would rebake the grading LUT constantly).
fn climate_weather(
    vols: Res<PpVolumes>,
    season: Option<Res<crate::world::seasons::SeasonState>>,
    mut weather: ResMut<Weather>,
    mut ours: Local<Option<f32>>,
    mut external: Local<bool>,
) {
    if weather.pinned || *external {
        return;
    }
    if let Some(v) = *ours
        && weather.is_changed()
        && (weather.overcast - v).abs() > 1e-4
    {
        info!("render: weather overcast now driven by the weather system ({:.2})", weather.overcast);
        *external = true;
        return;
    }
    let name = season.as_ref().map_or("spring", |s| s.season.name());
    let want = vols.0.as_ref().and_then(|d| ppv::climate_overcast(d, name)).unwrap_or(0.0);
    if (weather.overcast - want).abs() > 1e-4 {
        info!("render: weather overcast {want:.2} ({name}'s expected value over HL's weather rotation)");
        weather.overcast = want;
    }
    *ours = Some(weather.overcast);
}

/// HL's overcast lighting blendable (`OvercastGlobalBlendable` in `Overland_Global_Sky`, weighted
/// by the overcast domain) sets `MieScatteringScale` 0.05 against the clear 0.01: a hazier, whiter
/// sky and a dimmer sun. The Mie multiplier for `overcast` (lerped like UE's blendables).
pub fn overcast_mie(overcast: f32) -> f32 {
    1.0 + (0.05 / 0.01 - 1.0) * overcast.clamp(0.0, 1.0)
}

/// Overcast exposure bias at full overcast (EV, darker). Default 0 (day pass 2026-10-29): HL has
/// no weather exposure term (`OvercastPPV` carries no exposure field and no weather sequence
/// touches exposure, `research/overcast-2.md` section 4), and the RC32 0.6 cost 0.5-0.9 stop by day
/// and on moon-only nights against the retail targets (`notes/lighting-day-protocol.md`).
/// `OPENHL_OVERCAST_EV=0.6` restores RC32-RC54.
pub const OVERCAST_EV_MAX_DEFAULT: f32 = 0.0;

/// `OPENHL_OVERCAST_EV` (EV at full overcast; 0 = off). Unset or unparsable = the default;
/// negative values count as 0, capped at 3 EV.
fn parse_overcast_ev(v: Option<&str>) -> f32 {
    v.and_then(|v| v.trim().parse::<f32>().ok()).filter(|x| x.is_finite()).map_or(OVERCAST_EV_MAX_DEFAULT, |x| x.clamp(0.0, 3.0))
}

fn overcast_ev_max() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| parse_overcast_ev(std::env::var("OPENHL_OVERCAST_EV").ok().as_deref()))
}

/// `-max * overcast^0.7 * (1 - indoors)` EV: about -0.19 at Overcast_01 (0.2), -0.37 Windy (0.5),
/// -0.6 Heavy / Misty (1.0) with the default max. `overcast` is the weather's eased cross-fade, so
/// the bias eases with it; `indoors` is the enclosed weight (0 outdoors .. 1 enclosed).
pub fn overcast_ev_bias_with(max: f32, overcast: f32, indoors: f32) -> f32 {
    if max <= 0.0 {
        return 0.0;
    }
    -max * overcast.clamp(0.0, 1.0).powf(0.7) * (1.0 - indoors.clamp(0.0, 1.0))
}

/// [`overcast_ev_bias_with`] at `OPENHL_OVERCAST_EV`.
pub fn overcast_ev_bias(overcast: f32, indoors: f32) -> f32 {
    overcast_ev_bias_with(overcast_ev_max(), overcast, indoors)
}

/// The overcast exposure bias [`update_postfx`] folded into `AutoExposureBias` (for the
/// `exposure:` log).
#[derive(Resource, Default, Clone, Copy, Debug, PartialEq)]
pub struct OvercastExposure {
    pub overcast: f32,
    pub bias: f32,
}

pub struct PostFxPlugin;

impl Plugin for PostFxPlugin {
    fn build(&self, app: &mut App) {
        let data = if ppv::enabled() { ppv::load_or_spawn_extract() } else { None };
        match &data {
            Some(d) => info!("render: HL post-process volumes: {}", ppv::describe(d)),
            None => info!("render: no extracted post-process volumes; grading from the level's look"),
        }
        app.insert_resource(PpVolumes(data.map(Arc::new)))
            .init_resource::<Weather>()
            .init_resource::<LutBaker>()
            .init_resource::<AppliedExposure>()
            .init_resource::<OvercastExposure>()
            .add_systems(First, track_applied_exposure)
            .add_systems(Startup, install_initial_lut)
            .init_resource::<super::meter::IndoorExposure>()
            .add_systems(Update, super::meter::track_indoors)
            .add_systems(Update, (climate_weather, update_postfx, bake_lut).chain().after(crate::daynight::DayNightSystems))
            .init_resource::<ppv::DungeonPpVolumes>()
            .init_resource::<DarkFloor>()
            .add_systems(Update, update_dark_floor.after(update_postfx).after(super::meter::track_indoors))
            .add_systems(Last, log_exposure);
        #[cfg(not(target_arch = "wasm32"))]
        app.add_systems(Update, ppv::load_dungeon_volumes.before(update_postfx));
    }
}

/// The main view's auto exposure as actually applied (after HL's PPV clamp and bias curve), read
/// back from the GPU every ~120 frames (vendored bevy_post_process `openhl_exposure`): `stops`
/// added to the camera's EV100 [`super::DEFAULT_EV100`] (positive = brighter; render-55: about
/// +0.7 in Hogsmeade's noon sun, +11.4 at the Sealed Door's clamp). `None` before the first readback
/// or with fixed exposure. For emissive gains that must follow the real eye (spellvfx `adapt_gain`).
#[derive(Resource, Default, Clone, Copy, Debug)]
pub struct AppliedExposure {
    pub stops: Option<f32>,
}

fn track_applied_exposure(mut r: ResMut<AppliedExposure>) {
    let v = bevy::post_process::auto_exposure::openhl_exposure().filter(|x| x.is_finite());
    if r.stops != v {
        r.stops = v;
    }
}

/// rc174 (owner: "we need the castle to be visible inside"): how much faster the eye closes a large
/// gap. Bevy adapts linearly at the volume's speed (stops/s) down to its exponential transition
/// distance (1.5 stops), then exponentially. Walking down the spiral stair into the Slytherin
/// dungeon's volume the eye wants ~7 stops more; at HL's SpeedDown 6 that is a second of black.
/// Speeds and distance are scaled together, so the last 1.5 stops (camera pans, the settled room)
/// adapt exactly as before and only the big jumps close up to this many times faster.
/// `OPENHL_AE_CATCHUP=1`: HL's speeds.
pub const AE_CATCHUP: f32 = 4.0;

/// Bevy's default `exponential_transition_distance` (stops), the one HL's speeds were tuned against here.
const AE_TRANSITION_STOPS: f32 = 1.5;

/// The `exponential_transition_distance` outside a transit's snap.
fn normal_transition_distance() -> f32 {
    AE_TRANSITION_STOPS * ae_catchup()
}

/// [`AE_CATCHUP`] from the environment (read once), at least 1.
pub fn ae_catchup() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_AE_CATCHUP").ok().and_then(|v| v.trim().parse::<f32>().ok()).filter(|v| v.is_finite()).map_or(AE_CATCHUP, |v| v.max(1.0)))
}

/// The AutoExposure `(speed_brighten, speed_darken, exponential_transition_distance)` for a volume's
/// speeds with catch-up `k`.
pub fn catchup_speeds(up: f32, down: f32, k: f32) -> (f32, f32, f32) {
    (up * k, down * k, AE_TRANSITION_STOPS * k)
}

/// What the eye adaptation does during a transit (UE resets eye adaptation on a level load or a
/// camera cut; ours ramped at HL's speeds behind the curtain and after it: Cairn_Dungeon_8 came
/// out 1.5-2.5 stops over and took seconds to settle at its SpeedDown 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransitAe {
    /// HL's volume speeds.
    Normal,
    /// No adaptation (the departure fading out under the curtain).
    Frozen,
    /// Straight to the target each frame (behind the curtain and as it lifts).
    Snap,
}

/// Seconds after the reveal that the exposure still snaps (the first frames of the revealed view).
pub const SNAP_AFTER_REVEAL_S: f32 = 0.5;

/// The transit's eye-adaptation mode: `since_idle` = seconds since the transit went idle.
pub fn transit_ae(phase: crate::transit::Phase, since_idle: f32) -> TransitAe {
    use crate::transit::Phase;
    match phase {
        Phase::Covering => TransitAe::Frozen,
        Phase::Held | Phase::Revealing => TransitAe::Snap,
        Phase::Idle | Phase::Departing if since_idle < SNAP_AFTER_REVEAL_S => TransitAe::Snap,
        _ => TransitAe::Normal,
    }
}

/// `OPENHL_TRANSIT_EXPOSURE_SNAP=0`: the exposure adapts at HL's speeds through a transit (RC40).
pub fn transit_snap_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_TRANSIT_EXPOSURE_SNAP").is_ok_and(|v| v.trim() == "0"))
}

/// `OPENHL_WORLD_CHANGE_SNAP=0`: a world change outside the curtain transit (the Room of Requirement's
/// exit, a server move) neither snaps the exposure nor resets TAA's history (pre-2026-10-16).
pub fn world_change_snap_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_WORLD_CHANGE_SNAP").is_ok_and(|v| v.trim() == "0"))
}

/// The AE speed used to snap: with the transition distance set to `SNAP_SPEED * dt` the shader's
/// exponential step is exactly the remaining distance (no overshoot).
const SNAP_SPEED: f32 = 400.0;

/// Applies [`transit_ae`] on top of `apply_postfx`'s speeds (restored when the transit is over).
#[allow(clippy::type_complexity)]
pub(super) fn transit_exposure(
    view: Option<Res<crate::transit::TransitView>>,
    time: Res<Time<Real>>,
    mut cams: Query<&mut bevy::post_process::auto_exposure::AutoExposure, With<Camera3d>>,
    mut normal: Local<Option<(f32, f32)>>,
    mut idle_at: Local<Option<f32>>,
    mut mode_was: Local<Option<TransitAe>>,
    world: Option<Res<crate::dungeons::travel::CurrentWorld>>,
    mut world_seen: Local<Option<(crate::dungeons::travel::CurrentWorld, f32)>>,
    mut taas: Query<&mut bevy::anti_alias::taa::TemporalAntiAliasing, With<Camera3d>>,
) {
    if !transit_snap_enabled() {
        return;
    }
    let now = time.elapsed_secs();
    let phase = view.as_deref().map_or(crate::transit::Phase::Idle, |v| v.phase);
    if phase != crate::transit::Phase::Idle {
        *idle_at = None;
    } else if idle_at.is_none() {
        *idle_at = Some(if mode_was.is_none() { now - SNAP_AFTER_REVEAL_S } else { now });
    }
    // Dungeon-render 2026-10-16: every world change snaps too, whatever brought it (the Room of
    // Requirement's exit is HL's `BP_LevelChange_Hogwarts`, a server move, not the curtain transit;
    // the room's exposure rode out into the castle), and resets TAA's history: UE drops both on a
    // level load, and a history poisoned by a non-finite texel otherwise follows the camera into the
    // next world. `OPENHL_WORLD_CHANGE_SNAP=0`: the curtain phases alone.
    let since_world = match (world.as_deref(), world_change_snap_enabled()) {
        (Some(w), true) => {
            let changed = world_seen.as_ref().is_some_and(|(seen, _)| seen != w);
            if changed || world_seen.is_none() {
                if changed {
                    for mut t in &mut taas {
                        t.reset = true;
                    }
                    info!("render: world changed to {w:?}: exposure snap, TAA history reset");
                }
                *world_seen = Some((w.clone(), if changed { now } else { now - SNAP_AFTER_REVEAL_S }));
            }
            world_seen.as_ref().map_or(f32::MAX, |(_, t)| now - t)
        }
        _ => f32::MAX,
    };
    let since_idle = idle_at.map_or(0.0, |t| now - t).min(since_world);
    let mode = transit_ae(phase, since_idle);
    let dt = time.delta_secs().max(1e-4);
    for mut a in &mut cams {
        match mode {
            TransitAe::Normal => {
                if let Some((up, down)) = normal.take() {
                    a.speed_brighten = up;
                    a.speed_darken = down;
                    a.exponential_transition_distance = normal_transition_distance();
                }
            }
            TransitAe::Frozen | TransitAe::Snap => {
                // Speeds someone else just wrote (apply_postfx on a volume change) are the new normal.
                // rc174: only the speeds. The distance here is the last snap frame's (400 x dt,
                // 6-40 stops); kept, it made the eye purely exponential at a fraction of HL's speed
                // after every transit (the spiral stair took 3-5 s to show the dungeon, not 1).
                if a.speed_brighten != 0.0 && a.speed_brighten != SNAP_SPEED {
                    *normal = Some((a.speed_brighten, a.speed_darken));
                }
                let (s, d) = if mode == TransitAe::Frozen { (0.0, 1.0) } else { (SNAP_SPEED, SNAP_SPEED * dt) };
                if a.speed_brighten != s || a.speed_darken != s || (a.exponential_transition_distance - d).abs() > 1e-6 {
                    a.speed_brighten = s;
                    a.speed_darken = s;
                    a.exponential_transition_distance = d;
                }
            }
        }
    }
    if *mode_was != Some(mode) {
        if mode_was.is_some() {
            info!("render: transit exposure {mode:?} ({phase:?})");
        }
        *mode_was = Some(mode);
    }
}

/// The fallback "volume": the level's resolved post settings (atmosphere.json).
fn look_settings(look: &HlLook) -> BTreeMap<String, PpVal> {
    let mut out = BTreeMap::new();
    for (k, v) in &look.post {
        let val = if let Some(x) = v.as_f64() {
            PpVal::F(x as f32)
        } else if let Some(a) = v.as_array() {
            let g = |i: usize| a.get(i).and_then(|x| x.as_f64()).map(|x| x as f32);
            match (g(0), g(1), g(2)) {
                (Some(x), Some(y), Some(z)) => PpVal::V([x, y, z, g(3).unwrap_or(1.0)]),
                _ => continue,
            }
        } else {
            continue;
        };
        out.insert(k.clone(), val);
    }
    out
}

/// `OPENHL_LUT_INPLACE=0`: swap a new LUT handle on every rebake (pre-colourfix behaviour, A/B only).
fn lut_in_place() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_LUT_INPLACE").map_or(true, |v| v != "0"))
}

fn grade_enabled() -> bool {
    !std::env::var("OPENHL_GRADE").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off"))
}

fn grade_from(settings: &BTreeMap<String, PpVal>, look: &HlLook) -> Grade {
    if grade_enabled() { ppv::quantize(&ppv::grade_of(settings)) } else { Grade::neutral(look.film()) }
}

fn install_initial_lut(world: &mut World) {
    let look = world.resource::<HlLook>().clone();
    let settings = look_settings(&look);
    let g = grade_from(&settings, &look);
    let handle = world.resource_mut::<Assets<Image>>().add(grade::bake(&g));
    if let Some(mut luts) = world.get_resource_mut::<TonemappingLuts>() {
        luts.blender_filmic = handle.clone();
    } else {
        warn!("render: no TonemappingLuts resource; UE grading unavailable");
    }
    let mut baker = world.resource_mut::<LutBaker>();
    baker.current = Some((g, handle));
    world.insert_resource(PostFx { settings, grade: g, source: "atmosphere.json" });
}

/// Blends the volumes for the active camera (10× a second; UE's blend radii are metres
/// wide, so that is smooth); writes [`PostFx`] when the result changed.
fn update_postfx(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    vols: Res<PpVolumes>,
    look: Res<HlLook>,
    weather: Res<Weather>,
    season: Option<Res<crate::world::seasons::SeasonState>>,
    dn: Option<Res<crate::daynight::DayNight>>,
    ws: Option<Res<crate::world::stream::WorldStream>>,
    shelter: Option<Res<crate::render::rainocc::CameraShelter>>,
    mood: Option<Res<ppv::mood::MoodState>>,
    cams: Query<(&Camera, &GlobalTransform, Has<bevy::core_pipeline::prepass::DepthPrepass>), With<Camera3d>>,
    fx: Option<ResMut<PostFx>>,
    mut commands: Commands,
    mut logged: Local<Option<String>>,
    (wl, ovx, dungeon_pp, mut at_camera): (Option<Res<crate::weather::lighting::WeatherLighting>>, Option<ResMut<OvercastExposure>>, Option<Res<ppv::DungeonPpVolumes>>, Local<String>),
    #[cfg(not(target_arch = "wasm32"))] current_world: Option<Res<crate::dungeons::travel::CurrentWorld>>,
) {
    let now = time.elapsed_secs();
    // A dungeon's own in-level volumes, once extracted (RC40 render-152: the Overland's made the caves a milky wash).
    #[cfg(not(target_arch = "wasm32"))]
    let dungeon_data: Option<Arc<ppv::PpData>> = match current_world.as_deref() {
        Some(crate::dungeons::travel::CurrentWorld::Dungeon(k)) => dungeon_pp.as_deref().and_then(|d| d.for_world(k)).cloned(),
        _ => None,
    };
    #[cfg(target_arch = "wasm32")]
    let dungeon_data: Option<Arc<ppv::PpData>> = None;
    if fx.is_some() && now < *next && !weather.is_changed() && !look.is_changed() && !dungeon_pp.as_ref().is_some_and(|d| d.is_changed()) {
        return;
    }
    *next = now + 0.1;
    let cam = ppv::mood::world_camera(cams.iter().map(|(c, t, p)| (c.is_active, p, t.translation())));
    // Regional mood (`ppv::mood`): HL's indoors domain is "enclosed" (in a room and
    // under cover, debounced) and a room's lighting-sublevel volumes count only inside
    // that room. Off (or without the resource): region bounds alone read Hogsmeade's
    // open street as indoors (atmos-2), so the raw test also needs overhead cover.
    let (indoors, gate) = match mood.as_deref().filter(|_| ppv::mood::enabled()) {
        Some(m) => (m.indoors_smoothed, m.gate.clone()),
        None => (crate::render::rainocc::camera_indoors(ws.as_deref(), cam, shelter.as_deref()) as u8 as f32, None),
    };
    let in_dungeon_look = dungeon_data.is_some();
    // HL's dungeons are interiors throughout (their levels are covered in InsideVolumes).
    let indoors = if in_dungeon_look { 1.0 } else { indoors };
    let (mut settings, source) = match dungeon_data.as_ref().or(vols.0.as_ref()) {
        Some(data) => {
            // A separate world sits at the UE origin ([0, 0, 0]; its volumes are in that frame).
            let origin = if in_dungeon_look { Some([0.0; 3]) } else { ws.as_ref().and_then(|w| w.world.origin_ue_cm.as_deref().and_then(|o| <[f32; 3]>::try_from(o).ok())) };
            // Bounded volumes need the world's UE frame (world mode); levels only get the unbound ones.
            let cam_ue = cam.zip(origin).map(|(p, o)| [(p.x * 100.0 + o[0]) as f64, (p.z * 100.0 + o[1]) as f64, (p.y * 100.0 + o[2]) as f64]);
            // The bounded volumes are the Overland's: none in a separate world (a dungeon).
            // (A dungeon's own volumes are in its own frame: kept.)
            #[cfg(not(target_arch = "wasm32"))]
            let cam_ue = cam_ue.filter(|_| in_dungeon_look || !ppv::areafog::in_separate_world(current_world.as_deref()));
            let season_name = std::env::var("OPENHL_SEASON_GRADE")
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| season.as_ref().map_or("spring", |s| s.season.name()).to_owned());
            let cx = BlendContext {
                season: season_name.to_ascii_lowercase(),
                overcast: weather.overcast,
                indoors,
                dayness: if crate::daynight::enabled() { dn.as_ref().map_or(1.0, |d| d.dayness) } else { 1.0 },
                named: data.named_domains(cam_ue, gate.as_ref()),
                gate,
            };
            (data.blend(cam_ue, &cx), if in_dungeon_look { "dungeon ppvolumes" } else { "ppvolumes" })
        }
        None => (look_settings(&look), "atmosphere.json"),
    };
    // RC32 Q3: the overcast exposure bias on top of the blended `AutoExposureBias` (applied by
    // `apply_postfx`); zero when enclosed, eased with the weather's overcast cross-fade.
    let overcast = wl.as_deref().map_or(weather.overcast, |w| w.overcast);
    let bias = overcast_ev_bias(overcast, indoors);
    if bias != 0.0 {
        let base = ppv::scalar(&settings, "AutoExposureBias");
        settings.insert("AutoExposureBias".into(), PpVal::F(base + bias));
    }
    if let Some(mut o) = ovx {
        let want = OvercastExposure { overcast, bias };
        if *o != want {
            *o = want;
        }
    }
    let grade = grade_from(&settings, &look);
    // rc89 atmos2: the blended look at the camera (one line per change), so a capture can check
    // an area's grade against HL's volumes (the forest's 4500 K, vignette 0.7, grain).
    let line = {
        let t = ppv::scalar(&settings, "SceneColorTint");
        let tint = match settings.get("SceneColorTint") {
            Some(PpVal::V(v)) => format!("({:.2}, {:.2}, {:.2})", v[0], v[1], v[2]),
            _ => format!("{t:.2}"),
        };
        format!(
            "WhiteTemp {:.0} K tint {:+.2}, SceneColorTint {tint}, vignette {:.2}, grain {:.2} / jitter {:.2}, AutoExposureBias {:+.2}, indoors {:.1}",
            ppv::scalar(&settings, "WhiteTemp"),
            ppv::scalar(&settings, "WhiteTint"),
            ppv::scalar(&settings, "VignetteIntensity"),
            ppv::scalar(&settings, "GrainIntensity"),
            ppv::scalar(&settings, "GrainJitter"),
            ppv::scalar(&settings, "AutoExposureBias"),
            indoors
        )
    };
    if *at_camera != line {
        info!("render: post-process at the camera: {line}");
        *at_camera = line;
    }
    let new = PostFx { settings, grade, source };
    match fx {
        Some(mut f) => {
            if *f != new {
                *f = new;
            }
        }
        None => commands.insert_resource(new),
    }
    if logged.as_deref() != Some(source) {
        info!("render: post-process from {source}");
        *logged = Some(source.to_owned());
    }
}

/// The grading LUT: rebaked on a worker when [`PostFx::grade`] changes (at most every
/// 0.25 s), swapped in once the new texture has had frames to upload (no fallback flash).
#[derive(Resource, Default)]
struct LutBaker {
    current: Option<(Grade, Handle<Image>)>,
    task: Option<(Grade, Task<Vec<u8>>)>,
    /// A baked LUT waiting for its GPU upload: (grade, handle, frames left).
    pending: Option<(Grade, Handle<Image>, u32)>,
    last_start: f32,
}

fn bake_lut(time: Res<Time<Real>>, fx: Option<Res<PostFx>>, mut baker: ResMut<LutBaker>, mut images: ResMut<Assets<Image>>, mut luts: Option<ResMut<TonemappingLuts>>) {
    let Some(fx) = fx else { return };
    let now = time.elapsed_secs();
    if let Some((g, h, frames)) = baker.pending.take() {
        if frames > 0 {
            baker.pending = Some((g, h, frames - 1));
        } else {
            if let Some(l) = luts.as_mut() {
                l.blender_filmic = h.clone();
            }
            // The previous LUT's strong handle drops here.
            baker.current = Some((g, h));
        }
        return;
    }
    if let Some((g, task)) = baker.task.as_mut() {
        if let Some(texels) = block_on(poll_once(task)) {
            let g = *g;
            baker.task = None;
            // colourfix 2026-10-13: write the new grade INTO the live LUT image (same handle,
            // same GPU texture: Bevy's `prepare_asset` reuses it via `write_texture`). Swapping
            // in a new handle is not reliably seen: Bevy's tonemapping pass caches its bind
            // group per source texture and never compares the LUT, so a new LUT only took
            // effect when the view's per-frame `post_process_write` flip count was odd (the
            // source texture then alternates and the bind group is rebuilt). Adding CAS (one
            // more flip) toggled that parity: the grade froze or unfroze, which read as
            // "sharpening changes colour" and as the RC25 "browner forest".
            // `OPENHL_LUT_INPLACE=0` restores the old handle swap for A/B.
            let in_place = lut_in_place()
                && baker.current.as_ref().is_some_and(|(_, h)| images.get(h).is_some_and(|i| i.texture_descriptor.size.width as usize == grade::DIM && texels.len() == grade::DIM * grade::DIM * grade::DIM * 8));
            if in_place {
                let h = baker.current.as_ref().map(|(_, h)| h.clone()).expect("checked above");
                if let Some(mut img) = images.get_mut(&h) {
                    img.data = Some(texels);
                }
                baker.current = Some((g, h));
            } else {
                let h = images.add(grade::lut_image(texels));
                baker.pending = Some((g, h, 2));
            }
        }
        return;
    }
    let target = fx.grade;
    let have = baker.current.as_ref().map(|(g, _)| *g);
    if have == Some(target) || now - baker.last_start < 0.25 {
        return;
    }
    baker.last_start = now;
    debug!("render: rebaking the grading LUT ({:?})", target.scene_tint);
    let log = std::env::var("OPENHL_FRAME_LOG").is_ok_and(|v| v == "1");
    baker.task = Some((
        target,
        AsyncComputeTaskPool::get().spawn(async move {
            let t = std::time::Instant::now();
            let texels = grade::bake_texels(&target);
            if log {
                // Each bake is a burst of CPU on the worker pool: should only appear on volume / weather / season changes.
                info!("render: grading LUT rebaked in {:.1} ms", t.elapsed().as_secs_f32() * 1000.0);
            }
            texels
        }),
    ));
}

/// Bevy ChromaticAberration intensity per UE `SceneFringeIntensity` (UE's fringe offset is
/// 1 % of the screen per unit at the corners; Bevy's intensity is that offset).
const FRINGE_TO_BEVY: f32 = 0.005;
fn ppv_dof() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_PPV_DOF").map_or(true, |v| v != "0"))
}

/// `OPENHL_PPV_DOF_NOFOCUS=1`: a volume's DOF f-stop without a focal distance still blurs, focused at
/// 10 m (before the character-look pass; UE leaves DOF off then).
fn dof_nofocus() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_PPV_DOF_NOFOCUS").is_ok_and(|v| v == "1"))
}

/// HL's bloom → Bevy's (see `super::bloom`).
fn bloom_intensity(ue: f32) -> f32 {
    super::bloom_intensity(ue)
}

type FxCameraParts<'a> = (
    Ref<'a, super::Applied>,
    &'a mut BaseGrading,
    Option<&'a mut Bloom>,
    Option<&'a mut AutoExposure>,
    Option<&'a mut Vignette>,
    Option<&'a mut ChromaticAberration>,
    Option<&'a mut ScreenSpaceAmbientOcclusion>,
    Option<&'a mut FilmGrain>,
    Entity,
);

/// UE's film grain for a blended volume set (`GrainIntensity`, `GrainJitter`; `render::tonemap`).
fn film_grain_of(s: &BTreeMap<String, PpVal>) -> Option<FilmGrain> {
    super::tonemap::Grain::from_ppv(ppv::scalar(s, "GrainIntensity"), ppv::scalar(s, "GrainJitter"), super::tonemap::grain_scale()).map(|g| FilmGrain { intensity: g.intensity, jitter: g.jitter })
}

/// [`PostFx`] → the cameras: exposure bias (UE `AutoExposureBias` = stops on top of the
/// curve), HL's compensation curve and metering, bloom, vignette, chromatic aberration.
pub(super) fn apply_postfx(
    fx: Option<Res<PostFx>>,
    vols: Res<PpVolumes>,
    look: Res<HlLook>,
    settings: Res<RenderSettings>,
    mut curves: ResMut<Assets<AutoExposureCompensationCurve>>,
    mut curve_cache: Local<Option<(String, Handle<AutoExposureCompensationCurve>)>>,
    mut cams: Query<FxCameraParts>,
    mut commands: Commands,
    indoor: Res<super::meter::IndoorExposure>,
    look_state: Res<super::LookState>,
    dungeon_pp: Option<Res<ppv::DungeonPpVolumes>>,
    mut last_clamp: Local<Option<(f32, f32)>>,
    dn: Option<Res<crate::daynight::DayNight>>,
    (studio, mut studio_was, dark): (Option<Res<super::studio::StudioLook>>, Local<bool>, Option<Res<DarkFloor>>),
) {
    let Some(fx) = fx else { return };
    let dark_moved = dark.as_ref().is_some_and(|d| d.is_changed());
    let dark_lift = dark.as_deref().map_or(0.0, |d| d.stops);
    // rc85: the creator studio's fixed eye (render::studio): a pinned histogram and a flat curve.
    let studio_on = super::studio::active(studio.as_deref());
    let studio_moved = *studio_was != studio_on;
    *studio_was = studio_on;
    let s = &fx.settings;
    let f = |k: &str| ppv::scalar(s, k);
    // HL's compensation curve from the volumes (the season / exposure-retarget volumes pick it),
    // with the volume's AutoExposureMin/MaxBrightness (EV100) clamp folded in (sky::hl_exposure_curve).
    let ev = |k: &str, d: f32| match s.get(k) {
        Some(PpVal::F(x)) => *x,
        _ => d,
    };
    let (min_ev, max_ev) = (ev("AutoExposureMinBrightness", super::sky::UE_MIN_EV100), ev("AutoExposureMaxBrightness", super::sky::UE_MAX_EV100));
    // Indoors without an HL interior clamp: HL's interior pattern (`meter::indoor_adjust`).
    let (min_ev, max_ev, speed_up, speed_down, indoor_on) = super::meter::indoor_adjust_at(
        indoor.indoors,
        indoor.confirmed,
        super::meter::scene_clamp_ev().filter(|_| super::meter::indoor_lift_guard_enabled()),
        super::meter::indoor_policy(),
        super::meter::ev100_cal(),
        min_ev,
        max_ev,
        f("AutoExposureSpeedUp"),
        f("AutoExposureSpeedDown"),
    );
    // A dungeon's own clamp, guarded against lifting our brighter-than-HL caves to white.
    let (min_ev, max_ev) = if fx.source == "dungeon ppvolumes" && super::meter::dungeon_guard_enabled() {
        super::meter::dungeon_guard(super::meter::scene_clamp_ev(), min_ev, max_ev, super::meter::confirmed_max_lift())
    } else {
        (min_ev, max_ev)
    };
    // Exposure swing pass (owner: moonlit ground read as bright daytime dirt at +14 stops): outdoors
    // on the Overland at night the AutoExposureMinBrightness clamp rises toward `meter::night_min_ev`,
    // so a darker night is no longer lifted to the curve's grey (a departure from HL; escape
    // `OPENHL_AE_NIGHT_FLOOR=0`).
    let nightness = dn.as_deref().map_or(0.0, |d| (1.0 - d.dayness).clamp(0.0, 1.0));
    let min_ev = super::meter::night_floor(min_ev, max_ev, nightness, indoor.indoors, fx.source == "dungeon ppvolumes");
    // The guarded clamp follows the meter readback (~every 120 frames), not only setting changes.
    let clamp_moved = last_clamp.is_none_or(|(a, b)| (a - min_ev).abs() > 0.25 || (b - max_ev).abs() > 0.25);
    if clamp_moved {
        *last_clamp = Some((min_ev, max_ev));
    }
    // The metering mask: `OPENHL_METER_CENTRE` (everywhere, A/B) wins; else centre-weighted
    // indoors under the policy, uniform (HL) elsewhere.
    // Exposure swing pass: outdoors on the Overland, the sky / upper-frame metering mask
    // (`meter::outdoor_mask_image`, `OPENHL_AE_METER_MASK=0` = HL's uniform meter).
    let outdoor_mask = indoor
        .outdoor_mask
        .as_ref()
        .filter(|(s, _)| super::meter::outdoor_mask_active(*s, indoor.indoors, fx.source == "dungeon ppvolumes"))
        .map(|(_, h)| h.clone());
    let mask = look_state.meter_mask.clone().or_else(|| indoor.mask.clone().filter(|_| indoor_on)).or(outdoor_mask).unwrap_or_default();
    let path = match (s.get("AutoExposureBiasCurve"), &vols.0) {
        (Some(PpVal::S(path)), Some(_)) => Some(path.as_str()),
        _ => None,
    };
    // RC41 audit item 3: the volume's HistogramLogMin/Max (only when the blend carries them).
    let raw = |k: &str| match s.get(k) {
        Some(PpVal::F(x)) => Some(*x),
        _ => None,
    };
    let hist = if super::meter::ppv_histogram_enabled() { super::meter::ppv_histogram_range(raw("HistogramLogMin"), raw("HistogramLogMax"), super::sky::ue_ev100_offset()) } else { None };
    let hist = hist.unwrap_or((*super::EXPOSURE_RANGE.start(), *super::EXPOSURE_RANGE.end()));
    // rc175 room range: bright pixels are measured up to the fixed range's top, not clipped at the
    // volume's LogMax (its MaxBrightness clamp still holds the eye; the ceiling needs the real level).
    let hist = if room_range_enabled() { (hist.0, *super::EXPOSURE_RANGE.end()) } else { hist };
    super::meter::set_clamp_max(max_ev);
    let pinned = super::studio::pinned_range(super::studio::studio_exposure());
    let hist = if studio_on { (*pinned.start(), *pinned.end()) } else { hist };
    let hist_moved = super::meter::histogram_range() != hist;
    if hist_moved {
        super::meter::set_histogram_range(hist);
    }
    // A separate world's own look (RC42 dungeon-dark root cause): its volumes set no bias curve
    // unless the blend names one, so the fallback is flat, not the Overland look's.
    let dungeon_look = fx.source == "dungeon ppvolumes";
    let fallback = if dungeon_look && !dungeon_look_curve() { "flat" } else { "look" };
    let key = if studio_on { "studio".to_owned() } else { format!("{}|{min_ev:.2}|{max_ev:.2}|{:.2}..{:.2}", path.unwrap_or(fallback), hist.0, hist.1) };
    let curve = match &*curve_cache {
        Some((k, h)) if *k == key => Some(h.clone()),
        _ if studio_on => AutoExposureCompensationCurve::from_curve(bevy::math::cubic_splines::LinearSpline::new([Vec2::new(-32.0, 0.0), Vec2::new(32.0, 0.0)]))
            .ok()
            .map(|c| curves.add(c))
            .inspect(|h| *curve_cache = Some((key.clone(), h.clone()))),
        _ => {
            let own = path.and_then(|p| vols.0.as_ref().and_then(|d| ppv::curve(d, p)).or_else(|| dungeon_pp.as_deref().and_then(|dp| dp.data.as_ref()).and_then(|d| ppv::curve(d, p))));
            let keys = curve_keys(own, dungeon_look, look.auto_exposure_bias_curve.as_deref());
            keys.and_then(|k| super::sky::hl_exposure_curve(k, min_ev, max_ev))
                .map(|c| curves.add(c))
                .inspect(|h| *curve_cache = Some((key.clone(), h.clone())))
        }
    };
    for (applied, mut base, bloom, ae, vignette, ca, ssao, grain, e) in &mut cams {
        if !(fx.is_changed() || applied.is_changed() || indoor.is_changed() || clamp_moved || hist_moved || studio_moved || dark_moved) {
            continue;
        }
        // UE film grain (`GrainIntensity` / `GrainJitter`: the forest 0.1 / 1, the spider bowl
        // 0.2 / 1), rendered by the vendored effect stack (`OPENHL_FILM_GRAIN=0` = off).
        match (film_grain_of(s), grain) {
            (Some(want), Some(mut g)) => {
                if *g != want {
                    *g = want;
                }
            }
            (Some(want), None) => {
                commands.entity(e).insert(want);
            }
            (None, Some(_)) => {
                commands.entity(e).remove::<FilmGrain>();
            }
            (None, None) => {}
        }
        let mut exposure = if studio_on { 0.0 } else { f("AutoExposureBias") + dark_lift };
        if let ExposureMode::Fixed(stops) = settings.exposure {
            exposure += stops + super::fixed_compensation(&look);
        }
        if (base.0.global.exposure - exposure).abs() > 1e-4 {
            base.0.global.exposure = exposure;
        }
        // rc175 range fit: the same squash in every section (so Bevy's shadow / midtone split is moot).
        let squash = if studio_on { 0.0 } else { dark.as_deref().map_or(0.0, |d| d.squash) };
        let section = if squash > 1e-3 {
            let (gamma, gain) = squash_section(squash, dark.as_deref().map_or(0.0, |d| d.pivot));
            bevy::render::view::ColorGradingSection { gamma, gain, ..default() }
        } else {
            default()
        };
        if base.0.shadows != section {
            base.0.all_sections_mut().for_each(|s| *s = section);
        }
        if let Some(mut b) = bloom {
            let want = bloom_intensity(f("BloomIntensity"));
            if (b.intensity - want).abs() > 1e-5 {
                b.intensity = want;
            }
        }
        // DOF only where a volume asks for it (HL: Diaphragm DOF, `DepthOfFieldQuality=2`, used by
        // one world volume; dialogue / cinematic cameras). WP-F; `OPENHL_PPV_DOF=0` = never.
        // UE's Diaphragm DOF runs only with `DepthOfFieldFocalDistance > 0` (DiaphragmDOF::IsEnabled;
        // cine cameras set it, the gameplay camera never does). HL's overland volume
        // (`OverlandPostProcessVolumeWithBlendDomain`, unbound) overrides only the f-stop (1.2), so HL
        // never blurs in play. We used to fill in a 10 m focus: every character within a few metres of
        // the camera (the player in third person, every close-up) was out of focus at f/1.2
        // (character-look pass, 2026-10-27). `OPENHL_PPV_DOF_NOFOCUS=1` restores the 10 m fallback.
        if ppv_dof() {
            match s.get("DepthOfFieldFstop") {
                Some(_) if f("DepthOfFieldFstop") > 0.0 && (f("DepthOfFieldFocalDistance") > 0.0 || dof_nofocus()) => {
                    let focal_cm = f("DepthOfFieldFocalDistance");
                    let sensor_mm = if f("DepthOfFieldSensorWidth") > 0.0 { f("DepthOfFieldSensorWidth") } else { 24.576 };
                    commands.entity(e).insert(bevy::post_process::dof::DepthOfField {
                        mode: bevy::post_process::dof::DepthOfFieldMode::Bokeh,
                        focal_distance: if focal_cm > 0.0 { focal_cm * 0.01 } else { 10.0 },
                        aperture_f_stops: f("DepthOfFieldFstop"),
                        // UE gives the sensor width; Bevy wants the height (16:9).
                        sensor_height: sensor_mm * 0.001 * 9.0 / 16.0,
                        ..default()
                    });
                }
                _ => {
                    commands.entity(e).remove::<bevy::post_process::dof::DepthOfField>();
                }
            }
        }
        if let Some(mut a) = ae {
            let (lo, hi) = (f("AutoExposureLowPercent").clamp(0.0, 100.0) / 100.0, f("AutoExposureHighPercent").clamp(0.0, 100.0) / 100.0);
            a.filter = lo.min(hi - 0.01)..=hi;
            if a.range != (hist.0..=hist.1) {
                a.range = hist.0..=hist.1;
            }
            let (up, down, dist) = catchup_speeds(speed_up.max(0.1), speed_down.max(0.1), ae_catchup());
            a.speed_brighten = up;
            a.speed_darken = down;
            a.exponential_transition_distance = dist;
            if a.metering_mask != mask {
                a.metering_mask = mask.clone();
            }
            if let Some(c) = &curve
                && a.compensation_curve != *c
            {
                a.compensation_curve = c.clone();
            }
        }
        // UE VignetteIntensity 0.4 is a gentle darkening of the corners (Bevy ×0.5).
        let vig = f("VignetteIntensity");
        match vignette {
            Some(mut v) if vig > 0.0 => v.intensity = (vig * 0.5).min(1.0),
            Some(_) => {
                commands.entity(e).remove::<Vignette>();
            }
            None if vig > 0.0 => {
                commands.entity(e).insert(Vignette { intensity: (vig * 0.5).min(1.0), radius: 0.9, smoothness: 3.0, ..default() });
            }
            None => {}
        }
        if let Some(mut ao) = ssao {
            let (intensity, depth_radius, max_radius) = ao_params(s);
            if ao.intensity != intensity || ao.depth_radius != depth_radius || ao.max_radius != max_radius {
                ao.intensity = intensity;
                ao.depth_radius = depth_radius;
                ao.max_radius = max_radius;
            }
        }
        let fringe = f("SceneFringeIntensity") * FRINGE_TO_BEVY;
        match ca {
            Some(mut c) if fringe > 1e-4 => c.intensity = fringe,
            Some(_) => {
                commands.entity(e).remove::<ChromaticAberration>();
            }
            None if fringe > 1e-4 => {
                commands.entity(e).insert(ChromaticAberration { intensity: fringe, ..default() });
            }
            None => {}
        }
    }
}

/// A flat bias curve (0 stops over the whole range): what UE applies when the blended volumes
/// set no `AutoExposureBiasCurve`.
const FLAT_CURVE: [[f32; 2]; 2] = [[super::sky::UE_MIN_EV100, 0.0], [super::sky::UE_MAX_EV100, 0.0]];

/// `OPENHL_DUNGEON_LOOK_CURVE=1`: a separate world whose own volumes name no bias curve takes the
/// Overland look's (`C_UberExposure_CompensationCurve_DayNight_Overland`), as RC40-RC42 (read once).
///
/// RC42 dungeon-dark root cause (render-154 Cairn_8 / Azkaban): every separate world ran on that
/// curve, -2.0..-2.2 stops at the caves' metered EV100 -0.5..-2 (its night end), on top of the
/// dungeon volume's own `AutoExposureBias` (-2 / -2.2). HL applies no curve there: the Overland's
/// unbounded exposure-retarget volume lives in the Overland level, a dungeon is its own world, and
/// a volume that sets none leaves `ExposureCompensationCurve` at 1. Only Cav_03's volume names the
/// dungeon curve (`C_DungeonExposure_Curve`), which the blend carries and which is kept.
pub fn dungeon_look_curve() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_DUNGEON_LOOK_CURVE").is_ok_and(|v| v.trim() == "1"))
}

/// The bias-curve keys for a blend: the volumes' own curve when the blend names one that is in the
/// data (`own`), else the Overland look's (`look`), except in a separate world's own look
/// (`dungeon_look`), where UE has none: flat ([`dungeon_look_curve`] = the old fallback).
pub fn curve_keys<'a>(own: Option<&'a [[f32; 2]]>, dungeon_look: bool, look: Option<&'a [[f32; 2]]>) -> Option<&'a [[f32; 2]]> {
    own.filter(|k| k.len() >= 2).or(if dungeon_look && !dungeon_look_curve() { Some(&FLAT_CURVE) } else { look })
}

/// UE AO → the (patched) Bevy SSAO: `AmbientOcclusionIntensity` as is; the radius, unless
/// `AmbientOcclusionRadiusInWS`, is UE's view-space radius (`AmbientOcclusionRadius / 400` of
/// the view depth, i.e. HL's 200 → half the depth), capped at [`AO_MAX_RADIUS_M`].
/// `OPENHL_AO_DEPTH_RADIUS` overrides the fraction (0 = Bevy's fixed 0.73 m),
/// `OPENHL_AO_INTENSITY` the intensity, `OPENHL_AO_MAX_RADIUS` the cap.
fn ao_params(s: &BTreeMap<String, PpVal>) -> (f32, f32, f32) {
    let intensity = super::sky::dev_f("OPENHL_AO_INTENSITY").unwrap_or_else(|| ppv::scalar(s, "AmbientOcclusionIntensity")).clamp(0.0, 1.0);
    let in_ws = matches!(s.get("AmbientOcclusionRadiusInWS"), Some(PpVal::F(x)) if *x > 0.5);
    let frac = if in_ws { 0.0 } else { ppv::scalar(s, "AmbientOcclusionRadius") / 400.0 };
    let max = super::sky::dev_f("OPENHL_AO_MAX_RADIUS").unwrap_or(AO_MAX_RADIUS_M).max(0.1);
    (intensity, super::sky::dev_f("OPENHL_AO_DEPTH_RADIUS").unwrap_or(frac).clamp(0.0, 2.0), max)
}

/// Bevy's visibility-bitmask AO draws dark halos around thin foliage once its radius reaches
/// tens of metres (UE's SSAO fades with `AmbientOcclusionFadeDistance` and samples coarser
/// mips); past a few metres the large-scale occlusion comes from the GI volumes anyway.
const AO_MAX_RADIUS_M: f32 = 1.5;


// ---------------------------------------------------------------------------------------------
// rc85 dark-room floor (owner: "find out why it's super dark ... so even dark rooms like this or
// dungeons are visible consistently without us hotfixing each one").
//
// Root cause (scratch notes rc85-protocol.md): our eye follows HL's volumes exactly, and HL's dark
// designs carry exposure settings that assume HL's own scene light: Castle_Dungeon_19's lighting
// level clamps the eye at AutoExposureMinBrightness EV100 0 and its night volume adds bias -2
// (+ gamma 0.8); Cav_Dungeon_05 runs bias -2 with a C_zero curve and a cyan scene tint. Our scenes
// there meter 1-3 stops under that floor (CD19 p50 EV100 -2.8, the eye pinned at 0) or spread wider
// below the window (Cav_05: p50 1.8 stops under the 80-98 % band), so the frame's middle lands 4-5
// stops under grey: mid 3 of 255 while HL's yardstick for dungeons is mid 20-40. Rooms that pair a
// clamp with a curve that opens the eye (Castle_Dungeon_1: +1.5 bias on C_DungeonExposure) were fine.
//
// The floor is one rule for every such place: from the read-back histogram (pre-exposure, so no
// feedback), the frame's median is put through what the player sees of it (the applied eye, the
// camera's grading exposure: HL's bias and the night term, then the volume's own grade and film
// curve, `grade::Grader`); if its display code is under [`DARK_FLOOR_CODE`], the bias rises until it
// is, at most [`DARK_FLOOR_MAX_LIFT`] stops. Only in separate worlds (dungeons) and enclosed rooms;
// a frame whose middle already shows is untouched (rooms that were right stay HL's).
// `OPENHL_DARK_FLOOR=0`: off; `OPENHL_DARK_FLOOR_CODE` (sRGB 0-255), `OPENHL_DARK_FLOOR_MAX_LIFT`.
// ---------------------------------------------------------------------------------------------

/// The floor for the frame's median on screen (sRGB code 0-255; HL's yardstick for dark interiors
/// and dungeons puts the middle at 12-40).
pub const DARK_FLOOR_CODE: f32 = 20.0;
/// The most the floor lifts (stops).
pub const DARK_FLOOR_MAX_LIFT: f32 = 3.0;
/// How fast the lift follows (stops/s), about HL's interior adaptation.
const DARK_FLOOR_SPEED: f32 = 3.0;

pub fn dark_floor_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| shared::social::env_on("OPENHL_DARK_FLOOR"))
}

fn dark_floor_params() -> (f32, f32) {
    static V: std::sync::OnceLock<(f32, f32)> = std::sync::OnceLock::new();
    *V.get_or_init(|| {
        let f = |k: &str| std::env::var(k).ok().and_then(|v| v.trim().parse::<f32>().ok()).filter(|v| v.is_finite());
        (f("OPENHL_DARK_FLOOR_CODE").unwrap_or(DARK_FLOOR_CODE).clamp(0.0, 255.0), f("OPENHL_DARK_FLOOR_MAX_LIFT").unwrap_or(DARK_FLOOR_MAX_LIFT).max(0.0))
    })
}

// rc175 room range (owner: "we need the castle to be visible inside"). Two settled looks the floor
// alone could not fix, both a mismatch between HL's room settings and our scene's light:
// - **white-out**: SUB_SlytherinDungeon_LIGHTING clamps the eye at AutoExposureMaxBrightness EV100 1
//   (HL's room meters under it), but our lit stairs inside it meter ~EV100 8, so the clamp exposed
//   them 7 stops over grey. The volume's HistogramLogMax (EV100 4) also pinned the meter there, so
//   nothing could see how bright the frame really was;
// - **black void**: from the lit landing above, the room below sits ~8 stops under the stone that
//   sets the eye; the floor's +3 stops still left it at code 0-1, and more would blow the stone.
// The rule, in the same scope as the floor (enclosed rooms, separate worlds):
// - the meter reads up to the fixed range's top (bright pixels are measured, not clipped at the
//   volume's LogMax; HL's MaxBrightness clamp still holds the eye where the room is as dark as HL's);
// - **ceiling**: while a volume's MaxBrightness clamp holds the eye (the window meter is above it),
//   the frame's median is never shown brighter than middle grey: the bias drops by up to the stops
//   the clamp lifted. A room as dark as HL designs it (meter under the clamp) is untouched;
// - **range fit**: when the floor is at its most and the median still shows under the floor code,
//   the frame's log luminance is compressed around middle grey (at most [`ROOM_RANGE_MAX_SQUASH`]),
//   so the dark part rises without the lit part blowing out (Bevy's colour-grading sections, applied
//   before the exposure: `out = (in x gain)^(1/gamma)`, pivoted at the level shown as grey).
// `OPENHL_ROOM_RANGE=0`: off (the rc85-rc174 floor alone and the volume's histogram range).
// ---------------------------------------------------------------------------------------------

/// The most the range fit compresses log luminance (`1/gamma >= 1 - this`).
pub const ROOM_RANGE_MAX_SQUASH: f32 = 0.35;
/// How fast the range fit follows (squash per second).
const ROOM_RANGE_SPEED: f32 = 0.5;
/// How fast the ceiling darkens (stops/s): an entry under the clamp is over-exposed until it lands.
const ROOM_CEILING_SPEED: f32 = 9.0;

pub fn room_range_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| shared::social::env_on("OPENHL_ROOM_RANGE"))
}

/// Middle grey (log2) as the floor's `placed` values measure it.
fn grey_log2() -> f32 {
    0.18f32.log2()
}

/// The ceiling's (negative) bias: a median placed above middle grey comes down to it, by at most
/// `budget` stops (what the clamp lifted); 0 when it already shows at or under grey.
pub fn room_ceiling(placed: f32, budget: f32) -> f32 {
    -(placed - grey_log2()).clamp(0.0, budget.max(0.0))
}

/// The range fit's squash (0..=`max`): how much to compress log luminance around grey so a median
/// placed at `placed` (already lifted) shows at `code`.
pub fn room_squash(display: &impl Fn([f32; 3]) -> [f32; 3], placed: f32, code: f32, max: f32) -> f32 {
    let grey = grey_log2();
    if placed >= grey || display_code(display, placed) >= code || display_code(display, grey) <= code {
        return 0.0;
    }
    // The level that shows at `code` (between the median and grey).
    let (mut lo, mut hi) = (placed, grey);
    for _ in 0..20 {
        let mid = 0.5 * (lo + hi);
        if display_code(display, mid) >= code { hi = mid } else { lo = mid }
    }
    (1.0 - (grey - hi) / (grey - placed)).clamp(0.0, max)
}

/// Bevy's section `(gamma, gain)` for a squash, pivoted at the raw (pre-exposure) log2 `pivot`.
pub fn squash_section(squash: f32, pivot: f32) -> (f32, f32) {
    let gamma = 1.0 / (1.0 - squash.clamp(0.0, 0.9));
    (gamma, (pivot * (gamma - 1.0)).exp2())
}

/// The extra bias (stops) the dark-room floor adds now (0 outside its scope or above the floor).
#[derive(Resource, Default, Clone, Copy, Debug, PartialEq)]
pub struct DarkFloor {
    pub stops: f32,
    /// What the last readback asked for.
    pub want: f32,
    /// The frame median's display code without the lift, at the last readback.
    pub median: Option<f32>,
    /// rc175 range fit: the log-luminance squash now (0 = none), what the last readback asked for,
    /// and the raw log2 level it pivots on (shown at middle grey).
    pub squash: f32,
    pub want_squash: f32,
    pub pivot: f32,
}

/// The median of a read-back histogram as log2 luminance (bin 0 = under the range counts as its floor).
pub fn histogram_median(bins: &[u32], min_log: f32, range: f32) -> Option<f32> {
    let total: u64 = bins.iter().map(|&b| b as u64).sum();
    if total == 0 || bins.len() < 2 {
        return None;
    }
    let half = total.div_ceil(2);
    let mut acc = 0u64;
    for (i, &b) in bins.iter().enumerate() {
        acc += b as u64;
        if acc >= half {
            let n = (bins.len() - 1) as f32;
            return Some(if i == 0 { min_log } else { min_log + (i as f32 - 0.5) / n * range });
        }
    }
    None
}

/// rc90 light: whether half the histogram's weight sits under its range (bin 0). The median is then
/// unknown (anywhere below the range), and `histogram_median` reads it as the range floor.
pub fn median_below_range(bins: &[u32]) -> bool {
    let total: u64 = bins.iter().map(|&b| b as u64).sum();
    total > 0 && bins.first().is_some_and(|&b| 2 * b as u64 >= total)
}

/// rc90 light (owner on rc89: "it gets darker / brighter based on where the character is"): a
/// readback whose median is under the histogram range leaves the dark floor where it is. rc85 read
/// such a median as the range floor, i.e. the full +3 stops: in the Faculty Tower (rc89, owner's
/// log 21:37-21:40) the lift jumped 0 -> +3.0 -> +2.1 -> +0.07 within 20 s as half the frame went in
/// and out of the black under the range (57 % below range at one dolly shot, 0 % a few metres on),
/// lifting the whole room 3 stops for a view, not for its light. `OPENHL_DARK_FLOOR_HOLD=0`: rc85.
pub fn dark_floor_hold() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_DARK_FLOOR_HOLD").is_ok_and(|v| v.trim() == "0" || v.eq_ignore_ascii_case("off")))
}

/// A grey of log2 luminance `x` (before the LUT) as an sRGB display code 0-255 through `display`
/// (linear scene colour -> linear display colour).
pub fn display_code(display: &impl Fn([f32; 3]) -> [f32; 3], x: f32) -> f32 {
    let v = x.exp2();
    let d = display([v; 3]);
    let y = (0.2126 * d[0] + 0.7152 * d[1] + 0.0722 * d[2]).clamp(0.0, 1.0);
    let s = if y <= 0.0031308 { 12.92 * y } else { 1.055 * y.powf(1.0 / 2.4) - 0.055 };
    s * 255.0
}

/// The smallest lift (stops, within `0..=max`) that shows a median at `placed` (log2) at `code` or
/// brighter; 0 when it already does.
pub fn dark_floor_lift(display: &impl Fn([f32; 3]) -> [f32; 3], placed: f32, code: f32, max_lift: f32) -> f32 {
    if display_code(display, placed) >= code {
        return 0.0;
    }
    if display_code(display, placed + max_lift) <= code {
        return max_lift;
    }
    let (mut lo, mut hi) = (0.0f32, max_lift);
    for _ in 0..16 {
        let mid = 0.5 * (lo + hi);
        if display_code(display, placed + mid) >= code {
            hi = mid
        } else {
            lo = mid
        }
    }
    hi
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn update_dark_floor(
    time: Res<Time<Real>>,
    fx: Option<Res<PostFx>>,
    indoor: Res<super::meter::IndoorExposure>,
    world: Option<Res<crate::dungeons::travel::CurrentWorld>>,
    studio: Option<Res<super::studio::StudioLook>>,
    settings: Res<RenderSettings>,
    mut st: ResMut<DarkFloor>,
    mut seq: Local<u32>,
    view: Option<Res<crate::transit::TransitView>>,
    cams: Query<(&Camera, &bevy::render::view::ColorGrading), (With<Camera3d>, With<AutoExposure>)>,
) {
    let separate = super::ppv::areafog::in_separate_world(world.as_deref());
    let scope = dark_floor_enabled() && matches!(settings.exposure, ExposureMode::Auto) && (separate || indoor.indoors) && !super::studio::active(studio.as_deref());
    let s = bevy::post_process::auto_exposure::openhl_readback_seq();
    if !scope {
        if st.stops != 0.0 || st.want != 0.0 || st.median.is_some() || st.squash != 0.0 || st.want_squash != 0.0 {
            *st = DarkFloor::default();
        }
        return;
    }
    if s != *seq {
        *seq = s;
        let grading = cams.iter().find(|(c, _)| c.is_active).map(|(_, g)| g.global.exposure);
        if let (Some((bins, lo, r)), Some(e), Some(fx), Some(g)) = (bevy::post_process::auto_exposure::openhl_histogram(), bevy::post_process::auto_exposure::openhl_exposure(), fx.as_deref(), grading)
            && !(dark_floor_hold() && median_below_range(&bins))
            && let Some(m) = histogram_median(&bins, lo, r)
            // rc90 light: a readback that is not a number (no frame drawn yet) never moves the floor.
            && (m + e + g).is_finite()
        {
            // The grading exposure carries the lift already applied: take it out.
            let placed = m + e + g - st.stops;
            let grader = grade::Grader::new(&fx.grade);
            let display = |c: [f32; 3]| grader.apply(c);
            let (code, max) = dark_floor_params();
            let mut want = dark_floor_lift(&display, placed, code, max);
            let mut squash = 0.0;
            if room_range_enabled() {
                if want >= max {
                    squash = room_squash(&display, placed + max, code, ROOM_RANGE_MAX_SQUASH);
                } else if want <= 0.0 {
                    // rc175 ceiling: the stops HL's MaxBrightness clamp lifts the window meter by.
                    let (low, high) = (ppv::scalar(&fx.settings, "AutoExposureLowPercent") / 100.0, ppv::scalar(&fx.settings, "AutoExposureHighPercent") / 100.0);
                    let budget = super::aesweep::windowed_meter(&bins, lo, r, low.clamp(0.0, 1.0), high.clamp(0.0, 1.0))
                        .zip(super::meter::clamp_max())
                        .map_or(0.0, |(w, cap)| w + super::sky::ue_clamp_ev100_offset() - cap);
                    want = room_ceiling(placed, budget);
                }
                // The raw level the range fit keeps at grey, with the lift this readback asks for.
                st.bypass_change_detection().pivot = grey_log2() - (e + g - st.stops + want);
            }
            st.bypass_change_detection().median = Some(display_code(&display, placed));
            if (want - st.want).abs() > 0.05 {
                st.bypass_change_detection().want = want;
            }
            if (squash - st.want_squash).abs() > 0.01 {
                st.bypass_change_detection().want_squash = squash;
            }
        }
    }
    // Behind the curtain the eye snaps (`transit_exposure`), so the floor does too.
    let snap = view.as_deref().is_some_and(|v| v.phase != crate::transit::Phase::Idle);
    let speed = if st.want < 0.0 || st.stops < 0.0 { ROOM_CEILING_SPEED } else { DARK_FLOOR_SPEED };
    let step = if snap { f32::MAX } else { speed * time.delta_secs() };
    let sq_step = if snap { f32::MAX } else { ROOM_RANGE_SPEED * time.delta_secs() };
    let sq_next = st.squash + (st.want_squash - st.squash).clamp(-sq_step, sq_step);
    if sq_next != st.squash {
        st.squash = sq_next;
    }
    let next = st.stops + (st.want - st.stops).clamp(-step, step);
    if next != st.stops {
        st.stops = next;
    }
}

/// `exposure:` every 10 s: the adapted auto exposure read back from the GPU (vendored
/// bevy_post_process `openhl_exposure`, stops added to the camera's EV100 9.7) and, assuming it has
/// settled, the scene EV100 it metered: the x where HL's curve with the volume's clamp gives that
/// exposure (Bevy: exposure = curve(x) - x). For "where does this place meter" questions
/// (the Forbidden Forest at 10:00 rendering near black).
fn log_exposure(
    fx: Option<Res<PostFx>>,
    look: Res<HlLook>,
    vols: Res<PpVolumes>,
    indoor: Res<super::meter::IndoorExposure>,
    ovx: Option<Res<OvercastExposure>>,
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    dark: Option<Res<DarkFloor>>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 10.0;
    let Some(e) = bevy::post_process::auto_exposure::openhl_exposure() else { return };
    let Some(fx) = fx else { return };
    let s = &fx.settings;
    let ev = |k: &str, d: f32| match s.get(k) {
        Some(PpVal::F(x)) => *x,
        _ => d,
    };
    let (min_ev, max_ev) = (ev("AutoExposureMinBrightness", super::sky::UE_MIN_EV100), ev("AutoExposureMaxBrightness", super::sky::UE_MAX_EV100));
    let (min_ev, max_ev, _, _, indoor_on) = super::meter::indoor_adjust_at(indoor.indoors, indoor.confirmed, super::meter::scene_clamp_ev().filter(|_| super::meter::indoor_lift_guard_enabled()), super::meter::indoor_policy(), super::meter::ev100_cal(), min_ev, max_ev, 0.0, 0.0);
    let (min_ev, max_ev) = if fx.source == "dungeon ppvolumes" && super::meter::dungeon_guard_enabled() {
        super::meter::dungeon_guard(super::meter::scene_clamp_ev(), min_ev, max_ev, super::meter::confirmed_max_lift())
    } else {
        (min_ev, max_ev)
    };
    let own: Option<Vec<[f32; 2]>> = match (s.get("AutoExposureBiasCurve"), vols.0.as_ref()) {
        (Some(PpVal::S(p)), Some(d)) => ppv::curve(d, p).map(<[[f32; 2]]>::to_vec),
        _ => None,
    };
    let keys: Vec<[f32; 2]> = curve_keys(own.as_deref(), fx.source == "dungeon ppvolumes", look.auto_exposure_bias_curve.as_deref()).map(<[[f32; 2]]>::to_vec).unwrap_or_default();
    let (lo, hi) = (*super::EXPOSURE_RANGE.start(), *super::EXPOSURE_RANGE.end());
    let mut best = (f32::MAX, lo);
    let mut x = lo;
    while x <= hi {
        let d = (super::sky::hl_exposure_curve_at(&keys, min_ev, max_ev, x) - x - e).abs();
        if d < best.0 {
            best = (d, x);
        }
        x += 0.05;
    }
    // `best.1` is Bevy's raw reading; the scene EV100 is of the debiased average (`render::meter`).
    let metered = super::meter::meter_unbias(best.1) + super::sky::ue_ev100_offset();
    // Pre-clamp meter from the same frame's histogram (vendored `openhl_meter`): the scene's real
    // EV100 even when the volume's clamp pins the exposure (Sealed Door: clamp EV100 ≤ 1), and how
    // much of the screen sits in the histogram's top / bottom bins (out of the metering range).
    let pre = bevy::post_process::auto_exposure::openhl_meter().map_or(String::new(), |(mean, lo, hi)| {
        format!("; pre-clamp meter EV100 {:.1} (log2 lum {mean:.2}, {:.0} % below range, {:.0} % at the top bin)", mean + super::sky::ue_ev100_offset(), lo * 100.0, hi * 100.0)
    });
    // Night lighting pass (interiors): the "metered" value above is a fit of the applied exposure to
    // the curve (ambiguous on the 13..16 ramp, where the exposure is flat, and off by up to ~1 stop
    // under a volume's own histogram range); the "pre-clamp meter" is the mean of all lit pixels, not
    // HL's window. This is the meter itself: the Low..High percent window of the read-back histogram.
    let window = bevy::post_process::auto_exposure::openhl_histogram()
        .and_then(|(b, lo, r)| {
            let (low, high) = (ppv::scalar(s, "AutoExposureLowPercent") / 100.0, ppv::scalar(s, "AutoExposureHighPercent") / 100.0);
            super::aesweep::windowed_meter(&b, lo, r, low.clamp(0.0, 1.0), high.clamp(0.0, 1.0))
        })
        .map_or(String::new(), |m| format!("; window meter EV100 {:.1} (HL bias {:+.2})", m + super::sky::ue_ev100_offset(), super::sky::bias_curve_at(&keys, m + super::sky::ue_ev100_offset())));
    let dark = dark.as_deref().filter(|d| d.median.is_some() || d.stops != 0.0).map_or(String::new(), |d| format!("; dark floor {:+.2} stops (want {:+.2}, median shows at {:.1} of 255 unlifted), range squash {:.2}", d.stops, d.want, d.median.unwrap_or(f32::NAN), d.squash));
    let pre = format!("{window}{pre}{dark}");
    let ovx = ovx.map_or_else(OvercastExposure::default, |o| *o);
    info!(
"exposure: {e:+.2} stops adapted; metered scene EV100 ~ {metered:.1} (HL bias curve {:+.2} stops, clamp EV100 {min_ev:.0}..{max_ev:.0}{}, fit residual {:.2}){pre}; overcast {:.2} bias {:+.2} EV (OPENHL_OVERCAST_EV max {:.2})",
        super::sky::bias_curve_at(&keys, metered),
        if indoor_on { " indoor" } else { "" },
        best.0,
        ovx.overcast,
        ovx.bias,
        overcast_ev_max()
    );
}

#[cfg(test)]
mod tests {
    /// RC42 dungeon-dark root cause: a separate world's own look takes a flat curve when its volumes
    /// name none (the Overland look's curve stays the fallback for the Overland's own blends), and the
    /// dungeon curve a volume names (Cav_03) is kept.
    #[test]
    fn dungeon_look_takes_a_flat_curve_unless_its_volumes_name_one() {
        use super::{FLAT_CURVE, curve_keys};
        let look = [[-10.0f32, -7.0], [16.0, 2.5]];
        let dungeon = [[-8.0f32, -5.0], [0.0, -1.0]];
        assert_eq!(curve_keys(None, true, Some(&look)), Some(&FLAT_CURVE[..]));
        assert_eq!(curve_keys(None, false, Some(&look)), Some(&look[..]));
        assert_eq!(curve_keys(Some(&dungeon), true, Some(&look)), Some(&dungeon[..]));
        assert_eq!(curve_keys(Some(&dungeon[..1]), true, Some(&look)), Some(&FLAT_CURVE[..]), "a one-key curve is no curve");
        assert_eq!(curve_keys(None, false, None), None);
        for k in FLAT_CURVE {
            assert_eq!(super::super::sky::bias_curve_at(&FLAT_CURVE, k[0]), 0.0);
        }
    }

    /// rc174 catch-up: the vendored shader's step (`auto_exposure.wgsl`) with the scaled speeds closes
    /// the spiral stair's ~10-stop gap to within 2 stops in well under a second at the castle's
    /// SpeedDown 6 (1.4 s before), and moves a gap under 1.5 stops exactly as before.
    #[test]
    fn catchup_closes_big_gaps_and_leaves_small_ones() {
        use super::catchup_speeds;
        // One frame of the shader, darkening (target above the exposure).
        let step = |gap: f32, speed: f32, dist: f32, dt: f32| gap - (speed * dt).min(gap * speed * dt / dist);
        let time_to = |gap0: f32, within: f32, (speed, dist): (f32, f32)| {
            let (mut gap, mut t) = (gap0, 0.0f32);
            while gap > within {
                gap = step(gap, speed, dist, 1.0 / 60.0);
                t += 1.0 / 60.0;
            }
            t
        };
        let (_, down, dist) = catchup_speeds(12.0, 6.0, 1.0);
        assert_eq!((down, dist), (6.0, 1.5), "k = 1 is Bevy's default distance and HL's speed");
        let before = time_to(10.0, 2.0, (down, dist));
        let (up4, down4, dist4) = catchup_speeds(12.0, 6.0, 4.0);
        let after = time_to(10.0, 2.0, (down4, dist4));
        assert!(before > 1.3 && after < 0.6, "before {before:.2} s, after {after:.2} s");
        for gap in [0.2f32, 0.8, 1.4] {
            assert!((step(gap, down, dist, 1.0 / 60.0) - step(gap, down4, dist4, 1.0 / 60.0)).abs() < 1e-6, "gap {gap}");
        }
        assert_eq!(up4 / dist4, 12.0 / 1.5, "brightening keeps its small-gap rate too");
    }

    /// rc85 dark-room floor: the histogram median, the lift to the floor (never down, capped), and
    /// the system initialises in a World.
    #[test]
    fn dark_floor_lifts_only_frames_under_the_floor() {
        use super::{dark_floor_lift, histogram_median};
        let mut bins = vec![0u32; 64];
        bins[32] = 10;
        let m = histogram_median(&bins, -10.0, 20.0).unwrap();
        assert!((m - (-10.0 + 31.5 / 63.0 * 20.0)).abs() < 1e-4);
        bins[0] = 30;
        assert_eq!(histogram_median(&bins, -10.0, 20.0), Some(-10.0), "most of the frame under the range");
        assert_eq!(histogram_median(&[0; 64], -10.0, 20.0), None);
        // A plain display (linear in = linear out, clipped): grey 0.18 shows at ~118.
        let display = |c: [f32; 3]| c.map(|x| x.min(1.0));
        let grey = 0.18f32.log2();
        assert!((super::display_code(&display, grey) - 117.8).abs() < 1.0);
        assert_eq!(dark_floor_lift(&display, grey, 18.0, 3.0), 0.0, "a frame that shows is untouched");
        let l = dark_floor_lift(&display, grey - 5.0, 18.0, 3.0);
        assert!(l > 0.0 && l < 3.0 && (super::display_code(&display, grey - 5.0 + l) - 18.0).abs() < 0.2, "{l}");
        assert_eq!(dark_floor_lift(&display, grey - 12.0, 18.0, 3.0), 3.0, "capped");
    }

    /// rc175 room range: the ceiling brings a clamp-lifted median down to grey within the clamp's
    /// lift; the range fit lifts a median the floor could not reach and keeps grey where it was.
    #[test]
    fn room_range_ceiling_and_fit() {
        use super::{display_code, room_ceiling, room_squash, squash_section};
        let grey = 0.18f32.log2();
        assert_eq!(room_ceiling(grey - 1.0, 5.0), 0.0, "a median under grey is untouched");
        assert_eq!(room_ceiling(grey + 7.0, 0.0), 0.0, "no clamp lift, no ceiling");
        assert!((room_ceiling(grey + 7.0, 5.0) + 5.0).abs() < 1e-6, "at most the clamp's lift");
        assert!((room_ceiling(grey + 2.0, 5.0) + 2.0).abs() < 1e-6);
        let display = |c: [f32; 3]| c.map(|x| x.min(1.0));
        assert_eq!(room_squash(&display, grey - 2.0, 20.0, 0.35), 0.0, "a median that shows needs no fit");
        let s = room_squash(&display, grey - 6.0, 20.0, 0.35);
        let lifted = grey - 6.0 * (1.0 - s);
        assert!(s > 0.0 && s < 0.35 && (display_code(&display, lifted) - 20.0).abs() < 0.5, "{s}");
        assert_eq!(room_squash(&display, grey - 12.0, 20.0, 0.35), 0.35, "capped");
        // Bevy's section: (raw x gain)^(1/gamma) keeps the pivot and scales distances from it.
        let (pivot, sq) = (-11.0f32, 0.3f32);
        let (gamma, gain) = squash_section(sq, pivot);
        let out = |x: f32| (x.exp2() * gain).powf(1.0 / gamma).log2();
        assert!((out(pivot) - pivot).abs() < 1e-3);
        assert!((out(pivot - 6.0) - (pivot - 6.0 * (1.0 - sq))).abs() < 1e-3);
    }

    /// rc90 light: a median under the histogram range is unknown, not the range floor (the floor
    /// holds instead of jumping to its +3 stop cap).
    #[test]
    fn median_under_the_range_is_flagged() {
        use super::median_below_range;
        let mut bins = vec![0u32; 64];
        bins[32] = 10;
        assert!(!median_below_range(&bins));
        bins[0] = 9;
        assert!(!median_below_range(&bins), "just under half");
        bins[0] = 10;
        assert!(median_below_range(&bins));
        assert!(!median_below_range(&[0; 64]));
    }

    #[test]
    fn dark_floor_system_initialises_in_world() {
        use super::*;
        let mut world = World::new();
        world.insert_resource(Time::<Real>::default());
        world.insert_resource(RenderSettings::default());
        world.init_resource::<crate::render::meter::IndoorExposure>();
        world.init_resource::<DarkFloor>();
        world.insert_resource(crate::dungeons::travel::CurrentWorld::Dungeon("Castle_Dungeon_19".into()));
        let mut sys = IntoSystem::into_system(update_dark_floor);
        sys.initialize(&mut world);
        sys.run((), &mut world).unwrap();
        assert_eq!(world.resource::<DarkFloor>().stops, 0.0, "no readback yet: no lift");
    }

    /// rc174 root cause: speeds `apply_postfx` writes behind the curtain are kept for after it, but
    /// the transition distance comes back as the normal one, never the last snap frame's 400 x dt.
    #[test]
    fn transit_snap_restores_the_normal_transition_distance() {
        use super::*;
        use bevy::post_process::auto_exposure::AutoExposure;
        let mut world = World::new();
        let mut time = Time::<Real>::default();
        let t0 = std::time::Instant::now();
        time.update_with_instant(t0);
        world.insert_resource(time);
        world.init_resource::<crate::transit::TransitView>();
        world.resource_mut::<crate::transit::TransitView>().phase = crate::transit::Phase::Held;
        let cam = world.spawn((Camera3d::default(), AutoExposure::default())).id();
        let mut sys = IntoSystem::into_system(transit_exposure);
        sys.initialize(&mut world);
        let mut step = |world: &mut World, secs: f32| {
            world.resource_mut::<Time<Real>>().update_with_instant(t0 + std::time::Duration::from_secs_f32(secs));
            sys.run((), world).unwrap();
        };
        step(&mut world, 0.05);
        // apply_postfx on the destination's volumes (behind the curtain, snap distance still set).
        let (up, down, _) = catchup_speeds(12.0, 6.0, ae_catchup());
        {
            let mut a = world.get_mut::<AutoExposure>(cam).unwrap();
            assert_eq!(a.speed_brighten, SNAP_SPEED, "snapping behind the curtain");
            a.speed_brighten = up;
            a.speed_darken = down;
        }
        step(&mut world, 0.10);
        world.resource_mut::<crate::transit::TransitView>().phase = crate::transit::Phase::Idle;
        step(&mut world, 0.15);
        step(&mut world, 0.15 + SNAP_AFTER_REVEAL_S + 0.1);
        let a = world.get::<AutoExposure>(cam).unwrap();
        assert_eq!((a.speed_brighten, a.speed_darken), (up, down));
        assert_eq!(a.exponential_transition_distance, normal_transition_distance());
    }

    #[test]
    fn transit_freezes_then_snaps() {
        use super::{transit_ae, TransitAe, SNAP_AFTER_REVEAL_S};
        use crate::transit::Phase;
        assert_eq!(transit_ae(Phase::Covering, 0.0), TransitAe::Frozen);
        assert_eq!(transit_ae(Phase::Held, 0.0), TransitAe::Snap);
        assert_eq!(transit_ae(Phase::Revealing, 0.0), TransitAe::Snap);
        assert_eq!(transit_ae(Phase::Idle, 0.1), TransitAe::Snap);
        assert_eq!(transit_ae(Phase::Idle, SNAP_AFTER_REVEAL_S + 0.1), TransitAe::Normal);
        assert_eq!(transit_ae(Phase::Departing, 5.0), TransitAe::Normal);
    }

    use bevy::post_process::auto_exposure::openhl_histogram_mean;

    /// colourfix: a rebake must land in the LUT image the tonemapping pass already bound (same
    /// handle), never in a new handle that Bevy's cached bind group would not pick up.
    #[test]
    fn rebaked_lut_is_written_in_place() {
        use super::*;
        use crate::render::grade::{self, Grade};
        use crate::render::tonemap::Film;
        use bevy::tasks::{AsyncComputeTaskPool, TaskPool};
        AsyncComputeTaskPool::get_or_init(TaskPool::default);
        let film = Film { slope: 0.85, toe: 0.475, shoulder: 0.15, black_clip: 0.0, white_clip: 0.04 };
        let start = Grade::neutral(film);
        let mut target = start;
        target.white_temp = 4500.0;
        let mut world = World::new();
        world.insert_resource(Time::<Real>::default());
        world.init_resource::<Assets<Image>>();
        let handle = world.resource_mut::<Assets<Image>>().add(grade::bake(&start));
        world.insert_resource(LutBaker { current: Some((start, handle.clone())), last_start: -1.0, ..default() });
        world.insert_resource(PostFx { settings: BTreeMap::new(), grade: target, source: "test" });
        let mut sys = IntoSystem::into_system(bake_lut);
        sys.initialize(&mut world);
        for _ in 0..2000 {
            sys.run((), &mut world).unwrap();
            if world.resource::<LutBaker>().current.as_ref().is_some_and(|(g, _)| *g == target) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let baker = world.resource::<LutBaker>();
        let (g, h) = baker.current.as_ref().expect("a LUT");
        assert_eq!(*g, target, "the rebake finished");
        assert_eq!(h.id(), handle.id(), "same LUT handle (written in place)");
        assert!(baker.pending.is_none());
        let img = world.resource::<Assets<Image>>().get(&handle).unwrap();
        assert_eq!(img.data.as_deref(), Some(grade::bake_texels(&target).as_slice()));
    }

    /// RC32 Q3: clear 0, full overcast -0.6 EV, enclosed 0, `OPENHL_OVERCAST_EV=0` off.
    #[test]
    fn overcast_ev_bias_curve() {
        use super::{overcast_ev_bias_with, parse_overcast_ev, OVERCAST_EV_MAX_DEFAULT};
        // HL has no weather exposure term: the default is off; the RC32 curve at 0.6 below.
        assert_eq!(OVERCAST_EV_MAX_DEFAULT, 0.0);
        assert_eq!(overcast_ev_bias_with(OVERCAST_EV_MAX_DEFAULT, 1.0, 0.0), 0.0);
        let k = 0.6;
        assert_eq!(overcast_ev_bias_with(k, 0.0, 0.0), 0.0, "clear");
        assert!((overcast_ev_bias_with(k, 1.0, 0.0) + 0.6).abs() < 1e-6, "full overcast");
        assert!((overcast_ev_bias_with(k, 0.2, 0.0) + 0.6 * 0.2f32.powf(0.7)).abs() < 1e-6);
        assert_eq!(overcast_ev_bias_with(k, 1.0, 1.0), 0.0, "enclosed");
        assert!((overcast_ev_bias_with(k, 1.0, 0.5) + 0.3).abs() < 1e-6, "half-way through the enclosed blend");
        // Eases with the weather cross-fade: monotonic, no step.
        let mut last = 0.0;
        for i in 1..=100 {
            let b = overcast_ev_bias_with(k, i as f32 / 100.0, 0.0);
            assert!(b <= last && last - b < 0.05, "{i}: {b} after {last}");
            last = b;
        }
        // The env knob: 0 disables, unset / junk = default, negative = off, capped.
        assert_eq!(parse_overcast_ev(Some("0")), 0.0);
        assert_eq!(overcast_ev_bias_with(parse_overcast_ev(Some("0")), 1.0, 0.0), 0.0);
        assert_eq!(parse_overcast_ev(None), 0.0);
        assert_eq!(parse_overcast_ev(Some("x")), 0.0);
        assert_eq!(parse_overcast_ev(Some("0.6")), 0.6);
        assert_eq!(parse_overcast_ev(Some(" 1.0 ")), 1.0);
        assert_eq!(parse_overcast_ev(Some("-1")), 0.0);
        assert_eq!(parse_overcast_ev(Some("9")), 3.0);
        assert!((overcast_ev_bias_with(parse_overcast_ev(Some("1.0")), 1.0, 0.0) + 1.0).abs() < 1e-6);
    }

    #[test]
    fn pre_clamp_meter_reads_the_histogram() {
        // Bevy's default range: log2 lum -8..4 over bins 1..=63.
        let mut bins = [0u32; 64];
        bins[1] = 10; // log2 -8
        bins[63] = 10; // log2 +4
        let (mean, lo, hi) = openhl_histogram_mean(&bins, -8.0, 12.0).unwrap();
        assert!((mean - -2.0).abs() < 1e-4 && lo == 0.0 && (hi - 0.5).abs() < 1e-6);
        bins[0] = 20;
        let (mean, lo, _) = openhl_histogram_mean(&bins, -8.0, 12.0).unwrap();
        assert!((mean - -2.0).abs() < 1e-4 && (lo - 0.5).abs() < 1e-6);
        assert!(openhl_histogram_mean(&[0; 64], -8.0, 12.0).is_none());
    }
}
