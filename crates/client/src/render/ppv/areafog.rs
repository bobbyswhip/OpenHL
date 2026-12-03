//! HL's per-area global lighting (audit item #3, docs/research/missed-details.md): the
//! `BlendableGlobalLightingVolume` family blended for the camera like the post-process volumes.
//!
//! HL's global light rig (`GlobalLightingMaster[WithClouds]`, `DA_LightingDefaults_Overland`)
//! drives the sun, sky light, sky atmosphere and exponential height fog components. Volumes
//! override them per area, weighted by the same blend domains and `BlendRadius` falloff as
//! post-process volumes, in priority order:
//! - `BlendableGlobalLightingVolume` → a blendable (`GlobalLightingBlendableFull`, `…ExpHeightFog`,
//!   `…SkyAtmosphere`, `…SkyLight`, `…DirectionalLight`) → parameter objects
//!   (`ExpHeightFogParamsOverrideFull`, `SkyAtmosphereParamsOverrideFull`, `SkyLightParamsOverride*`,
//!   `DirectionalLightParamsOverrideFull`): `Parameters.<Group>.bOverride_X` + `X` (set);
//!   `*ParamsRelative*` objects hold `<Group>.X = {Mode: Set|Add|Multiply, Value}`.
//! - `BlendableGlobalLightingVolumeFog`: the fog overrides inline on the volume (`Basic`,
//!   `Volumetric`, ... groups with `bOverride_X`).
//! - `BlendableGlobalLightingVolumeFogRelative`: inline relative adjustments of the fog.
//!
//! Keys are `<component>.<group>.<property>` (`Fog.Basic.FogDensity`, `Sky.Scattering.MieScatteringScale`,
//! `SkyLight.Basic.Intensity`, `Dir.Basic.Intensity`). Extraction: `openhl assets ppvolumes`
//! also writes `<cache>\<build>\look\globallighting.json` ([`DATA_VERSION`]), or in the background
//! on the first launch.
//!
//! Runtime ([`AreaLighting`]): 10× a second, the volumes are blended on top of the level look's base
//! values and reduced to the ratios the renderer can apply: height-fog density and falloff, Mie
//! scattering (the atmosphere medium, `render::apply_medium`) and the sky light intensity
//! (`render::apply_sky_state`). `OPENHL_AREA_LIGHTING=0` = off.
//!
//! Where a volume takes the height fog's colour off the sky (`Sky.ArtDirection.HeightFogContribution`
//! < 1, the Forbidden Forest), that share of the fog is drawn outdoors in HL's own
//! `FogInscatteringColor` by `super::heightfog` ([`OwnFog`]) instead of the sky-lit medium.
//!
//! Not applied yet (logged by `describe`): see [`PENDING`]; cloud presets.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use bevy::prelude::*;
use serde::{Deserialize, Serialize};

use super::{BlendContext, PpVal, PpVolume};

pub const DATA_FILE: &str = "globallighting.json";
/// Bump when [`GlData`] or what the extraction resolves changes (a stale file re-extracts).
/// v4: vault template levels' volumes placed once per vault instance (world index v20).
/// v5 (forest-mood): struct defaults for `Dir.Advanced.CloudShadowMinMax` and
/// `Fog.VolumetricNoise.NoiseMaxFactor`, so the volumes that override them at the default
/// (`BlendableGlobalLightingVolume_ForestClouds`) are kept.
pub const DATA_VERSION: u32 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    Set,
    Add,
    Mul,
}

/// One parameter adjustment of a volume.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GlOp {
    pub key: String,
    pub mode: Mode,
    pub value: PpVal,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GlVolume {
    /// Placement, priority, radius, weight and blend domains (its `settings` stay empty).
    #[serde(flatten)]
    pub vol: PpVolume,
    pub ops: Vec<GlOp>,
    /// `EGlobalLightingFogZMode` (`CameraZ`, `WorldBase`; absent = default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fog_z_mode: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct GlData {
    pub version: u32,
    pub build: String,
    pub volumes: Vec<GlVolume>,
    pub curves: BTreeMap<String, Vec<[f32; 2]>>,
    #[serde(default)]
    pub notes: Vec<String>,
}

/// UE 4.27 component defaults for an overridden key whose value the package left at the struct
/// default (UE serializes only deltas). HL's parameter structs aren't in the kit's sources; their
/// defaults are taken to be the components' [I]: e.g. HS_AY serializes `FogDensity 0.0` (so 0 is
/// not the default) and SlytherinDungeon overrides `FogDensity` with no value.
pub fn struct_default(key: &str) -> Option<PpVal> {
    let prop = key.rsplit('.').next().unwrap_or(key);
    let comp = key.split('.').next().unwrap_or("");
    Some(match (comp, prop) {
        ("Fog", "FogDensity") => PpVal::F(0.02),
        ("Fog", "FogHeightFalloff") => PpVal::F(0.2),
        ("Fog", "FogMaxOpacity") => PpVal::F(1.0),
        ("Fog", "StartDistance" | "FogCutoffDistance" | "ZOffset" | "FogHeightOffset") => PpVal::F(0.0),
        ("Fog", "FogInscatteringColor") => PpVal::V([0.447, 0.638, 1.0, 1.0]),
        ("Fog", "FogInscatteringIntensity" | "DirectionalInscatteringIntensity") => PpVal::F(1.0),
        ("Fog", "DirectionalInscatteringExponent") => PpVal::F(4.0),
        ("Fog", "DirectionalInscatteringColor") => PpVal::V([0.25, 0.25, 0.125, 1.0]),
        ("Fog", "VolumetricFogScatteringDistribution") => PpVal::F(0.2),
        ("Fog", "VolumetricFogAlbedo") => PpVal::V([1.0; 4]),
        ("Fog", "VolumetricFogEmissive") => PpVal::V([0.0; 4]),
        ("Fog", "VolumetricFogExtinctionScale") => PpVal::F(1.0),
        ("Fog", "VolumetricFogDistance") => PpVal::F(volumetric_fog_distance_cm()),
        ("Sky", "MieScatteringScale") => PpVal::F(0.003996),
        ("Sky", "RayleighScatteringScale") => PpVal::F(0.0331),
        ("Sky", "MieAnisotropy") => PpVal::F(0.8),
        ("Sky", "MultiScatteringFactor") => PpVal::F(1.0),
        ("Sky", "HeightFogContribution") => PpVal::F(1.0),
        ("SkyLight", "Intensity" | "IndirectLightingIntensity" | "VolumetricScatteringIntensity") => PpVal::F(1.0),
        ("SkyLight", "LightColor") => PpVal::V([1.0; 4]),
        ("Dir" | "Dir2", "Intensity") => PpVal::F(10.0),
        ("Dir" | "Dir2", "VolumetricScatteringIntensity") => PpVal::F(1.0),
        ("Dir" | "Dir2", "LightColor") => PpVal::V([1.0; 4]),
        // HL's `FDirectionalLightAdvancedParameters::CloudShadowMinMax` (`FVector2D`): taken as
        // zero-filled [I]. Not relied on in build 20773316: every volume that overrides it
        // serializes a value (the forest's `ForestClouds` (0, 0) for sun and moon, the viaduct
        // entrance (0, 0), HN_AM (1, 1), the overcast blendable (0.05, 0.7)); before v5 the
        // `FVector2D` was not converted at all and those volumes were dropped.
        ("Dir" | "Dir2", "CloudShadowMinMax") => PpVal::V([0.0, 0.0, 0.0, 0.0]),
        // HL's `VolumetricNoise.NoiseMaxFactor` [I]: the lerp's upper end (`MaterialSetupCS`:
        // `lerp(NoiseMin, NoiseMax, smoothstep(...))`); the volumes that set `NoiseMinFactor`
        // (0.3-0.75) leave it at the default, so the noise can only thin the fog.
        ("Fog", "NoiseMaxFactor") => PpVal::F(1.0),
        (_, p) if p.starts_with('b') && p.chars().nth(1).is_some_and(char::is_uppercase) => PpVal::F(0.0),
        _ => return None,
    })
}

