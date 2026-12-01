//! HL's global lighting "look" → Bevy: sky atmosphere, height fog, sky light and the
//! exposure curve. (Its post settings also seed the grading when no post-process volumes
//! were extracted: `render::postfx`.)
//!
//! Source: `atmosphere.json` next to a level's `level.json`, written by
//! `hlconv atmosphere /Game/Levels/Overland/Overland_Global_Sky --out <level dir>`
//! (tools/hlconv/src/AtmosphereExport.cs). Missing file or fields fall back to
//! the values that command resolves for the retail build (outdoors, day, spring,
//! clear), so levels converted before the command existed still get HL's look.
//! See docs/design/visuals.md for what each value maps to.
//!
//! Units: everything photometric goes through `world::light_units` (HL's physical
//! values × `EXPOSURE_GAIN`, camera at Bevy's default EV100 9.7).

use std::{collections::HashMap, path::Path};

use bevy::{
    light::{
        Atmosphere,
        atmosphere::{Falloff, PhaseFunction, ScatteringMedium, ScatteringTerm},
    },
    math::cubic_splines::LinearSpline,
    post_process::auto_exposure::AutoExposureCompensationCurve,
    prelude::*,
};
use serde::Deserialize;
use serde_json::Value;

use super::tonemap::Film;

// ---------------------------------------------------------------------------
// atmosphere.json
// ---------------------------------------------------------------------------

#[derive(Deserialize, Clone, Debug)]
#[serde(default)]
pub struct SunLook {
    pub intensity_lux: f32,
    pub use_temperature: bool,
    pub temperature_k: f32,
    /// UE `IndirectLightingIntensity` (HL's probe GI bounce scale).
    pub indirect_intensity: f32,
    pub dynamic_shadow_distance_cm: f32,
    pub dynamic_shadow_cascades: f32,
    /// UE contact shadow length (fraction of the screen).
    pub contact_shadow_length: f32,
    pub source_angle_deg: f32,
}

impl Default for SunLook {
    fn default() -> Self {
        SunLook {
            intensity_lux: 100_000.0,
            use_temperature: true,
            temperature_k: 5500.0,
            indirect_intensity: 5.0,
            dynamic_shadow_distance_cm: 4500.0,
            dynamic_shadow_cascades: 3.0,
            contact_shadow_length: 0.05,
            source_angle_deg: 0.5357,
        }
    }
}

#[derive(Deserialize, Clone, Debug)]
#[serde(default)]
pub struct SkyLightLook {
    pub intensity: f32,
    pub real_time_capture: bool,
}

impl Default for SkyLightLook {
    fn default() -> Self {
        SkyLightLook { intensity: 2.1, real_time_capture: true }
    }
}

/// UE `USkyAtmosphereComponent` (km, 1/km).
#[derive(Deserialize, Clone, Debug)]
#[serde(default)]
pub struct AtmosphereLook {
    pub world_base_height_ue_cm: Option<f32>,
    pub bottom_radius_km: f32,
    pub atmosphere_height_km: f32,
    pub ground_albedo: [f32; 3],
    pub multi_scattering: f32,
    pub rayleigh_scattering: [f32; 3],
    pub rayleigh_scattering_scale: f32,
    pub rayleigh_exponential_distribution_km: f32,
    pub mie_scattering: [f32; 3],
    pub mie_scattering_scale: f32,
    pub mie_absorption: [f32; 3],
    pub mie_absorption_scale: f32,
    pub mie_anisotropy: f32,
    pub mie_exponential_distribution_km: f32,
    pub other_absorption: [f32; 3],
    pub other_absorption_scale: f32,
    pub other_tent_tip_altitude_km: f32,
    pub other_tent_half_width_km: f32,
    pub aerial_perspective_view_distance_scale: f32,
    pub aerial_perspective_start_depth_km: f32,
}

