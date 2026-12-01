//! Weather-aware sun, moon and sky light (RC30, docs/research `sky-weather.md` fix plan 1–2).
//!
//! HL has no "overcast → light intensity" curve: its sun and sky light dim under overcast through
//! two mechanisms, both read from the install with `openhl assets props`:
//!
//! 1. **The cloud-shadow light function.** The Overland sun (`Overland_Global_Sky`
//!    `InternalDirectionalLight`, light function `M_CloudsLightFunction` over the weather map) is
//!    modulated by the cloud shadow, remapped into `Dir.Advanced.CloudShadowMinMax` and blended in by
//!    `CloudShadowOnSurfaceStrength`. `DA_LightingDefaults_Overland` sets
//!    `LightParameters.Advanced.CloudShadowOnSurfaceStrength` **0.98** and leaves `CloudShadowMinMax`
//!    at its struct default (clear: the full 0..1 range [I]); `OvercastGlobalBlendable`
//!    (priority 1500, weighted by `WeatherCustomBlendDomainOvercast` = the `Overcast` scalar) sets
//!    `CloudShadowMinMax` **(0.05, 0.7)** (`DirectionalLightParamsOverrideFull_0` in its
//!    `GlobalLightingBlendableFull_0`). So under full overcast even the gaps between clouds get at
//!    most 70 % of the sun, and the shaded ground 5 %. Our cloud caster (render::clouds) draws the
//!    shaded patches near the player; [`WeatherLighting::sun`] is the lit-patch value
//!    `1 − s·(1 − max)` applied to the sun everywhere; the moon (`Dir2`) keeps the clear range
//!    ([`WeatherLighting::moon`], day pass 2026-10-29).
//! 2. **The sky light captures the clouds.** HL's SkyLight (`InternalSkyLight`, 2.1, real-time
//!    capture) sees the volumetric clouds, composited by `VolumetricCloudsComponent`
//!    `SkyLightCloudsAlpha` **0.5** (the clouds' opacity in the capture) and `SkyLightCloudsOutput`
//!    **0.1** (their radiance), `SkyLightDesaturate` 0.5. Our environment light is the clear
//!    atmosphere only, so [`WeatherLighting::sky`] folds the clouds in: for a sky-cover fraction `a`
//!    (HL's `Overcast` scalar), `1 − 0.5·a + 0.1·a·r`, `r` = sunlit cloud radiance against the clear
//!    sky's (≈ direct / sky illuminance under the dimmed sun) [I]. The clouds' own ambient (lit by
//!    the captured sky in HL) takes the same factor. The desaturation is not ported.
//!
//! 3. **The light function samples the weather map's coverage, not a binary cloud mask** (rc89
//!    atmos2). `M_CloudsLightFunction` reads the clouds' `WeatherMap` R (`GenerateWeatherMapCS`: a
//!    continuous, low-frequency coverage field; the drawn clouds only appear where the shape noise
//!    clears `1 - coverage`), so the ground under a weather preset is shaded by the field itself:
//!    `CloudShadowMinMax` remapped at `t = 1 - coverage`, not only under the drawn clouds. rc88
//!    applied the lit-gap value (`t = 1`, 0.706 at full overcast) to the whole map and left the shade
//!    to the cookie's drawn-cloud mask, so a camera between clouds stood in 71 % sun with hard
//!    shadows under Misty / Heavy / LightRain / Stormy. [`WeatherLighting::sun`] is now the light
//!    function at the field's mean transmittance [`mean_transmittance`] `1 - overcast x chance`,
//!    `chance` = the preset row's `WeatherCoverage.Chance` (`cloud_presets`, eased): Misty 0.34,
//!    Heavy 0.25, LightRain 0.47, Overcast_01 0.83, clear 1 (unchanged). [I] the field's mean is the
//!    coverage chance (the `CoverageRemap` that turns the chance into the map is C++, unreadable),
//!    entering with the overcast domain's weight (a clear day's map does not darken the sun: the
//!    overcast blendable is what brings the shading in). The cookie keeps the drawn clouds' shade at
//!    its absolute `CloudShadowMinMax` value (`render::clouds`); the sky light and the moon keep
//!    their rc88 factors. `OPENHL_WEATHER_SUN=gap` = rc88.
//!
//! `OPENHL_WEATHER_LIGHTING=0` restores the pre-RC30 behaviour (all factors 1).

use bevy::prelude::*;