/// HL's `FExpHeightFogVolumetricParameters::VolumetricFogDistance` default: **50 000 cm (500 m)**,
/// not UE's 6000. Read from the kit's `UE4Editor-GlobalLightRig.dll` (RC33): the struct's
/// constructor writes `0x47435000` (50000.0) at the property's reflected offset 0x20, and the
/// Overland rig (`DA_LightingDefaults_Overland` `ExpHeightFogParameters.Volumetric`) does not
/// override it, so the Overland froxel fog reaches 500 m. The rooms that set it shorten it
/// (Ollivanders 500, Potions 3500, HN_BG 1500, Gryffindor 6000). It is the ground-fog cards'
/// draw distance and slice fade (`render::groundfog`). `OPENHL_HL_VOLFOG_DISTANCE=0` = the RC32
/// value (UE's 6000 cm).
pub fn volumetric_fog_distance_cm() -> f32 {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let hl = *V.get_or_init(|| !std::env::var("OPENHL_HL_VOLFOG_DISTANCE").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off")));
    if hl { HL_VOLUMETRIC_FOG_DISTANCE_CM } else { 6000.0 }
}

pub const HL_VOLUMETRIC_FOG_DISTANCE_CM: f32 = 50_000.0;

/// The base values the volumes blend over: the level look (HL's master components), plus the
/// component defaults of every key the renderer reads that the look doesn't carry.
pub fn base_values(look: &crate::render::HlLook) -> BTreeMap<String, PpVal> {
    let f = &look.height_fog;
    let a3 = |c: [f32; 3]| PpVal::V([c[0], c[1], c[2], 1.0]);
    let kv = [
        ("Fog.Basic.FogDensity", PpVal::F(f.density)),
        ("Fog.Basic.FogHeightFalloff", PpVal::F(f.height_falloff)),
        ("Fog.Basic.ZOffset", PpVal::F(0.0)),
        // Overland_Global_Sky's exponential fog has black inscattering colours (render/sky.rs).
        ("Fog.Basic.FogInscatteringColor", PpVal::V([0.0, 0.0, 0.0, 1.0])),
        ("Fog.Basic.FogInscatteringIntensity", PpVal::F(1.0)),
        // UE `FExponentialHeightFogData` defaults of the second layer (density 0 = no layer); set
        // here so the first layer's struct defaults never apply to it.
        ("Fog.Second.FogDensity", PpVal::F(0.0)),
        ("Fog.Second.FogHeightFalloff", PpVal::F(0.2)),
        ("Fog.Second.FogHeightOffset", PpVal::F(0.0)),
        ("Fog.Volumetric.bVolumetricFog", PpVal::F(f.volumetric as u8 as f32)),
        ("Fog.Volumetric.VolumetricFogExtinctionScale", PpVal::F(f.volumetric_extinction_scale)),
        ("Fog.Volumetric.VolumetricFogAlbedo", a3(f.volumetric_albedo)),
        ("Fog.Volumetric.VolumetricFogEmissive", PpVal::V([0.0, 0.0, 0.0, 1.0])),
        ("Fog.Volumetric.VolumetricFogScatteringDistribution", PpVal::F(f.volumetric_scattering_distribution)),
        ("Fog.Volumetric.VolumetricFogDistance", PpVal::F(volumetric_fog_distance_cm())),
        // HL's near fade (`VolumetricFogHeightFogNearDistance`): 0, 0 = none.
        ("Fog.Volumetric.VolumetricFogHeightFogNearStartDistance", PpVal::F(0.0)),
        ("Fog.Volumetric.VolumetricFogHeightFogNearFullDistance", PpVal::F(0.0)),
        ("Sky.Scattering.MieScatteringScale", PpVal::F(look.atmosphere.mie_scattering_scale)),
        ("Sky.Scattering.RayleighScatteringScale", PpVal::F(look.atmosphere.rayleigh_scattering_scale)),
        ("Sky.ArtDirection.SkyLuminanceFactorIntensity", PpVal::F(1.0)),
        // The height fog's colour comes from the sky atmosphere (render/sky.rs) unless an area
        // volume takes it off (the Forbidden Forest: 0) — see [`OwnFog`].
        ("Sky.ArtDirection.HeightFogContribution", PpVal::F(1.0)),
        ("Fog.Basic.FogMaxOpacity", PpVal::F(look.height_fog.max_opacity)),
        ("SkyLight.Basic.Intensity", PpVal::F(look.sky_light.intensity)),
        ("SkyLight.Basic.IndirectLightingIntensity", PpVal::F(1.0)),
        ("SkyLight.Basic.LightColor", PpVal::V([1.0; 4])),
        ("Dir.Basic.Off", PpVal::F(0.0)),
        ("Dir.Basic.bPseudoLight", PpVal::F(0.0)),
        ("Dir.Basic.VolumetricScatteringIntensity", PpVal::F(1.0)),
        ("Dir2.Basic.Off", PpVal::F(0.0)),
        ("Dir2.Basic.bPseudoLight", PpVal::F(0.0)),
        ("Dir2.Basic.VolumetricScatteringIntensity", PpVal::F(1.0)),
        // The sun's cloud light function remap with no override (`weather::lighting`
        // `CLEAR_CLOUD_SHADOW_MIN_MAX`); the overcast blendable's (0.05, 0.7) lerps in by the
        // Overcast domain, as `weather::lighting::cloud_shadow_min_max` does.
        ("Dir.Advanced.CloudShadowMinMax", PpVal::V([0.0, 1.0, 0.0, 0.0])),
        ("Dir2.Advanced.CloudShadowMinMax", PpVal::V([0.0, 1.0, 0.0, 0.0])),
        // HL's exponential fog has no directional in-scatter unless a volume sets one (the
        // Overland rig's colour is not in the look: none drawn by default).
        ("Fog.DirectionalInscattering.DirectionalInscatteringColor", PpVal::V([0.0, 0.0, 0.0, 1.0])),
        ("Fog.DirectionalInscattering.DirectionalInscatteringIntensity", PpVal::F(1.0)),
        // HL's `GradientNoise3D` density noise: off (min 1 = uniform) until a volume sets
        // `NoiseMinFactor` and a tiling size (0 = unknown, no noise).
        ("Fog.VolumetricNoise.NoiseMinFactor", PpVal::F(1.0)),
        ("Fog.VolumetricNoise.NoiseMaxFactor", PpVal::F(1.0)),
        ("Fog.VolumetricNoise.NoiseTilingSize", PpVal::F(0.0)),
        ("Fog.VolumetricNoise.AddWindVelocity", PpVal::V([0.0, 0.0, 0.0, 0.0])),
    ];
    kv.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()
}

/// One key per property: the `*ParamsOverrideFull` blendables name the volumetric group
/// `VolumetricFog`, the inline fog volumes `Volumetric` (the same `FExponentialHeightFog` fields).
pub fn canonical_key(k: &str) -> String {
    match k.strip_prefix("Fog.VolumetricFog.") {
        Some(rest) => format!("Fog.Volumetric.{rest}"),
        None => k.to_owned(),
    }
}

fn lerp(a: &PpVal, b: &PpVal, w: f32) -> PpVal {
    match (a, b) {
        (PpVal::F(a), PpVal::F(b)) => PpVal::F(a + (b - a) * w),
        (PpVal::V(a), PpVal::V(b)) => PpVal::V([0, 1, 2, 3].map(|i| a[i] + (b[i] - a[i]) * w)),
        (PpVal::F(a), PpVal::V(b)) => PpVal::V(b.map(|x| a + (x - a) * w)),
        _ if w >= 0.5 => b.clone(),
        _ => a.clone(),
    }
}

/// A UE `bool` property (`b` + capital: `Dir.Basic.bPseudoLight`, `Fog.Volumetric.bVolumetricFog`).
pub fn is_bool_key(key: &str) -> bool {
    let p = key.rsplit('.').next().unwrap_or(key);
    p.starts_with('b') && p.chars().nth(1).is_some_and(char::is_uppercase)
}

/// `OPENHL_HL_BOOL_BLEND=0`: RC32's blend of bools (lerped as numbers through the whole stack, then
/// read at ≥ ½) instead of HL's per-volume step.
fn hl_bool_blend() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_HL_BOOL_BLEND").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off")))
}

fn apply(cur: &PpVal, op: &GlOp) -> PpVal {
    let f = |x: f32, y: f32| match op.mode {
        Mode::Set => y,
        Mode::Add => x + y,
        Mode::Mul => x * y,
    };
    match (cur, &op.value) {
        (PpVal::F(x), PpVal::F(y)) => PpVal::F(f(*x, *y)),
        (PpVal::V(x), PpVal::V(y)) => PpVal::V([0, 1, 2, 3].map(|i| f(x[i], y[i]))),
        (PpVal::V(x), PpVal::F(y)) => PpVal::V(x.map(|x| f(x, *y))),
        _ => op.value.clone(),
    }
}

impl GlData {
    /// [`canonical_key`] on every adjustment (at extraction and on load).
    pub fn canonicalize(&mut self) {
        for o in self.volumes.iter_mut().flat_map(|v| v.ops.iter_mut()) {
            if o.key.starts_with("Fog.VolumetricFog.") {
                o.key = canonical_key(&o.key);
            }
        }
    }

    /// HL's `EGlobalLightingFogZMode` of the highest-priority volume weighing at least ½ that
    /// sets one, with that volume's centre height (UE cm).
    pub fn fog_z_mode(&self, cam_ue: Option<[f64; 3]>, cx: &BlendContext) -> Option<(&str, Option<f64>)> {
        self.volumes
            .iter()
            .filter_map(|v| Some((v, v.fog_z_mode.as_deref()?)))
            .filter_map(|(v, m)| Some((v.vol.priority, v.vol.weight(cam_ue, cx, &self.curves)?, m, v)))
            .filter(|(_, w, ..)| *w >= 0.5)
            .max_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, _, m, v)| (m, v.vol.bounds.as_ref().map(|b| b.center[2])))
    }

    /// Blends every weighted volume over `base` in priority order (UE blendable order: each
    /// adjusted property moves toward its adjusted value by the volume's weight).
    pub fn blend(&self, base: &BTreeMap<String, PpVal>, cam_ue: Option<[f64; 3]>, cx: &BlendContext) -> BTreeMap<String, PpVal> {
        let mut out = base.clone();
        let mut order: Vec<(f32, f32, &GlVolume)> = self
            .volumes
            .iter()
            .filter(|v| !v.ops.is_empty())
            .filter_map(|v| Some((v.vol.priority, v.vol.weight(cam_ue, cx, &self.curves)?, v)))
            .filter(|(_, w, _)| *w > 0.0)
            .collect();
        order.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (_, w, v) in order {
            for op in &v.ops {
                let Some(cur) = out.get(&op.key).cloned().or_else(|| struct_default(&op.key)) else {
                    if op.mode == Mode::Set && w >= 0.5 {
                        out.insert(op.key.clone(), op.value.clone());
                    }
                    continue;
                };
                let target = apply(&cur, op);
                // HL's parameter `Lerp`s (`FDirectionalLightBasicParameters::Lerp` in the kit's
                // GlobalLightRig.dll): a bool takes the volume's value once that volume's weight
                // reaches ½ (`comiss t, 0.5` + `cmovae`), per volume in priority order.
                let v = if hl_bool_blend() && is_bool_key(&op.key) { if w >= 0.5 { target } else { cur } } else { lerp(&cur, &target, w) };
                out.insert(op.key.clone(), v);
            }
        }
        out
    }

    /// The named domains volumes raise are post-process ones; global lighting reads them too.
    pub fn describe(&self) -> String {
        let mut keys: BTreeMap<&str, usize> = BTreeMap::new();
        for v in &self.volumes {
            for o in &v.ops {
                *keys.entry(o.key.as_str()).or_default() += 1;
            }
        }
        let bounded = self.volumes.iter().filter(|v| v.vol.bounds.is_some()).count();
        let n = |pred: &dyn Fn(&str) -> bool| keys.iter().filter(|(k, _)| pred(k)).map(|(_, n)| n).sum::<usize>();
        let applied = n(&|k| APPLIED.contains(&k));
        let na = n(&|k| NOT_APPLICABLE.iter().any(|(l, _)| *l == k));
        let pending = n(&|k| PENDING.iter().any(|(l, _)| *l == k));
        let total = keys.values().sum::<usize>();
        format!(
            "{} volumes ({} bounded), {total} adjustments over {} keys: {applied} applied, {pending} pending, {na} without a renderer equivalent, {} unclassified",
            self.volumes.len(),
            bounded,
            keys.len(),
            total - applied - na - pending
        )
    }
}

