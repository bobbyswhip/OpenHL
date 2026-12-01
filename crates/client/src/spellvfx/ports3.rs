//! HL spell master ports, third pass (2026-10-20, families 37+, `ports3.wgsl`): the 25 masters that
//! were still drawn by shared approximation families. Each is its Creator Kit graph (fixed
//! `niagara_probe kitmat` dumps, resolved DAGs per instance switch combination in
//! `%LOCALAPPDATA%\OpenHL\scratch\spellmat4\dag`, material functions in `spellmat4\fn`) on the switch
//! paths HL's spell instances use. Two of them reuse an existing port whose graph they share:
//! `VFX_MM_FlameModUVSprite` is `VFX_MM_FlameModUVBasic` with Pan / Angle / Cheap off and ModUV /
//! World offset on (family FLAME), `VFX_MI_Patrificuse_AOE_Whispy_Ring` is the Flippendo wispy
//! ribbon, lit, on TexCoord[1] (family WISPY2, [`super::ports::sw::W_PATRI`]).
//!
//! Ranking (2026-10-19 census, duel-spell systems): TangentSpaceBlur 6, AshParticle 3,
//! BasicMRO_Masked_EmisAdapt 3, VertColorOnly 3, Ribbon_Lit 3, GooSwirl 2, BasicMRO_DitherDissolve 2,
//! Debris 2, Lensflare_TB_Soft 2, Metaball 2, SnowLit_Masked 2, FlameModUVSprite 1, SmokeAndFire_Lit 1,
//! ShockRingA 1, BasicMRO_Masked 1, Swipe 1, RadialBlur3D 1, Radial_Blur_Refract_Depth_Glow 1,
//! GroundMist 1, PM_Darkener_01 1; reached only by non-duel stages of spell systems (no master is
//! used by no spell at all): Ribbon_Refraction (Disillusionment), Patrificuse_AOE_Whispy_Ring
//! (Imperio), VolumetricRadialGradient (Imperio), SubUV_Masked_Geo (Crucio), Spark_VelocityLerp
//! (Avada Kedavra).

use bevy::math::Vec4;

use super::family;
use super::masters::{GraphMat, Vals};

/// Static switch / variant bits per family (must match the constants in `ports3.wgsl`).
pub mod sw {
    // VFX_MM_BasicMRO_Masked / _DitherDissolve / _Masked_EmisAdapt (family MRO).
    pub const MRO_DITHER: u32 = 1;
    pub const MRO_EMIS: u32 = 2;
    pub const MRO_FRESNEL_EMIS: u32 = 4;
    pub const MRO_FRESNEL_INVERT: u32 = 8;
    pub const MRO_FRESNEL_CHEAP: u32 = 16;

    // VFX_MM_Ribbon_Lit (family RIBBONLIT).
    pub const RL_SECOND: u32 = 1;
    pub const RL_MUL_SECOND: u32 = 2;
    pub const RL_TEX_COLOR: u32 = 4;
    pub const RL_VMASK: u32 = 8;
    pub const RL_COLOR_ALPHA: u32 = 16;

    // VFX_MM_TangentSpaceBlur (family TSBLUR).
    pub const TS_RAY: u32 = 1;

    // VFX_MM_Metaball (family METABALL).
    pub const MB_DETAIL: u32 = 1;
}

/// Material-instance values the CPU sprite builder needs for these ports (render.rs `Batches`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CpuExtra {
    /// A world-position offset proportional to ParticleSize.x (UE cm per cm of size, UE axes):
    /// `VFX_MM_Debris`' `ParticleSize.x x (0, 0, -0.25)`.
    pub size_wpo: Option<[f32; 3]>,
    /// The sprite's ParticleSpeed (cm/s) goes in the second dynamic vector's x
    /// (`VFX_M_Spark_VelocityLerp`).
    pub speed_dynb: bool,
}

/// MF_EmissiveAdaptation's outdoor daytime boost input: `g[15].x` of every port that has one
/// (`ports3.wgsl` `daytime_boost`; the boost EV itself is `fade.w`, render.rs `adapt_gain`).
pub const BOOST_SLOT: usize = 15;