impl Default for AtmosphereLook {
    fn default() -> Self {
        AtmosphereLook {
            world_base_height_ue_cm: Some(-95801.0),
            bottom_radius_km: 6360.0,
            atmosphere_height_km: 60.0,
            ground_albedo: [0.402; 3],
            multi_scattering: 2.0,
            rayleigh_scattering: [0.175287, 0.409607, 1.0],
            rayleigh_scattering_scale: 0.0331,
            rayleigh_exponential_distribution_km: 9.0,
            mie_scattering: [1.0; 3],
            mie_scattering_scale: 0.01,
            mie_absorption: [1.0; 3],
            mie_absorption_scale: 0.000444,
            mie_anisotropy: 0.8,
            mie_exponential_distribution_km: 1.2,
            other_absorption: [0.345561, 1.0, 0.045189],
            other_absorption_scale: 0.001881,
            other_tent_tip_altitude_km: 25.0,
            other_tent_half_width_km: 15.0,
            aerial_perspective_view_distance_scale: 3.0,
            aerial_perspective_start_depth_km: 0.3,
        }
    }
}

/// UE `UExponentialHeightFogComponent` (cm).
#[derive(Deserialize, Clone, Debug)]
#[serde(default)]
pub struct HeightFogLook {
    pub height_ue_cm: Option<f32>,
    pub density: f32,
    pub height_falloff: f32,
    pub max_opacity: f32,
    pub volumetric: bool,
    pub volumetric_scattering_distribution: f32,
    pub volumetric_albedo: [f32; 3],
    pub volumetric_extinction_scale: f32,
}

impl Default for HeightFogLook {
    fn default() -> Self {
        HeightFogLook {
            height_ue_cm: Some(-95801.0),
            density: 0.02,
            height_falloff: 0.1,
            max_opacity: 1.0,
            volumetric: true,
            volumetric_scattering_distribution: 0.2,
            volumetric_albedo: [1.0; 3],
            volumetric_extinction_scale: 1.0,
        }
    }
}

/// The resolved HL look for one level (see module docs).
#[derive(Resource, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct HlLook {
    pub sun: SunLook,
    pub sky_light: SkyLightLook,
    pub atmosphere: AtmosphereLook,
    pub height_fog: HeightFogLook,
    /// Resolved UE `FPostProcessSettings` (only the overridden keys).
    pub post: HashMap<String, Value>,
    /// `[scene EV100, compensation stops]` keys of UE's AutoExposureBiasCurve.
    pub auto_exposure_bias_curve: Option<Vec<[f32; 2]>>,
    /// Where it came from (`None` = built-in).
    #[serde(skip)]
    pub source: Option<std::path::PathBuf>,
}

/// HL's height fog is only sun-lit (volumetric) within UE's VolumetricFogDistance
/// (default 60 m); beyond it UE's exponential fog has black inscattering colours
/// (Overland_Global_Sky) and only takes the sky's ambient colour. Our fog is one
/// sun-lit, multiply scattered medium at every distance, which with HL's density
/// laid a milky veil over everything past ~200 m (docs/design/visuals.md, "mood
/// pass"). These two scales bring the far haze to HL's loading-screen look while
/// keeping the fog's shape (base height, falloff) and colour source. The albedo went
/// 0.6 → 0.25 in the 2026-10-02 post-process pass: with HL's AO and overcast haze in
/// place, 0.6 still read as a milky veil on the lake / valley views (sun-lit
/// inscattering HL's far fog doesn't have); 0.25 is roughly sky-ambient-only.
pub const FOG_DENSITY_SCALE: f32 = 0.4;
pub const FOG_ALBEDO: f32 = 0.25;

/// What `hlconv atmosphere` resolves for Overland_Global_Sky (build 20773316).
const BUILTIN_POST: &str = r#"{
  "FilmSlope": 0.85, "FilmToe": 0.475, "FilmShoulder": 0.15,
  "BloomIntensity": 1.3, "BloomThreshold": -1.0, "VignetteIntensity": 0.4,
  "AutoExposureSpeedUp": 12.0, "AutoExposureSpeedDown": 6.0, "AutoExposureHighPercent": 98.3, "AutoExposureBias": 0.0,
  "AmbientOcclusionIntensity": 0.9, "AmbientOcclusionRadius": 200.0, "AmbientOcclusionBias": 2.0,
  "MotionBlurAmount": 0.2, "MotionBlurMax": 2.5,
  "ColorGainShadows": [1.1, 0.99, 1.043167, 1.0], "ColorSaturationMidtones": [1.1, 1.1, 1.1, 1.0],
  "ColorGainMidtones": [0.982568, 1.0, 0.998151, 1.0], "ColorCorrectionShadowsMax": 0.09,
  "SceneColorTint": [0.829792, 1.0, 0.879392, 1.0]
}"#;