/// Keys the renderer applies: the atmosphere medium (`render::apply_medium`), the sky light
/// (`render::apply_sky_state`), the sun and moon (daynight `drive_lights` + [`apply_lights`]) and
/// the interior volumetric fog (`render::volfog`, HL's `WVolumetricLighting.usf` terms).
pub const APPLIED: &[&str] = &[
    "Fog.Basic.FogDensity",
    "Fog.Basic.FogHeightFalloff",
    "Fog.Basic.ZOffset",
    "Fog.Basic.FogInscatteringColor",
    "Fog.Basic.FogInscatteringIntensity",
    "Fog.Second.FogDensity",
    "Fog.Second.FogHeightFalloff",
    "Fog.Second.FogHeightOffset",
    "Fog.Volumetric.bVolumetricFog",
    "Fog.Volumetric.VolumetricFogExtinctionScale",
    "Fog.Volumetric.VolumetricFogAlbedo",
    "Fog.Volumetric.VolumetricFogEmissive",
    "Fog.Volumetric.VolumetricFogScatteringDistribution",
    "Fog.Volumetric.VolumetricFogDistance",
    "Fog.Volumetric.VolumetricFogHeightFogNearStartDistance",
    "Fog.Volumetric.VolumetricFogHeightFogNearFullDistance",
    "Sky.Scattering.MieScatteringScale",
    "Sky.ArtDirection.SkyLuminanceFactorIntensity",
    "Sky.ArtDirection.HeightFogContribution",
    "Fog.Basic.FogMaxOpacity",
    "SkyLight.Basic.Intensity",
    "SkyLight.Basic.IndirectLightingIntensity",
    "SkyLight.Basic.LightColor",
    "Dir.Basic.Off",
    "Dir.Basic.bPseudoLight",
    "Dir.Basic.VolumetricScatteringIntensity",
    "Dir2.Basic.Off",
    "Dir2.Basic.bPseudoLight",
    "Dir2.Basic.VolumetricScatteringIntensity",
    // Forest-mood (2026-10-16): the sun's cloud light-function remap (the ForestClouds volume),
    // HL's shadowless directional in-scatter and `GradientNoise3D` density noise in the fog box.
    "Dir.Advanced.CloudShadowMinMax",
    "Dir2.Advanced.CloudShadowMinMax",
    "Fog.DirectionalInscattering.DirectionalInscatteringColor",
    "Fog.DirectionalInscattering.DirectionalInscatteringIntensity",
    "Fog.VolumetricNoise.NoiseMinFactor",
    "Fog.VolumetricNoise.NoiseMaxFactor",
    "Fog.VolumetricNoise.NoiseTilingSize",
    "Fog.VolumetricNoise.AddWindVelocity",
];

/// Extracted keys with no counterpart in our renderer, and why.
pub const NOT_APPLICABLE: &[(&str, &str)] = &[
    ("Fog.Volumetric.VolumetricFogHistoryWeight", "froxel temporal history; Bevy raymarches every frame under TAA"),
    ("Fog.VolumetricLighting.VolumetricLightingHistoryWeight", "froxel temporal history"),
    ("Fog.VolumetricLighting.VolumetricLightingHistoryWeightStableCell", "froxel temporal history"),
    ("Fog.VolumetricLighting.VolumetricLightingHistoryWeightMovingLight", "froxel temporal history"),
    ("Fog.VolumetricAdvanced.VolumetricFogHighQualityDistance", "froxel grid quality split"),
];

/// Extracted keys still to wire, and what each needs.
pub const PENDING: &[(&str, &str)] = &[
    ("Fog.Basic.StartDistance", "the far exponential fog's distance window (our far fog is the atmosphere's aerial perspective)"),
    ("Fog.Basic.FogCutoffDistance", "as above"),
    ("Fog.DirectionalInscattering.DirectionalInscatteringStartDistance", "the exponential fog's directional term beyond the volumetric distance (the box carries the HG term within it)"),
    ("Fog.Volumetric.OutsideVolumeSunMultiplier", "HL's probe-volume sun injection (WVolumetricLighting InjectLightCS)"),
    ("SkyLight.Basic.VolumetricScatteringIntensity", "the sky light's SH injected into the fog (the atmosphere medium stands in for the sky-lit fog outdoors; indoors the box has no sky term)"),
    ("Dir.Advanced.CloudShadowOnSurfaceStrength", "the cloud shadow caster's visibility (a render/clouds.rs hunk)"),
    ("Sky.ArtDirection.SkyDesaturation", "struct default unknown (the forest volume overrides it at the default)"),
    ("Sky.ArtDirection.SkyLuminanceFactor", "as above"),
];

// ---------------------------------------------------------------------------
// Cache
// ---------------------------------------------------------------------------

pub fn find_cached() -> Option<PathBuf> {
    let root = crate::world::default_root()?.join("cache");
    std::fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|e| e.path().join("look").join(DATA_FILE))
        .filter_map(|f| Some((f.metadata().ok()?.modified().ok()?, f)))
        .max_by_key(|(t, _)| *t)
        .map(|(_, f)| f)
}

pub fn load_cached() -> Option<GlData> {
    let f = find_cached()?;
    let mut d: GlData = serde_json::from_slice(&std::fs::read(&f).ok()?).ok()?;
    d.canonicalize();
    if d.version != DATA_VERSION {
        return None;
    }
    // The forest edge ramp (`super::forest_edge_ramp_m`): the HL data on disk stays as extracted.
    for v in &mut d.volumes {
        super::apply_forest_edge_ramp(&mut v.vol, super::forest_edge_ramp_m());
    }
    Some(d)
}

/// Opens the install, extracts and writes [`DATA_FILE`]; returns its path.
#[cfg(not(target_arch = "wasm32"))]
pub fn run() -> Result<PathBuf> {
    use anyhow::Context;
    let install = hlassets::locate::find_install()?;
    let p = crate::world::direct::shared_provider()?; // one provider for every first-run extractor (one install index, one bounded header cache)
    let data = super::extract_global_lighting(&p, &install.build_id)?;
    let dir = hlassets::locate::cache_dir(&install.build_id)?.join("look");
    std::fs::create_dir_all(&dir).context("look cache dir")?;
    let f = dir.join(DATA_FILE);
    std::fs::write(&f, serde_json::to_vec_pretty(&data)?)?;
    Ok(f)
}

// ---------------------------------------------------------------------------
// Runtime
// ---------------------------------------------------------------------------

/// What the blended global lighting asks of the renderer, as ratios over the level look.
#[derive(Resource, Clone, Copy, Debug, PartialEq)]
pub struct AreaLighting {
    /// Height-fog density / the look's.
    pub fog: f32,
    /// Height-fog falloff / the look's.
    pub falloff: f32,
    /// Mie scattering scale / the look's. With extracted volumes this includes HL's overcast
    /// blendable (`OvercastGlobalBlendable`), so it replaces `postfx::overcast_mie`.
    pub mie: f32,
    /// Sky light intensity × indirect intensity × the sky's luminance factor × the light colour's
    /// luminance / the look's.
    pub sky_light: f32,
    /// True when extracted volumes drive the values (false = all 1).
    pub active: bool,
    /// The sun / moon light: 1 − HL `Dir.Basic.Off` / `Dir2.Basic.Off` (blended).
    pub sun: f32,
    pub moon: f32,
    /// HL `bPseudoLight` (blend ≥ ½): in the sky, lighting no surface (vendored
    /// `OpenhlPseudoLight`).
    pub sun_pseudo: bool,
    pub moon_pseudo: bool,
    /// The lights' `VolumetricScatteringIntensity` (the fog's share of their light).
    pub sun_scatter: f32,
    pub moon_scatter: f32,
    /// HL's volumetric fog at the camera (`render::volfog`'s interior fog); `None` without data.
    pub vol: Option<VolFogTerms>,
    /// HL's exponential height fog in its own colour where an area takes the fog's colour off
    /// the sky ([`OwnFog`], drawn by [`super::heightfog`]); `None` elsewhere.
    pub own_fog: Option<OwnFog>,
    /// `Sky.ArtDirection.HeightFogContribution` of the unbound (global) volumes: the share of the
    /// sky atmosphere's colour in the height fog (`OvercastGlobalBlendable` 0.5 at full overcast;
    /// 1 on a clear day [I]). Applied to the medium's fog albedo (`render::apply_medium`).
    pub contribution: f32,
    /// `Dir.Advanced.CloudShadowMinMax` blended (the sun's cloud light-function remap: shade, lit).
    /// `BlendableGlobalLightingVolume_ForestClouds` sets (0, 0): the sun's light function is 0
    /// under the canopy. Folded into [`Self::sun`] by `update_area_lighting` as the ratio of its
    /// lit value over the weather's own (`weather::lighting::cloud_shadow_factor`), so the
    /// weather's part is not applied twice.
    pub cloud_shadow: (f32, f32),
    /// `Dir2.Advanced.CloudShadowMinMax` blended: the moon's remap (`ForestClouds` sets (0, 0)
    /// for it too); folded into [`Self::moon`] the same way.
    pub cloud_shadow_moon: (f32, f32),
}

/// HL's exponential height fog where an area volume sets `Sky.ArtDirection.HeightFogContribution`
/// below 1: that share of the fog no longer takes the sky atmosphere's colour but only
/// `FogInscatteringColor × FogInscatteringIntensity` (the Forbidden Forest: contribution 0,
/// colour (0.12, 0.15, 0.16), density 0.015, falloff 0.01 — the woods fade into dark teal murk).
/// Our atmosphere medium only draws sky-coloured fog (and stands in for HL's volumetric fog near
/// the camera, which keeps its density), so this share is drawn as the camera's distance fog.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OwnFog {
    /// 1 − `HeightFogContribution` (0..1).
    pub share: f32,
    /// `FogInscatteringColor × FogInscatteringIntensity` (UE radiance).
    pub colour: [f32; 3],
    /// UE's height-fog extinction at the camera, natural per metre: both layers'
    /// `FogDensity / 1000` per cm × 2^(−`FogHeightFalloff` / 1000 · Δz) × 100 × ln 2 (UE's
    /// `HeightFogCommon.ush` integrates with `exp2`).
    pub extinction_m: f32,
    /// `FogMaxOpacity`.
    pub max_opacity: f32,
}