/// `DA_LightingDefaults_Overland` `LightParameters.Advanced.CloudShadowOnSurfaceStrength`.
pub const CLOUD_SHADOW_ON_SURFACE: f32 = 0.98;
/// `CloudShadowMinMax` with no override (struct default, the light function's full range) [I].
pub const CLEAR_CLOUD_SHADOW_MIN_MAX: (f32, f32) = (0.0, 1.0);
/// `OvercastGlobalBlendable` → `Dir.Advanced.CloudShadowMinMax`.
pub const OVERCAST_CLOUD_SHADOW_MIN_MAX: (f32, f32) = (0.05, 0.7);
/// `VolumetricCloudsComponent` (`Overland_Global_Sky.InternalVolumetricClouds`).
pub const SKY_LIGHT_CLOUDS_ALPHA: f32 = 0.5;
pub const SKY_LIGHT_CLOUDS_OUTPUT: f32 = 0.1;
/// Bound on the cloud/sky radiance ratio `r` (a sunlit cloud deck is a few times the blue sky).
const MAX_CLOUD_SKY_RATIO: f32 = 8.0;

/// Multipliers the day/night rig applies (`daynight::drive_lights` / `write_sky_state`).
#[derive(Resource, Clone, Copy, Debug, PartialEq)]
pub struct WeatherLighting {
    /// Direct sun: the light function at the weather map's mean transmittance [`Self::sun_t`]
    /// (rc88 and `OPENHL_WEATHER_SUN=gap`: its lit-patch value).
    pub sun: f32,
    /// The weather map's mean light-function transmittance the sun was built at (1 = lit gap).
    pub sun_t: f32,
    /// Direct moon (HL `Dir2`). `OvercastGlobalBlendable` overrides only the sun's (`Dir`)
    /// `CloudShadowMinMax`, so the moon keeps the clear range and its lit gaps stay at 1
    /// ([`moon_follows_sun`]: the sun's factor, RC30-RC54).
    pub moon: f32,
    /// The moon's `CloudShadowMinMax` (the clear range, or the sun's with [`moon_follows_sun`]).
    pub moon_cloud_shadow: (f32, f32),
    /// Sky light / environment light and the clouds' sky ambient.
    pub sky: f32,
    /// The blended `CloudShadowMinMax` (for logs and the caster).
    pub cloud_shadow: (f32, f32),
    /// The weather's (eased) overcast these factors were built from; kept even with
    /// `OPENHL_WEATHER_LIGHTING=0` (RC32 Q3: `render::postfx::overcast_ev_bias` reads it).
    pub overcast: f32,
}

impl Default for WeatherLighting {
    fn default() -> Self {
        WeatherLighting { sun: 1.0, sun_t: 1.0, moon: 1.0, sky: 1.0, cloud_shadow: CLEAR_CLOUD_SHADOW_MIN_MAX, moon_cloud_shadow: CLEAR_CLOUD_SHADOW_MIN_MAX, overcast: 0.0 }
    }
}

pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_WEATHER_LIGHTING").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off")))
}

/// `OPENHL_WEATHER_MOON=sun`: the moon takes the sun's overcast `CloudShadowMinMax` (its light
/// dimmed by the lit-gap factor, its cloud cookie at the sun's shade / lit), as RC30-RC54. Default
/// (day pass 2026-10-29): HL's `OvercastGlobalBlendable` sets `Dir.Advanced.CloudShadowMinMax` only
/// (`look/globallighting.json`; `Dir2` is set by the forest volumes alone), so the moon keeps the
/// clear range under any overcast.
pub fn moon_follows_sun() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_WEATHER_MOON").is_ok_and(|v| v.trim().eq_ignore_ascii_case("sun")))
}

/// `OPENHL_WEATHER_SUN=gap`: the sun takes the light function's lit-gap value everywhere (rc88).
pub fn sun_mean_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_WEATHER_SUN").is_ok_and(|v| v.trim().eq_ignore_ascii_case("gap")))
}

/// The weather map's mean light-function transmittance (module doc, item 3): `1 - overcast x
/// chance`, `chance` = the preset's `WeatherCoverage.Chance`. 1 with [`sun_mean_enabled`] off.
pub fn mean_transmittance(overcast: f32, chance: f32) -> f32 {
    if !sun_mean_enabled() {
        return 1.0;
    }
    1.0 - overcast.clamp(0.0, 1.0) * chance.clamp(0.0, 1.0)
}

/// `CloudShadowMinMax` with the overcast blendable at weight `overcast` (UE blendables lerp).
pub fn cloud_shadow_min_max(overcast: f32) -> (f32, f32) {
    let w = overcast.clamp(0.0, 1.0);
    let (c, o) = (CLEAR_CLOUD_SHADOW_MIN_MAX, OVERCAST_CLOUD_SHADOW_MIN_MAX);
    (c.0 + (o.0 - c.0) * w, c.1 + (o.1 - c.1) * w)
}

