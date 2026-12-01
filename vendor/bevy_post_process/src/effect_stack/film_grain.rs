//! OpenHL patch (forest-mood 2026-10-16): UE 4.27's film grain as a built-in post effect.
//!
//! UE applies grain in its tonemapper (kit `Engine/Shaders/Private/PostProcessTonemap.usf`):
//! `Grain = frac(sin(GrainUV.x + GrainUV.y * 543.31) * 493013.0)` with
//! `GrainUV = TexCoord + GrainRandomFull.xy` (a per-frame random offset), then, after the exposure
//! scale and the vignette and before the colour LUT, `LinearColor *= Grain * GrainScaleBiasJitter.x
//! + GrainScaleBiasJitter.y` where (PostProcessTonemap.cpp `GrainPostSettings`) x =
//! `GrainIntensity`, y = `1 − 0.5 · GrainIntensity`, z = `GrainJitter`. `GrainJitter` moves the
//! scene sample by up to half a texel: `SceneUV = lerp(UV, UV + (−0.5, 0.5) / Extent, (1 − Grain²) ·
//! Jitter)`. This pass runs on the exposed HDR buffer after the depth of field and before Bevy's
//! tonemapping, which is UE's placement. Client escape: `OPENHL_FILM_GRAIN` (render/postfx.rs).

use bevy_camera::Camera;
use bevy_ecs::{
    component::Component,
    query::{QueryItem, With},
    reflect::ReflectComponent,
    system::lifetimeless::Read,
};
use bevy_math::Vec2;
use bevy_reflect::{std_traits::ReflectDefault, Reflect};
use bevy_render::{
    extract_component::ExtractComponent, render_resource::ShaderType, sync_component::SyncComponent,
};

/// UE 4.27 film grain on a camera: `GrainIntensity` and `GrainJitter` as in `FPostProcessSettings`.
#[derive(Reflect, Component, Clone, Copy, Debug, PartialEq)]
#[reflect(Component, Default, Clone)]
pub struct FilmGrain {
    /// UE `GrainIntensity` (0 = none; HL's Forbidden Forest 0.1, spider bowl 0.2).
    pub intensity: f32,
    /// UE `GrainJitter` (0..1; HL's forest volumes 1): a sub-texel scene-sample jitter.
    pub jitter: f32,
}

impl Default for FilmGrain {
    fn default() -> Self {
        Self { intensity: 0.0, jitter: 0.0 }
    }
}

impl SyncComponent for FilmGrain {
    type Target = Self;
}

impl ExtractComponent for FilmGrain {
    type QueryData = Read<FilmGrain>;
    type QueryFilter = With<Camera>;
    type Out = Self;

    fn extract_component(grain: QueryItem<'_, '_, Self::QueryData>) -> Option<Self::Out> {
        // Skip the postprocessing phase entirely if the effect is negligible.
        if grain.intensity > 1e-4 || grain.jitter > 1e-4 {
            Some(*grain)
        } else {
            None
        }
    }
}

/// The on-GPU version of the [`FilmGrain`] settings (UE's `GrainScaleBiasJitter` and
/// `GrainRandomFull`).
#[derive(ShaderType, Default, Clone, Copy)]
pub struct FilmGrainUniform {
    /// `GrainIntensity`.
    pub(super) scale: f32,
    /// `1 − 0.5 · GrainIntensity`.
    pub(super) bias: f32,
    /// `GrainJitter`.
    pub(super) jitter: f32,
    pub(super) unused: u32,
    /// `GrainRandomFull.xy`: this frame's random UV offset (0..1).
    pub(super) random: Vec2,
    pub(super) unused_2: Vec2,
}

impl FilmGrainUniform {
    /// UE `GrainPostSettings` + `GrainRandomFromFrame`: `frame` seeds the per-frame offset.
    pub fn from_settings(g: &FilmGrain, frame: u32) -> Self {
        let (scale, bias, jitter) = grain_scale_bias_jitter(g.intensity, g.jitter);
        let [rx, ry] = grain_random_from_frame(frame);
        FilmGrainUniform { scale, bias, jitter, unused: 0, random: Vec2::new(rx, ry), unused_2: Vec2::ZERO }
    }
}

/// UE 4.27 `GrainPostSettings`: `(GrainIntensity, 1 − 0.5 · GrainIntensity, GrainJitter)`.
pub fn grain_scale_bias_jitter(intensity: f32, jitter: f32) -> (f32, f32, f32) {
    let i = intensity.clamp(0.0, 1.0);
    (i, 1.0 - 0.5 * i, jitter.clamp(0.0, 1.0))
}

/// A per-frame random UV offset in 0..1 (UE `GrainRandomFromFrame`: two uniform randoms seeded by
/// the frame number; the exact generator is not in the kit, any uniform hash gives the same look).
pub fn grain_random_from_frame(frame: u32) -> [f32; 2] {
    let h = |x: u32| {
        // PCG hash.
        let s = x.wrapping_mul(747_796_405).wrapping_add(2_891_336_453);
        let w = ((s >> ((s >> 28).wrapping_add(4))) ^ s).wrapping_mul(277_803_737);
        (w >> 22) ^ w
    };
    let a = h(frame);
    let b = h(a ^ 0x9E37_79B9);
    [(a >> 8) as f32 / (1u32 << 24) as f32, (b >> 8) as f32 / (1u32 << 24) as f32]
}