/// HL's volumetric fog (`VolumetricFog.usf` MaterialSetupCS + `WVolumetricLighting.usf`
/// WLightScatteringCS) at the camera, in UE terms.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VolFogTerms {
    /// `bEnableVolumetricFog` (blend ≥ ½).
    pub on: bool,
    /// Extinction per metre at the camera's height: both height-fog layers ×
    /// `VolumetricFogExtinctionScale` × HL's `MatchHeightFogFactor` ½.
    pub extinction_m: f32,
    pub albedo: [f32; 3],
    /// Henyey-Greenstein g (`VolumetricFogScatteringDistribution`).
    pub g: f32,
    /// In-scattering fade-in distances (m): `VolumetricFogHeightFogNear{Start,Full}Distance`.
    pub near_m: [f32; 2],
    /// `VolumetricFogDistance` (m): how far the froxel grid reaches.
    pub distance_m: f32,
    /// `VolumetricFogEmissive`: UE radiance per unit of ray (taken per metre: `volfog::EMISSIVE_PER_M`).
    pub emissive: [f32; 3],
    /// `FogInscatteringColor × FogInscatteringIntensity`: UE radiance lighting the fog (SH0).
    pub ambient: [f32; 3],
    /// `DirectionalInscatteringColor × DirectionalInscatteringIntensity`: UE radiance of HL's
    /// shadowless, phase-weighted in-scatter toward the sun (`WLightScatteringCS`
    /// `HeightFogDirectionalInscattering`; its `VolumetricInscatteringContribution.y` share is
    /// taken as 1 [I]). Zero unless a volume sets the colour.
    pub dir_inscatter: [f32; 3],
    /// HL `VolumetricNoise`: `(NoiseMinFactor, NoiseMaxFactor)`; `(1, 1)` = uniform.
    pub noise_min_max: [f32; 2],
    /// `NoiseTilingSize` (UE cm; 0 = unknown / no noise) and `AddWindVelocity` (UE cm/s, UE axes).
    pub noise_tiling_cm: f32,
    pub noise_wind_cm_s: [f32; 3],
}

impl Default for AreaLighting {
    fn default() -> Self {
        AreaLighting {
            fog: 1.0,
            falloff: 1.0,
            mie: 1.0,
            sky_light: 1.0,
            active: false,
            sun: 1.0,
            moon: 1.0,
            sun_pseudo: false,
            moon_pseudo: false,
            sun_scatter: 1.0,
            moon_scatter: 1.0,
            vol: None,
            own_fog: None,
            contribution: 1.0,
            cloud_shadow: crate::weather::lighting::CLEAR_CLOUD_SHADOW_MIN_MAX,
            cloud_shadow_moon: crate::weather::lighting::CLEAR_CLOUD_SHADOW_MIN_MAX,
        }
    }
}

/// UE `ExponentialHeightFog` height factor `2^(−falloff/1000 · Δz_cm)`, its exponent clamped like
/// UE's (±126).
fn height_factor(falloff: f32, dz_cm: f64) -> f32 {
    2f32.powf((-(falloff as f64) * 1e-3 * dz_cm).clamp(-126.0, 126.0) as f32)
}

impl AreaLighting {
    /// `cam_z_ue` = the camera's UE height (cm), `z_mode` = [`GlData::fog_z_mode`].
    /// `global_contribution` = `Sky.ArtDirection.HeightFogContribution` blended from the unbound
    /// volumes alone (the Overland's global settings, e.g. the overcast blendable's 0.5): only
    /// what bounded area volumes take off it is drawn in the fog's own colour ([`OwnFog`]); the
    /// global part stays with the medium, whose look is tuned around it.
    pub fn from_blend(s: &BTreeMap<String, PpVal>, look: &crate::render::HlLook, cam_z_ue: Option<f64>, z_mode: Option<(&str, Option<f64>)>, global_contribution: f32) -> Self {
        let f = |k: &str| match s.get(k) {
            Some(PpVal::F(x)) => Some(*x),
            _ => None,
        };
        let v = |k: &str| match s.get(k) {
            Some(PpVal::V(x)) => Some([x[0].max(0.0), x[1].max(0.0), x[2].max(0.0)]),
            Some(PpVal::F(x)) => Some([x.max(0.0); 3]),
            _ => None,
        };
        let lum = |c: [f32; 3]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
        let ratio = |k: &str, base: f32| f(k).map_or(1.0, |x| if base > 0.0 { (x / base).max(0.0) } else { 1.0 });
        let hf = &look.height_fog;

        // Fog height: the look's (the medium's ground), else HL's `FogZMode` reference + ZOffset.
        let world_base = look.atmosphere.world_base_height_ue_cm.unwrap_or(-95801.0) as f64;
        let h0 = hf.height_ue_cm.map_or(world_base, |h| h as f64);
        let zoff = f("Fog.Basic.ZOffset").unwrap_or(0.0) as f64;
        let h = match z_mode {
            Some(("CameraZ", _)) => cam_z_ue.unwrap_or(h0),
            Some(("WorldBase", _)) => world_base,
            Some(("CenterOfVolume", Some(c))) => c,
            _ => h0,
        } + zoff;
        let falloff = f("Fog.Basic.FogHeightFalloff").unwrap_or(hf.height_falloff).max(0.0);
        // The medium's fog keeps its ground at h0: a moved fog height is the same exponential
        // profile with its density scaled by 2^(falloff · Δh). Not for HL's near-vertical walls
        // (FogTransition_IndoorOutdoor falloff 5000 = no fog above the reference).
        let shift = if (h - h0).abs() > 1.0 && falloff <= 10.0 { (1.0 / height_factor(falloff, h - h0)).clamp(1.0 / 16.0, 16.0) } else { 1.0 };

        // Both height-fog layers' FogDensity at UE height z (cm).
        let layers = |z: f64| {
            let d1 = f("Fog.Basic.FogDensity").unwrap_or(hf.density).max(0.0) * height_factor(falloff, z - h);
            let h2 = h + f("Fog.Second.FogHeightOffset").unwrap_or(0.0) as f64;
            let d2 = f("Fog.Second.FogDensity").unwrap_or(0.0).max(0.0) * height_factor(f("Fog.Second.FogHeightFalloff").unwrap_or(0.2).max(0.0), z - h2);
            (d1, d2)
        };
        let contribution = f("Sky.ArtDirection.HeightFogContribution").unwrap_or(1.0).max(0.0);
        let share = if global_contribution > 1e-3 { (1.0 - contribution / global_contribution).clamp(0.0, 1.0) } else { 0.0 };
        let own_fog = cam_z_ue.filter(|_| share > 1e-3).map(|z| {
            let (d1, d2) = layers(z);
            OwnFog {
                share,
                colour: v("Fog.Basic.FogInscatteringColor").unwrap_or([0.0; 3]).map(|c| c * f("Fog.Basic.FogInscatteringIntensity").unwrap_or(1.0).max(0.0)),
                extinction_m: (d1 + d2) * 0.1 * std::f32::consts::LN_2,
                max_opacity: f("Fog.Basic.FogMaxOpacity").unwrap_or(hf.max_opacity).clamp(0.0, 1.0),
            }
        });
        let vol = cam_z_ue.map(|z| {
            let (d1, d2) = layers(z);
            // UE: FogDensity / 1000 per cm = × 0.1 per m; × ½ (MatchHeightFogFactor).
            let ext = f("Fog.Volumetric.VolumetricFogExtinctionScale").unwrap_or(hf.volumetric_extinction_scale).max(0.0);
            let colour = v("Fog.Basic.FogInscatteringColor").unwrap_or([0.0; 3]);
            let inten = f("Fog.Basic.FogInscatteringIntensity").unwrap_or(1.0).max(0.0);
            // HL's shadowless directional in-scatter (zero unless a volume sets the colour; the
            // alpha some volumes carry (255) is UE's FColor alpha, not a weight).
            let dir_c = v("Fog.DirectionalInscattering.DirectionalInscatteringColor").unwrap_or([0.0; 3]);
            let dir_i = f("Fog.DirectionalInscattering.DirectionalInscatteringIntensity").unwrap_or(1.0).max(0.0);
            // HL `VolumetricNoise`: on only with a known tiling size.
            let n_min = f("Fog.VolumetricNoise.NoiseMinFactor").unwrap_or(1.0).clamp(0.0, 4.0);
            let n_max = f("Fog.VolumetricNoise.NoiseMaxFactor").unwrap_or(1.0).clamp(0.0, 4.0);
            let n_tiling = f("Fog.VolumetricNoise.NoiseTilingSize").unwrap_or(0.0).max(0.0);
            let wind = match s.get("Fog.VolumetricNoise.AddWindVelocity") {
                Some(PpVal::V(x)) => [x[0], x[1], x[2]],
                _ => [0.0; 3],
            };
            VolFogTerms {
                on: f("Fog.Volumetric.bVolumetricFog").unwrap_or(1.0) >= 0.5,
                extinction_m: (d1 + d2) * 0.1 * 0.5 * ext,
                albedo: v("Fog.Volumetric.VolumetricFogAlbedo").unwrap_or(hf.volumetric_albedo).map(|x| x.min(1.0)),
                g: f("Fog.Volumetric.VolumetricFogScatteringDistribution").unwrap_or(hf.volumetric_scattering_distribution).clamp(-0.9, 0.9),
                near_m: [
                    f("Fog.Volumetric.VolumetricFogHeightFogNearStartDistance").unwrap_or(0.0).max(0.0) * 0.01,
                    f("Fog.Volumetric.VolumetricFogHeightFogNearFullDistance").unwrap_or(0.0).max(0.0) * 0.01,
                ],
                distance_m: f("Fog.Volumetric.VolumetricFogDistance").unwrap_or_else(volumetric_fog_distance_cm).max(0.0) * 0.01,
                emissive: v("Fog.Volumetric.VolumetricFogEmissive").unwrap_or([0.0; 3]),
                ambient: colour.map(|c| c * inten),
                dir_inscatter: dir_c.map(|c| c * dir_i),
                noise_min_max: if n_tiling > 0.0 && (n_min - 1.0).abs() + (n_max - 1.0).abs() > 1e-3 { [n_min, n_max] } else { [1.0, 1.0] },
                noise_tiling_cm: n_tiling,
                noise_wind_cm_s: wind,
            }
        });
        let mm = |k: &str| match s.get(k) {
            Some(PpVal::V(x)) => (x[0].clamp(0.0, 1.0), x[1].clamp(0.0, 1.0)),
            _ => crate::weather::lighting::CLEAR_CLOUD_SHADOW_MIN_MAX,
        };
        let cloud_shadow = mm("Dir.Advanced.CloudShadowMinMax");
        let cloud_shadow_moon = mm("Dir2.Advanced.CloudShadowMinMax");
        let off = |k: &str| (1.0 - f(k).unwrap_or(0.0)).clamp(0.0, 1.0);
        AreaLighting {
            // The medium keeps the whole density even where a share is drawn in its own colour
            // ([`OwnFog`]): its sun- and sky-lit fog stands in for HL's volumetric fog near the
            // camera (lit by the sky light and lights, which `HeightFogContribution` doesn't touch);
            // the own-colour fog is HL's exponential fog that takes over beyond it. Taking the
            // share out of the medium (tried first) left the forest brighter and clearer than before.
            fog: ratio("Fog.Basic.FogDensity", hf.density) * shift,
            falloff: ratio("Fog.Basic.FogHeightFalloff", hf.height_falloff).max(1e-3),
            mie: ratio("Sky.Scattering.MieScatteringScale", look.atmosphere.mie_scattering_scale),
            sky_light: ratio("SkyLight.Basic.Intensity", look.sky_light.intensity)
                * f("SkyLight.Basic.IndirectLightingIntensity").unwrap_or(1.0).max(0.0)
                * f("Sky.ArtDirection.SkyLuminanceFactorIntensity").unwrap_or(1.0).max(0.0)
                * v("SkyLight.Basic.LightColor").map_or(1.0, lum),
            active: true,
            sun: off("Dir.Basic.Off"),
            moon: off("Dir2.Basic.Off"),
            sun_pseudo: f("Dir.Basic.bPseudoLight").unwrap_or(0.0) >= 0.5,
            moon_pseudo: f("Dir2.Basic.bPseudoLight").unwrap_or(0.0) >= 0.5,
            sun_scatter: f("Dir.Basic.VolumetricScatteringIntensity").unwrap_or(1.0).max(0.0),
            moon_scatter: f("Dir2.Basic.VolumetricScatteringIntensity").unwrap_or(1.0).max(0.0),
            vol,
            own_fog,
            contribution: global_contribution.max(0.0),
            cloud_shadow,
            cloud_shadow_moon,
        }
    }

