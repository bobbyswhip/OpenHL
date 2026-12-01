//! OpenHL patch: HL global-lighting terms Bevy has no field for (client `render::ppv::areafog`).
//!
//! - [`OpenhlPseudoLight`] on a `DirectionalLight`: HL's `bPseudoLight` ("turn off actual lighting
//!   and casting of shadows", UE4Editor-Engine tooltip). The light stays in the sky (atmosphere,
//!   sun disk) but lights no surface: bevy_pbr skips it in the direct and transmitted loops
//!   (directional flag bit 4).
//! - [`OpenhlFogVolumeTerms`] on a `FogVolume`: the two source terms and the near fade of HL's
//!   `WLightScatteringCS` (kit `Engine/Shaders/Private/WVolumetricLighting.usf`):
//!   `CombinedColor = LightScattering * Scattering + Emissive`, then
//!   `CombinedColor *= smoothstep(NearDistance.x, NearDistance.y, |P - camera|)`.
//!   `ambient` is the height fog's inscattering colour injected as SH0 light (lit fog, × the
//!   scattering coefficient); `emissive` is added per metre, independent of density.

use bevy_ecs::component::Component;
use bevy_math::{Vec2, Vec3, Vec4};

/// HL `bPseudoLight` on a directional light: lights no surface, stays in the sky.
#[derive(Component, Clone, Copy, Debug, Default, PartialEq)]
pub struct OpenhlPseudoLight;

/// HL's volumetric-fog source terms and near fade on a `FogVolume`.
///
/// OpenHL patch (forest-mood, 2026-10-16): the froxel-grid terms UE 4.27 applies that Bevy's
/// per-pixel march does not (kit `VolumetricFog.usf`, `WVolumetricLighting.usf`,
/// `ForwardShadowingCommon.ush`): the exponential slice distribution (`GetVolumetricFogGridZParams`,
/// `r.VolumetricFog.DepthDistributionScale` 32), "treat as unshadowed if the voxel is outside of the
/// shadow map", no self-shadowing of the light reaching a voxel, the shadowless directional
/// in-scatter (`HeightFogDirectionalInscattering × HenyeyGreenstein`), and HL's `GradientNoise3D`
/// density modulation (`Fog.VolumetricNoise.*`). Every field at its default = the stock Bevy march.
#[derive(Component, Clone, Copy, Debug, PartialEq)]
pub struct OpenhlFogVolumeTerms {
    /// Ambient radiance lighting the fog (Bevy light units), × scattering × density.
    pub ambient: Vec3,
    /// Emitted radiance per metre of ray (Bevy light units), × the density texture's value.
    pub emissive: Vec3,
    /// In-scattering (lights, ambient, emissive) fades in between these camera distances (m);
    /// extinction is not faded. `(0, 0)` = no fade.
    pub near_fade: Vec2,
    /// UE's `DepthDistributionScale` for the raymarch steps (`slice = log2(z·B + O) · S`, S = 32 in
    /// UE 4.27; 128 froxel slices are mapped onto the step count). 0 = uniform steps (stock).
    pub depth_scale: f32,
    /// Share of the fog's extinction applied to the background (the pass's alpha): 1 = the fog
    /// also darkens / hazes what is behind it (stock); 0 = in-scatter only (another medium already
    /// carries the extinction of the same fog). In-scatter self-attenuation along the ray is kept.
    pub extinction_share: f32,
    /// `> 0`: a march sample outside every sun cascade counts as lit (UE), not as shadowed (stock).
    pub sun_outside_cascades_lit: f32,
    /// `> 0`: no `exp(−σ · bounding radius)` self-shadowing of the light reaching a sample (UE's
    /// froxel fog has none); stock Bevy applies it with the hull's bounding radius.
    pub no_light_self_shadow: f32,
    /// HL `DirectionalInscatteringColor × intensity` (Bevy light units): a shadowless in-scatter
    /// term toward the first volumetric directional light, phase-weighted (`WLightScatteringCS`
    /// `HeightFogDirectionalInscattering × HenyeyGreensteinPhase`), × albedo × σ per metre.
    pub dir_inscatter: Vec3,
    /// HL density noise `(NoiseMinFactor, NoiseMaxFactor, NoiseTilingSize cm, on > 0)`:
    /// `density *= lerp(min, max, smoothstep(step.x, step.y, noise01((P_cm − offset) / tiling)))`.
    pub noise: Vec4,
    /// Wind-accumulated noise offset (UE cm, UE axes) and the smoothstep (StepMin, StepMax) as
    /// `(offset.xyz, step_min)` and `step_max` in `noise_step`.
    pub noise_offset: Vec3,
    pub noise_step: Vec2,
    /// With `depth_scale` > 0: the slices are spread over each pixel's ray to the scene, floored
    /// at this many metres and capped at the hull (0 = the pixel's ray alone), so a room keeps
    /// every step inside its walls while the sky gets the full distance.
    pub march_floor_m: f32,
}

