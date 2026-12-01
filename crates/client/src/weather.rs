//! Weather (docs/FEATURE-GAPS.md "Weather (rain/storm)"): renders `shared::weather::WeatherState`
//! (replicated from `server::weather` at ~1 Hz, same posture as day/night's `TimeSync`) — rain and
//! snow particles, a cheap global "wet ground" tint, wind gust on the existing foliage sway
//! (`objects::wind::WindRegistry::rescale`), HL's distant lightning for storms ("Lightning" below), and HL's own
//! weather ambience loops (real bank/event names, census'd — see "Audio" below).
//!
//! **Coordination (lighting agent owns post-process/grading/fog, `render/postfx.rs` +
//! `daynight`).** This module never touches those files. The hand-off is exactly the
//! `WeatherState` resource this module keeps eased and up to date, plus one pre-existing, tiny,
//! public field it already reads from: `render::postfx::Weather.overcast` (already wired into
//! `OvercastPPV`/Mie scattering, previously only driven by the `OPENHL_OVERCAST` dev knob) — see
//! [`bridge_postfx`], which writes one `f32` and touches no blending/tonemap/grading logic at all.
//! Rain/storm fog density, sun/sky dimming under heavy cloud, and any exposure response belong to
//! the lighting pass reading `WeatherState` directly; `fog`/`overcast`/`storm` are exposed for it.
//!
//! **Wet surfaces.** HL's own weather model has no per-object wet material swap — the research
//! census (`docs/research/customization-voices-seasons.md` Part C.2) found a single global
//! "Weather Animation/Coverage/Edge/Surface" scalar group driving one decal-style wet/snowy
//! overlay, not per-material roughness. [`update_wet`] is a cheap stand-in for that same idea: a
//! large, camera-following, mostly-transparent dark disc at ground level that fades in with
//! `rain`/`storm` (darkens + a touch of specular sheen) rather than iterating every ground
//! material — faithful to HL's own "one global overlay" model, not a per-mesh shader.
//!
//! **Audio.** Wired through the same `assets/sfx/*.ron` + `Sfx`/`SfxEvent`/`LoopWant` pipeline
//! `sfx::ambience` uses (`assets/sfx/weather.ron`, loaded the same way). Census'd this pass
//! (`event_names_probe`/`sfx_probe` against the real install, build 20773316): the bank is
//! `ambience_weather_rain_akb` (`Phoenix/Content/WwiseAudio/windows/`, 3 events, 1 switch, 37
//! sounds) holding HL's own `/Game/WWise/Events/Ambience/Weather/Rain/{Amb_2D_Rain,
//! Amb_2D_Rain_Stop, Amb3D_Storm_ThunderClaps_Play}` — real rain loop + thunder clap, not a
//! guess. `weather.ron` carries bank+event per weather kind so a future, more granular census
//! (HL also has `Ambience/WorldFXs/Rain/Amb3D_Rain_<Surface>_Play` per-surface variants this pass
//! doesn't use) can override without a code change. The lightning bolt still plays even if the
//! bank somehow isn't available on a given install.

#![allow(clippy::too_many_arguments)]

use bevy::{light::NotShadowCaster, prelude::*};
use lightyear::prelude::*;
use shared::{
    ambient::hash01,
    weather::{LightningFlash, WeatherKind, WeatherState},
};

pub mod cloud_presets;
pub mod lighting;

use crate::camera::LocalPlayer;
use crate::net::NetClient;

// ---------------------------------------------------------------------------
// State: receive + ease
// ---------------------------------------------------------------------------

/// The latest value `WeatherSync` carried (or a dev preview), eased into [`Weather`] below.
#[derive(Resource, Clone, Copy, Default)]
struct WeatherTarget(WeatherState);

/// The display weather every other system in this module reads: [`WeatherTarget`] eased over
/// [`EASE_HALF_LIFE`] so the ~1 Hz server broadcast doesn't step the visuals.
#[derive(Resource, Clone, Copy, Default)]
pub struct Weather(pub WeatherState);

const EASE_HALF_LIFE: f32 = 3.0;

/// `OPENHL_WEATHER=<kind>` (offline/no-server preview, same posture as `OPENHL_SEASON_GRADE`):
/// forces a preset's targets with no server, so the viewer / a screenshot pass can show rain or a
/// storm without standing up a whole server.
fn dev_preview() -> Option<WeatherState> {
    static DEV: std::sync::OnceLock<Option<WeatherState>> = std::sync::OnceLock::new();
    *DEV.get_or_init(|| {
        let kind = WeatherKind::parse(&std::env::var("OPENHL_WEATHER").ok()?)?;
        let t = kind.targets();
        // `OPENHL_WEATHER=snow`: the winter server's snow (`max(rain, 0.6 × overcast)`).
        let snow = if kind == WeatherKind::Snow { t.rain.max(t.overcast * 0.6) } else { 0.0 };
        Some(WeatherState { kind, overcast: t.overcast, rain: t.rain, snow, fog: t.fog, storm: t.storm, wind: t.wind, transition_secs: 0.0 })
    })
}

/// The overcast `OPENHL_WEATHER` pins offline (day pass 2026-10-29): `render::postfx::Weather`
/// starts pinned at the preview kind's overcast, so `level --world` captures (which run no
/// `WeatherPlugin`) and a client with no server get the asked weather's sun, sky light, Mie, cloud
/// shadow and `OvercastPPV` instead of the season's expected 0.52. `OPENHL_OVERCAST` still wins.
/// `OPENHL_WEATHER_PIN=0`: the preview reaches only the `WeatherPlugin` path, as before.
pub fn pinned_preview_overcast() -> Option<f32> {
    if std::env::var("OPENHL_WEATHER_PIN").is_ok_and(|v| v.trim() == "0" || v.eq_ignore_ascii_case("off")) {
        return None;
    }
    dev_preview().map(|w| w.overcast)
}

fn receive(mut target: ResMut<WeatherTarget>, mut client: Query<&mut MessageReceiver<WeatherState>, With<NetClient>>) {
    if let Some(preview) = dev_preview() {
        target.0 = preview;
        return;
    }
    let Ok(mut rx) = client.single_mut() else { return };
    if let Some(mut w) = rx.receive().last() {
        // Server floats: finite and in range on arrival (docs/design/security.md).
        shared::untrusted::Sanitize::sanitize(&mut w);
        target.0 = w;
    }
}

fn ease(time: Res<Time<Real>>, target: Res<WeatherTarget>, mut weather: ResMut<Weather>) {
    let k = 1.0 - 0.5f32.powf(time.delta_secs() / EASE_HALF_LIFE);
    let (w, t) = (&mut weather.0, target.0);
    w.kind = t.kind;
    w.overcast += (t.overcast - w.overcast) * k;
    w.rain += (t.rain - w.rain) * k;
    w.snow += (t.snow - w.snow) * k;
    w.fog += (t.fog - w.fog) * k;
    w.storm += (t.storm - w.storm) * k;
    w.wind += (t.wind - w.wind) * k;
}

/// Is the active camera inside an interior region right now? Read-only reuse of the exact check
/// `render::postfx`'s own indoor/outdoor blend domain makes (`WorldStream` region bounds) — kept
/// local to this module rather than importing from postfx, so weather never depends on (or risks
/// colliding with) the lighting pass's own files. RC45b: the weather also needs the camera enclosed
/// (`rainocc::weather_sheltered`, `OPENHL_SHELTER_RING`): an arcade onto a courtyard is outdoors.
pub(crate) fn camera_indoors(stream: Option<&crate::world::stream::WorldStream>, cam: Option<Vec3>, shelter: Option<&crate::render::rainocc::CameraShelter>) -> bool {
    crate::render::rainocc::weather_sheltered(stream, cam, shelter)
}

fn active_camera(cams: &Query<(&GlobalTransform, &Camera), With<Camera3d>>) -> Option<Vec3> {
    cams.iter().find(|(_, c)| c.is_active).map(|(t, _)| t.translation())
}

// ---------------------------------------------------------------------------
// Wind gust bridge (objects::wind)
// ---------------------------------------------------------------------------

