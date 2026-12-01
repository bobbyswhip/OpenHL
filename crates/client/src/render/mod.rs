//! Visual fidelity: the camera post stack, shadows, sky and exposure, per
//! quality preset, tuned to match Hogwarts Legacy's own settings
//! (docs/design/visuals.md).
//!
//! [`RenderQualityPlugin`] configures every `Camera3d` (play, level and view
//! modes) and every `DirectionalLight` from [`RenderSettings`] + the level's
//! [`HlLook`] (HL's resolved sun/sky/fog/post values, `atmosphere.json`):
//! - HDR, UE4's filmic tonemapper with HL's film curve ([`tonemap`]), deband
//!   dither, colour grading from HL's spring post-process volume;
//! - exposure: HL-style histogram auto exposure with HL's compensation curve
//!   (default), or fixed at Bevy's EV100 9.7 (lights are pre-scaled by
//!   `world::light_units::EXPOSURE_GAIN`);
//! - bloom, SSAO, TAA/SMAA/FXAA, contact shadows, cascaded sun shadows;
//! - the physically based sky (Bevy `Atmosphere`, HL's scattering + height fog)
//!   with its generated environment light standing in for HL's real-time
//!   captured SkyLight, when the level spawned one ([`sky::SceneSky`]).
//!
//! Keys: F6 cycles the quality preset, F7 toggles auto/fixed exposure, F8
//! cycles the tonemapper. Env overrides for A/B tests: `OPENHL_QUALITY`,
//! `OPENHL_EXPOSURE` (auto|fixed[:stops]), `OPENHL_TONEMAP`
//! (ue|aces|agx|tony|neutral), `OPENHL_SKY=0`.

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments)]

#[cfg(not(target_arch = "wasm32"))]
pub mod adapter;
pub mod aesweep;
pub mod bisect;
pub mod emissive_adapt;
pub mod framelog;
mod altfog;
pub mod capsule;
// HL's character light rig (rc162-light).
pub mod charrig;
pub mod clouds;
// Invisible-not-missing diagnostics (docs/design/asset-gaps.md).
pub mod cullaudit;
pub mod fogcards;
pub mod foliage;
pub mod gi;
pub(crate) mod gi_terrain;
// HL light-function textures on spotlights (the forest gobo, overcast-2 item 5).
pub mod gobo;
mod shadercheck;
pub mod grade;
pub mod lightclip;
pub mod meshevict;
pub mod ramcensus;
pub mod postfx;
pub mod ppv;
pub mod probes;
pub mod vfx_instances;
pub mod rainocc;
pub mod reflections;
// ror-lighting: the Room of Requirement's lighting identity (HL's per-identity sun, probe key, light overrides).
pub mod sanctuary;
pub mod shading;
pub mod skintrim;
pub mod meter;
pub mod sky;
pub mod studio;
pub mod skyart;
pub mod tonemap;
pub mod volfog;
/// HL's ground fog (atmosphere agent).
pub mod groundfog;
pub mod vram;
pub mod warmup;

use bevy::{
    anti_alias::{
        contrast_adaptive_sharpening::ContrastAdaptiveSharpening,
        fxaa::Fxaa,
        smaa::{Smaa, SmaaPreset},
        taa::TemporalAntiAliasing,
    },
    camera::{Exposure, Hdr},
    core_pipeline::tonemapping::{DebandDither, Tonemapping},
    light::{
        AtmosphereEnvironmentMapLight, CascadeShadowConfig, CascadeShadowConfigBuilder, DirectionalLightShadowMap,
        GeneratedEnvironmentMapLight, PointLightShadowMap, ShadowFilteringMethod,
    },
    pbr::{AtmosphereSettings, ContactShadows, ScreenSpaceAmbientOcclusion, ScreenSpaceAmbientOcclusionQualityLevel},
    post_process::{
        auto_exposure::{AutoExposure, AutoExposureCompensationCurve, AutoExposurePlugin},
        bloom::Bloom,
        effect_stack::Vignette,
        motion_blur::MotionBlur,
    },
    prelude::*,
    render::{
        camera::{MipBias, TemporalJitter},
        view::{ColorGrading, Msaa},
    },
};

pub use sky::{HlLook, SceneSky};

/// Bevy's default camera EV100; `world::light_units` scales HL's physical light
/// values so this exposure shows them like HL's daytime exterior (EV100 13.5).
pub const DEFAULT_EV100: f32 = 9.7;

/// The day/night cycle's sky (written by the native `daynight` module; without it the
/// renderer shows HL's static day look). Multipliers are against the [`HlLook`] values,
/// which are HL's full-day ones.
#[derive(Resource, Clone, Debug, PartialEq)]
pub struct SkyState {
    /// Sky light (the atmosphere's environment light).
    pub sky_light: f32,
    /// Height fog density.
    pub fog: f32,
    /// Mie scattering.
    pub mie: f32,
    /// GI volumes + the uniform bounce fill (their bake is for the reference sun).
    pub ambient: f32,
    /// The sky's diffuse illuminance now against the reference sun's, at most 1 (1 by day,
    /// ~4e-5 under a full moon): what scales a sky model built from the reference sun
    /// (`probes::sky_axes`, HL probe volumes' sky term) to the time of day.
    pub sky_scale: f32,
    /// HL's exposure-driven grading: UE WhiteTemp (K), WhiteTint, saturation.
    pub white_temp: f32,
    pub white_tint: f32,
    pub saturation: f32,
    /// Night look on top (0 by day): exposure (stops), Bevy temperature / tint.
    pub night_exposure: f32,
    pub night_temperature: f32,
    pub night_tint: f32,
    /// The light the clouds are lit by (towards it; linear RGB Bevy lux) and their sky ambient.
    pub light_dir: Vec3,
    pub light: Vec3,
    pub cloud_ambient: Vec3,
}

/// The level's authored sun (HL's cook-time snapshot), kept when the day/night cycle
/// takes the light over: the GI bake stays on it, so its cache holds all day.
#[derive(Resource, Clone, Copy, Debug)]
pub struct SunReference {
    pub to_sun: Vec3,
    /// Linear RGB × illuminance (Bevy lux).
    pub e: Vec3,
}

/// A camera's colour grading before the day/night adjustments.
#[derive(Component, Clone)]
struct BaseGrading(ColorGrading);

/// A camera's sky-light intensity before the day/night adjustments.
#[derive(Component, Clone, Copy)]
struct BaseSkyLight(f32);

/// Histogram range of the auto exposure (log2 of the metered, camera-exposed
/// luminance). Night (moonlit ground ≈ UE EV100 −3, i.e. ≈ −20 here) must fit, or the
/// histogram clamps and night renders several stops too bright.
pub(crate) const EXPOSURE_RANGE: std::ops::RangeInclusive<f32> = -26.0..=6.0;

/// The quality tier (docs/design/hardware-scaling.md). Ordered: `VeryLow < Low < … < Ultra`.
/// `VeryLow` is the safety tier for machines under HL's minimum spec (8 GB RAM, integrated or
/// 2-3 GB GPUs): Low's look with a shorter reach, smaller textures and no local shadows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum Quality {
    VeryLow,
    Low,
    Medium,
    #[default]
    High,
    Ultra,
}

