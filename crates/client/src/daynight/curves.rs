//! HL's day/night data: the DayNight plugin's curves (UE `FRichCurve`s) and the
//! Overland rig's parameters, as read from the install by [`super::extract`].
//!
//! `daynight.json` (written by `openhl assets daynight`, or automatically on the first
//! run with the install available) lives in `%LOCALAPPDATA%\OpenHL\cache\<build>\daynight\`;
//! without it the built-in copy (`builtin.json`, the same extraction from build
//! 20773316) is used.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Interp {
    #[default]
    Cubic,
    Linear,
    Constant,
}

/// One `FRichCurveKey`: time, value, arrive / leave tangents (value per time unit;
/// HL's day/night curves are all unweighted), interpolation to the next key.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct Key(pub f32, pub f32, pub f32, pub f32, pub Interp);

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Curve {
    /// The UE asset it came from.
    #[serde(default)]
    pub asset: String,
    pub keys: Vec<Key>,
}

impl Curve {
    /// UE `FRichCurve::Eval` for unweighted keys: constant extrapolation, cubic
    /// Hermite (Bezier with control points at ±tangent·dt/3) between keys.
    pub fn eval(&self, t: f32) -> f32 {
        let k = &self.keys;
        match k.len() {
            0 => 0.0,
            1 => k[0].1,
            _ => {
                if t <= k[0].0 {
                    return k[0].1;
                }
                let last = k[k.len() - 1];
                if t >= last.0 {
                    return last.1;
                }
                let i = k.partition_point(|x| x.0 <= t).saturating_sub(1).min(k.len() - 2);
                let (a, b) = (k[i], k[i + 1]);
                let dt = b.0 - a.0;
                if dt <= 1e-6 {
                    return b.1;
                }
                let s = (t - a.0) / dt;
                match a.4 {
                    Interp::Constant => a.1,
                    Interp::Linear => a.1 + (b.1 - a.1) * s,
                    Interp::Cubic => {
                        let (p0, p3) = (a.1, b.1);
                        let p1 = p0 + a.3 * dt / 3.0;
                        let p2 = p3 - b.2 * dt / 3.0;
                        let u = 1.0 - s;
                        u * u * u * p0 + 3.0 * u * u * s * p1 + 3.0 * u * s * s * p2 + s * s * s * p3
                    }
                }
            }
        }
    }
}

/// Everything the cycle reads from HL (see the module docs for where it comes from).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct DayNightData {
    /// Build the data was read from.
    pub build: String,
    /// `DA_Overland_Ephemeris_Basis.TopographicObserver`.
    pub latitude_deg: f32,
    pub azimuth_offset_deg: f32,
    /// `DA_DayLightRig_Overland.Sun.DirectionalLight` (UE lux, K).
    pub sun_lux: f32,
    pub sun_temperature_k: f32,
    /// `DA_NightLightRig_Overland.FullMoon.DirectionalLight` (UE lux, sRGB colour, K).
    pub moon_lux: f32,
    pub moon_color: [f32; 3],
    pub moon_temperature_k: f32,
    /// `DA_LightingDefaults_Overland` custom blendables: StarsBrightness, MilkywayBrightness,
    /// MoonDiskBrightness, SunDiskBrightness, PlanetScale.
    pub blendables: BTreeMap<String, f32>,
    /// `DA_TimeSourceSlotSetup_Overland.SlotTimes`: name → minutes after midnight.
    pub slots: BTreeMap<String, f32>,
    /// Role → curve (see [`Role`]).
    pub curves: BTreeMap<String, Curve>,
}

impl Default for DayNightData {
    fn default() -> Self {
        DayNightData {
            build: String::new(),
            latitude_deg: 40.0,
            azimuth_offset_deg: -30.0,
            sun_lux: 100_000.0,
            sun_temperature_k: 5500.0,
            moon_lux: 1.0,
            moon_color: [192.0 / 255.0, 226.0 / 255.0, 1.0],
            moon_temperature_k: 8000.0,
            blendables: BTreeMap::new(),
            slots: BTreeMap::new(),
            curves: BTreeMap::new(),
        }
    }
}