fn bridge_wind(weather: Res<Weather>, reg: Option<Res<crate::objects::wind::WindRegistry>>, mut mats: ResMut<Assets<crate::objects::wind::WindMaterial>>, mut last: Local<f32>) {
    let Some(reg) = reg else { return };
    // Rescaling touches every live wind material; only do it when the gust actually moved.
    if (weather.0.wind - *last).abs() < 0.03 {
        return;
    }
    *last = weather.0.wind;
    reg.rescale(&mut mats, weather.0.wind);
}

// ---------------------------------------------------------------------------
// Post-process hand-off (one field write — see module doc "Coordination")
// ---------------------------------------------------------------------------

fn bridge_postfx(time: Res<Time<Real>>, weather: Res<Weather>, fx: Option<ResMut<crate::render::postfx::Weather>>, mut defs: Local<(f32, f32, f32)>, mut surface: Local<f32>) {
    let Some(mut fx) = fx else { return };
    if (fx.overcast - weather.0.overcast).abs() > 1e-4 {
        fx.overcast = weather.0.overcast;
    }
    let w = &weather.0;
    // The fog definitions follow the kind, eased like the scalars (the kind switches at once).
    let k = 1.0 - 0.5f32.powf(time.delta_secs() / EASE_HALF_LIFE);
    // RC33: HL's `MP_Weather_Surface.SurfaceFogIntensity` for the ground-fog cards (render::groundfog).
    let sf = if surface_fog_enabled() { surface_fog_intensity(w.kind) } else { 0.0 };
    *surface += (sf - *surface) * k;
    if (*surface - sf).abs() < 1e-3 {
        *surface = sf;
    }
    if (fx.surface_fog - *surface).abs() > 1e-3 || (fx.surface_fog != *surface && *surface == sf) {
        fx.surface_fog = *surface;
    }
    let (tm, tw) = ((w.kind == WeatherKind::Misty) as u8 as f32, (w.kind == WeatherKind::OvercastWindy) as u8 as f32);
    let td = uses_base_fog(w.kind) as u8 as f32;
    defs.0 += (tm - defs.0) * k;
    defs.1 += (tw - defs.1) * k;
    defs.2 += (td - defs.2) * k;
    let (density, falloff) = fog_definition_ratios(w.storm, w.fog, defs.0, defs.1, if base_fog_falloff_enabled() { defs.2 } else { 0.0 }, fog_defs_enabled());
    if (fx.fog_ratio - density).abs() > 1e-3 {
        fx.fog_ratio = density;
    }
    if (fx.fog_falloff_ratio - falloff).abs() > 1e-3 {
        fx.fog_falloff_ratio = falloff;
    }
}

/// HL's `SceneAction_WeatherSequenceSurfaceFog` curve of `WEA_Misty_01_SR` (and the identical
/// `WEA_Winter_Misty_01_SR`): `[sequence time, SurfaceFogIntensity]` (cubic keys, read linearly).
pub const MISTY_SURFACE_FOG: [[f32; 2]; 13] = [
    [0.0, 0.0],
    [22.412073, 0.8377358],
    [33.848907, 0.648497],
    [49.8435, 1.0460622],
    [63.254425, 0.7146337],
    [79.1037, 0.89455205],
    [92.51462, 0.70989907],
    [112.631, 1.0318582],
    [123.60356, 0.6909603],
    [133.96655, 0.7951235],
    [143.11035, 0.66728675],
    [156.52127, 0.8282664],
    [180.0, 0.0],
];

/// Time mean of a surface-fog curve between its first and last non-zero keys (the plateau; the
/// sequence's own ramps in and out are our cross-fade's job).
pub fn plateau_mean(keys: &[[f32; 2]]) -> f32 {
    let p: Vec<[f32; 2]> = keys.iter().copied().filter(|k| k[1] > 0.0).collect();
    match p.as_slice() {
        [] => 0.0,
        [k] => k[1],
        _ => {
            let area: f32 = p.windows(2).map(|w| (w[1][0] - w[0][0]) * (w[0][1] + w[1][1]) * 0.5).sum();
            area / (p[p.len() - 1][0] - p[0][0]).max(1e-6)
        }
    }
}

/// HL's `MP_Weather_Surface.SurfaceFogIntensity` (the ground-fog cards' weather gate, `MM_VolFog_3D`
/// `Max_0`) per weather kind, from each sequence's `SceneAction_WeatherSequenceSurfaceFog`:
/// Misty ≈ 0.81 (the plateau mean of [`MISTY_SURFACE_FOG`], which wanders 0.65–1.05 over HL's 180 s
/// sequence), LightRain 0.1 (`WEA_LightRain_01_SR`: 0 → 0.1 over 10 s), Storm 0.2
/// (`WEA_Stormy_01_SR` / `StormyLarge`: 0 → 0.2 over 2 s); Clear, Overcast, Overcast_Windy,
/// Overcast_Heavy 0 (a single 0 key), the story storm none. [I] the plateau mean stands in for
/// HL's curve time (our weather kinds carry no sequence clock).
pub fn surface_fog_intensity(kind: WeatherKind) -> f32 {
    match kind {
        WeatherKind::Misty => plateau_mean(&MISTY_SURFACE_FOG),
        WeatherKind::LightRain => 0.1,
        WeatherKind::Storm => 0.2,
        // `WEA_Snow_01_SR`: 0 -> 0.5 over 3 s, held.
        WeatherKind::Snow => 0.5,
        WeatherKind::Clear | WeatherKind::Overcast | WeatherKind::OvercastWindy | WeatherKind::OvercastHeavy | WeatherKind::StoryStorm => 0.0,
    }
}

/// `OPENHL_GROUNDFOG_WEATHER=0`: no weather term in the ground-fog gate (RC32).
pub fn surface_fog_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_GROUNDFOG_WEATHER").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off")))
}

/// `OPENHL_WEATHER_FOG_DEFS=0`: the pre-RC31 fog (storm density only, Misty +10 % by its `fog`
/// scalar, no falloff change).
pub fn fog_defs_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_WEATHER_FOG_DEFS").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off")))
}

/// `OPENHL_WEATHER_BASE_FALLOFF=0`: Overcast_01 / LightRain / Stormy keep the rig's height-fog
/// falloff 0.1 (rc88) instead of `BaseFog`'s 0.07.
pub fn base_fog_falloff_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_WEATHER_BASE_FALLOFF").is_ok_and(|v| v.trim() == "0" || v.eq_ignore_ascii_case("off")))
}

/// The kinds whose sequence plays `SceneAction_WeatherSequenceFogLegacy` with the `Default`
/// definition, which sets nothing over `BaseFog` (overcast-2 section 2.3): `WEA_Overcast_01_SR`,
/// `WEA_LightRain_01_SR`, `WEA_Stormy_01_SR`. Misty has its own falloff, Overcast_Windy's and
/// Overcast_Heavy's `FogOverrideParams` bypass the table (Heavy sets the rig's 0.1), the story
/// storm plays `Rainy`; Clear and Snow are not ported.
pub fn uses_base_fog(kind: WeatherKind) -> bool {
    matches!(kind, WeatherKind::Overcast | WeatherKind::LightRain | WeatherKind::Storm)
}

/// The level's height fog (`Overland` rig): `FogDensity` 0.02, `FogHeightFalloff` 0.1.
const LEVEL_FOG_DENSITY: f32 = 0.02;
const LEVEL_FOG_FALLOFF: f32 = 0.1;
/// HL `D_Fog_WeatherDefinitions` (`FogParamsFixed`, overcast-2 research §2.3): `Rainy` (the storm
/// sequences) `FogDensity` 0.03; `Misty` (`WEA_Misty_01_SR`) `FogDensity` 0.022, `FogHeightFalloff`
/// 0.025; `Overcast_Windy_01`'s `FogOverrideParams` `FogDensity` 0.01. `Default` (Overcast_01,
/// LightRain) and `Overcast_Heavy_01` (falloff 0.1 = the rig's) change neither.
pub const RAINY_FOG_DENSITY: f32 = 0.03;
pub const MISTY_FOG_DENSITY: f32 = 0.022;
pub const MISTY_FOG_FALLOFF: f32 = 0.025;
pub const WINDY_FOG_DENSITY: f32 = 0.01;
/// HL `D_Fog_WeatherDefinitions` `BaseFog` `FogHeightFalloff` (under every `FogLegacy` definition;
/// `Default` adds nothing, so the Overcast_01 / LightRain / Stormy mist thins 30 % slower with height).
pub const BASE_FOG_FALLOFF: f32 = 0.07;

