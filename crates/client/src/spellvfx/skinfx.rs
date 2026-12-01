//! HL SkinFX drawn on bodies (2026-10-15): the [`SkinFxActive`] state `present` keeps per body
//! (`MultiFX2_SkinFx`: envelope, parameters, curves) becomes the SkinFX layer of the avatar
//! shader (`appearance/avatar.wgsl`, `sfx_*`): HL's `VFX_MF_SkinFX_*` material functions as the
//! permuted character materials run them (`MPMI_*_Skinfx_<Subtype>`), transcribed from the
//! Creator Kit graphs.
//!
//! - HL swaps a body's materials for their SkinFX permutation while an effect runs; here every
//!   skinned mesh under the body gets its own [`AvatarMaterial`] copy ([`SkinFxMat`]; NPC
//!   materials are shared) with [`AvatarParams::skinfx`] written each frame, and its own material
//!   back when the effect ends. Bodies drawn with a plain `StandardMaterial` (creatures) get an
//!   avatar material in mode 0 (their base unchanged) for the effect's length.
//! - One effect per body at a time, as HL's priority (`ESkinFXEffectPriority`, newest wins a tie).
//! - The layer's HL textures (noises, ice, stone) are decoded from the install on first use.
//!
//! Sub-types drawn: `ForceSpell` (Levioso / Accio / Depulso / Descendo / Flipendo hit flash),
//! `Crucio` (Crucio, Imperius' aura, Avada Kedavra's hit), `Deepfreeze` (Glacius frozen),
//! `Arrestomomentum`, `Disillusionment`, `PetrificusWipe`, `Unblockable` (Diffindo). Others
//! are logged once and left undrawn.
//!
//! `OPENHL_SKINFX=0` (the state's own switch) leaves every material untouched.

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use bevy::mesh::skinning::SkinnedMesh;
use bevy::prelude::*;

use super::present::{SkinFxActive, SkinFxRun, skin_fx_enabled};
use crate::appearance::material::{AvatarExt, AvatarMaterial, AvatarParams, SKINFX_SLOTS};

pub const SFX_FORCE: u32 = 1;
pub const SFX_CRUCIO: u32 = 2;
pub const SFX_DEEPFREEZE: u32 = 3;
pub const SFX_ARRESTO: u32 = 4;
pub const SFX_DISILLUSION: u32 = 5;
pub const SFX_PETRIFY: u32 = 6;
pub const SFX_UNBLOCKABLE: u32 = 7;
/// Not a sub-type: the texture set of Revelio's stencil outline (`super::revelio`), decoded here.
pub const REVELIO_TEX: u32 = 100;

/// Display-referred SkinFX emissive gain (HL's `MF_AutoExposureAdaptation` /
/// `MF_BloomAdaptation`): the spell VFX's (`OPENHL_SPELLVFX_GAIN`, default 0.25).
pub(crate) fn display_gain() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_SPELLVFX_GAIN").ok().and_then(|x| x.trim().parse::<f32>().ok()).filter(|g| g.is_finite() && *g > 0.0).unwrap_or(0.25))
}

fn env_off(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| v.trim() == "0")
}

fn env_f32(name: &str, d: f32) -> f32 {
    std::env::var(name).ok().and_then(|x| x.trim().parse::<f32>().ok()).filter(|g| g.is_finite() && *g >= 0.0).unwrap_or(d)
}

/// HL's emissive adaptation cancels the eye adaptation; ours happens later (Bevy auto exposure),
/// so the display gain follows the spell VFX's live [`super::render::SpellAdapt`] (one stop down
/// per stop the eye opens). Before 2026-10-15 SkinFX kept the fixed daylight gain, so Glacius' ice
/// caustics and Disillusionment's shell were brightened by every stop of adaptation at dusk, at
/// night and indoors. `OPENHL_SKINFX_GAIN_ADAPT=0`: the fixed gain.
pub fn gain_adapt_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !env_off("OPENHL_SKINFX_GAIN_ADAPT"))
}

/// HL plays a `MultiFX2_SkinFx` bundle filtered on `FXFilter_SpellUpgrade` / `FXFilter_Spell` only for
/// a talent / Ancient Magic cast (`SkinFxRef::upgrade_only`), never for a plain one. Before 2026-10-28
/// both of Glacius' `Frozen` DeepFreeze bundles ran on every freeze and the newer won the draw, so a
/// plain Glacius drew the mastery talent's `Caustics_EmStrength` 150 (the graph's default is 5) and
/// `TalentPulse`. `OPENHL_SKINFX_UPGRADE_FILTER=0`: play them all, as before.
pub fn upgrade_filter_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !env_off("OPENHL_SKINFX_UPGRADE_FILTER"))
}

/// A stage's SkinFX bundles as a plain cast plays them ([`upgrade_filter_enabled`]).
pub fn plain_cast(fx: &[hlassets::niagara::spells::SkinFxRef]) -> Vec<hlassets::niagara::spells::SkinFxRef> {
    let on = upgrade_filter_enabled();
    fx.iter().filter(|f| !(on && f.upgrade_only)).cloned().collect()
}

/// `OPENHL_SKINFX_ICE_EMISSIVE=<x>`: multiplier on Glacius' caustic emissive (default 1, HL's own
/// `Caustics_EmStrength`; 0 isolates the ice surface).
fn ice_emissive() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| env_f32("OPENHL_SKINFX_ICE_EMISSIVE", 1.0))
}

/// HL's DeepFreeze runs its caustics through `MF_AutoExposureAdaptation` with the "Outdoor Daytime
/// Boost Factor" input left unset, i.e. `MP_EmissiveAdaptation.AutoFinalMultiplier` without the
/// outdoors-daytime boost (`D_EmissiveAdaptationSettings`: `DefaultOutdoorsDaytimeBoost` 1 EV). The
/// shared display gain was tuned on daytime spell particles, which do carry it, so the caustics sit
/// one stop under it. `OPENHL_SKINFX_ICE_NOBOOST=0`: the particle gain as is.
pub const ICE_DAYTIME_BOOST_EV: f32 = 1.0;

/// The shared display gain was tuned on spell particles adapted through `MF_BloomAdaptation`,
/// whose target is `PhysicalBloomTarget` = auto exposure + `PhysicalAutoExpOffset` (2 EV,
/// `D_EmissiveAdaptationSettings`). DeepFreeze's `MF_AutoExposureAdaptation` targets the auto
/// exposure itself, so its emissive sits those 2 EV lower. (A plain Glacius uses the graph's
/// `Caustics_EmStrength` 5; the 150 its `Frozen` stage also carries belongs to the mastery talent's
/// bundle, [`upgrade_filter_enabled`].) At the particle scale a frozen human (smooth cloth / skin:
/// the caustic mask stays open) read as a bright light-blue figure at night (render-151/152, with
/// the talent's 150). `OPENHL_SKINFX_ICE_AUTOADAPT=0`: the particle scale.
pub const ICE_AUTO_VS_BLOOM_EV: f32 = 2.0;

/// What the DeepFreeze caustics' `Caustics_EmStrength` is scaled by here (the
/// `OPENHL_SKINFX_ICE_EMISSIVE` knob x the adaptation-target cut), shared with frozen props.
pub(crate) fn ice_caustic_scale() -> f32 {
    ice_emissive() * ice_boost_cut()
}

fn ice_boost_cut() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| {
        let boost = if env_off("OPENHL_SKINFX_ICE_NOBOOST") { 0.0 } else { ICE_DAYTIME_BOOST_EV };
        let auto = if env_off("OPENHL_SKINFX_ICE_AUTOADAPT") { 0.0 } else { ICE_AUTO_VS_BLOOM_EV };
        2f32.powf(-(boost + auto))
    })
}

/// `OPENHL_SKINFX_ICE_KEEP=legacy`: Glacius' caustic mask on the ice's roughness (the pre-2026-10-15
/// transcription) instead of the graph's `1 - body roughness^2` (packed as a negative texture size).
fn ice_keep_legacy() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_SKINFX_ICE_KEEP").is_ok_and(|v| v.trim().eq_ignore_ascii_case("legacy")))
}

/// Glacius' frozen skin as the kit graph `VFX_MF_SkinFX_DeepFreeze` computes it (2026-10-19, stream
/// C): HL's own `VFX_MF_AlphaErosion_Soft` (saturate(tex x S + 1 - (S + 1)(1 - alpha)), S = 1 + 5 x
/// sharpen), the caustic mask on the body's AMBIENT OCCLUSION (the graph's attribute GUID
/// E8EBD0AD-...; we read it as roughness, which kept the caustics open over cloth and lit frozen
/// enemies up at night), and Alpha^3 on the caustics. `OPENHL_SKINFX_ICE_GRAPH=0`: the previous
/// transcription.
pub fn ice_graph() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !env_off("OPENHL_SKINFX_ICE_GRAPH"))
}

/// HL's `VFX_MF_AlphaErosion_Soft` (its own graph): the eroded alpha of `tex` at `erosion_alpha`.
pub fn alpha_erosion_soft(tex: f32, erosion_alpha: f32, sharpen: f32) -> f32 {
    let k = 1.0 + 5.0 * sharpen;
    (tex * k + 1.0 - (k + 1.0) * (1.0 - erosion_alpha)).clamp(0.0, 1.0)
}

/// `VFX_MF_SkinFX_DeepFreeze`'s caustic mask: max(1 - AO^2, (1 - eroded)^4).
pub fn ice_caustic_mask(ao: f32, eroded: f32) -> f32 {
    let ao = ao.clamp(0.0, 1.0);
    (1.0 - ao * ao).max((1.0 - eroded).powi(4))
}