pub(crate) const BUILTIN_CURVE: [[f32; 2]; 7] = [[-10.0, -7.0], [-5.5, -3.2], [-3.0, -2.3], [2.0, -1.8], [8.0, -1.75], [13.0, -0.5], [16.0, 2.5]];

impl Default for HlLook {
    fn default() -> Self {
        HlLook {
            sun: default(),
            sky_light: default(),
            atmosphere: default(),
            height_fog: default(),
            post: serde_json::from_str(BUILTIN_POST).unwrap_or_default(),
            auto_exposure_bias_curve: Some(BUILTIN_CURVE.to_vec()),
            source: None,
        }
    }
}

impl HlLook {
    /// `<level dir>/atmosphere.json`, else the built-in HL look.
    pub fn load(level_dir: &Path) -> Self {
        let file = level_dir.join("atmosphere.json");
        match std::fs::read_to_string(&file).map_err(anyhow::Error::from).and_then(|s| Ok(serde_json::from_str::<HlLook>(&s)?)) {
            Ok(mut l) => {
                if l.post.is_empty() {
                    l.post = HlLook::default().post;
                }
                l.source = Some(file);
                l
            }
            Err(e) => {
                if file.exists() {
                    warn!("render: {}: {e:#}; using the built-in HL look", file.display());
                }
                HlLook::default()
            }
        }
    }

    pub fn post_f(&self, key: &str) -> Option<f32> {
        self.post.get(key).and_then(Value::as_f64).map(|x| x as f32)
    }

    pub fn film(&self) -> Film {
        let d = Film::UE_DEFAULT;
        Film {
            slope: self.post_f("FilmSlope").unwrap_or(d.slope),
            toe: self.post_f("FilmToe").unwrap_or(d.toe),
            shoulder: self.post_f("FilmShoulder").unwrap_or(d.shoulder),
            black_clip: self.post_f("FilmBlackClip").unwrap_or(d.black_clip),
            white_clip: self.post_f("FilmWhiteClip").unwrap_or(d.white_clip),
        }
    }

    /// Scale of the atmosphere entity: UE's `AerialPespectiveViewDistanceScale`
    /// stretches aerial perspective distances; shrinking the planet by the same
    /// factor does exactly that (the sky itself is scale-invariant).
    pub fn aerial_scale(&self) -> f32 {
        dev_f("OPENHL_AERIAL_SCALE").unwrap_or(self.atmosphere.aerial_perspective_view_distance_scale).clamp(0.1, 100.0)
    }

    /// Scale on the height fog's single-scattering albedo (`OPENHL_FOG_ALBEDO`,
    /// default [`FOG_ALBEDO`]).
    pub fn fog_albedo_scale(&self) -> f32 {
        dev_f("OPENHL_FOG_ALBEDO").unwrap_or(FOG_ALBEDO).clamp(0.0, 1.0)
    }

    /// Height (glTF/Bevy y, metres) of UE world z `ue_cm`, for a level whose
    /// origin is at UE z `origin_z_cm`.
    pub fn y_of(ue_cm: f32, origin_z_cm: f32) -> f32 {
        (ue_cm - origin_z_cm) * 0.01
    }

    /// Bevy scattering medium: UE's sky atmosphere plus the exponential height
    /// fog as an extra near-ground scattering term (lit by the sun and the sky's
    /// multiple scattering, like HL's volumetric fog), in atmosphere units
    /// (= world metres × [`Self::aerial_scale`]). The atmosphere's ground sits at
    /// the fog base height, so the fog term peaks at p = 1.
    pub fn medium(&self) -> ScatteringMedium {
        self.medium_scaled(1.0, 1.0)
    }

    /// [`Self::medium`] with the height fog density and the Mie scattering scaled (the
    /// day/night rig's castle fog and `SkyAtmosphere_MieScatteringScale` curves).
    pub fn medium_scaled(&self, fog: f32, mie: f32) -> ScatteringMedium {
        self.medium_scaled_falloff(fog, mie, 1.0)
    }