/// Height-fog (density, falloff) ratios against the level's for the eased weather: `storm`, the
/// Misty `fog` scalar (legacy path only), and the Misty / Overcast_Windy / `Default`-definition
/// ([`uses_base_fog`]) weights.
pub fn fog_definition_ratios(storm: f32, fog: f32, misty_w: f32, windy_w: f32, base_w: f32, hl: bool) -> (f32, f32) {
    let storm = 1.0 + (RAINY_FOG_DENSITY / LEVEL_FOG_DENSITY - 1.0) * storm.clamp(0.0, 1.0);
    if !hl {
        return (storm + (MISTY_FOG_DENSITY / LEVEL_FOG_DENSITY - 1.0) * fog.clamp(0.0, 1.0), 1.0);
    }
    let (m, w) = (misty_w.clamp(0.0, 1.0), windy_w.clamp(0.0, 1.0));
    let lerp = |to: f32, t: f32| 1.0 + (to - 1.0) * t;
    let density = storm * lerp(MISTY_FOG_DENSITY / LEVEL_FOG_DENSITY, m) * lerp(WINDY_FOG_DENSITY / LEVEL_FOG_DENSITY, w);
    let b = base_w.clamp(0.0, 1.0);
    (density, lerp(MISTY_FOG_FALLOFF / LEVEL_FOG_FALLOFF, m) * lerp(BASE_FOG_FALLOFF / LEVEL_FOG_FALLOFF, b))
}

// ---------------------------------------------------------------------------
// Precipitation: a pooled, camera-relative "rain box" (docs/design/water.md-style cheap stand-in
// — no per-droplet realism, just a convincing falling-streak volume around the player).
// ---------------------------------------------------------------------------

/// Particles active at full (rain or snow) intensity.
const MAX_DROPS: usize = 420;
/// Half-size of the falling volume around the camera (m).
const BOX_RADIUS: f32 = 14.0;
const BOX_HEIGHT: f32 = 16.0;
const RAIN_FALL_SPEED: f32 = 11.0;
const SNOW_FALL_SPEED: f32 = 1.4;

#[derive(Component)]
struct Drop {
    fall: f32,
    drift: Vec2,
}

#[derive(Resource, Default)]
struct DropPool {
    rain_mesh: Option<Handle<Mesh>>,
    rain_mat: Option<Handle<StandardMaterial>>,
    snow_mesh: Option<Handle<Mesh>>,
    snow_mat: Option<Handle<StandardMaterial>>,
    drops: Vec<Entity>,
    is_snow: bool,
}

fn setup_drops(mut commands: Commands, mut pool: ResMut<DropPool>, mut meshes: ResMut<Assets<Mesh>>, mut mats: ResMut<Assets<StandardMaterial>>) {
    if !pool.drops.is_empty() {
        return;
    }
    let rain_mesh = meshes.add(Cuboid::new(0.012, 0.35, 0.012).mesh().build());
    let rain_mat = mats.add(StandardMaterial { base_color: Color::srgba(0.75, 0.82, 0.9, 0.5), alpha_mode: AlphaMode::Blend, unlit: true, cull_mode: None, ..default() });
    let snow_mesh = meshes.add(Plane3d::new(Vec3::Y, Vec2::splat(0.03)).mesh().build());
    let snow_mat = mats.add(StandardMaterial { base_color: Color::srgba(0.96, 0.97, 1.0, 0.9), alpha_mode: AlphaMode::Blend, unlit: true, cull_mode: None, ..default() });
    for i in 0..MAX_DROPS {
        let e = commands
            .spawn((
                Name::new("weather drop"),
                Mesh3d(rain_mesh.clone()),
                MeshMaterial3d(rain_mat.clone()),
                Transform::from_translation(spawn_offset(i, false)),
                Visibility::Hidden,
                NotShadowCaster,
                Drop { fall: RAIN_FALL_SPEED, drift: Vec2::ZERO },
            ))
            .id();
        pool.drops.push(e);
    }
    pool.rain_mesh = Some(rain_mesh);
    pool.rain_mat = Some(rain_mat);
    pool.snow_mesh = Some(snow_mesh);
    pool.snow_mat = Some(snow_mat);
}

/// A stable-but-varied starting offset for drop `i` within the box (FNV hash, deterministic).
fn spawn_offset(i: usize, snow: bool) -> Vec3 {
    let seed = if snow { "snowdrop" } else { "raindrop" };
    let x = (hash01(&format!("{seed}x{i}")) * 2.0 - 1.0) * BOX_RADIUS;
    let z = (hash01(&format!("{seed}z{i}")) * 2.0 - 1.0) * BOX_RADIUS;
    let y = hash01(&format!("{seed}y{i}")) * BOX_HEIGHT;
    Vec3::new(x, y, z)
}

/// HL's own weather Niagara (authenticity pass): the camera-attached rain (raindrops + rain
/// sheets) and the weather-coverage snow, loaded with the spell library
/// (`spellvfx::EXTRA_SYSTEMS`, registered by `worldfx`). While one is playing, the stand-in
/// drop pool below stays hidden.
pub const HL_RAIN: &str = "/Weather/Rain/VFX_NS_Rain_AttachToCamera";
/// The camera rain HL's own rain sequences play (`SceneAction_WeatherSequenceCameraNiagara`):
/// `WEA_LightRain_01_SR` and `WEA_Stormy_01_SR` both use `VFX_NS_Rain_Master`, its density driven
/// by `NPC.NP_Weather_Surface.StormIntensity` (the sequence's `StormIntensity` curve). Only HL's
/// `WEA_Rainy_SR` (not in our rotation) uses `VFX_NS_Rain_AttachToCamera`.
pub const HL_RAIN_MASTER: &str = "/Weather/Rain/VFX_NS_Rain_Master";

/// HL's `SceneAction_WeatherSequenceStormIntensity` curves ([time, value] keys over the sequence's
/// 180 units), read from the cooked sequences (build 20773316).
const STORM_INTENSITY_LIGHT_RAIN: &[[f32; 2]] = &[
    [0.0, 0.0], [4.2, 0.27], [6.9, 0.34], [10.8, 0.32], [14.0, 0.31], [18.6, 0.32], [23.3, 0.37], [27.6, 0.28], [33.2, 0.28], [36.3, 0.31],
    [38.9, 0.38], [41.7, 0.31], [48.8, 0.27], [54.4, 0.28], [60.2, 0.27], [62.6, 0.31], [65.0, 0.28], [69.0, 0.27], [73.8, 0.27], [76.9, 0.31],
    [78.4, 0.46], [81.8, 0.35], [85.0, 0.41], [89.2, 0.31], [93.1, 0.28], [97.0, 0.27], [100.3, 0.29], [106.2, 0.29], [110.4, 0.27], [114.5, 0.27],
    [117.8, 0.27], [120.4, 0.28], [125.7, 0.28], [130.3, 0.27], [134.1, 0.36], [141.9, 0.29], [147.6, 0.28], [152.1, 0.29], [158.5, 0.27], [161.5, 0.29],
    [167.1, 0.28], [170.8, 0.0], [180.0, 0.0],
];
const STORM_INTENSITY_STORMY: &[[f32; 2]] = &[
    [0.0, 0.0], [6.2, 0.38], [13.2, 0.43], [16.7, 0.65], [22.0, 0.64], [26.2, 0.77], [28.3, 0.85], [34.0, 0.85], [41.4, 0.63], [44.2, 0.68],
    [51.1, 0.43], [53.2, 0.52], [62.4, 0.32], [69.1, 0.32], [72.5, 0.37], [75.9, 0.79], [77.5, 0.95], [85.6, 0.97], [91.3, 0.77], [95.8, 0.58],
    [101.4, 0.62], [106.9, 0.48], [109.3, 0.53], [116.2, 0.5], [122.9, 0.39], [126.8, 0.71], [134.5, 0.71], [137.6, 0.6], [142.6, 0.71], [147.4, 0.73],
    [148.3, 0.72], [152.8, 0.58], [156.2, 0.69], [161.7, 0.58], [165.9, 0.45], [171.4, 0.25], [180.0, 0.0],
];