/// Disillusionment's refraction (HL's `VFX_MF_SkinFX_Disillusionment` refracts the scene behind
/// the body): the body's SkinFX copies draw in Bevy's transmissive phase, which binds a copy of the
/// opaque scene taken just before it (without the body: HL's custom-depth intent), and
/// `avatar.wgsl::sfx_refract` offsets that copy by the surface normal and HL's panned noise.
/// `OPENHL_DISILLUSION_REFRACT=0`: the opaque shell only (the RC look).
pub fn disillusion_refract() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !env_off("OPENHL_DISILLUSION_REFRACT"))
}

/// Disillusionment as the kit graph `VFX_MF_SkinFX_Disillusionment` draws it (2026-10-19, stream C):
/// inside a sphere from the head (`FX_SphereMaskLocation`, `FX_Radius` 230 cm x envelope, `D_Hardness`
/// 0.3, its position jittered by noise) the body's OPACITY becomes saturate(min(Fit(N.V, 0.5, 1.2),
/// custom-depth test) x (noise - `FX_NoiseAmount`) x `FX_NoiseMult`) x head fade: a patchy body whose
/// rim and thin patches show the scene, refracted by `FX_Refraction Amount` (IOR 1.009, x noise).
/// Before, a fixed 85 % of the whole body was replaced by a scene copy bent by a made-up offset.
/// `OPENHL_DISILLUSION_GRAPH=0`: that.
pub fn disillusion_graph() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !env_off("OPENHL_DISILLUSION_GRAPH"))
}

/// The graph's opacity inside the grown sphere (see [`disillusion_graph`]): `n_dot_v` the facing,
/// `noise` the volume noise (0..1), `head_fade` the head sphere's fade term (1 away from the head).
pub fn disillusion_opacity(n_dot_v: f32, noise: f32, head_fade: f32) -> f32 {
    // MF_Fit(x, 0.5, 1.2) with "Clamp Results": (x - 0.5) / 0.7, clamped.
    let fit = ((n_dot_v.clamp(0.0, 1.0) - 0.5) / 0.7).clamp(0.0, 1.0);
    // FX_NoiseAmount 0.342857, FX_NoiseMult 1.809523 (kit defaults; the BP leaves them).
    ((fit.min(1.0) * ((noise - 0.342_857) * 1.809_523)).clamp(0.0, 1.0) * head_fade).clamp(0.0, 1.0)
}

/// How much of the body the refracted scene replaces at full envelope (the rest is the
/// desaturated body under its emissive shell).
pub const DISILLUSION_REFRACT_COVER: f32 = 0.85;

/// `OPENHL_DISILLUSION_REFRACT_K=<x>`: refraction offset multiplier (default 1).
fn disillusion_refract_k() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| env_f32("OPENHL_DISILLUSION_REFRACT_K", 1.0))
}

/// `specular_transmission` given to a Disillusionment copy's base, only so Bevy draws it in the
/// transmissive phase with the scene copy bound (`reads_view_transmission_texture`); the avatar
/// shader zeroes Bevy's own transmission term and refracts the copy itself.
pub const ROUTE_TRANSMISSION: f32 = 1.0e-3;

/// Whether UE samples a cooked HL texture as sRGB: its `SRGB` flag, except where the compression
/// setting stores linear data.
pub fn cooked_srgb(srgb: bool, compression: &str) -> bool {
    srgb && !matches!(
        compression,
        "TC_Normalmap" | "TC_Alpha" | "TC_Masks" | "TC_HDR" | "TC_HDR_Compressed" | "TC_HDR_F32" | "TC_HalfFloat" | "TC_SingleFloat" | "TC_VectorDisplacementmap" | "TC_Displacementmap" | "TC_DistanceFieldFont" | "TC_EncodedReflectionCapture"
    )
}

/// `OPENHL_SKINFX_TEX_SRGB=0`: the pre-2026-10-15 name list instead of the cooked flag. That list
/// read HL's sRGB noises as linear: `VFX_T_SwirlNoise_05_Chroma_D` (Glacius' caustics, two layers
/// multiplied) came out several times brighter than HL's.
fn tex_srgb_cooked() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !env_off("OPENHL_SKINFX_TEX_SRGB"))
}

/// The avatar shader's sub-type for HL's material sub-type name (0 = not drawn).
pub fn subtype_id(subtype: &str) -> u32 {
    match subtype.to_ascii_lowercase().as_str() {
        "forcespell" => SFX_FORCE,
        "crucio" => SFX_CRUCIO,
        "deepfreeze" => SFX_DEEPFREEZE,
        "arrestomomentum" => SFX_ARRESTO,
        "disillusionment" => SFX_DISILLUSION,
        "petrificuswipe" => SFX_PETRIFY,
        "unblockable" => SFX_UNBLOCKABLE,
        _ => 0,
    }
}

/// HL's textures of each sub-type's layer (`fx0..fx3`), the Creator Kit graphs' own.
pub fn textures(id: u32) -> &'static [&'static str] {
    match id {
        SFX_FORCE | SFX_ARRESTO => &["/Game/VFX/Textures/Noises/VFX_T_Noise04_D"],
        SFX_CRUCIO => &["/Game/VFX/Textures/VFX_T_FireballGeo_E", "/Game/VFX/Textures/TEST/T_VolcanicAshall_DSP", "/Game/VFX/Textures/Noises/VFX_T_Noise05_D", "/Game/VFX/Textures/Noises/VFX_T_Noise04_D"],
        SFX_DEEPFREEZE => &["/Game/VFX/Textures/Meshes/VFX_T_Ice_D", "/Game/VFX/Textures/Meshes/VFX_T_Ice_R", "/Game/VFX/Textures/Meshes/VFX_T_Ice_N", "/Game/VFX/Textures/Noises/VFX_T_SwirlNoise_05_Chroma_D"],
        SFX_PETRIFY => &["/Game/VFX/Textures/VFX_T_Petrificus_SkinFX_D_HDR", "/Game/VFX/Textures/VFX_T_Petrificus_SkinFX_N", "/Game/VFX/Textures/VFX_T_Petrificus_SkinFX_R", "/Game/VFX/Textures/VFX_T_Petrificus_SkinFX_BPF_D"],
        SFX_UNBLOCKABLE => &["/Game/VFX/Textures/Noises/VFX_T_Noise_Soft_D"],
        // `VFX_MF_SkinFX_Disillusionment`'s own volumes (decoded as slice atlases, avatar.wgsl
        // `sfx_vol`; spellpass materials 2026-10-28). `OPENHL_SKINFX_VOLUME_ATLAS=0`: slice 0 as 2D noise.
        SFX_DISILLUSION => &["/Game/VFX/Textures/Volume/VFX_T_WorleyNoiseVolume01_VT", "/Game/VFX/Textures/Volume/VFX_T_CausticNoiseVolume01_VT"],
        REVELIO_TEX => &[super::revelio::NOISE_TEX, super::revelio::COLOR_TEX],
        _ => &[],
    }
}

/// Colour textures by name (the `OPENHL_SKINFX_TEX_SRGB=0` path); the rest are data.
fn srgb(path: &str) -> bool {
    path.ends_with("Ice_D") || path.ends_with("_D_HDR") || path.ends_with("FireballGeo_E")
}

/// `ESkinFXEffectPriority` rank.
pub fn priority_rank(p: &str) -> u8 {
    match p {
        "VeryHigh" => 4,
        "High" => 3,
        "Low" => 1,
        "VeryLow" => 0,
        _ => 2,
    }
}

/// The run a body draws: the highest priority, the newest on a tie (`None`: nothing drawable).
pub fn pick(effects: &[SkinFxRun]) -> Option<&SkinFxRun> {
    effects
        .iter()
        .filter(|r| subtype_id(&r.fx.subtype) != 0)
        .max_by(|a, b| priority_rank(&a.fx.priority).cmp(&priority_rank(&b.fx.priority)).then(b.t.total_cmp(&a.t)))
}

/// What the layer needs of the body (world metres unless noted).
#[derive(Clone, Copy, Debug)]
pub struct BodyCtx {
    /// `SkinFX_InitialBoundingSphere`: centre (the body origin, capsule centre) and radius (cm).
    pub center: Vec3,
    pub radius_cm: f32,
    /// Feet height and body height (the wipe / band sub-types' plane runs between them).
    pub bottom: f32,
    pub height: f32,
    /// `ImpactPointAttached` (the hit, riding the body).
    pub impact: Vec3,
    /// The head (Disillusionment's `FX_SphereMaskLocation`, bone `Head`).
    pub head: Vec3,
    /// Game time (s) for the panning textures.
    pub time: f32,
    /// The live emissive adaptation ([`super::render::SpellAdapt`], 1 by day).
    pub adapt: f32,
}

/// A run's scalar parameter `name` now: its curve (`ScalarCurves`, x envelope when the curve
/// says), else the bundle / class scalar (x envelope when `bMultiplyByASREnvelope`), else the kit
/// graph's default `d`.
pub fn scalar(r: &SkinFxRun, name: &str, d: f32) -> f32 {
    let e = r.strength();
    if let Some(c) = r.fx.curves.iter().find(|c| c.name == name && c.channels.len() == 1) {
        let v = c.eval(0, r.t);
        return if c.mul_env { v * e } else { v };
    }
    if let Some((_, v)) = r.fx.scalars.iter().find(|(k, _)| k == name) {
        return if r.fx.env_params.iter().any(|k| k == name) { v * e } else { *v };
    }
    d
}