    /// The sun's cloud light-function value in the blended `CloudShadowMinMax` over the weather's
    /// own at `overcast` (`weather::lighting` applies that one to the sun already), both at the
    /// weather map's transmittance `t` (`WeatherLighting::sun_t`, 1 = the lit gap): 1 outside any
    /// volume that remaps it, 0.02 of clear inside the forest's `ForestClouds` (0, 0) at any `t`.
    pub fn cloud_sun_ratio(cloud_shadow: (f32, f32), overcast: f32, t: f32) -> f32 {
        use crate::weather::lighting::{cloud_shadow_factor, cloud_shadow_min_max};
        let own = cloud_shadow_factor(cloud_shadow_min_max(overcast), t).max(1e-4);
        (cloud_shadow_factor(cloud_shadow, t) / own).clamp(0.0, 1.0)
    }

    /// Rounded so tiny blend changes don't rebuild the medium or the fog (1/24 stop; 5 cm; 1e-3).
    pub fn quantized(self) -> Self {
        let q = |x: f32| if x <= 1e-4 { 0.0 } else { 2f32.powf((x.log2() * 24.0).round() / 24.0) };
        let qe = |x: f32| if x <= 1e-7 { 0.0 } else { 2f32.powf((x.log2() * 24.0).round() / 24.0) };
        let q3 = |c: [f32; 3]| c.map(|x| (x * 1000.0).round() / 1000.0);
        let qm = |x: f32| (x * 20.0).round() / 20.0;
        AreaLighting {
            fog: q(self.fog),
            falloff: q(self.falloff),
            mie: q(self.mie),
            sky_light: q(self.sky_light),
            contribution: q(self.contribution),
            sun: (self.sun * 100.0).round() / 100.0,
            moon: (self.moon * 100.0).round() / 100.0,
            sun_scatter: q(self.sun_scatter),
            moon_scatter: q(self.moon_scatter),
            vol: self.vol.map(|t| VolFogTerms {
                extinction_m: qe(t.extinction_m),
                albedo: q3(t.albedo),
                g: (t.g * 100.0).round() / 100.0,
                near_m: t.near_m.map(qm),
                distance_m: qm(t.distance_m),
                emissive: q3(t.emissive),
                ambient: q3(t.ambient),
                dir_inscatter: q3(t.dir_inscatter),
                noise_min_max: t.noise_min_max.map(|x| (x * 100.0).round() / 100.0),
                noise_tiling_cm: t.noise_tiling_cm.round(),
                noise_wind_cm_s: t.noise_wind_cm_s.map(|x| (x * 10.0).round() / 10.0),
                ..t
            }),
            cloud_shadow: ((self.cloud_shadow.0 * 100.0).round() / 100.0, (self.cloud_shadow.1 * 100.0).round() / 100.0),
            cloud_shadow_moon: ((self.cloud_shadow_moon.0 * 100.0).round() / 100.0, (self.cloud_shadow_moon.1 * 100.0).round() / 100.0),
            own_fog: self.own_fog.map(|o| OwnFog {
                share: (o.share * 100.0).round() / 100.0,
                colour: o.colour.map(|c| (c * 1e4).round() / 1e4),
                extinction_m: qe(o.extinction_m),
                max_opacity: (o.max_opacity * 100.0).round() / 100.0,
            }),
            ..self
        }
    }
}

#[derive(Resource, Default)]
pub struct GlVolumes(pub Option<Arc<GlData>>);

pub fn enabled() -> bool {
    !std::env::var("OPENHL_AREA_LIGHTING").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off"))
}

/// `OPENHL_AREA_CLOUD_SHADOW=0`: the volumes' `Dir.Advanced.CloudShadowMinMax` (the forest's
/// `ForestClouds` (0, 0)) is read but not applied to the sun (pre-v5 behaviour).
pub fn area_cloud_shadow() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_AREA_CLOUD_SHADOW").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off")))
}

pub fn load_or_spawn_extract() -> Option<GlData> {
    if let Some(d) = load_cached() {
        return Some(d);
    }
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::Builder::new()
        .name("globallighting-extract".into())
        .spawn(|| match run() {
            Ok(f) => match load_cached().filter(|_| look_hotswap()) {
                Some(d) => {
                    info!("render: extracted HL's global lighting volumes to {} (swapping them in now)", f.display());
                    if let Ok(mut s) = EXTRACTED_GL.get_or_init(Default::default).lock() {
                        *s = Some(d);
                    }
                }
                None => info!("render: extracted HL's global lighting volumes to {} (used from the next launch)", f.display()),
            },
            Err(e) => info!("render: no global lighting volumes ({e:#})"),
        })
        .ok();
    None
}

/// `OPENHL_LOOK_HOTSWAP=0`: HL's global lighting and post-process volumes extracted during a
/// fresh home's first run are used from the next launch only (before the interiors pass). By
/// default they are swapped in as soon as they are written: the RC54b gate's fresh-home first run
/// was 1.06-1.7x brighter with a blue fill than every later run, because it ran without HL's
/// pseudo-sun rooms (the sun lit interiors), its exposure volumes and its dark-room masks.
pub fn look_hotswap() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_LOOK_HOTSWAP").is_ok_and(|v| v.trim() == "0" || v.eq_ignore_ascii_case("off")))
}

/// Global lighting volumes extracted during this run, waiting for [`swap_in_extracted_look`].
static EXTRACTED_GL: std::sync::OnceLock<std::sync::Mutex<Option<GlData>>> = std::sync::OnceLock::new();

/// Takes over the global lighting volumes ([`GlVolumes`]) and post-process volumes
/// ([`super::PpVolumes`]) a fresh home extracted during this run ([`look_hotswap`]).
pub fn swap_in_extracted_look(gl: Option<ResMut<GlVolumes>>, pp: Option<ResMut<super::PpVolumes>>, dn: Option<ResMut<super::dnlights::DnLights>>) {
    if let Some(mut dn) = dn
        && let Some(d) = super::dnlights::take_extracted()
    {
        info!("render: HL day/night-driven lights swapped in: {}", d.describe());
        dn.0 = Some(Arc::new(d));
    }
    if let Some(mut gl) = gl
        && let Some(d) = EXTRACTED_GL.get().and_then(|s| s.try_lock().ok().and_then(|mut s| s.take()))
    {
        info!("render: HL global lighting volumes swapped in: {}", d.describe());
        gl.0 = Some(Arc::new(d));
    }
    if let Some(mut pp) = pp
        && let Some(d) = super::take_extracted_pp()
    {
        info!("render: HL post-process volumes swapped in: {}", super::describe(&d));
        pp.0 = Some(Arc::new(d));
    }
}

pub struct AreaLightingPlugin;