/// `WEA_FIG_07_Storm_SR`'s StormIntensity curve: a 0 → 1 ramp, then held at 1 (its time axis is
/// normalised: keys at 0, 0.005, 0.02, 0.22, 0.8). The ramp is our eased `rain`, so the looped
/// body is the plateau.
const STORM_INTENSITY_FIG_07: &[[f32; 2]] = &[[0.0, 1.0], [180.0, 1.0]];

fn curve_at(keys: &[[f32; 2]], t: f32) -> f32 {
    let Some(first) = keys.first() else { return 0.0 };
    if t <= first[0] {
        return first[1];
    }
    for w in keys.windows(2) {
        if t <= w[1][0] {
            let f = (t - w[0][0]) / (w[1][0] - w[0][0]).max(1e-4);
            return w[0][1] + (w[1][1] - w[0][1]) * f;
        }
    }
    keys[keys.len() - 1][1]
}

/// HL's storm intensity for the current weather: the sequence's curve, looped over its body (the
/// sequences' 0 → plateau ramp and fade-out are our eased `rain` instead) [I: one sequence unit =
/// one second], scaled by how far the eased rain has come.
pub fn storm_intensity(w: &WeatherState, t: f32) -> f32 {
    let (keys, full) = match w.kind {
        WeatherKind::Storm => (STORM_INTENSITY_STORMY, 1.0),
        WeatherKind::StoryStorm => (STORM_INTENSITY_FIG_07, 1.0),
        WeatherKind::LightRain => (STORM_INTENSITY_LIGHT_RAIN, 0.35),
        // Easing out of a rain kind: the light curve, faded by the remaining rain.
        _ => (STORM_INTENSITY_LIGHT_RAIN, 0.35),
    };
    let body = 6.9 + (t % 160.0);
    (curve_at(keys, body) * (w.rain / full).clamp(0.0, 1.0)).max(0.0)
}
/// The snowfall HL's snow sequences play (`WEA_Snow_01_SR` and `WEA_SnowLight_01_SR`
/// `SceneAction_WeatherSequenceCameraNiagara`): its spawn rate is
/// `NPC.NP_Weather_Surface.StormIntensity` through a curve (CPU probe: 0 particles at 0, ~4.2k at
/// 0.1, ~42k at 1.0 after 3 s).
pub const HL_SNOW: &str = "/Game/VFX/Niagara/Weather/VFX_NS_Weather_Snow";
/// RC31-RC44's snow (`OPENHL_SNOW_FX=coverage`): the weather-coverage system, which no snow
/// sequence plays (its spawn rate is the same StormIntensity curve).
pub const HL_SNOW_COVERAGE: &str = "/Weather/Snow/VFX_NS_Snow_WeatherCoverage";

/// `OPENHL_SNOW_FX=coverage`: RC44's snow (the coverage system, snow only while `snow > rain`, rain's
/// storm intensity). Default (RC45): HL's own snowfall, [`is_snowing`] and [`snow_storm_intensity`].
fn rc44_snow() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_SNOW_FX").is_ok_and(|v| v.trim().eq_ignore_ascii_case("coverage")))
}

/// The snow system the weather plays.
pub fn snow_system() -> &'static str {
    if rc44_snow() { HL_SNOW_COVERAGE } else { HL_SNOW }
}

/// Whether the falling precipitation is snow. The server sets `snow = max(rain, 0.6 × overcast)`
/// in winter ("the server turns its precipitation into snow"), so winter's `Snow` kind arrives with
/// rain = snow = 1: RC44's `snow > rain` tie played HL's rain there, and its snow never fell.
pub fn is_snowing(w: &WeatherState) -> bool {
    is_snowing_with(w, rc44_snow())
}

pub fn is_snowing_with(w: &WeatherState, rc44: bool) -> bool {
    if rc44 { w.snow > w.rain } else { w.snow > 0.05 && w.snow >= w.rain }
}

/// `OPENHL_SNOW_SUPPRESS_RAIN=0`: rain effects keep running while it snows (RC44/RC45: the winter
/// server sends rain = snow = 1, so the wet-ground overlay, the rain-wetness coverage, the
/// `Amb_2D_Rain` loop, wet footsteps and rain-gated emitters all ran under HL's snowfall).
fn snow_suppresses_rain() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_SNOW_SUPPRESS_RAIN").is_ok_and(|v| v.trim() == "0" || v.trim().eq_ignore_ascii_case("off")))
}

/// The precipitation that falls as RAIN: 0 while it snows, else `rain`. HL plays a snow sequence
/// (`WEA_Snow_01_SR` / `WEA_SnowLight_01_SR`) in place of the rain one, and those carry no rain
/// track: no rain sheets, no `Amb_2D_Rain`, no wet-surface coverage. Rain-driven effects read this,
/// not `WeatherState::rain` (which the winter server sets equal to `snow`).
pub fn liquid_rain(w: &WeatherState) -> f32 {
    liquid_rain_with(w, snow_suppresses_rain(), rc44_snow())
}

pub fn liquid_rain_with(w: &WeatherState, suppress: bool, rc44: bool) -> f32 {
    // Any snow at or above the rain counts (not only past `is_snowing`'s 0.05 threshold): the winter
    // server eases rain and snow up together, so the first seconds would otherwise wet the ground.
    let snowing = if rc44 { is_snowing_with(w, rc44) } else { w.snow > 0.0 && w.snow >= w.rain };
    if suppress && snowing { 0.0 } else { w.rain }
}

/// Whether rain-driven effects are suppressed by snow right now (see [`liquid_rain`]).
pub fn snow_suppressing_rain(w: &WeatherState) -> bool {
    snow_suppresses_rain() && w.rain > 0.0 && liquid_rain(w) == 0.0
}

/// HL's StormIntensity while it snows: the sequences' plateau (`WEA_Snow_01_SR` 1.0,
/// `WEA_SnowLight_01_SR` 0.1, read from the install; our winter LightRain is HL's light snow), 0 for
/// kinds whose HL winter sequence has no snowfall, scaled by how far the eased snow has come.
/// RC44 fed the rain's light curve × rain, so a winter overcast's snow ran at 0 (no particles).
pub fn snow_storm_intensity(w: &WeatherState) -> f32 {
    let plateau = match w.kind {
        WeatherKind::Snow => 1.0,
        WeatherKind::LightRain => 0.1,
        _ => 0.0,
    };
    let t = w.kind.targets();
    let full = t.rain.max(t.overcast * 0.6).max(1e-3);
    plateau * (w.snow / full).clamp(0.0, 1.0)
}

/// The HL weather effect playing (follows the active camera), and which kind (true = snow).
#[derive(Resource, Default)]
struct HlWeatherFx {
    effects: Vec<Entity>,
    snow: bool,
    /// Next `weather fx:` diagnostic line (real seconds).
    log_at: f32,
}

