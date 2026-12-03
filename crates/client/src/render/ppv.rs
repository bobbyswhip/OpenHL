//! HL's post-process volumes (docs/design/visuals.md, "HL post-process & grading").
//!
//! HL never grades with a LUT texture: it stacks UE post-process volumes and its own
//! `RenderSettingsVolume`s (named presets from `/RenderSettings/PostProcessing/D_*Settings`),
//! each weighted by a *blend domain* (indoors/outdoors, day/night, season, weather overcast,
//! named custom domains) and, when bounded, by the camera's distance to the brush
//! (`BlendRadius`). UE blends them in priority order (`OverridePostProcessSettings`: each
//! overridden property lerps towards the volume's value by the volume's weight).
//!
//! - **Extraction** ([`extract`], `openhl assets ppvolumes`, or in the background on the first
//!   run): every post-process / render-settings volume in a level the world streams, with its
//!   resolved overrides (presets flattened into UE `FPostProcessSettings` keys), priority, blend
//!   radius / weight, domains and world box, plus the curves they reference →
//!   `<cache>\<build>\look\ppvolumes.json` (outside the `rt` cache, like `daynight\`; its own
//!   [`DATA_VERSION`] makes stale files re-extract). Unbound volumes are kept only from
//!   always-loaded levels (`Overland_Global_Sky`); unbound volumes of other sublevels (dungeons,
//!   interiors) only apply while HL has those levels loaded, which this layer doesn't track.
//! - **Runtime** ([`PostFx`]): each frame the blend is re-evaluated for the active camera, the
//!   game's season, the weather's overcast, the day/night rig and whether the camera is in an
//!   interior region; the result feeds the grading LUT ([`super::grade`]), exposure bias and
//!   curve, bloom, vignette, chromatic aberration and AO.

use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::{Context, Result};
use bevy::prelude::*;
use serde::{Deserialize, Serialize};

use super::grade::{Grade, Section};
use super::tonemap::Film;

pub const DATA_FILE: &str = "ppvolumes.json";
/// Bump when [`PpData`] or what [`extract`] resolves changes (a stale file re-extracts).
/// v4: vault template levels' volumes placed once per vault instance (world index v20).
pub const DATA_VERSION: u32 = 4;

// ---------------------------------------------------------------------------
// Data
// ---------------------------------------------------------------------------

/// A resolved `FPostProcessSettings` value.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PpVal {
    F(f32),
    V([f32; 4]),
    /// Object path (curves, textures).
    S(String),
}

/// A blend-domain factor (multiplied into a volume's weight).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "k", content = "v")]
pub enum Domain {
    Season(String),
    Overcast,
    /// Camera inside (1) / outside (0); HL derives it from its probes.
    Indoors,
    Outdoors,
    Named(String),
    NamedOneMinus(String),
    OneMinus(Box<Domain>),
    Max(Vec<Domain>),
    /// `RenderSettingsCustomBlendDomainCurveRemap`: curve (key into [`PpData::curves`]) of the inner domain.
    Remap(Box<Domain>, String),
    /// A domain class this layer doesn't model (the volume is skipped).
    Unknown(String),
}

/// UE world box of a bounded volume (cm).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Obb {
    pub center: [f64; 3],
    /// UE quaternion (x, y, z, w).
    pub rotation: [f64; 4],
    pub half: [f64; 3],
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PpVolume {
    pub name: String,
    pub level: String,
    pub class: String,
    pub priority: f32,
    pub blend_radius_cm: f32,
    pub blend_weight: f32,
    /// `None` = unbound.
    pub bounds: Option<Obb>,
    /// `OutdoorsOnly` / `IndoorsOnly` (absent = both).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub indoors_outdoors: Option<String>,
    /// `DayOnly` / `NightOnly` (absent = both).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub day_night: Option<String>,
    /// `ClearOnly` / `OvercastOnly` (absent = both): HL's `ERenderSettingsVolumeOvercastType`
    /// (`Overcast` on render-settings volumes, `OvercastClearBlend` in a `BlendDomain`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overcast: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub domains: Vec<Domain>,
    /// Overridden `FPostProcessSettings` keys (presets flattened).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub settings: BTreeMap<String, PpVal>,
    /// `RenderSettingsCustomBlendDomainVolume`: named domains this volume raises.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sets_domains: Vec<(String, f32)>,
    /// HL's own `BlendRadius` (cm) when the stylised forest edge ramp widened this volume
    /// ([`apply_forest_edge_ramp`]; never on disk): the ramp's extra reach fades with the day rig.
    #[serde(skip)]
    pub hl_blend_radius_cm: Option<f32>,
}

/// One entry of a season's weather rotation (`/Weather/D_WeatherSequences`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WeatherSeq {
    pub name: String,
    /// `Common` / `Infrequent` / `Rare` / `VeryRare`.
    pub probability: String,
    /// The sequence's `SceneAction_WeatherSequenceOvercastConstant` (0 when it sets none).
    pub overcast: f32,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PpData {
    pub version: u32,
    pub build: String,
    pub volumes: Vec<PpVolume>,
    /// Float curves the volumes reference (object path → `[time, value]` keys, linear).
    pub curves: BTreeMap<String, Vec<[f32; 2]>>,
    /// HL's weather rotation per season (lowercase season → sequences).
    #[serde(default)]
    pub weather: BTreeMap<String, Vec<WeatherSeq>>,
    /// What was skipped and why (diagnostics).
    #[serde(default)]
    pub notes: Vec<String>,
}

// ---------------------------------------------------------------------------
// UE defaults and blending
// ---------------------------------------------------------------------------

/// UE 4.27 `FPostProcessSettings` defaults for the keys this layer reads.
pub fn ue_default(key: &str) -> Option<PpVal> {
    let one = PpVal::V([1.0; 4]);
    Some(match key {
        "WhiteTemp" => PpVal::F(6500.0),
        "WhiteTint" => PpVal::F(0.0),
        "ColorCorrectionShadowsMax" => PpVal::F(0.09),
        "ColorCorrectionHighlightsMin" => PpVal::F(0.5),
        "BlueCorrection" => PpVal::F(0.6),
        "ExpandGamut" => PpVal::F(1.0),
        "SceneColorTint" => one,
        "FilmSlope" => PpVal::F(0.88),
        "FilmToe" => PpVal::F(0.55),
        "FilmShoulder" => PpVal::F(0.26),
        "FilmBlackClip" => PpVal::F(0.0),
        "FilmWhiteClip" => PpVal::F(0.04),
        "BloomIntensity" => PpVal::F(0.675),
        "BloomThreshold" => PpVal::F(-1.0),
        "VignetteIntensity" => PpVal::F(0.4),
        "GrainIntensity" | "GrainJitter" | "SceneFringeIntensity" | "ChromaticAberrationStartOffset" | "AutoExposureBias" => PpVal::F(0.0),
        "AutoExposureLowPercent" => PpVal::F(80.0),
        "AutoExposureHighPercent" => PpVal::F(98.3),
        "AutoExposureSpeedUp" => PpVal::F(3.0),
        "AutoExposureSpeedDown" => PpVal::F(1.0),
        "AmbientOcclusionIntensity" => PpVal::F(0.5),
        "AmbientOcclusionRadius" => PpVal::F(200.0),
        "IndirectLightingIntensity" => PpVal::F(1.0),
        k if k.starts_with("ColorOffset") => PpVal::V([0.0; 4]),
        k if k.starts_with("ColorSaturation") || k.starts_with("ColorContrast") || k.starts_with("ColorGamma") || k.starts_with("ColorGain") => one,
        _ => return None,
    })
}

/// UE `OverridePostProcessSettings` for one volume: every overridden lerpable property moves
/// towards the volume's value by `w`; object references (curves, textures) switch.
pub fn blend_into(dst: &mut BTreeMap<String, PpVal>, src: &BTreeMap<String, PpVal>, w: f32) {
    if w <= 0.0 {
        return;
    }
    for (k, v) in src {
        let cur = dst.get(k).cloned().or_else(|| ue_default(k));
        let new = match (cur, v) {
            (Some(PpVal::F(a)), PpVal::F(b)) => PpVal::F(a + (b - a) * w),
            (Some(PpVal::V(a)), PpVal::V(b)) => PpVal::V([0, 1, 2, 3].map(|i| a[i] + (b[i] - a[i]) * w)),
            (_, v) => v.clone(),
        };
        dst.insert(k.clone(), new);
    }
}

/// What the domains are evaluated against.
#[derive(Clone, Debug, PartialEq)]
pub struct BlendContext {
    /// Lowercase season name (`fall`, `winter`, `spring`, `summer`).
    pub season: String,
    pub overcast: f32,
    pub indoors: f32,
    /// 1 = day rig .. 0 = night rig.
    pub dayness: f32,
    pub named: BTreeMap<String, f32>,
    /// Which interior lighting sublevels count as loaded (`mood`); `None` = no gating.
    pub gate: Option<mood::SublevelGate>,
}

impl Default for BlendContext {
    fn default() -> Self {
        BlendContext { season: "spring".into(), overcast: 0.0, indoors: 0.0, dayness: 1.0, named: default_named(), gate: None }
    }
}

/// Named custom domains outside any volume: we are on the Overland, not in a dungeon.
pub fn default_named() -> BTreeMap<String, f32> {
    BTreeMap::from([("OverlandPP".to_owned(), 1.0)])
}

pub(crate) fn curve_eval(keys: &[[f32; 2]], x: f32) -> f32 {
    match keys {
        [] => x,
        [k] => k[1],
        _ => {
            if x <= keys[0][0] {
                return keys[0][1];
            }
            for w in keys.windows(2) {
                if x <= w[1][0] {
                    let t = (x - w[0][0]) / (w[1][0] - w[0][0]).max(1e-6);
                    return w[0][1] + (w[1][1] - w[0][1]) * t;
                }
            }
            keys[keys.len() - 1][1]
        }
    }
}

impl Domain {
    pub fn eval(&self, cx: &BlendContext, curves: &BTreeMap<String, Vec<[f32; 2]>>) -> Option<f32> {
        Some(match self {
            Domain::Season(s) => (s.eq_ignore_ascii_case(&cx.season)) as u8 as f32,
            Domain::Overcast => cx.overcast,
            Domain::Indoors => cx.indoors,
            Domain::Outdoors => 1.0 - cx.indoors,
            Domain::Named(n) => cx.named.get(n).copied().unwrap_or(0.0),
            Domain::NamedOneMinus(n) => 1.0 - cx.named.get(n).copied().unwrap_or(0.0),
            Domain::OneMinus(d) => 1.0 - d.eval(cx, curves)?,
            Domain::Max(ds) => ds.iter().map(|d| d.eval(cx, curves)).collect::<Option<Vec<f32>>>()?.into_iter().fold(0.0, f32::max),
            Domain::Remap(d, c) => curve_eval(curves.get(c).map_or(&[][..], |k| k.as_slice()), d.eval(cx, curves)?),
            Domain::Unknown(_) => return None,
        }
        .clamp(0.0, 1.0))
    }
}

/// Distance (cm) from a UE point to a box, 0 inside.
pub fn obb_distance(b: &Obb, p: [f64; 3]) -> f64 {
    let d = [p[0] - b.center[0], p[1] - b.center[1], p[2] - b.center[2]];
    // Rotate by the conjugate quaternion into the box frame.
    let [qx, qy, qz, qw] = b.rotation;
    let (x, y, z) = (-qx, -qy, -qz);
    let t = [2.0 * (y * d[2] - z * d[1]), 2.0 * (z * d[0] - x * d[2]), 2.0 * (x * d[1] - y * d[0])];
    let l = [
        d[0] + qw * t[0] + (y * t[2] - z * t[1]),
        d[1] + qw * t[1] + (z * t[0] - x * t[2]),
        d[2] + qw * t[2] + (x * t[1] - y * t[0]),
    ];
    let o = [0usize, 1, 2].map(|i| (l[i].abs() - b.half[i]).max(0.0));
    (o[0] * o[0] + o[1] * o[1] + o[2] * o[2]).sqrt()
}

