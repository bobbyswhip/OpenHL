//! Day and night (docs/design/visuals.md, "Day and night"): HL's DayNight system on
//! the server's game clock.
//!
//! - **Clock** ([`GameTime`]): online, the server's clock (`shared::net::TimeSync`, once a
//!   second; the client advances it locally and eases towards each sync, snapping only
//!   on jumps such as `/time`), so everyone sees the same sky. Offline, a local clock:
//!   HL's pace (0.5 game minutes per real second, a 48-minute day), starting at 09:55
//!   like the server, or `--time HH:MM` / `--time-scale x` (0 = frozen; `OPENHL_CLOCK`
//!   also sets the start).
//! - **Ephemeris** (HL's Overland program: `EphemerisSubroutineAstronomical` →
//!   `IdealSunPath` → `MoonOpposesSun` → `NoNewMoon`, basis `DA_Overland_Ephemeris_Basis`:
//!   latitude 40°, world azimuth offset −30°): the sun on the ideal (equinox) path —
//!   up at 06:00, 50° at noon, down at 18:00 —, the moon opposite it (always full),
//!   stars from HL's catalog at the matching sidereal time ([`sky_objects`]).
//! - **Light rig** (`DA_DayNightLightRig_Overland` + its day / night rigs, curves in
//!   [`curves`]): sun 100 klux × `C_SunLight_Altitude_Directionallight_Intensity`, colour
//!   temperature by hour; the moon (1 lux, 8000 K, blue-white) fades in through
//!   `C_Sun_Altitude_DayNight`; sky light, Mie scale, castle height fog by sun altitude;
//!   HL's exposure-driven white balance / saturation from the estimated scene EV. The
//!   render side applies them through [`crate::render::SkyState`].
//! - **Night**: `night` flips where the rig's day/night lerp crosses zero (sun ≈ −3.6°,
//!   with hysteresis) — the fixtures' and the music's TimeOfDay switch.
//!
//! `OPENHL_DAYNIGHT=0` keeps the level's authored sun (the pre-cycle look).

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

pub mod curves;
pub mod extract;
pub mod sky_objects;

use std::sync::{Arc, OnceLock};

use bevy::{
    light::{CascadeShadowConfigBuilder, DirectionalLight, SunDisk},
    prelude::*,
};

use crate::{
    render::{RenderSettings, SceneSky, SkyState, SunReference},
    world::{DaylightFill, LevelEntity, LevelSun, NightOnlyLight, light_units},
};
use curves::DayNightData;

// ---------------------------------------------------------------------------
// Clock
// ---------------------------------------------------------------------------

/// HL's pace: game minutes per real second (a 48-minute day), same as the server.
pub const HL_SCALE: f32 = 0.5;
/// Offline start (the server's default `--clock 'Mon 09:55'`).
const DEFAULT_START_MIN: f32 = 9.0 * 60.0 + 55.0;
/// Server syncs further off than this (game minutes) snap instead of easing.
const SNAP_MIN: f64 = 10.0;

static PREVIEW: OnceLock<(Option<f32>, Option<f32>)> = OnceLock::new();

/// `--time HH:MM` / `--time-scale x` from the command line (`main`, before the app is built).
pub fn set_preview(start_min: Option<f32>, scale: Option<f32>) {
    let _ = PREVIEW.set((start_min, scale));
}