impl Default for OpenhlFogVolumeTerms {
    fn default() -> Self {
        OpenhlFogVolumeTerms {
            ambient: Vec3::ZERO,
            emissive: Vec3::ZERO,
            near_fade: Vec2::ZERO,
            depth_scale: 0.0,
            extinction_share: 1.0,
            sun_outside_cascades_lit: 0.0,
            no_light_self_shadow: 0.0,
            dir_inscatter: Vec3::ZERO,
            noise: Vec4::ZERO,
            noise_offset: Vec3::ZERO,
            noise_step: Vec2::new(0.0, 1.0),
            march_floor_m: 0.0,
        }
    }
}

/// HL's ground-fog boxes (`BP_GroundFog` → `MM_VolFog_3D`, an `MD_Volume` material voxelized
/// into UE's volumetric fog) on a `FogVolume`: the volume's per-step extinction and albedo come
/// from a port of the material graph (volumetric_fog.wgsl `openhl_ground_fog`, shader def
/// `OPENHL_GROUND_FOG`) instead of `density_factor` × the density texture. The `FogVolume`'s
/// `density_texture` must hold HL's Worley volume texture (repeat-sampled); a volume without
/// that image is not drawn. Set `absorption` 0 and `scattering` 1 on the volume (extinction and
/// albedo are per step).
///
/// Units are HL's: UE world cm (Bevy (x, y, z) m = UE (x, z, y) cm / 100 from `params[0].xyz`).
/// `params` layout (the client's `render::groundfog` fills it):
/// - 0: UE origin of Bevy's (0, 0, 0) (xyz cm), w = view depth (m) of HL's `VolumetricFogDistance`;
/// - 1: ObjectPositionWS (xyz cm), w = sphere-mode voxelization radius (cm; 0 = box mode);
/// - 2: ObjectBounds (xyz cm), w = flags (1 Use Sphere Mask, 2 Map X Falloff 0-1);
/// - 3: ObjectScale (xyz), w = density gate max(Base Fog Density, Surface Fog IntensityTOD, …);
/// - 4: MP_EnvironmentalGlobals.PlayerPosition (xyz cm), w unused;
/// - 5: MP_EnvironmentalGlobals.WindOffset (rgba);
/// - 6: Tiling Scale, Distort UVs Amount, Distortion Texture Scale, Secondary Texture Scale;
/// - 7: Distortion Texture Scale2, Noise Density, Noise Offset, Opacity Amount;
/// - 8: Secondary Noise Amount, Close Noise Density, Base Haze Power, Haze Amount;
/// - 9: Exponential Z Falloff1, Near Camera falloff, Distant Camera Falloff, Distant Camera Range;
/// - 10: Close Density, Falloff Density, Power Falloff, Mask Density;
/// - 11: Vertical Movement, Global Wind Influence, Wind Influence 1, Wind Influence Distort;
/// - 12: Secondary Texture Wind Influence, Shadow Strength, Close Shadow Strength, Remap color Min;
/// - 13: Fog Color (rgb), Remap color Max.
#[derive(Component, Clone, Copy, Debug, PartialEq)]
pub struct OpenhlGroundFog {
    /// Bevy world (m) → the HL mesh's local space (cm, UE axes, about its pivot).
    pub local_from_world: bevy_math::Mat4,
    /// The material inputs (layout above).
    pub params: [bevy_math::Vec4; 14],
}

impl Default for OpenhlGroundFog {
    fn default() -> Self {
        OpenhlGroundFog { local_from_world: bevy_math::Mat4::IDENTITY, params: [bevy_math::Vec4::ZERO; 14] }
    }
}