impl Quality {
    pub const ALL: [Quality; 5] = [Quality::VeryLow, Quality::Low, Quality::Medium, Quality::High, Quality::Ultra];

    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "verylow" | "very_low" | "very-low" | "vlow" | "lowest" => Some(Quality::VeryLow),
            "low" | "l" | "0" => Some(Quality::Low),
            "medium" | "med" | "m" | "1" => Some(Quality::Medium),
            "high" | "h" | "2" => Some(Quality::High),
            "ultra" | "u" | "3" => Some(Quality::Ultra),
            _ => None,
        }
    }

    /// The name `parse` reads back (`OPENHL_QUALITY` values).
    pub fn name(self) -> &'static str {
        match self {
            Quality::VeryLow => "verylow",
            Quality::Low => "low",
            Quality::Medium => "medium",
            Quality::High => "high",
            Quality::Ultra => "ultra",
        }
    }

    pub fn next(self) -> Self {
        Self::ALL[(Self::ALL.iter().position(|q| *q == self).unwrap_or(0) + 1) % Self::ALL.len()]
    }

    /// One tier down (VeryLow stays).
    pub fn lower(self) -> Self {
        let i = Self::ALL.iter().position(|q| *q == self).unwrap_or(0);
        Self::ALL[i.saturating_sub(1)]
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ExposureMode {
    /// Histogram auto exposure with HL's metering window, speeds and curve.
    Auto,
    /// Bevy's default EV100 + this many stops of compensation.
    Fixed(f32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToneMap {
    /// UE4 filmic with HL's film slope/toe/shoulder (a generated LUT).
    UeFilmic,
    AcesFitted,
    AgX,
    TonyMcMapface,
    KhronosPbrNeutral,
}

impl ToneMap {
    const ALL: [ToneMap; 5] = [ToneMap::UeFilmic, ToneMap::AcesFitted, ToneMap::AgX, ToneMap::TonyMcMapface, ToneMap::KhronosPbrNeutral];

    fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "ue" | "filmic" | "uefilmic" => Some(ToneMap::UeFilmic),
            "aces" => Some(ToneMap::AcesFitted),
            "agx" => Some(ToneMap::AgX),
            "tony" => Some(ToneMap::TonyMcMapface),
            "neutral" | "khronos" => Some(ToneMap::KhronosPbrNeutral),
            _ => None,
        }
    }

    fn bevy(self) -> Tonemapping {
        match self {
            // postfx puts UE's grading + film curve in the Blender-filmic LUT slot.
            ToneMap::UeFilmic => Tonemapping::BlenderFilmic,
            ToneMap::AcesFitted => Tonemapping::AcesFitted,
            ToneMap::AgX => Tonemapping::AgX,
            ToneMap::TonyMcMapface => Tonemapping::TonyMcMapface,
            ToneMap::KhronosPbrNeutral => Tonemapping::KhronosPbrNeutral,
        }
    }
}

/// What the renderer should do; change it at runtime and cameras follow.
#[derive(Resource, Clone, Debug, PartialEq)]
pub struct RenderSettings {
    pub quality: Quality,
    pub exposure: ExposureMode,
    pub tonemap: ToneMap,
    /// Render the level's sky atmosphere (when it has one).
    pub sky: bool,
}

impl Default for RenderSettings {
    fn default() -> Self {
        RenderSettings { quality: Quality::High, exposure: ExposureMode::Auto, tonemap: ToneMap::UeFilmic, sky: true }
    }
}

impl RenderSettings {
    /// Defaults with the `OPENHL_*` env overrides (module docs) applied.
    pub fn from_env() -> Self {
        let mut s = RenderSettings::default();
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        if let Some(q) = var("OPENHL_QUALITY").and_then(|v| Quality::parse(&v)) {
            s.quality = q;
        }
        if let Some(v) = var("OPENHL_EXPOSURE") {
            let v = v.to_ascii_lowercase();
            if v == "auto" {
                s.exposure = ExposureMode::Auto;
            } else if let Some(rest) = v.strip_prefix("fixed") {
                s.exposure = ExposureMode::Fixed(rest.trim_start_matches(':').parse().unwrap_or(0.0));
            }
        }
        if let Some(t) = var("OPENHL_TONEMAP").and_then(|v| ToneMap::parse(&v)) {
            s.tonemap = t;
        }
        if var("OPENHL_SKY").is_some_and(|v| v == "0" || v == "off") {
            s.sky = false;
        }
        s
    }

    /// With a `--quality` CLI value (if any) applied on top.
    pub fn with_quality(mut self, q: Option<Quality>) -> Self {
        if let Some(q) = q {
            self.quality = q;
        }
        self
    }
}

/// Culling far plane on Medium and up (the projection itself is infinite reverse-Z). HL has no far
/// clip inside the Overland. Its base tiles' LOD1 is drawn to 290 m + 3000 m and LOD2 to 6.3-13.3 km
/// (WorldTileInfo `LODList` RelativeStreamingDistance), so the whole ~6 x 8 km map is visible from a
/// vista. Low keeps LOD1's reach (3.5 km).
const FAR_CULL_M: f32 = 13500.0;

/// Per-preset render knobs.
#[derive(Clone, Debug)]
pub struct Preset {
    pub msaa: Msaa,
    pub aa: Aa,
    pub ssao: Option<ScreenSpaceAmbientOcclusionQualityLevel>,
    /// Screen-space contact shadow march steps (None = off).
    pub contact_shadow_steps: Option<u32>,
    pub shadow_map: usize,
    pub point_shadow_map: usize,
    pub cascades: usize,
    pub first_cascade_far: f32,
    pub shadow_distance: f32,
    pub shadow_filter: ShadowFilteringMethod,
    /// Camera far plane, metres (culling distance).
    pub far: f32,
    pub sky_view_lut: UVec2,
    pub aerial_view_lut: UVec3,
    /// Aerial-perspective LUT reach (world m). Short slices keep the near-field
    /// haze right when looking down into the height fog (Bevy fades the first
    /// slice linearly towards the camera).
    pub aerial_max_m: f32,
    pub env_map_size: u32,
    pub bloom: bool,
    /// Raymarch the sky/aerial perspective instead of the LUTs. The LUT path
    /// leaves magenta pixels on geometry at the horizon direction that only TAA
    /// hides (docs/design/visuals.md), so the non-TAA presets raymarch.
    pub raymarch_sky: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Aa {
    Fxaa,
    /// SMAA High.
    Smaa,
    Taa,
}

impl Quality {
    pub fn preset(self) -> Preset {
        let mut p = self.preset_base();
        // Dev A/B (texture sharpness, owner report 2026-10-12): `OPENHL_AA=fxaa|smaa|taa`.
        if let Some(aa) = aa_override() {
            p.aa = aa;
        }
        p
    }

    fn preset_base(self) -> Preset {
        let mut p = self.preset_rc28();
        if shadow_parity() {
            // HL's `[ShadowQuality@N]` (DefaultScalability.ini; docs/design/hl-pipeline-parity.md §7.2).
            match self {
                // HL Medium (@1): `MaxCSMResolution=1024`, `CSM.MaxCascades=2`, `DistanceScale=0.85`
                // (of High's 60 m), local lights `MaxResolution=1024` (our spot layers share the size).
                Quality::Medium => {
                    p.shadow_map = 1024;
                    p.cascades = 2;
                    p.first_cascade_far = 10.0;
                    p.shadow_distance = 51.0;
                }
                // HL Epic (@3): `MaxCSMResolution=2048` / `MaxResolution=2048`, as High; 4096 is HL's
                // Cine bucket. The 4 cascades over 250 m stay (HL's sun may use up to 10).
                Quality::Ultra => p.shadow_map = 2048,
                // Low (@0) is already 2 × 1024; High (@2) 3 × 2048; VeryLow is our safety tier.
                _ => {}
            }
        } else if self == Quality::Ultra && ultra_epic_shadows() {
            p.shadow_map = 2048;
        }
        p
    }

    /// The RC28 presets (`OPENHL_SHADOW_PARITY=0` keeps their shadows).
    fn preset_rc28(self) -> Preset {
        match self {
            // Safety tier (hardware-scaling.md): Low's look with 1 sun cascade of 1024 px over 40 m,
            // no point-light shadow maps worth the name, a 64 px env map and a 2.5 km far plane.
            Quality::VeryLow => Preset {
                msaa: Msaa::Off,
                aa: Aa::Fxaa,
                ssao: None,
                contact_shadow_steps: None,
                shadow_map: 1024,
                point_shadow_map: 256,
                cascades: 1,
                first_cascade_far: 40.0,
                shadow_distance: 40.0,
                shadow_filter: ShadowFilteringMethod::Hardware2x2,
                far: 2500.0,
                sky_view_lut: UVec2::new(192, 96),
                aerial_view_lut: UVec3::new(16, 16, 16),
                aerial_max_m: 1500.0,
                env_map_size: 64,
                bloom: true,
                raymarch_sky: true,
            },
            Quality::Low => Preset {
                msaa: Msaa::Off,
                aa: Aa::Fxaa,
                ssao: None,
                contact_shadow_steps: None,
                shadow_map: 1024,
                point_shadow_map: 512,
                cascades: 2,
                first_cascade_far: 10.0,
                shadow_distance: 60.0,
                shadow_filter: ShadowFilteringMethod::Hardware2x2,
                far: 3500.0,
                sky_view_lut: UVec2::new(256, 128),
                aerial_view_lut: UVec3::new(32, 32, 32),
                aerial_max_m: 2000.0,
                env_map_size: 128,
                bloom: true,
                raymarch_sky: true,
            },
            Quality::Medium => Preset {
                msaa: Msaa::Off,
                aa: Aa::Smaa,
                ssao: Some(ScreenSpaceAmbientOcclusionQualityLevel::Low),
                contact_shadow_steps: None,
                shadow_map: 2048,
                point_shadow_map: 1024,
                cascades: 3,
                first_cascade_far: 8.0,
                shadow_distance: 100.0,
                shadow_filter: ShadowFilteringMethod::Gaussian,
                far: FAR_CULL_M,
                sky_view_lut: UVec2::new(256, 128),
                aerial_view_lut: UVec3::new(32, 32, 32),
                aerial_max_m: 3000.0,
                env_map_size: 256,
                bloom: true,
                raymarch_sky: true,
            },
            Quality::High => Preset {
                msaa: Msaa::Off,
                aa: Aa::Taa,
                ssao: Some(ScreenSpaceAmbientOcclusionQualityLevel::Medium),
                contact_shadow_steps: Some(16),
                // HL High `r.Shadow.MaxCSMResolution=2048` (DefaultScalability `[ShadowQuality@2]`): 4096 was
                // 192 MiB of cascades on an 8 GB card that runs out of memory (render-1 soak); 2048 = 48 MiB.
                shadow_map: 2048,
                point_shadow_map: 1024,
                // HL: 3 dynamic cascades over 45 m, distance-field shadows beyond. 3 × 120 m keeps the
                // 0.1–8 m cascade identical and still reaches well past HL's sharp range; one cascade view
                // less (~¼ of the sun-shadow cost, docs/design/performance.md). Ultra keeps 4 × 250 m.
                // HL High: 3 cascades over 45 m. 60 m (WP-F) halves the per-metre blur at character
                // distances against our old 120 m; `OPENHL_SHADOW_DISTANCE=120` = old.
                cascades: 3,
                first_cascade_far: 8.0,
                shadow_distance: 60.0,
                shadow_filter: ShadowFilteringMethod::Temporal,
                far: FAR_CULL_M,
                sky_view_lut: UVec2::new(400, 200),
                aerial_view_lut: UVec3::new(32, 32, 32),
                aerial_max_m: 3000.0,
                env_map_size: 512,
                bloom: true,
                raymarch_sky: false,
            },
            Quality::Ultra => Preset {
                msaa: Msaa::Off,
                aa: Aa::Taa,
                ssao: Some(ScreenSpaceAmbientOcclusionQualityLevel::Ultra),
                contact_shadow_steps: Some(32),
                // 8192 cost ~12 ms on an RTX 3070 (4 cascades); not worth it.
                shadow_map: 4096,
                point_shadow_map: 2048,
                cascades: 4,
                first_cascade_far: 10.0,
                shadow_distance: 250.0,
                shadow_filter: ShadowFilteringMethod::Temporal,
                far: FAR_CULL_M,
                sky_view_lut: UVec2::new(512, 256),
                aerial_view_lut: UVec3::new(48, 48, 48),
                aerial_max_m: 5000.0,
                env_map_size: 512,
                bloom: true,
                raymarch_sky: false,
            },
        }
    }
}

/// `OPENHL_SHADOW_PARITY=1`: HL's shadow buckets (Medium 2 × 1024, Ultra 2048²); default off for
/// now (RC28 presets: Medium 3 × 2048 over 100 m, Ultra 4096²) until validated.
pub fn shadow_parity() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_SHADOW_PARITY").is_ok_and(|v| v == "1"))
}

/// rc84 owner playtest ("a small bit of lag on very high"): Ultra's sun cascades are HL Epic's
/// `r.Shadow.MaxCSMResolution=2048` (DefaultScalability `[ShadowQuality@3]`; 4096 is HL's Cine
/// bucket). In the Gryffindor common room at 1280x720 the four 4096² cascades cost 4.4 ms of GPU
/// (2048²: 2.8 ms), 450 MiB more of the client's VRAM on an 8 GB card that already sat at its
/// driver budget, and p99 frames 60 ms vs 42 ms (scratch/notes/rc84-render-protocol.md). The near
/// cascade (10 m) keeps High's texel size. `OPENHL_ULTRA_SHADOWS=4096` = the RC28 Ultra maps.
pub fn ultra_epic_shadows() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_ULTRA_SHADOWS").is_ok_and(|v| v.trim() == "4096"))
}

/// `OPENHL_AA=fxaa|smaa|taa`: replaces every preset's anti-aliasing (dev A/B only).
fn aa_override() -> Option<Aa> {
    static V: std::sync::OnceLock<Option<Aa>> = std::sync::OnceLock::new();
    *V.get_or_init(|| match std::env::var("OPENHL_AA").ok()?.to_ascii_lowercase().as_str() {
        "fxaa" => Some(Aa::Fxaa),
        "smaa" => Some(Aa::Smaa),
        "taa" => Some(Aa::Taa),
        _ => None,
    })
}

/// Contrast-adaptive sharpening strength on the TAA presets (texture sharpness, owner report
/// 2026-10-12: forest foliage and rock read soft). Bevy's TAA resolve softens texture detail and
/// CAS (Bevy's built-in FidelityFX pass) restores it: fog-free forest captures, detail metric
/// TAA 0.081-0.108, TAA + CAS 0.35 0.109-0.129, SMAA 0.111-0.160 (texsharp batch 3).
/// The colour shift seen with CAS on (forest navy -> green, +30 % mean luma at identical metered
/// exposure; texsharp batch 3, areamood after3) was not CAS: Bevy's tonemapping pass caches its
/// bind group per source texture and never re-checks the LUT, so our regraded LUT only showed when
/// the view's `post_process_write` flip count was odd; CAS adds one flip. Fixed in
/// `postfx::bake_lut` (rebakes write into the live LUT image; colourfix 2026-10-13), so CAS is
/// now a pure sharpen and is ON by default for TAA. `OPENHL_SHARPEN=0` turns it off.
pub const TAA_SHARPEN: f32 = 0.35;

/// The CAS strength for an anti-aliasing mode (0 = no pass). `OPENHL_SHARPEN=<0..1>` overrides
/// it for every mode (0 = off).
pub fn sharpen_strength(aa: Aa) -> f32 {
    static V: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
    let env = *V.get_or_init(|| std::env::var("OPENHL_SHARPEN").ok().and_then(|v| v.parse::<f32>().ok()));
    match env {
        Some(s) => s.clamp(0.0, 1.0),
        None if aa == Aa::Taa => TAA_SHARPEN,
        None => 0.0,
    }
}

/// `OPENHL_TAA_MIP_BIAS=<f>`: the TAA camera's texture mip bias (Bevy's default -1.0 when unset).
/// Far-field flicker A/B: a negative bias samples finer mips than the pixel footprint at range.
fn taa_mip_bias() -> Option<f32> {
    static V: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_TAA_MIP_BIAS").ok().and_then(|v| v.parse().ok()))
}