/// The light function's value on ground with cloud transmittance `t` (0 under a cloud, 1 in a
/// gap), blended in by `CloudShadowOnSurfaceStrength`.
pub fn cloud_shadow_factor(min_max: (f32, f32), t: f32) -> f32 {
    let lf = min_max.0 + (min_max.1 - min_max.0) * t.clamp(0.0, 1.0);
    1.0 - CLOUD_SHADOW_ON_SURFACE * (1.0 - lf)
}

/// The sky light with the clouds in the capture: sky cover `a`, cloud/sky radiance ratio `r`.
pub fn sky_factor(a: f32, r: f32) -> f32 {
    let a = a.clamp(0.0, 1.0);
    (1.0 - SKY_LIGHT_CLOUDS_ALPHA * a + SKY_LIGHT_CLOUDS_OUTPUT * a * r.clamp(0.0, MAX_CLOUD_SKY_RATIO)).clamp(0.0, 1.0)
}

/// The level layer's `WeatherCoverage.Chance` (`CLO_Cumulus_HeavyOvercast`), which
/// [`crate::weather::cloud_presets::CloudSky::cover`] is a ratio against.
pub const LEVEL_COVERAGE_CHANCE: f32 = 0.715;

/// All factors for an overcast weight, the preset's coverage chance and the rig's direct / sky
/// illuminance (UE lux).
pub fn factors(overcast: f32, chance: f32, e_direct: f32, e_sky: f32) -> WeatherLighting {
    let mm = cloud_shadow_min_max(overcast);
    let lit = cloud_shadow_factor(mm, 1.0);
    let sun_t = mean_transmittance(overcast, chance);
    let sun = cloud_shadow_factor(mm, sun_t);
    // The clouds' own radiance is sunlit above the light function: the lit value.
    let r = if e_sky > 1e-6 { e_direct * lit / e_sky } else { 0.0 };
    let moon_mm = if moon_follows_sun() { mm } else { CLEAR_CLOUD_SHADOW_MIN_MAX };
    WeatherLighting { sun, sun_t, moon: cloud_shadow_factor(moon_mm, 1.0), sky: sky_factor(overcast, r), cloud_shadow: mm, moon_cloud_shadow: moon_mm, overcast }
}

fn update(
    weather: Option<Res<crate::render::postfx::Weather>>,
    dn: Option<Res<crate::daynight::DayNight>>,
    clouds: Option<Res<crate::weather::cloud_presets::CloudSky>>,
    mut out: ResMut<WeatherLighting>,
    mut logged: Local<Option<(f32, f32)>>,
) {
    let Some(weather) = weather else { return };
    let chance = LEVEL_COVERAGE_CHANCE * clouds.as_deref().map_or(1.0, |c| c.cover);
    let new = if enabled() {
        let (ed, es) = dn.as_deref().map_or((0.0, 1.0), |d| (d.e_direct, d.e_sky));
        factors(weather.overcast, chance, ed, es)
    } else {
        WeatherLighting { overcast: weather.overcast, ..WeatherLighting::default() }
    };
    if (new.sun - out.sun).abs() > 1e-4 || (new.moon - out.moon).abs() > 1e-4 || (new.sky - out.sky).abs() > 1e-4 || (new.overcast - out.overcast).abs() > 1e-4 {
        *out = new;
    }
    // One line per 0.05 move (weather cross-fades are slow).
    let q = ((new.sun * 20.0).round(), (new.sky * 20.0).round());
    if *logged != Some(q) {
        *logged = Some(q);
        info!(
            "weather lighting: overcast {:.2} -> sun x{:.2} sky x{:.2} (CloudShadowMinMax {:.2}..{:.2}, coverage chance {:.2}, mean transmittance {:.2}){}",
            weather.overcast,
            new.sun,
            new.sky,
            new.cloud_shadow.0,
            new.cloud_shadow.1,
            chance,
            new.sun_t,
            if enabled() { "" } else { " [OPENHL_WEATHER_LIGHTING=0]" }
        );
    }
}