fn hl_weather_fx(
    mut commands: Commands,
    time: Res<Time<Real>>,
    weather: Res<Weather>,
    lib: Option<Res<crate::spellvfx::Library>>,
    cams: Query<(Entity, &GlobalTransform, &Camera), With<Camera3d>>,
    stream: Option<Res<crate::world::stream::WorldStream>>,
    shelter: Option<Res<crate::render::rainocc::CameraShelter>>,
    live: Query<(), With<crate::spellvfx::Effect>>,
    mut fx: ResMut<HlWeatherFx>,
) {
    // HL's rain density: `NP_Weather_Surface.StormIntensity`, read by the rain systems.
    let storm = if is_snowing(&weather.0) && !rc44_snow() { snow_storm_intensity(&weather.0) } else { storm_intensity(&weather.0, time.elapsed_secs()) };
    hlassets::niagara::sim::set_npc("NPC.NP_Weather_Surface.StormIntensity", &[storm]);
    let ready = lib.as_ref().is_some_and(|l| l.ready());
    let cam = cams.iter().find(|(_, _, c)| c.is_active);
    let indoors = camera_indoors(stream.as_deref(), cam.map(|(_, t, _)| t.translation()), shelter.as_deref());
    let wet = weather.0.rain.max(weather.0.snow);
    // Diagnostic every 10 s while anything falls: which gate holds HL's rain back.
    let now = time.elapsed_secs();
    if wet > 0.01 && now >= fx.log_at {
        fx.log_at = now + 10.0;
        info!("weather fx: {:?} rain {:.2} snow {:.2} StormIntensity {storm:.2}, library ready {ready}, camera indoors {indoors}, {} HL effect(s)", weather.0.kind, weather.0.rain, weather.0.snow, fx.effects.len());
    }
    let Some(lib) = lib.filter(|l| l.ready()) else { return };
    let snow = is_snowing(&weather.0);
    let on = !indoors && wet > 0.05;
    fx.effects.retain(|e| live.contains(*e));
    if !fx.effects.is_empty() && (!on || snow != fx.snow) {
        for e in fx.effects.drain(..) {
            commands.entity(e).try_insert(crate::spellvfx::StopEffect);
        }
    }
    if on
        && fx.effects.is_empty()
        && let Some((ce, ct, _)) = cam
    {
        let path = if snow { snow_system() } else { HL_RAIN_MASTER };
        fx.effects = crate::spellvfx::play_system_with(&mut commands, &lib, path, ct.translation(), Vec3::Y, Some(ce), 1.0, &[("User.Outdoors", &[1.0])], &[]).effects;
        // HL's rain dies under covering geometry: skip particles under roofs (render::rainocc).
        for e in &fx.effects {
            commands.entity(*e).try_insert(crate::render::rainocc::RainOccluded);
        }
        fx.snow = snow;
    }
}

fn update_drops(
    time: Res<Time<Real>>,
    hl_fx: Res<HlWeatherFx>,
    weather: Res<Weather>,
    local: Query<&GlobalTransform, With<LocalPlayer>>,
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
    stream: Option<Res<crate::world::stream::WorldStream>>,
    shelter: Option<Res<crate::render::rainocc::CameraShelter>>,
    mut pool: ResMut<DropPool>,
    mut q: Query<(&mut Transform, &mut Visibility, &mut Drop, &mut MeshMaterial3d<StandardMaterial>, &mut Mesh3d)>,
    occ: Option<Res<crate::render::rainocc::RainOcclusion>>,
) {
    let center = local.single().map(|t| t.translation()).unwrap_or_else(|_| active_camera(&cams).unwrap_or(Vec3::ZERO));
    let indoors = camera_indoors(stream.as_deref(), active_camera(&cams), shelter.as_deref());
    let snow_now = is_snowing(&weather.0);
    // HL's own rain / snow is playing: the stand-in drops stay hidden.
    let intensity = if indoors || !hl_fx.effects.is_empty() { 0.0 } else { weather.0.rain.max(weather.0.snow) };
    let active = ((intensity.clamp(0.0, 1.0)) * MAX_DROPS as f32) as usize;
    if snow_now != pool.is_snow {
        pool.is_snow = snow_now;
    }
    let dt = time.delta_secs();
    let (mesh, mat) = if snow_now { (pool.snow_mesh.clone(), pool.snow_mat.clone()) } else { (pool.rain_mesh.clone(), pool.rain_mat.clone()) };
    let (Some(mesh), Some(mat)) = (mesh, mat) else { return };
    for (i, e) in pool.drops.iter().enumerate() {
        let Ok((mut tf, mut vis, mut drop, mut cur_mat, mut cur_mesh)) = q.get_mut(*e) else { continue };
        // `set_if_neq` (render lead v12, render-67 churn census): writing the same Visibility every
        // frame still marked 420 pooled drops changed, re-running visibility propagation for them.
        if i >= active {
            vis.set_if_neq(Visibility::Hidden);
            continue;
        }
        vis.set_if_neq(Visibility::Visible);
        if cur_mat.0 != mat {
            cur_mat.0 = mat.clone();
        }
        if cur_mesh.0 != mesh {
            cur_mesh.0 = mesh.clone();
        }
        if snow_now {
            drop.fall = SNOW_FALL_SPEED;
            if drop.drift == Vec2::ZERO {
                drop.drift = Vec2::new(hash01(&format!("snowdx{i}")) - 0.5, hash01(&format!("snowdz{i}")) - 0.5) * 0.4;
            }
        } else {
            drop.fall = RAIN_FALL_SPEED;
            drop.drift = Vec2::new(0.6, 0.15) * (0.3 + weather.0.wind.min(2.5) * 0.25);
        }
        let mut local_pos = tf.translation - center;
        local_pos.y -= drop.fall * dt;
        local_pos.x += drop.drift.x * dt;
        local_pos.z += drop.drift.y * dt;
        if local_pos.y < -1.0 || local_pos.x.abs() > BOX_RADIUS || local_pos.z.abs() > BOX_RADIUS {
            local_pos = spawn_offset(i, snow_now);
        }
        tf.translation = center + local_pos;
        // Rain never falls through roofs (render::rainocc): a drop under cover respawns, and stays
        // hidden while its new spot is covered too.
        if let Some(o) = occ.as_deref()
            && o.sheltered(tf.translation)
        {
            let respawn = center + spawn_offset(i, snow_now);
            tf.translation = respawn;
            if o.sheltered(respawn) {
                vis.set_if_neq(Visibility::Hidden);
                continue;
            }
        }
        if !snow_now {
            // Rain streaks lean slightly with the drift (a cheap "falling fast" look).
            tf.rotation = Quat::from_rotation_z(-drop.drift.x * 0.05).mul_quat(Quat::from_rotation_x(drop.drift.y * 0.05));
        } else {
            tf.rotation = Quat::IDENTITY;
        }
    }
}

// ---------------------------------------------------------------------------
// Wet ground overlay (module doc "Wet surfaces")
// ---------------------------------------------------------------------------

#[derive(Component)]
struct WetOverlay;

fn setup_wet(mut commands: Commands, mut meshes: ResMut<Assets<Mesh>>, mut mats: ResMut<Assets<StandardMaterial>>) {
    let mesh = meshes.add(Plane3d::new(Vec3::Y, Vec2::splat(22.0)).mesh().build());
    let mat = mats.add(StandardMaterial { base_color: Color::srgba(0.02, 0.02, 0.03, 0.0), perceptual_roughness: 0.15, reflectance: 0.5, alpha_mode: AlphaMode::Blend, unlit: false, ..default() });
    commands.spawn((Name::new("weather wet overlay"), Mesh3d(mesh), MeshMaterial3d(mat), Transform::default(), Visibility::Hidden, NotShadowCaster, WetOverlay));
}

fn update_wet(
    weather: Res<Weather>,
    local: Query<&GlobalTransform, With<LocalPlayer>>,
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
    stream: Option<Res<crate::world::stream::WorldStream>>,
    shelter: Option<Res<crate::render::rainocc::CameraShelter>>,
    mut q: Query<(&mut Transform, &mut Visibility, &MeshMaterial3d<StandardMaterial>), With<WetOverlay>>,
    mut mats: ResMut<Assets<StandardMaterial>>,
    occ: Option<Res<crate::render::rainocc::RainOcclusion>>,
) {
    let Ok((mut tf, mut vis, mat)) = q.single_mut() else { return };
    let indoors = camera_indoors(stream.as_deref(), active_camera(&cams), shelter.as_deref());
    // Snow is not wet ground (HL's snow sequences have no wet coverage): `liquid_rain`.
    let wetness = if indoors || snow_suppressing_rain(&weather.0) { 0.0 } else { weather.0.rain.max(weather.0.storm) };
    if wetness < 0.02 {
        vis.set_if_neq(Visibility::Hidden);
        return;
    }
    vis.set_if_neq(Visibility::Visible);
    let center = local.single().map(|t| t.translation()).unwrap_or_default();
    // Dry under arcades and roofs (render::rainocc).
    let wetness = wetness * (1.0 - occ.as_deref().map_or(0.0, |o| o.cover_fraction(center, 3.0)));
    tf.translation = Vec3::new(center.x, center.y - 0.95, center.z);
    // Only touch the material when the values move (a `get_mut` marks it Modified, which
    // re-prepares it in StandardMaterial's shared bindless slab).
    let (alpha, reflectance) = (wetness.clamp(0.0, 1.0) * 0.4, 0.3 + wetness * 0.4);
    if mats.get(&mat.0).is_some_and(|m| (m.base_color.alpha() - alpha).abs() > 1e-3 || (m.reflectance - reflectance).abs() > 1e-3)
        && let Some(mut m) = mats.get_mut(&mat.0)
    {
        m.base_color.set_alpha(alpha);
        m.reflectance = reflectance;
    }
}