impl PpVolume {
    /// UE's spatial weight (`BlendWeight`, faded over `BlendRadius` outside the brush).
    pub fn spatial_weight(&self, cam_ue: Option<[f64; 3]>) -> f32 {
        self.spatial_weight_r(cam_ue, self.blend_radius_cm)
    }

    /// [`Self::spatial_weight`] with blend radius `radius_cm`.
    pub fn spatial_weight_r(&self, cam_ue: Option<[f64; 3]>, radius_cm: f32) -> f32 {
        match (&self.bounds, cam_ue) {
            (None, _) => self.blend_weight,
            (Some(_), None) => 0.0,
            (Some(b), Some(p)) => {
                let d = obb_distance(b, p);
                if d <= 0.0 {
                    self.blend_weight
                } else if d < radius_cm as f64 {
                    self.blend_weight * (1.0 - (d / radius_cm as f64) as f32)
                } else {
                    0.0
                }
            }
        }
    }

    /// Spatial weight × every domain factor (`None`: an unmodelled domain). A bounded volume
    /// from an interior's lighting sublevel the player is not inside weighs 0 (HL has that
    /// sublevel unloaded: [`mood::SublevelGate`]).
    pub fn weight(&self, cam_ue: Option<[f64; 3]>, cx: &BlendContext, curves: &BTreeMap<String, Vec<[f32; 2]>>) -> Option<f32> {
        let mut w = self.spatial_weight(cam_ue);
        // RC45: the stylised edge ramp's reach beyond HL's own radius is a daytime mood layer; at
        // night it fades with the day rig (the teal own-colour fog is a constant radiance, which the
        // night exposure turned into a grey-blue veil 250 m out of the forest).
        if let Some(hl) = self.hl_blend_radius_cm {
            w = edge_ramp_weight(self.spatial_weight_r(cam_ue, hl), w, cx.dayness, forest_edge_ramp_night());
        }
        if w <= 0.0 {
            return Some(0.0);
        }
        if self.bounds.is_some() && cx.gate.as_ref().is_some_and(|g| !g.passes(&self.level)) {
            return Some(0.0);
        }
        match self.indoors_outdoors.as_deref() {
            Some("OutdoorsOnly") => w *= 1.0 - cx.indoors,
            Some("IndoorsOnly") => w *= cx.indoors,
            _ => {}
        }
        match self.day_night.as_deref() {
            Some("DayOnly") => w *= cx.dayness,
            Some("NightOnly") => w *= 1.0 - cx.dayness,
            _ => {}
        }
        match self.overcast.as_deref() {
            Some("ClearOnly") => w *= 1.0 - cx.overcast,
            Some("OvercastOnly") => w *= cx.overcast,
            _ => {}
        }
        for d in &self.domains {
            w *= d.eval(cx, curves)?;
        }
        Some(w.clamp(0.0, 1.0))
    }
}

impl PpData {
    /// The named domains raised by custom-domain volumes around the camera (max over volumes),
    /// on top of [`default_named`]; `gate` as in [`PpVolume::weight`].
    pub fn named_domains(&self, cam_ue: Option<[f64; 3]>, gate: Option<&mood::SublevelGate>) -> BTreeMap<String, f32> {
        let mut named = default_named();
        for v in self.volumes.iter().filter(|v| !v.sets_domains.is_empty()) {
            let w = v.spatial_weight(cam_ue);
            if w <= 0.0 || (v.bounds.is_some() && gate.is_some_and(|g| !g.passes(&v.level))) {
                continue;
            }
            for (n, val) in &v.sets_domains {
                let e = named.entry(n.clone()).or_insert(0.0);
                *e = e.max(val * w);
            }
        }
        named
    }

    /// The blended settings at `cam_ue` (UE world cm; `None` = only unbound volumes).
    pub fn blend(&self, cam_ue: Option<[f64; 3]>, cx: &BlendContext) -> BTreeMap<String, PpVal> {
        let mut out = BTreeMap::new();
        let mut order: Vec<(f32, f32, &PpVolume)> = vec![];
        for v in self.volumes.iter().filter(|v| !v.settings.is_empty()) {
            if let Some(w) = v.weight(cam_ue, cx, &self.curves)
                && w > 0.0
            {
                order.push((v.priority, w, v));
            }
        }
        order.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (_, w, v) in order {
            blend_into(&mut out, &v.settings, w);
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Settings → Grade
// ---------------------------------------------------------------------------

fn f_of(s: &BTreeMap<String, PpVal>, k: &str) -> f32 {
    match s.get(k).cloned().or_else(|| ue_default(k)) {
        Some(PpVal::F(x)) => x,
        _ => 0.0,
    }
}

fn v_of(s: &BTreeMap<String, PpVal>, k: &str) -> [f32; 4] {
    match s.get(k).cloned().or_else(|| ue_default(k)) {
        Some(PpVal::V(v)) => v,
        Some(PpVal::F(x)) => [x, x, x, 1.0],
        _ => [1.0; 4],
    }
}

/// The scalar a blended settings map holds for `k` (UE default when not overridden).
pub fn scalar(s: &BTreeMap<String, PpVal>, k: &str) -> f32 {
    f_of(s, k)
}

pub fn grade_of(s: &BTreeMap<String, PpVal>) -> Grade {
    let sect = |suffix: &str| Section {
        saturation: v_of(s, &format!("ColorSaturation{suffix}")),
        contrast: v_of(s, &format!("ColorContrast{suffix}")),
        gamma: v_of(s, &format!("ColorGamma{suffix}")),
        gain: v_of(s, &format!("ColorGain{suffix}")),
        offset: v_of(s, &format!("ColorOffset{suffix}")),
    };
    let tint = v_of(s, "SceneColorTint");
    Grade {
        white_temp: f_of(s, "WhiteTemp"),
        white_tint: f_of(s, "WhiteTint"),
        global: sect(""),
        shadows: sect("Shadows"),
        midtones: sect("Midtones"),
        highlights: sect("Highlights"),
        shadows_max: f_of(s, "ColorCorrectionShadowsMax"),
        highlights_min: f_of(s, "ColorCorrectionHighlightsMin"),
        scene_tint: [tint[0], tint[1], tint[2]],
        blue_correction: f_of(s, "BlueCorrection"),
        expand_gamut: f_of(s, "ExpandGamut"),
        film: Film {
            slope: f_of(s, "FilmSlope"),
            toe: f_of(s, "FilmToe"),
            shoulder: f_of(s, "FilmShoulder"),
            black_clip: f_of(s, "FilmBlackClip"),
            white_clip: f_of(s, "FilmWhiteClip"),
        },
    }
}

/// Rounds a grade so tiny blend changes don't rebake the LUT (2 decimals on gains, 10 K…).
pub fn quantize(g: &Grade) -> Grade {
    let q = |x: f32, s: f32| (x / s).round() * s;
    let qs = |s: &Section| Section {
        saturation: s.saturation.map(|x| q(x, 0.005)),
        contrast: s.contrast.map(|x| q(x, 0.005)),
        gamma: s.gamma.map(|x| q(x, 0.005)),
        gain: s.gain.map(|x| q(x, 0.005)),
        offset: s.offset.map(|x| q(x, 0.0002)),
    };
    Grade {
        white_temp: q(g.white_temp, 10.0),
        white_tint: q(g.white_tint, 0.005),
        global: qs(&g.global),
        shadows: qs(&g.shadows),
        midtones: qs(&g.midtones),
        highlights: qs(&g.highlights),
        shadows_max: q(g.shadows_max, 0.005),
        highlights_min: q(g.highlights_min, 0.005),
        scene_tint: g.scene_tint.map(|x| q(x, 0.005)),
        blue_correction: q(g.blue_correction, 0.01),
        expand_gamut: q(g.expand_gamut, 0.01),
        film: Film {
            slope: q(g.film.slope, 0.005),
            toe: q(g.film.toe, 0.005),
            shoulder: q(g.film.shoulder, 0.005),
            black_clip: q(g.film.black_clip, 0.002),
            white_clip: q(g.film.white_clip, 0.002),
        },
    }
}

// ---------------------------------------------------------------------------
// Extraction
// ---------------------------------------------------------------------------

/// `<cache>\<build>\look\ppvolumes.json` of the newest build that has one at [`DATA_VERSION`].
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

pub fn load_cached() -> Option<PpData> {
    let f = find_cached()?;
    let mut d: PpData = serde_json::from_slice(&std::fs::read(&f).ok()?).ok()?;
    if d.version != DATA_VERSION {
        return None;
    }
    // The forest edge ramp ([`forest_edge_ramp_m`]): the HL data on disk stays as extracted.
    for v in &mut d.volumes {
        apply_forest_edge_ramp(v, forest_edge_ramp_m());
    }
    Some(d)
}

/// The Forbidden Forest's edge ramp, metres (`OPENHL_FOREST_EDGE_RAMP_M`; default
/// [`FOREST_EDGE_RAMP_M`], `0` = HL's own radii). Forest-mood research plan item 1
/// (`scratch/research/forest-mood.md` §8): every FF-specific volume is bounded and ramps over HL's
/// 50 m (the PPV and fog volume: Bevy z −800 → −850; the pseudo-sun box 15 m from z −900), so the
/// entrance woods between the arch (z −557) and −850 are the plain Overland stack in HL's data
/// too. This is the one stylised number of the pass: the three `HN_Regional_Lighting` forest
/// volumes (and `ForestClouds`) take `BlendRadius = max(HL, ramp)`, so the teal fog, the 4500 K
/// grade, vignette, grain and the dimmed sun fade in from 250 m out: ~55 % at the owner's spot
/// (z −741, 113 m outside the brush) instead of 0.
pub fn forest_edge_ramp_m() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_FOREST_EDGE_RAMP_M").ok().and_then(|v| v.trim().parse::<f32>().ok()).map_or(FOREST_EDGE_RAMP_M, |m| m.max(0.0)))
}

pub const FOREST_EDGE_RAMP_M: f32 = 250.0;

/// Whether `v` is one of the Forbidden Forest's regional volumes (`HN_Regional_Lighting`:
/// `PostProcessVolumeWithBlendDomain_Forbiden_Forest_DAy`, `BlendableGlobalLightingVolume_ForbiddenForest`,
/// `…_PseudoLight`, `…_ForestClouds`). The spider bowl and marsh volumes keep HL's radii.
pub fn is_forest_edge_volume(v: &PpVolume) -> bool {
    v.bounds.is_some()
        && v.level.ends_with("HN_Regional_Lighting")
        && ["Forbiden_Forest", "ForbiddenForest", "PseudoLight", "ForestClouds"].iter().any(|n| v.name.contains(n))
}

/// The forest volumes that take the sun away (`…_PseudoLight`: no surface light, no shadow, out of
/// the fog; `…_ForestClouds`: `CloudShadowMinMax` (0, 0)).
pub fn is_forest_sun_volume(v: &PpVolume) -> bool {
    ["PseudoLight", "ForestClouds"].iter().any(|n| v.name.contains(n))
}

/// `OPENHL_FOREST_EDGE_RAMP_SUN=1`: the edge ramp also widens the two sun volumes (RC44). Default
/// off (RC45 mood pass): they keep HL's own 15 m / 100 m radii, so the entrance woods between the
/// arch and the forest brush keep HL's full sun, and with it the volumetric fog's sun shafts through
/// the trees (RC44 dimmed the sun from z −610, to 0.49 at the owner's spot, so no shafts were seen).
/// The grade, vignette, grain and teal fog still ramp in over the 250 m.
pub fn forest_edge_ramp_sun() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_FOREST_EDGE_RAMP_SUN").is_ok_and(|v| v.trim() == "1"))
}

/// Widens a forest volume's blend radius to `ramp_m` (never narrows; `0` = no change).
pub fn apply_forest_edge_ramp(v: &mut PpVolume, ramp_m: f32) {
    apply_forest_edge_ramp_with(v, ramp_m, forest_edge_ramp_sun());
}

/// [`apply_forest_edge_ramp`] with the sun volumes' switch explicit (`sun` = widen them too).
pub fn apply_forest_edge_ramp_with(v: &mut PpVolume, ramp_m: f32, sun: bool) {
    if ramp_m > 0.0 && is_forest_edge_volume(v) && (sun || !is_forest_sun_volume(v)) && ramp_m * 100.0 > v.blend_radius_cm {
        v.hl_blend_radius_cm.get_or_insert(v.blend_radius_cm);
        v.blend_radius_cm = ramp_m * 100.0;
    }
}

/// `OPENHL_FOREST_EDGE_RAMP_NIGHT=1`: the edge ramp's extra reach holds at night too (RC44).
/// Default off (RC45): it fades with the day rig ([`edge_ramp_weight`]).
pub fn forest_edge_ramp_night() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_FOREST_EDGE_RAMP_NIGHT").is_ok_and(|v| v.trim() == "1"))
}