    /// [`Self::medium_scaled`] with the height fog's falloff scaled too (HL's per-area
    /// `FogHeightFalloff` overrides, `render::ppv::areafog`).
    pub fn medium_scaled_falloff(&self, fog: f32, mie: f32, falloff: f32) -> ScatteringMedium {
        self.medium_full(fog, mie, falloff, 1.0)
    }

    /// [`Self::medium_scaled_falloff`] with HL's `Sky.ArtDirection.HeightFogContribution` as a ratio
    /// to the clear day's (1.0 [I]): UE scales the height fog's sky-atmosphere inscatter by it
    /// (`SkyAtmosphereCommon.ush` `SkyAtmosphereHeightFogContributionInscattering`), colour only, so
    /// here the fog's albedo takes it and absorption the rest (extinction unchanged).
    pub fn medium_full(&self, fog: f32, mie: f32, falloff: f32, contribution: f32) -> ScatteringMedium {
        let falloff = if falloff == 1.0 { self.height_fog.height_falloff } else { self.height_fog.height_falloff * falloff.max(1e-3) };
        let a = &self.atmosphere;
        let f = &self.height_fog;
        let top_m = a.atmosphere_height_km * 1000.0;
        let per_km = |c: [f32; 3], s: f32| Vec3::from(c) * s * 1e-3;
        let mut terms = vec![
            ScatteringTerm {
                absorption: Vec3::ZERO,
                scattering: per_km(a.rayleigh_scattering, a.rayleigh_scattering_scale),
                falloff: Falloff::Exponential { scale: a.rayleigh_exponential_distribution_km / a.atmosphere_height_km },
                phase: PhaseFunction::Rayleigh,
            },
            ScatteringTerm {
                absorption: per_km(a.mie_absorption, a.mie_absorption_scale),
                scattering: per_km(a.mie_scattering, a.mie_scattering_scale * mie.max(0.0)),
                falloff: Falloff::Exponential { scale: a.mie_exponential_distribution_km / a.atmosphere_height_km },
                phase: PhaseFunction::Mie { asymmetry: a.mie_anisotropy },
            },
            ScatteringTerm {
                absorption: per_km(a.other_absorption, a.other_absorption_scale),
                scattering: Vec3::ZERO,
                falloff: Falloff::Tent {
                    center: 1.0 - a.other_tent_tip_altitude_km / a.atmosphere_height_km,
                    width: 2.0 * a.other_tent_half_width_km / a.atmosphere_height_km,
                },
                phase: PhaseFunction::Isotropic,
            },
        ];
        let fog_mul = dev_f("OPENHL_FOG").unwrap_or(FOG_DENSITY_SCALE).max(0.0) * fog.max(0.0);
        if f.density * fog_mul > 0.0 && falloff > 0.0 {
            // UE: σ(z) = FogDensity/1000 per cm · 2^(−FogHeightFalloff/1000 · (z − FogHeight)), z in cm
            // → per metre: σ0 = density·0.1, halving every 10/falloff metres.
            let s = self.aerial_scale();
            let sigma0 = f.density * fog_mul * 0.1 * f.volumetric_extinction_scale / s;
            let scale_height = s / (falloff * 0.1 * std::f32::consts::LN_2);
            let albedo = Vec3::from(f.volumetric_albedo).clamp(Vec3::ZERO, Vec3::ONE) * self.fog_albedo_scale() * contribution.clamp(0.0, 1.0);
            terms.push(ScatteringTerm {
                absorption: Vec3::splat(sigma0) * (Vec3::ONE - albedo),
                scattering: Vec3::splat(sigma0) * albedo,
                falloff: Falloff::Exponential { scale: scale_height / top_m },
                phase: PhaseFunction::Mie { asymmetry: f.volumetric_scattering_distribution.clamp(-0.9, 0.9) },
            });
        }
        // The fog's scale height is ~0.7% of the atmosphere: sample the density
        // profile finely (60 km / 1024 ≈ 59 atmosphere-m ≈ 20 world-m, ~7 samples
        // per fog scale height). The phase axis needs far less: Bevy's own earth medium
        // uses 256, and the fill maps it non-linearly toward the forward/back peaks.
        // Non-square is safe since the vendored medium.rs indexing fix; 1024 x 1024
        // cost a 170 ms render-thread stall on every day/night fog step (render-30).
        ScatteringMedium::new(1024, 128, terms).with_label("hl_sky_atmosphere")
    }