// ---------------------------------------------------------------------------
// Lightning
// ---------------------------------------------------------------------------

// HL's lightning is `/Weather/Lightning/VFX_BP_Weather_DistantLightning` (the only weather asset
// that strikes; spawned by `WEA_FIG_07_Storm_SR`; the open-world `WEA_Stormy_01_SR` /
// `WEA_StormyLarge_01_SR` have no lightning track). It never whitens the screen and never adds a
// world light: its Niagara system's light renderer (`NiagaraLightRendererProperties_1`,
// RadiusScale 50000) is `bIsEnabled = false` and cooked out. What it draws is the bolt
// (`SM_Lightning01/02`, `VFX_MI_LightningMesh`) and the sheet-lightning sprite
// (`VFX_MM_Unlit_Sheet_Lightning`) at a distant strike point, plus the thunder clap there.
//
// `LightningLoop` (kit graph, `scratch\atmos\v4\bp_lightning.graph.txt`), UE units → metres:
// - `DistanceRange` = RandomFloatInRange(50000, 150000) cm;
// - point = camera + RandomUnitVectorInConeInDegrees(camera forward, 40°) × DistanceRange, its
//   height replaced by the camera's (the non-debug `Select` option);
// - LineTraceSingle(Visibility) from point + 200000 cm Z down to point; the hit (else the point)
//   is `LOC_Strike`;
// - N_Lightning.SetWorldLocation(LOC_Strike) + Activate(reset);
// - an Ak component at LOC_Strike: RTPC `Storm_Thunderclap` = MapRangeClamped(DistanceRange,
//   50000..100000 → 0..100), then `Amb3D_Storm_ThunderClaps_Play`, same tick as the bolt;
// - Delay(RandomFloatInRange(6, 12)) → loop. Our cadence is the server's `LightningFlash`
//   (`server::weather::lightning`), so every player gets the strike at the same moment.

/// HL's distant-lightning Niagara (bolt mesh + sheet sprite), loaded with the spell library.
pub const HL_LIGHTNING: &str = "/Weather/Lightning/VFX_NS_Weather_Lightning";

/// `LightningLoop`'s constants (cm in HL, metres here).
const STRIKE_DISTANCE_M: (f32, f32) = (500.0, 1500.0);
const STRIKE_CONE_HALF_DEG: f32 = 40.0;
const STRIKE_TRACE_UP_M: f32 = 2000.0;

#[derive(Resource)]
struct LightningState {
    /// Real seconds (`Time<Real>::elapsed_secs`) of the last strike; far in the past until one
    /// arrives, so nothing strikes at app start just because both this and the clock start near 0.
    flash_at: f32,
}

impl Default for LightningState {
    fn default() -> Self {
        LightningState { flash_at: -1000.0 }
    }
}

fn receive_flash(time: Res<Time<Real>>, mut state: ResMut<LightningState>, mut client: Query<&mut MessageReceiver<LightningFlash>, With<NetClient>>) {
    let Ok(mut rx) = client.single_mut() else { return };
    if rx.receive().next().is_some() {
        state.flash_at = time.elapsed_secs();
    }
}

/// UE's `RandomUnitVectorInConeInDegrees`: uniform over the spherical cap of half-angle `half`
/// around `dir`, from two uniforms in 0..1.
fn unit_vector_in_cone(dir: Vec3, half_deg: f32, u: f32, v: f32) -> Vec3 {
    let cos_max = half_deg.to_radians().cos();
    let cos_t = 1.0 - u * (1.0 - cos_max);
    let sin_t = (1.0 - cos_t * cos_t).max(0.0).sqrt();
    let phi = v * std::f32::consts::TAU;
    let d = dir.normalize_or(Vec3::NEG_Z);
    let (a, b) = d.any_orthonormal_pair();
    (d * cos_t + (a * phi.cos() + b * phi.sin()) * sin_t).normalize()
}

/// `LightningLoop`'s untraced strike point: camera + cone direction × distance, at camera height.
fn strike_point(cam: Vec3, forward: Vec3, distance: f32, u: f32, v: f32) -> Vec3 {
    let p = cam + unit_vector_in_cone(forward, STRIKE_CONE_HALF_DEG, u, v) * distance;
    Vec3::new(p.x, cam.y, p.z)
}

/// A new `LightningFlash` → HL's strike: place `VFX_NS_Weather_Lightning` at `LOC_Strike`.
fn strike(
    mut commands: Commands,
    state: Res<LightningState>,
    mut done: Local<f32>,
    mut shots: Local<u32>,
    lib: Option<Res<crate::spellvfx::Library>>,
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
    spatial: avian3d::prelude::SpatialQuery,
    sensors: Query<(), With<avian3d::prelude::Sensor>>,
    mut out: ResMut<LightningStrike>,
) {
    if state.flash_at < 0.0 || *done == state.flash_at {
        return;
    }
    *done = state.flash_at;
    let Some((ct, _)) = cams.iter().find(|(_, c)| c.is_active) else { return };
    let seed = state.flash_at.to_bits();
    let r = |k: &str| hash01(&format!("bolt{k}{seed}"));
    let distance = STRIKE_DISTANCE_M.0 + (STRIKE_DISTANCE_M.1 - STRIKE_DISTANCE_M.0) * r("d");
    let point = strike_point(ct.translation(), ct.forward().as_vec3(), distance, r("u"), r("v"));
    let from = point + Vec3::Y * STRIKE_TRACE_UP_M;
    let filter = avian3d::prelude::SpatialQueryFilter::from_mask(crate::world::colliders::WITHOUT_BLOCKERS);
    let traced = spatial.cast_ray_predicate(from, Dir3::NEG_Y, STRIKE_TRACE_UP_M, true, &filter, &|e| !sensors.contains(e)).map(|h| from - Vec3::Y * h.distance);
    let loc = traced.unwrap_or(point);
    out.0 = Some((loc, distance));
    let played = lib.as_deref().map(|l| crate::spellvfx::play_system(&mut commands, l, HL_LIGHTNING, loc, Vec3::Y, None).effects.len()).unwrap_or(0);
    let emitters = lib.as_deref().and_then(|l| crate::spellvfx::extra_emitters(l, HL_LIGHTNING));
    info!("lightning: strike {:.0} m away at {loc:.0} (trace {}), {played} effect(s), emitters (runnable, total) {emitters:?}", distance, if traced.is_some() { "hit" } else { "missed" });
    // Test capture: a bolt lives well under a second, so timed shots never catch one.
    // `OPENHL_LIGHTNING_SHOTS=<dir>` shoots the window as each of the first 24 strikes spawns.
    *shots += 1;
    if *shots <= 24
        && let Some(dir) = std::env::var_os("OPENHL_LIGHTNING_SHOTS").filter(|d| !d.is_empty())
    {
        crate::shot::request(&mut commands, std::path::PathBuf::from(dir).join(format!("strike{:02}_{:.0}m.png", *shots, distance)), |_| {});
    }
}

/// The last strike (`LOC_Strike`, `DistanceRange` m), for the thunder.
#[derive(Resource, Default)]
struct LightningStrike(Option<(Vec3, f32)>);

// ---------------------------------------------------------------------------
// Audio (module doc "Audio" — real bank/event names, census'd against the install).
// ---------------------------------------------------------------------------

/// A bank + event name pair (`SfxTarget::Named`'s two fields, as owned `String`s from RON —
/// leaked to `&'static str` once, same posture `update_audio` already used for bank-only cues).
#[derive(serde::Deserialize, Debug, Clone)]
struct SfxCue {
    bank: String,
    event: String,
}

#[derive(serde::Deserialize, Debug, Default)]
struct WeatherSfxRules {
    /// `WeatherKind::name()` (lowercased, spaces/parens stripped) -> ambient loop cue.
    loops: std::collections::HashMap<String, SfxCue>,
    /// Thunder one-shot cue (storms only).
    thunder: Option<SfxCue>,
}