/// A run's colour parameter `name` (rgb): its colour curve (RGB x envelope when it says), else
/// the bundle / class colour, else `d`.
pub fn color(r: &SkinFxRun, name: &str, d: [f32; 3]) -> Vec3 {
    let e = r.strength();
    if let Some(c) = r.fx.curves.iter().find(|c| c.name == name && c.channels.len() >= 3) {
        let v = Vec3::new(c.eval(0, r.t), c.eval(1, r.t), c.eval(2, r.t));
        return if c.mul_env { v * e } else { v };
    }
    if let Some((_, v)) = r.fx.colors.iter().find(|(k, _)| k == name) {
        let v = Vec3::new(v[0], v[1], v[2]);
        return if r.fx.env_params.iter().any(|k| k == name) { v * e } else { v };
    }
    Vec3::from_array(d)
}

/// [`AvatarParams::skinfx`] for one run (layout in avatar.wgsl's SkinFX block; the defaults are
/// the Creator Kit graphs' parameter defaults).
pub fn pack(r: &SkinFxRun, b: &BodyCtx) -> [Vec4; SKINFX_SLOTS] {
    let id = subtype_id(&r.fx.subtype);
    let e = r.strength();
    let (attack, sustain, release) = r.phases();
    let p = |n: &str, d: f32| scalar(r, n, d);
    let c = |n: &str, d: [f32; 3]| color(r, n, d);
    let mut s = [Vec4::ZERO; SKINFX_SLOTS];
    if id == 0 {
        return s;
    }
    let alpha = match id {
        SFX_CRUCIO | SFX_DEEPFREEZE | SFX_ARRESTO => p("Alpha", 1.0),
        SFX_DISILLUSION | SFX_PETRIFY => e,
        _ => 1.0,
    };
    s[0] = Vec4::new(id as f32, e, r.t, alpha);
    s[1] = b.impact.extend(attack);
    s[2] = b.center.extend(b.radius_cm);
    let adapt = if b.adapt.is_finite() && b.adapt > 0.0 { b.adapt } else { 1.0 };
    s[3] = Vec4::new(release, sustain, b.time, display_gain() * adapt);
    match id {
        SFX_FORCE => {
            s[4] = c("Glow Color", [0.826_388_7, 0.475_745, 0.179_554_75]).extend(p("HueShiftAdd", 0.0));
            s[5] = c("Ring Edge Glow Color", [10.0, 7.492_110_7, 4.6875]).extend(p("HueShiftNoise", 0.045_397));
            s[6] = Vec4::new(p("Ring Distortion Amount", 50.0), p("Ring Width (S)", 38.438_038), p("Duration", 0.517_459), p("MaxRadius", 150.0));
            s[7] = Vec4::new(p("Glow_Base", 3.0), p("Glow_Boost", 10.0), p("NoiseStrength", 1.051_668), p("Exp", 1.0));
        }
        SFX_CRUCIO => {
            s[4] = c("Emiss Color Cool", [500.0, 0.0, 0.0]).extend(p("SkinFXRadius", 100.0));
            s[5] = c("Emiss Color Hot", [5000.0, 130.208_44, 130.208_44]).extend(p("Hardness", 0.7));
            s[6] = Vec4::new(p("Angle Baised Fade Amount", 50.0), p("Exp (E)", 0.538_503), p("Power (E)", 2.952_381), p("Emissive_Mult", 1.0));
            s[7] = Vec4::new(p("Pan Speed (E_A)", 20.0), p("Pan Speed (E_B)", 10.0), p("Pan Speed (A_A)", -30.0), p("Pan Speed (A_B)", 20.0));
        }
        SFX_DEEPFREEZE => {
            s[4] = c("TintMinIce", [0.533, 0.700_978_5, 1.0]).extend(p("Caustics_EmStrength", 5.0) * ice_emissive() * ice_boost_cut());
            s[5] = c("Caustics_EmColor", [0.116_319_66, 0.248_871_56, 1.0]).extend(p("Caustics_EmScale", 1.0));
            s[6] = Vec4::new(p("ImpactRadius", 100.0), p("ImpactHardness", 0.25), p("Impact_MinIciness", 0.25), p("Erosion Alpha (S)", 0.721_428) * alpha);
            let size = p("Ice_TextureSize", 150.0).abs().max(1.0);
            // A negative sharpen asks the shader for the pre-2026-10-19 erosion / caustic mask.
            let sharpen = p("Iciness_Sharpen", 0.331_745).abs().max(1e-4);
            s[7] = Vec4::new(if ice_graph() { sharpen } else { -sharpen }, p("Normal_MinCoverage", 0.793_651), p("Roughness_Exp", 1.2), if ice_keep_legacy() { -size } else { size });
        }
        SFX_ARRESTO => {
            s[4] = c("Glow Color", [0.067_551, 0.035_156, 0.125]).extend(p("HueShift", 0.330_952));
            s[5] = c("Ring Edge Glow Color", [0.777_532_16, 1.304_108_5, 5.0]).extend(p("HueShiftNoise", 0.1));
            s[6] = Vec4::new(p("Ring Distortion Amount", 0.180_952), p("Ring Width (S)", 58.316_69), p("Glow Edge Bias (0-1) (S)", 0.514_286), p("Glow Center Falloff Softness (S)", 1.709_169));
            s[7] = Vec4::new(p("Glow_Base", 3.0), p("Glow_Boost", 10.0), p("Glow Edge Falloff Softness1 (S)", 2.903_617), 0.0);
        }
        SFX_DISILLUSION => {
            s[4] = c("FX_EM_Color", [0.626_89, 0.581, 1.0]).extend(p("FX_EM_Brightness", 20.0));
            // [5].w: `FX_Radius` (BP 230 cm x envelope: the see-through wipe grows from the head),
            // or -1 for the pre-2026-10-19 uniform cover (`OPENHL_DISILLUSION_GRAPH=0`).
            s[5] = b.head.extend(if disillusion_graph() { p("FX_Radius", 21.597_973).max(0.0) } else { -1.0 });
            s[6] = Vec4::new(p("FX_EM_Radius", 20.0), p("FX_EM_Hardness", 0.504_762), p("FX_Desaturation", 0.5), p("FX_EM_BrightnessFade", 0.0));
            // [7].zw: the refraction's cover x envelope (0 = off) and offset multiplier.
            // The graph port's own opacity sets the cover per pixel (the value is the envelope, for
            // `FX_HeadFade`); the old path covers a fixed fraction.
            let cover = if disillusion_graph() { e.max(1e-3) } else { DISILLUSION_REFRACT_COVER * e };
            let refract = if disillusion_refract() { cover } else { 0.0 };
            s[7] = Vec4::new(p("D_Emissive Amount", 0.3), p("D_Emissive Power", 2.0), refract, disillusion_refract_k());
        }
        SFX_PETRIFY => {
            s[4] = Vec4::new(p("Petrificus_Position", 0.5), p("BandWidth", 1.0), p("BlendAmount", 1.0) * e, p("NoiseStrenght", 1.5));
            s[5] = c("Unblockable_Color", [0.211_731_2, 1.479_138_7, 5.0]).extend(p("Petrificus_Emissive", 600.0));
            s[6] = Vec4::new(p("BandFalloff", 1.5), p("Petrificus_BandSharpness", 0.5), p("Petrificus_Opacity", 2.0), c("Base Color Mod", [0.072_917; 3]).x);
            s[7] = Vec4::new(b.bottom, b.height, 0.0, 0.0);
        }
        SFX_UNBLOCKABLE => {
            s[4] = c("Unblockable_Color", [1.0, 0.05, 0.0]).extend(p("Unblockable_Emissive", 100.0));
            s[5] = Vec4::new(p("Unblockable_Position", 0.5), p("Unblockable_Opacity", 1.0), p("Unblockable_FresnelEmissive", 8.0), p("Unblockable_FresnelBase", 0.05));
            s[6] = Vec4::new(p("Unblockable_BandSharpness", 3.0), p("BandWidth", 0.1), p("BandFalloff", 1.5), p("Unblockable_FresnelScrollSpeed", 0.2));
            s[7] = Vec4::new(b.bottom, b.height, 0.0, 0.0);
        }
        _ => {}
    }
    s
}

// --- Drawing ------------------------------------------------------------------------------------

/// A body mesh's SkinFX copy of its material, and what to put back.
#[derive(Component)]
pub struct SkinFxMat {
    pub original: Original,
    pub copy: Handle<AvatarMaterial>,
    /// The frame it was last written (not this frame: the effect ended, restore).
    pub frame: u32,
}

#[derive(Clone)]
pub enum Original {
    Avatar(Handle<AvatarMaterial>),
    Standard(Handle<StandardMaterial>),
}

/// HL's BC6H SkinFX textures (`TC_HDR_Compressed`: Petrificus' `VFX_T_Petrificus_SkinFX_D_HDR`)
/// decode through the exporter's float BC6H decoder and upload as `Rgba16Float`, keeping their
/// range. Before 2026-10-28 the 8-bit decoder refused them and the layer sampled white (RC52:
/// "skinfx: could not decode HL texture"). `OPENHL_SKINFX_HDR=0`: as before.
fn hdr_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !env_off("OPENHL_SKINFX_HDR"))
}

/// Linear RGB texels as `Rgba16Float` bytes (alpha 1).
fn hdr_texels(px: &[[f32; 3]]) -> Vec<u8> {
    px.iter().flat_map(|c| [c[0], c[1], c[2], 1.0]).flat_map(|v| half::f16::from_f32(v.max(0.0)).to_le_bytes()).collect()
}

/// HL textures of the layer, decoded off the main thread on first use.
#[derive(Resource, Default)]
pub struct SkinFxTextures {
    ready: HashMap<String, Handle<Image>>,
    asked: HashSet<String>,
    done: Arc<Mutex<Vec<(String, Option<(u32, u32, Vec<u8>, bool)>)>>>,
    warned: HashSet<String>,
}