pub fn plugin(app: &mut App) {
    app.init_resource::<WeatherLighting>().add_systems(Update, update.before(crate::daynight::DayNightSystems));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The system initialises and runs in a bare World (no day/night, no render): the resource
    /// follows the pinned overcast.
    #[test]
    fn system_runs_in_a_bare_world() {
        let mut app = App::new();
        app.add_plugins(plugin).insert_resource(crate::render::postfx::Weather { overcast: 1.0, fog_ratio: 1.0, fog_falloff_ratio: 1.0, surface_fog: 0.0, pinned: true });
        app.update();
        let wl = *app.world().resource::<WeatherLighting>();
        assert_eq!(wl.overcast, 1.0);
        if enabled() {
            // Full overcast over the level layer's chance 0.715: t = 0.285, lf = 0.05 + 0.65 t.
            let want = if sun_mean_enabled() { 1.0 - 0.98 * (1.0 - (0.05 + 0.65 * 0.285)) } else { 0.706 };
            assert!((wl.sun - want).abs() < 1e-3, "{wl:?}");
            assert!((wl.sky - 0.5).abs() < 1e-3, "{wl:?}");
        } else {
            assert_eq!(wl, WeatherLighting { overcast: 1.0, ..WeatherLighting::default() });
        }
    }

    #[test]
    fn clear_weather_leaves_the_light_alone() {
        let f = factors(0.0, 0.715, 80_000.0, 20_000.0);
        assert_eq!(f.cloud_shadow, (0.0, 1.0));
        assert!((f.moon - 1.0).abs() < 1e-6);
        assert!((f.sun - 1.0).abs() < 1e-6);
        assert!((f.sky - 1.0).abs() < 1e-6);
    }

    /// `OvercastGlobalBlendable` at full weight: CloudShadowMinMax (0.05, 0.7), strength 0.98.
    #[test]
    fn full_overcast_is_hls_min_max() {
        let mm = cloud_shadow_min_max(1.0);
        assert!((mm.0 - 0.05).abs() < 1e-6 && (mm.1 - 0.7).abs() < 1e-6);
        // Gaps: 1 - 0.98 * 0.3; under a cloud: 1 - 0.98 * 0.95.
        assert!((cloud_shadow_factor(mm, 1.0) - 0.706).abs() < 1e-4);
        assert!((cloud_shadow_factor(mm, 0.0) - 0.069).abs() < 1e-4);
        // Overcast_01 (0.2) is a light touch: max 0.94.
        assert!((cloud_shadow_factor(cloud_shadow_min_max(0.2), 1.0) - (1.0 - 0.98 * 0.06)).abs() < 1e-4);
    }

    /// HL's overcast blendable overrides the sun's (`Dir`) range only: the moon keeps the clear one.
    #[test]
    fn overcast_leaves_the_moon_alone() {
        let f = factors(1.0, 0.571, 1.0, 0.1);
        if moon_follows_sun() {
            assert_eq!(f.moon, f.sun);
        } else {
            assert_eq!(f.moon_cloud_shadow, CLEAR_CLOUD_SHADOW_MIN_MAX);
            assert!((f.moon - 1.0).abs() < 1e-6 && f.sun < 0.71);
        }
    }

    /// The captured sky: half the cloud-covered sky's light is replaced by 0.1× cloud radiance.
    /// rc89 atmos2: the sun on the ground under each weather preset (overcast weight, coverage
    /// chance): HL's light function at the weather map's mean transmittance. Clear stays at 1.
    #[test]
    fn weather_sun_is_the_light_function_over_the_coverage_field() {
        if !sun_mean_enabled() {
            return;
        }
        let sun = |o: f32, c: f32| factors(o, c, 70_000.0, 18_000.0).sun;
        assert!((sun(0.0, 0.715) - 1.0).abs() < 1e-6, "clear");
        assert!((sun(1.0, 0.571) - 0.342).abs() < 2e-3, "Misty {}", sun(1.0, 0.571));
        assert!((sun(1.0, 0.715) - 0.250).abs() < 2e-3, "Heavy {}", sun(1.0, 0.715));
        assert!((sun(0.7, 0.62) - 0.473).abs() < 2e-3, "LightRain {}", sun(0.7, 0.62));
        assert!((sun(0.2, 0.62) - 0.828).abs() < 2e-3, "Overcast_01 {}", sun(0.2, 0.62));
        // The sky light keeps the lit-gap cloud radiance: unchanged by the mean.
        let f = factors(1.0, 0.571, 70_000.0, 18_000.0);
        assert!((f.sky - sky_factor(1.0, 70_000.0 * 0.706 / 18_000.0)).abs() < 1e-3);
        assert!(f.sun < cloud_shadow_factor(f.cloud_shadow, 1.0));
    }

    #[test]
    fn sky_factor_is_hls_capture_blend() {
        assert!((sky_factor(1.0, 0.0) - 0.5).abs() < 1e-6);
        assert!((sky_factor(1.0, 3.0) - 0.8).abs() < 1e-6);
        assert!((sky_factor(0.2, 3.0) - (1.0 - 0.1 + 0.06)).abs() < 1e-6);
        assert!(sky_factor(1.0, 1e9) <= 1.0);
        // Monotonic in overcast at a fixed noon ratio.
        let mut last = 2.0;
        for i in 0..=10 {
            let f = factors(i as f32 / 10.0, 0.62, 70_000.0, 18_000.0);
            assert!(f.sky <= last + 1e-6 && f.sun <= 1.0);
            last = f.sky;
        }
    }
}
