//! HL's Revelio highlight (stream C, 2026-10-19): the stencil outline HL draws over every revealed
//! object, `VFX_MM_LocalStencil_Revelio_v03` with its `MI_LocalStencil_Revelio_v03_*` instances
//! (`BP_RevelioSpell` -> `MultiFX2_StencilEffect`, StencilValue 7 interactable / 6 important / 5
//! enemy). The numbers are the kit graph's and the instances' (read 2026-10-19 with
//! `niagara_probe kitmat`); the draw is in `revelio.wgsl` (two passes per mesh standing in for the
//! stencil taps: see its header). `utility::drive_revelio` decides what is revealed and when.
//!
//! `OPENHL_REVELIO_OUTLINE=0`: the glow shells instead (HL's `RevelioHidden` colour, or with
//! `OPENHL_REVELIO_HL_SKINFX=0` the older gold / blue shells).

use bevy::{
    asset::uuid_handle,
    pbr::{ExtendedMaterial, MaterialExtension},
    prelude::*,
    render::render_resource::{AsBindGroup, ShaderType},
    shader::ShaderRef,
};

const SHADER: Handle<Shader> = uuid_handle!("3c9f1e7a-5b2d-4c8e-9a61-d4f0b7e2c815");

pub type RevelioMaterial = ExtendedMaterial<StandardMaterial, RevelioExt>;

/// `MI_LocalStencil_Revelio_v03_Interactible` `OutlineColor`.
pub const OUTLINE_INTERACTIBLE: [f32; 3] = [5.0, 2.674_075, 0.146_755];
/// `MI_LocalStencil_Revelio_v03_Important` `OutlineColor` (secrets: collectibles, unlooted chests).
pub const OUTLINE_IMPORTANT: [f32; 3] = [0.781_25, 2.510_827, 10.0];
/// `MI_LocalStencil_Revelio_v03_Enemy` `OutlineColor`.
pub const OUTLINE_ENEMY: [f32; 3] = [5.0, 0.0, 0.0];
/// `OutlineRadius` (px at 1080 lines, `MF_NormalizePixelRadius`).
pub const OUTLINE_RADIUS_PX: f32 = 3.5;
/// `ColorNoise`.
pub const COLOR_NOISE: f32 = 0.520_635;
/// `VFX_MP_Revelio` defaults: `FadeRadius_Outer` 8192 cm x `FadeRadius_Hardness` 0.1 starts the
/// fade, `FadeRadius_Soften` 1, `MaxOpacity` 0.8.
pub const FADE_OUTER_M: f32 = 81.92;
pub const FADE_HARDNESS: f32 = 0.1;
pub const MAX_OPACITY: f32 = 0.8;
/// HL's textures: the opacity noise and the colour noise.
pub const NOISE_TEX: &str = "/Game/VFX/Textures/Noises/VFX_T_Noise07_D";
pub const COLOR_TEX: &str = "/Game/VFX/Textures/Noises/VFX_T_Noise_Low_Packed_D";

/// The outline's emissive gain over `OutlineColor` (before the live adaptation). The master's
/// emissive is `OutlineColor x MF_StencilAdaptationFactor` (MP_EmissiveAdaptation
/// `StencilAdaptation`), the stencil effects' display-referred path: its debug colour is divided
/// by `EyeAdaptation` outright (kit graph `Divide_0`), so the colour reaches the screen as authored.
/// Until 2026-10-20 the particle VFX's display gain (0.25, `MF_EmissiveAdaptation`'s calibration)
/// was applied on top: the outline drew at a quarter of HL's brightness and read as missing in the
/// RC47 captures (render-160 `rv_16` / `rv_30`: faint 2 px gold / blue edges only). Default 1;
/// `OPENHL_REVELIO_GAIN=<x>` overrides (0.25 = the pre-2026-10-20 look).
pub fn stencil_gain() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_REVELIO_GAIN").ok().and_then(|x| x.trim().parse::<f32>().ok()).filter(|g| g.is_finite() && *g > 0.0).unwrap_or(1.0))
}

/// `OPENHL_REVELIO_OUTLINE=0`: no stencil outline (the glow shells, see the module doc).
pub fn outline_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_REVELIO_OUTLINE").is_ok_and(|v| v.trim() == "0"))
}

#[derive(Clone, Copy, Debug, Default, ShaderType)]
pub struct RevelioParams {
    /// rgb `OutlineColor` x the display gain, a `FXMaterialStrength`.
    pub color: Vec4,
    /// x mode (0 inside, 1 outside), y outline radius px, z time s, w min(distance fade, MaxOpacity).
    pub misc: Vec4,
    /// xyz object centre (world), w `ColorNoise`.
    pub obj: Vec4,
}

#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
pub struct RevelioExt {
    #[uniform(100)]
    pub p: RevelioParams,
    #[texture(101)]
    #[sampler(102)]
    pub noise: Option<Handle<Image>>,
    #[texture(103)]
    #[sampler(104)]
    pub color: Option<Handle<Image>>,
}