impl Plugin for AreaLightingPlugin {
    fn build(&self, app: &mut App) {
        let data = if enabled() { load_or_spawn_extract() } else { None };
        match &data {
            Some(d) => info!("render: HL global lighting volumes: {}", d.describe()),
            None => info!("render: no global lighting volumes; the level look's fog, sky and sky light everywhere"),
        }
        // HL's day/night-driven local lights (the forest's canopy spotlights): their controller table.
        let dn = if super::dnlights::enabled() { super::dnlights::load_or_spawn_extract() } else { None };
        match &dn {
            Some(d) => info!("render: HL day/night-driven lights: {}", d.describe()),
            None => info!("render: no day/night-driven light table; HL's controller-driven lights keep their placeholder intensity"),
        }
        app.insert_resource(GlVolumes(data.map(Arc::new)))
            .insert_resource(super::dnlights::DnLights(dn.map(Arc::new)))
            .init_resource::<AreaLighting>()
            .init_resource::<super::mood::MoodState>()
            .add_systems(Update, (super::mood::track_mood, update_area_lighting, apply_lights, super::heightfog::apply).chain().after(crate::daynight::DayNightSystems))
            .add_systems(Update, (super::dnlights::attach, super::dnlights::drive).chain().after(crate::daynight::DayNightSystems))
            .add_systems(First, swap_in_extracted_look);
    }
}

/// 1 when the camera is indoors for HL's probe "indoors" domain: inside an interior region **and**
/// under cover (`render::rainocc::camera_indoors`; region boxes alone can be kilometres wide).
pub fn camera_indoors(ws: Option<&crate::world::stream::WorldStream>, cam: Option<Vec3>, shelter: Option<&crate::render::rainocc::CameraShelter>) -> f32 {
    crate::render::rainocc::camera_indoors(ws, cam, shelter) as u8 as f32
}

/// Whether the client renders a separate world (a dungeon): bounded volumes are placed in the
/// Overland's UE frame, and a dungeon's own coordinates can fall inside one (the Forbidden Forest's
/// fog in a vault), so none apply there.
#[cfg(not(target_arch = "wasm32"))]
pub fn in_separate_world(w: Option<&crate::dungeons::travel::CurrentWorld>) -> bool {
    w.is_some_and(|w| *w != crate::dungeons::travel::CurrentWorld::Overland)
}

/// UE world cm of a Bevy world point (world mode only).
pub fn to_ue(ws: Option<&crate::world::stream::WorldStream>, p: Vec3) -> Option<[f64; 3]> {
    let o = ws?.world.origin_ue_cm.as_deref().and_then(|o| <[f32; 3]>::try_from(o).ok())?;
    Some([(p.x * 100.0 + o[0]) as f64, (p.z * 100.0 + o[1]) as f64, (p.y * 100.0 + o[2]) as f64])
}

#[allow(clippy::too_many_arguments)]
fn update_area_lighting(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    gl: Res<GlVolumes>,
    pp: Res<super::PpVolumes>,
    look: Res<crate::render::HlLook>,
    weather: Res<crate::render::postfx::Weather>,
    season: Option<Res<crate::world::seasons::SeasonState>>,
    dn: Option<Res<crate::daynight::DayNight>>,
    ws: Option<Res<crate::world::stream::WorldStream>>,
    shelter: Option<Res<crate::render::rainocc::CameraShelter>>,
    mood: Res<super::mood::MoodState>,
    cams: Query<(&Camera, &GlobalTransform, Has<bevy::core_pipeline::prepass::DepthPrepass>), With<Camera3d>>,
    mut out: ResMut<AreaLighting>,
    mut logged: Local<Option<AreaLighting>>,
    wl: Option<Res<crate::weather::lighting::WeatherLighting>>,
    #[cfg(not(target_arch = "wasm32"))] current_world: Option<Res<crate::dungeons::travel::CurrentWorld>>,
) {
    let Some(data) = gl.0.as_ref() else { return };
    let now = time.elapsed_secs();
    if now < *next && !weather.is_changed() && !look.is_changed() {
        return;
    }
    *next = now + 0.1;
    let cam = super::mood::world_camera(cams.iter().map(|(c, t, p)| (c.is_active, p, t.translation())));
    let ws = ws.as_deref();
    let cam_ue_full = cam.and_then(|p| to_ue(ws, p));
    #[cfg(not(target_arch = "wasm32"))]
    let cam_ue = cam_ue_full.filter(|_| !in_separate_world(current_world.as_deref()));
    #[cfg(target_arch = "wasm32")]
    let cam_ue = cam_ue_full;
    // Regional mood (`super::mood`): the enclosed, debounced indoors domain and the interior
    // lighting-sublevel gate; off, the raw cover test and position alone (RC28 and before).
    let (indoors, gate) = if super::mood::enabled() { (mood.indoors_smoothed, mood.gate.clone()) } else { (camera_indoors(ws, cam, shelter.as_deref()), None) };
    let named = pp.0.as_ref().map_or_else(super::default_named, |d| d.named_domains(cam_ue, gate.as_ref()));
    let cx = BlendContext {
        season: season.as_ref().map_or("spring", |s| s.season.name()).to_ascii_lowercase(),
        overcast: weather.overcast,
        indoors,
        dayness: if crate::daynight::enabled() { dn.as_ref().map_or(1.0, |d| d.dayness) } else { 1.0 },
        named,
        gate,
    };
    let started = std::time::Instant::now();
    let base = base_values(&look);
    let blended = data.blend(&base, cam_ue, &cx);
    // The global (unbound volumes only) sky share of the height fog's colour: bounded volumes
    // are weighted 0 without a camera position.
    let global_contribution = match data.blend(&base, None, &cx).get("Sky.ArtDirection.HeightFogContribution") {
        Some(PpVal::F(x)) => *x,
        _ => 1.0,
    };
    let z_mode = data.fog_z_mode(cam_ue, &cx);
    let blend_us = started.elapsed().as_micros();
    let mut new = AreaLighting::from_blend(&blended, &look, cam_ue_full.map(|c| c[2]), z_mode, global_contribution);
    // The ForestClouds volume's `CloudShadowMinMax` (0, 0): the sun's light function collapses, on
    // surfaces and in the fog (`OPENHL_AREA_CLOUD_SHADOW=0` = ignore it, as before v5).
    if area_cloud_shadow() {
        let t = wl.as_deref().map_or(1.0, |w| w.sun_t);
        new.sun *= AreaLighting::cloud_sun_ratio(new.cloud_shadow, weather.overcast, t);
        new.moon *= AreaLighting::cloud_sun_ratio(new.cloud_shadow_moon, weather.overcast, 1.0);
    }
    let new = new.quantized();
    if *out != new {
        *out = new;
    }
    let moved = |a: f32, b: f32| (a - b).abs() > 0.25 * a.max(0.05);
    let vol_moved = |a: &Option<VolFogTerms>, b: &Option<VolFogTerms>| match (a, b) {
        (Some(a), Some(b)) => a.on != b.on || moved(a.extinction_m.max(1e-6), b.extinction_m) || a.near_m != b.near_m || a.emissive != b.emissive,
        (a, b) => a.is_some() != b.is_some(),
    };
    if logged.is_none_or(|l| {
        moved(l.fog, new.fog)
            || moved(l.falloff, new.falloff)
            || moved(l.sky_light, new.sky_light)
            || moved(l.mie, new.mie)
            || l.sun != new.sun
            || l.sun_pseudo != new.sun_pseudo
            || l.moon_pseudo != new.moon_pseudo
            || vol_moved(&l.vol, &new.vol)
            || l.own_fog.map(|o| (o.share * 4.0).round()) != new.own_fog.map(|o| (o.share * 4.0).round())
    }) {
        let own = new.own_fog.map_or_else(String::new, |o| format!(", own-colour fog {:.2} colour {:?} ext {:.5}/m", o.share, o.colour, o.extinction_m));
        let vol = new.vol.map_or_else(String::new, |t| {
            format!(
                ", volumetric {} ext {:.5}/m g {:.2} near {:.1}..{:.1} m dist {:.0} m emissive {:?} ambient {:?}",
                if t.on { "on" } else { "off" },
                t.extinction_m,
                t.g,
                t.near_m[0],
                t.near_m[1],
                t.distance_m,
                t.emissive,
                t.ambient
            )
        });
        info!(
            "render: area lighting fog x{:.2} falloff x{:.2} Mie x{:.2} sky light x{:.2} sun x{:.2}{} moon x{:.2}{} z-mode {}{vol}{own} (blend {blend_us} us, 10 Hz)",
            new.fog,
            new.falloff,
            new.mie,
            new.sky_light,
            new.sun,
            if new.sun_pseudo { " pseudo" } else { "" },
            new.moon,
            if new.moon_pseudo { " pseudo" } else { "" },
            z_mode.map_or("-", |m| m.0)
        );
        *logged = Some(new);
    }
}