    /// The atmosphere entity for a level whose origin is at UE z `origin_z_cm`
    /// (the caller spawns it and tags it for despawn), plus its own fresh
    /// `ScatteringMedium` handle — the caller (`world::spawn_tier_lights`) keeps a strong
    /// reference to every one ever created for the session, not just the bundle's own, so a
    /// later full world reload (a dungeon round trip) can't free one still momentarily
    /// referenced by the render world (see `world::AtmosphereMediaKeepAlive`).
    pub fn atmosphere_bundle(&self, media: &mut Assets<ScatteringMedium>, origin_z_cm: f32) -> (impl Bundle + use<>, Handle<ScatteringMedium>) {
        let a = &self.atmosphere;
        let s = self.aerial_scale();
        // Ground at the fog base (HL: the world base height, 128 m below the courtyard).
        let base_cm = self.height_fog.height_ue_cm.or(a.world_base_height_ue_cm).unwrap_or(origin_z_cm - 10_000.0);
        let ground_y = Self::y_of(base_cm, origin_z_cm).min(-1.0);
        let r = a.bottom_radius_km * 1000.0;
        let medium = media.add(if dev_f("OPENHL_EARTH").is_some() { ScatteringMedium::earth(256, 256) } else { self.medium() });
        info!(
            "render: HL atmosphere, ground at y {ground_y:.1} m, aerial perspective x{s}, fog density {} falloff {}",
            self.height_fog.density, self.height_fog.height_falloff
        );
        (
            (
                Name::new("HL sky atmosphere"),
                Atmosphere {
                    inner_radius: r,
                    outer_radius: r + a.atmosphere_height_km * 1000.0,
                    ground_albedo: Vec3::from(a.ground_albedo),
                    medium: medium.clone(),
                },
                SceneSky { sky_light_intensity: self.sky_light.intensity },
                Transform { translation: Vec3::new(0.0, ground_y - r / s, 0.0), scale: Vec3::splat(1.0 / s), ..default() },
            ),
            medium,
        )
    }

    /// UE's exposure compensation curve (x = average scene EV100, y = stops,
    /// target = 18% grey) in Bevy's auto-exposure terms (x = log2 of the metered
    /// luminance after the camera's exposure, target = 1.0).
    pub fn compensation_curve(&self) -> Option<AutoExposureCompensationCurve> {
        let keys = self.auto_exposure_bias_curve.as_ref().filter(|k| k.len() >= 2)?;
        hl_exposure_curve(keys, UE_MIN_EV100, UE_MAX_EV100)
    }
}

/// HL's AutoExposureMin/MaxBrightness defaults: UE 4.27 with the extended default luminance
/// range (HL's volumes set them in EV100: `-10` / `1` in the interiors, `-7` / `-1` in some caves),
/// so the global look adapts over EV100 -10..20.
pub const UE_MIN_EV100: f32 = -10.0;
pub const UE_MAX_EV100: f32 = 20.0;

/// UE 4.27 histogram eye adaptation in Bevy's auto exposure. UE clamps the *average* scene EV100
/// to [AutoExposureMinBrightness, AutoExposureMaxBrightness] before exposing for it, and adds the
/// AutoExposureBiasCurve (evaluated at the average, clamped at its end keys). Bevy exposes
/// `curve(avg) - avg`, so the clamp is folded into the curve: `curve'(avg) = curve(avg) + avg -
/// clamp(avg)`. The curve spans the whole metering range (`super::EXPOSURE_RANGE`) so Bevy's
/// lookup never clamps it. Keys are `[EV100, stops]`; target 18 % grey.
pub fn hl_exposure_curve(keys: &[[f32; 2]], min_ev100: f32, max_ev100: f32) -> Option<AutoExposureCompensationCurve> {
    if keys.is_empty() {
        return None;
    }
    let (lo, hi) = (*super::EXPOSURE_RANGE.start(), *super::EXPOSURE_RANGE.end());
    const N: usize = 256;
    let pts: Vec<Vec2> = (0..=N)
        .map(|i| {
            let x = lo + (hi - lo) * i as f32 / N as f32;
            Vec2::new(x, hl_exposure_curve_at(keys, min_ev100, max_ev100, x))
        })
        .collect();
    AutoExposureCompensationCurve::from_curve(LinearSpline::new(pts)).ok()
}