impl SkinFxTextures {
    /// The handles for sub-type `id` (`None` where not decoded yet: Bevy's white fallback).
    pub(crate) fn get(&mut self, id: u32) -> [Option<Handle<Image>>; 4] {
        let mut out: [Option<Handle<Image>>; 4] = Default::default();
        for (k, path) in textures(id).iter().enumerate().take(4) {
            if let Some(h) = self.ready.get(*path) {
                out[k] = Some(h.clone());
            } else if self.asked.insert((*path).to_owned()) {
                let done = self.done.clone();
                let path = (*path).to_owned();
                let _ = std::thread::Builder::new().name("skinfx texture".into()).spawn(move || {
                    let img = (|| {
                        let p = crate::world::direct::shared_provider().ok()?;
                        let x = hlassets::decode::texture::decode(&p, &path).ok()?;
                        let srgb = if tex_srgb_cooked() { cooked_srgb(x.srgb, &x.compression_settings) } else { srgb(&path) };
                        match hlassets::export::texture::decode_rgba(&x) {
                            Ok(img) => Some((img.w, img.h, img.d, srgb)),
                            // HL's HDR layers (`TC_HDR_Compressed`, BC6H: Petrificus' wipe) as half floats.
                            Err(_) if x.pixel_format == "PF_BC6H" && hdr_enabled() => {
                                let (w, h, px) = hlassets::export::texture::decode_hdr(&x).ok()?;
                                Some((w, h, hdr_texels(&px), false))
                            }
                            Err(_) => None,
                        }
                    })();
                    if let Ok(mut d) = done.lock() {
                        d.push((path, img));
                    }
                });
            }
        }
        out
    }

    pub(crate) fn collect(&mut self, images: &mut Assets<Image>) {
        let done: Vec<_> = self.done.lock().map(|mut d| std::mem::take(&mut *d)).unwrap_or_default();
        for (path, img) in done {
            match img {
                Some((w, h, d, srgb)) if d.len() == (w * h * 4) as usize || d.len() == (w * h * 8) as usize => {
                    use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
                    let fmt = if d.len() == (w * h * 8) as usize {
                        TextureFormat::Rgba16Float
                    } else if srgb {
                        TextureFormat::Rgba8UnormSrgb
                    } else {
                        TextureFormat::Rgba8Unorm
                    };
                    let mut image = Image::new(Extent3d { width: w, height: h, depth_or_array_layers: 1 }, TextureDimension::D2, d, fmt, bevy::asset::RenderAssetUsages::RENDER_WORLD);
                    image.sampler = bevy::image::ImageSampler::linear();
                    self.ready.insert(path, images.add(image));
                }
                _ => {
                    if self.warned.insert(path.clone()) {
                        warn!("skinfx: could not decode HL texture {path}; that layer samples white");
                    }
                    // Don't ask again: the white fallback stays.
                }
            }
        }
    }
}

/// `OPENHL_SKINFX_POOL=0`: the RC38 path (a new material copy per mesh per hit, freed when the
/// effect ends).
pub fn pool_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_SKINFX_POOL").is_ok_and(|v| v.trim() == "0"))
}

/// Copies kept per original material, and in all.
pub const POOL_PER_ORIGINAL: usize = 4;
pub const POOL_MAX: usize = 512;

/// RC38 combat frame time (perf38): each hit added an [`AvatarMaterial`] copy per body mesh and
/// freed it when the effect ended: two bindless slab allocations and re-specialisations per mesh
/// per hit. Ended copies are kept here, by the original they copied, and the next effect on a
/// mesh with that original takes one back (refreshed from the original) instead of adding one.
#[derive(Resource, Default)]
pub struct SkinFxPool {
    avatar: HashMap<AssetId<AvatarMaterial>, Vec<Handle<AvatarMaterial>>>,
    standard: HashMap<AssetId<StandardMaterial>, Vec<Handle<AvatarMaterial>>>,
    len: usize,
}

impl SkinFxPool {
    pub fn len(&self) -> usize {
        self.len
    }

    /// A copy of `original` (refreshed to its current content), pooled or new.
    pub fn copy_avatar(&mut self, mats: &mut Assets<AvatarMaterial>, original: &Handle<AvatarMaterial>) -> Option<Handle<AvatarMaterial>> {
        let src = mats.get(original)?.clone();
        if pool_enabled()
            && let Some(h) = self.avatar.get_mut(&original.id()).and_then(Vec::pop)
        {
            self.len -= 1;
            if let Some(mut m) = mats.get_mut(&h) {
                *m = src;
                return Some(h);
            }
        }
        Some(mats.add(src))
    }

    /// An avatar material in mode 0 over `base` (the StandardMaterial `original`), pooled or new.
    pub fn copy_standard(&mut self, mats: &mut Assets<AvatarMaterial>, original: &Handle<StandardMaterial>, base: StandardMaterial, ext: AvatarExt) -> Handle<AvatarMaterial> {
        let fresh = AvatarMaterial { base, extension: ext };
        if pool_enabled()
            && let Some(h) = self.standard.get_mut(&original.id()).and_then(Vec::pop)
        {
            self.len -= 1;
            if let Some(mut m) = mats.get_mut(&h) {
                *m = fresh;
                return h;
            }
        }
        mats.add(fresh)
    }

    /// Keeps an ended copy for the next effect on its original (dropped past the caps).
    fn give_back(&mut self, s: &SkinFxMat) {
        if !pool_enabled() || self.len >= POOL_MAX {
            return;
        }
        let v = match &s.original {
            Original::Avatar(h) => self.avatar.entry(h.id()).or_default(),
            Original::Standard(h) => self.standard.entry(h.id()).or_default(),
        };
        if v.len() < POOL_PER_ORIGINAL && !v.contains(&s.copy) {
            v.push(s.copy.clone());
            self.len += 1;
        }
    }
}

/// `OPENHL_SKINFX_SWAP_DELAY=0`: swap a body to its SkinFX copy on the effect's first frame and write
/// the layer's textures into it as they decode (before 2026-10-28). That made Bevy re-prepare the
/// bound material twice (a new asset, then new `Image`s with no `GpuImage` yet); the opaque pass
/// skips the body while its depth prepass entry still writes depth, so the body drew as a black
/// silhouette for 1-2 frames (Levioso / Accio impacts at ~0.92 s, spellpass renderer 7.2). On: the
/// copy is built and filled unbound, and bound only once its textures have been resident for
/// [`TEX_SETTLE_FRAMES`] and its textures have been unchanged for [`COPY_LEAD_FRAMES`].
pub fn swap_delay_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !env_off("OPENHL_SKINFX_SWAP_DELAY"))
}

/// Frames a decoded layer texture must have existed before a copy uses it (main-world add, then the
/// render-world upload, then the bind-group retry).
pub const TEX_SETTLE_FRAMES: u32 = 3;
/// Frames a filled copy waits unbound before it replaces the body's material.
pub const COPY_LEAD_FRAMES: u32 = 2;

/// A body mesh's SkinFX copy built but not yet bound (`OPENHL_SKINFX_SWAP_DELAY`).
pub struct PendingSwap {
    original: Original,
    copy: Handle<AvatarMaterial>,
    /// The frame the copy was made or its textures last changed.
    since: u32,
    /// The frame the effect last asked for it (not this frame: the effect ended unbound).
    seen: u32,
}

/// Whether every texture in `t` has been resident for [`TEX_SETTLE_FRAMES`] by frame `now`
/// (`first`: the frame each was first handed out; stamped here).
pub fn textures_settled(first: &mut HashMap<AssetId<Image>, u32>, t: &[Option<Handle<Image>>; 4], now: u32) -> bool {
    let mut ok = true;
    for h in t.iter().flatten() {
        let at = *first.entry(h.id()).or_insert(now);
        if now.wrapping_sub(at) < TEX_SETTLE_FRAMES {
            ok = false;
        }
    }
    ok
}

pub(super) fn build(app: &mut App) {
    app.init_resource::<SkinFxTextures>()
        .init_resource::<SkinFxPool>().add_systems(Update, (draw.after(super::present::skin_fx_tick), prewarm_refraction));
}

/// `OPENHL_SKINFX_PREWARM=0`: no pre-warm of the Disillusionment pipelines (they compile on the
/// first cast, and the body is not drawn until they are ready).
fn prewarm_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !env_off("OPENHL_SKINFX_PREWARM"))
}

/// Frames a pre-warm twin lives (Bevy specialises its pipelines when it is first queued; the
/// compile then finishes on its own).
pub const WARM_TWIN_FRAMES: u32 = 20;
/// Twins spawned per frame at most.
const WARM_TWINS_PER_FRAME: usize = 8;

/// A short-lived twin of one of the local player's body meshes carrying its material routed into
/// the transmissive phase (Disillusionment's pipeline key), SkinFX layer off.
#[derive(Component)]
pub struct SkinFxWarmTwin(pub u32);