/// `OPENHL_CONTACT_SHADOWS` (baseline frame-time pass, dev A/B): `0` = no screen-space contact
/// shadows, `N` = N linear march steps; unset = the preset's value.
fn contact_shadow_override() -> Option<Option<u32>> {
    static V: std::sync::OnceLock<Option<Option<u32>>> = std::sync::OnceLock::new();
    *V.get_or_init(|| {
        let v = std::env::var("OPENHL_CONTACT_SHADOWS").ok()?;
        let n: u32 = v.trim().parse().ok()?;
        Some((n > 0).then_some(n.min(64)))
    })
}

/// CAS with Bevy's `denoise`: noise-like (high local contrast) pixels are not sharpened. Far-field
/// flicker (farflicker 2026-10-28, scripted broom flights): TAA's residual shimmer on distant
/// hillsides and foliage was amplified by CAS 0.35. With denoise, one-frame far-band spikes fell
/// 0.0027 -> 0.0011 % (as with CAS off, 0.0014 %), while near detail held (Laplacian 0.0198 ->
/// 0.0196; CAS off lost 18 %). `OPENHL_SHARPEN_DENOISE=0` = the RC53 CAS (no denoise).
fn sharpen_denoise() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_SHARPEN_DENOISE").map_or(true, |v| v != "0"))
}

#[cfg(not(target_arch = "wasm32"))]
pub use adapter::render_plugin;

/// See the module docs. Add after `DefaultPlugins`.
pub struct RenderQualityPlugin(pub RenderSettings);

impl Default for RenderQualityPlugin {
    fn default() -> Self {
        RenderQualityPlugin(RenderSettings::from_env())
    }
}

/// `OPENHL_RENDER=legacy`: the pre-M2-visuals pipeline (Bevy camera defaults,
/// uniform ambient from the sky light, no atmosphere) for before/after checks.
pub fn legacy() -> bool {
    std::env::var("OPENHL_RENDER").is_ok_and(|v| v.eq_ignore_ascii_case("legacy"))
}

impl Plugin for RenderQualityPlugin {
    fn build(&self, app: &mut App) {
        if legacy() {
            info!("render: OPENHL_RENDER=legacy, render quality plugin disabled");
            return;
        }
        if !app.is_plugin_added::<AutoExposurePlugin>() {
            app.add_plugins(AutoExposurePlugin);
        }
        info!("render: {:?}", self.0);
        app.insert_resource(self.0.clone())
            .init_resource::<HlLook>()
            .init_resource::<LookState>()
            .add_plugins((gi::GiPlugin, clouds::CloudPlugin, warmup::PipelineWarmupPlugin, cullaudit::CullAuditPlugin, postfx::PostFxPlugin, reflections::ReflectionPlugin, vram::VramPlugin, capsule::CapsuleShadowPlugin, probes::ProbePlugin, vfx_instances::VfxInstancesPlugin, volfog::VolFogPlugin, ppv::areafog::AreaLightingPlugin, fogcards::FogCardsPlugin, lightclip::LightClipPlugin, rainocc::RainOcclusionPlugin))
            .add_plugins((bisect::BisectPlugin, emissive_adapt::EmissiveAdaptPlugin, framelog::FrameLogPlugin, aesweep::AeSweepPlugin, sanctuary::SanctuaryLightingPlugin))
            .add_plugins((groundfog::GroundFogPlugin, gobo::plugin, crate::stalldump::StallDumpPlugin, skyart::SkyArtPlugin, ramcensus::RamCensusPlugin, skintrim::SkinTrimPlugin, charrig::CharRigPlugin))
            .add_systems(Update, (hotkeys, refresh_look).chain())
            .init_resource::<TierSwitch>()
            .add_systems(PostUpdate, ((drive_tier_switch, apply_cameras, dungeon_clear_black, dungeon_envmap_off, postfx::apply_postfx, postfx::transit_exposure, apply_sky_state).chain(), (apply_lights, one_shadowed_sun).chain(), apply_medium))
            // WP-FL4: HL's MountViewDistanceLimiter (altitude haze), after the camera's atmosphere settings.
            .add_systems(PostUpdate, altfog::update.after(apply_cameras))
            // rc85: the creator studio is its own room (no sun, moon or sky light; render::studio).
            .add_systems(PostUpdate, studio::studio_lights.after(apply_lights).after(one_shadowed_sun).after(dungeon_envmap_off).after(crate::daynight::drive_lights));
        #[cfg(not(target_arch = "wasm32"))]
        if !app.is_plugin_added::<adapter::AdapterCheckPlugin>() {
            app.add_plugins(adapter::AdapterCheckPlugin);
        }
    }
}

/// Tracks look changes so cameras are rebuilt once per change.
#[derive(Resource, Default)]
struct LookState {
    generation: u32,
    curve: Option<Handle<AutoExposureCompensationCurve>>,
    /// `OPENHL_METER_CENTRE` (A/B only): centre-weighted metering mask; HL meters uniformly.
    meter_mask: Option<Handle<Image>>,
}

/// What was last applied to a camera.
#[derive(Component, Clone, PartialEq)]
struct Applied {
    settings: RenderSettings,
    sky: Option<Entity>,
    generation: u32,
    /// The tier whose view key it kept (`TierSwitch`), if not its own.
    key: Option<Quality>,
}

/// A new [`HlLook`] (level load): new compensation curve (the grading LUT follows
/// [`postfx::PostFx`], which falls back to this look's post settings).
fn refresh_look(
    look: Res<HlLook>,
    mut state: ResMut<LookState>,
    mut curves: ResMut<Assets<AutoExposureCompensationCurve>>,
    mut images: ResMut<Assets<Image>>,
) {
    if !look.is_changed() && state.curve.is_some() {
        return;
    }
    state.generation = state.generation.wrapping_add(1);
    if state.meter_mask.is_none()
        && let Some(s) = meter::centre_strength()
    {
        state.meter_mask = Some(images.add(meter::centre_mask_image(s)));
    }
    state.curve = Some(match look.compensation_curve() {
        Some(c) => curves.add(c),
        None => Handle::default(),
    });
    let film = look.film();
    info!(
        "render: HL look from {} (film slope {} toe {} shoulder {}, sky light {}, fog density {})",
        look.source.as_ref().map_or_else(|| "built-in values".to_string(), |p| p.display().to_string()),
        film.slope,
        film.toe,
        film.shoulder,
        look.sky_light.intensity,
        look.height_fog.density
    );
}

fn hotkeys(keys: Res<ButtonInput<KeyCode>>, mut settings: ResMut<RenderSettings>) {
    if keys.just_pressed(KeyCode::F6) {
        settings.quality = settings.quality.next();
        info!("render: quality {:?}", settings.quality);
    }
    if keys.just_pressed(KeyCode::F7) {
        settings.exposure = match settings.exposure {
            ExposureMode::Auto => ExposureMode::Fixed(0.0),
            ExposureMode::Fixed(_) => ExposureMode::Auto,
        };
        info!("render: exposure {:?}", settings.exposure);
    }
    if keys.just_pressed(KeyCode::F8) {
        let i = ToneMap::ALL.iter().position(|t| *t == settings.tonemap).unwrap_or(0);
        settings.tonemap = ToneMap::ALL[(i + 1) % ToneMap::ALL.len()];
        info!("render: tonemapper {:?}", settings.tonemap);
    }
}

/// HL bloom (UE BloomIntensity, threshold −1 = everything blooms) → Bevy's
/// energy-conserving bloom. UE 4.27's default 0.675 reads about like Bevy's
/// `NATURAL` 0.15; scale from there. Bevy's bloom *blends* the blurred image into
/// the scene (UE adds its much smaller-energy kernels on top), so at the direct
/// conversion every pixel took a share of its surroundings: a grey veil that
/// lifted the shadows and flattened the image (mood pass, docs/design/visuals.md).
/// [`BLOOM_SCALE`] keeps it a glow around bright things; `OPENHL_BLOOM` = scale.
fn bloom(look: &HlLook) -> Bloom {
    let ue = look.post_f("BloomIntensity").unwrap_or(0.675);
    if bloom_additive() {
        return Bloom {
            intensity: bloom_intensity(ue),
            low_frequency_boost: 0.3,
            composite_mode: bevy::post_process::bloom::BloomCompositeMode::Additive,
            ..Bloom::NATURAL
        };
    }
    Bloom { intensity: bloom_intensity(ue), low_frequency_boost: 0.3, ..Bloom::NATURAL }
}

/// UE adds its bloom (a 6-Gaussian sum) to the scene; Bevy's `EnergyConserving` mode blends it
/// in, which lifted the shadows into a grey veil and was why the scale had to drop to 0.3 of
/// UE's. Additive mode reproduces UE's glow around bright things only (WP-F,
/// render-gap-analysis.md §2.7). `OPENHL_BLOOM_ADDITIVE=0` = the old blend.
pub(crate) fn bloom_additive() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_BLOOM_ADDITIVE").map_or(true, |v| v != "0"))
}

/// Bevy bloom intensity for HL's `BloomIntensity` (`OPENHL_BLOOM` scales either mode).
/// Additive: `ADDITIVE_PER_UE` × UE's value (0.03–0.05 per unit reads like UE's kernel sum).
pub(crate) fn bloom_intensity(ue: f32) -> f32 {
    if bloom_additive() {
        let k = sky::dev_f("OPENHL_BLOOM").unwrap_or(1.0).max(0.0);
        return (ADDITIVE_PER_UE * ue * k).clamp(0.0, 0.3);
    }
    let k = sky::dev_f("OPENHL_BLOOM").unwrap_or(BLOOM_SCALE).max(0.0);
    (0.15 * ue / 0.675 * 0.5 * k).clamp(0.0, 0.5)
}

const ADDITIVE_PER_UE: f32 = 0.04;

const BLOOM_SCALE: f32 = 0.3;

/// `MotionBlurAmount` of HL's `OverlandPostProcessVolumeWithBlendDomain` (Overland_Global_Sky).
const HL_MOTION_BLUR_AMOUNT: f32 = 0.2;

type CameraParts<'a> = (Entity, Option<&'a Applied>, Option<&'a mut Projection>, Option<&'a mut GeneratedEnvironmentMapLight>, &'a mut Camera, Option<&'a bevy::camera::RenderTarget>);

/// `OPENHL_GOVERNOR_KEEP_VIEW_KEY=0`: a hardware-governor step applies the lower tier's whole preset,
/// as before the warmup2 pass (scratch/notes/warmup2-protocol.md).
fn governor_keeps_view_key() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_GOVERNOR_KEEP_VIEW_KEY").is_ok_and(|v| v.trim() == "0"))
}

/// The preset a camera gets: `p`, with the settings that make up the meshes' view pipeline key
/// (MSAA, the AA method (TAA = jitter + motion vectors), SSAO, contact shadows, the shadow filter)
/// taken from `key` when given. warmup2: the governor's Medium -> Low step mid-play (courtyard storm
/// r6, `hw governor: graphics memory overload`) changed the main view's key (SSAO off, Gaussian ->
/// Hardware2x2), so every visible mesh re-specialised under a key never compiled: 107 pipelines, 2-16 s
/// each on a cold driver cache, 30+ s of 40-50 ms frames on a machine already overloaded. A governor
/// step now keeps the key; its tier knobs (texture pool, stream radius, shadow sizes, ...) still apply.
pub fn view_key_preset(p: Preset, key: Option<Preset>) -> Preset {
    match key {
        Some(k) => Preset { msaa: k.msaa, aa: k.aa, ssao: k.ssao, contact_shadow_steps: k.contact_shadow_steps, shadow_filter: k.shadow_filter, ..p },
        None => p,
    }
}