/// The curves the cycle uses: (role, asset, what x is).
pub const CURVES: &[(&str, &str)] = &[
    // x = sun altitude (deg). DA_DayLightRig_Overland AltitudeMods (Multiply on the sun's 100 klux).
    ("sun_intensity", "/DayNight/LightRig/C_SunLight_Altitude_Directionallight_Intensity"),
    // x = hour of day. DA_DayLightRig_Overland TimeMods: sun colour temperature.
    ("sun_temperature", "/DayNight/LightRig/C_NormalizedTime_Directionallight_temperature1"),
    // x = sun altitude. DA_DayNightLightRig_Overland: SkyLight intensity.
    ("sky_light", "/DayNight/LightRig/C_SunLight_Altitude_SkyLightIntensity_AtmosphereProbe2"),
    // x = sun altitude. DA_DayNightLightRig_Overland: SkyAtmosphere MieScatteringScale.
    ("mie_scale", "/DayNight/LightRig/C_SunLight_Altitude_SkyLightIntensity_Atmosphere_MieScale"),
    // x = sun altitude → −1 (night rig) .. 1 (day rig): the day/night lerp.
    ("day_night", "/DayNight/C_Sun_Altitude_DayNight"),
    // x = sun altitude: stars / Milky Way strength.
    ("night_sky", "/DayNight/C_Sun_Altitude_NightSkyStrength"),
    // x = moon altitude: apparent size of the moon disk.
    ("moon_illusion", "/DayNight/Moon/C_DayNight_MoonIllusion"),
    // x = scene EV100 → exposure compensation (stops), HL's Overland curve.
    ("exposure", "/DayNight/ReferenceLightRig/UberExposure/C_UberExposure_CompensationCurve_DayNight_Overland"),
    // x = scene EV100 (BP_DayNightIndoorOutdoor_4Way_PP's exposure-driven grading).
    ("white_balance", "/DayNight/ReferenceLightRig/ColorGrading/C_Whitebalance_Exposure"),
    ("tint", "/DayNight/ReferenceLightRig/ColorGrading/C_Tint_Exposure"),
    ("saturation", "/DayNight/ReferenceLightRig/ColorGrading/C_Saturation_Exposure"),
    // x = sun altitude: the castle's (HW) height-fog density and the Overland night floor.
    ("fog_density", "/Game/Environment/Lighting/Local_Global_Overrides/C_HW_ExpHeightFog_FogDensity"),
    ("fog_night_floor", "/DayNight/LightRig/C_SunAltitude_NightAtmFogIntensityMod"),
];

impl DayNightData {
    /// A role's curve (a flat 0 curve when missing).
    pub fn curve(&self, role: &str) -> &Curve {
        static EMPTY: Curve = Curve { asset: String::new(), keys: Vec::new() };
        self.curves.get(role).unwrap_or(&EMPTY)
    }

    pub fn eval(&self, role: &str, x: f32) -> f32 {
        self.curve(role).eval(x)
    }

    pub fn blendable(&self, name: &str, default: f32) -> f32 {
        self.blendables.get(name).copied().unwrap_or(default)
    }

    /// The built-in copy (the extraction from build 20773316).
    pub fn builtin() -> Self {
        serde_json::from_str(include_str!("builtin.json")).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eval_matches_keys_and_extrapolates() {
        let c = Curve { asset: String::new(), keys: vec![Key(0.0, 1.0, 0.0, 0.0, Interp::Cubic), Key(10.0, 3.0, 0.0, 0.0, Interp::Linear)] };
        assert_eq!(c.eval(-5.0), 1.0);
        assert_eq!(c.eval(20.0), 3.0);
        assert!((c.eval(5.0) - 2.0).abs() < 1e-5, "{}", c.eval(5.0));
        let l = Curve { asset: String::new(), keys: vec![Key(0.0, 0.0, 0.0, 0.0, Interp::Linear), Key(4.0, 8.0, 0.0, 0.0, Interp::Linear)] };
        assert_eq!(l.eval(1.0), 2.0);
    }

    #[test]
    fn builtin_has_every_curve() {
        let d = DayNightData::builtin();
        for (role, _) in CURVES {
            assert!(!d.curve(role).keys.is_empty(), "{role}");
        }
        // HL: the sun at the horizon is 0.312 of its 100 klux, full above 20°.
        assert!((d.eval("sun_intensity", 0.0) - 0.312).abs() < 1e-3);
        assert!((d.eval("sun_intensity", 30.0) - 1.0).abs() < 1e-3);
        assert_eq!(d.latitude_deg, 40.0);
    }
}