/// HL's per-area sun / moon terms the day/night rig doesn't own: the pseudo-light marker (the
/// vendored surface-loop skip) and the lights' volumetric scattering scale. Their intensity
/// (`Off`) is applied in daynight `drive_lights`, which rewrites it every frame.
#[allow(clippy::type_complexity)]
fn apply_lights(
    mut commands: Commands,
    area: Res<AreaLighting>,
    mut lights: Query<
        (Entity, &mut DirectionalLight, Has<crate::daynight::MoonLight>, Has<bevy::light::OpenhlPseudoLight>, Option<&bevy::light::VolumetricLightScale>),
        Or<(With<crate::world::LevelSun>, With<crate::daynight::MoonLight>)>,
    >,
) {
    for (e, mut l, moon, has_pseudo, scale) in &mut lights {
        let (pseudo, scatter) = if moon { (area.moon_pseudo, area.moon_scatter) } else { (area.sun_pseudo, area.sun_scatter) };
        if pseudo != has_pseudo {
            if pseudo {
                commands.entity(e).try_insert(bevy::light::OpenhlPseudoLight);
            } else {
                commands.entity(e).try_remove::<bevy::light::OpenhlPseudoLight>();
            }
            // Bevy re-extracts a directional light only when it changes.
            l.set_changed();
        }
        let want = (scatter - 1.0).abs() > 1e-3;
        match scale {
            Some(s) if !want || (s.0 - scatter).abs() > 1e-3 => {
                if want {
                    commands.entity(e).try_insert(bevy::light::VolumetricLightScale(scatter.min(31.875)));
                } else {
                    commands.entity(e).try_remove::<bevy::light::VolumetricLightScale>();
                }
                l.set_changed();
            }
            None if want => {
                commands.entity(e).try_insert(bevy::light::VolumetricLightScale(scatter.min(31.875)));
                l.set_changed();
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::ppv::Obb;

    fn vol(priority: f32, ops: Vec<GlOp>, bounds: Option<Obb>) -> GlVolume {
        GlVolume {
            vol: PpVolume {
                name: "v".into(),
                level: "l".into(),
                class: "BlendableGlobalLightingVolume".into(),
                priority,
                blend_radius_cm: 1000.0,
                blend_weight: 1.0,
                bounds,
                indoors_outdoors: None,
                day_night: None,
                overcast: None,
                domains: vec![],
                settings: BTreeMap::new(),
                sets_domains: vec![],
                hl_blend_radius_cm: None,
            },
            ops,
            fog_z_mode: None,
        }
    }

    fn op(key: &str, mode: Mode, v: f32) -> GlOp {
        GlOp { key: key.into(), mode, value: PpVal::F(v) }
    }

    #[test]
    fn blends_over_base_by_distance_and_mode() {
        let b = Obb { center: [0.0; 3], rotation: [0.0, 0.0, 0.0, 1.0], half: [100.0; 3] };
        let k = "Fog.Basic.FogDensity";
        let d = GlData {
            version: DATA_VERSION,
            volumes: vec![vol(1.0, vec![op(k, Mode::Set, 0.05)], Some(b.clone())), vol(2.0, vec![op(k, Mode::Mul, 2.0)], Some(b))],
            ..Default::default()
        };
        let base = BTreeMap::from([(k.to_owned(), PpVal::F(0.02))]);
        let cx = BlendContext::default();
        assert_eq!(d.blend(&base, Some([0.0; 3]), &cx).get(k), Some(&PpVal::F(0.1)));
        // Half way through the 10 m radius: 0.02 → 0.035 (set), then ×1.5 (half of ×2).
        let half = d.blend(&base, Some([600.0, 0.0, 0.0]), &cx);
        assert!(matches!(half.get(k), Some(PpVal::F(x)) if (x - 0.035 * 1.5).abs() < 1e-5), "{half:?}");
        assert_eq!(d.blend(&base, Some([5000.0, 0.0, 0.0]), &cx).get(k), Some(&PpVal::F(0.02)));
    }

    #[test]
    fn ratios_over_the_look() {
        let look = crate::render::HlLook::default();
        let mut s = base_values(&look);
        assert_eq!(AreaLighting::from_blend(&s, &look, None, None, 1.0).quantized(), AreaLighting { active: true, ..Default::default() });
        s.insert("Sky.Scattering.MieScatteringScale".into(), PpVal::F(0.05));
        s.insert("Fog.Basic.FogDensity".into(), PpVal::F(0.0));
        let a = AreaLighting::from_blend(&s, &look, None, None, 1.0).quantized();
        assert!((a.mie - 5.0).abs() < 0.1 && a.fog == 0.0, "{a:?}");
    }

    #[test]
    fn volumetric_terms_follow_hl_shader_math() {
        let look = crate::render::HlLook::default();
        let h0 = look.height_fog.height_ue_cm.unwrap() as f64;
        let mut s = base_values(&look);
        // At the fog height: FogDensity 0.02 → 0.02 / 1000 per cm × 100 × ½ = 0.001 per m.
        let a = AreaLighting::from_blend(&s, &look, Some(h0), None, 1.0);
        let t = a.vol.unwrap();
        assert!((t.extinction_m - 0.001).abs() < 1e-7 && t.on && t.near_m == [0.0, 0.0] && t.ambient == [0.0; 3], "{t:?}");
        // 10 m up at falloff 0.1: ×2^(−0.1/1000 × 1000) = ×2^−0.1.
        let up = AreaLighting::from_blend(&s, &look, Some(h0 + 1000.0), None, 1.0).vol.unwrap();
        assert!((up.extinction_m - 0.001 * 2f32.powf(-0.1)).abs() < 1e-7, "{up:?}");
        // CameraZ: the fog height is the camera's, so no height decay; the medium's density
        // rises by the shifted reference (clamped to 16×).
        let cz = AreaLighting::from_blend(&s, &look, Some(h0 + 1000.0), Some(("CameraZ", None)), 1.0);
        assert!((cz.vol.unwrap().extinction_m - 0.001).abs() < 1e-7 && (cz.fog - 2f32.powf(0.1)).abs() < 1e-4, "{cz:?}");
        // A second layer adds; the near fade, emissive, inscattering, sun terms read through.
        s.insert("Fog.Second.FogDensity".into(), PpVal::F(0.02));
        s.insert("Fog.Volumetric.VolumetricFogHeightFogNearStartDistance".into(), PpVal::F(1500.0));
        s.insert("Fog.Volumetric.VolumetricFogHeightFogNearFullDistance".into(), PpVal::F(2500.0));
        s.insert("Fog.Volumetric.VolumetricFogEmissive".into(), PpVal::V([0.04, 0.04, 0.04, 0.0]));
        s.insert("Fog.Basic.FogInscatteringColor".into(), PpVal::V([0.5, 0.25, 0.0, 1.0]));
        s.insert("Fog.Basic.FogInscatteringIntensity".into(), PpVal::F(2.0));
        s.insert("Dir.Basic.Off".into(), PpVal::F(1.0));
        s.insert("Dir2.Basic.bPseudoLight".into(), PpVal::F(1.0));
        let b = AreaLighting::from_blend(&s, &look, Some(h0), None, 1.0);
        let t = b.vol.unwrap();
        assert!((t.extinction_m - 0.002).abs() < 1e-7 && t.near_m == [15.0, 25.0] && t.emissive == [0.04; 3] && t.ambient == [1.0, 0.5, 0.0], "{t:?}");
        assert!(b.sun == 0.0 && b.moon == 1.0 && !b.sun_pseudo && b.moon_pseudo, "{b:?}");
    }

    #[test]
    fn own_colour_fog_is_the_area_share_only() {
        let look = crate::render::HlLook::default();
        let h0 = look.height_fog.height_ue_cm.unwrap() as f64;
        let c = "Sky.ArtDirection.HeightFogContribution";
        let mut s = base_values(&look);
        // The Overland's overcast blendable alone (0.5 globally): nothing drawn in its own colour.
        s.insert(c.into(), PpVal::F(0.5));
        let a = AreaLighting::from_blend(&s, &look, Some(h0), None, 0.5);
        assert!(a.own_fog.is_none() && (a.fog - 1.0).abs() < 1e-6, "{a:?}");
        // The Forbidden Forest takes it to 0: all of its exponential fog is the dark teal; the medium
        // (standing in for the volumetric fog) keeps its density (0.015 / 0.02).
        s.insert(c.into(), PpVal::F(0.0));
        s.insert("Fog.Basic.FogDensity".into(), PpVal::F(0.015));
        s.insert("Fog.Basic.FogInscatteringColor".into(), PpVal::V([0.120771, 0.149469, 0.155208, 1.0]));
        let f = AreaLighting::from_blend(&s, &look, Some(h0), None, 0.5);
        let o = f.own_fog.unwrap();
        assert!(o.share == 1.0 && (f.fog - 0.75).abs() < 1e-5 && o.colour == [0.120771, 0.149469, 0.155208] && o.max_opacity == 1.0, "{f:?}");
        assert!((o.extinction_m - 0.015 * 0.1 * std::f32::consts::LN_2).abs() < 1e-7, "{o:?}");
        // Half way into its blend radius: half the share.
        s.insert(c.into(), PpVal::F(0.25));
        let h = AreaLighting::from_blend(&s, &look, Some(h0), None, 0.5);
        assert!((h.own_fog.unwrap().share - 0.5).abs() < 1e-6 && (h.fog - 0.75).abs() < 1e-5, "{h:?}");
        // No camera (level mode without a world): nothing.
        assert!(AreaLighting::from_blend(&s, &look, None, None, 0.5).own_fog.is_none());
    }

    /// HN_Regional_Lighting's volumes as `look/globallighting.json` (build 20773316) has them.
    fn forest_volumes() -> GlData {
        let aa = [0.0, 0.0, 0.0, 1.0];
        let mut ff = vol(10_000.0, vec![op("Fog.Basic.FogDensity", Mode::Set, 0.015), op("Sky.ArtDirection.HeightFogContribution", Mode::Set, 0.0), op("Fog.Volumetric.bVolumetricFog", Mode::Set, 1.0)], Some(Obb { center: [361927.17110315006, -563565.8323320306, -95506.7265625], rotation: aa, half: [33385.01131462265, 35302.888733690896, 12287.78305053711] }));
        ff.vol.blend_radius_cm = 5000.0;
        let mut pseudo = vol(0.0, vec![op("Dir.Basic.bPseudoLight", Mode::Set, 1.0), op("Dir2.Basic.bPseudoLight", Mode::Set, 1.0)], Some(Obb { center: [362018.56919459975, -566962.3247154339, -89116.3205280304], rotation: aa, half: [29097.04290012014, 32228.02428872866, 4602.9841594696045] }));
        pseudo.vol.blend_radius_cm = 1500.0;
        GlData { version: DATA_VERSION, volumes: vec![ff, pseudo], ..Default::default() }
    }

    /// The A/B walk's Bevy point (x, y, z) in UE cm (the Overland origin, forest-parity.md).
    fn walk_ue(z: f32) -> [f64; 3] {
        let (x, y) = (-92.4f64, -46.4f64);
        [x * 100.0 + 354_430.0, z as f64 * 100.0 - 443_246.0, y * 100.0 - 83_000.0]
    }

    #[test]
    fn forest_walk_weights_are_hl_linear_ramps() {
        // HL's `ABlendableGlobalLightingVolume::GetBlendable` (kit GlobalLightRig.dll):
        // weight = BlendWeight × (1 − min(d / BlendRadius, 1)) outside the brush, 1 inside — UE's PPV rule.
        let d = forest_volumes();
        let (ff, pseudo) = (&d.volumes[0].vol, &d.volumes[1].vol);
        let w = |v: &PpVolume, z: f32| v.spatial_weight(Some(walk_ue(z)));
        // The owner's spot (z −737.5): 112.7 m outside the forest's brush, nothing yet.
        assert_eq!(w(ff, -737.5), 0.0);
        // The forest volume's 50 m ramp: z −800.2 .. −850.2 (its brush starts at UE y −528 263).
        assert_eq!(w(ff, -800.0), 0.0);
        assert!((w(ff, -825.2) - 0.5).abs() < 1e-3, "{}", w(ff, -825.2));
        assert!((w(ff, -837.7) - 0.75).abs() < 1e-3);
        assert_eq!(w(ff, -851.0), 1.0);
        // The pseudo light's 15 m ramp: z −899.9 .. −914.9 (brush from UE y −534 734).
        assert_eq!(w(pseudo, -899.5), 0.0);
        assert!((w(pseudo, -907.4) - 0.5).abs() < 1e-2, "{}", w(pseudo, -907.4));
        assert_eq!(w(pseudo, -915.5), 1.0);
        // So along the walk the fog / grade fade over 50 m and the pseudo sun switches at w ½.
        let look = crate::render::HlLook::default();
        let base = base_values(&look);
        let cx = BlendContext::default();
        let at = |z: f32| AreaLighting::from_blend(&d.blend(&base, Some(walk_ue(z)), &cx), &look, Some(walk_ue(z)[2]), None, 1.0);
        assert!(at(-737.5).own_fog.is_none() && !at(-737.5).sun_pseudo);
        assert!((at(-825.2).own_fog.unwrap().share - 0.5).abs() < 1e-2);
        assert!(!at(-906.0).sun_pseudo && at(-909.0).sun_pseudo && at(-950.0).sun_pseudo);
    }

    #[test]
    fn bools_step_per_volume_like_hl() {
        // Two overlapping volumes at 0.4 each: HL keeps the bool off (neither reaches ½); a numeric
        // lerp through the stack would read 0.64 → on.
        let b = Obb { center: [0.0; 3], rotation: [0.0, 0.0, 0.0, 1.0], half: [100.0; 3] };
        let k = "Dir.Basic.bPseudoLight";
        let d = GlData { version: DATA_VERSION, volumes: vec![vol(1.0, vec![op(k, Mode::Set, 1.0)], Some(b.clone())), vol(2.0, vec![op(k, Mode::Set, 1.0)], Some(b))], ..Default::default() };
        let base = BTreeMap::from([(k.to_owned(), PpVal::F(0.0))]);
        let cx = BlendContext::default();
        // 600 cm out of a 1000 cm radius: w 0.4 for both.
        assert_eq!(d.blend(&base, Some([700.0, 0.0, 0.0]), &cx).get(k), Some(&PpVal::F(0.0)));
        // 500 cm out: w ½ → the volume's value.
        assert_eq!(d.blend(&base, Some([600.0, 0.0, 0.0]), &cx).get(k), Some(&PpVal::F(1.0)));
        assert!(is_bool_key("Fog.Volumetric.bVolumetricFog") && !is_bool_key("Dir.Basic.Off") && !is_bool_key("Fog.Basic.FogDensity"));
    }

    #[test]
    fn overland_volumetric_fog_reaches_hl_500_m() {
        let look = crate::render::HlLook::default();
        let a = AreaLighting::from_blend(&base_values(&look), &look, Some(0.0), None, 1.0);
        assert_eq!(a.vol.unwrap().distance_m, 500.0);
        assert_eq!(struct_default("Fog.Volumetric.VolumetricFogDistance"), Some(PpVal::F(HL_VOLUMETRIC_FOG_DISTANCE_CM)));
    }

    /// Forest-mood: the ForestClouds volume's `CloudShadowMinMax` (0, 0) collapses the sun's light
    /// function (0.02 of the weather's lit value through `CloudShadowOnSurfaceStrength` 0.98); with
    /// no remap the ratio is 1 at any overcast (the weather's own part is not applied twice).
    #[test]
    fn forest_clouds_collapse_the_sun() {
        let look = crate::render::HlLook::default();
        let mut s = base_values(&look);
        let a = AreaLighting::from_blend(&s, &look, Some(0.0), None, 1.0);
        assert_eq!(a.cloud_shadow, (0.0, 1.0));
        assert!((AreaLighting::cloud_sun_ratio(a.cloud_shadow, 0.0, 1.0) - 1.0).abs() < 1e-6);
        assert!((AreaLighting::cloud_sun_ratio(a.cloud_shadow, 1.0, 1.0) - 1.0).abs() < 1e-6, "{}", AreaLighting::cloud_sun_ratio(a.cloud_shadow, 1.0, 1.0));
        // ForestClouds serializes (0, 0) for the sun and the moon (build 20773316, v5 export).
        s.insert("Dir.Advanced.CloudShadowMinMax".into(), PpVal::V([0.0, 0.0, 0.0, 0.0]));
        s.insert("Dir2.Advanced.CloudShadowMinMax".into(), PpVal::V([0.0, 0.0, 0.0, 0.0]));
        let f = AreaLighting::from_blend(&s, &look, Some(0.0), None, 1.0);
        assert_eq!((f.cloud_shadow, f.cloud_shadow_moon), ((0.0, 0.0), (0.0, 0.0)));
        assert!((AreaLighting::cloud_sun_ratio(f.cloud_shadow, 0.0, 1.0) - 0.02).abs() < 1e-4);
        // rc89 atmos2: under a Misty sun at the weather map's mean (t 0.43) the forest still sits
        // at 0.02 of clear: the weather's own mean is divided out.
        use crate::weather::lighting::{cloud_shadow_factor, cloud_shadow_min_max};
        let t = 0.429;
        let total = cloud_shadow_factor(cloud_shadow_min_max(1.0), t) * AreaLighting::cloud_sun_ratio(f.cloud_shadow, 1.0, t);
        assert!((total - 0.02).abs() < 1e-4, "{total}");
        assert_eq!(struct_default("Dir2.Advanced.CloudShadowMinMax"), Some(PpVal::V([0.0; 4])));
        // The overcast blendable's (0.05, 0.7) lerped half-way in by the Overcast domain reproduces
        // `weather::lighting::cloud_shadow_min_max(0.5)`.
        s.insert("Dir.Advanced.CloudShadowMinMax".into(), PpVal::V([0.025, 0.85, 0.0, 0.0]));
        let h = AreaLighting::from_blend(&s, &look, Some(0.0), None, 1.0);
        assert_eq!(h.cloud_shadow, crate::weather::lighting::cloud_shadow_min_max(0.5));
        assert!((AreaLighting::cloud_sun_ratio(h.cloud_shadow, 0.5, 1.0) - 1.0).abs() < 1e-6);
        assert!((AreaLighting::cloud_sun_ratio(h.cloud_shadow, 0.5, 0.6) - 1.0).abs() < 1e-6);
    }

    /// Forest-mood: HL's directional in-scatter and `VolumetricNoise` reach the fog terms only
    /// when a volume sets them; noise needs a known tiling size.
    #[test]
    fn directional_inscatter_and_noise_terms() {
        let look = crate::render::HlLook::default();
        let h0 = look.height_fog.height_ue_cm.unwrap() as f64;
        let mut s = base_values(&look);
        let t = AreaLighting::from_blend(&s, &look, Some(h0), None, 1.0).vol.unwrap();
        assert_eq!(t.dir_inscatter, [0.0; 3]);
        assert_eq!((t.noise_min_max, t.noise_tiling_cm), ([1.0, 1.0], 0.0));
        // Potions classroom: UE's default colour, NoiseMinFactor 0, NoiseTilingSize 200.
        s.insert("Fog.DirectionalInscattering.DirectionalInscatteringColor".into(), struct_default("Fog.DirectionalInscattering.DirectionalInscatteringColor").unwrap());
        s.insert("Fog.DirectionalInscattering.DirectionalInscatteringIntensity".into(), PpVal::F(2.0));
        s.insert("Fog.VolumetricNoise.NoiseMinFactor".into(), PpVal::F(0.0));
        s.insert("Fog.VolumetricNoise.NoiseTilingSize".into(), PpVal::F(200.0));
        s.insert("Fog.VolumetricNoise.AddWindVelocity".into(), PpVal::V([5.0, 10.0, 20.0, 1.0]));
        let t = AreaLighting::from_blend(&s, &look, Some(h0), None, 1.0).vol.unwrap();
        assert_eq!(t.dir_inscatter, [0.5, 0.5, 0.25]);
        assert_eq!((t.noise_min_max, t.noise_tiling_cm, t.noise_wind_cm_s), ([0.0, 1.0], 200.0, [5.0, 10.0, 20.0]));
        // School dungeon: NoiseMinFactor 0.75 with no tiling size in the data: no noise.
        s.insert("Fog.VolumetricNoise.NoiseMinFactor".into(), PpVal::F(0.75));
        s.insert("Fog.VolumetricNoise.NoiseTilingSize".into(), PpVal::F(0.0));
        let t = AreaLighting::from_blend(&s, &look, Some(h0), None, 1.0).vol.unwrap();
        assert_eq!(t.noise_min_max, [1.0, 1.0]);
        assert_eq!(struct_default("Fog.VolumetricNoise.NoiseMaxFactor"), Some(PpVal::F(1.0)));
    }

    #[test]
    fn canonical_volumetric_group() {
        assert_eq!(canonical_key("Fog.VolumetricFog.VolumetricFogExtinctionScale"), "Fog.Volumetric.VolumetricFogExtinctionScale");
        assert_eq!(canonical_key("Fog.VolumetricNoise.NoiseMinFactor"), "Fog.VolumetricNoise.NoiseMinFactor");
        // Every applied key has a base value, so struct defaults of other components never leak in.
        let base = base_values(&crate::render::HlLook::default());
        for k in APPLIED {
            assert!(base.contains_key(*k), "{k}: no base value");
        }
    }

    #[test]
    fn apply_lights_initialises() {
        let mut app = App::new();
        app.init_resource::<AreaLighting>().add_systems(Update, apply_lights);
        app.world_mut().spawn((DirectionalLight::default(), crate::world::LevelSun));
        app.update();
        let mut w = app.world_mut();
        let mut q = w.query_filtered::<(), With<bevy::light::OpenhlPseudoLight>>();
        assert_eq!(q.iter(w).count(), 0);
        w.resource_mut::<AreaLighting>().sun_pseudo = true;
        app.update();
        w = app.world_mut();
        assert_eq!(q.iter(w).count(), 1);
    }
}