/// Whether two presets give the meshes the same view pipeline key (the fields [`view_key_preset`] keeps).
pub fn same_view_key(a: &Preset, b: &Preset) -> bool {
    a.msaa == b.msaa && a.aa == b.aa && a.ssao == b.ssao && a.contact_shadow_steps == b.contact_shadow_steps && a.shadow_filter == b.shadow_filter
}

/// `OPENHL_TIER_WARM=0`: a quality change from the menu applies its view key at once (pre-rc84).
pub fn tier_warm_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_TIER_WARM").is_ok_and(|v| v.trim() == "0"))
}

/// rc84 owner playtest ("low quality is just straight up pitch black"): every mesh's pipeline
/// carries the view key (TAA's motion vectors, SSAO, contact shadows, the shadow filter), and the
/// tiers differ there, so picking Low (or any tier with another key) mid-play re-specialised every
/// visible mesh under a key never compiled. Bevy skips a mesh until its pipeline exists; on a cold
/// driver cache that took 1-14 s a pipeline (the owner's log: `slow compile 14254 ms`, the room
/// metered EV100 -10 = nothing drawn for 13 s), and the burst of compiles kept frames at 16 fps for
/// a minute after. Now the cameras keep the old key while a small hidden camera
/// ([`TierWarmCamera`], same view, the new tier's whole preset) compiles the new variants; the key
/// moves once the pipeline queue has been quiet for [`TIER_WARM_QUIET_S`] (or after
/// [`TIER_WARM_MAX_S`]). Every other tier knob applies at once. HL's scalability never blanks the
/// scene either: its PSO cache holds every permutation.
#[derive(Resource, Default, Debug)]
pub struct TierSwitch {
    /// The tier whose view key the world cameras use (`None` until the first frame).
    pub key: Option<Quality>,
    warm: Option<WarmState>,
}

#[derive(Debug, Clone, Copy)]
struct WarmState {
    camera: Entity,
    quality: Quality,
    started: f32,
    quiet_since: Option<f32>,
}

/// The hidden camera that compiles a new tier's view key (see [`TierSwitch`]).
#[derive(Component, Clone, Copy, Debug)]
pub struct TierWarmCamera(pub Quality);

/// The pipeline queue must stay empty this long before the key moves.
pub const TIER_WARM_QUIET_S: f32 = 1.0;
/// The warm camera always runs at least this long (the visible meshes queue their pipelines).
const TIER_WARM_MIN_S: f32 = 1.0;
/// ...and at most this long (a stuck compile must not keep the old key for good).
pub const TIER_WARM_MAX_S: f32 = 45.0;
/// The warm camera's target (it only needs to rasterise something).
const TIER_WARM_PX: UVec2 = UVec2::new(64, 36);

/// What [`drive_tier_switch`] should do this frame (pure, for the tests).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TierStep {
    /// Keep the current key (nothing to do, or still warming).
    Hold,
    /// Move the cameras' key to the target tier now.
    Apply,
    /// Start warming the target tier's key.
    Warm,
}

/// `key`: the cameras' tier now; `target`: the selected tier; `governor`: the hardware governor
/// picked `target`; `warming`: seconds since the warm camera started and the queue's quiet time
/// (`None` = not warming).
pub fn tier_step(key: Option<Quality>, target: Quality, governor: bool, warming: Option<(f32, Option<f32>)>, enabled: bool) -> TierStep {
    let Some(key) = key else { return TierStep::Apply };
    if key == target {
        return TierStep::Hold;
    }
    // A governor step keeps the key for good (warmup2), unless that rule is off.
    if governor {
        return if governor_keeps_view_key() { TierStep::Hold } else { TierStep::Apply };
    }
    if !enabled || same_view_key(&key.preset(), &target.preset()) {
        return TierStep::Apply;
    }
    match warming {
        None => TierStep::Warm,
        Some((age, quiet)) if age >= TIER_WARM_MAX_S || (age >= TIER_WARM_MIN_S && quiet.is_some_and(|q| q >= TIER_WARM_QUIET_S)) => TierStep::Apply,
        Some(_) => TierStep::Hold,
    }
}