/// Census'd defaults (module doc "Audio"): every rain-bearing/storm kind loops the real
/// `Amb_2D_Rain` event, storms also get real thunder claps. Used when `weather.ron` doesn't
/// override a kind, so a fresh checkout works without needing the RON file at all.
fn default_rules() -> WeatherSfxRules {
    const BANK: &str = "ambience_weather_rain_akb";
    let rain = SfxCue { bank: BANK.into(), event: "Amb_2D_Rain".into() };
    let mut loops = std::collections::HashMap::new();
    for kind in [WeatherKind::LightRain, WeatherKind::Storm, WeatherKind::StoryStorm] {
        loops.insert(WeatherSfxRules::key(kind), rain.clone());
    }
    WeatherSfxRules { loops, thunder: Some(SfxCue { bank: BANK.into(), event: "Amb3D_Storm_ThunderClaps_Play".into() }) }
}

impl WeatherSfxRules {
    fn load() -> Self {
        let candidates = [std::path::PathBuf::from("assets/sfx/weather.ron"), std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("assets/sfx/weather.ron"))).unwrap_or_default()];
        for p in candidates {
            if let Ok(s) = std::fs::read_to_string(&p)
                && let Ok(r) = ron::from_str(&s)
            {
                return r;
            }
        }
        default_rules()
    }
    fn key(kind: WeatherKind) -> String {
        kind.name().to_ascii_lowercase().replace([' ', '(', ')'], "")
    }
    /// The loop's rules key: the snow kind's while snow suppresses rain (see [`liquid_rain`]).
    fn loop_key(kind: WeatherKind, snowing: bool) -> String {
        if snowing { Self::key(WeatherKind::Snow) } else { Self::key(kind) }
    }
}

/// Where the thunder clap plays, along the strike's direction (see `update_audio`).
const THUNDER_PROXY_M: f32 = 60.0;

/// The rain bed's level under the SFX bus (dB): HL's layers carry their own volumes; indoors,
/// when HL's bed has no `Indoor` curve of its own, it is heard through the walls
/// (`OPENHL_RAIN_INDOOR_DB`, default -18 dB under the outdoor level).
pub fn rain_bed_db(muffled: bool) -> f32 {
    static IN: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    let indoor = *IN.get_or_init(|| std::env::var("OPENHL_RAIN_INDOOR_DB").ok().and_then(|v| v.parse().ok()).unwrap_or(-18.0));
    -4.0 + if muffled { indoor } else { 0.0 }
}

#[derive(Resource)]
struct WeatherSfx(WeatherSfxRules);

fn update_audio(
    mut commands: Commands,
    rules: Option<Res<WeatherSfx>>,
    sfx: Option<Res<crate::sfx::Sfx>>,
    weather: Res<Weather>,
    lightning: Res<LightningState>,
    strike: Res<LightningStrike>,
    local: Query<&GlobalTransform, With<LocalPlayer>>,
    area: Option<Res<crate::sfx::areastate::AudioArea>>,
    mut last_kind: Local<Option<(WeatherKind, bool)>>,
    mut last_flash_at: Local<f32>,
    mut sfx_tx: MessageWriter<crate::sfx::SfxEvent>,
) {
    let Some(sfx) = sfx else { return };
    let rules = match rules {
        Some(r) => r,
        None => {
            commands.insert_resource(WeatherSfx(WeatherSfxRules::load()));
            return;
        }
    };
    let pos = local.single().map(|t| t.translation()).unwrap_or_default();
    // While it snows the loop is the "snow" key's (none by default: HL's snow sequences post no
    // rain ambience), not the rain kind's `Amb_2D_Rain`.
    let snowing = snow_suppressing_rain(&weather.0);
    let cue = rules.0.loops.get(&WeatherSfxRules::loop_key(weather.0.kind, snowing));
    if crate::sfx::beds::enabled() {
        // rc84: HL's rain bed with every layer, its RainIntensity curve and HL's Indoor RTPC;
        // indoors (or in a separate world, where HL plays no Overland weather) it is muffled.
        let indoor = area.as_deref().is_some_and(|a| a.indoor);
        let separate = area.as_deref().is_some_and(|a| a.region.as_ref().is_some_and(|r| r.1 == "dungeon"));
        let want = cue.filter(|_| !separate).map(|cue| {
            let bank = crate::sfx::intern(&cue.bank);
            let event = crate::sfx::rules::fnv(&cue.event);
            let rain = liquid_rain(&weather.0);
            let rtpcs = vec![(crate::sfx::rules::fnv(crate::sfx::ambience::RTPC_INDOOR), if indoor { 100.0 } else { 0.0 }), (crate::sfx::rules::fnv(crate::sfx::ambience::RTPC_RAIN), (rain * 100.0).clamp(0.0, 100.0))];
            let follows_indoor = crate::sfx::beds::bank_uses_rtpc(&sfx, bank, crate::sfx::rules::fnv(crate::sfx::ambience::RTPC_INDOOR));
            crate::sfx::beds::BedWant { bank, event, states: vec![], rtpcs, gain_db: rain_bed_db(indoor && !follows_indoor) }
        });
        crate::sfx::beds::set_bed(&sfx, "weather", want);
    } else if last_kind.as_ref() != Some(&(weather.0.kind, snowing)) {
        *last_kind = Some((weather.0.kind, snowing));
        match cue {
            Some(cue) => {
                let bank: &'static str = Box::leak(cue.bank.clone().into_boxed_str());
                let event: &'static str = Box::leak(cue.event.clone().into_boxed_str());
                crate::sfx::set_loop(&sfx, "weather", Some(crate::sfx::LoopWant { bank, target: crate::sfx::SfxTarget::Named { keyword: "weather", name: event }, gain_db: -10.0, pos }));
            }
            None => crate::sfx::set_loop(&sfx, "weather", None),
        }
    }
    // `LightningFlash` was already drained by `receive_flash` (into `LightningState.flash_at`,
    // which [`strike`] also reads) — a changed value means a new strike this pass, not a second
    // read of the same network message queue.
    //
    // HL posts the clap from an Ak component at `LOC_Strike`, 0.5–1.5 km away, with RTPC
    // `Storm_Thunderclap` = distance 500..1000 m → 0..100 shaping it. Our kira tracks carry no
    // Wwise attenuation curve or RTPC yet, so a clap placed that far would be silent: it comes
    // from the strike's direction at [`THUNDER_PROXY_M`] instead [I].
    if lightning.flash_at >= 0.0 && *last_flash_at != lightning.flash_at {
        *last_flash_at = lightning.flash_at;
        if let Some(cue) = &rules.0.thunder {
            let bank: &'static str = Box::leak(cue.bank.clone().into_boxed_str());
            let event: &'static str = Box::leak(cue.event.clone().into_boxed_str());
            let dir = strike.0.map(|(loc, _)| (loc - pos).normalize_or(Vec3::X)).unwrap_or(Vec3::new(0.7, 0.3, 0.7).normalize());
            sfx_tx.write(crate::sfx::SfxEvent::at(bank, crate::sfx::SfxTarget::Named { keyword: "weather", name: event }, pos + dir * THUNDER_PROXY_M).with_gain(-4.0));
        }
    }
}

// ---------------------------------------------------------------------------
// Plugin
// ---------------------------------------------------------------------------

pub struct WeatherPlugin;