/// `HH:MM` → minutes after midnight.
pub fn parse_hhmm(s: &str) -> Option<f32> {
    let (h, m) = s.trim().split_once(':')?;
    let (h, m): (f32, f32) = (h.trim().parse().ok()?, m.trim().parse().ok()?);
    ((0.0..24.0).contains(&h) && (0.0..60.0).contains(&m)).then_some(h * 60.0 + m)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockSource {
    Local,
    Server,
}

/// The game clock this client shows (see the module docs).
#[derive(Resource, Clone, Debug)]
pub struct GameTime {
    /// Game minutes since midnight of day 0.
    pub total: f64,
    /// Game minutes per real second.
    pub scale: f32,
    /// Weekday of day 0 (0 = Sunday).
    pub weekday0: u8,
    pub source: ClockSource,
    /// Last server sync: (server total minutes, real time it arrived).
    sync: Option<(f64, f64)>,
}

impl Default for GameTime {
    fn default() -> Self {
        let (start, scale) = PREVIEW.get().copied().unwrap_or((None, None));
        let env = std::env::var("OPENHL_CLOCK").ok().and_then(|v| parse_hhmm(&v));
        GameTime {
            total: start.or(env).unwrap_or(DEFAULT_START_MIN) as f64,
            scale: scale.unwrap_or(HL_SCALE).max(0.0),
            weekday0: 1,
            source: ClockSource::Local,
            sync: None,
        }
    }
}

impl GameTime {
    /// Minutes after midnight, 0..1440.
    pub fn minutes(&self) -> f32 {
        self.total.rem_euclid(1440.0) as f32
    }
    pub fn hours(&self) -> f32 {
        self.minutes() / 60.0
    }
    pub fn days(&self) -> u32 {
        (self.total / 1440.0).floor().max(0.0) as u32
    }
    pub fn label(&self) -> String {
        const D: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
        let m = self.minutes() as u32;
        format!("{} {:02}:{:02}", D[(self.weekday0 as u32 + self.days()) as usize % 7], m / 60, m % 60)
    }

    /// A `TimeSync` from the server arrived at real time `now` (s).
    pub fn server_sync(&mut self, days: u32, weekday: u8, minutes: f32, scale: f32, now: f64) {
        let server_total = days as f64 * 1440.0 + minutes as f64;
        let first = self.source != ClockSource::Server;
        self.source = ClockSource::Server;
        self.scale = scale.max(0.0);
        self.weekday0 = ((weekday as i64 - days as i64).rem_euclid(7)) as u8;
        if first || (server_total - self.total).abs() > SNAP_MIN {
            if first {
                info!("daynight: server clock {:02}:{:02} (x{scale} game min/s)", minutes as u32 / 60, minutes as u32 % 60);
            }
            self.total = server_total;
        }
        self.sync = Some((server_total, now));
    }
}

fn advance_clock(time: Res<Time<Real>>, mut gt: ResMut<GameTime>) {
    let dt = time.delta_secs_f64();
    let scale = gt.scale as f64;
    gt.total += dt * scale;
    if let Some((s_total, s_at)) = gt.sync {
        // Where the server clock is now, extrapolated from its last sync; ease towards it.
        let expected = s_total + (time.elapsed_secs_f64() - s_at) * scale;
        let err = expected - gt.total;
        if err.abs() > SNAP_MIN {
            gt.total = expected;
        } else {
            gt.total += err * (1.0 - (-dt / 0.5).exp());
        }
    }
}

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

/// Where the sun and moon are and what the rig makes of it (updated every frame).
#[derive(Resource, Clone, Debug, Default)]
pub struct DayNight {
    /// Altitudes (deg) and directions *towards* the sun / moon (Bevy world).
    pub sun_alt: f32,
    pub sun_dir: Vec3,
    pub moon_alt: f32,
    pub moon_dir: Vec3,
    /// Local sidereal time (rad), for the stars.
    pub lst: f32,
    /// 0 = night rig .. 1 = day rig (`C_Sun_Altitude_DayNight` remapped).
    pub dayness: f32,
    /// The fixtures' / music's switch (sun below the rig's crossover).
    pub night: bool,
    /// `C_SunLight_Altitude_Directionallight_Intensity` (0..1), also the fixtures' input.
    pub sun_unit: f32,
    /// UE lux of the sun and moon lights (before atmosphere transmittance).
    pub sun_lux: f32,
    pub sun_temperature_k: f32,
    pub moon_lux: f32,
    /// Stars / Milky Way strength (`C_Sun_Altitude_NightSkyStrength`).
    pub night_sky: f32,
    /// Estimated average outdoor scene EV100 (drives HL's exposure-based grading).
    pub scene_ev: f32,
    /// Estimated horizontal illuminance (UE lux): direct sun + moon, and sky.
    pub e_direct: f32,
    pub e_sky: f32,
}

/// HL's data for the running cycle.
#[derive(Resource, Clone)]
pub struct DayNightAssets {
    pub data: Arc<DayNightData>,
    /// Where the extracted stars / textures are (None = built-in curves only).
    pub dir: Option<std::path::PathBuf>,
}

pub fn enabled() -> bool {
    !std::env::var("OPENHL_DAYNIGHT").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off"))
}

/// Crossover of the rig's day/night lerp (sun altitude, deg) and the switch hysteresis.
const NIGHT_BELOW_DEG: f32 = -3.9;
const NIGHT_HYSTERESIS_DEG: f32 = 0.4;

pub struct DayNightPlugin;

impl Plugin for DayNightPlugin {
    fn build(&self, app: &mut App) {
        let (data, dir) = load_data();
        info!(
            "daynight: HL data from {} (lat {}°, azimuth offset {}°, {} curves)",
            dir.as_ref().map_or("the built-in copy".into(), |d| d.display().to_string()),
            data.latitude_deg,
            data.azimuth_offset_deg,
            data.curves.len()
        );
        app.init_resource::<GameTime>()
            .init_resource::<DayNight>()
            .insert_resource(DayNightAssets { data: Arc::new(data), dir })
            .add_systems(First, advance_clock)
            .add_systems(Update, (compute_state, log_clock).chain().in_set(DayNightSystems))
            .add_systems(PostUpdate, drive_lights.before(bevy::transform::TransformSystems::Propagate));
        if enabled() {
            app.add_systems(Update, (write_sky_state, drive_local_lights).after(DayNightSystems));
        }
        sky_objects::build(app);
    }
}

#[derive(SystemSet, Clone, Debug, PartialEq, Eq, Hash)]
pub struct DayNightSystems;

/// The extracted data (cache), else the built-in copy; extraction runs in the
/// background when the install is there but the cache is not (next launch uses it).
fn load_data() -> (DayNightData, Option<std::path::PathBuf>) {
    if let Some(dir) = extract::find_cached()
        && let Ok(d) = std::fs::read(dir.join(extract::DATA_FILE)).map_err(anyhow::Error::from).and_then(|b| Ok(serde_json::from_slice::<DayNightData>(&b)?))
    {
        return (d, Some(dir));
    }
    std::thread::Builder::new()
        .name("daynight-extract".into())
        .spawn(|| match extract::run() {
            Ok(d) => info!("daynight: extracted HL's day/night data to {} (used from the next launch)", d.display()),
            Err(e) => info!("daynight: no install data ({e:#}); built-in curves"),
        })
        .ok();
    (DayNightData::builtin(), None)
}

// ---------------------------------------------------------------------------
// Ephemeris
// ---------------------------------------------------------------------------

/// Direction towards a body at `alt`/`az` (deg; az from north through east), in Bevy
/// world space: UE yaw = az + the basis' world azimuth offset, UE (x, y, z) → Bevy (x, z, y).
pub fn horizontal_dir(alt_deg: f32, az_deg: f32, offset_deg: f32) -> Vec3 {
    let (a, p) = (alt_deg.to_radians(), (az_deg + offset_deg).to_radians());
    Vec3::new(a.cos() * p.cos(), a.sin(), a.cos() * p.sin())
}

/// (east, north, up) of a unit vector given by hour angle `h` and declination `dec` (rad) at latitude `lat`.
pub fn enu(h: f32, dec: f32, lat: f32) -> Vec3 {
    let (cx, cy, cz) = (dec.cos() * h.cos(), -dec.cos() * h.sin(), dec.sin());
    Vec3::new(cy, -cx * lat.sin() + cz * lat.cos(), cx * lat.cos() + cz * lat.sin())
}

/// (alt, az) in degrees of an (east, north, up) vector.
pub fn alt_az(v: Vec3) -> (f32, f32) {
    (v.z.clamp(-1.0, 1.0).asin().to_degrees(), v.x.atan2(v.y).to_degrees().rem_euclid(360.0))
}

/// Kasten–Young air mass → a clear-sky beam transmittance (for the illuminance estimates).
fn beam_transmittance(alt_deg: f32) -> f32 {
    if alt_deg <= -1.0 {
        return 0.0;
    }
    let a = alt_deg.max(0.0);
    let m = 1.0 / (a.to_radians().sin() + 0.50572 * (a + 6.07995).powf(-1.6364));
    (-0.21 * m).exp() * ((alt_deg + 1.0) / 1.5).clamp(0.0, 1.0)
}

fn compute_state(gt: Res<GameTime>, assets: Res<DayNightAssets>, mut dn: ResMut<DayNight>) {
    let d = &*assets.data;
    let hours = gt.hours();
    let lat = d.latitude_deg.to_radians();
    // IdealSunPath: the equinox path (declination 0), transit at 12:00.
    let h_sun = ((hours - 12.0) * 15.0).to_radians();
    let (sun_alt, sun_az) = alt_az(enu(h_sun, 0.0, lat));
    // MoonOpposesSun (+ NoNewMoon: it is always full).
    let (moon_alt, moon_az) = (-sun_alt, (sun_az + 180.0).rem_euclid(360.0));
    // Sidereal time: the sun's right ascension (the September equinox, HL's 4 Sep 1890,
    // drifting a day's worth each game day) + its hour angle.
    let ra_sun = std::f32::consts::PI + gt.days() as f32 * std::f32::consts::TAU / 365.25;
    let lst = (ra_sun + h_sun).rem_euclid(std::f32::consts::TAU);

    let day_night = d.eval("day_night", sun_alt).clamp(-1.0, 1.0);
    let dayness = (day_night + 1.0) * 0.5;
    let night = if dn.night { sun_alt < NIGHT_BELOW_DEG + NIGHT_HYSTERESIS_DEG } else { sun_alt < NIGHT_BELOW_DEG - NIGHT_HYSTERESIS_DEG };
    let sun_unit = d.eval("sun_intensity", sun_alt).max(0.0);
    let sun_lux = d.sun_lux * sun_unit;
    let moon_lux = d.moon_lux * moon_gain() * (1.0 - dayness);
    // Horizontal illuminance estimates (UE lux) for GI / ambient / exposure-driven grading.
    let direct = |lux: f32, alt: f32| lux * beam_transmittance(alt) * alt.to_radians().sin().max(0.0);
    let e_direct = direct(sun_lux, sun_alt) + direct(moon_lux, moon_alt);
    // Clear-sky diffuse (≈ 0.8 + 15.5·√sin h klux by day), twilight falling ~1 decade per 2.6°,
    // plus the moonlit sky and starlight.
    let sky_day = sun_unit * (800.0 + 15_500.0 * sun_alt.to_radians().sin().max(0.0).sqrt());
    let e_sky = if sun_alt >= 0.0 { sky_day } else { sky_day * 10f32.powf(sun_alt / 2.6) }
        + moon_lux * MOON_SKY_AMBIENT * moon_alt.to_radians().sin().max(0.0)
        + 0.002;
    let scene_ev = ((e_direct + e_sky) * 0.18 / std::f32::consts::PI * 8.0).max(1e-6).log2();
    *dn = DayNight {
        sun_alt,
        sun_dir: horizontal_dir(sun_alt, sun_az, d.azimuth_offset_deg),
        moon_alt,
        moon_dir: horizontal_dir(moon_alt, moon_az, d.azimuth_offset_deg),
        lst,
        dayness,
        night,
        sun_unit,
        sun_lux,
        sun_temperature_k: d.eval("sun_temperature", hours).clamp(1500.0, 15000.0),
        moon_lux,
        night_sky: d.eval("night_sky", sun_alt).clamp(0.0, 1.0),
        scene_ev,
        e_direct,
        e_sky,
    };
}

fn log_clock(time: Res<Time<Real>>, mut next: Local<f64>, gt: Res<GameTime>, dn: Res<DayNight>, mut was_night: Local<Option<bool>>) {
    let now = time.elapsed_secs_f64();
    if *was_night != Some(dn.night) {
        if was_night.is_some() {
            info!("daynight: {} at {} (sun {:.1}°)", if dn.night { "night falls" } else { "day breaks" }, gt.label(), dn.sun_alt);
        }
        *was_night = Some(dn.night);
    }
    if now < *next {
        return;
    }
    *next = now + 30.0;
    info!(
        "daynight: {} ({:?}, x{}) sun {:.1}° moon {:.1}° {} | sun {:.0} lux {:.0} K, moon {:.2} lux, scene EV {:.1}",
        gt.label(),
        gt.source,
        gt.scale,
        dn.sun_alt,
        dn.moon_alt,
        if dn.night { "night" } else { "day" },
        dn.sun_lux,
        dn.sun_temperature_k,
        dn.moon_lux,
        dn.scene_ev
    );
}

// ---------------------------------------------------------------------------
// Lights and the render hand-off
// ---------------------------------------------------------------------------

/// The moon light (spawned next to the level sun).
#[derive(Component)]
pub struct MoonLight;

/// Sun and moon: direction, intensity, colour, and which one casts shadows (only one
/// ever does: each shadowed directional light costs a full cascade set).
pub(crate) fn drive_lights(
    mut commands: Commands,
    dn: Res<DayNight>,
    assets: Res<DayNightAssets>,
    settings: Res<RenderSettings>,
    skies: Query<(), With<SceneSky>>,
    mut suns: Query<(&mut DirectionalLight, &mut Transform), (With<LevelSun>, Without<MoonLight>)>,
    mut moons: Query<(Entity, &mut DirectionalLight, &mut Transform), (With<MoonLight>, Without<LevelSun>)>,
    reference: Option<Res<SunReference>>,
    // HL's per-area `Dir.Basic.Off` / `Dir2.Basic.Off` (render::ppv::areafog; 1 without data).
    area: Option<Res<crate::render::ppv::areafog::AreaLighting>>,
    // Weather (crate::weather::lighting, RC30): HL's overcast cloud-shadow light function.
    wl: Option<Res<crate::weather::lighting::WeatherLighting>>,
) {
    let (area_sun, area_moon) = area.as_deref().map_or((1.0, 1.0), |a| (a.sun, a.moon));
    // Day pass 2026-10-29: the moon takes its own factor (HL's overcast blendable sets `Dir` only).
    let (wl_sun, wl_moon) = wl.as_deref().map_or((1.0, 1.0), |w| (w.sun, w.moon));
    let (area_sun, area_moon) = (area_sun * wl_sun, area_moon * wl_moon);
    let active = enabled() && !skies.is_empty() && !suns.is_empty();
    if !active {
        for (e, ..) in &moons {
            commands.entity(e).despawn();
        }
        if suns.is_empty() && reference.is_some() {
            // Level gone: the next level's sun is the next reference.
            commands.remove_resource::<SunReference>();
        }
        return;
    }
    let d = &*assets.data;
    let contact = settings.quality.preset().contact_shadow_steps.is_some();
    let sun_shadows = dn.sun_alt > NIGHT_BELOW_DEG;
    for (mut l, mut tf) in &mut suns {
        if reference.is_none() {
            // What the GI bake keeps using (its cache stays valid all day).
            let to = -*tf.forward();
            let c = l.color.to_linear();
            commands.insert_resource(SunReference { to_sun: to, e: Vec3::new(c.red, c.green, c.blue) * l.illuminance });
        }
        let k = light_units::kelvin_rgb(dn.sun_temperature_k);
        l.illuminance = dn.sun_lux * light_units::EXPOSURE_GAIN * area_sun;
        l.color = Color::srgb(k[0], k[1], k[2]);
        if l.shadow_maps_enabled != sun_shadows {
            l.shadow_maps_enabled = sun_shadows;
            l.contact_shadows_enabled = sun_shadows && contact;
        }
        *tf = Transform::IDENTITY.looking_to(-dn.sun_dir, Vec3::Y);
    }
    let moon_k = light_units::kelvin_rgb(d.moon_temperature_k);
    let moon_color = Color::srgb(d.moon_color[0] * moon_k[0], d.moon_color[1] * moon_k[1], d.moon_color[2] * moon_k[2]);
    let moon_tf = Transform::IDENTITY.looking_to(-dn.moon_dir, Vec3::Y);
    let moon_shadows = !sun_shadows && dn.moon_alt > 0.0;
    match moons.iter_mut().next() {
        Some((_, mut l, mut tf)) => {
            l.illuminance = dn.moon_lux * light_units::EXPOSURE_GAIN * area_moon;
            l.color = moon_color;
            if l.shadow_maps_enabled != moon_shadows {
                l.shadow_maps_enabled = moon_shadows;
                l.contact_shadows_enabled = moon_shadows && contact;
            }
            *tf = moon_tf;
        }
        None => {
            commands.spawn((
                Name::new("moon"),
                MoonLight,
                LevelEntity,
                DirectionalLight { illuminance: dn.moon_lux * light_units::EXPOSURE_GAIN, color: moon_color, shadow_maps_enabled: moon_shadows, ..default() },
                // The textured moon disk is drawn by `sky_objects`.
                SunDisk::OFF,
                CascadeShadowConfigBuilder { num_cascades: 3, minimum_distance: 0.1, first_cascade_far_bound: 8.0, maximum_distance: 120.0, ..default() }.build(),
                moon_tf,
            ));
        }
    }
}

type SwitchedLight<'a> = (
    Option<&'a mut PointLight>,
    Option<&'a mut SpotLight>,
    &'a mut Visibility,
    Option<&'a NightOnlyLight>,
    Option<&'a DaylightFill>,
);