/// A ramped volume's spatial weight: HL's own (`w_hl`, its radius) or the ramp's (`w_ramp`) scaled
/// by the day rig weight (`dayness` 1 day .. 0 night), whichever is larger; `night` keeps the ramp.
pub fn edge_ramp_weight(w_hl: f32, w_ramp: f32, dayness: f32, night: bool) -> f32 {
    if night { w_ramp } else { w_hl.max(w_ramp * dayness.clamp(0.0, 1.0)) }
}

pub mod areafog;
pub mod dnlights;
pub mod heightfog;
pub mod mood;

#[cfg(not(target_arch = "wasm32"))]
pub use extract_impl::{extract_global_lighting, run};
#[cfg(not(target_arch = "wasm32"))]
pub use extract_impl::extract_world;

#[cfg(not(target_arch = "wasm32"))]
mod extract_impl {
    use std::collections::{BTreeMap, BTreeSet, HashMap};

    use anyhow::{Context, Result};
    use hlassets::{
        decode::{
            level::{Gatherer, Options},
            math::{D3, Xf},
        },
        locate,
        props::{Properties, Value},
        provider::Provider,
        zen::{ObjRef, Object},
    };

    use super::{DATA_FILE, DATA_VERSION, Domain, Obb, PpData, PpVal, PpVolume};

    const VOLUME_CLASSES: &[&str] = &[
        "PostProcessVolume",
        "PostProcessVolumeWithBlendDomain",
        "RenderSettingsVolume",
        "RenderSettingsComponent",
        "RenderSettingsExposureVolume",
        "RenderSettingsCustomBlendDomainVolume",
    ];
    const PRESETS: &[(&str, &str)] = &[
        ("ColorGrading", "/RenderSettings/PostProcessing/D_ColorGradingSettings"),
        ("Exposure", "/RenderSettings/PostProcessing/D_ExposureSettings"),
        ("Film", "/RenderSettings/PostProcessing/D_FilmSettings"),
        ("LensFX", "/RenderSettings/PostProcessing/D_LensFXSettings"),
        ("Bloom", "/RenderSettings/PostProcessing/D_BloomSettings"),
        ("Ambient", "/RenderSettings/PostProcessing/D_AmbientSettings"),
        ("PostProcessingGroup", "/RenderSettings/PostProcessing/D_PostProcessingSettings"),
    ];

    fn val(v: &Value) -> Option<PpVal> {
        Some(match v {
            Value::Float(x) => PpVal::F(*x),
            Value::Double(x) => PpVal::F(*x as f32),
            Value::Int(x) => PpVal::F(*x as f32),
            Value::Byte(x) => PpVal::F(*x as f32),
            Value::Bool(b) => PpVal::F(*b as u8 as f32),
            Value::Vector4(v) | Value::LinearColor(v) => PpVal::V(*v),
            Value::Vector(v) => PpVal::V([v[0], v[1], v[2], 1.0]),
            // Forest-mood: `FVector2D` (`Dir.Advanced.CloudShadowMinMax` (min, max)); the
            // `ForestClouds` volume serializes it, which the old converter dropped as "unknown".
            Value::Vector2D(v) => PpVal::V([v[0], v[1], 0.0, 0.0]),
            Value::Name(n) => PpVal::S(n.clone()),
            _ => return None,
        })
    }