/// The ports' parameters (`masters::graph_mat` for families 37+). `None`: not a family of this pass.
pub(super) fn graph_mat(fam: u32, x: &Vals, o: &mut GraphMat) -> bool {
    use sw::*;
    let s = |n: &str, d: f32| x.s(n, d);
    let master = x.0.chain.last().map(|c| c.name.to_ascii_lowercase()).unwrap_or_default();
    match fam {
        family::SMOKEFIRE => {
            // Kit graph spellmat4/kit/VFX_MM_SmokeAndFire_Lit.txt (lit translucent).
            o.lit = true;
            let sc = x.v("Smoke Color", [0.05, 0.05, 0.05, 0.0]);
            o.g[0] = Vec4::new(sc.x, sc.y, sc.z, s("UseGreenForAlphaClip", 0.0));
            o.g[1] = Vec4::new(s("Normal_Power", 1.0), s("UseParallelFade", 0.0), 0.0, 0.0);
            o.textures[0] = x.t_or("ParticleTexture", "/Game/VFX/Textures/Flipbooks/VFX_T_Smoke_8x4_D");
            o.textures[1] = x.t_or("Normal_Testure", "/Game/VFX/Textures/Flipbooks/VFX_T_Smoke_8x4_N");
        }
        family::GOO => {
            // Kit graph VFX_MM_AncMag_GooSwirl (IsParticleMaterial, AnimateSwirlDirectly; masked,
            // DefaultLit, metallic). Curve row: "Swirl Profile Curve" (VFX_C_Corruption_GooRibbonOffset).
            o.lit = true;
            let bc = x.v("BaseColor", [0.184_475, 0.212_231, 0.309_469, 1.0]);
            o.g[0] = Vec4::new(bc.x, bc.y, bc.z, s("Swirl Length", 1.0));
            o.g[1] = Vec4::new(s("Metallic", 1.0), s("Specular", 0.5), s("Roughness", 0.296_825), s("Thickness", 1.0));
            o.g[2] = Vec4::new(s("Normal Tiling U", 1.0), s("Normal Tiling V", 1.180_804), s("Normal Speed U", 0.038_095), s("Normal Speed V", 0.617_644));
            o.g[3] = Vec4::new(s("Offset U", 0.0), s("Offset V", 0.0), s("Normal Intensity", 1.499_731), s("WPO Strength", 16.0));
            o.g[4] = Vec4::new(s("WPO Tiling U", 0.0), s("WPO Tiling V", 0.873_397), s("WPO Speed U", 0.071_666), s("WPO Speed V", -0.323_809));
            o.g[5] = Vec4::new(s("RandomSwirlLengthScale", 0.0), s("RandomSpeedScale", 0.0), s("RandomTimeOffset", 0.0), 0.0);
            o.textures[0] = x.t_or("Normal Map", "/Game/VFX/Textures/Noises/VFX_T_Noise07_N");
            o.textures[1] = x.t_or("WPO Texture", "/Game/VFX/Textures/Noises/VFX_T_RibbonOffset_N");
            o.curve_row = Some(("/Game/VFX/CurveAtlas/VFX_CA_CurveAtlasMaterialAnims", s("Swirl Profile Curve", 16.0).max(0.0) as usize));
            o.blend = Some("BLEND_Masked");
        }
        family::SNOWLIT => {
            // MSM_TwoSidedFoliage, masked: BaseColor particle colour, opacity mask alpha x SubUV.r.
            o.lit = true;
            let c = x.v("Subsurface Color", [1.0, 1.0, 1.0, 0.0]);
            o.g[0] = Vec4::new(c.x, c.y, c.z, 0.0);
            o.textures[0] = x.t_or("", "/Game/VFX/Textures/VFX_T_SnowFlakeTile_Heavy_D");
            o.blend = Some("BLEND_Masked");
        }
        family::MRO => {
            o.lit = true;
            let dither = master.contains("ditherdissolve");
            let emis = master.contains("emisadapt");
            let mut bits = 0u32;
            if dither {
                bits |= MRO_DITHER;
            }
            if emis && x.b("Use Emissive", false) {
                bits |= MRO_EMIS;
                bits |= x.bits(&[("UseFresnelEmissive", false, MRO_FRESNEL_EMIS), ("Invert Fresnel (B)", false, MRO_FRESNEL_INVERT), ("Use Cheap contrast (B)", false, MRO_FRESNEL_CHEAP)]) as u32;
            }
            o.g[0] = Vec4::new(s("Rows", 1.0), s("Columns", 1.0), s("Normal Height", 1.0), bits as f32);
            o.g[1] = Vec4::new(s("Metallic", 1.0), s("Roughness", 1.0), s("AO Multiplier", 1.0), 0.5);
            o.g[2] = if dither { x.v("BaseColor", [1.0, 1.0, 1.0, 1.0]) } else { Vec4::ONE };
            o.g[3] = Vec4::new(s("ErosionMap_Tiling", 1.0), s("ObjectFadeOpacity", 1.0), s("ErosionAlpha", 1.0), s("Erosion Sharpen (0-1)", 0.0));
            o.g[4] = x.v("Erosion Channel", [0.0, 1.0, 0.0, 0.0]);
            let ec = x.v("Emissive Color", [1.0, 1.0, 1.0, 1.0]);
            o.g[5] = Vec4::new(ec.x, ec.y, ec.z, s("Emissive Brightness", 1.0));
            o.g[6] = Vec4::new(s("Emissive Contrast", 1.0), s("Power (S)", 1.0), s("Cheap contrast dark (S)", 0.0), s("Cheap contrast bright (S)", 1.0));
            o.textures[0] = x.t_or("Diffuse Map", "/Game/Environment/MasterMaterials/BaseTextures/base_white_d");
            o.textures[1] = x.t_or("MRO Map", "/Game/Environment/MasterMaterials/BaseTextures/T_Base011_MRO");
            o.textures[2] = x.t_or("Normal Map", "/Game/Environment/MasterMaterials/BaseTextures/base_flat_n");
            if dither {
                o.textures[3] = x.t_or("Erosion Map", "/Game/Environment/MasterMaterials/BaseTextures/base_white_d");
            } else if bits & MRO_EMIS != 0 {
                o.textures[3] = x.t_or("Emissive Map", "/Game/Environment/MasterMaterials/BaseTextures/base_white_d");
            }
            o.blend = Some("BLEND_Masked");
        }
        family::DEBRIS => {
            // Use Glow off (every spell instance). Masked DefaultLit sprite.
            o.lit = true;
            let tint = x.v("Base Color Tint", [0.5, 0.5, 0.5, 1.0]);
            o.g[0] = Vec4::new(s("Rows", 2.0), s("Columns", 2.0), s("Preview Frame Offset", 0.0), s("Unlitness", 0.1));
            o.g[1] = Vec4::new(tint.x, tint.y, tint.z, s("Particle Color Affects Base Color", 0.5));
            o.textures[0] = x.t_or("Base Color Map", "/Game/VFX/Textures/VFX_T_Debris_Stones2x2_D");
            o.textures[1] = x.t_or("Normal Map", "/Game/VFX/Textures/VFX_T_Debris_Stones2x2_N");
            o.size_wpo = Some([0.0, 0.0, -0.25]);
            o.blend = Some("BLEND_Masked");
        }
        family::VERTCOL => {
            // DefaultLit, opaque (the master has no BlendMode override).
            o.lit = true;
            o.g[0] = Vec4::new(s("LerpParticleColor", 0.0), 0.0, 0.0, 0.0);
            o.blend = Some("BLEND_Opaque");
        }
        family::LFTB => {
            let t = x.v("HDR_Tint", [1.0, 0.464_519, 0.100_389, 0.0]);
            o.g[0] = Vec4::new(t.x, t.y, t.z, s("ScaleSphereMask", 0.05));
            // MF_EmissiveAdaptation -> MF_EmissiveAdaptation_DEPRECATED, its daytime boost input
            // unconnected (1) when "EmissiveAdaptationUseDaytimeBoost".
            o.g[BOOST_SLOT].x = if x.b("EmissiveAdaptationUseDaytimeBoost", true) { 1.0 } else { 0.0 };
            o.textures[0] = x.t_or("", "/Game/VFX/Textures/Flares/VFX_T_Flare01_D");
        }
        family::METABALL => {
            o.lit = true;
            let bc = x.v("BaseColor", [0.531_25, 0.531_25, 0.531_25, 1.0]);
            o.g[0] = Vec4::new(bc.x, bc.y, bc.z, s("Opacity", 0.082_54));
            o.g[1] = Vec4::new(s("Metallic", 1.0), s("Specular", 1.0), s("Roughness", 0.25), if x.b("UseDetail", true) { MB_DETAIL as f32 } else { 0.0 });
            o.g[2] = Vec4::new(s("Smoothing (S)", 0.644), s("Roundness (S)", 0.708_73), s("SpriteSizeBuffer", 5.494_906), s("MaxRenderDistance", 1305.559_8));
            o.g[3] = Vec4::new(s("UV Scale (S)", 0.5), s("ModUV Tiling", 0.828_572), s("ModUV Speed U", 0.0), s("ModUV Speed V", 0.0));
            o.g[4] = Vec4::new(s("ModUV Strength (S)", 0.123_81), s("Detail Tiling", 2.0), s("Detail Speed U", -0.1), s("Detail Speed V", 0.285_714));
            o.g[5] = Vec4::new(s("SoftenEdgeDetail", 1.0), s("Detail Normal Intensity", 0.5), s("Emissive Map Exp", 3.0), s("Exp", 1.0));
            o.g[6] = Vec4::new(s("Input Low (S)", 100.0), s("Input High (S)", 1000.0), s("Param_1", -59.940_727), s("Target Height (S)", -9.294_608));
            o.textures[0] = x.t_or("ModUV Map", "/Game/VFX/Textures/Noises/VFX_T_DistortionNoise_N");
            o.textures[1] = x.t_or("Normal Map", "/Game/VFX/Textures/Noises/VFX_T_Noise09_N");
            o.textures[2] = x.t_or("Emissive Map", "/Game/VFX/Textures/Noises/VFX_T_Noise09_D");
            o.blend = Some("BLEND_Masked");
        }
        family::RIBBONLIT => {
            o.lit = true;
            let bits = x.bits(&[("Use Second Texture", true, RL_SECOND), ("MultiplySecondTexture", false, RL_MUL_SECOND), ("Use Texture For Color", true, RL_TEX_COLOR), ("Use VMask", false, RL_VMASK), ("UseColourAsAlpha", false, RL_COLOR_ALPHA)]);
            let b = bits as u32;
            o.g[0] = Vec4::new(s("RibbonTiling U", 1.0), s("RibbonTiling V", 1.0), s("RibbonSpeed U", 0.0), s("RibbonSpeed V", 0.0));
            o.g[1] = Vec4::new(s("RibbonTiling U 2", 1.0), s("RibbonTiling V 2", 1.0), s("RibbonSpeed U 2", 0.0), s("RibbonSpeed V 2", 0.0));
            o.g[2] = Vec4::new(bits, s("FadeDistance", 50.0), s("VMaskStrength", 1.0), s("ExpV", 1.5));
            o.g[3] = x.v("TextureChannel", [0.0, 1.0, 0.0, 0.0]);
            o.g[4] = Vec4::new(s("AlphaMask U Tiling", 1.0), s("Alpha Mask V Tiling", 1.0), 0.0, 0.0);
            o.textures[0] = x.t_or("RibbonTexture 1", "/Game/VFX/Textures/Noises/VFX_T_Noise04_D");
            o.textures[1] = (b & RL_SECOND != 0).then(|| x.t_or("RibbonTexture 2", "/Game/VFX/Textures/Noises/VFX_T_Noise04_D")).flatten();
            // The alpha source: the texture's channel ("UseColourAsAlpha") else the Alpha mask texture.
            o.textures[2] = (b & RL_COLOR_ALPHA == 0).then(|| x.t_or("Alpha mask", "/Game/VFX/Textures/Noises/VFX_T_Noise04_D")).flatten();
            o.near_cam = Some((s("Near Camera Fade Start Offset", 32.0), s("Near Camera Fade Distance", 256.0)));
        }
        family::SWIPE => {
            // Debug off, Use Mask Texture, Use WPO (its WPO Mult is 0 on the only spell instance).
            o.g[0] = x.v("Warp Tile Pan", [1.0, 2.0, 0.05, 0.15]);
            o.g[1] = x.v("Noise Tile Pan", [1.0, 2.0, 0.05, 0.3]);
            o.g[2] = x.v("Color Mult", [1.0, 1.0, 1.0, 1.0]);
            o.g[3] = x.v("Mask Alpha Channel", [1.0, 0.0, 0.0, 0.0]);
            o.g[4] = x.v("Noise Alpha Channel", [0.0, 0.0, 0.0, 1.0]);
            o.g[5] = Vec4::new(s("Use Particle Relative Time for Swipe", 0.0), s("Rotate Swipe Direction", 0.25), s("Swipe Length", 0.5), s("UV Distortion Mult", 0.1));
            o.g[6] = Vec4::new(s("Warp Strength Head", 0.0), s("Warp Strength Tail", 1.0), s("Rotate Mask", 0.0), s("Noise Color Strength", 0.25));
            o.g[7] = Vec4::new(s("HDR-ifiy Color", 1.0), s("Depth Fade Distance", 100.0), s("Alpha Bias", -0.5), 0.0);
            o.textures[0] = x.t_or("Distortion Texture", "/Game/VFX/Textures/Noises/VFX_T_DistortionNoise_N");
            o.textures[1] = x.t_or("Mask Texture", "/Game/VFX/Textures/Gradients/VFX_T_Gradient_Packed_01_D");
            o.textures[2] = x.t_or("Noise Tex", "/Game/VFX/Textures/Noises/VFX_T_Noise_Soft_LinearRGBA_D");
        }
        family::RIBBONREFR => {
            // VFX_MM_Ribbon_Refraction on Disillusionment's instance switches (fresnel opacity,
            // alpha as refraction mask, emissive, refraction; no second texture / texture colour).
            o.distort = true;
            o.g[0] = Vec4::new(s("RibbonTiling U", 1.0), s("RibbonTiling V", 1.0), s("RibbonSpeed U", 0.0), s("RibbonSpeed V", 0.0));
            o.g[1] = Vec4::new(s("Emissive Amount", 1.0), s("FadeDistance", 50.0), s("Power (S)", 1.0), s("Alpha", 1.0));
            o.g[2] = Vec4::new(s("Refraction Amount", 1.6), s("Refraction Fade Distance", 2000.0), if x.b("Invert Fresnel (B)", true) { 1.0 } else { 0.0 }, 0.0);
            o.g[3] = x.v("TextureChannel", [0.0, 1.0, 0.0, 0.0]);
            o.g[4] = Vec4::new(0.0, super::ports::refract_k(), 0.0, 0.0);
            o.textures[0] = x.t_or("RibbonTexture 1", "/Game/VFX/Textures/Noises/VFX_T_Noise04_D");
            o.near_cam = Some((s("Near Camera Fade Start Offset", 32.0), s("Near Camera Fade Distance", 256.0)));
        }
        family::RB3D => {
            o.distort = true;
            o.g[0] = Vec4::new(s("IndexOfRefraction", 1.0), s("Fresnel Cheap contrast dark (S)", 0.0), s("Fresnel Cheap contrast bright (S)", 1.698_191), s("Soften Fresnel Fade", 0.333_333));
            o.g[1] = Vec4::new(s("Alpha", 1.0), s("DebugOpacity", 0.0), 0.0, 0.0);
            o.g[4] = Vec4::new(0.0, super::ports::refract_k(), 0.0, 0.0);
        }
        family::TSBLUR => {
            o.distort = true;
            let ray = x.b("Use Edge Mask", true);
            o.g[0] = Vec4::new(s("Normal Tiling U (S)", 0.085_714), s("Normal Tiling V (S)", 2.342_857), s("Normal Speed U (S)", 0.047_345), s("Normal Speed V (S)", 0.609_524));
            o.g[1] = Vec4::new(s("Normal Intensity", 1.0), s("Index of Refraction", 0.98), s("Cheap contrast dark (S)", 0.0), s("Cheap contrast bright (S)", 1.0));
            o.g[2] = Vec4::new(s("Mask Center U (S)", 0.5), s("Mask Center V (S)", 0.5), s("Width U (S)", 0.5), s("Width V (S)", 0.5));
            // CameraDepthFade's inputs as HL wired them: Fade Length = "Distance Fade Start Distance",
            // Fade Offset = "Distance Fade Length".
            o.g[3] = Vec4::new(s("Distance Fade Start Distance", 100.0), s("Distance Fade Length", 1500.0), if ray { TS_RAY as f32 } else { 0.0 }, s("Debug Opacity", 0.0));
            o.g[4] = Vec4::new(0.0, super::ports::refract_k(), 0.0, 0.0);
            o.textures[0] = x.t_or("Normal Map", "/Game/VFX/Textures/Noises/VFX_T_cloudsBillowyA_N");
            o.near_cam = Some((s("Near Camera Fade Start Offset", 32.0), s("Near Camera Fade Distance", 256.0)));
        }
        family::RBDGLOW => {
            // Use Emissive Texture, no fake 3D noise (both spell instances). Additive + refraction.
            o.distort = true;
            o.g[0] = Vec4::new(s("Fade Distance", 30.0), s("Emissive Falloff Bias", 0.676_192), s("Emissive Falloff Center Opacity", 0.0), s("Emissive Falloff Center Softness", 1.931_958));
            o.g[1] = Vec4::new(s("Emissive Falloff Edge Softness", 3.0), s("Depth Fade Distance (S)", 25.0), s("Emissive Depth Distance (S)", 100.0), s("Emissive Depth Softness (S)", 1.0));
            o.g[2] = Vec4::new(s("Emissive Texture Tiling U", 1.0), s("Emissive Texture Tiling V", 1.0), s("Emissive Texture Speed U", 0.0), s("Emissive Texture Speed V", 0.0));
            o.g[3] = Vec4::new(s("Hue Shift Percentage (S)", 0.175), s("Refraction Amount", 1.809_524), s("Bias (0-1) (S)", 0.5), s("Center Opacity (S)", 0.142_857));
            o.g[4] = Vec4::new(s("Center Falloff Softness (S)", 1.285_714), super::ports::refract_k(), s("Edge Falloff Softness1 (S)", 6.916), s("BlurStrength (S)", 1.0));
            o.g[BOOST_SLOT].x = s("Emissive Adaptation Outdoor Daytime Boost (S)", 1.0);
            o.textures[0] = x.t("EmissiveTexture", "");
        }
        family::GROUNDMIST => {
            o.g[0] = Vec4::new(s("Radius (S)", 0.5), s("Width (S)", 0.5), s("Bias (S)", 0.161_905), s("Falloff Hardness (S)", 0.0));
            o.g[1] = Vec4::new(s("Inner Opacity (S)", 0.333_333), s("Inner Falloff Softness (S)", 1.904_762), s("Outer Falloff Softness (S)", 1.0), s("Exp", 1.412_335));
            o.g[2] = Vec4::new(s("Tiling U (S)_1", 2.5), s("Tiling V (S)_1", 2.5), s("Speed U (S)_1", 0.095_239), s("Speed V (S)_1", -0.019_048));
            o.g[3] = Vec4::new(s("Tiling U (S) 2", 2.0), s("Tiling V (S)2", 2.0), s("Speed U (S)2", 0.009_524), s("Speed V (S)2", -0.038_096));
            o.g[4] = Vec4::new(s("B_1", 0.076_191), s("B_12", 0.099_048), s("Alpha (S)", 1.0), s("Softness (S)", 1.0));
            o.g[5] = Vec4::new(if x.b("Invert Fresnel (MA)", false) { 1.0 } else { 0.0 }, if x.b("Use Cheap contrast (MA)", true) { 1.0 } else { 0.0 }, s("Cheap contrast dark (S)", -0.159_375), s("Cheap contrast bright (S)", 2.556_645));
            o.textures[0] = x.t_or("", "/Game/VFX/Textures/VFX_T_Wisps_2_D");
            o.textures[1] = x.t_or("", "/Game/VFX/Textures/Noises/VFX_T_Noise04_D");
            o.textures[2] = x.t_or("Erosion Texture", "/Game/VFX/Textures/T_LightingNoise_resized_D");
        }
        family::VOLGRAD => {
            // Simple Gradient (the spell instance); its blend is the instance's Additive override.
            let bc = x.v("Base Color and Alpha", [1.0, 1.0, 1.0, 0.5]);
            o.g[0] = bc;
            o.g[1] = Vec4::new(s("Volume", 1.0), s("Alpha Bias", 0.5), s("Multiply Opacity into Color", 1.0), 0.0);
        }
        family::SUBUVGEO => {
            // Use Color as Alpha, Use Corruption Emissive, no alpha erosion (Crucio's goo ring).
            o.lit = true;
            let c = x.v("Color", [0.164_706, 0.137_255, 0.043_137, 1.0]);
            o.g[0] = Vec4::new(c.x, c.y, c.z, s("Horizontal Flip", 0.0));
            o.g[1] = Vec4::new(s("Metallic", 0.0), s("Specular", 0.0), s("Roughness", 0.0), s("Normal Strenght Multiplier", 1.0));
            o.g[2] = Vec4::new(s("Corruption Tex UV Tile U", 8.0), s("Corruption Tex UV Tile V", 8.0), s("Corruption Tex UV Speed U", -0.253_968), s("Corruption Tex UV Speed V", -0.215_873));
            o.g[3] = Vec4::new(s("Corruption Emissive_ScaleTiling", 1.0), s("Corruption Tex UV mod Strenght Multiplyer", 1.0), s("NoiseStrenght", 0.15), s("LightingPanner", -0.15));
            o.g[4] = Vec4::new(s("EmissiveHue", 0.0), s("FresnelDark", -1.458_776), s("FresnelBright", 0.422_222), s("EmStrength_Spectre", 1.0));
            o.g[5] = Vec4::new(s("EmissiveMaskTextureTileX", 1.0), s("EmissiveMaskTextureTileY", 1.0), s("Exp_1", 1.0), s("Alpha Multiplyer", 1.0));
            o.textures[0] = x.t_or("Diffuse Texture", "/Game/VFX/Textures/Decals/T_FX_Decal_claw_D");
            o.textures[1] = x.t_or("Normal Texture", "/Game/VFX/Textures/Decals/T_FX_Decal_claw_N");
            o.textures[2] = x.t_or("CorruptionTexture", "/Game/VFX/Textures/Noises/VFX_T_Noise_Corruption_E");
            o.textures[3] = x.t_or("EmissiveMask", "/Game/VFX/Textures/Noises/VFX_T_NoiseVeins01Tiled_D");
            o.blend = Some("BLEND_Masked");
        }
        family::SPARK => {
            let e = x.v("ColorEdge", [2.513_276, 0.729_604, 0.0, 1.0]);
            let c = x.v("ColorCore", [4.0, 3.173_58, 2.332_908, 1.0]);
            o.g[0] = Vec4::new(e.x, e.y, e.z, s("ParticleSpeed", 700.0));
            o.g[1] = Vec4::new(c.x, c.y, c.z, s("Camera_Offset", 0.0));
            o.textures[0] = x.t_or("", "/Game/VFX/Textures/Flares/VFX_T_FlaresRoundPacked_D");
            o.textures[1] = x.t_or("", "/Game/VFX/Textures/Noises/VFX_T_TiledNoise_01_D");
            o.speed_dynb = true;
        }
        family::DARKENER => {
            o.g[0] = Vec4::new(s("FadeDistance", 100.0), s("Exp", 0.743_119), 0.0, 0.0);
        }
        family::SHOCKRING => {
            o.distort = true;
            o.g[0] = Vec4::new(s("Normal Tiling U (S)", 13.0), s("Normal Tiling V (S)", 0.504_763), s("Normal Speed U (S)", 0.0), s("Normal Speed V (S)", 0.612_218));
            o.g[1] = Vec4::new(s("Caustics Tiling U (S)", 6.0), s("Caustics Tiling V (S)", 0.2), s("Caustics Speed U (S)", 0.028_571), s("Caustics Speed V (S)", -0.438_096));
            o.g[2] = Vec4::new(s("Caustics 2 Tiling U (S)", 4.0), s("Caustics 2 Tiling V (S)", 0.152_381), s("Caustics 2 Speed U (S)", -0.038_096), s("Caustics 2 Speed V (S)", -0.371_429));
            o.g[3] = Vec4::new(s("Intensity (S)", 3.0), s("FadeDistance", 0.0), s("Cheap contrast dark (S)", -0.171_429), s("Cheap contrast bright (S)", 1.0));
            let wpo = x.v("World Pos Offset", [0.0, 0.0, 162.021_33, 1.0]);
            let ts = x.v("WPO TextureSize (V3)", [1300.0, 1300.0, 1300.0, 0.0]);
            o.g[4] = Vec4::new(s("RefractiveIndex (S)", 0.919_048), super::ports::refract_k(), wpo.z, ts.x);
            o.textures[0] = x.t_or("", "/Game/VFX/Textures/T_waterSplashA_N");
            o.textures[1] = x.t_or("", "/Game/VFX/Textures/Noises/VFX_T_NoiseCaustics01_Color_D");
            o.textures[2] = x.t_or("", "/Game/VFX/Textures/Noises/VFX_T_Noise_Soft_D");
        }
        family::ASH => {
            o.lit = true;
            o.g[0] = Vec4::new(s("Diffuse Tiling U (S)", 0.0), s("Diffuse Tiling V (S)", 0.0), s("Diffuse Offset U (S)", 0.0), s("Diffuse Offset V (S)", 0.0));
            o.g[1] = Vec4::new(s("Metallic", 0.0), s("Spec", 0.5), s("Roughness", 1.0), s("Normal Intensity", 1.0));
            o.g[2] = Vec4::new(s("Normal Tiling U", 0.2), s("Normal Tiling V", 0.2), s("Alpha Mask Radius", 0.5), s("Alpha Mask Distortion Amount", -0.997_285));
            o.g[3] = Vec4::new(s("Alpha Distortion Tiling U", 0.5), s("Alpha Distrotion Tiling V", 0.5), s("Ember Coverage", 0.523_81), s("Alpha Mask Hardness", 1.0));
            let eo = x.v("Emissive Color Outer", [0.203_125, 0.001_672_112_4, 0.0, 1.0]);
            let ei = x.v("Emissive Color Inner", [100.0, 18.849_915, 0.0, 1.0]);
            o.g[4] = Vec4::new(eo.x, eo.y, eo.z, s("Emissive Map Tiling U", 0.3));
            o.g[5] = Vec4::new(ei.x, ei.y, ei.z, s("Emissive Map Tiling V", 0.3));
            o.g[6] = Vec4::new(s("Emissive Range Min", 0.0), s("Emissive Range Max", 0.438_095), 0.0, 0.0);
            o.g[BOOST_SLOT].x = s("Emissive Adaptation Outdoor Daytime Boost (S)", 0.5);
            o.textures[0] = x.t_or("DiffuseMap", "/Game/VFX/Textures/TEST/T_VolcanicAsh_D");
            o.textures[1] = x.t_or("NormalMap", "/Game/VFX/Textures/VFX_T_rock_small_tiling_N");
            o.textures[2] = x.t_or("Emissive Map", "/Game/VFX/Textures/TEST/VFX_T_Embers_E");
            o.textures[3] = x.t_or("Alpha Distortion Texture", "/Game/VFX/Textures/Noises/VFX_T_CloudyPack_D");
            o.blend = Some("BLEND_Masked");
        }
        _ => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spellvfx::render::masters::{self, Port};
    use hlassets::decode::material::{ChainEntry, Material};

    fn inst(master: &str, scalars: &[(&str, f32)], switches: &[(&str, bool)], textures: &[(&str, &str)]) -> Material {
        Material {
            path: "/Game/Test/MI".into(),
            chain: vec![ChainEntry { path: master.into(), name: master.rsplit('/').next().unwrap_or("").into(), ..Default::default() }],
            scalars: scalars.iter().map(|(n, v)| (n.to_string(), *v, String::new())).collect(),
            switches: switches.iter().map(|(n, v)| (n.to_string(), *v, String::new())).collect(),
            textures: textures.iter().map(|(n, v)| (n.to_string(), Some(v.to_string()), String::new())).collect(),
            ..Default::default()
        }
    }

    /// Owner directive 2026-10-20: every census master is a graph port (or hidden: draws nothing in HL).
    #[test]
    fn no_master_left_on_a_shared_family() {
        let left: Vec<&str> = masters::MASTERS.iter().filter(|m| m.port == Port::Family).map(|m| m.path).collect();
        assert!(left.is_empty(), "approximation families left: {left:?}");
        // The third pass' families are graph families (the earliest ports, Bubble / WaveLines / AOE /
        // Radial_Blur_Refract_Glow / CandleFlame / LightShaft / Main, keep their own low families).
        for f in family::SMOKEFIRE..=family::ASH {
            assert!(masters::is_graph_family(f), "family {f}");
        }
        assert_eq!(masters::MASTERS.iter().filter(|m| m.port == Port::Hidden).count(), 2);
    }

    #[test]
    fn mro_variants_switches_and_slots() {
        // Glacius' ice projectile (VFX_MI_Glacius_Ice_Proj).
        let m = inst("/Game/VFX/MasterMaterials/Particles/VFX_MM_BasicMRO_Masked_EmisAdapt", &[("Normal Height", 3.0), ("Power (S)", 2.0)], &[("Use Emissive", true), ("Use Bloom Adaptation", true), ("UseFresnelEmissive", true)], &[("Diffuse Map", "/D"), ("MRO Map", "/M"), ("Normal Map", "/N")]);
        let g = masters::graph_mat(family::MRO, &m);
        assert_eq!(g.g[0].w as u32, sw::MRO_EMIS | sw::MRO_FRESNEL_EMIS);
        assert_eq!((g.g[0].z, g.g[6].y), (3.0, 2.0));
        assert_eq!(g.textures[..3], [Some("/D".into()), Some("/M".into()), Some("/N".into())]);
        assert!(g.textures[3].as_deref().is_some_and(|t| t.ends_with("base_white_d")), "the emissive map's default");
        assert!(g.lit && g.blend == Some("BLEND_Masked"));
        // Petrificus' rocks (VFX_MI_Rock_Basic): the erosion map in slot 3, no emissive.
        let m = inst("/Game/VFX/MasterMaterials/Particles/VFX_MM_BasicMRO_DitherDissolve", &[("Roughness", 0.6)], &[("Use Partial Desaturation", true)], &[]);
        let g = masters::graph_mat(family::MRO, &m);
        assert_eq!(g.g[0].w as u32, sw::MRO_DITHER);
        assert_eq!(g.g[1].y, 0.6);
    }

    #[test]
    fn boosts_and_cpu_terms() {
        let g = masters::graph_mat(family::ASH, &inst("/Game/VFX/MasterMaterials/VFX_MM_AshParticle", &[], &[], &[]));
        assert_eq!(g.g[BOOST_SLOT].x, 0.5);
        let g = masters::graph_mat(family::RBDGLOW, &inst("/Game/VFX/MasterMaterials/VFX_MM_Radial_Blur_Refract_Depth_Glow", &[("Emissive Adaptation Outdoor Daytime Boost (S)", 1.3)], &[], &[]));
        assert_eq!(g.g[BOOST_SLOT].x, 1.3);
        assert!(g.distort);
        let g = masters::graph_mat(family::DEBRIS, &inst("/Game/VFX/MasterMaterials/Particles/VFX_MM_Debris", &[], &[("Use Glow", false)], &[]));
        assert_eq!(g.size_wpo, Some([0.0, 0.0, -0.25]));
        assert!(masters::graph_mat(family::SPARK, &inst("/Game/VFX/MasterMaterials/VFX_M_Spark_VelocityLerp", &[], &[], &[])).speed_dynb);
        // TangentSpaceBlur: CameraDepthFade's inputs as HL wired them; the edge mask on the mesh instance.
        let g = masters::graph_mat(family::TSBLUR, &inst("/Game/VFX/MasterMaterials/Base_Mat/VFX_MM_TangentSpaceBlur", &[("Distance Fade Start Distance", 300.0), ("Distance Fade Length", 2500.0)], &[("Use Edge Mask", false)], &[]));
        assert_eq!((g.g[3].x, g.g[3].y, g.g[3].z), (300.0, 2500.0, 0.0));
    }

    /// MF_LensFlare's five-tap occlusion against a wall in front of the source, none, and a wall
    /// behind it; v02 flares have no occlusion term.
    #[test]
    fn lens_flare_occlusion_taps() {
        use crate::spellvfx::render::ports::{flare_occlusion, Flare, FlareView, SceneDepth};
        use bevy::math::Vec3;
        let view = FlareView { cam_pos: Vec3::ZERO, right: Vec3::X, up: Vec3::Y, fwd: Vec3::NEG_Z, tan_half_fov: 0.5, aspect: 16.0 / 9.0 };
        let f = Flare { opacity: true, light_radius: 2.0, occl: Some((1.0, 0.0)), ..Default::default() };
        let src = Vec3::new(0.0, 0.0, -10.0);
        let wall_front = |_: Vec3, d: Vec3, max: f32| (5.0 / -d.z <= max).then_some(5.0 / -d.z);
        assert_eq!(flare_occlusion(&f, &SceneDepth::new(view, &wall_front), src, [1.0, 0.0, 1.0, 1.0]), 0.0);
        let open = |_: Vec3, _: Vec3, _: f32| None;
        assert_eq!(flare_occlusion(&f, &SceneDepth::new(view, &open), src, [1.0, 0.0, 1.0, 1.0]), 1.0);
        let wall_behind = |_: Vec3, d: Vec3, max: f32| (20.0 / -d.z <= max).then_some(20.0 / -d.z);
        assert_eq!(flare_occlusion(&f, &SceneDepth::new(view, &wall_behind), src, [1.0, 0.0, 1.0, 1.0]), 1.0);
        let v02 = Flare { v02: true, ..f };
        assert_eq!(flare_occlusion(&v02, &SceneDepth::new(view, &wall_front), src, [1.0; 4]), 1.0);
    }

    #[test]
    fn outdoor_daytime_boost_ev() {
        use crate::spellvfx::render::outdoors_daytime_ev;
        if std::env::var("OPENHL_SPELLMAT_DAYTIME_BOOST").is_ok() {
            return;
        }
        assert_eq!(outdoors_daytime_ev(Some(1.0), false), 1.0);
        assert_eq!(outdoors_daytime_ev(Some(0.0), false), 0.0);
        assert_eq!(outdoors_daytime_ev(Some(1.0), true), 0.0, "enclosed: no outdoor boost");
        assert_eq!(outdoors_daytime_ev(None, false), 0.0);
    }

    #[test]
    fn ribbon_lit_combos() {
        // Confringo's smoke trail: second texture multiplied, V mask, colour as alpha.
        let m = inst("/Game/VFX/MasterMaterials/Particles/VFX_MM_Ribbon_Lit", &[("ExpV", 0.951_035)], &[("UseColourAsAlpha", true), ("Use Texture For Color", false), ("Use Second Texture", true), ("MultiplySecondTexture", true), ("Use VMask", true)], &[("RibbonTexture 1", "/A"), ("RibbonTexture 2", "/B")]);
        let g = masters::graph_mat(family::RIBBONLIT, &m);
        assert_eq!(g.g[2].x as u32, sw::RL_SECOND | sw::RL_MUL_SECOND | sw::RL_VMASK | sw::RL_COLOR_ALPHA);
        assert_eq!(g.textures[..3], [Some("/A".into()), Some("/B".into()), None]);
        // Confringo's muzzle streamer: the alpha mask texture instead of the second texture.
        let m = inst("/Game/VFX/MasterMaterials/Particles/VFX_MM_Ribbon_Lit", &[], &[("Use Second Texture", false), ("MultiplySecondTexture", true)], &[]);
        let g = masters::graph_mat(family::RIBBONLIT, &m);
        assert!(g.textures[1].is_none() && g.textures[2].is_some());
    }
}