/// Level lights HL switches by time (4× a second): night-only lights fade in like the
/// fixtures (`SunLight Min/Max` 0.25..1 of the normalised sun), daylight fills follow the sun.
fn drive_local_lights(
    time: Res<Time>,
    mut next: Local<f32>,
    dn: Res<DayNight>,
    mut lights: Query<SwitchedLight, Or<(With<NightOnlyLight>, With<DaylightFill>)>>,
    mut count: Local<usize>,
) {
    // New lights (a tier streamed in) are switched at once.
    let n = lights.iter().count();
    let fresh = n != *count;
    *count = n;
    if time.elapsed_secs() < *next && !fresh {
        return;
    }
    *next = time.elapsed_secs() + 0.25;
    let t = ((dn.sun_unit - 0.25) / 0.75).clamp(0.0, 1.0);
    let night = 1.0 - t * t * (3.0 - 2.0 * t);
    // Daylight fills are the fixtures' complement: gone by the time the lanterns are lit
    // (they blew the Clock Tower gate out white at dusk / night exposure).
    let day = 1.0 - night;
    for (p, s, mut vis, n, fill) in &mut lights {
        let (base, f) = match (n, fill) {
            (Some(n), _) => (n.base, night),
            (None, Some(d)) => (d.base, day),
            _ => continue,
        };
        if let Some(mut p) = p {
            p.intensity = base * f;
        }
        if let Some(mut s) = s {
            s.intensity = base * f;
        }
        let want = if f > 0.02 { Visibility::Inherited } else { Visibility::Hidden };
        if *vis != want {
            *vis = want;
        }
    }
}