    struct Ex<'p> {
        g: Gatherer<'p>,
        p: &'p Provider,
        /// Preset category → preset name → flattened keys.
        presets: HashMap<String, HashMap<String, BTreeMap<String, PpVal>>>,
        /// Preset groups (`D_PostProcessingSettings`): name → (category, preset name).
        groups: HashMap<String, Vec<(String, String)>>,
        curves: BTreeMap<String, Vec<[f32; 2]>>,
        notes: Vec<String>,
    }

    impl<'p> Ex<'p> {
        fn obj_path(&self, r: ObjRef) -> String {
            match r {
                ObjRef::Export { pkg, index } => self.p.header(pkg).map(|h| format!("{}.{}", h.path, h.exports[index as usize].name)).unwrap_or_default(),
                _ => self.p.obj_name(r).unwrap_or_default(),
            }
        }

        /// Object reference inside `o`'s properties → path; curve objects are read into `curves`.
        fn object_value(&mut self, o: &Object, i: i32) -> Option<PpVal> {
            let r = o.resolve(self.p, i);
            if r == ObjRef::Null {
                return None;
            }
            let path = self.obj_path(r);
            if !self.curves.contains_key(&path)
                && let Some(c) = self.g.obj(r)
                && let Some(keys) = c.props.strukt("FloatCurve").and_then(|f| f.array("Keys"))
            {
                let keys: Vec<[f32; 2]> = keys.iter().filter_map(Value::as_struct).map(|k| [k.f32("Time").unwrap_or(0.0), k.f32("Value").unwrap_or(0.0)]).collect();
                self.curves.insert(path.clone(), keys);
            }
            Some(PpVal::S(path))
        }

        /// Flattens an `FPostProcessSettings` struct: every `bOverride_X = true` key with its
        /// value (UE default when the value equals the default and wasn't serialized).
        fn engine_settings(&mut self, o: &Object, s: &Properties, out: &mut BTreeMap<String, PpVal>) {
            for p in &s.0 {
                let Some(key) = p.name.strip_prefix("bOverride_") else { continue };
                if p.value.as_bool() != Some(true) {
                    out.remove(key);
                    continue;
                }
                let v = match s.get(key) {
                    Some(Value::Object(i)) => self.object_value(o, *i),
                    Some(v) => val(v),
                    None => super::ue_default(key),
                };
                if let Some(v) = v {
                    out.insert(key.to_owned(), v);
                }
            }
        }

        /// A preset entry (one element of a `D_*Settings` array) → UE keys.
        fn preset_keys(category: &str, s: &Properties, out: &mut BTreeMap<String, PpVal>) {
            let section = |field: &str| match field {
                "ColorGradingGlobal" => Some(""),
                "ColorGradingShadows" => Some("Shadows"),
                "ColorGradingMidtones" => Some("Midtones"),
                "ColorGradingHighlights" => Some("Highlights"),
                _ => None,
            };
            for p in &s.0 {
                if let (Some(suffix), Some(sub)) = (section(&p.name), p.value.as_struct()) {
                    for q in &sub.0 {
                        let Some(k) = q.name.strip_prefix("bOverride_") else { continue };
                        if q.value.as_bool() == Some(true)
                            && let Some(v) = sub.get(k).and_then(val)
                        {
                            out.insert(format!("Color{k}{suffix}"), v);
                        }
                    }
                    continue;
                }
                if let Some(sub) = p.value.as_struct()
                    && matches!(p.name.as_str(), "Grain" | "ChromaticAberration" | "AdvancedAO" | "Advanced")
                {
                    for q in &sub.0 {
                        let Some(k) = q.name.strip_prefix("bOverride_") else { continue };
                        if q.value.as_bool() != Some(true) {
                            continue;
                        }
                        let Some(v) = sub.get(k).and_then(val) else { continue };
                        let key = match (p.name.as_str(), k) {
                            ("Grain", k) => format!("Grain{k}"),
                            ("ChromaticAberration", "StartOffset") => "ChromaticAberrationStartOffset".to_owned(),
                            (_, k) => k.to_owned(),
                        };
                        out.insert(key, v);
                    }
                    continue;
                }
                let Some(k) = p.name.strip_prefix("bOverride_") else { continue };
                if p.value.as_bool() != Some(true) {
                    continue;
                }
                let Some(v) = s.get(k).and_then(val) else { continue };
                let key = match (category, k) {
                    ("Bloom", "Intensity" | "Threshold" | "Method" | "DirtMaskIntensity") => format!("Bloom{k}"),
                    _ => k.to_owned(),
                };
                out.insert(key, v);
            }
        }

        fn load_presets(&mut self) {
            for (cat, pkg) in PRESETS {
                let Ok(h) = self.p.header_by_path(pkg) else {
                    self.notes.push(format!("preset table {pkg} missing"));
                    continue;
                };
                let Some(i) = h.main_export() else { continue };
                let Ok(o) = Object::load(self.p, h.clone(), i) else { continue };
                for e in o.props.array("Settings").unwrap_or(&[]).iter().filter_map(Value::as_struct) {
                    let Some(name) = e.name("Name").map(str::to_owned) else { continue };
                    if *cat == "PostProcessingGroup" {
                        let mut refs = vec![];
                        for (c, _) in PRESETS.iter().filter(|(c, _)| *c != "PostProcessingGroup") {
                            if e.bool(&format!("bOverride_{c}")) == Some(true)
                                && let Some(n) = e.strukt(c).and_then(|s| s.name("Name"))
                            {
                                refs.push(((*c).to_owned(), n.to_owned()));
                            }
                        }
                        self.groups.insert(name, refs);
                    } else {
                        let mut keys = BTreeMap::new();
                        Self::preset_keys(cat, e, &mut keys);
                        self.presets.entry((*cat).to_owned()).or_default().insert(name, keys);
                    }
                }
            }
        }

        fn apply_preset(&self, cat: &str, name: &str, out: &mut BTreeMap<String, PpVal>) {
            if let Some(k) = self.presets.get(cat).and_then(|m| m.get(name)) {
                out.extend(k.clone());
            }
        }

        fn domain(&mut self, r: ObjRef, depth: u32) -> Domain {
            if r == ObjRef::Null || depth > 6 {
                return Domain::Unknown("null".into());
            }
            let class = self.g.export_type(r);
            let Some(o) = self.g.obj(r) else { return Domain::Unknown(class) };
            let name_of = |o: &Object| o.props.strukt("Name").and_then(|n| n.name("Name")).map(str::to_owned).unwrap_or_default();
            match class.as_str() {
                c if c.starts_with("RenderSettingsCustomBlendDomainSeason") => Domain::Season(c.trim_start_matches("RenderSettingsCustomBlendDomainSeason").to_ascii_lowercase()),
                "WeatherCustomBlendDomainOvercast" => Domain::Overcast,
                "RenderSettingsCustomBlendDomainProbeIndoors" => Domain::Indoors,
                "RenderSettingsCustomBlendDomainOutdoors" => Domain::Outdoors,
                "RenderSettingsNamedCustomBlendDomainLibraryCustom" => Domain::Named(name_of(&o)),
                "RenderSettingsNamedCustomBlendDomainLibraryCustomOneMinus" => Domain::NamedOneMinus(name_of(&o)),
                "RenderSettingsCustomBlendDomainOneMinus" => {
                    let inner = o.props.object("Domain").map(|i| o.resolve(self.p, i)).unwrap_or(ObjRef::Null);
                    Domain::OneMinus(Box::new(self.domain(inner, depth + 1)))
                }
                "RenderSettingsCustomBlendDomainMax" => {
                    let refs: Vec<ObjRef> = o.props.array("Domains").unwrap_or(&[]).iter().filter_map(Value::as_object).map(|i| o.resolve(self.p, i)).collect();
                    Domain::Max(refs.into_iter().map(|r| self.domain(r, depth + 1)).collect())
                }
                "RenderSettingsCustomBlendDomainCurveRemap" => {
                    let inner = o.props.object("Domain").map(|i| o.resolve(self.p, i)).unwrap_or(ObjRef::Null);
                    let curve = o.props.object("Curve").and_then(|i| self.object_value(&o, i));
                    match curve {
                        Some(PpVal::S(c)) => Domain::Remap(Box::new(self.domain(inner, depth + 1)), c),
                        _ => self.domain(inner, depth + 1),
                    }
                }
                _ => Domain::Unknown(class),
            }
        }

        /// `BlendDomain` struct (UE volumes) → (indoors/outdoors, day/night, custom domains).
        fn blend_domain(&mut self, o: &Object, bd: &Properties) -> (Option<String>, Option<String>, Vec<Domain>) {
            let short = |s: &str| s.rsplit("::").next().unwrap_or(s).to_owned();
            let io = bd.name("IndoorsOutdoorsBlend").map(short).filter(|s| s != "IndoorsAndOutdoors");
            let dn = bd.name("DayNightBlend").map(short).filter(|s| s != "DayAndNight");
            let mut doms = vec![];
            for i in bd.array("CustomBlends").unwrap_or(&[]).iter().filter_map(Value::as_object) {
                let r = o.resolve(self.p, i);
                if r != ObjRef::Null {
                    doms.push(self.domain(r, 0));
                }
            }
            (io, dn, doms)
        }

        /// World box of a brush volume: its root component's convex hull, placed with the level.
        fn bounds(&mut self, actor: ObjRef, placement: Xf) -> Option<Obb> {
            let root = self.g.prop_obj(actor, "RootComponent").filter(|r| matches!(r, ObjRef::Export { .. }))?;
            let w = Xf::compose(self.g.component_level_xf(root, 0), placement);
            let bs = self.g.prop_obj(root, "BrushBodySetup").and_then(|b| self.g.obj(b))?;
            let agg = bs.props.strukt("AggGeom")?;
            let (mut lo, mut hi) = (D3::new(f64::MAX, f64::MAX, f64::MAX), D3::new(f64::MIN, f64::MIN, f64::MIN));
            for cv in agg.array("ConvexElems").unwrap_or(&[]).iter().filter_map(Value::as_struct) {
                for p in cv.array("VertexData").unwrap_or(&[]).iter().filter_map(Value::as_vector) {
                    let p = D3::from_f32(p);
                    lo = lo.min(p);
                    hi = hi.max(p);
                }
            }
            if lo.x > hi.x {
                return None;
            }
            let c = lo.add(hi).scale(0.5);
            let half = hi.sub(lo).scale(0.5).mul(D3::new(w.s.x.abs(), w.s.y.abs(), w.s.z.abs()));
            let center = w.apply(c);
            Some(Obb { center: center.arr(), rotation: [w.r.x, w.r.y, w.r.z, w.r.w], half: half.arr() })
        }

        /// HL's `SanctuaryLightingIdentityVolume`: its post-process component's priority and blend, over the
        /// volume's brush; settings left empty (the identity's fill them).
        fn identity_volume(&mut self, level: &str, placement: Xf, actor: ObjRef) -> Option<PpVolume> {
            let o = self.g.obj(actor)?;
            let comp = o.props.object("PostProcessComponent").map(|i| o.resolve(self.p, i)).filter(|r| matches!(r, ObjRef::Export { .. }))?;
            let c = self.g.obj(comp)?;
            let unbound = c.props.bool("bUnbound").unwrap_or(false);
            let bounds = if unbound { None } else { Some(self.bounds(actor, placement)?) };
            Some(PpVolume {
                name: o.name().to_owned(),
                level: level.to_owned(),
                class: "SanctuaryLightingIdentityVolume".into(),
                priority: c.props.f32("Priority").unwrap_or(0.0),
                blend_radius_cm: c.props.f32("BlendRadius").unwrap_or(100.0),
                blend_weight: c.props.f32("BlendWeight").unwrap_or(1.0),
                bounds,
                indoors_outdoors: None,
                day_night: None,
                overcast: None,
                domains: vec![],
                settings: BTreeMap::new(),
                sets_domains: vec![],
                hl_blend_radius_cm: None,
            })
        }

        fn volume(&mut self, level: &str, placement: Xf, r: ObjRef, class: &str, always_loaded: bool) -> Option<PpVolume> {
            let o = self.g.obj(r)?;
            let name = o.name().to_owned();
            if o.props.bool("bEnabled") == Some(false) {
                self.notes.push(format!("{level}: {name}: disabled"));
                return None;
            }
            let unbound = o.props.bool("bUnbound").or(o.props.bool("bUnbounded")).unwrap_or(class == "RenderSettingsComponent");
            if unbound && !always_loaded {
                self.notes.push(format!("{level}: {name}: unbound in a streamed sublevel (skipped)"));
                return None;
            }
            let mut settings = BTreeMap::new();
            // HL render-settings presets: the group first, then explicit categories.
            if let Some(pp) = o.props.strukt("PostProcessing") {
                let flag = |c: &str| pp.bool(&format!("bOverride_{c}")) != Some(false);
                if flag("PostProcessingGroup")
                    && let Some(g) = pp.strukt("PostProcessingGroup").and_then(|s| s.name("Name"))
                    && let Some(refs) = self.groups.get(g).cloned()
                {
                    for (c, n) in refs {
                        self.apply_preset(&c, &n, &mut settings);
                    }
                }
                for (c, _) in PRESETS.iter().filter(|(c, _)| *c != "PostProcessingGroup") {
                    if flag(c)
                        && let Some(n) = pp.strukt(c).and_then(|s| s.name("Name"))
                    {
                        self.apply_preset(c, n, &mut settings);
                    }
                }
            }
            // Engine settings: the archetype chain first, the instance last (struct deltas).
            let chain = self.g.chain(r);
            for co in chain.iter().rev() {
                for field in ["Settings", "EnginePostProcessSettings"] {
                    if let Some(s) = co.props.strukt(field) {
                        let s = s.clone();
                        self.engine_settings(co, &s, &mut settings);
                    }
                }
            }
            if o.props.bool("bExposureTweak") == Some(true)
                && let Some(t) = o.props.f32("ExposureTweak")
            {
                settings.insert("AutoExposureBias".into(), PpVal::F(t));
            }
            let (mut io, mut dn, mut domains) = match o.props.strukt("BlendDomain").cloned() {
                Some(bd) => self.blend_domain(&o, &bd),
                None => (None, None, vec![]),
            };
            let short = |s: &str| s.rsplit("::").next().unwrap_or(s).to_owned();
            let both = |s: &String| s != "ClearAndOvercast";
            let overcast = o
                .props
                .name("Overcast")
                .map(short)
                .filter(both)
                .or_else(|| o.props.strukt("BlendDomain").and_then(|bd| bd.name("OvercastClearBlend")).map(short).filter(both));
            if let Some(v) = o.props.name("IndoorsOutdoors").map(short).filter(|s| s != "IndoorsAndOutdoors" && s != "Both") {
                io = Some(v);
            }
            if let Some(v) = o.props.name("DayNight").map(short).filter(|s| s != "DayAndNight" && s != "Both") {
                dn = Some(v);
            }
            for i in o.props.array("CustomBlends").unwrap_or(&[]).iter().filter_map(Value::as_object) {
                let d = o.resolve(self.p, i);
                if d != ObjRef::Null {
                    domains.push(self.domain(d, 0));
                }
            }
            let sets_domains: Vec<(String, f32)> = o
                .props
                .array("Domains")
                .unwrap_or(&[])
                .iter()
                .filter_map(Value::as_struct)
                .filter_map(|d| Some((d.strukt("Name")?.name("Name")?.to_owned(), d.f32("Value").unwrap_or(1.0))))
                .collect();
            if settings.is_empty() && sets_domains.is_empty() {
                return None;
            }
            if let Some(u) = domains.iter().find(|d| matches!(d, Domain::Unknown(_))) {
                self.notes.push(format!("{level}: {name}: unmodelled blend domain {u:?}"));
            }
            let bounds = if unbound { None } else { self.bounds(r, placement) };
            if !unbound && bounds.is_none() {
                self.notes.push(format!("{level}: {name}: bounded volume without a brush (skipped)"));
                return None;
            }
            Some(PpVolume {
                name,
                level: level.to_owned(),
                class: class.to_owned(),
                priority: o.props.f32("Priority").unwrap_or(0.0),
                blend_radius_cm: o.props.f32("BlendRadius").unwrap_or(100.0),
                blend_weight: o.props.f32("BlendWeight").unwrap_or(1.0),
                bounds,
                indoors_outdoors: io,
                day_night: dn,
                overcast,
                domains,
                settings,
                sets_domains,
                hl_blend_radius_cm: None,
            })
        }
    }

    /// Where a level's volumes go: once per vault instance for a vault template level (world index
    /// v20, `WorldIndex::vault_placements`: one `Vault_*_Lighting` serves many vaults), else its one
    /// resolved placement.
    pub(super) fn level_placements(g: &mut Gatherer, vaults: &HashMap<String, Vec<Xf>>, level: &str) -> Vec<Xf> {
        instanced_placements(vaults, level).unwrap_or_else(|| vec![g.resolve_placement(level, 0)])
    }

    /// The vault instances placing `level` (any case, with or without `.umap`), if it is a vault level.
    pub(super) fn instanced_placements(vaults: &HashMap<String, Vec<Xf>>, level: &str) -> Option<Vec<Xf>> {
        vaults.get(&level.trim_end_matches(".umap").to_lowercase()).filter(|v| !v.is_empty()).cloned()
    }

    /// Reads every volume of the world's levels (see the module docs).
    pub fn extract(p: &Provider, build_id: &str) -> Result<PpData> {
        let rt = hlassets::export::world::rt_dir(&locate::cache_dir(build_id)?)?;
        let (ix, _) = hlassets::worldindex::load_or_build(p, build_id, &rt.join("index.json"), false)?;
        let mut levels: BTreeMap<String, bool> = BTreeMap::new();
        for r in &ix.regions {
            for l in r.detail.iter().chain(&r.proxy).chain(&r.objects_only).chain(r.seasonal.values().flatten()) {
                let l = l.trim_end_matches(".umap").to_owned();
                let e = levels.entry(l).or_insert(false);
                *e |= r.always_loaded;
            }
        }
        let mut ex = Ex {
            g: Gatherer::new(p, Options { world_mode: true, radius_cm: None, origin: D3::new(0.0, 0.0, 0.0), no_placement: false }),
            p,
            presets: HashMap::new(),
            groups: HashMap::new(),
            curves: BTreeMap::new(),
            notes: vec![],
        };
        ex.g.streamer_hints = ix.hints().into_iter().map(|(k, v)| (k.to_ascii_lowercase(), v)).collect();
        let vaults = ix.vault_placements();
        ex.load_presets();
        let mut volumes = vec![];
        let mut seen = BTreeSet::new();
        for (level, always) in &levels {
            if !seen.insert(level.to_ascii_lowercase()) {
                continue;
            }
            let Ok(h) = p.header_by_path(level) else { continue };
            let hits: Vec<(usize, String)> = (0..h.exports.len())
                .filter(|&i| !h.exports[i].is_template() && h.exports[i].data_offset != u64::MAX)
                .map(|i| (i, p.class_name(&h, i)))
                .filter(|(_, c)| VOLUME_CLASSES.contains(&c.as_str()))
                .collect();
            if hits.is_empty() {
                continue;
            }
            // A vault template level (index v20) is placed once per vault instance; anything else once.
            for placement in level_placements(&mut ex.g, &vaults, &h.path) {
                for (i, class) in &hits {
                    let r = ObjRef::Export { pkg: h.id, index: *i as u32 };
                    if let Some(v) = ex.volume(&h.path, placement, r, class, *always) {
                        volumes.push(v);
                    }
                }
            }
        }
        // Curves referenced by settings (exposure compensation curves) are read on the way.
        let weather = weather_rotation(p, &mut ex.notes);
        Ok(PpData { version: DATA_VERSION, build: build_id.to_owned(), volumes, curves: ex.curves, weather, notes: ex.notes })
    }

    /// A separate world's own volumes (a dungeon's in-level PPV / render-settings volumes: HL's
    /// exposure range and bias for that cave, its distance fog), every level counting as always
    /// loaded (the world is one always-loaded region). Read from the world's cached index
    /// (`<rt>/worlds/<key>/index.json`, written when it was entered). No weather table.
    pub fn extract_world(p: &Provider, build_id: &str, key: &str) -> Result<PpData> {
        let rt = hlassets::export::world::rt_dir(&locate::cache_dir(build_id)?)?;
        let (ix, _) = hlassets::worldindex::load_or_build_separate_world(p, build_id, key, &rt.join("worlds").join(hlassets::export::sanitize(key)).join("index.json"), false)?;
        let mut ex = Ex {
            g: Gatherer::new(p, Options { world_mode: true, radius_cm: None, origin: D3::new(0.0, 0.0, 0.0), no_placement: false }),
            p,
            presets: HashMap::new(),
            groups: HashMap::new(),
            curves: BTreeMap::new(),
            notes: vec![],
        };
        ex.load_presets();
        let mut volumes = vec![];
        let mut seen = BTreeSet::new();
        // ror-shell: HL's `SanctuaryLightingIdentityVolume` (the Room): HL fills its post-process
        // component with the lighting identity's settings at run time.
        let mut identity_volume: Option<PpVolume> = None;
        for level in ix.regions.iter().flat_map(|r| r.detail.iter()) {
            let level = level.trim_end_matches(".umap");
            if !seen.insert(level.to_ascii_lowercase()) {
                continue;
            }
            let Ok(h) = p.header_by_path(level) else { continue };
            let placement = ex.g.resolve_placement(&h.path, 0);
            for i in 0..h.exports.len() {
                if h.exports[i].is_template() || h.exports[i].data_offset == u64::MAX {
                    continue;
                }
                let class = p.class_name(&h, i);
                if class == "SanctuaryLightingIdentityVolume" && crate::render::sanctuary::look_enabled() {
                    identity_volume = ex.identity_volume(&h.path, placement, ObjRef::Export { pkg: h.id, index: i as u32 }).or(identity_volume);
                    continue;
                }
                if !VOLUME_CLASSES.contains(&class.as_str()) {
                    continue;
                }
                if let Some(v) = ex.volume(&h.path, placement, ObjRef::Export { pkg: h.id, index: i as u32 }, &class, true) {
                    volumes.push(v);
                }
            }
        }
        // One volume per identity, each gated by its named domain (`render::sanctuary::select_identity_look`
        // raises the Room's).
        if let Some(base) = identity_volume {
            match crate::render::sanctuary::extract_impl::identity_assets(p) {
                Ok((assets, notes)) => {
                    ex.notes.extend(notes);
                    for (id, da) in assets {
                        let (Some(id), Some(s)) = (id, da.props.strukt("IdentitySettings").and_then(|s| s.strukt("PostProcessSettings")).cloned()) else { continue };
                        let mut settings = BTreeMap::new();
                        ex.engine_settings(&da, &s, &mut settings);
                        let mut v = base.clone();
                        v.name = format!("{}:{id:?}", base.name);
                        v.domains = vec![Domain::Named(crate::render::sanctuary::identity_domain(id))];
                        v.settings = settings;
                        volumes.push(v);
                    }
                }
                Err(e) => ex.notes.push(format!("{key}: no lighting identities: {e:#}")),
            }
        }
        Ok(PpData { version: DATA_VERSION, build: build_id.to_owned(), volumes, curves: ex.curves, weather: BTreeMap::new(), notes: ex.notes })
    }

    /// `/Weather/D_WeatherSequences`: each season's sequences with their overcast constant.
    fn weather_rotation(p: &Provider, notes: &mut Vec<String>) -> BTreeMap<String, Vec<super::WeatherSeq>> {
        let mut out = BTreeMap::new();
        let Ok(h) = p.header_by_path("/Weather/D_WeatherSequences") else {
            notes.push("weather: D_WeatherSequences missing".into());
            return out;
        };
        let Some(o) = h.main_export().and_then(|i| Object::load(p, h.clone(), i).ok()) else { return out };
        for season in ["Spring", "Summer", "Fall", "Winter"] {
            let mut seqs = vec![];
            for e in o.props.array(&format!("{season}Sequences")).unwrap_or(&[]).iter().filter_map(Value::as_struct) {
                let name = e.name("Name").unwrap_or_default().to_owned();
                let probability = e.name("Probability").map(|s| s.rsplit("::").next().unwrap_or(s).to_owned()).unwrap_or_default();
                let overcast = e.soft("Sequence").map_or(0.0, |path| sequence_overcast(p, path.split('.').next().unwrap_or(path)));
                seqs.push(super::WeatherSeq { name, probability, overcast });
            }
            out.insert(season.to_ascii_lowercase(), seqs);
        }
        out
    }

    fn sequence_overcast(p: &Provider, pkg: &str) -> f32 {
        let Ok(h) = p.header_by_path(pkg) else { return 0.0 };
        (0..h.exports.len())
            .filter(|&i| p.class_name(&h, i) == "SceneAction_WeatherSequenceOvercastConstant")
            .filter_map(|i| Object::load(p, h.clone(), i).ok())
            .map(|o| o.props.f32("Overcast").unwrap_or(0.0))
            .fold(0.0, f32::max)
    }

    /// Opens the install, extracts and writes [`DATA_FILE`]; returns its path. Also writes the
    /// global lighting volumes ([`super::areafog::DATA_FILE`]) next to it.
    pub fn run() -> Result<std::path::PathBuf> {
        let install = locate::find_install()?;
        let p = crate::world::direct::shared_provider()?; // one provider for every first-run extractor (one install index, one bounded header cache)
        let data = extract(&p, &install.build_id)?;
        let dir = locate::cache_dir(&install.build_id)?.join("look");
        std::fs::create_dir_all(&dir).context("look cache dir")?;
        let f = dir.join(DATA_FILE);
        std::fs::write(&f, serde_json::to_vec_pretty(&data)?)?;
        let gl = extract_global_lighting(&p, &install.build_id)?;
        println!("global lighting: {}", gl.describe());
        std::fs::write(dir.join(super::areafog::DATA_FILE), serde_json::to_vec_pretty(&gl)?)?;
        let dn = extract_daynight_lights(&p, &install.build_id)?;
        println!("day/night-driven lights: {}", dn.describe());
        std::fs::write(dir.join(super::dnlights::DATA_FILE), serde_json::to_vec_pretty(&dn)?)?;
        let cards = crate::render::fogcards::extract(&p, &install.build_id)?;
        println!("mood cards: {} placements, {} fog curves", cards.cards.len(), cards.curves.len());
        match crate::render::groundfog::export_noise(&p, &dir) {
            Ok(()) => println!("ground fog noise: {}", crate::render::groundfog::NOISE_FILE),
            Err(e) => println!("ground fog noise: {e:#}"),
        }
        std::fs::write(dir.join(crate::render::fogcards::DATA_FILE), serde_json::to_vec_pretty(&cards)?)?;
        let clip = crate::render::lightclip::extract(&p, &install.build_id)?;
        println!("light clipping: {} fixtures ({} notes)", clip.fixtures.len(), clip.notes.len());
        std::fs::write(dir.join(crate::render::lightclip::DATA_FILE), serde_json::to_vec_pretty(&clip)?)?;
        Ok(f)
    }

    // -----------------------------------------------------------------------
    // Global lighting volumes (super::areafog)
    // -----------------------------------------------------------------------

    use super::areafog::{GlData, GlOp, GlVolume, Mode};

    const GL_VOLUME_CLASSES: &[&str] = &["BlendableGlobalLightingVolume", "BlendableGlobalLightingVolumeFog", "BlendableGlobalLightingVolumeFogRelative"];
    /// Parameter groups of the fog structs (inline on the fog volumes).
    const FOG_GROUPS: &[&str] = &["Basic", "Second", "DirectionalInscattering", "Volumetric", "VolumetricLighting"];

    /// Blendable field → key prefix.
    fn param_prefix(field: &str) -> Option<&'static str> {
        Some(match field {
            "ExpHeightFogParameters" => "Fog",
            "SkyAtmosphereParameters" => "Sky",
            "SkyLightParameters" => "SkyLight",
            "DirectionalLightParameters" => "Dir",
            "SecondaryDirectionalLightParameters" => "Dir2",
            "CloudsPresetParameters" => "Clouds",
            _ => return None,
        })
    }

    fn gl_val(v: &Value) -> Option<PpVal> {
        match v {
            Value::Color(c) => Some(PpVal::V([0, 1, 2, 3].map(|i| srgb_to_linear(c[i] as f32 / 255.0)))),
            Value::Name(n) if n.starts_with("EAdjustedValueBooleanMode::") => Some(PpVal::F(n.ends_with("::On") as u8 as f32)),
            Value::Object(_) | Value::SoftObject { .. } => None,
            v => val(v),
        }
    }

    /// UE `FColor` → linear (UE converts colour properties with the sRGB curve).
    fn srgb_to_linear(c: f32) -> f32 {
        if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    }

    /// `Group.bOverride_X` + `Group.X` (override style): every overridden property is a set.
    fn override_ops(prefix: &str, groups: &Properties, ops: &mut Vec<GlOp>, notes: &mut Vec<String>, only: Option<&[&str]>) {
        for g in &groups.0 {
            if only.is_some_and(|o| !o.contains(&g.name.as_str())) {
                continue;
            }
            let Some(s) = g.value.as_struct() else { continue };
            for p in &s.0 {
                let Some(k) = p.name.strip_prefix("bOverride_") else { continue };
                if p.value.as_bool() != Some(true) {
                    continue;
                }
                let key = format!("{prefix}.{}.{k}", g.name);
                let v = match s.get(k) {
                    Some(v) => gl_val(v),
                    None => super::areafog::struct_default(&key),
                };
                match v {
                    Some(value) => ops.push(GlOp { key, mode: Mode::Set, value }),
                    None => notes.push(format!("{key}: overridden at an unknown struct default (skipped)")),
                }
            }
        }
    }

    /// `Group.X = {Mode, Value}` (relative style).
    fn relative_ops(prefix: &str, groups: &Properties, ops: &mut Vec<GlOp>, only: Option<&[&str]>) {
        for g in &groups.0 {
            if only.is_some_and(|o| !o.contains(&g.name.as_str())) {
                continue;
            }
            let Some(s) = g.value.as_struct() else { continue };
            for p in &s.0 {
                let Some(adj) = p.value.as_struct() else { continue };
                let raw = adj.get("Value");
                let boolean = raw.and_then(Value::as_name).is_some_and(|n| n.starts_with("EAdjustedValueBooleanMode::"));
                let mode = match adj.name("Mode").map(|m| m.rsplit("::").next().unwrap_or(m)) {
                    Some("Set") => Mode::Set,
                    Some("Add") => Mode::Add,
                    Some("Multiply") => Mode::Mul,
                    // A boolean adjustment carries only its value (On / Off).
                    None if boolean => Mode::Set,
                    _ => continue,
                };
                // An unserialized value is the struct default (0; 1 would be a no-op multiply).
                let value = raw.and_then(gl_val).unwrap_or(PpVal::F(0.0));
                ops.push(GlOp { key: format!("{prefix}.{}.{}", g.name, p.name), mode, value });
            }
        }
    }

    impl Ex<'_> {
        /// The adjustments of one parameter object (`*ParamsOverride*`, `*ParamsRelative*`, `*ParamsFull`).
        fn param_ops(&mut self, prefix: &str, r: ObjRef, ops: &mut Vec<GlOp>) {
            if r == ObjRef::Null {
                return;
            }
            let class = self.g.export_type(r);
            let Some(o) = self.g.obj(r) else { return };
            if class.contains("ParamsRelative") {
                relative_ops(prefix, &o.props, ops, None);
            } else if let Some(params) = o.props.strukt("Parameters") {
                if class.contains("ParamsOverride") {
                    override_ops(prefix, params, ops, &mut self.notes, None);
                } else {
                    // `*ParamsFull`: a complete set; the serialized values are the deltas.
                    for g in &params.0 {
                        let Some(s) = g.value.as_struct() else { continue };
                        for p in &s.0 {
                            if let Some(value) = gl_val(&p.value) {
                                ops.push(GlOp { key: format!("{prefix}.{}.{}", g.name, p.name), mode: Mode::Set, value });
                            }
                        }
                    }
                }
            } else if class.contains("ParamsOverride") {
                // `*ParamsOverrideFog` / `…VolumetricFog` / `…Simple`: the groups without the
                // `Parameters` wrapper.
                let props = o.props.clone();
                override_ops(prefix, &props, ops, &mut self.notes, None);
            } else if prefix != "Clouds" && !o.props.is_empty() {
                self.notes.push(format!("{class}: unread parameter layout"));
            }
        }

        fn gl_volume(&mut self, level: &str, placement: Xf, r: ObjRef, class: &str, always_loaded: bool) -> Option<GlVolume> {
            let o = self.g.obj(r)?;
            let name = o.name().to_owned();
            if o.props.bool("bEnabled") == Some(false) {
                return None;
            }
            let unbound = o.props.bool("bUnbounded").or(o.props.bool("bUnbound")).unwrap_or(false);
            if unbound && !always_loaded {
                self.notes.push(format!("{level}: {name}: unbound in a streamed sublevel (skipped)"));
                return None;
            }
            let mut ops = vec![];
            match class {
                "BlendableGlobalLightingVolumeFog" => override_ops("Fog", &o.props, &mut ops, &mut self.notes, Some(FOG_GROUPS)),
                "BlendableGlobalLightingVolumeFogRelative" => relative_ops("Fog", &o.props, &mut ops, Some(FOG_GROUPS)),
                _ => {}
            }
            if let Some(i) = o.props.object("GlobalLightingBlendable") {
                let b = o.resolve(self.p, i);
                let bclass = self.g.export_type(b);
                if let Some(bo) = self.g.obj(b) {
                    if bclass == "GlobalLightingBlendableDirectionalLightsOff" {
                        ops.push(GlOp { key: "Dir.Basic.Off".into(), mode: Mode::Set, value: PpVal::F(1.0) });
                    }
                    for p in &bo.props.0 {
                        let (Some(prefix), Some(i)) = (param_prefix(&p.name), p.value.as_object()) else { continue };
                        let pr = bo.resolve(self.p, i);
                        self.param_ops(prefix, pr, &mut ops);
                    }
                }
            }
            if ops.is_empty() {
                return None;
            }
            let (io, dn, domains) = match o.props.strukt("BlendDomain").cloned() {
                Some(bd) => self.blend_domain(&o, &bd),
                None => (None, None, vec![]),
            };
            let short = |s: &str| s.rsplit("::").next().unwrap_or(s).to_owned();
            let overcast = o.props.strukt("BlendDomain").and_then(|bd| bd.name("OvercastClearBlend")).map(short).filter(|s| s != "ClearAndOvercast");
            if let Some(u) = domains.iter().find(|d| matches!(d, Domain::Unknown(_))) {
                self.notes.push(format!("{level}: {name}: unmodelled blend domain {u:?}"));
            }
            let bounds = if unbound { None } else { self.bounds(r, placement) };
            if !unbound && bounds.is_none() {
                self.notes.push(format!("{level}: {name}: bounded volume without a brush (skipped)"));
                return None;
            }
            Some(GlVolume {
                vol: PpVolume {
                    name,
                    level: level.to_owned(),
                    class: class.to_owned(),
                    priority: o.props.f32("Priority").unwrap_or(0.0),
                    blend_radius_cm: o.props.f32("BlendRadius").unwrap_or(100.0),
                    blend_weight: o.props.f32("BlendWeight").unwrap_or(1.0),
                    bounds,
                    indoors_outdoors: io,
                    day_night: dn,
                    overcast,
                    domains,
                    settings: BTreeMap::new(),
                    sets_domains: vec![],
                    hl_blend_radius_cm: None,
                },
                ops,
                fog_z_mode: o.props.name("FogZMode").map(short),
            })
        }
    }

    /// Every global lighting volume of the world's levels (see `super::areafog`).
    // -----------------------------------------------------------------------
    // Day/night-driven local lights (super::dnlights)
    // -----------------------------------------------------------------------

    /// Every `DayNightAtmosphereLightControllerComponent` in a level the world streams, keyed
    /// like the `level.json` light `source` (`<Level>:<Actor>.<LightComponent>`).
    pub fn extract_daynight_lights(p: &Provider, build_id: &str) -> Result<super::dnlights::DnLightsData> {
        use super::dnlights::{DATA_VERSION as DN_VERSION, DnLightCtl, DnLightsData};
        let rt = hlassets::export::world::rt_dir(&locate::cache_dir(build_id)?)?;
        let (ix, _) = hlassets::worldindex::load_or_build(p, build_id, &rt.join("index.json"), false)?;
        let mut levels: BTreeSet<String> = BTreeSet::new();
        for r in &ix.regions {
            for l in r.detail.iter().chain(&r.proxy).chain(&r.objects_only).chain(r.seasonal.values().flatten()) {
                levels.insert(l.trim_end_matches(".umap").to_owned());
            }
        }
        let mut out = DnLightsData { version: DN_VERSION, build: build_id.to_owned(), ..Default::default() };
        let mut curves: BTreeMap<String, Vec<[f32; 2]>> = BTreeMap::new();
        let mut seen = BTreeSet::new();
        for level in &levels {
            if !seen.insert(level.to_ascii_lowercase()) {
                continue;
            }
            let Ok(h) = p.header_by_path(level) else { continue };
            let leaf = h.path.rsplit('/').next().unwrap_or(&h.path).to_owned();
            for i in 0..h.exports.len() {
                let e = &h.exports[i];
                if e.is_template() || e.data_offset == u64::MAX || p.class_name(&h, i) != "DayNightAtmosphereLightControllerComponent" {
                    continue;
                }
                let Ok(o) = Object::load(p, h.clone(), i) else { continue };
                // The light component it drives (`AttachParent`) and the actor owning it.
                let light_ref = o.props.object("AttachParent").map(|r| o.resolve(p, r));
                // Its WB light function texture (the forest gobo), on the light or its archetype.
                let light_function = light_ref.and_then(|r| {
                    let mut cur = r;
                    for _ in 0..3 {
                        let l = Object::load_ref(p, cur).ok()?;
                        if let Some(t) = l.props.object("wLightFunctionTexture").map(|t| l.resolve(p, t)).filter(|t| *t != ObjRef::Null) {
                            return p.obj_package_path(t);
                        }
                        let next = l.template(p);
                        if next == ObjRef::Null || next == cur {
                            return None;
                        }
                        cur = next;
                    }
                    None
                });
                let comp = match light_ref {
                    Some(ObjRef::Export { pkg, index }) if pkg == h.id => h.exports[index as usize].name.clone(),
                    Some(r) => p.obj_name(r).unwrap_or_default().rsplit('.').next().unwrap_or("").to_owned(),
                    None => String::new(),
                };
                let actor = match p.resolve(&h, e.outer) {
                    ObjRef::Export { index, .. } if (index as usize) < h.exports.len() => h.exports[index as usize].name.clone(),
                    _ => String::new(),
                };
                if comp.is_empty() || actor.is_empty() {
                    out.notes.push(format!("{}: {}: no light / actor", h.path, e.name));
                    continue;
                }
                let Some(curve_ref) = o.props.object("Intensity").map(|r| o.resolve(p, r)).filter(|r| *r != ObjRef::Null) else {
                    out.notes.push(format!("{}: {}.{}: no Intensity curve", h.path, actor, comp));
                    continue;
                };
                let curve = match curve_ref {
                    ObjRef::Export { pkg, index } => p.header(pkg).map(|ch| format!("{}.{}", ch.path, ch.exports[index as usize].name)).unwrap_or_default(),
                    r => p.obj_name(r).unwrap_or_default(),
                };
                if !curves.contains_key(&curve) {
                    let keys: Vec<[f32; 2]> = Object::load_ref(p, curve_ref)
                        .ok()
                        .and_then(|c| c.props.strukt("FloatCurve").and_then(|f| f.array("Keys")).map(|k| k.iter().filter_map(Value::as_struct).map(|k| [k.f32("Time").unwrap_or(0.0), k.f32("Value").unwrap_or(0.0)]).collect()))
                        .unwrap_or_default();
                    curves.insert(curve.clone(), keys);
                }
                let keys = curves[&curve].clone();
                if keys.is_empty() {
                    out.notes.push(format!("{}: {}.{}: curve {curve} unreadable", h.path, actor, comp));
                    continue;
                }
                let sky = o.props.strukt("SkyParams");
                let modf = |g: &str| sky.and_then(|s| s.strukt(g)).and_then(|s| s.f32("LightIntensityMod")).unwrap_or(1.0);
                out.lights.insert(format!("{leaf}:{actor}.{comp}"), DnLightCtl { curve: curve.clone(), keys, sun_mod: modf("SunParams"), moon_mod: modf("MoonParams"), light_function });
            }
        }
        out.notes.sort();
        Ok(out)
    }

    pub fn extract_global_lighting(p: &Provider, build_id: &str) -> Result<GlData> {
        let rt = hlassets::export::world::rt_dir(&locate::cache_dir(build_id)?)?;
        let (ix, _) = hlassets::worldindex::load_or_build(p, build_id, &rt.join("index.json"), false)?;
        let mut levels: BTreeMap<String, bool> = BTreeMap::new();
        for r in &ix.regions {
            for l in r.detail.iter().chain(&r.proxy).chain(&r.objects_only).chain(r.seasonal.values().flatten()) {
                let e = levels.entry(l.trim_end_matches(".umap").to_owned()).or_insert(false);
                *e |= r.always_loaded;
            }
        }
        let mut ex = Ex {
            g: Gatherer::new(p, Options { world_mode: true, radius_cm: None, origin: D3::new(0.0, 0.0, 0.0), no_placement: false }),
            p,
            presets: HashMap::new(),
            groups: HashMap::new(),
            curves: BTreeMap::new(),
            notes: vec![],
        };
        ex.g.streamer_hints = ix.hints().into_iter().map(|(k, v)| (k.to_ascii_lowercase(), v)).collect();
        let vaults = ix.vault_placements();
        let mut volumes = vec![];
        let mut seen = BTreeSet::new();
        for (level, always) in &levels {
            if !seen.insert(level.to_ascii_lowercase()) {
                continue;
            }
            let Ok(h) = p.header_by_path(level) else { continue };
            let hits: Vec<(usize, String)> = (0..h.exports.len())
                .filter(|&i| !h.exports[i].is_template() && h.exports[i].data_offset != u64::MAX)
                .map(|i| (i, p.class_name(&h, i)))
                .filter(|(_, c)| GL_VOLUME_CLASSES.contains(&c.as_str()))
                .collect();
            if hits.is_empty() {
                continue;
            }
            for placement in level_placements(&mut ex.g, &vaults, &h.path) {
                for (i, class) in &hits {
                    let r = ObjRef::Export { pkg: h.id, index: *i as u32 };
                    if let Some(v) = ex.gl_volume(&h.path, placement, r, class, *always) {
                        volumes.push(v);
                    }
                }
            }
        }
        ex.notes.sort();
        ex.notes.dedup();
        let mut d = GlData { version: super::areafog::DATA_VERSION, build: build_id.to_owned(), volumes, curves: ex.curves, notes: ex.notes };
        d.canonicalize();
        Ok(d)
    }
}