impl Plugin for WeatherPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<WeatherTarget>()
            .init_resource::<Weather>()
            .init_resource::<DropPool>()
            .init_resource::<LightningState>()
            .init_resource::<LightningStrike>()
            .init_resource::<HlWeatherFx>()
            .add_systems(Startup, (setup_drops, setup_wet))
            .add_plugins(cloud_presets::plugin)
            .add_plugins(lighting::plugin)
            .add_systems(
                Update,
                (receive, ease, cloud_presets::ease_sky, bridge_postfx, bridge_wind, hl_weather_fx, update_drops, update_wet, receive_flash, strike, update_audio).chain().in_set(crate::net::NetSet),
            );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RC45 snow: the winter server's Snow (rain = snow = 1) snows; HL's sequence intensities
    /// (Snow 1.0, light snow 0.1), 0 for a winter overcast; RC44's tie played rain.
    #[test]
    fn winter_snow_falls_at_hls_intensity() {
        let st = |kind: WeatherKind, rain: f32, snow: f32| WeatherState { kind, rain, snow, ..Default::default() };
        let snow = st(WeatherKind::Snow, 1.0, 1.0);
        assert!(is_snowing_with(&snow, false) && !is_snowing_with(&snow, true));
        assert!((snow_storm_intensity(&snow) - 1.0).abs() < 1e-6);
        let half = st(WeatherKind::Snow, 0.5, 0.5);
        assert!((snow_storm_intensity(&half) - 0.5).abs() < 1e-6);
        let light = st(WeatherKind::LightRain, 0.35, 0.42);
        assert!(is_snowing_with(&light, false));
        assert!((snow_storm_intensity(&light) - 0.1).abs() < 1e-3, "{}", snow_storm_intensity(&light));
        let overcast = st(WeatherKind::Overcast, 0.0, 0.12);
        assert!(is_snowing_with(&overcast, false) && snow_storm_intensity(&overcast) == 0.0);
        // Rain outside winter stays rain; a trace of snow is not snowfall.
        assert!(!is_snowing_with(&st(WeatherKind::LightRain, 0.35, 0.0), false));
        assert!(!is_snowing_with(&st(WeatherKind::Clear, 0.0, 0.01), false));
    }

    /// RC45 fix: winter's rain = snow = 1 must not run the rain effects (HL's snow sequences have
    /// no rain track); outside winter rain is untouched; the escape keeps RC45's behaviour.
    #[test]
    fn snow_suppresses_rain_effects() {
        let st = |kind: WeatherKind, rain: f32, snow: f32| WeatherState { kind, rain, snow, ..Default::default() };
        assert_eq!(liquid_rain_with(&st(WeatherKind::Snow, 1.0, 1.0), true, false), 0.0);
        assert_eq!(liquid_rain_with(&st(WeatherKind::LightRain, 0.35, 0.42), true, false), 0.0);
        assert_eq!(liquid_rain_with(&st(WeatherKind::Storm, 1.0, 0.0), true, false), 1.0);
        assert_eq!(liquid_rain_with(&st(WeatherKind::LightRain, 0.35, 0.0), true, false), 0.35);
        // Escape off: RC45 (rain effects under the snowfall).
        assert_eq!(liquid_rain_with(&st(WeatherKind::Snow, 1.0, 1.0), false, false), 1.0);
        // The first eased frames (rain = snow = 0.02, below the 0.05 snowfall threshold) stay dry too.
        assert_eq!(liquid_rain_with(&st(WeatherKind::Snow, 0.02, 0.02), true, false), 0.0);
        // The rain loop's key follows the snow while it snows.
        assert_eq!(WeatherSfxRules::loop_key(WeatherKind::LightRain, true), "snow");
        assert_eq!(WeatherSfxRules::loop_key(WeatherKind::LightRain, false), "lightrain");
        assert!(!default_rules().loops.contains_key(&WeatherSfxRules::loop_key(WeatherKind::Storm, true)));
    }

    /// HL `D_Fog_WeatherDefinitions` (overcast-2 §2.3): Misty density x1.1 and falloff x0.25 (0.025
    /// over the rig's 0.1), Overcast_Windy density x0.5, the storm's Rainy x1.5; others unchanged.
    #[test]
    fn fog_definitions_are_hls() {
        let near = |a: (f32, f32), b: (f32, f32)| (a.0 - b.0).abs() < 1e-5 && (a.1 - b.1).abs() < 1e-5;
        assert!(near(fog_definition_ratios(0.0, 0.0, 0.0, 0.0, 0.0, true), (1.0, 1.0)));
        assert!(near(fog_definition_ratios(0.0, 0.8, 1.0, 0.0, 0.0, true), (1.1, 0.25)));
        assert!(near(fog_definition_ratios(0.0, 0.0, 0.0, 1.0, 0.0, true), (0.5, 1.0)));
        assert!(near(fog_definition_ratios(1.0, 0.1, 0.0, 0.0, 0.0, true), (1.5, 1.0)));
        // rc89 atmos2: `BaseFog`'s falloff 0.07 under the `Default` definition (Overcast_01,
        // LightRain, Stormy): x0.7 of the rig's 0.1.
        assert!(near(fog_definition_ratios(0.0, 0.0, 0.0, 0.0, 1.0, true), (1.0, 0.7)));
        assert!(near(fog_definition_ratios(1.0, 0.0, 0.0, 0.0, 1.0, true), (1.5, 0.7)));
        assert!(uses_base_fog(WeatherKind::Overcast) && uses_base_fog(WeatherKind::LightRain) && uses_base_fog(WeatherKind::Storm));
        assert!(!uses_base_fog(WeatherKind::OvercastHeavy) && !uses_base_fog(WeatherKind::OvercastWindy) && !uses_base_fog(WeatherKind::Misty) && !uses_base_fog(WeatherKind::Clear));
        // Half-way through a Misty cross-fade: between the two.
        let (d, f) = fog_definition_ratios(0.0, 0.4, 0.5, 0.0, 0.0, true);
        assert!(d > 1.0 && d < 1.1 && f > 0.25 && f < 1.0, "{d} {f}");
        // The legacy path: the `fog` scalar only, no falloff.
        assert!(near(fog_definition_ratios(0.0, 1.0, 1.0, 1.0, 1.0, false), (1.1, 1.0)));
    }

    /// The census'd defaults (module doc "Audio") cover both rain-bearing kinds and thunder, with
    /// real HL names, not placeholders — catches an accidental empty/typo'd default silently.
    #[test]
    fn default_rules_cover_rain_and_thunder() {
        let r = default_rules();
        for kind in [WeatherKind::LightRain, WeatherKind::Storm, WeatherKind::StoryStorm] {
            let cue = r.loops.get(&WeatherSfxRules::key(kind)).unwrap_or_else(|| panic!("no loop cue for {kind:?}"));
            assert_eq!(cue.bank, "ambience_weather_rain_akb");
            assert_eq!(cue.event, "Amb_2D_Rain");
        }
        assert!(!r.loops.contains_key(&WeatherSfxRules::key(WeatherKind::Clear)), "clear weather shouldn't loop rain");
        let thunder = r.thunder.expect("thunder cue");
        assert_eq!(thunder.bank, "ambience_weather_rain_akb");
        assert_eq!(thunder.event, "Amb3D_Storm_ThunderClaps_Play");
    }

    /// `LightningLoop`'s point: inside HL's 40° cone around the camera forward, at camera height,
    /// at the drawn distance (horizontal reach shrinks only by the cone's vertical part).
    #[test]
    fn strike_point_follows_hl_lightning_loop() {
        let cos40 = STRIKE_CONE_HALF_DEG.to_radians().cos();
        let fwd = Vec3::new(0.3, -0.2, -1.0).normalize();
        for i in 0..64 {
            let (u, v) = (hash01(&format!("u{i}")), hash01(&format!("v{i}")));
            let d = unit_vector_in_cone(fwd, STRIKE_CONE_HALF_DEG, u, v);
            assert!((d.length() - 1.0).abs() < 1e-4);
            assert!(d.dot(fwd) >= cos40 - 1e-4, "outside the cone: {d:?}");
            let cam = Vec3::new(10.0, 35.0, -4.0);
            let p = strike_point(cam, fwd, 1000.0, u, v);
            assert_eq!(p.y, cam.y);
            // The horizontal part of the cone direction × distance (HL keeps only X, Y).
            let flat = Vec2::new(d.x, d.z).length() * 1000.0;
            assert!(((p - cam).length() - flat).abs() < 0.05);
        }
        // u = 0 is the cone axis itself.
        assert!(unit_vector_in_cone(fwd, 40.0, 0.0, 0.3).dot(fwd) > 0.9999);
    }

    #[test]
    fn key_matches_the_ron_file_keys() {
        // `assets/sfx/weather.ron` keys its overrides by these exact strings.
        assert_eq!(WeatherSfxRules::key(WeatherKind::LightRain), "lightrain");
        assert_eq!(WeatherSfxRules::key(WeatherKind::Storm), "storm");
        assert_eq!(WeatherSfxRules::key(WeatherKind::OvercastHeavy), "overcastheavy");
    }
}