/// Illuminance ratios against the GI bake's reference sun (HL's authored snapshot).
fn reference_illuminance(d: &DayNightData, reference: Option<&SunReference>) -> (f32, f32) {
    let alt = reference.map_or(29.3, |r| r.to_sun.y.clamp(-1.0, 1.0).asin().to_degrees());
    let unit = d.eval("sun_intensity", alt).max(1e-3);
    let lux = d.sun_lux * unit;
    let e_dir = lux * beam_transmittance(alt) * alt.to_radians().sin().max(0.0);
    let e_sky = unit * (800.0 + 15_500.0 * alt.to_radians().sin().max(0.0).sqrt());
    (e_dir.max(1.0), e_sky.max(1.0))
}

/// The rig's sky / fog / grading / GI values for the render side.
fn write_sky_state(
    dn: Res<DayNight>,
    assets: Res<DayNightAssets>,
    reference: Option<Res<SunReference>>,
    mut commands: Commands,
    state: Option<ResMut<SkyState>>,
    // HL's per-area `Dir.Basic.Off` / `Dir2.Basic.Off` (render::ppv::areafog): the clouds are lit
    // from this light, so a room that switches the sun off must not leave them sunlit over a
    // black sky (RC29, the Clock Tower courtyard).
    area: Option<Res<crate::render::ppv::areafog::AreaLighting>>,
    // Weather (crate::weather::lighting, RC30): the overcast sun on the ground (not the clouds'
    // own light: they sit above the light function) and the clouds in the captured sky light.
    wl: Option<Res<crate::weather::lighting::WeatherLighting>>,
) {
    let d = &*assets.data;
    let (area_sun, area_moon) = area.as_deref().map_or((1.0, 1.0), |a| (a.sun, a.moon));
    let (wl_sun, wl_sky) = wl.as_deref().map_or((1.0, 1.0), |w| (w.sun, w.sky));
    // Ratios against the rig's full-day values (the look's static numbers are HL's day).
    let rel = |role: &str, x: f32, day_x: f32| {
        let day = d.eval(role, day_x);
        if day.abs() > 1e-6 { d.eval(role, x) / day } else { 1.0 }
    };
    let (ref_dir, ref_sky) = reference_illuminance(d, reference.as_deref());
    let night = 1.0 - dn.dayness;
    // HL's SkyLight intensity curve (`C_SunLight_Altitude_SkyLightIntensity_AtmosphereProbe2`, 2.1 by
    // day rising to 3.0 at -20 deg) against its day value: the env-map sky light and HL's probe sky
    // term carry it (`sky_light`, probes.rs `sky_axes`); our GI volumes' sky half now does too.
    let sky_curve = if ambient_sky_curve() { rel("sky_light", dn.sun_alt, 30.0).clamp(0.0, 4.0) } else { 1.0 };
    let ambient = (0.5 * dn.e_direct * wl_sun / ref_dir + 0.5 * dn.e_sky * wl_sky * sky_curve / ref_sky).clamp(1e-7, 4.0);
    let ev = dn.scene_ev;
    let key = |c: [f32; 3], lux: f32| {
        let l = Color::srgb(c[0], c[1], c[2]).to_linear();
        Vec3::new(l.red, l.green, l.blue) * lux * light_units::EXPOSURE_GAIN
    };
    let sun_k = light_units::kelvin_rgb(dn.sun_temperature_k);
    let moon_k = light_units::kelvin_rgb(d.moon_temperature_k);
    let (light_dir, light) = if dn.sun_alt > NIGHT_BELOW_DEG {
        (dn.sun_dir, key(sun_k, dn.sun_lux * beam_transmittance(dn.sun_alt).max(0.02)) * sunset_tint(dn.sun_alt) * area_sun)
    } else {
        (dn.moon_dir, key([d.moon_color[0] * moon_k[0], d.moon_color[1] * moon_k[1], d.moon_color[2] * moon_k[2]], dn.moon_lux * beam_transmittance(dn.moon_alt).max(0.05)) * area_moon)
    };
    let s = SkyState {
        sky_light: rel("sky_light", dn.sun_alt, 30.0).clamp(0.0, 4.0) * wl_sky,
        fog: rel("fog_density", dn.sun_alt, 30.0).clamp(0.01, 4.0),
        mie: rel("mie_scale", dn.sun_alt, 30.0).clamp(0.1, 10.0),
        ambient,
        // Capped at 1: the day keeps the reference look (owner-gated); dusk and night follow the sky.
        sky_scale: (dn.e_sky / ref_sky).clamp(1e-7, 1.0),
        white_temp: d.eval("white_balance", ev).clamp(2000.0, 12000.0),
        white_tint: d.eval("tint", ev).clamp(-1.0, 1.0),
        saturation: d.eval("saturation", ev).clamp(0.0, 2.0),
        night_exposure: night_exposure_stops() * night,
        night_temperature: night_grade().0 * night,
        night_tint: night_grade().1 * night,
        light_dir,
        light,
        // Sky ambient on the clouds: their calibrated daytime ambient (render::clouds) × the
        // estimated sky illuminance against the reference sun's.
        // HL (overcast-2 item 3, `VolumetricClouds.usf`): the clouds' ambient is the atmosphere's
        // zenith luminance x `AmbientBlend`; the clouds' share of the sky-light capture
        // (`SkyLightCloudsAlpha`, `wl_sky`) only reaches the sky light, so it is not applied here.
        cloud_ambient: Vec3::new(0.78, 0.86, 1.0)
            * CLOUD_AMBIENT_K
            * d.sun_lux
            * light_units::EXPOSURE_GAIN
            * (dn.e_sky / ref_sky)
            * if crate::render::clouds::hl_light_enabled() { 1.0 } else { wl_sky },
    };
    // `OPENHL_PROBE_LOG=1` (diagnostic, render lead v25): the sky-scale inputs every 10 s.
    if crate::render::probes::probe_log_enabled() && {
        let t = std::time::Instant::now();
        static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
        let mut l = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let due = l.is_none_or(|p| t.duration_since(p).as_secs_f32() >= 10.0);
        if due {
            *l = Some(t);
        }
        due
    } {
        info!(
            "probe log: daynight sun {:.1}° moon {:.1}° e_sky {:.4} ref_sky {ref_sky:.1} e_direct {:.4} ref_dir {ref_dir:.1} -> sky_scale {:.3e} ambient {:.3e} sky_light {:.3} (reference sun {})",
            dn.sun_alt,
            dn.moon_alt,
            dn.e_sky,
            dn.e_direct,
            s.sky_scale,
            s.ambient,
            s.sky_light,
            if reference.is_some() { "set" } else { "none" }
        );
    }
    match state {
        Some(mut st) => {
            if *st != s {
                *st = s;
            }
        }
        None => commands.insert_resource(s),
    }
}