/// The Disillusionment copies are new pipeline variants of every body material (transmissive phase,
/// `STANDARD_MATERIAL_SPECULAR_TRANSMISSION`): on a cold driver cache ~19 of them at 4.5-6 s each
/// behind a compile cap of 2, so a first cast drew no body at all for its whole 12 s (RC39 by day;
/// sfxfix runs3 P0: "slow compile 6077 ms"). This queues them as soon as the local player's body
/// has its materials: one twin per body material (same mesh and joints, so the same pipeline key,
/// shadow passes included) for [`WARM_TWIN_FRAMES`] frames. The twin draws the body exactly (its
/// SkinFX layer is off), at the body's own depth, so it shows nothing new.
///
/// One twin per (mesh, material) pair, not per material (RC41 render-153: a material shared by
/// meshes of different vertex layouts, e.g. the morphing head and the arms, is a different
/// pipeline per layout; the 6 un-warmed ones compiled cold on the cast, 3.0-3.8 s each behind a
/// cap of 2, and the body was not drawn at all for ~11 s). Other players' bodies are warmed too:
/// an observer draws the same refraction on a disillusioned player. A body is only warmed once
/// its appearance build has settled (`AvatarVisual::ready`, nothing pending): a remote player's
/// twins taken from the half-built look missed two of its final pipelines (sitdis run: 2 x 3.2 s
/// cold `alpha_blend` compiles on the observer at the cast), and the key carries the alpha mode
/// so a material changed in place is warmed again.
fn prewarm_refraction(
    mut commands: Commands,
    local: Query<Entity, With<crate::camera::LocalPlayer>>,
    remote_bodies: Query<(Entity, &crate::net::avatar::RemoteAvatar)>,
    players: Query<(), (With<shared::social::Social>, Without<crate::camera::LocalPlayer>)>,
    visuals: Query<&crate::appearance::AvatarVisual>,
    children: Query<&Children>,
    meshes: Query<(&Mesh3d, &SkinnedMesh, &MeshMaterial3d<AvatarMaterial>, Option<&ChildOf>, Option<&Transform>), (Without<SkinFxMat>, Without<SkinFxWarmTwin>)>,
    mut twins: Query<(Entity, &mut SkinFxWarmTwin)>,
    mats: Option<ResMut<Assets<AvatarMaterial>>>,
    mut warmed: Local<HashSet<(AssetId<Mesh>, AssetId<AvatarMaterial>, u8)>>,
) {
    // OpenHL: the level inspector (`OPENHL_LEVEL_SPELLVFX=1`) has no avatar materials at all.
    let Some(mut mats) = mats else { return };
    for (e, mut t) in &mut twins {
        t.0 = t.0.saturating_sub(1);
        if t.0 == 0 {
            commands.entity(e).try_despawn();
        }
    }
    if !prewarm_enabled() || !disillusion_refract() || !skin_fx_enabled() {
        return;
    }
    let settled = |b: Entity| std::iter::once(b).chain(children.iter_descendants(b)).filter_map(|d| visuals.get(d).ok()).all(|v| v.ready && !v.loading && v.pending == 0);
    let bodies = local.iter().chain(remote_bodies.iter().filter(|(_, a)| players.contains(a.data)).map(|(e, _)| e)).filter(|b| settled(*b));
    let mut spawned = 0;
    for d in bodies.flat_map(|b| children.iter_descendants(b)) {
        if spawned >= WARM_TWINS_PER_FRAME {
            break;
        }
        let Ok((mesh, skin, mm, parent, tf)) = meshes.get(d) else { continue };
        let Some(src) = mats.get(&mm.0) else { continue };
        let key = (mesh.0.id(), mm.0.id(), alpha_code(src.base.alpha_mode));
        if warmed.contains(&key) {
            continue;
        }
        let mut copy = src.clone();
        copy.extension.p.skinfx = [Vec4::ZERO; SKINFX_SLOTS];
        set_transmission(&mut copy.base, Some(ROUTE_TRANSMISSION));
        warmed.insert(key);
        let copy = mats.add(copy);
        let mut ec = commands.spawn((Name::new("skinfx refraction warm-up"), Mesh3d(mesh.0.clone()), skin.clone(), MeshMaterial3d(copy), tf.copied().unwrap_or_default(), Visibility::Visible, bevy::camera::visibility::NoFrustumCulling, SkinFxWarmTwin(WARM_TWIN_FRAMES)));
        if let Some(p) = parent {
            ec.insert(ChildOf(p.parent()));
        }
        spawned += 1;
    }
    if spawned > 0 {
        info!("skinfx: pre-warming Disillusionment pipelines: {spawned} body material twins ({} warmed so far)", warmed.len());
    }
}

/// A pipeline-relevant code for an alpha mode (the pre-warm key).
fn alpha_code(a: AlphaMode) -> u8 {
    match a {
        AlphaMode::Opaque => 0,
        AlphaMode::Mask(_) => 1,
        AlphaMode::Blend => 2,
        AlphaMode::Premultiplied => 3,
        AlphaMode::AlphaToCoverage => 4,
        AlphaMode::Add => 5,
        AlphaMode::Multiply => 6,
    }
}

/// The body's head bone (`Head`), else ~0.7 m above the origin.
fn head_of(body: Entity, origin: Vec3, children: &Query<&Children>, names: &Query<&Name>, xf: &Query<&GlobalTransform>) -> Vec3 {
    children.iter_descendants(body).find(|d| names.get(*d).is_ok_and(|n| n.as_str().eq_ignore_ascii_case("head"))).and_then(|d| xf.get(d).ok()).map_or(origin + Vec3::Y * 0.7, |t| t.translation())
}