impl MaterialExtension for RevelioExt {
    fn vertex_shader() -> ShaderRef {
        ShaderRef::Handle(SHADER)
    }
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Handle(SHADER)
    }
}

/// The material for one pass: `outside` = the pushed back faces (mode 1), else the mesh's own
/// front faces (mode 0). Premultiplied translucency, no shadows, no lighting.
pub fn material(outside: bool, p: RevelioParams, noise: Option<Handle<Image>>, color: Option<Handle<Image>>) -> RevelioMaterial {
    ExtendedMaterial {
        base: StandardMaterial {
            base_color: Color::WHITE,
            unlit: true,
            alpha_mode: AlphaMode::Premultiplied,
            // Inside: on the object's own surface; outside: behind it.
            depth_bias: if outside { 0.0 } else { 24.0 },
            cull_mode: Some(if outside { bevy::render::render_resource::Face::Front } else { bevy::render::render_resource::Face::Back }),
            ..default()
        },
        extension: RevelioExt { p: RevelioParams { misc: Vec4::new(if outside { 1.0 } else { 0.0 }, p.misc.y, p.misc.z, p.misc.w), ..p }, noise, color },
    }
}

/// HL's distance fade for an object `dist_m` from the camera: 1 up to 8.2 m, falling linearly to 0
/// at 82 m (`RemapValueRange(ObjectDistance, Outer x Hardness, Outer)`, `^Soften`).
pub fn distance_fade(dist_m: f32) -> f32 {
    let lo = FADE_OUTER_M * FADE_HARDNESS.min(0.99999);
    (1.0 - ((dist_m - lo) / (FADE_OUTER_M - lo)).clamp(0.0, 1.0)).powf(1.0)
}

/// The parameters for an object at `centre`, `dist_m` from the camera, `strength` its
/// `FXMaterialStrength`, `important` for HL's blue instance; `gain` the display gain x adaptation;
/// `lines` the viewport height (the outline radius is in 1080p pixels).
pub fn params(centre: Vec3, dist_m: f32, strength: f32, important: bool, gain: f32, time: f32, lines: f32) -> RevelioParams {
    let fade = distance_fade(dist_m);
    let c = Vec3::from_array(if important { OUTLINE_IMPORTANT } else { OUTLINE_INTERACTIBLE }) * gain;
    let radius = OUTLINE_RADIUS_PX * fade * (lines / 1080.0).max(0.25);
    RevelioParams { color: c.extend(strength.clamp(0.0, 1.0)), misc: Vec4::new(0.0, radius, time, fade.min(MAX_OPACITY)), obj: centre.extend(COLOR_NOISE) }
}

pub(super) fn build(app: &mut App) {
    if let Err(e) = app.world_mut().resource_mut::<Assets<Shader>>().insert(&SHADER, Shader::from_wgsl(include_str!("revelio.wgsl"), "openhl/spellvfx/revelio.wgsl")) {
        error!("revelio: could not register the shader: {e}");
    }
    app.add_plugins(MaterialPlugin::<RevelioMaterial>::default());
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The kit instances' colours and the collection's fades: full strength near, gone at 82 m,
    /// capped at MaxOpacity; the radius shrinks with the fade and scales with the resolution.
    #[test]
    fn params_follow_the_kit() {
        assert_eq!(distance_fade(2.0), 1.0);
        assert_eq!(distance_fade(8.0), 1.0);
        assert!((distance_fade((8.192 + 81.92) / 2.0) - 0.5).abs() < 1e-3);
        assert_eq!(distance_fade(90.0), 0.0);
        let p = params(Vec3::ONE, 3.0, 1.0, false, 0.25, 1.0, 1080.0);
        assert_eq!(p.color.truncate(), Vec3::from_array(OUTLINE_INTERACTIBLE) * 0.25);
        assert_eq!(p.misc.w, MAX_OPACITY);
        assert!((p.misc.y - OUTLINE_RADIUS_PX).abs() < 1e-6);
        assert!((params(Vec3::ONE, 3.0, 1.0, false, 0.25, 1.0, 2160.0).misc.y - 7.0).abs() < 1e-5);
        let far = params(Vec3::ONE, 60.0, 1.0, true, 0.25, 1.0, 1080.0);
        assert_eq!(far.color.truncate(), Vec3::from_array(OUTLINE_IMPORTANT) * 0.25);
        assert!(far.misc.y < OUTLINE_RADIUS_PX && far.misc.w < MAX_OPACITY);
        assert_eq!(params(Vec3::ONE, 3.0, 4.0, false, 0.25, 1.0, 1080.0).color.w, 1.0);
        // The two passes: inside culls back faces on the surface, outside culls front faces.
        let inside = material(false, p, None, None);
        let outside = material(true, p, None, None);
        assert_eq!(inside.extension.p.misc.x, 0.0);
        assert_eq!(outside.extension.p.misc.x, 1.0);
        assert_eq!(inside.base.cull_mode, Some(bevy::render::render_resource::Face::Back));
        assert_eq!(outside.base.cull_mode, Some(bevy::render::render_resource::Face::Front));
        assert_eq!(inside.base.alpha_mode, AlphaMode::Premultiplied);
    }
}