/// Runs the [`TierSwitch`]: spawns / follows / retires the warm camera and moves the key.
#[allow(clippy::type_complexity)]
fn drive_tier_switch(
    mut commands: Commands,
    settings: Res<RenderSettings>,
    hw: Option<Res<crate::hw::HardwareScaling>>,
    time: Res<Time<Real>>,
    mut switch: ResMut<TierSwitch>,
    mut images: ResMut<Assets<Image>>,
    mains: Query<(&Camera, &GlobalTransform, Option<&bevy::camera::RenderTarget>), (With<Camera3d>, Without<TierWarmCamera>)>,
    mut warm_cams: Query<&mut Transform, With<TierWarmCamera>>,
) {
    let now = time.elapsed_secs();
    let governor = hw.as_deref().is_some_and(|h| h.source == crate::hw::TierSource::Governor);
    let target = settings.quality;
    // A warm camera for another tier (the player changed their mind) is replaced.
    if let Some(w) = switch.warm
        && w.quality != target
    {
        commands.entity(w.camera).try_despawn();
        switch.warm = None;
    }
    if let Some(w) = switch.warm.as_mut() {
        let waiting = bevy::render::render_resource::openhl_pipelines::WAITING.load(std::sync::atomic::Ordering::Relaxed) + warmup::backlog();
        if waiting > 0 {
            w.quiet_since = None;
        } else if w.quiet_since.is_none() {
            w.quiet_since = Some(now);
        }
        // Follow the world camera, so it specialises what the player sees.
        let main = mains.iter().find(|(c, _, t)| c.is_active && (!matches!(t, Some(bevy::camera::RenderTarget::Image(_))) || crate::cine::is_capture_target(*t)));
        if let (Some((_, gt, _)), Ok(mut tf)) = (main, warm_cams.get_mut(w.camera)) {
            *tf = gt.compute_transform();
        }
    }
    let warming = switch.warm.map(|w| (now - w.started, w.quiet_since.map(|q| now - q)));
    match tier_step(switch.key, target, governor, warming, tier_warm_enabled()) {
        TierStep::Hold => {}
        TierStep::Apply => {
            if let Some(w) = switch.warm.take() {
                commands.entity(w.camera).try_despawn();
                info!("render: tier {:?} view key compiled in {:.1} s; the cameras switch now (OPENHL_TIER_WARM)", target, now - w.started);
            }
            switch.key = Some(target);
        }
        TierStep::Warm => {
            let mut img = Image::new_target_texture(TIER_WARM_PX.x, TIER_WARM_PX.y, bevy::render::render_resource::TextureFormat::Rgba8UnormSrgb, None);
            img.asset_usage = bevy::asset::RenderAssetUsages::RENDER_WORLD;
            let handle = images.add(img);
            let tf = mains.iter().find(|(c, ..)| c.is_active).map_or(Transform::default(), |(_, gt, _)| gt.compute_transform());
            let camera = commands
                .spawn((
                    Name::new("tier warm camera"),
                    Camera3d::default(),
                    Camera { order: -8, ..default() },
                    bevy::camera::RenderTarget::Image(bevy::camera::ImageRenderTarget { handle, scale_factor: 1.0 }),
                    tf,
                    TierWarmCamera(target),
                ))
                .id();
            info!("render: tier {:?} picked; the cameras keep the {:?} view key while a hidden camera compiles the new one (OPENHL_TIER_WARM=0: switch at once)", target, switch.key.unwrap_or(target));
            switch.warm = Some(WarmState { camera, quality: target, started: now, quiet_since: None });
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_cameras(
    mut commands: Commands,
    settings: Res<RenderSettings>,
    look: Res<HlLook>,
    state: Res<LookState>,
    mut cams: Query<CameraParts, With<Camera3d>>,
    warm: Query<&TierWarmCamera>,
    skies: Query<(Entity, &SceneSky, Has<sky::SeparateWorldSky>)>,
    world: Option<Res<crate::dungeons::travel::CurrentWorld>>,
    switch: Option<Res<TierSwitch>>,
) {
    // The tier whose view key the cameras keep: while the governor has stepped down (warmup2) and,
    // rc84, while a tier picked in the menu compiles its key (`TierSwitch`).
    let key_quality = switch.as_deref().and_then(|s| s.key);
    let key_preset = key_quality.filter(|q| *q != settings.quality).map(Quality::preset);
    // Dungeon sky pass (2026-10-16): only a sky of the current kind of world drives the camera's
    // atmosphere. HL's separate worlds (the caves, Azkaban, the Room of Requirement) draw no sky; the
    // Overland's `SceneSky` outlives a world swap by a few frames (its tier unloads after
    // `CurrentWorld` changes) and a separate world's own sky, when one is allowed
    // (`OPENHL_DUNGEON_SKYLIGHT_ATMOS`), must never carry into the Overland. `OPENHL_DUNGEON_SKY_ANY=1`
    // = before (any sky entity counts).
    let separate = ppv::areafog::in_separate_world(world.as_deref());
    let scene_sky = skies
        .iter()
        .find(|(_, _, sky_separate)| sky_for_world(*sky_separate, separate, dungeon_sky_any()))
        .map(|(e, s, _)| (e, s))
        .filter(|_| settings.sky);
    for (cam, applied, projection, env, mut camera, target) in &mut cams {
        // Image-target cameras (the HL map / minimap, `hlui::map3d`, thumbnails) render their own
        // layer with their own look: no atmosphere, SSAO, TAA, bloom, auto exposure or volumetrics.
        // render-37 B: the minimap camera got the whole HL look and doubled the GPU frame (dusk
        // Hogsmeade 25 → 50 ms, `views: 2 camera`).
        // rc84: the tier warm camera renders the new tier's whole preset (it exists to compile it).
        let warm_q = warm.get(cam).ok().map(|w| w.0);
        if warm_q.is_none() && matches!(target, Some(bevy::camera::RenderTarget::Image(_))) && !crate::cine::is_capture_target(target) {
            continue;
        }
        // An inactive camera (the player launcher's play camera, off under its menus) carries
        // no atmosphere: Bevy's atmosphere probe needs an active atmosphere view to render.
        let sky = scene_sky.filter(|_| camera.is_active);
        let cam_settings = match warm_q {
            Some(q) => RenderSettings { quality: q, ..settings.clone() },
            None => settings.clone(),
        };
        let cam_key = if warm_q.is_some() { None } else { key_preset.as_ref().map(|_| key_quality.unwrap_or(settings.quality)) };
        let want = Applied { settings: cam_settings.clone(), sky: sky.map(|s| s.0), generation: state.generation, key: cam_key };
        if applied == Some(&want) {
            continue;
        }
        if let Some(k) = cam_key {
            info!("render: tier {:?} keeps the {:?} view key (SSAO, AA, shadow filter) so nothing re-specialises (governor step or a tier still compiling)", settings.quality, k);
        }
        let p = view_key_preset(cam_settings.quality.preset(), if warm_q.is_some() { None } else { key_preset.clone() });
        let mut e = commands.entity(cam);
        // HL's grading lives in the tonemapping LUT (postfx, UE's CombineLUTs); Bevy's own
        // grading only carries the exposure bias and the day/night adjustments, which
        // `postfx::apply_postfx` / `apply_sky_state` fill in right after this.
        let grading = ColorGrading::default();
        e.insert((
            Hdr,
            settings.tonemap.bevy(),
            DebandDither::Enabled,
            p.msaa,
            p.shadow_filter,
            Exposure { ev100: DEFAULT_EV100 },
            BaseGrading(grading.clone()),
            grading,
        ));

        e.remove::<(TemporalAntiAliasing, TemporalJitter, MipBias, Smaa, Fxaa, ContrastAdaptiveSharpening)>();
        match p.aa {
            Aa::Fxaa => {
                e.insert(Fxaa::default());
            }
            Aa::Smaa => {
                e.insert(Smaa { preset: SmaaPreset::High });
            }
            Aa::Taa => {
                e.insert(TemporalAntiAliasing::default());
                if let Some(b) = taa_mip_bias() {
                    e.insert(MipBias(b));
                }
            }
        }
        let sharpen = sharpen_strength(p.aa);
        if sharpen > 0.0 {
            e.insert(ContrastAdaptiveSharpening { enabled: true, sharpening_strength: sharpen, denoise: sharpen_denoise() });
        }
        info!("render: CAS sharpen {sharpen:.2} ({:?})", p.aa);
        // Camera motion blur: OFF by default (owner play-test 2026-10-04: "quite a bit of motion
        // blur, which makes the game feel laggy"). HL's overland volume has MotionBlurAmount 0.2 but
        // caps it at 2.5 % of the screen (`MotionBlurMax`); Bevy's blur has no cap, so fast camera
        // turns smeared far more than HL. `OPENHL_MOTION_BLUR=1` opts in (TAA presets only, as it
        // uses TAA's motion vectors), at HL's amount.
        if p.aa == Aa::Taa && sky::dev_f("OPENHL_MOTION_BLUR").is_some_and(|v| v > 0.0) {
            let amount = look.post_f("MotionBlurAmount").unwrap_or(HL_MOTION_BLUR_AMOUNT).clamp(0.0, 1.0);
            e.insert(MotionBlur { shutter_angle: amount, samples: if settings.quality == Quality::Ultra { 4 } else { 2 } });
        } else {
            e.remove::<MotionBlur>();
        }
        match p.ssao {
            Some(q) => e.insert(ScreenSpaceAmbientOcclusion { quality_level: q, constant_object_thickness: 0.25, ..default() }),
            None => e.remove::<ScreenSpaceAmbientOcclusion>(),
        };
        match contact_shadow_override().unwrap_or(p.contact_shadow_steps) {
            // HL: ContactShadowLength 0.05 (5% of the screen, ~0.5 m at gameplay distances).
            Some(steps) => e.insert(ContactShadows { linear_steps: steps, thickness: 0.15, length: 0.5 }),
            None => e.remove::<ContactShadows>(),
        };
        if p.bloom {
            e.insert(bloom(&look));
        } else {
            e.remove::<Bloom>();
        }
        match settings.exposure {
            ExposureMode::Auto => {
                let pct = |k: &str, d: f32| look.post_f(k).unwrap_or(d).clamp(0.0, 100.0) / 100.0;
                let (lo, hi) = (pct("AutoExposureLowPercent", 80.0), pct("AutoExposureHighPercent", 98.3));
                e.insert(AutoExposure {
                    range: EXPOSURE_RANGE,
                    filter: lo.min(hi - 0.01)..=hi,
                    // UE "speed up" = brightening, in stops/s.
                    speed_brighten: look.post_f("AutoExposureSpeedUp").unwrap_or(3.0),
                    speed_darken: look.post_f("AutoExposureSpeedDown").unwrap_or(1.0),
                    compensation_curve: state.curve.clone().unwrap_or_default(),
                    metering_mask: state.meter_mask.clone().unwrap_or_default(),
                    ..default()
                });
            }
            ExposureMode::Fixed(_) => {
                e.remove::<AutoExposure>();
            }
        }
        // UE VignetteIntensity 0.4 is a gentle darkening of the corners.
        match look.post_f("VignetteIntensity").filter(|v| *v > 0.0) {
            Some(v) => e.insert(Vignette { intensity: (v * 0.5).min(1.0), radius: 0.9, smoothness: 3.0, ..default() }),
            None => e.remove::<Vignette>(),
        };
        // The atmosphere pass composites the sky *over* the cleared target (dst × transmittance):
        // a clear colour would show through, unexposed, as a constant pale veil — invisible at
        // night exposure only when it is black (it also lifted the day sky).
        camera.clear_color = if sky.is_some() { ClearColorConfig::Custom(Color::BLACK) } else { ClearColorConfig::Default };
        match sky {
            Some((_, s)) => {
                let intensity = s.sky_light_intensity * sky::dev_f("OPENHL_SKYLIGHT").unwrap_or(1.0);
                e.insert(BaseSkyLight(intensity));
                e.insert(AtmosphereSettings {
                    sky_view_lut_size: p.sky_view_lut,
                    aerial_view_lut_size: p.aerial_view_lut,
                    // Atmosphere units (= world metres × the aerial perspective scale).
                    aerial_view_lut_max_distance: p.aerial_max_m * look.aerial_scale(),
                    // HL's `AerialPerspectiveStartDepth` (0.3 km; world km, scaled like every
                    // aerial distance): no aerial perspective on anything nearer.
                    openhl_aerial_start: look.atmosphere.aerial_perspective_start_depth_km.max(0.0) * 1000.0 * look.aerial_scale(),
                    rendering_method: if p.raymarch_sky || sky::dev_f("OPENHL_RAYMARCH").is_some() {
                        bevy::pbr::AtmosphereMode::Raymarched
                    } else {
                        bevy::pbr::AtmosphereMode::LookupTexture
                    },
                    ..default()
                });
                match env {
                    Some(mut g) => g.intensity = intensity,
                    None => {
                        e.insert(AtmosphereEnvironmentMapLight {
                            intensity,
                            size: UVec2::splat(p.env_map_size),
                            ..default()
                        });
                    }
                }
            }
            None => {
                // Only the atmosphere passes stop. The env-map chain stays: bevy_pbr builds it once
                // (`prepare_atmosphere_probe_components` runs `Without<AtmosphereEnvironmentMap>`,
                // which removing these never cleared), so removing `GeneratedEnvironmentMapLight`
                // here stopped the filtering for good while the camera kept its last `EnvironmentMapLight`.
                // The loading curtain of every /tp (camera inactive) froze the sky env map at that
                // moment: teleported in by day, the Great Hall's sky specular stayed at day level all
                // night, and the meter crushed the hall black (render-117/118 H, v26 r0 vs r0j).
                e.remove::<AtmosphereSettings>();
                // No sky in the scene (a separate world: HL's dungeons have no SkyLight) => no sky
                // light either: the env map the chain keeps is the last *Overland* sky, and with the
                // dungeon's sun gone it lit Cairn_Dungeon_8 sky-blue at daylight exposure (RC40 check).
                // While the camera is merely inactive (a curtain) this is harmless: the `Some` arm
                // restores the base the moment the sky is back. `OPENHL_DUNGEON_DEFAULT_SUN=1`: kept.
                if !crate::world::dungeon_default_sun() {
                    e.insert(BaseSkyLight(0.0));
                }
            }
        }
        if let Some(mut proj) = projection
            && let Projection::Perspective(pp) = &mut *proj
        {
            pp.far = p.far;
        }
        e.insert(want);
    }
}

/// `OPENHL_DUNGEON_SKY_ANY=1`: any `SceneSky` entity drives a camera's atmosphere, whichever world
/// the camera is in (before the dungeon sky pass fix of 2026-10-16).
pub fn dungeon_sky_any() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_DUNGEON_SKY_ANY").is_ok_and(|v| v.trim() == "1"))
}

/// Whether a sky entity (`sky_separate`: spawned by a separate world's tier) may drive the camera
/// while the client is in a separate world (`in_separate`): HL's separate worlds have no sky unless
/// their own data brings one, and the Overland's sky never carries into them (nor theirs out).
pub fn sky_for_world(sky_separate: bool, in_separate: bool, any: bool) -> bool {
    any || sky_separate == in_separate
}

/// `OPENHL_DUNGEON_CLEAR_BLACK=0`: a separate world clears to the app's `ClearColor` (pre-RC41).
pub fn dungeon_clear_black_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_DUNGEON_CLEAR_BLACK").is_ok_and(|v| v.trim() == "0"))
}

/// The clear colour a world camera wants: black in a separate world (HL's dungeons have no sky
/// sphere: what lies beyond the cave walls is black), else unchanged.
pub fn world_clear(current: &ClearColorConfig, separate_world: bool, enabled: bool) -> Option<ClearColorConfig> {
    (separate_world && enabled && !matches!(current, ClearColorConfig::Custom(c) if *c == Color::BLACK)).then_some(ClearColorConfig::Custom(Color::BLACK))
}

/// RC41 render-152 (bisect run B): with no sky the world camera cleared to the app's sky-blue
/// `ClearColor` (0.55, 0.68, 0.85), written raw into the HDR target; every gap in a cave's shell
/// (and the void past its far walls) showed it, and HL's dungeon exposure (+11..+12 stops at the
/// EV100 <= 1 clamp) blew it to the remaining white patches in Cav_Dungeon_03. On the way back
/// `apply_cameras` (sky present: black clear) owns the camera again.
#[cfg(not(target_arch = "wasm32"))]
fn dungeon_clear_black(world: Option<Res<crate::dungeons::travel::CurrentWorld>>, mut cams: Query<(&mut Camera, Option<&bevy::camera::RenderTarget>), With<Camera3d>>) {
    let separate = ppv::areafog::in_separate_world(world.as_deref());
    for (mut cam, target) in &mut cams {
        // Dungeon-render 2026-10-16: the capture canvas (`OPENHL_CAPTURE_DIR`, `cine::is_capture_target`)
        // is the world camera's own target, so it takes the black clear too; every capture-env dungeon
        // run before this kept the sky-blue clear (the bisect printed `camera Default`) and any pixel
        // the dungeon had not drawn yet went white at HL's clamp. Other image targets (the HUD
        // minimap, portraits) keep their own clear.
        if matches!(target, Some(bevy::camera::RenderTarget::Image(_))) && !crate::cine::is_capture_target(target) {
            continue;
        }
        if let Some(c) = world_clear(&cam.clear_color, separate, dungeon_clear_black_enabled()) {
            cam.clear_color = c;
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn dungeon_clear_black() {}

/// `OPENHL_DUNGEON_ENVMAP=1`: the camera keeps its environment map in a separate world (pre-RC41).
pub fn dungeon_envmap_kept() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_DUNGEON_ENVMAP").is_ok_and(|v| v.trim() == "1"))
}

/// RC41: the camera's `EnvironmentMapLight` is generated once from the Overland sky
/// (`AtmosphereEnvironmentMapLight` -> `GeneratedEnvironmentMapLight` -> this) and kept its intensity
/// (2.1) in a separate world even with the sky light zeroed: every surface took the last daylight
/// sky's diffuse and specular, an even floor over HL's cave clamps. HL's caves have no sky light.
/// Off there; the intensity it had is restored on the way back.
#[cfg(not(target_arch = "wasm32"))]
fn dungeon_envmap_off(world: Option<Res<crate::dungeons::travel::CurrentWorld>>, mut cams: Query<(Entity, &mut bevy::light::EnvironmentMapLight), With<Camera3d>>, mut kept: Local<std::collections::HashMap<Entity, f32>>) {
    let separate = ppv::areafog::in_separate_world(world.as_deref()) && !dungeon_envmap_kept();
    for (e, mut env) in &mut cams {
        if separate {
            if env.intensity != 0.0 {
                kept.entry(e).or_insert(env.intensity);
                env.intensity = 0.0;
            }
        } else if let Some(i) = kept.remove(&e) {
            env.intensity = i;
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn dungeon_envmap_off() {}

type SkyCameraParts<'a> = (
    Ref<'a, BaseGrading>,
    &'a mut ColorGrading,
    Option<Ref<'a, BaseSkyLight>>,
    Option<&'a mut AtmosphereEnvironmentMapLight>,
    Option<&'a mut GeneratedEnvironmentMapLight>,
);

/// RC32 "too bright" (research too-bright.md item 2): the uniform bounce fill ([`AmbientBase`]) is
/// ours, not HL's (HL's indirect is its probes plus a sky-only hemisphere floor), and in sky-blocked
/// rooms it sat 1.4-2.7 stops above HL's interior probe bounce, flat and directionless. Enclosed
/// (`ppv::mood::MoodState::indoors`, smoothed over [`ENCLOSED_SMOOTH_S`]) it keeps this fraction.
/// `OPENHL_INDOOR_FILL=<0..1>` overrides (1 = RC31, 0.25 = RC32-RC41).
/// Castle pass (2026-10-16, research/castle-indoor-exposure.md Q2): at 0.25 the fill alone put the
/// castle's walls at EV100 5.9 (44 UE nits of ambient on albedo-0.3 stone) where HL's probe bounce in
/// the same corridor is EV -2..-1.3, 0.7 stop over the old indoor cap by itself; 0.01 leaves the walls
/// at EV ~1.3, under the lamp pools, still ~3 stops over HL's probes.
pub const INDOOR_FILL: f32 = 0.01;
/// Time constant (s) of the enclosed weight that scales the fill and the night exposure lift.
const ENCLOSED_SMOOTH_S: f32 = 0.75;

/// [`INDOOR_FILL`] or `OPENHL_INDOOR_FILL` (read once).
pub fn indoor_fill() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_INDOOR_FILL").ok().and_then(|v| v.trim().parse::<f32>().ok()).filter(|v| v.is_finite()).map_or(INDOOR_FILL, |v| v.clamp(0.0, 1.0)))
}

/// `OPENHL_NIGHT_EXPOSURE_GATE=0`: the night exposure lift applies indoors too (RC31; read once).
fn night_exposure_gated() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !matches!(std::env::var("OPENHL_NIGHT_EXPOSURE_GATE").ok().as_deref().map(str::trim), Some("0" | "off" | "false")))
}

/// The fill multiplier and the night exposure lift at enclosed weight `w` (0 outdoors, 1 enclosed):
/// `(lerp(1, fill, w), night_exposure × (1 − w))`.
pub fn enclosed_scales(w: f32, fill: f32, night_exposure: f32) -> (f32, f32) {
    let w = w.clamp(0.0, 1.0);
    (1.0 + (fill - 1.0) * w, night_exposure * (1.0 - w))
}

/// One smoothing step of the enclosed weight towards `target` over `dt` seconds.
fn smooth_enclosed(prev: Option<f32>, target: f32, dt: f32) -> f32 {
    let Some(w) = prev else { return target };
    let next = w + (target - w) * (1.0 - (-dt.max(0.0) / ENCLOSED_SMOOTH_S).exp());
    if (next - target).abs() < 1e-3 { target } else { next }
}

/// Day/night ([`SkyState`]) on top of what [`apply_cameras`] set: HL's exposure-driven
/// white balance / tint / saturation, the sky light, and the GI / ambient level.
#[allow(clippy::too_many_arguments)]
fn apply_sky_state(
    sky: Option<Res<SkyState>>,
    mut cams: Query<SkyCameraParts>,
    mut volumes: Query<&mut bevy::light::IrradianceVolume>,
    mut ambient: ResMut<GlobalAmbientLight>,
    ambient_base: Option<Res<AmbientBase>>,
    area: Option<Res<ppv::areafog::AreaLighting>>,
    mood: Option<Res<ppv::mood::MoodState>>,
    time: Res<Time<Real>>,
    mut enclosed: Local<Option<f32>>,
    #[cfg(not(target_arch = "wasm32"))] world: Option<Res<crate::dungeons::travel::CurrentWorld>>,
    mut was_separate: Local<bool>,
    keep: Option<Res<gi::GiAmbientKeep>>,
    sky_floor: Option<Res<probes::HlSkyFloor>>,
    (studio, mut studio_was): (Option<Res<studio::StudioLook>>, Local<bool>),
) {
    // rc85: the creator studio keeps one grade at every hour (no day/night shift; render::studio).
    let studio_on = studio::active(studio.as_deref());
    let studio_changed = *studio_was != studio_on;
    *studio_was = studio_on;
    // Castle pass: the GI bake's reduction of the fill is a factor applied here, not a one-shot
    // multiply of the base (`gi::GiAmbientKeep`; 1 with `OPENHL_AMBIENT_KEEP_STATEFUL=0`, where the
    // base already carries it).
    let keep_changed = keep.as_ref().is_some_and(|k| k.is_changed());
    let keep_k = keep.as_deref().filter(|_| gi::ambient_keep_stateful()).map_or(1.0, |k| k.0);
    // RC41 audit R2-1: a separate world's fill is not the Overland's day/night sky ambient (nor its
    // enclosed-room fill, which never applied there: no area context): the dungeon fill as set.
    // `OPENHL_DUNGEON_SKY_AMBIENT=1`: scaled like the Overland (pre-RC41).
    #[cfg(not(target_arch = "wasm32"))]
    let separate = ppv::areafog::in_separate_world(world.as_deref()) && !std::env::var("OPENHL_DUNGEON_SKY_AMBIENT").is_ok_and(|v| v.trim() == "1");
    #[cfg(target_arch = "wasm32")]
    let separate = false;
    let world_changed = *was_separate != separate;
    *was_separate = separate;
    let area_changed = area.as_ref().is_some_and(|a| a.is_changed());
    let area_sky = area.as_deref().map_or(1.0, |a| a.sky_light);
    // The enclosed weight (smoothed: the mood state flips 0/1 after its debounce).
    let target = mood.as_deref().map_or(0.0, |m| m.indoors.clamp(0.0, 1.0));
    let w = smooth_enclosed(*enclosed, target, time.delta_secs());
    let enclosed_changed = enclosed.is_none_or(|p| (p - w).abs() > 1e-4);
    *enclosed = Some(w);
    let Some(sky) = sky else {
        // No day/night cycle: the base grading (exposure bias) is the grading.
        for (base, mut grading, ..) in &mut cams {
            if base.is_changed() {
                *grading = base.0.clone();
            }
        }
        // (and the fill is the level's value times the GI keep, as the one-shot multiply gave)
        if let Some(b) = ambient_base
            && (keep_changed || b.is_changed())
        {
            let want = b.0 * keep_k;
            if (ambient.brightness - want).abs() > want.abs() * 1e-4 + 1e-9 {
                ambient.brightness = want;
            }
        }
        return;
    };
    // RC55b (interiors agent, additive): HL's night-to-day sky floor reaches our GI and the fill too
    // (`probes::HlSkyFloor`, 0 when off), so they rise with HL's probe volumes.
    let floor_changed = sky_floor.as_ref().is_some_and(|f| f.is_changed());
    let ambient_now = probes::floored_ambient(sky.ambient, sky.sky_scale, sky.sky_light, sky_floor.as_deref().map_or(0.0, |f| f.0));
    let changed = sky.is_changed() || area_changed || enclosed_changed || world_changed || keep_changed || floor_changed || studio_changed;
    let (fill_k, mut night_exposure) = enclosed_scales(w, indoor_fill(), sky.night_exposure);
    if !night_exposure_gated() {
        night_exposure = sky.night_exposure;
    }
    for (base, mut grading, base_sky, atmo_env, gen_env) in &mut cams {
        if changed || base.is_changed() {
            let mut g = base.0.clone();
            if !studio_on && !sky::dev_f("OPENHL_DAYNIGHT_GRADE").is_some_and(|v| v == 0.0) {
                let (dt, dtint) = sky::white_temp_shift(sky.white_temp);
                g.global.temperature += dt;
                // UE WhiteTint (−0.15 at night) is left out: its Bevy equivalent is far
                // stronger (±0.075 swung the night from purple to green); the white
                // balance and the spring tint alone give HL's blue nights.
                g.global.tint += dtint + sky.night_tint;
                g.global.temperature += sky.night_temperature;
                g.global.exposure += night_exposure;
                g.global.post_saturation *= sky.saturation;
            }
            *grading = g;
        }
        if let Some(b) = base_sky
            && (changed || b.is_changed())
        {
            let i = b.0 * sky.sky_light * area_sky;
            if let Some(mut a) = atmo_env {
                a.intensity = i;
            }
            if let Some(mut g) = gen_env {
                g.intensity = i;
            }
        }
    }
    // Every frame: GI refreshes spawn fresh volumes at intensity 1.
    for mut v in &mut volumes {
        // HL's baked probe volumes (render/probes.rs) carry their own time of day; a negative
        // intensity marks them for the shader's priority weighting.
        if v.intensity < 0.0 {
            continue;
        }
        if (v.intensity - ambient_now).abs() > 1e-9 {
            v.intensity = ambient_now;
        }
    }
    // The uniform bounce fill (the level's value, GI-reduced).
    if let Some(b) = ambient_base
        && (changed || b.is_changed())
    {
        let want = if separate { b.0 * keep_k } else { b.0 * ambient_now * fill_k * keep_k };
        if (ambient.brightness - want).abs() > want.abs() * 1e-4 + 1e-9 {
            ambient.brightness = want;
        }
    }
}

/// The level's uniform ambient before the day/night scaling (set with the level's
/// lights, reduced by the GI bake like `GlobalAmbientLight` itself).
#[derive(Resource, Clone, Copy, Debug)]
pub struct AmbientBase(pub f32);

/// Whether the medium drops the area's fog ratios for the room's (`apply_medium`): HL's
/// enclosed test (`ppv::mood::enclosed`: an interior area context and cover), as the own-colour fog
/// (`ppv::heightfog`) and the post-process domains already use. RC89 atmosphere pass: the raw
/// region-bounds-and-cover test read every tree canopy in the Forbidden Forest as indoors
/// (`hwi_sanctum_int`'s 5.8 km bounds cover the whole forest), so under the trees the medium lost
/// the forest's density / falloff ratios (owner's log 15:48:47-15:50:37, `camera indoors true
/// (region interior false, covered true)`). `OPENHL_MEDIUM_RAW_INDOORS=1` = that raw test.
fn medium_indoors(
    areas: Option<&crate::world::areas::AreaState>,
    ws: Option<&crate::world::stream::WorldStream>,
    cam: Option<Vec3>,
    shelter: Option<&rainocc::CameraShelter>,
) -> bool {
    static RAW: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *RAW.get_or_init(|| std::env::var("OPENHL_MEDIUM_RAW_INDOORS").is_ok_and(|v| v.trim() == "1")) {
        return rainocc::camera_indoors(ws, cam, shelter);
    }
    ppv::mood::enclosed(areas, ws, cam, shelter).0
}

/// Height fog and Mie by time of day (and the weather's overcast haze): the atmosphere's
/// medium is rebuilt (a LUT upload) only when either moves by a third of a stop, at most every 2 s.
fn apply_medium(
    time: Res<Time<Real>>,
    sky: Option<Res<SkyState>>,
    look: Res<HlLook>,
    atmospheres: Query<&bevy::light::Atmosphere>,
    mut media: ResMut<Assets<bevy::light::atmosphere::ScatteringMedium>>,
    mut last: Local<Option<(i32, i32, i32, i32, f32)>>,
    weather: Res<postfx::Weather>,
    area: Option<Res<ppv::areafog::AreaLighting>>,
    ws: Option<Res<crate::world::stream::WorldStream>>,
    shelter: Option<Res<rainocc::CameraShelter>>,
    areas: Option<Res<crate::world::areas::AreaState>>,
    cams: Query<(&Camera, &GlobalTransform), With<Camera3d>>,
) {
    let Some(sky) = sky else { return };
    let mut area = area.as_deref().copied().unwrap_or_default();
    // Indoors HL's height fog in-scatters its fixed FogInscatteringColor, not the sun; Bevy's
    // aerial perspective would in-scatter the unoccluded sun through the denser medium (×40 at
    // the Sealed Door: a sunlit white haze in a dungeon). Indoors keep the outdoor medium and let
    // the volumetric fog box (volfog, which carries HL's density) make the room's fog.
    let cam = cams.iter().find(|(c, _)| c.is_active).map(|(_, t)| t.translation());
    if medium_indoors(areas.as_deref(), ws.as_deref(), cam, shelter.as_deref()) {
        area.fog = 1.0;
        area.falloff = 1.0;
    }
    let q = |x: f32| (x.max(1e-4).log2() * 3.0).round() as i32;
    // With extracted global lighting volumes the Mie ratio already holds HL's
    // OvercastGlobalBlendable (Mie 0.05 by the overcast domain and its remap curve).
    let mie_w = if area.active { area.mie } else { postfx::overcast_mie(weather.overcast) };
    // HL `HeightFogContribution` (overcast-2 item 4): the global volumes' blend (the overcast
    // blendable's 0.5), else the overcast domain's own lerp 1 -> 0.5; `OPENHL_FOG_CONTRIBUTION=0` = 1.
    let contribution = if !fog_contribution_enabled() {
        1.0
    } else if area.active {
        area.contribution
    } else {
        overcast_fog_contribution(weather.overcast)
    };
    let key = (q(sky.fog * weather.fog_ratio * area.fog), q(sky.mie * mie_w), q(area.falloff * weather.fog_falloff_ratio), q(contribution));
    let now = time.elapsed_secs();
    if last.is_some_and(|l| (l.0, l.1, l.2, l.3) == key || now - l.4 < 2.0) {
        return;
    }
    if sky::dev_f("OPENHL_EARTH").is_some() || sky::dev_f("OPENHL_DAYNIGHT_MEDIUM").is_some_and(|v| v == 0.0) {
        return;
    }
    let (fog, mie, falloff) = (2f32.powf(key.0 as f32 / 3.0), 2f32.powf(key.1 as f32 / 3.0), 2f32.powf(key.2 as f32 / 3.0));
    let contribution = if key.3 == q(1.0) { 1.0 } else { 2f32.powf(key.3 as f32 / 3.0).min(1.0) };
    for a in &atmospheres {
        let _ = media.insert(a.medium.id(), look.medium_full(fog, mie, falloff, contribution));
    }
    if !atmospheres.is_empty() {
        debug!("render: atmosphere medium for fog x{fog:.2}, Mie x{mie:.2}, falloff x{falloff:.2}, sky contribution {contribution:.2}");
        *last = Some((key.0, key.1, key.2, key.3, now));
    }
}

/// `OPENHL_FOG_CONTRIBUTION=0`: the height fog keeps the full sky colour under overcast (pre-RC31).
pub fn fog_contribution_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_FOG_CONTRIBUTION").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off")))
}