/// The night look (scaled by 1 − dayness), tuned against HL's night key art
/// (`UI_T_LoadingScreen_Hogwarts1/2`, `Overland3`: moonlit blue, readable, warm lights):
/// HL's compensation curve alone left our nights ~1 stop darker than the art (our metering
/// is dominated by the lit fixtures), and the spring tint turned the moonlight grey-green.
/// RC32 "too bright" (research too-bright.md item 5): 0.6 -> 0.3, and `render::apply_sky_state`
/// scales it by 1 − the enclosed weight (HL has no such lift; candle-lit rooms keep HL's curve).
/// `OPENHL_NIGHT_EXPOSURE=<stops>` overrides (0.6 = RC31).
const NIGHT_EXPOSURE: f32 = 0.3;
const NIGHT_TEMPERATURE: f32 = -0.07;
const NIGHT_TINT: f32 = 0.04;
/// Moonlight and moonlit-sky readability gains on HL's 1-lux full moon (the probe night
/// floor HL keeps, `ProbeOutsideMinimumIntensity`, is not ported). RC32 (item 6): `MOON_GAIN`
/// 1.5 -> 1.0, HL's own 1 lux; `OPENHL_MOON_GAIN=<x>` overrides (1.5 = RC31).
const MOON_GAIN: f32 = 1.0;
const MOON_SKY_AMBIENT: f32 = 0.45;