// ---------------------------------------------------------------------------
// Runtime
// ---------------------------------------------------------------------------

/// The blended post-process state for the active camera (see the module docs).
#[derive(Resource, Clone, Debug, PartialEq)]
pub struct PostFx {
    pub settings: BTreeMap<String, PpVal>,
    pub grade: Grade,
    /// Where the volumes came from ("ppvolumes", "atmosphere.json", "built-in").
    pub source: &'static str,
}

/// The extracted volumes (None until loaded / when unavailable).
#[derive(Resource, Default)]
pub struct PpVolumes(pub Option<std::sync::Arc<PpData>>);

/// The current separate world's own volumes (`extract_impl::extract_world`), by world key: used in
/// place of the Overland's while the client renders that world (RC40 render-152: the dungeons ran
/// on the Overland's exposure and read as a milky daylight wash; HL's Cairn_Dungeon_8 carries
/// `PostProcessVolume_Occlusion` with AutoExposureBias -2, EV -6..1.5). `OPENHL_DUNGEON_PPV=0`: off.
#[derive(Resource, Default)]
pub struct DungeonPpVolumes {
    pub key: Option<String>,
    pub data: Option<std::sync::Arc<PpData>>,
    #[cfg(not(target_arch = "wasm32"))]
    task: Option<(String, std::sync::Arc<std::sync::Mutex<Option<Result<PpData>>>>)>,
}