/// HL `OvercastGlobalBlendable` `Sky.ArtDirection.HeightFogContribution` 0.5, blended by the
/// overcast domain from the clear day's 1.0 [I] (used without extracted global volumes).
pub const OVERCAST_FOG_CONTRIBUTION: f32 = 0.5;
pub fn overcast_fog_contribution(overcast: f32) -> f32 {
    1.0 + (OVERCAST_FOG_CONTRIBUTION - 1.0) * overcast.clamp(0.0, 1.0)
}

/// Fixed exposure: HL's compensation at a sunlit exterior's average EV100 (~13),
/// converted to Bevy's target (18% grey instead of 1.0 is part of the curve).
pub(crate) fn fixed_compensation(look: &HlLook) -> f32 {
    let Some(keys) = look.auto_exposure_bias_curve.as_ref().filter(|k| !k.is_empty()) else { return 0.0 };
    let x = 13.0;
    let mut y = keys[0][1];
    for w in keys.windows(2) {
        if x >= w[0][0] && x <= w[1][0] {
            let t = (x - w[0][0]) / (w[1][0] - w[0][0]).max(1e-6);
            y = w[0][1] + (w[1][1] - w[0][1]) * t;
        }
    }
    y
}

/// Sun cascades / shadow map sizes / contact shadows per preset.
/// HL renders one whole-scene shadowed directional light (the sun, or the moon at night).
/// Every shadowed `DirectionalLight` costs a full cascade set (`directional_light_shadow_map`,
/// ~64 MiB a light at 2048² on High). Levels that author their own directional light (dungeon
/// sublevels, interiors) used to add theirs: dungeon-2 grew the shadow texture 80 → 592 MiB over
/// two world switches. Keep the shadow on one light: the shadowed day/night-driven sun or moon,
/// else the brightest shadowed one. `OPENHL_ONE_SUN_SHADOW=0` = off.
fn one_shadowed_sun(
    mut lights: Query<(Entity, &mut DirectionalLight, Has<crate::world::LevelSun>, Has<crate::daynight::MoonLight>)>,
    mut last: Local<(usize, usize)>,
) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var("OPENHL_ONE_SUN_SHADOW").map_or(true, |v| v != "0")) {
        return;
    }
    let shadowed: Vec<(Entity, f32, bool)> =
        lights.iter().filter(|(_, l, ..)| l.shadow_maps_enabled).map(|(e, l, sun, moon)| (e, l.illuminance, sun || moon)).collect();
    let total = lights.iter().count();
    if (total, shadowed.len()) != *last {
        *last = (total, shadowed.len());
        info!("render: {total} directional light(s), {} shadowed before the one-sun rule", shadowed.len());
    }
    if shadowed.len() <= 1 {
        return;
    }
    let keep = shadowed
        .iter()
        .max_by(|a, b| a.2.cmp(&b.2).then(a.1.total_cmp(&b.1)))
        .map(|k| k.0);
    for (e, mut l, ..) in &mut lights {
        if Some(e) != keep && l.shadow_maps_enabled {
            l.shadow_maps_enabled = false;
        }
    }
}