fn env_stops(key: &str, default: f32, lo: f32, hi: f32) -> f32 {
    std::env::var(key).ok().and_then(|v| v.trim().parse::<f32>().ok()).filter(|v| v.is_finite()).map_or(default, |v| v.clamp(lo, hi))
}

/// `OPENHL_NIGHT_LOOK=rc44`: the stylised night look on top of HL's (RC32-RC44: the
/// [`NIGHT_EXPOSURE`] lift and the [`NIGHT_TEMPERATURE`] / [`NIGHT_TINT`] cool shift). Default
/// (RC45 night pass): none of it. HL has no night grade (no Overland post-process volume has a
/// night domain); its night blue is the exposure-driven white balance (`C_Whitebalance_Exposure`,
/// 5000 K at EV100 ≤ 2) the rig already applies, and the extra cool shift and lift read as a flat
/// blue haze over a lifted black.
fn rc44_night_look() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_NIGHT_LOOK").is_ok_and(|v| v.trim().eq_ignore_ascii_case("rc44")))
}

/// The stylised night (temperature, tint) shifts: zero unless [`rc44_night_look`].
pub fn night_grade() -> (f32, f32) {
    night_grade_for(rc44_night_look())
}

pub fn night_grade_for(rc44: bool) -> (f32, f32) {
    if rc44 { (NIGHT_TEMPERATURE, NIGHT_TINT) } else { (0.0, 0.0) }
}