/// UE's bias curve at `ev` (EV100; flat past the end keys).
pub fn bias_curve_at(keys: &[[f32; 2]], ev: f32) -> f32 {
    let Some(first) = keys.first() else { return 0.0 };
    if ev <= first[0] {
        return first[1];
    }
    for w in keys.windows(2) {
        if ev <= w[1][0] {
            let t = (ev - w[0][0]) / (w[1][0] - w[0][0]).max(1e-6);
            return w[0][1] + (w[1][1] - w[0][1]) * t;
        }
    }
    keys[keys.len() - 1][1]
}

/// [`hl_exposure_curve`]'s value at Bevy's metered log2 luminance `x`.
///
/// `x` is Bevy's raw reading; the curve is baked against the true average `meter::meter_unbias(x)`
/// (Bevy's decode bias, `OPENHL_METER_DEBIAS=0` = off): Bevy exposes `value - x`, which is then
/// `curve(true) - true` as in UE. The bias curve and the Min/MaxBrightness clamp read EV100 on
/// their own axes (`meter::Ev100Cal`, `OPENHL_EV100_CAL`).
pub fn hl_exposure_curve_at(keys: &[[f32; 2]], min_ev100: f32, max_ev100: f32, x: f32) -> f32 {
    let (min_ev, max_ev) = (min_ev100.min(max_ev100), max_ev100.max(min_ev100));
    let xt = super::meter::meter_unbias(x);
    let ev = xt + ue_ev100_offset();
    let evc = xt + ue_clamp_ev100_offset();
    bias_curve_at(keys, ev) + 0.18f32.log2() + (evc - evc.clamp(min_ev, max_ev)) + (x - xt)
}

/// UE `WhiteTemp` (the temperature the image is balanced for; 6500 = none) → Bevy
/// white-balance (temperature, tint) deltas.
pub fn white_temp_shift(wt: f32) -> (f32, f32) {
    if (wt - 6500.0).abs() <= 1.0 {
        return (0.0, 0.0);
    }
    let k = crate::world::light_units::kelvin_rgb(wt);
    let (dx, dy, _) = chroma_shift([1.0 / k[0], 1.0 / k[1], 1.0 / k[2]]);
    (dx, -dy)
}

/// UE scene EV100 of a pixel = log2(Bevy metered luminance) + this, on the axis HL's exposure
/// bias curve is read on.
///
/// Our lights are scaled by `EXPOSURE_GAIN` and Bevy's camera multiplies by 1/(1.2·2^EV100), so
/// L (UE units) = metered · 1.2·2^EV100 / gain. UE 4.27: EV100 = log2(L / 0.18 / LuminanceMax),
/// LuminanceMax = 0.78 / LensAttenuation 0.65 = 1.2 (`meter`); before 2026-10-13 the photographic
/// log2(8 L) (0.79 stop higher; `OPENHL_EV100_CAL=photo`).
pub fn ue_ev100_offset() -> f32 {
    metered_to_ue_log2() + super::meter::curve_log2_offset(super::meter::ev100_cal())
}

/// As [`ue_ev100_offset`], on the AutoExposureMin/MaxBrightness clamp's axis (`meter::Ev100Cal`).
pub fn ue_clamp_ev100_offset() -> f32 {
    metered_to_ue_log2() + super::meter::clamp_log2_offset(super::meter::ev100_cal())
}

/// log2(UE scene luminance) − log2(Bevy metered luminance).
fn metered_to_ue_log2() -> f32 {
    let gain = crate::world::light_units::EXPOSURE_GAIN;
    -gain.log2() + 1.2f32.log2() + super::DEFAULT_EV100
}

/// Dev A/B overrides (`OPENHL_FOG` density multiplier, `OPENHL_AERIAL_SCALE`,
/// `OPENHL_SKYLIGHT` environment light multiplier).
pub(crate) fn dev_f(var: &str) -> Option<f32> {
    std::env::var(var).ok().and_then(|v| v.trim().parse().ok())
}