/// Directional PCSS light size (Bevy's pcss example uses 10).
const PCSS_SIZE: f32 = 8.0;

fn apply_lights(
    mut commands: Commands,
    settings: Res<RenderSettings>,
    mut dir_map: ResMut<DirectionalLightShadowMap>,
    mut point_map: ResMut<PointLightShadowMap>,
    mut suns: Query<(Entity, &mut DirectionalLight, &mut CascadeShadowConfig)>,
) {
    let changed = settings.is_changed();
    let p = settings.quality.preset();
    if changed {
        // A/B override for perf work: OPENHL_SHADOW_MAP (px per cascade; HL High = 2048).
        let size = sky::dev_f("OPENHL_SHADOW_MAP").map_or(p.shadow_map, |s| (s as usize).clamp(256, 8192));
        if dir_map.size != size {
            dir_map.size = size;
        }
        if point_map.size != p.point_shadow_map {
            point_map.size = p.point_shadow_map;
        }
    }
    for (entity, mut light, mut cfg) in &mut suns {
        if !(changed || light.is_added()) {
            continue;
        }
        // The sun also sees the shadow-only cloud caster (render/clouds.rs).
        commands.entity(entity).try_insert(bevy::camera::visibility::RenderLayers::from_layers(&[0, clouds::CLOUD_SHADOW_LAYER]));
        // A/B overrides for perf work: OPENHL_SUN_CASCADES, OPENHL_SHADOW_DISTANCE (m).
        let cascades = sky::dev_f("OPENHL_SUN_CASCADES").map_or(p.cascades, |c| (c as usize).clamp(1, 4));
        let distance = sky::dev_f("OPENHL_SHADOW_DISTANCE").unwrap_or(p.shadow_distance).max(p.first_cascade_far + 1.0);
        *cfg = CascadeShadowConfigBuilder {
            num_cascades: cascades,
            minimum_distance: 0.1,
            first_cascade_far_bound: p.first_cascade_far,
            maximum_distance: distance,
            // UE CascadeTransitionFraction 0.3 (HL).
            overlap_proportion: 0.3,
        }
        .build();
        let want = light.shadow_maps_enabled && contact_shadow_override().unwrap_or(p.contact_shadow_steps).is_some();
        if light.contact_shadows_enabled != want {
            light.contact_shadows_enabled = want;
        }
        // PCSS on Ultra (HL's penumbra: sharp at contact, soft with distance). Bevy's size is in
        // shadow-map texel units for directional lights; `OPENHL_PCSS_SIZE` tunes it, 0 = off.
        // (Texel units: at HL's 2048² Ultra map half the RC28 4096² size keeps the same penumbra.)
        let pcss_default = if shadow_parity() || ultra_epic_shadows() { PCSS_SIZE * 0.5 } else { PCSS_SIZE };
        let pcss = if settings.quality == Quality::Ultra { sky::dev_f("OPENHL_PCSS_SIZE").unwrap_or(pcss_default) } else { 0.0 };
        let want = (pcss > 0.0).then_some(pcss);
        if light.soft_shadow_size != want {
            light.soft_shadow_size = want;
        }
    }
}

#[cfg(test)]
mod tier_switch_tests {
    use super::*;

    /// rc84: a menu tier change with another view key warms before the cameras switch; same-key
    /// changes, the first frame and the escape apply at once; a governor step keeps the key.
    #[test]
    fn tier_changes_keep_the_old_key_until_compiled() {
        use Quality::*;
        assert_eq!(tier_step(None, High, false, None, true), TierStep::Apply);
        assert_eq!(tier_step(Some(High), High, false, None, true), TierStep::Hold);
        // High (TAA, SSAO) -> Low (FXAA, none): another key.
        assert!(!same_view_key(&High.preset(), &Low.preset()));
        assert_eq!(tier_step(Some(High), Low, false, None, true), TierStep::Warm);
        assert_eq!(tier_step(Some(High), Low, false, Some((0.5, Some(0.5))), true), TierStep::Hold);
        assert_eq!(tier_step(Some(High), Low, false, Some((3.0, None)), true), TierStep::Hold);
        assert_eq!(tier_step(Some(High), Low, false, Some((3.0, Some(TIER_WARM_QUIET_S))), true), TierStep::Apply);
        assert_eq!(tier_step(Some(High), Low, false, Some((TIER_WARM_MAX_S, None)), true), TierStep::Apply);
        assert_eq!(tier_step(Some(High), Low, false, None, false), TierStep::Apply, "OPENHL_TIER_WARM=0");
        // Low -> VeryLow share a key (when no `OPENHL_AA` override changes one of them).
        if same_view_key(&Low.preset(), &VeryLow.preset()) {
            assert_eq!(tier_step(Some(Low), VeryLow, false, None, true), TierStep::Apply);
        }
        let gov = if governor_keeps_view_key() { TierStep::Hold } else { TierStep::Apply };
        assert_eq!(tier_step(Some(High), Medium, true, None, true), gov);
    }

    /// Initialise-in-World: the switch driver and `apply_cameras` (overlapping camera queries) run
    /// on a world with a window camera, and a Low pick spawns one warm camera that keeps the key.
    #[test]
    fn tier_switch_systems_initialise_in_world() {
        use bevy::ecs::system::RunSystemOnce;
        let mut world = World::new();
        world.insert_resource(RenderSettings::default());
        world.insert_resource(Time::<Real>::default());
        world.init_resource::<TierSwitch>();
        world.init_resource::<Assets<Image>>();
        world.init_resource::<HlLook>();
        world.init_resource::<LookState>();
        world.spawn((Camera3d::default(), Camera::default(), GlobalTransform::default()));
        world.run_system_once(drive_tier_switch).expect("drive_tier_switch params valid");
        assert_eq!(world.resource::<TierSwitch>().key, Some(Quality::High));
        world.resource_mut::<RenderSettings>().quality = Quality::Low;
        world.run_system_once(drive_tier_switch).expect("drive_tier_switch params valid");
        let mut q = world.query::<&TierWarmCamera>();
        if tier_warm_enabled() {
            assert_eq!(q.iter(&world).count(), 1, "one warm camera");
            assert_eq!(world.resource::<TierSwitch>().key, Some(Quality::High), "the key waits");
        }
        world.run_system_once(apply_cameras).expect("apply_cameras params valid");
    }
}

#[cfg(test)]
mod fog_contribution_tests {
    use super::*;