fn draw(
    mut commands: Commands,
    (time, adapt): (Res<Time>, Option<Res<super::render::SpellAdapt>>),
    (mut frame, mut diag_at, mut tex_first, mut pending): (Local<u32>, Local<f32>, Local<HashMap<AssetId<Image>, u32>>, Local<HashMap<Entity, PendingSwap>>),
    mut warned: Local<HashSet<String>>,
    mut shown: Local<HashMap<Entity, String>>,
    mut tex: ResMut<SkinFxTextures>,
    mut images: ResMut<Assets<Image>>,
    bodies: Query<(Entity, &SkinFxActive, &GlobalTransform)>,
    children: Query<&Children>,
    names: Query<&Name>,
    xf: Query<&GlobalTransform>,
    mut avatar_meshes: Query<(Entity, &mut MeshMaterial3d<AvatarMaterial>, Option<&mut SkinFxMat>), With<SkinnedMesh>>,
    std_meshes: Query<&MeshMaterial3d<StandardMaterial>, (With<SkinnedMesh>, Without<MeshMaterial3d<AvatarMaterial>>)>,
    avatar_mats: Option<ResMut<Assets<AvatarMaterial>>>,
    std_mats: Res<Assets<StandardMaterial>>,
    mut pool: ResMut<SkinFxPool>,
) {
    // The level inspector (`OPENHL_LEVEL_SPELLVFX=1`) has no avatar materials (and no bodies).
    let Some(mut avatar_mats) = avatar_mats else { return };
    *frame = frame.wrapping_add(1);
    let now = *frame;
    if !skin_fx_enabled() {
        return;
    }
    tex.collect(&mut images);
    let t_now = time.elapsed_secs_wrapped();
    let adapt = if gain_adapt_enabled() { adapt.map_or(1.0, |a| a.0) } else { 1.0 };
    let delay = swap_delay_enabled();
    for (body, active, gt) in &bodies {
        let Some(run) = pick(&active.effects) else {
            for r in &active.effects {
                if warned.insert(r.fx.subtype.clone()) {
                    info!("skinfx: {} (sub-type {}) has no layer here; not drawn", r.fx.class, r.fx.subtype);
                }
            }
            continue;
        };
        let origin = gt.translation();
        let id = subtype_id(&run.fx.subtype);
        let ctx = BodyCtx {
            center: origin,
            radius_cm: 0.5 * Vec3::from_array(super::lifetime::BODY_EXTENT_CM).length(),
            bottom: origin.y - shared::movement::FLOAT_HEIGHT,
            height: super::lifetime::BODY_EXTENT_CM[2] * 0.01,
            impact: run.impact.unwrap_or(origin),
            head: if id == SFX_DISILLUSION { head_of(body, origin, &children, &names, &xf) } else { origin },
            time: t_now,
            adapt,
        };
        let mut fx_tex = tex.get(id);
        // A texture only once it has been resident a few frames (a copy bound with a just-added
        // image is skipped by the opaque pass while it prepares: the black body).
        if delay && !textures_settled(&mut tex_first, &fx_tex, now) {
            fx_tex = Default::default();
        }
        // Not before the layer's HL textures are decoded: Bevy's fallback read as ice / noise
        // drew white blotches and a black body (skinfx run 2, frozen Inferius).
        let packed = if textures_ready(id, &fx_tex) { pack(run, &ctx) } else { [Vec4::ZERO; SKINFX_SLOTS] };
        let transmit = transmission_for(&packed);
        let mut meshes = 0usize;
        for d in children.iter_descendants(body) {
            // Avatar materials: a copy per mesh (re-taken when something else swapped it).
            if let Ok((_, mut mm, state)) = avatar_meshes.get_mut(d) {
                match state {
                    Some(mut st) => {
                        if st.copy.id() != mm.0.id() {
                            // Swapped out by something else (NPC LOD): that is the new original.
                            let Some(copy) = pool.copy_avatar(&mut avatar_mats, &mm.0) else { continue };
                            st.original = Original::Avatar(mm.0.clone());
                            st.copy = copy;
                            mm.0 = st.copy.clone();
                        }
                        st.frame = now;
                    }
                    None if delay => {
                        // Build and fill the copy unbound; bind it once it has settled.
                        if pending.get(&d).is_some_and(|p| !matches!(&p.original, Original::Avatar(h) if h.id() == mm.0.id()))
                            && let Some(p) = pending.remove(&d)
                        {
                            pool.give_back(&SkinFxMat { original: p.original, copy: p.copy, frame: now });
                        }
                        if !pending.contains_key(&d) {
                            let Some(copy) = pool.copy_avatar(&mut avatar_mats, &mm.0) else { continue };
                            pending.insert(d, PendingSwap { original: Original::Avatar(mm.0.clone()), copy, since: now, seen: now });
                        }
                        let Some(p) = pending.get_mut(&d) else { continue };
                        p.seen = now;
                        if let Some(mut m) = avatar_mats.get_mut(&p.copy) {
                            m.extension.p.skinfx = packed;
                            if set_tex(&mut m.extension, &fx_tex) {
                                p.since = now;
                            }
                            set_transmission(&mut m.base, transmit);
                        }
                        if textures_ready(id, &fx_tex)
                            && now.wrapping_sub(p.since) >= COPY_LEAD_FRAMES
                            && let Some(p) = pending.remove(&d)
                        {
                            mm.0 = p.copy.clone();
                            commands.entity(d).try_insert(SkinFxMat { original: p.original, copy: p.copy, frame: now });
                        }
                        meshes += 1;
                        continue;
                    }
                    None => {
                        let Some(copy) = pool.copy_avatar(&mut avatar_mats, &mm.0) else { continue };
                        let original = Original::Avatar(std::mem::replace(&mut mm.0, copy.clone()));
                        commands.entity(d).try_insert(SkinFxMat { original, copy, frame: now });
                    }
                }
                if let Some(mut m) = avatar_mats.get_mut(&mm.0) {
                    m.extension.p.skinfx = packed;
                    set_tex(&mut m.extension, &fx_tex);
                    set_transmission(&mut m.base, transmit);
                }
                meshes += 1;
                continue;
            }
            // Plain StandardMaterial bodies: an avatar material in mode 0 over the same base.
            if let Ok(sm) = std_meshes.get(d)
                && let Some(base) = std_mats.get(&sm.0).cloned()
            {
                let mut ext = AvatarExt { p: AvatarParams { skinfx: packed, ..default() }, ..default() };
                set_tex(&mut ext, &fx_tex);
                let mut base = base;
                set_transmission(&mut base, transmit);
                if delay {
                    if pending.get(&d).is_some_and(|p| !matches!(&p.original, Original::Standard(h) if h.id() == sm.0.id()))
                        && let Some(p) = pending.remove(&d)
                    {
                        pool.give_back(&SkinFxMat { original: p.original, copy: p.copy, frame: now });
                    }
                    let p = pending.entry(d).or_insert_with(|| {
                        let copy = pool.copy_standard(&mut avatar_mats, &sm.0, base.clone(), ext.clone());
                        PendingSwap { original: Original::Standard(sm.0.clone()), copy, since: now, seen: now }
                    });
                    p.seen = now;
                    if let Some(mut m) = avatar_mats.get_mut(&p.copy) {
                        m.base = base;
                        m.extension.p.skinfx = packed;
                        if set_tex(&mut m.extension, &fx_tex) {
                            p.since = now;
                        }
                    }
                    if textures_ready(id, &fx_tex)
                        && now.wrapping_sub(p.since) >= COPY_LEAD_FRAMES
                        && let Some(p) = pending.remove(&d)
                    {
                        commands.entity(d).try_remove::<MeshMaterial3d<StandardMaterial>>().try_insert((MeshMaterial3d(p.copy.clone()), SkinFxMat { original: p.original, copy: p.copy, frame: now }));
                    }
                    meshes += 1;
                    continue;
                }
                let copy = pool.copy_standard(&mut avatar_mats, &sm.0, base, ext);
                commands.entity(d).try_remove::<MeshMaterial3d<StandardMaterial>>().try_insert((MeshMaterial3d(copy.clone()), SkinFxMat { original: Original::Standard(sm.0.clone()), copy, frame: now }));
                meshes += 1;
            }
        }
        if shown.get(&body) != Some(&run.fx.class) {
            info!(
                "skinfx: {} ({}) on {body}: {meshes} meshes, envelope {:.2}, textures {}/{}",
                run.fx.class.rsplit('/').next().unwrap_or(""),
                run.fx.subtype,
                packed[0].y,
                fx_tex.iter().filter(|t| t.is_some()).count(),
                textures(id).len()
            );
            shown.insert(body, run.fx.class.clone());
        }
    }
    shown.retain(|b, _| bodies.contains(*b));
    // Diagnostics (every 2 s while a Glacius / Disillusionment layer is on a body): the packed gain
    // and strengths and the layer textures' formats, so a capture's look can be traced to numbers.
    if t_now - *diag_at > 2.0 || t_now < *diag_at {
        *diag_at = t_now;
        for (body, active, _) in &bodies {
            let Some(run) = pick(&active.effects) else { continue };
            let id = subtype_id(&run.fx.subtype);
            if id != SFX_DEEPFREEZE && id != SFX_DISILLUSION {
                continue;
            }
            let ctx = BodyCtx { center: Vec3::ZERO, radius_cm: 0.0, bottom: 0.0, height: 0.0, impact: Vec3::ZERO, head: Vec3::ZERO, time: t_now, adapt };
            let s = pack(run, &ctx);
            let fmts: Vec<String> = textures(id).iter().map(|p| tex.ready.get(*p).and_then(|h| images.get(h)).map_or("-".into(), |i| format!("{:?}", i.texture_descriptor.format))).collect();
            info!("skinfx diag: {} on {body}: env {:.2} gain {:.6} (adapt {:.6}) s4 {:?} s5 {:?} s7 {:?} tex {fmts:?}", run.fx.subtype, s[0].y, s[3].w, adapt, s[4], s[5], s[7]);
        }
    }
    // Copies whose effect ended (or whose body went) before they were bound go back to the pool.
    pending.retain(|_, p| {
        if p.seen == now {
            return true;
        }
        pool.give_back(&SkinFxMat { original: p.original.clone(), copy: p.copy.clone(), frame: now });
        false
    });
    // Effects that ended (or bodies that went): the meshes get their own materials back.
    for (e, _, state) in &avatar_meshes {
        if let Some(st) = state
            && st.frame != now
        {
            restore(&mut commands, e, &st);
            pool.give_back(&st);
        }
    }
}

/// The `specular_transmission` a SkinFX copy's base needs for `packed`: only Disillusionment's
/// refraction routes the body through the transmissive phase.
pub fn transmission_for(packed: &[Vec4; SKINFX_SLOTS]) -> Option<f32> {
    (packed[0].x as u32 == SFX_DISILLUSION && packed[7].z > 0.0).then_some(ROUTE_TRANSMISSION)
}

/// Routes a copy's base into, or back out of, Bevy's transmissive phase (only ever touching the
/// routing value; a copy is refreshed from its original when it is taken again).
fn set_transmission(base: &mut StandardMaterial, want: Option<f32>) {
    match want {
        Some(v) if base.specular_transmission < v => base.specular_transmission = v,
        None if base.specular_transmission == ROUTE_TRANSMISSION => base.specular_transmission = 0.0,
        _ => {}
    }
}

/// Whether every HL texture sub-type `id` samples is resident.
pub fn textures_ready(id: u32, t: &[Option<Handle<Image>>; 4]) -> bool {
    t.iter().take(textures(id).len()).all(Option::is_some)
}

/// Writes the layer's textures into `ext`; true when any changed.
fn set_tex(ext: &mut AvatarExt, t: &[Option<Handle<Image>>; 4]) -> bool {
    let mut changed = false;
    for (slot, want) in [&mut ext.fx0, &mut ext.fx1, &mut ext.fx2, &mut ext.fx3].into_iter().zip(t) {
        if slot != want {
            *slot = want.clone();
            changed = true;
        }
    }
    changed
}

fn restore(commands: &mut Commands, e: Entity, s: &SkinFxMat) {
    let mut ec = commands.entity(e);
    match &s.original {
        Original::Avatar(h) => {
            ec.try_insert(MeshMaterial3d(h.clone()));
        }
        Original::Standard(h) => {
            ec.try_remove::<MeshMaterial3d<AvatarMaterial>>().try_insert(MeshMaterial3d(h.clone()));
        }
    }
    ec.try_remove::<SkinFxMat>();
}

#[cfg(test)]
mod tests {
    use super::*;
    use hlassets::niagara::spells::{SkinFxCurve, SkinFxRef};

    fn run(fx: SkinFxRef, t: f32) -> SkinFxRun {
        SkinFxRun { fx, t, ended_at: None, run: None, impact: Some(Vec3::new(1.0, 1.5, 2.0)) }
    }

    fn ctx() -> BodyCtx {
        BodyCtx { center: Vec3::new(1.0, 1.0, 2.0), radius_cm: 103.0, bottom: 0.1, height: 1.8, impact: Vec3::new(1.0, 1.5, 2.0), head: Vec3::new(1.0, 1.7, 2.0), time: 3.0, adapt: 1.0 }
    }

    /// HL's sub-type names map to the shader's layers; unknown ones are not drawn.
    #[test]
    fn subtypes_and_textures() {
        assert_eq!(subtype_id("ForceSpell"), SFX_FORCE);
        assert_eq!(subtype_id("Crucio"), SFX_CRUCIO);
        assert_eq!(subtype_id("Deepfreeze"), SFX_DEEPFREEZE);
        assert_eq!(subtype_id("Arrestomomentum"), SFX_ARRESTO);
        assert_eq!(subtype_id("Disillusionment"), SFX_DISILLUSION);
        assert_eq!(subtype_id("PetrificusWipe"), SFX_PETRIFY);
        assert_eq!(subtype_id("Unblockable"), SFX_UNBLOCKABLE);
        assert_eq!(subtype_id("Bloat"), 0);
        for id in 1..=7 {
            assert!(textures(id).len() <= 4);
            assert!(textures(id).iter().all(|p| p.starts_with("/Game/VFX/Textures/")));
        }
    }

    /// A layer waits for its textures (a sub-type without textures is always ready).
    #[test]
    fn waits_for_textures() {
        let none: [Option<Handle<Image>>; 4] = Default::default();
        assert!(!textures_ready(SFX_DEEPFREEZE, &none));
        assert!(!textures_ready(SFX_DISILLUSION, &none));
        assert!(textures_ready(99, &none));
        let one: [Option<Handle<Image>>; 4] = [Some(Handle::default()), None, None, None];
        assert!(textures_ready(SFX_FORCE, &one));
        assert!(!textures_ready(SFX_CRUCIO, &one));
    }