/// `OPENHL_DUNGEON_PPV=0`: dungeons keep the Overland's volumes (pre-RC41).
pub fn dungeon_ppv_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_DUNGEON_PPV").map_or(true, |v| v != "0"))
}

impl DungeonPpVolumes {
    /// The volumes for world `key`, once extracted.
    pub fn for_world(&self, key: &str) -> Option<&std::sync::Arc<PpData>> {
        self.data.as_ref().filter(|_| self.key.as_deref() == Some(key))
    }
}

/// Extracts the current separate world's volumes in the background the first time it is rendered.
#[cfg(not(target_arch = "wasm32"))]
pub fn load_dungeon_volumes(mut dv: ResMut<DungeonPpVolumes>, world: Option<Res<crate::dungeons::travel::CurrentWorld>>) {
    if !dungeon_ppv_enabled() {
        return;
    }
    let done = dv.task.as_ref().and_then(|(k, t)| {
        let r = t.lock().unwrap_or_else(|e| e.into_inner()).take();
        r.map(|r| (k.clone(), r))
    });
    if let Some((k, r)) = done {
        dv.task = None;
        match r {
            Ok(d) => {
                info!("render: {k}: {} in-level post-process volume(s) for the dungeon's look", d.volumes.len());
                dv.key = Some(k);
                dv.data = Some(std::sync::Arc::new(d));
            }
            Err(e) => warn!("render: {k}: no in-level post-process volumes ({e:#})"),
        }
    }
    let Some(crate::dungeons::travel::CurrentWorld::Dungeon(key)) = world.as_deref() else { return };
    if dv.key.as_deref() == Some(key.as_str()) || dv.task.as_ref().is_some_and(|t| &t.0 == key) {
        return;
    }
    let k = key.clone();
    info!("render: {k}: extracting the dungeon's in-level post-process volumes");
    // Own thread: the extraction reads packages (blocking IO), kept off the async compute pool.
    let slot = std::sync::Arc::new(std::sync::Mutex::new(None));
    let out = slot.clone();
    let spawned = std::thread::Builder::new().name("dungeon-ppv".into()).spawn(move || {
        let t0 = std::time::Instant::now();
        let r = (|| {
            let install = hlassets::locate::find_install()?;
            let p = crate::world::direct::shared_provider()?;
            extract_impl::extract_world(&p, &install.build_id, &k)
        })();
        info!("render: {k}: in-level volume extraction took {:.1} s", t0.elapsed().as_secs_f32());
        *out.lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
    });
    if let Err(e) = spawned {
        warn!("render: {key}: could not start the volume extraction ({e})");
        return;
    }
    let t = slot;
    dv.task = Some((key.clone(), t));
}