/// The default night exposure lift: [`NIGHT_EXPOSURE`] with `OPENHL_NIGHT_LOOK=rc44`, else 0.
pub fn default_night_exposure(rc44: bool) -> f32 {
    if rc44 { NIGHT_EXPOSURE } else { 0.0 }
}

/// The night exposure lift: `OPENHL_NIGHT_EXPOSURE` if set, else [`default_night_exposure`] (read once).
pub fn night_exposure_stops() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| env_stops("OPENHL_NIGHT_EXPOSURE", default_night_exposure(rc44_night_look()), -4.0, 4.0))
}

/// [`MOON_GAIN`] or `OPENHL_MOON_GAIN` (read once).
pub fn moon_gain() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| env_stops("OPENHL_MOON_GAIN", MOON_GAIN, 0.0, 10.0))
}

/// Night lighting pass (2026-10-29): the GI volumes' sky half follows HL's SkyLight intensity curve
/// (x1.43 at night, 1 with the sun up, so the day is unchanged). The warm path (GI volumes from
/// cache) replaced the env-map sky light, which carries the curve, with a sky term that did not: the
/// fresh home's first run (no GI yet) read brighter and bluer than every later run.
/// `OPENHL_AMBIENT_SKY_CURVE=0`: the previous flat sky term.
fn ambient_sky_curve() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_AMBIENT_SKY_CURVE").is_ok_and(|v| matches!(v.trim(), "0" | "off" | "false")))
}