/// CIE xy shift of white multiplied by `rgb` (linear sRGB), and its luminance change in stops.
fn chroma_shift(rgb: [f32; 3]) -> (f32, f32, f32) {
    let xyz = |c: [f32; 3]| {
        [
            0.4124 * c[0] + 0.3576 * c[1] + 0.1805 * c[2],
            0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2],
            0.0193 * c[0] + 0.1192 * c[1] + 0.9505 * c[2],
        ]
    };
    let xy = |v: [f32; 3]| {
        let s = (v[0] + v[1] + v[2]).max(1e-6);
        (v[0] / s, v[1] / s)
    };
    let w = xyz([1.0; 3]);
    let t = xyz(rgb);
    let (wx, wy) = xy(w);
    let (tx, ty) = xy(t);
    (tx - wx, ty - wy, (t[1] / w[1]).max(1e-6).log2())
}

/// On the level's atmosphere entity: what cameras need from the scene's sky.
#[derive(Component, Clone, Copy, Debug)]
pub struct SceneSky {
    /// UE SkyLight intensity (scales the atmosphere's environment lighting).
    pub sky_light_intensity: f32,
}

/// Beside [`SceneSky`] on a sky spawned by a separate world's tier (`rt/worlds/<key>`, a dungeon
/// whose own data brings an atmosphere): `render::apply_cameras` only lets a sky of the current kind
/// of world drive the camera (dungeon sky pass, 2026-10-16).
#[derive(Component, Clone, Copy, Debug, Default)]
pub struct SeparateWorldSky;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_tint_is_green() {
        let (dx, dy, _) = chroma_shift([0.829792, 1.0, 0.879392]);
        assert!(dy > 0.005 && dx < 0.0, "{dx} {dy}");
    }

    /// HL's volume clamps (interiors -10 / 1, caves -7 / -1, a fixed -1 / -1) all build a valid
    /// (monotonic-x, continuous) Bevy curve over the whole metering range.
    #[test]
    fn exposure_clamps_build_curves() {
        for (lo, hi) in [(UE_MIN_EV100, UE_MAX_EV100), (-10.0, 1.0), (-7.0, -1.0), (-1.0, -1.0), (2.0, -3.0)] {
            assert!(hl_exposure_curve(&BUILTIN_CURVE, lo, hi).is_some(), "{lo} {hi}");
        }
    }

    #[test]
    fn builtin_look_parses() {
        let l = HlLook::default();
        assert_eq!(l.film().slope, 0.85);
        assert!(l.compensation_curve().is_some());
        assert!(l.medium().terms.len() == 4);
    }

    #[test]
    fn falloff_one_is_medium_scaled() {
        let l = HlLook::default();
        let terms = |m: ScatteringMedium| {
            m.terms
                .iter()
                .map(|t| {
                    let f = match t.falloff {
                        Falloff::Exponential { scale } => format!("e{scale}"),
                        Falloff::Tent { center, width } => format!("t{center},{width}"),
                        _ => "o".to_owned(),
                    };
                    format!("{:?}{:?}{f}", t.absorption, t.scattering)
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(terms(l.medium_scaled_falloff(0.7, 1.3, 1.0)), terms(l.medium_scaled(0.7, 1.3)));
        assert_ne!(terms(l.medium_scaled_falloff(0.7, 1.3, 2.0)), terms(l.medium_scaled(0.7, 1.3)));
    }

    /// HL `HeightFogContribution` (overcast-2 item 4): the fog term keeps its extinction, its
    /// scattering (the sky-coloured inscatter) scales by the contribution; the rest is untouched.
    #[test]
    fn fog_contribution_scales_colour_not_extinction() {
        let l = HlLook::default();
        let (a, b) = (l.medium_full(1.0, 1.0, 1.0, 1.0), l.medium_full(1.0, 1.0, 1.0, 0.5));
        assert_eq!(a.terms.len(), 4);
        for (x, y) in a.terms.iter().zip(&b.terms).take(3) {
            assert_eq!((x.absorption, x.scattering), (y.absorption, y.scattering));
        }
        let (fa, fb) = (&a.terms[3], &b.terms[3]);
        assert!(((fa.absorption + fa.scattering) - (fb.absorption + fb.scattering)).abs().max_element() < 1e-9);
        assert!((fb.scattering - fa.scattering * 0.5).abs().max_element() < 1e-9);
    }
}