/// `OPENHL_PPV=0`: ignore the extracted volumes (only the level's `atmosphere.json` look).
pub fn enabled() -> bool {
    !std::env::var("OPENHL_PPV").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off"))
}

/// The cached data, else a background extraction for the next launch (like `daynight`).
pub fn load_or_spawn_extract() -> Option<PpData> {
    if let Some(d) = load_cached() {
        return Some(d);
    }
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::Builder::new()
        .name("ppvolumes-extract".into())
        .spawn(|| match run() {
            Ok(f) => match load_cached().filter(|_| areafog::look_hotswap()) {
                Some(d) => {
                    info!("render: extracted HL's post-process volumes to {} (swapping them in now)", f.display());
                    if let Ok(mut s) = EXTRACTED_PP.get_or_init(Default::default).lock() {
                        *s = Some(d);
                    }
                }
                None => info!("render: extracted HL's post-process volumes to {} (used from the next launch)", f.display()),
            },
            Err(e) => info!("render: no post-process volumes ({e:#}); the level's look only"),
        })
        .ok();
    None
}

/// Post-process volumes extracted during this run (`areafog::swap_in_extracted_look`).
static EXTRACTED_PP: std::sync::OnceLock<std::sync::Mutex<Option<PpData>>> = std::sync::OnceLock::new();

pub(crate) fn take_extracted_pp() -> Option<PpData> {
    EXTRACTED_PP.get().and_then(|s| s.try_lock().ok().and_then(|mut s| s.take()))
}

/// Summary line for logs: how many volumes, how many bounded.
pub fn describe(d: &PpData) -> String {
    let bounded = d.volumes.iter().filter(|v| v.bounds.is_some()).count();
    format!("{} volumes ({} bounded, {} unbound), {} curves", d.volumes.len(), bounded, d.volumes.len() - bounded, d.curves.len())
}

/// Relative weight of HL's `EWeatherSequenceProbability` (each step half as likely; HL's own
/// weights live in code, not data).
pub fn probability_weight(p: &str) -> f32 {
    match p {
        "Common" => 8.0,
        "Infrequent" => 4.0,
        "Rare" => 2.0,
        "VeryRare" => 1.0,
        _ => 0.0,
    }
}

/// The season's expected overcast over HL's weather rotation (None without data).
pub fn climate_overcast(d: &PpData, season: &str) -> Option<f32> {
    let seqs = d.weather.get(season)?;
    let w: f32 = seqs.iter().map(|s| probability_weight(&s.probability)).sum();
    (w > 0.0).then(|| seqs.iter().map(|s| probability_weight(&s.probability) * s.overcast).sum::<f32>() / w)
}

/// `[time, value]` keys of a UE float curve object path (for `AutoExposureBiasCurve`).
pub fn curve<'a>(d: &'a PpData, path: &str) -> Option<&'a [[f32; 2]]> {
    d.curves.get(path).map(Vec::as_slice)
}

