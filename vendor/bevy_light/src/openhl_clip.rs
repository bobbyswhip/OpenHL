//! OpenHL patch: HL's light clipping (LightClippingProvider fixtures): a point / spot light only
//! reaches the half-spaces of its clip planes and the inside (or outside) of its clip box.
//! Set by the client (`render::lightclip`); read by bevy_pbr's clustered lighting and
//! volumetric fog through flag bit 23 + a slot in flag bits 16..22.

use bevy_ecs::component::Component;
use bevy_math::{Quat, Vec3, Vec4};

/// Planes the shader evaluates per light.
pub const OPENHL_LIGHT_CLIP_PLANES: usize = 8;

/// Kept where `dot(plane.xyz, p) >= plane.w` (world space), fading over `fades[i]` metres
/// beyond (0 = hard); `box_mode` 0 = no box, 1 = keep inside, 2 = keep outside.
#[derive(Component, Clone, Copy, Debug, PartialEq)]
pub struct OpenhlLightClip {
    pub planes: [Vec4; OPENHL_LIGHT_CLIP_PLANES],
    pub fades: [f32; OPENHL_LIGHT_CLIP_PLANES],
    pub plane_count: u32,
    pub box_center: Vec3,
    pub box_rotation: Quat,
    pub box_half: Vec3,
    pub box_mode: u32,
}

impl Default for OpenhlLightClip {
    fn default() -> Self {
        OpenhlLightClip {
            planes: [Vec4::ZERO; OPENHL_LIGHT_CLIP_PLANES],
            fades: [0.0; OPENHL_LIGHT_CLIP_PLANES],
            plane_count: 0,
            box_center: Vec3::ZERO,
            box_rotation: Quat::IDENTITY,
            box_half: Vec3::ZERO,
            box_mode: 0,
        }
    }
}