    /// `OvercastGlobalBlendable` `HeightFogContribution` 0.5, lerped by the overcast domain.
    #[test]
    fn overcast_halves_the_sky_share_of_the_fog() {
        assert_eq!(overcast_fog_contribution(0.0), 1.0);
        assert_eq!(overcast_fog_contribution(1.0), 0.5);
        assert!((overcast_fog_contribution(0.2) - 0.9).abs() < 1e-6);
        assert_eq!(overcast_fog_contribution(5.0), 0.5);
    }
}
#[cfg(test)]
mod shadow_parity_tests {
    use super::*;

    /// HL's `[ShadowQuality@N]` CSM buckets (DefaultScalability.ini): Low/Medium 2 × 1024,
    /// High/Epic 2048 (docs/design/hl-pipeline-parity.md §7.2).
    #[test]
    fn presets_match_hl_shadow_buckets() {
        if !shadow_parity() {
            return; // OPENHL_SHADOW_PARITY=0 in the test environment
        }
        let m = Quality::Medium.preset();
        assert_eq!((m.cascades, m.shadow_map), (2, 1024));
        assert!(m.shadow_distance < Quality::High.preset().shadow_distance);
        let l = Quality::Low.preset();
        assert_eq!((l.cascades, l.shadow_map), (2, 1024));
        let h = Quality::High.preset();
        assert_eq!((h.cascades, h.shadow_map), (3, 2048));
        assert_eq!(Quality::Ultra.preset().shadow_map, 2048);
        // The RC28 presets are still there for the A/B.
        assert_eq!(Quality::Medium.preset_rc28().shadow_map, 2048);
        assert_eq!(Quality::Ultra.preset_rc28().shadow_map, 4096);
    }

    /// rc84: Ultra's cascades are HL Epic's 2048 by default (4096 with the escape).
    #[test]
    fn ultra_uses_hl_epic_cascades() {
        let want = if shadow_parity() || ultra_epic_shadows() { 2048 } else { 4096 };
        assert_eq!(Quality::Ultra.preset().shadow_map, want);
        assert_eq!(Quality::High.preset().shadow_map, 2048);
    }
}

#[cfg(test)]
mod world_sky_tests {
    use super::sky_for_world;

    /// A separate world takes only its own sky; the Overland only the Overland's; the escape takes any.
    #[test]
    fn sky_follows_the_kind_of_world() {
        assert!(!sky_for_world(false, true, false), "the Overland's sky must not light a dungeon");
        assert!(sky_for_world(true, true, false), "a separate world's own sky counts there");
        assert!(sky_for_world(false, false, false));
        assert!(!sky_for_world(true, false, false), "a dungeon's sky never carries out to the Overland");
        assert!(sky_for_world(false, true, true) && sky_for_world(true, false, true), "OPENHL_DUNGEON_SKY_ANY=1");
    }
}

#[cfg(test)]
mod clear_tests {
    use super::*;

    #[test]
    fn separate_worlds_clear_black() {
        let sky_blue = ClearColorConfig::Default;
        assert_eq!(world_clear(&sky_blue, true, true).map(|c| matches!(c, ClearColorConfig::Custom(x) if x == Color::BLACK)), Some(true));
        assert!(world_clear(&sky_blue, false, true).is_none());
        assert!(world_clear(&sky_blue, true, false).is_none());
        assert!(world_clear(&ClearColorConfig::Custom(Color::BLACK), true, true).is_none());
    }
}

#[cfg(test)]
mod enclosed_fill_tests {
    use super::*;

    /// RC32 "too bright": enclosed, the uniform fill keeps INDOOR_FILL and the night lift goes;
    /// outdoors both are as before; the weight eases in instead of stepping.
    #[test]
    fn enclosed_weight_scales_fill_and_night_lift() {
        assert_eq!(enclosed_scales(0.0, INDOOR_FILL, 0.3), (1.0, 0.3));
        let (k, n) = enclosed_scales(1.0, INDOOR_FILL, 0.3);
        assert!((k - INDOOR_FILL).abs() < 1e-6 && n.abs() < 1e-6, "{k} {n}");
        let (k, n) = enclosed_scales(0.5, 0.25, 0.3);
        assert!((k - 0.625).abs() < 1e-6 && (n - 0.15).abs() < 1e-6);
        // Smoothing: first frame takes the target, then eases with ENCLOSED_SMOOTH_S, snapping near it.
        assert_eq!(smooth_enclosed(None, 1.0, 0.016), 1.0);
        let w = smooth_enclosed(Some(0.0), 1.0, ENCLOSED_SMOOTH_S);
        assert!((w - (1.0 - (-1.0f32).exp())).abs() < 1e-5, "{w}");
        assert_eq!(smooth_enclosed(Some(0.9995), 1.0, 0.016), 1.0);
    }

    #[test]
    fn apply_sky_state_initialises_in_world() {
        let mut world = World::new();
        let _ = IntoSystem::into_system(apply_sky_state).initialize(&mut world);
    }
}

#[cfg(test)]
mod material_keycheck_tests {
    use bevy::prelude::*;

    /// Baseline frame-time pass (`OPENHL_MAT_KEYCHECK=1`, vendored bevy_pbr): a texture swap (the
    /// streamer's mip change) keeps a material's specialization hash, so its entities are not
    /// re-specialized; anything the pipeline reads (alpha mode, a texture slot appearing,
    /// double-sidedness) changes it.
    #[test]
    fn texture_swap_keeps_the_key_and_pipeline_changes_do_not() {
        let h = bevy::pbr::openhl_material_spec_hash::<StandardMaterial>;
        let a = Handle::<Image>::Uuid(bevy::asset::uuid::Uuid::from_u128(1), default());
        let b = Handle::<Image>::Uuid(bevy::asset::uuid::Uuid::from_u128(2), default());
        let base = StandardMaterial { base_color_texture: Some(a.clone()), normal_map_texture: Some(a), ..default() };
        let swapped = StandardMaterial { base_color_texture: Some(b.clone()), normal_map_texture: Some(b), ..base.clone() };
        assert_eq!(h(&base), h(&swapped));
        assert_ne!(h(&base), h(&StandardMaterial { alpha_mode: AlphaMode::Mask(0.5), ..base.clone() }));
        assert_ne!(h(&StandardMaterial { alpha_mode: AlphaMode::Mask(0.5), ..base.clone() }), h(&StandardMaterial { alpha_mode: AlphaMode::Mask(0.3), ..base.clone() }));
        assert_ne!(h(&base), h(&StandardMaterial { normal_map_texture: None, ..base.clone() }));
        assert_ne!(h(&base), h(&StandardMaterial { double_sided: true, cull_mode: None, ..base.clone() }));
        assert_eq!(h(&base), h(&StandardMaterial { base_color: Color::srgb(0.2, 0.3, 0.4), ..base.clone() }), "uniform data is not part of the key");
    }

    /// Review fix K1: a frame's events fold per material against the start-of-frame hash.
    #[test]
    fn events_fold_per_material_within_a_frame() {
        use bevy::asset::{AssetEvent, AssetId};
        use bevy::pbr::{OpenhlMaterialKeys, openhl_fold_material_events};
        let id = AssetId::<StandardMaterial>::Uuid { uuid: bevy::asset::uuid::Uuid::from_u128(7) };
        let mut keys = OpenhlMaterialKeys::<StandardMaterial>::default();
        // Frame 1: added (hash 1): never "unchanged".
        openhl_fold_material_events([&AssetEvent::Added { id }], |_| Some(1), &mut keys);
        assert!(!keys.unchanged.contains(&id));
        // Frame 2: a texture swap (hash stays 1): unchanged.
        openhl_fold_material_events([&AssetEvent::Modified { id }], |_| Some(1), &mut keys);
        assert!(keys.unchanged.contains(&id));
        // Frame 3: a key change (1 -> 2) and a second Modified in the same frame: changed.
        let m = AssetEvent::Modified { id };
        openhl_fold_material_events([&m, &m], |_| Some(2), &mut keys);
        assert!(!keys.unchanged.contains(&id), "two Modified events with a key change between them");
        // Frame 4: re-added and modified in one frame (hash unchanged): still re-specialized.
        openhl_fold_material_events([&AssetEvent::Added { id }, &AssetEvent::Modified { id }], |_| Some(2), &mut keys);
        assert!(!keys.unchanged.contains(&id), "Added + Modified in one frame");
        // Frame 5: modified, same key: unchanged again; removed: forgotten.
        openhl_fold_material_events([&AssetEvent::Modified { id }], |_| Some(2), &mut keys);
        assert!(keys.unchanged.contains(&id));
        openhl_fold_material_events([&AssetEvent::Removed { id }], |_| None, &mut keys);
        assert!(!keys.unchanged.contains(&id));
        openhl_fold_material_events([&AssetEvent::Modified { id }], |_| Some(2), &mut keys);
        assert!(!keys.unchanged.contains(&id), "no start-of-frame hash after a removal");
    }

    /// Review fixes D1 / D2: read-only main-pass depth only for Bevy's own state, and never when
    /// the material asks to keep its write.
    #[test]
    fn main_depth_readonly_respects_opt_out_and_compare() {
        use bevy::pbr::{MeshPipelineKey, openhl_main_depth_readonly_applies};
        use bevy::render::render_resource::{CompareFunction, DepthBiasState, DepthStencilState, StencilState, TextureFormat};
        let depth = |cmp| DepthStencilState { format: TextureFormat::Depth32Float, depth_write_enabled: Some(true), depth_compare: Some(cmp), stencil: StencilState::default(), bias: DepthBiasState::default() };
        let key = MeshPipelineKey::DEPTH_PREPASS | MeshPipelineKey::NORMAL_PREPASS;
        let mask = bevy::material::RenderPhaseType::AlphaMask;
        assert!(openhl_main_depth_readonly_applies(key, true, mask, &depth(CompareFunction::GreaterEqual), &[]));
        assert!(!openhl_main_depth_readonly_applies(key, true, mask, &depth(CompareFunction::GreaterEqual), &["OPENHL_MAIN_DEPTH_WRITE".into()]), "D1 opt-out");
        assert!(!openhl_main_depth_readonly_applies(key, true, mask, &depth(CompareFunction::Always), &[]), "D2: a material's own compare");
        assert!(!openhl_main_depth_readonly_applies(MeshPipelineKey::empty(), true, mask, &depth(CompareFunction::GreaterEqual), &[]), "no prepass");
        assert!(!openhl_main_depth_readonly_applies(key, false, mask, &depth(CompareFunction::GreaterEqual), &[]), "not in the prepass");
        assert!(!openhl_main_depth_readonly_applies(key, true, bevy::material::RenderPhaseType::Transparent, &depth(CompareFunction::GreaterEqual), &[]));
    }
}

#[cfg(test)]
mod medium_indoors_tests {
    use bevy::prelude::*;

    /// RC89 atmosphere pass: the medium keeps the area's fog under a canopy outdoors (area context
    /// Exterior, covered) and drops it only in an enclosed room, like `ppv::mood::enclosed`.
    #[test]
    fn medium_drops_area_fog_only_in_an_enclosed_room() {
        use crate::world::areas::{AreaContext, AreaState};
        let covered = super::rainocc::CameraShelter { covered: true };
        let area = |ctx| {
            let mut a = AreaState::default();
            a.active = true;
            a.context = ctx;
            a
        };
        let cam = Some(Vec3::ZERO);
        assert!(!super::medium_indoors(Some(&area(AreaContext::Exterior)), None, cam, Some(&covered)), "forest canopy");
        assert!(super::medium_indoors(Some(&area(AreaContext::Interior)), None, cam, Some(&covered)), "a room");
        assert!(!super::medium_indoors(Some(&area(AreaContext::Interior)), None, cam, Some(&super::rainocc::CameraShelter { covered: false })), "open balcony");
    }
}