    /// Highest priority wins, the newest on a tie; undrawable sub-types are skipped.
    #[test]
    fn picks_by_priority() {
        let mk = |sub: &str, pri: &str, t: f32| run(SkinFxRef { subtype: sub.into(), priority: pri.into(), ..Default::default() }, t);
        let effects = vec![mk("ForceSpell", "High", 0.1), mk("Crucio", "High", 3.0), mk("Bloat", "VeryHigh", 0.0), mk("Deepfreeze", "", 0.0)];
        assert_eq!(pick(&effects).map(|r| r.fx.subtype.as_str()), Some("ForceSpell"));
        assert!(pick(&[mk("Bloat", "", 0.0)]).is_none());
    }

    /// Parameters resolve curve > bundle / class scalar > kit default, with the envelope where HL
    /// applies it; `BP_SkinFX_Imperio` packs the Crucio layer with its own colours and radius.
    #[test]
    fn packs_hl_parameters() {
        let imp = SkinFxRef {
            class: "/Game/VFX/SkinFX/BP_SkinFX_Imperio".into(),
            subtype: "Crucio".into(),
            priority: "High".into(),
            attack: 2.0,
            sustain: 1.0,
            release: 5.0,
            sustain_hold: true,
            scalars: vec![("Pan Speed (A_A)".into(), -5.0), ("Angle Baised Fade Amount".into(), 10.0)],
            curves: vec![
                SkinFxCurve { name: "SkinFXRadius".into(), channels: vec![vec![(0.0795, 0.0), (2.0, 250.0)]], default: 1.0, scale: 1.0, looped: false, mul_env: false },
                SkinFxCurve { name: "Emiss Color Hot".into(), channels: vec![vec![(0.0, 10.0)], vec![(0.0, 9.6)], vec![(0.0, 1.1)], vec![]], default: 1.0, scale: 1.0, looped: true, mul_env: true },
            ],
            ..Default::default()
        };
        let r = run(imp, 1.0);
        let s = pack(&r, &ctx());
        assert_eq!(s[0].x, SFX_CRUCIO as f32);
        let e = r.strength();
        assert!((s[0].y - e).abs() < 1e-6 && e > 0.0 && e < 1.0);
        // Hot colour from the curve, x the envelope.
        assert!((s[5].x - 10.0 * e).abs() < 1e-4);
        // Radius from the curve (half way at ~1 s), hardness the kit default.
        assert!(s[4].w > 100.0 && s[4].w < 150.0, "{}", s[4].w);
        assert_eq!(s[5].w, 0.7);
        // Cool colour: no override -> the kit default.
        assert_eq!(s[4].x, 500.0);
        assert_eq!((s[6].x, s[7].z), (10.0, -5.0));
        assert_eq!(s[1].truncate(), ctx().impact);
        // Nothing drawable packs nothing.
        assert_eq!(pack(&run(SkinFxRef { subtype: "Bloat".into(), ..Default::default() }, 0.5), &ctx())[0], Vec4::ZERO);
    }

    /// ForceSpell (`BP_SkinFX_ForceSpell` on a Levioso hit): the bundle's colours, the kit's ring
    /// defaults, the release phase as HL's `SkinFX_EnvelopeReleasePhase`.
    #[test]
    fn packs_force_spell() {
        let f = SkinFxRef {
            subtype: "ForceSpell".into(),
            attack: 0.180_951,
            sustain: 0.0,
            release: 0.688_888,
            colors: vec![("Glow Color".into(), [0.264_831, 0.177_554, 0.463_542, 1.0])],
            scalars: vec![("Ring Distortion Amount".into(), 50.0)],
            ..Default::default()
        };
        let s = pack(&run(f.clone(), 0.5), &ctx());
        assert_eq!(s[4].truncate(), Vec3::new(0.264_831, 0.177_554, 0.463_542));
        assert_eq!(s[6], Vec4::new(50.0, 38.438_038, 0.517_459, 150.0));
        assert!(s[3].x > 0.4 && s[3].x < 0.5, "release phase {}", s[3].x);
        assert_eq!(s[3].w, display_gain());
    }

    /// The emissive gain follows the live adaptation (night: the eye opens, the gain drops), and
    /// Disillusionment packs its refraction (cover x envelope) and routes its copies through the
    /// transmissive phase; nothing else does.
    #[test]
    fn adapts_gain_and_routes_refraction() {
        let mk = |sub: &str| run(SkinFxRef { subtype: sub.into(), attack: 0.5, sustain: 2.0, release: 1.0, ..Default::default() }, 1.0);
        let night = BodyCtx { adapt: 1.0 / 64.0, ..ctx() };
        let df = mk("Deepfreeze");
        let day_gain = pack(&df, &ctx())[3].w;
        let night_gain = pack(&df, &night)[3].w;
        assert_eq!(day_gain, display_gain());
        assert!((night_gain - display_gain() / 64.0).abs() < 1e-7, "{night_gain}");
        // A bad adaptation never zeroes or blows the gain.
        assert_eq!(pack(&df, &BodyCtx { adapt: f32::NAN, ..ctx() })[3].w, display_gain());
        assert!(transmission_for(&pack(&df, &ctx())).is_none());
        // Ice texture size 150 cm; its sign selects the caustic mask (positive = the graph's).
        assert_eq!(pack(&df, &ctx())[7].w, if ice_keep_legacy() { -150.0 } else { 150.0 });
        let dis = mk("Disillusionment");
        let s = pack(&dis, &ctx());
        if disillusion_refract() {
            // The graph port carries the envelope (its own opacity sets the cover); the old path 85 %.
            let cover = if disillusion_graph() { dis.strength() } else { DISILLUSION_REFRACT_COVER * dis.strength() };
            assert!((s[7].z - cover).abs() < 1e-6 && s[7].z > 0.0);
            assert_eq!(transmission_for(&s), Some(ROUTE_TRANSMISSION));
        } else {
            assert_eq!(s[7].z, 0.0);
            assert!(transmission_for(&s).is_none());
        }
        // The routing value is set on the way in and taken back on the way out, nothing else.
        let mut m = StandardMaterial::default();
        set_transmission(&mut m, Some(ROUTE_TRANSMISSION));
        assert_eq!(m.specular_transmission, ROUTE_TRANSMISSION);
        set_transmission(&mut m, None);
        assert_eq!(m.specular_transmission, 0.0);
        m.specular_transmission = 0.5;
        set_transmission(&mut m, None);
        assert_eq!(m.specular_transmission, 0.5, "a material's own transmission is kept");
    }

    /// Stream C (2026-10-19): Glacius' skin follows the kit graph. `VFX_MF_AlphaErosion_Soft` is
    /// its own formula (full cover at the BP's held alpha where Ice_R is high, none where it is 0);
    /// the caustic mask reads the body's AO (an unoccluded, fully iced pixel has no caustics; the
    /// old roughness read kept 0.36-0.64 of them over cloth); the pack selects the path by the
    /// sharpen's sign.
    #[test]
    fn deepfreeze_follows_the_kit_graph() {
        let ea = 0.721_428;
        let sh = 0.331_745;
        assert_eq!(alpha_erosion_soft(0.0, ea, sh), 0.0);
        assert_eq!(alpha_erosion_soft(1.0, ea, sh), 1.0);
        assert!((alpha_erosion_soft(0.2, ea, sh) - (0.2 * 2.658_725 + 1.0 - 3.658_725 * (1.0 - ea))).abs() < 1e-4);
        // Nothing at zero alpha, monotonic in the texture.
        assert_eq!(alpha_erosion_soft(1.0, 0.0, sh), 0.0);
        let mut last = -1.0;
        for i in 0..=10 {
            let v = alpha_erosion_soft(i as f32 / 10.0, ea, sh);
            assert!(v >= last);
            last = v;
        }
        // Caustic mask: AO 1 + full ice = 0; thin ice keeps them; an occluded crease keeps them.
        assert_eq!(ice_caustic_mask(1.0, 1.0), 0.0);
        assert_eq!(ice_caustic_mask(1.0, 0.0), 1.0);
        assert!((ice_caustic_mask(0.5, 1.0) - 0.75).abs() < 1e-6);
        // Cloth (roughness 0.7, AO 1) half iced: the roughness read gave 0.51, the graph 0.0625.
        let rough_read = (1.0f32 - 0.7 * 0.7).max(0.5f32.powi(4));
        assert!(ice_caustic_mask(1.0, 0.5) < rough_read / 8.0);
        // Pack: positive sharpen = the graph path (unless the escape is set).
        let df = run(SkinFxRef { subtype: "Deepfreeze".into(), attack: 0.1, sustain: 2.0, release: 1.0, ..Default::default() }, 1.0);
        let s7 = pack(&df, &ctx())[7];
        assert_eq!(s7.x > 0.0, ice_graph());
        assert!((s7.x.abs() - sh).abs() < 1e-6);
    }

    /// Spellpass fixes: BC6H layers become half-float texels with their HDR range kept.
    #[test]
    fn hdr_texels_keep_the_range() {
        let b = hdr_texels(&[[2.5, 0.25, 0.0]]);
        assert_eq!(b.len(), 8);
        let h = |i: usize| half::f16::from_le_bytes([b[i * 2], b[i * 2 + 1]]).to_f32();
        assert_eq!((h(0), h(1), h(2), h(3)), (2.5, 0.25, 0.0, 1.0));
    }