/// render::clouds' sky ambient per unit sun illuminance (its `AMBIENT_K`).
const CLOUD_AMBIENT_K: f32 = 0.035 * 2.1 * 1.9;

/// Low-sun reddening the clouds' light gets (the atmosphere does this for geometry).
fn sunset_tint(alt: f32) -> Vec3 {
    let t = (alt / 12.0).clamp(0.0, 1.0);
    Vec3::new(1.0, 0.55 + 0.45 * t, 0.3 + 0.7 * t)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RC45: no stylised night grade or lift by default; `OPENHL_NIGHT_LOOK=rc44` restores them.
    #[test]
    fn night_look_is_hls_by_default() {
        assert_eq!(night_grade_for(false), (0.0, 0.0));
        assert_eq!(default_night_exposure(false), 0.0);
        assert_eq!(night_grade_for(true), (NIGHT_TEMPERATURE, NIGHT_TINT));
        assert_eq!(default_night_exposure(true), NIGHT_EXPOSURE);
    }

    #[test]
    fn equinox_sun_path() {
        let lat = 40f32.to_radians();
        let (noon_alt, noon_az) = alt_az(enu(0.0, 0.0, lat));
        assert!((noon_alt - 50.0).abs() < 0.01 && (noon_az - 180.0).abs() < 0.01, "{noon_alt} {noon_az}");
        let (rise_alt, rise_az) = alt_az(enu(-90f32.to_radians(), 0.0, lat));
        assert!(rise_alt.abs() < 0.01 && (rise_az - 90.0).abs() < 0.01, "{rise_alt} {rise_az}");
        // Celestial pole at altitude = latitude, due north.
        let (pole_alt, _) = alt_az(enu(0.0, 90f32.to_radians(), lat));
        assert!((pole_alt - 40.0).abs() < 0.01);
    }

    #[test]
    fn hl_default_sun_maps_to_world() {
        // HL's authored snapshot light: pitch −29.3°, yaw −70.9° → the sun towards UE yaw 109.1°.
        let v = horizontal_dir(29.3, 139.1, -30.0);
        let ue_yaw = v.z.atan2(v.x).to_degrees();
        assert!((ue_yaw - 109.1).abs() < 0.01, "{ue_yaw}");
    }

    #[test]
    fn clock_parse_and_sync() {
        assert_eq!(parse_hhmm("19:00"), Some(1140.0));
        assert_eq!(parse_hhmm("24:00"), None);
        let mut t = GameTime { total: 100.0, scale: 0.5, weekday0: 1, source: ClockSource::Local, sync: None };
        t.server_sync(2, 3, 600.0, 0.5, 0.0);
        assert_eq!(t.total, 2.0 * 1440.0 + 600.0);
        assert_eq!(t.weekday0, 1);
        assert!(t.label().starts_with("Wed 10:00"), "{}", t.label());
    }
}