pub fn read_file(f: &std::path::Path) -> Result<PpData> {
    let d: PpData = serde_json::from_slice(&std::fs::read(f).with_context(|| f.display().to_string())?)?;
    Ok(d)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Vault template levels (world index v20) get one placement per instance, matched case-blind
    /// with or without `.umap`; other levels fall through to their resolved placement.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn vault_levels_are_placed_per_instance() {
        use hlassets::decode::math::{D3, Xf};
        let a = Xf { t: D3::new(1.0, 2.0, 3.0), ..Xf::IDENTITY };
        let b = Xf { t: D3::new(4.0, 5.0, 6.0), ..Xf::IDENTITY };
        let m: std::collections::HashMap<String, Vec<Xf>> = [("/game/environment/vaults/maps/vault_cairn_c_lighting".to_owned(), vec![a, b])].into_iter().collect();
        let got = extract_impl::instanced_placements(&m, "/Game/Environment/Vaults/Maps/Vault_Cairn_C_Lighting.umap").expect("vault level");
        assert_eq!(got.iter().map(|x| x.t.arr()).collect::<Vec<_>>(), vec![[1.0, 2.0, 3.0], [4.0, 5.0, 6.0]]);
        assert!(extract_impl::instanced_placements(&m, "/Game/Levels/Overland/HOG/HN_AU").is_none());
    }

    fn vol(priority: f32, key: &str, v: f32, bounds: Option<Obb>) -> PpVolume {
        PpVolume {
            name: key.into(),
            level: "l".into(),
            class: "PostProcessVolume".into(),
            priority,
            blend_radius_cm: 1000.0,
            blend_weight: 1.0,
            bounds,
            indoors_outdoors: None,
            day_night: None,
            overcast: None,
            domains: vec![],
            settings: BTreeMap::from([(key.to_owned(), PpVal::F(v))]),
            sets_domains: vec![],
            hl_blend_radius_cm: None,
        }
    }

    /// A room's lighting-sublevel volume blends only while the player is in that room
    /// (`mood::SublevelGate`); the Overland's and unbound volumes never gate.
    #[test]
    fn sublevel_gate_holds_room_volumes_outside_the_room() {
        let b = Obb { center: [0.0; 3], rotation: [0.0, 0.0, 0.0, 1.0], half: [100.0; 3] };
        let mut basement = vol(10.0, "VignetteIntensity", 1.0, Some(b.clone()));
        basement.level = "/Game/Environment/Hogwarts/SUB_HufflepuffBasement/SUB_HufflepuffBasement_LIGHTING".into();
        let mut forest = vol(5.0, "VignetteIntensity", 0.7, Some(b));
        forest.level = "/Game/Levels/Overland/SubLevels/HN_Regional_Lighting".into();
        let mut named = vol(1.0, "x", 0.0, Some(Obb { center: [0.0; 3], rotation: [0.0, 0.0, 0.0, 1.0], half: [100.0; 3] }));
        named.level = basement.level.clone();
        named.settings.clear();
        named.sets_domains = vec![("InsideDungeon".to_owned(), 1.0)];
        let d = PpData { version: DATA_VERSION, volumes: vec![basement, forest, named], ..Default::default() };
        let dirs = std::collections::HashMap::from([("hwi_hufflepuffbasement_int".to_owned(), "/game/environment/hogwarts/sub_hufflepuffbasement/".to_owned())]);
        // Standing in the courtyard above the basement, in both boxes: only the forest's applies.
        let out = BlendContext { gate: Some(mood::SublevelGate::from_regions(&dirs, &[])), ..Default::default() };
        assert_eq!(d.blend(Some([0.0; 3]), &out).get("VignetteIntensity"), Some(&PpVal::F(0.7)));
        assert_eq!(d.named_domains(Some([0.0; 3]), out.gate.as_ref()).get("InsideDungeon"), None);
        // Inside the basement: the room's volume (higher priority) wins again.
        let inside = BlendContext { gate: Some(mood::SublevelGate::from_regions(&dirs, &["hwi_hufflepuffbasement_int".to_owned()])), ..Default::default() };
        assert_eq!(d.blend(Some([0.0; 3]), &inside).get("VignetteIntensity"), Some(&PpVal::F(1.0)));
        assert_eq!(d.named_domains(Some([0.0; 3]), inside.gate.as_ref()).get("InsideDungeon"), Some(&1.0));
        // No gate (the old behaviour, or no area data): position alone.
        assert_eq!(d.blend(Some([0.0; 3]), &BlendContext::default()).get("VignetteIntensity"), Some(&PpVal::F(1.0)));
    }

    /// Forest-mood: the edge ramp widens only the three `HN_Regional_Lighting` forest volumes (never
    /// narrows them), and at the owner's spot (Bevy (−96.78, −46.52, −741), 113 m outside the forest
    /// brush) the FF grade reaches ~55 % with the 250 m default and 0 with HL's own 50 m.
    #[test]
    fn forest_edge_ramp_reaches_the_owners_spot() {
        let aa = [0.0, 0.0, 0.0, 1.0];
        // `PostProcessVolumeWithBlendDomain_Forbiden_Forest_DAy` as `look/ppvolumes.json` (build 20773316) has it.
        let mut ff = vol(10_000.0, "WhiteTemp", 4500.0, Some(Obb { center: [361927.17110315006, -563558.4595067883, -91475.734375], rotation: aa, half: [33385.01131462265, 35310.26155893324, 6432.582092285156] }));
        ff.name = "PostProcessVolumeWithBlendDomain_Forbiden_Forest_DAy".into();
        ff.level = "/Game/Levels/Overland/SubLevels/HN_Regional_Lighting".into();
        ff.blend_radius_cm = 5000.0;
        let mut spider = ff.clone();
        spider.name = "PostProcess_Spider".into();
        spider.blend_radius_cm = 1500.0;
        let mut marsh = ff.clone();
        marsh.name = "PostProcess_Marshland_HN".into();
        marsh.level = "/Game/Levels/Overland/SubLevels/HN_AP_Lighting".into();
        assert!(is_forest_edge_volume(&ff) && !is_forest_edge_volume(&spider) && !is_forest_edge_volume(&marsh));
        let mut w = ff.clone();
        apply_forest_edge_ramp(&mut w, 250.0);
        assert_eq!(w.blend_radius_cm, 25_000.0);
        apply_forest_edge_ramp(&mut w, 10.0);
        assert_eq!(w.blend_radius_cm, 25_000.0, "never narrows");
        let mut s = spider.clone();
        apply_forest_edge_ramp(&mut s, 250.0);
        assert_eq!(s.blend_radius_cm, 1500.0);
        let mut z = ff.clone();
        apply_forest_edge_ramp(&mut z, 0.0);
        assert_eq!(z.blend_radius_cm, 5000.0);
        // The owner's spot in UE cm (the Overland origin, forest-parity.md): Bevy (x, y, z) →
        // UE (x·100 + 354 430, z·100 − 443 246, y·100 − 83 000).
        let spot = Some([-96.78 * 100.0 + 354_430.0, -741.0 * 100.0 - 443_246.0, -46.52 * 100.0 - 83_000.0]);
        assert_eq!(ff.spatial_weight(spot), 0.0, "HL's own 50 m ramp: nothing at z −741");
        let wt = w.spatial_weight(spot);
        assert!((wt - 0.55).abs() < 0.02, "250 m ramp at the owner's spot: {wt}");
        let d = PpData { version: DATA_VERSION, volumes: vec![w], ..Default::default() };
        let out = d.blend(spot, &BlendContext::default());
        // A lone volume at weight 0.55 over no base: UE lerps from the default (6500 K).
        match out.get("WhiteTemp") {
            Some(PpVal::F(k)) => assert!(*k < 6500.0 && *k > 4500.0, "{k}"),
            other => panic!("{other:?}"),
        }
    }

    /// RC45: the sun volumes (`PseudoLight`, `ForestClouds`) keep HL's radii unless
    /// `OPENHL_FOREST_EDGE_RAMP_SUN=1`; the grade / fog volumes still ramp.
    #[test]
    fn forest_edge_ramp_leaves_the_sun_volumes_at_hl() {
        let mut clouds = vol(99_999.0, "WhiteTemp", 4500.0, Some(Obb { center: [360803.0, -565104.0, -87984.0], rotation: [0.0, 0.0, 0.0, 1.0], half: [31410.0, 35877.0, 5146.0] }));
        clouds.name = "BlendableGlobalLightingVolume_ForestClouds".into();
        clouds.level = "/Game/Levels/Overland/SubLevels/HN_Regional_Lighting".into();
        clouds.blend_radius_cm = 10_000.0;
        let mut pseudo = clouds.clone();
        pseudo.name = "BlendableGlobalLightingVolume_PseudoLight".into();
        pseudo.blend_radius_cm = 1500.0;
        let mut fog = clouds.clone();
        fog.name = "BlendableGlobalLightingVolume_ForbiddenForest".into();
        fog.blend_radius_cm = 5000.0;
        assert!(is_forest_sun_volume(&clouds) && is_forest_sun_volume(&pseudo) && !is_forest_sun_volume(&fog));
        for (v, hl) in [(&clouds, 10_000.0), (&pseudo, 1500.0)] {
            let mut a = v.clone();
            apply_forest_edge_ramp_with(&mut a, 250.0, false);
            assert_eq!(a.blend_radius_cm, hl, "{}", v.name);
            let mut b = v.clone();
            apply_forest_edge_ramp_with(&mut b, 250.0, true);
            assert_eq!(b.blend_radius_cm, 25_000.0, "{}", v.name);
        }
        let mut f = fog.clone();
        apply_forest_edge_ramp_with(&mut f, 250.0, false);
        assert_eq!(f.blend_radius_cm, 25_000.0);
        assert_eq!(f.hl_blend_radius_cm, Some(5000.0));
        // A second application keeps HL's radius on record.
        apply_forest_edge_ramp_with(&mut f, 300.0, false);
        assert_eq!((f.blend_radius_cm, f.hl_blend_radius_cm), (30_000.0, Some(5000.0)));
    }

    /// RC45: the ramp's reach beyond HL's radius fades with the day rig; HL's own weight stays.
    #[test]
    fn forest_edge_ramp_fades_at_night() {
        assert_eq!(edge_ramp_weight(0.0, 0.55, 1.0, false), 0.55);
        assert_eq!(edge_ramp_weight(0.0, 0.55, 0.0, false), 0.0);
        assert!((edge_ramp_weight(0.0, 0.5, 0.5, false) - 0.25).abs() < 1e-6);
        assert_eq!(edge_ramp_weight(0.8, 0.9, 0.0, false), 0.8, "inside HL's own ramp");
        assert_eq!(edge_ramp_weight(0.0, 0.55, 0.0, true), 0.55, "OPENHL_FOREST_EDGE_RAMP_NIGHT=1");
        // Through `weight`: the owner's spot (113 m outside the brush) at night weighs 0.
        let mut v = vol(10_000.0, "WhiteTemp", 4500.0, Some(Obb { center: [361927.17110315006, -563558.4595067883, -91475.734375], rotation: [0.0, 0.0, 0.0, 1.0], half: [33385.01131462265, 35310.26155893324, 6432.582092285156] }));
        v.name = "PostProcessVolumeWithBlendDomain_Forbiden_Forest_DAy".into();
        v.level = "/Game/Levels/Overland/SubLevels/HN_Regional_Lighting".into();
        v.blend_radius_cm = 5000.0;
        apply_forest_edge_ramp_with(&mut v, 250.0, false);
        let spot = Some([-96.78 * 100.0 + 354_430.0, -741.0 * 100.0 - 443_246.0, -46.52 * 100.0 - 83_000.0]);
        let curves = BTreeMap::new();
        let day = v.weight(spot, &BlendContext::default(), &curves).unwrap();
        let night = v.weight(spot, &BlendContext { dayness: 0.0, ..Default::default() }, &curves).unwrap();
        assert!((day - 0.55).abs() < 0.02 && night == 0.0, "{day} {night}");
    }

    #[test]
    fn blends_by_priority_and_distance() {
        let b = Obb { center: [0.0; 3], rotation: [0.0, 0.0, 0.0, 1.0], half: [100.0; 3] };
        let d = PpData {
            version: DATA_VERSION,
            volumes: vec![vol(1.0, "VignetteIntensity", 0.2, None), vol(5.0, "VignetteIntensity", 1.0, Some(b))],
            ..Default::default()
        };
        let cx = BlendContext::default();
        let inside = d.blend(Some([0.0; 3]), &cx);
        assert_eq!(inside.get("VignetteIntensity"), Some(&PpVal::F(1.0)));
        let half_out = d.blend(Some([600.0, 0.0, 0.0]), &cx);
        assert!(matches!(half_out.get("VignetteIntensity"), Some(PpVal::F(x)) if (x - 0.6).abs() < 1e-4));
        let far = d.blend(Some([5000.0, 0.0, 0.0]), &cx);
        assert_eq!(far.get("VignetteIntensity"), Some(&PpVal::F(0.2)));
    }

    #[test]
    fn domains_gate_volumes() {
        let mut v = vol(1.0, "WhiteTemp", 5000.0, None);
        v.domains = vec![Domain::Season("fall".into())];
        v.day_night = Some("DayOnly".into());
        let d = PpData { version: DATA_VERSION, volumes: vec![v], ..Default::default() };
        let mut cx = BlendContext::default();
        assert!(!d.blend(None, &cx).contains_key("WhiteTemp"));
        cx.season = "fall".into();
        assert_eq!(d.blend(None, &cx).get("WhiteTemp"), Some(&PpVal::F(5000.0)));
        cx.dayness = 0.5;
        assert_eq!(d.blend(None, &cx).get("WhiteTemp"), Some(&PpVal::F(5750.0)));
    }

    #[test]
    fn overcast_type_gates_weight() {
        let mut v = vol(1.0, "VignetteIntensity", 0.7, None);
        v.overcast = Some("OvercastOnly".into());
        let mut cx = BlendContext { overcast: 0.25, ..Default::default() };
        let c = BTreeMap::new();
        assert!((v.weight(None, &cx, &c).unwrap() - 0.25).abs() < 1e-6);
        v.overcast = Some("ClearOnly".into());
        cx.overcast = 1.0;
        assert_eq!(v.weight(None, &cx, &c), Some(0.0));
    }

    #[test]
    fn rotated_box_distance() {
        // 90° about Z: the box's local X (half 100) lies along world Y.
        let s = std::f64::consts::FRAC_1_SQRT_2;
        let b = Obb { center: [0.0; 3], rotation: [0.0, 0.0, s, s], half: [100.0, 10.0, 10.0] };
        assert!(obb_distance(&b, [0.0, 90.0, 0.0]) < 1e-6);
        assert!((obb_distance(&b, [30.0, 0.0, 0.0]) - 20.0).abs() < 1e-6);
    }

    #[test]
    fn climate_overcast_weights_the_rotation() {
        let seq = |p: &str, o: f32| WeatherSeq { name: "x".into(), probability: p.into(), overcast: o };
        let d = PpData { weather: BTreeMap::from([("spring".to_owned(), vec![seq("Common", 0.2), seq("Common", 0.5), seq("Infrequent", 1.0)])]), ..Default::default() };
        let o = climate_overcast(&d, "spring").unwrap();
        assert!((o - (8.0 * 0.2 + 8.0 * 0.5 + 4.0) / 20.0).abs() < 1e-6, "{o}");
        assert!(climate_overcast(&d, "winter").is_none());
    }

    #[test]
    fn settings_map_to_grade() {
        let s = BTreeMap::from([("ColorGainShadows".to_owned(), PpVal::V([1.1, 0.99, 1.04, 1.0])), ("FilmSlope".to_owned(), PpVal::F(0.85))]);
        let g = grade_of(&s);
        assert_eq!(g.shadows.gain, [1.1, 0.99, 1.04, 1.0]);
        assert_eq!(g.film.slope, 0.85);
        assert_eq!(g.white_temp, 6500.0);
        assert_eq!(quantize(&g), quantize(&quantize(&g)));
    }
}