    /// Spellpass fixes: a plain Glacius plays only HL's `!SpellUpgrade` DeepFreeze bundle, not the
    /// mastery talent's twin (`Caustics_EmStrength` 150), so `pick` can't land on the talent's.
    #[test]
    fn plain_cast_drops_talent_skinfx() {
        let plain = SkinFxRef { subtype: "Deepfreeze".into(), scalars: vec![("Alpha".into(), 1.0)], ..Default::default() };
        let talent = SkinFxRef { subtype: "Deepfreeze".into(), scalars: vec![("Caustics_EmStrength".into(), 150.0)], upgrade_only: true, ..Default::default() };
        let kept = plain_cast(&[plain.clone(), talent.clone()]);
        if upgrade_filter_enabled() {
            assert_eq!(kept, vec![plain.clone()]);
            let r = run(kept[0].clone(), 0.5);
            assert!((pack(&r, &ctx())[4].w - 5.0 * ice_caustic_scale()).abs() < 1e-5, "graph default 5");
        } else {
            assert_eq!(kept.len(), 2);
        }
    }

    /// Stream C: Disillusionment's opacity as the kit graph computes it: face-on patches up to
    /// (1 - 0.5) / 0.7 x the noise term, the rim (N.V <= 0.5) fully see-through, thin noise
    /// see-through, the head fading; the pack carries FX_Radius (grown x envelope) or -1.
    #[test]
    fn disillusionment_follows_the_kit_graph() {
        assert_eq!(disillusion_opacity(0.4, 1.0, 1.0), 0.0, "the rim shows the scene");
        assert_eq!(disillusion_opacity(1.0, 0.3, 1.0), 0.0, "thin noise shows the scene");
        let face = disillusion_opacity(1.0, 1.0, 1.0);
        assert!((face - (0.5 / 0.7f32) * (1.0 - 0.342_857) * 1.809_523).abs() < 1e-4, "{face}");
        assert!(disillusion_opacity(1.0, 1.0, 0.5) < face);
        assert!((0.0..=1.0).contains(&disillusion_opacity(0.9, 0.8, 1.0)));
        let mk = |t: f32| run(SkinFxRef { subtype: "Disillusionment".into(), attack: 2.0, sustain: 0.0, sustain_hold: true, release: 0.75, scalars: vec![("FX_Radius".into(), 230.0)], env_params: vec!["FX_Radius".into()], ..Default::default() }, t);
        let early = pack(&mk(0.5), &ctx());
        let held = pack(&mk(5.0), &ctx());
        if disillusion_graph() {
            assert!(early[5].w >= 0.0 && early[5].w < held[5].w, "the wipe grows: {} -> {}", early[5].w, held[5].w);
            assert!((held[5].w - 230.0).abs() < 1.0, "{}", held[5].w);
            if disillusion_refract() {
                assert!(held[7].z > 0.0 && transmission_for(&held).is_some());
            }
        } else {
            assert_eq!(held[5].w, -1.0);
        }
    }

    /// UE's sRGB sampling of the cooked textures (the flags read from the install, 2026-10-15):
    /// Glacius' caustic noise is sRGB; normals, masks and HDR are linear.
    #[test]
    fn cooked_srgb_flags() {
        assert!(cooked_srgb(true, "TC_BC7"), "VFX_T_SwirlNoise_05_Chroma_D");
        assert!(cooked_srgb(true, "TC_Default"), "VFX_T_Ice_D");
        assert!(!cooked_srgb(false, "TC_Alpha"), "VFX_T_Ice_R");
        assert!(!cooked_srgb(true, "TC_Normalmap"));
        assert!(!cooked_srgb(true, "TC_HDR_Compressed"));
        assert!(!cooked_srgb(true, "TC_VectorDisplacementmap"), "VFX_T_Noise_Soft_D");
    }

    /// Ended copies come back for the next effect on the same original (no new material, the
    /// content refreshed from the original), capped per original.
    #[test]
    fn pool_reuses_copies() {
        if !pool_enabled() {
            return;
        }
        let mut mats = Assets::<AvatarMaterial>::default();
        let mut pool = SkinFxPool::default();
        let original = mats.add(AvatarMaterial::default());
        let a = pool.copy_avatar(&mut mats, &original).unwrap();
        assert_eq!(mats.len(), 2);
        // The effect wrote its layer, then ended.
        mats.get_mut(&a).unwrap().extension.p.skinfx[0] = Vec4::ONE;
        pool.give_back(&SkinFxMat { original: Original::Avatar(original.clone()), copy: a.clone(), frame: 0 });
        assert_eq!(pool.len(), 1);
        let b = pool.copy_avatar(&mut mats, &original).unwrap();
        assert_eq!(b, a, "the pooled copy is reused");
        assert_eq!(mats.len(), 2, "no material added");
        assert_eq!(mats.get(&b).unwrap().extension.p.skinfx[0], Vec4::ZERO, "refreshed from the original");
        assert_eq!(pool.len(), 0);
        // Caps per original.
        for _ in 0..POOL_PER_ORIGINAL + 3 {
            let c = pool.copy_avatar(&mut mats, &original).unwrap();
            pool.give_back(&SkinFxMat { original: Original::Avatar(original.clone()), copy: c, frame: 0 });
        }
        assert!(pool.len() <= POOL_PER_ORIGINAL);
        // StandardMaterial bodies pool by their own material.
        let std_orig = Handle::<StandardMaterial>::default();
        let s1 = pool.copy_standard(&mut mats, &std_orig, StandardMaterial::default(), AvatarExt::default());
        let n = mats.len();
        pool.give_back(&SkinFxMat { original: Original::Standard(std_orig.clone()), copy: s1.clone(), frame: 0 });
        assert_eq!(pool.copy_standard(&mut mats, &std_orig, StandardMaterial::default(), AvatarExt::default()), s1);
        assert_eq!(mats.len(), n);
        // A missing original copies nothing.
        assert!(pool.copy_avatar(&mut mats, &Handle::default()).is_none());
    }

    /// The pre-warm system initialises in a world (B0001: its mesh and twin queries) and does
    /// nothing without a local player.
    #[test]
    fn prewarm_initialises() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).init_resource::<Assets<AvatarMaterial>>().add_systems(Update, prewarm_refraction);
        app.update();
        app.update();
    }

    /// The draw system initialises in a world (B0001: overlapping queries) and leaves bodies
    /// without effects alone.
    #[test]
    fn draw_initialises() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .init_resource::<Assets<Image>>()
            .init_resource::<Assets<StandardMaterial>>()
            .init_resource::<Assets<AvatarMaterial>>()
            .init_resource::<SkinFxTextures>()
            .init_resource::<SkinFxPool>()
            .add_systems(Update, draw);
        app.update();
        app.update();
    }

    /// A texture counts as settled only [`TEX_SETTLE_FRAMES`] after it was first handed out.
    #[test]
    fn textures_settle_after_frames() {
        let mut first = HashMap::new();
        let mut images = Assets::<Image>::default();
        let h = images.add(Image::default());
        let t: [Option<Handle<Image>>; 4] = [Some(h), None, None, None];
        assert!(!textures_settled(&mut first, &t, 10));
        assert!(!textures_settled(&mut first, &t, 12));
        assert!(textures_settled(&mut first, &t, 13));
        assert!(textures_settled(&mut first, &Default::default(), 0), "no textures: settled");
    }

    /// The SkinFX copy is bound only after its textures settled and it waited unbound
    /// (`OPENHL_SKINFX_SWAP_DELAY`): no frame where the body's material is a just-built copy.
    #[test]
    fn swap_waits_for_settled_copy() {
        if !swap_delay_enabled() || !skin_fx_enabled() {
            return;
        }
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .init_resource::<Assets<Image>>()
            .init_resource::<Assets<StandardMaterial>>()
            .init_resource::<Assets<AvatarMaterial>>()
            .init_resource::<SkinFxTextures>()
            .init_resource::<SkinFxPool>()
            .add_systems(Update, draw);
        let img = app.world_mut().resource_mut::<Assets<Image>>().add(Image::default());
        app.world_mut().resource_mut::<SkinFxTextures>().ready.insert(textures(SFX_FORCE)[0].to_owned(), img.clone());
        let original = app.world_mut().resource_mut::<Assets<AvatarMaterial>>().add(AvatarMaterial::default());
        let fx = SkinFxRef { subtype: "ForceSpell".into(), attack: 0.1, sustain: 1.0, release: 0.5, ..Default::default() };
        let body = app.world_mut().spawn((SkinFxActive { effects: vec![run(fx, 0.2)] }, GlobalTransform::default())).id();
        let mesh = app.world_mut().spawn((SkinnedMesh::default(), MeshMaterial3d(original.clone()), ChildOf(body))).id();
        let bound = |app: &App| app.world().get::<MeshMaterial3d<AvatarMaterial>>(mesh).unwrap().0.clone();
        // Frame 1 hands the texture out; it settles on frame 4 (written into the copy), the copy binds on frame 6.
        for f in 1..=5 {
            app.update();
            assert_eq!(bound(&app), original, "frame {f}: still the original");
        }
        app.update();
        let copy = bound(&app);
        assert_ne!(copy, original, "bound on frame 6");
        let m = app.world().resource::<Assets<AvatarMaterial>>().get(&copy).unwrap();
        assert_eq!(m.extension.fx0.as_ref(), Some(&img), "bound with its texture already in");
        // The effect ends: the original comes back.
        app.world_mut().entity_mut(body).remove::<SkinFxActive>();
        app.update();
        app.update();
        assert_eq!(bound(&app), original);
    }

    /// The level inspector (`OPENHL_LEVEL_SPELLVFX=1`) has no avatar materials: draw and prewarm
    /// skip instead of failing validation (ambvol run 2 panicked here).
    #[test]
    fn runs_without_avatar_materials() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .init_resource::<Assets<Image>>()
            .init_resource::<Assets<StandardMaterial>>()
            .init_resource::<SkinFxTextures>()
            .init_resource::<SkinFxPool>()
            .add_systems(Update, (draw, prewarm_refraction));
        app.update();
        app.update();
    }
}
