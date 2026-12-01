// OpenHL avatar material (crates/client/src/appearance/material.rs).
//
// Extends the StandardMaterial hlmaterial built for the piece (normal map, packed
// roughness/AO, alpha mode, character shading tweaks) and replaces its albedo
// with HL's per-character composite, computed live so the creator can change any
// input without a re-bake. One shader, four modes (params.mode):
//
// 1 SKIN  (MF_Skin): skin diffuse x tint, then the head's layers in HL's order:
//         freckle and complexion "multiply" layers (base * 4 * lerp(0.25, diffuse,
//         mask), mask = region.B * clamp(grow.G + 2 * amount - 1) * opacity),
//         painted eyebrows and hair cap (lerp(colour A, colour B, mix) over the
//         coverage), the feature (scar/mole) multiply layer, then makeup
//         (lip / blush / eyeshadow / eyeliner lerped in by the makeup mask's RGBA).
//         Arms use the same mode with only the skin texture.
// 2 HAIR  (MM_HairSheet): DAO mask (R dye, G alpha, B AO) + THV (R root->tip,
//         B strand value): lerp(root, tip) * value variation, dye, AO.
// 3 EYE   (MM_Eye): sclera + iris pattern (R pattern, B colour A->B) at the UV
//         centre, limbal ring.
// 4 CLOTH (MM_ClothSwatch): ID texture (two 4-bit region ids per texel) +
//         ID_Blend; per region a tileable swatch (UV rotate/scale/bias) whose
//         detail is overlaid (gamma-aware, pivot 0.5^2.2) on the region's tint
//         lerp(low, high, swatch alpha)^2.2; then the garment's own grey base
//         texture overlaid on top with HL's desaturation (MF_Cloth_DiffuseOverlay).
//
// WP-D character shading (docs/research/render-gap-analysis.md §2.2), each behind a feature bit
// (`av.features`, material.rs `FX_*`, env toggles there):
// - HAIR: strand tangents from the THV root->tip gradient (cotangent frame, no mesh tangents
//   needed) driving Bevy's anisotropic GGX (primary R lobe, across the strands) plus a shifted
//   Kajiya-Kay secondary (TRT) lobe in the hair colour and a forward-scatter backlight; opacity
//   is HL's DitherTemporalAA (dithered threshold resolved by TAA) instead of a hard 0.4 clip,
//   in the prepass/shadow pass too (this file is also the prepass shader, so depth, shadows
//   and colour always agree on which hair texels exist).
// - EYE: MF_Eye_Refraction (view ray refracted at the cornea onto the recessed iris plane) and
//   the EyeBxDF iris caustic for the sun.
// - SKIN: pre-integrated (Penner) style wrapped diffuse per channel by curvature, T_Base_SSP
//   colours, for the sun.
// - CLOTH: UE ClothBxDF sheen (`cloth_sheen`, WP-A's hlmaterial/cloth_lib.wgsl, appended to
//   this source at registration) by the regions' Fuzz.

#ifdef PREPASS_PIPELINE
#import bevy_pbr::{
    prepass_io::{VertexOutput, FragmentOutput},
    pbr_prepass_functions,
    pbr_bindings,
    pbr_types,
    pbr_functions,
    pbr_functions::SampleBias,
    mesh_view_bindings::view,
}
#ifdef BINDLESS
#import bevy_pbr::pbr_bindings::material_indices
#endif
#else
#import bevy_pbr::{
    pbr_fragment::pbr_input_from_standard_material,
    pbr_functions::alpha_discard,
    forward_io::{VertexOutput, FragmentOutput},
    pbr_functions::{apply_pbr_lighting, main_pass_post_lighting_processing},
    pbr_types::PbrInput,
    lighting,
    mesh_view_bindings as view_bindings,
    mesh_view_bindings::view,
    mesh_view_types::DIRECTIONAL_LIGHT_FLAGS_SHADOWS_ENABLED_BIT,
    mesh_types::MESH_FLAGS_SHADOW_RECEIVER_BIT,
    mesh_functions,
    shadows,
}
#endif

#ifdef BINDLESS
#import bevy_render::bindless::{bindless_samplers_filtering, bindless_textures_2d}
#import bevy_pbr::mesh_bindings::mesh
#endif

struct AvatarParams {
    mode: u32,
    flags: u32,
    features: u32,
    debug: u32,
    colors: array<vec4<f32>, 12>,
    scalars: array<vec4<f32>, 4>,
    // CLOTH, per region 0..15: x = swatch slot (-1 = none), y = overlay opacity,
    // z = Base_SROD_Modifier.a (how much the grey base texture shows), w = unused.
    region: array<vec4<f32>, 16>,
    mrab: array<vec4<f32>, 16>,
    tint_lo: array<vec4<f32>, 16>,
    tint_hi: array<vec4<f32>, 16>,
    uv_rs: array<vec4<f32>, 16>,
    uv_bias: array<vec4<f32>, 16>,
    // SKIN: [0] = profile FalloffColor rgb, Detail Amount; [1] = Detail Scale (material.rs `skin`).
    skin: array<vec4<f32>, 2>,
    // SKIN wrinkle maps (appearance/wrinkle.rs): mask texture j's region weights in xyz;
    // [0].w = WrinkleMapOffset, [1].w > 0 = any weight non-zero.
    wrinkle: array<vec4<f32>, 12>,
    // SkinFX layer (material.rs `AvatarParams::skinfx`, spellvfx/skinfx.rs).
    skinfx: array<vec4<f32>, 8>,
}

// Bindless (material.rs `AvatarExt`): params in a per-slab storage array, textures in the shared
// bindless arrays; without binding arrays, a uniform at 50 and textures at 51..71 (sampler 72).
// `av` (params) and `ai` (texture indices) are loaded once per fragment by `load_material`.
var<private> av: AvatarParams;

#ifdef BINDLESS

struct AvatarIndices {
    params: u32,
    t0: u32,
    t1: u32,
    t2: u32,
    t3: u32,
    t4: u32,
    t5: u32,
    t6: u32,
    t7: u32,
    t8: u32,
    t9: u32,
    t10: u32,
    t11: u32,
    t12: u32,
    t13: u32,
    t14: u32,
    t15: u32,
    t16: u32,
    t17: u32,
    t18: u32,
    t19: u32,
    t20: u32,
    s0: u32,
    fx0: u32,
    fx1: u32,
    fx2: u32,
    fx3: u32,
    w0: u32,
    w1: u32,
    w2: u32,
    w3: u32,
    w4: u32,
    w5: u32,
    w6: u32,
    w7: u32,
    w8: u32,
    w9: u32,
    w10: u32,
    w11: u32,
    w12: u32,
    w13: u32,
    w14: u32,
    w15: u32,
    w16: u32,
    w17: u32,
    w18: u32,
    w19: u32,
}
@group(#{MATERIAL_BIND_GROUP}) @binding(100) var<storage> avatar_indices: array<AvatarIndices>;
@group(#{MATERIAL_BIND_GROUP}) @binding(101) var<storage> avatar_array: array<AvatarParams>;
var<private> ai: AvatarIndices;

fn load_material(instance: u32) {
    let slot = mesh[instance].material_and_lightmap_bind_group_slot & 0xffffu;
    ai = avatar_indices[slot];
    av = avatar_array[ai.params];
}

fn tix(k: u32) -> u32 {
    switch k {
        case 0u: { return ai.t0; }
        case 1u: { return ai.t1; }
        case 2u: { return ai.t2; }
        case 3u: { return ai.t3; }
        case 4u: { return ai.t4; }
        case 5u: { return ai.t5; }
        case 6u: { return ai.t6; }
        case 7u: { return ai.t7; }
        case 8u: { return ai.t8; }
        case 9u: { return ai.t9; }
        case 10u: { return ai.t10; }
        case 11u: { return ai.t11; }
        case 12u: { return ai.t12; }
        case 13u: { return ai.t13; }
        case 14u: { return ai.t14; }
        case 15u: { return ai.t15; }
        case 16u: { return ai.t16; }
        case 17u: { return ai.t17; }
        case 18u: { return ai.t18; }
        case 19u: { return ai.t19; }
        default: { return ai.t20; }
    }
}

fn ts(k: u32, uv: vec2<f32>) -> vec4<f32> {
    return textureSample(bindless_textures_2d[tix(k)], bindless_samplers_filtering[ai.s0], uv);
}

fn tsg(k: u32, uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>) -> vec4<f32> {
    return textureSampleGrad(bindless_textures_2d[tix(k)], bindless_samplers_filtering[ai.s0], uv, dx, dy);
}

fn tdim0() -> vec2<u32> {
    return textureDimensions(bindless_textures_2d[ai.t0], 0);
}

// The skin's wrinkle set (w0..w19, material.rs F_WRINKLE), explicit gradients.
fn twix(k: u32) -> u32 {
    switch k {
        case 0u: { return ai.w0; }
        case 1u: { return ai.w1; }
        case 2u: { return ai.w2; }
        case 3u: { return ai.w3; }
        case 4u: { return ai.w4; }
        case 5u: { return ai.w5; }
        case 6u: { return ai.w6; }
        case 7u: { return ai.w7; }
        case 8u: { return ai.w8; }
        case 9u: { return ai.w9; }
        case 10u: { return ai.w10; }
        case 11u: { return ai.w11; }
        case 12u: { return ai.w12; }
        case 13u: { return ai.w13; }
        case 14u: { return ai.w14; }
        case 15u: { return ai.w15; }
        case 16u: { return ai.w16; }
        case 17u: { return ai.w17; }
        case 18u: { return ai.w18; }
        default: { return ai.w19; }
    }
}

fn tw(k: u32, uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>) -> vec4<f32> {
    return textureSampleGrad(bindless_textures_2d[twix(k)], bindless_samplers_filtering[ai.s0], uv, dx, dy);
}

// Slot 1 at an explicit mip (any control flow).
fn tsl1(uv: vec2<f32>, lod: f32) -> vec4<f32> {
    return textureSampleLevel(bindless_textures_2d[ai.t1], bindless_samplers_filtering[ai.s0], uv, lod);
}

fn tdim1() -> vec2<u32> {
    return textureDimensions(bindless_textures_2d[ai.t1], 0);
}

fn tload0(px: vec2<i32>) -> vec4<f32> {
    return textureLoad(bindless_textures_2d[ai.t0], px, 0);
}
#else
@group(#{MATERIAL_BIND_GROUP}) @binding(50) var<uniform> av_uniform: AvatarParams;
@group(#{MATERIAL_BIND_GROUP}) @binding(51) var t0: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(52) var t1: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(53) var t2: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(54) var t3: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(55) var t4: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(56) var t5: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(57) var t6: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(58) var t7: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(59) var t8: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(60) var t9: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(61) var t10: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(62) var t11: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(63) var t12: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(64) var t13: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(65) var t14: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(66) var t15: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(67) var t16: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(68) var t17: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(69) var t18: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(70) var t19: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(71) var t20: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(72) var s0: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(73) var fx0: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(74) var fx1: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(75) var fx2: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(76) var fx3: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(77) var w0: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(78) var w1: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(79) var w2: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(80) var w3: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(81) var w4: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(82) var w5: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(83) var w6: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(84) var w7: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(85) var w8: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(86) var w9: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(87) var w10: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(88) var w11: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(89) var w12: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(90) var w13: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(91) var w14: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(92) var w15: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(93) var w16: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(94) var w17: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(95) var w18: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(96) var w19: texture_2d<f32>;

fn load_material(instance: u32) {
    av = av_uniform;
}

// `k` is a literal at every call site: uniform control flow for the implicit-derivative samples.
fn ts(k: u32, uv: vec2<f32>) -> vec4<f32> {
    switch k {
        case 0u: { return textureSample(t0, s0, uv); }
        case 1u: { return textureSample(t1, s0, uv); }
        case 2u: { return textureSample(t2, s0, uv); }
        case 3u: { return textureSample(t3, s0, uv); }
        case 4u: { return textureSample(t4, s0, uv); }
        case 5u: { return textureSample(t5, s0, uv); }
        case 6u: { return textureSample(t6, s0, uv); }
        case 7u: { return textureSample(t7, s0, uv); }
        case 8u: { return textureSample(t8, s0, uv); }
        case 9u: { return textureSample(t9, s0, uv); }
        case 10u: { return textureSample(t10, s0, uv); }
        case 11u: { return textureSample(t11, s0, uv); }
        case 12u: { return textureSample(t12, s0, uv); }
        case 13u: { return textureSample(t13, s0, uv); }
        case 14u: { return textureSample(t14, s0, uv); }
        case 15u: { return textureSample(t15, s0, uv); }
        case 16u: { return textureSample(t16, s0, uv); }
        case 17u: { return textureSample(t17, s0, uv); }
        case 18u: { return textureSample(t18, s0, uv); }
        case 19u: { return textureSample(t19, s0, uv); }
        default: { return textureSample(t20, s0, uv); }
    }
}

fn tsg(k: u32, uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>) -> vec4<f32> {
    switch k {
        case 0u: { return textureSampleGrad(t0, s0, uv, dx, dy); }
        case 1u: { return textureSampleGrad(t1, s0, uv, dx, dy); }
        case 2u: { return textureSampleGrad(t2, s0, uv, dx, dy); }
        case 3u: { return textureSampleGrad(t3, s0, uv, dx, dy); }
        case 4u: { return textureSampleGrad(t4, s0, uv, dx, dy); }
        case 5u: { return textureSampleGrad(t5, s0, uv, dx, dy); }
        case 6u: { return textureSampleGrad(t6, s0, uv, dx, dy); }
        case 7u: { return textureSampleGrad(t7, s0, uv, dx, dy); }
        case 8u: { return textureSampleGrad(t8, s0, uv, dx, dy); }
        case 9u: { return textureSampleGrad(t9, s0, uv, dx, dy); }
        case 10u: { return textureSampleGrad(t10, s0, uv, dx, dy); }
        case 11u: { return textureSampleGrad(t11, s0, uv, dx, dy); }
        case 12u: { return textureSampleGrad(t12, s0, uv, dx, dy); }
        case 13u: { return textureSampleGrad(t13, s0, uv, dx, dy); }
        case 14u: { return textureSampleGrad(t14, s0, uv, dx, dy); }
        case 15u: { return textureSampleGrad(t15, s0, uv, dx, dy); }
        case 16u: { return textureSampleGrad(t16, s0, uv, dx, dy); }
        case 17u: { return textureSampleGrad(t17, s0, uv, dx, dy); }
        case 18u: { return textureSampleGrad(t18, s0, uv, dx, dy); }
        case 19u: { return textureSampleGrad(t19, s0, uv, dx, dy); }
        default: { return textureSampleGrad(t20, s0, uv, dx, dy); }
    }
}

fn tdim0() -> vec2<u32> {
    return textureDimensions(t0, 0);
}

fn tw(k: u32, uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>) -> vec4<f32> {
    switch k {
        case 0u: { return textureSampleGrad(w0, s0, uv, dx, dy); }
        case 1u: { return textureSampleGrad(w1, s0, uv, dx, dy); }
        case 2u: { return textureSampleGrad(w2, s0, uv, dx, dy); }
        case 3u: { return textureSampleGrad(w3, s0, uv, dx, dy); }
        case 4u: { return textureSampleGrad(w4, s0, uv, dx, dy); }
        case 5u: { return textureSampleGrad(w5, s0, uv, dx, dy); }
        case 6u: { return textureSampleGrad(w6, s0, uv, dx, dy); }
        case 7u: { return textureSampleGrad(w7, s0, uv, dx, dy); }
        case 8u: { return textureSampleGrad(w8, s0, uv, dx, dy); }
        case 9u: { return textureSampleGrad(w9, s0, uv, dx, dy); }
        case 10u: { return textureSampleGrad(w10, s0, uv, dx, dy); }
        case 11u: { return textureSampleGrad(w11, s0, uv, dx, dy); }
        case 12u: { return textureSampleGrad(w12, s0, uv, dx, dy); }
        case 13u: { return textureSampleGrad(w13, s0, uv, dx, dy); }
        case 14u: { return textureSampleGrad(w14, s0, uv, dx, dy); }
        case 15u: { return textureSampleGrad(w15, s0, uv, dx, dy); }
        case 16u: { return textureSampleGrad(w16, s0, uv, dx, dy); }
        case 17u: { return textureSampleGrad(w17, s0, uv, dx, dy); }
        case 18u: { return textureSampleGrad(w18, s0, uv, dx, dy); }
        default: { return textureSampleGrad(w19, s0, uv, dx, dy); }
    }
}

fn tsl1(uv: vec2<f32>, lod: f32) -> vec4<f32> {
    return textureSampleLevel(t1, s0, uv, lod);
}

fn tdim1() -> vec2<u32> {
    return textureDimensions(t1, 0);
}

fn tload0(px: vec2<i32>) -> vec4<f32> {
    return textureLoad(t0, px, 0);
}
#endif

const MODE_SKIN: u32 = 1u;
const MODE_HAIR: u32 = 2u;
const MODE_EYE: u32 = 3u;
const MODE_CLOTH: u32 = 4u;

// SKIN flags: which layer textures are bound.
const F_HAIRCAP: u32 = 1u;
const F_BROWS: u32 = 2u;
const F_FRECKLE: u32 = 4u;
const F_COMPLEXION: u32 = 8u;
const F_FEATURE: u32 = 16u;
const F_MAKEUP: u32 = 32u;
const F_FEATURE_DIFFUSE: u32 = 64u;
// SKIN: raw `Skin SRXO` at t10; MF_Skin's detail set (t11 normal, t12 roughness, t13 pore mask).
const F_SRXO: u32 = 128u;
const F_DETAIL: u32 = 256u;
// SKIN: MF_WrinkleMap's set at w0..w19 (Comp_1..4, Comp_Cavity_1..4, 12 region masks).
const F_WRINKLE: u32 = 512u;
// HAIR: THV bound.
const F_THV: u32 = 1u;
// EYE: iris pattern bound.
const F_IRIS: u32 = 1u;

// WP-D feature bits (av.features; material.rs FX_*).
const FX_HAIR_ANISO: u32 = 1u;
const FX_HAIR_DITHER: u32 = 2u;
const FX_HAIR_KK: u32 = 4u;
const FX_EYE_REFRACT: u32 = 8u;
const FX_EYE_CAUSTIC: u32 = 16u;
const FX_SKIN_SSS: u32 = 32u;
const FX_CLOTH_SHEEN: u32 = 64u;
const FX_EYE_RING: u32 = 128u;
const FX_EYE_WET: u32 = 256u;
const FX_EYE_IRIS_OLD: u32 = 512u;
const FX_SUN_NO_ATMO: u32 = 1024u;
// OPENHL_HAIR_HL_SCATTER=0: hair's diffuse albedo is the fibre colour itself (pre-RC45-fix).
const FX_HAIR_LINEAR_ALBEDO: u32 = 2048u;
// OPENHL_HAIR_HL_BASECOLOR=0: RC45's hair colour (no MM_HairSheet brightness curve, its own value
// variation) and RC45's TRT lobe (fibre colour, 0.35 weight): the lime player hair "glowed".
const FX_HAIR_RC45: u32 = 4096u;
// OPENHL_MAKEUP_ALPHA=0: the makeup mask ignores the makeup colours' alpha (RC45: white patches).
const FX_MAKEUP_NO_ALPHA: u32 = 8192u;
// Character-look pass (material.rs FX_SKIN_*): MF_Skin's SRXO surface, its pore detail normal, and
// subsurface scattering for every light.
const FX_SKIN_HL_SURFACE: u32 = 16384u;
const FX_SKIN_DETAIL_N: u32 = 32768u;
const FX_SKIN_SSS_ALL: u32 = 65536u;
const FX_SKIN_WRINKLE: u32 = 131072u;
// OPENHL_HAIR_HL_PARAMS=0: no EdgeMaskMin card fade, no Dye Roughness (material.rs FX_HAIR_HL_PARAMS).
const FX_HAIR_HL_PARAMS: u32 = 262144u;

const PI_AV: f32 = 3.141592653589793;

fn fx(f: u32) -> bool {
    return (av.features & f) != 0u;
}

// Hair opacity (MM_HairSheet: DAO green through MF_DitherTemporalAA_PHX). With TAA (the view
// has a motion-vector prepass) the clip threshold is jittered per pixel and per frame
// (interleaved gradient noise, offset by the TAA jitter so it changes every frame and is
// identical in the prepass and the main pass), so TAA resolves soft strand edges; the solid
// core (alpha > 0.7) never drops out. Otherwise (shadow maps, no TAA) the hard 0.4 clip.
// `view` is binding 0 in both the prepass and the main pass layouts.
fn hair_keep(alpha: f32, frag: vec2<f32>) -> bool {
#ifdef MOTION_VECTOR_PREPASS
    if fx(FX_HAIR_DITHER) {
        let j = view.clip_from_view[2].xy;
        let seed = fract((j.x * 7.13 + j.y * 3.71) * 16384.0);
        let ign = fract(52.9829189 * fract(dot(frag, vec2<f32>(0.06711056, 0.00583715))));
        let n = fract(ign + seed);
        return alpha >= 0.4 + (n - 0.5) * 0.6;
    }
#endif
    return alpha >= 0.4;
}

// 0.5 ^ 2.2: the neutral value of HL's gamma-aware overlays.
const PIVOT: f32 = 0.21764;

// SKIN: how much painted hair (cap + brows) covers this texel; it gets hair's
// rougher, dimmer specular instead of skin's.
var<private> painted_hair: f32 = 0.0;
// SKIN: the subsurface profile's opacity (MF_Skin: lerp(Skin Scatter Min, Max, SRXO.B)); 1 without
// the SRXO surface (the pre-2026-10-27 strength).
var<private> skin_scatter: f32 = 1.0;
// SKIN: MF_WrinkleMap's diffuse multiplier (1 = no expression).
var<private> skin_cavity: vec3<f32> = vec3<f32>(1.0);

fn has(f: u32) -> bool {
    return (av.flags & f) != 0u;
}

// HL MF_SkinMult_LayerControl with the grow map on (MF_GrowControl output 0).
fn mult_layer(base: vec3<f32>, diffuse: vec3<f32>, msk: vec4<f32>, amount: f32, opacity: f32) -> vec3<f32> {
    let grow = clamp(msk.g + 2.0 * amount - 1.0, 0.0, 1.0);
    let a = clamp(grow * msk.b * opacity, 0.0, 1.0);
    return base * 4.0 * mix(vec3<f32>(0.25), diffuse, a);
}

// HL's gamma-aware overlay (MF_Blend_Overlay / MF_Cloth_DiffuseOverlay, sRGB mode).
fn overlay_g(base: vec3<f32>, blend: vec3<f32>) -> vec3<f32> {
    let lo = blend * base / PIVOT;
    let hi = vec3<f32>(1.0) - (vec3<f32>(1.0) - base) * (vec3<f32>(1.0) - blend) / (1.0 - PIVOT);
    return select(lo, hi, base > vec3<f32>(PIVOT));
}

fn skin(uv: vec2<f32>) -> vec3<f32> {
    var c = ts(0u, uv).rgb * av.colors[0].rgb;
    let s0v = av.scalars[0];
    let s1v = av.scalars[1];
    if has(F_FRECKLE) {
        // (MF_Skin has no tiling input: "Freckle Tiling" in some presets is unused.)
        c = mult_layer(c, ts(3u, uv).rgb, ts(4u, uv), s0v.x, s0v.y);
    }
    if has(F_COMPLEXION) {
        c = mult_layer(c, ts(5u, uv).rgb, ts(6u, uv), s0v.z, s0v.w);
    }
    if has(F_BROWS) {
        let m = ts(2u, uv);
        c = mix(c, mix(av.colors[3].rgb, av.colors[4].rgb, m.r), clamp(m.g, 0.0, 1.0));
        painted_hair = max(painted_hair, clamp(m.g, 0.0, 1.0));
    }
    if has(F_HAIRCAP) {
        // Same layout as the brow mask (checked on the exported masks): G coverage, R colour mix.
        let m = ts(1u, uv);
        c = mix(c, mix(av.colors[1].rgb, av.colors[2].rgb, m.r), clamp(m.g, 0.0, 1.0));
        painted_hair = max(painted_hair, clamp(m.g, 0.0, 1.0));
    }
    if has(F_FEATURE) {
        // Scars / moles: the diffuse multiply layer (scars 01-03), then the
        // mask-tinted colour (Feature Color A -> B by mask R) over coverage G.
        let m = ts(8u, uv);
        let a = clamp(m.g * s1v.y, 0.0, 1.0);
        let fd = ts(7u, uv).rgb;
        if has(F_FEATURE_DIFFUSE) {
            c = c * 4.0 * mix(vec3<f32>(0.25), fd, a);
        }
        c = mix(c, c * mix(av.colors[9].rgb, av.colors[10].rgb, m.r) * 2.0, clamp(a * s1v.w, 0.0, 1.0));
    }
    if has(F_MAKEUP) {
        var m = clamp(ts(9u, uv) * s1v.x, vec4<f32>(0.0), vec4<f32>(1.0));
        if !fx(FX_MAKEUP_NO_ALPHA) {
            // MF_Skin (kit graph): the mask is multiplied by AppendMany(Lip.a, Blush.a, Eyeshadow.a,
            // Eyeliner.a) x Makeup Opacity before MF_Skin_MakeupBlend. HL's "no makeup" presets are
            // white with alpha 0 (DA_MakeupBlushFemaleColor001...): ignoring the alpha painted a
            // face-marking's makeup mask (Makeup03) white under the eyes (render-157 face_me).
            m = m * vec4<f32>(av.colors[5].a, av.colors[6].a, av.colors[7].a, av.colors[8].a);
        }
        c = mix(c, av.colors[5].rgb, m.r);
        c = mix(c, av.colors[6].rgb, m.g);
        c = mix(c, av.colors[7].rgb, m.b);
        c = mix(c, av.colors[8].rgb, m.a);
    }
    return c;
}

// Filled by hair(): the THV per-strand value (breaks up the secondary highlight per strand).
var<private> hair_value: f32 = 0.5;
// The hair fibre colour (MM_HairSheet BaseColor, clamped 0.001..0.999 as its graph): the TRT /
// backlight tint in hair_extra, while the surface's diffuse albedo is MSM_Hair's scatter term.
var<private> hair_fibre: vec3<f32> = vec3<f32>(0.0);
// MM_HairSheet `Desaturation_0`: the luminance of the colour x lerp(1, lerp(0.6, 1.4, THV value),
// Value Variation), clamped 0.001..0.999; drives the graph's brightness curve and its Metallic (Scatter).
var<private> hair_lum: f32 = 0.5;

// MM_HairSheet's opacity edge mask (not `SimpleHair`; High quality): cards seen edge-on fade
// toward the THV edge channel, opacity x clamp(lerp(THV.G, 1, lerp(EdgeMaskMin, 1, |V.N_vertex|^2))).
// `nv2` = |V.N_vertex|^2 (1 = no fade, where the pass has no vertex normal: shadow maps).
fn hair_edge(uv: vec2<f32>, nv2: f32) -> f32 {
    let emin = av.scalars[0].w;
    if !fx(FX_HAIR_HL_PARAMS) || !has(F_THV) || emin >= 1.0 {
        return 1.0;
    }
    return clamp(mix(ts(1u, uv).g, 1.0, mix(emin, 1.0, nv2)), 0.0, 1.0);
}

// Returns rgb + alpha (DAO green).
fn hair(uv: vec2<f32>) -> vec4<f32> {
    let dao = ts(0u, uv);
    var t = 0.5;
    var v = 1.0;
    if has(F_THV) {
        let thv = ts(1u, uv);
        t = thv.r;
        v = thv.b;
    }
    hair_value = v;
    var o = dao.b;
    if dao.g < 0.5 {
        // Cut-out texels: plain hair colour (no dark fringes through filtering), as hlmaterial's bake.
        o = 1.0;
        v = 1.0;
    }
    let p = av.scalars[0];
    var c = mix(av.colors[0].rgb, av.colors[1].rgb, t);
    if fx(FX_HAIR_RC45) {
        c *= 1.0 - p.y * (1.0 - v) * 0.5;
        c = mix(c, av.colors[2].rgb, dao.r * p.x);
        hair_lum = dot(clamp(c, vec3<f32>(0.001), vec3<f32>(0.999)), vec3<f32>(0.3, 0.59, 0.11));
    } else {
        // MM_HairSheet (kit graph): the dye over root->tip first (LinearInterpolate_48), then the
        // THV value variation: lerp(1, lerp(0.2, 1.8, v), Value Variation) on the colour (Clamp_14)
        // and lerp(1, lerp(0.6, 1.4, v), Value Variation) for the luminance (Clamp_1 -> Desaturation_0).
        c = mix(c, av.colors[2].rgb, dao.r * p.x);
        hair_lum = dot(clamp(c * mix(1.0, mix(0.6, 1.4, v), p.y), vec3<f32>(0.001), vec3<f32>(0.999)), vec3<f32>(0.3, 0.59, 0.11));
        c = clamp(c * mix(1.0, mix(0.2, 1.8, v), p.y), vec3<f32>(0.001), vec3<f32>(0.999));
    }
    return vec4<f32>(c * o, dao.g);
}

// Filled by eye(): how much of this texel is iris (for the caustic).
var<private> iris_mask: f32 = 0.0;

// `iuv`: where the view ray, refracted at the cornea, meets the iris plane (== uv without
// refraction). The sclera and the limbal ring stay on the surface (uv); the iris pattern and
// the iris/sclera boundary as seen through the cornea use iuv.
fn eye(uv: vec2<f32>, iuv: vec2<f32>) -> vec3<f32> {
    let p = av.scalars[0];
    var c = ts(0u, uv).rgb * p.x;
    let r = 0.11 * p.y;
    let d = length(uv - vec2<f32>(0.5));
    let di = length(iuv - vec2<f32>(0.5));
    // Sampled outside the branch: implicit-derivative sampling needs uniform control flow.
    let i = ts(1u, pupil_uv(vec2<f32>(0.5) + (iuv - vec2<f32>(0.5)) * 0.5 / r));
    if has(F_IRIS) && min(d, di) < r * 1.05 {
        // MM_Eye (`Use Iris Color`): Iris Diffuse.rgb x lerp(lerp(1, Iris Color A, pattern.g),
        // Iris Color B, pattern.b). HL's `T_Eye_Iris_D` is grey and equal to the pattern's R
        // (render lead v29, tex_stats: identical ring means), so Iris Diffuse = pattern.r. The old
        // (0.3 + 1.4 r) x mix(A, B, b) was ~1.9x HL's brightness: pale, washed-out irises
        // (HM_TwistedAlleyDayT4:3's "pale green"). `OPENHL_EYE_IRIS_OLD=1` = the old look.
        var col = i.r * mix(mix(vec3<f32>(1.0), av.colors[0].rgb, i.g), av.colors[1].rgb, i.b);
        if fx(FX_EYE_IRIS_OLD) {
            col = mix(av.colors[0].rgb, av.colors[1].rgb, i.b) * (0.3 + 1.4 * i.r);
        }
        col *= 1.0 - 0.6 * smoothstep(0.8 * r, r, max(d, di));
        let m = 1.0 - smoothstep(0.97 * r, 1.05 * r, di);
        c = mix(c, col, m);
        iris_mask = m;
    }
    if fx(FX_EYE_RING) {
        // MM_Eye's eye-occlusion shadow: the sclera darkens toward the lids and corners, beyond
        // `Shadow Radius` (eye UV from the centre), as wide as 1 - `Shadow Hardness`, toward
        // `Eye Corner Darkness Color`.
        let q = av.scalars[1];
        let w = max(q.z * (1.0 - q.y), 0.02);
        let t = smoothstep(q.z - w * 0.5, q.z + w, d);
        c *= mix(vec3<f32>(1.0), av.colors[2].rgb, t);
    }
    return c;
}

// UE's eye ScalePupils on the iris pattern's UV (0.5 = iris edge): `Pupil_Size` 1 = unchanged,
// below 1 a smaller pupil, above a larger one.
fn pupil_uv(uv: vec2<f32>) -> vec2<f32> {
    let s = av.scalars[1].x;
    if !fx(FX_EYE_RING) || abs(s - 1.0) < 1e-3 {
        return uv;
    }
    let c = uv - vec2<f32>(0.5);
    let l = length(c);
    let cmax = c / max(l, 1e-6) * 0.5;
    return mix(cmax, vec2<f32>(0.0), clamp((1.0 - l * 2.0) * s, 0.0, 1.0)) + vec2<f32>(0.5);
}

// World-space position change per unit u and per unit v (screen-space derivatives; works
// without mesh tangents and on overlapping UV islands). Zero where the UVs are degenerate.
struct UvFrame {
    dpdu: vec3<f32>,
    dpdv: vec3<f32>,
}

fn uv_frame(p: vec3<f32>, uv: vec2<f32>) -> UvFrame {
    let dp1 = dpdx(p);
    let dp2 = dpdy(p);
    let du1 = dpdx(uv);
    let du2 = dpdy(uv);
    let det = du1.x * du2.y - du1.y * du2.x;
    let inv = select(0.0, 1.0 / det, abs(det) > 1e-14);
    var f: UvFrame;
    f.dpdu = (dp1 * du2.y - dp2 * du1.y) * inv;
    f.dpdv = (dp2 * du1.x - dp1 * du2.x) * inv;
    return f;
}

// A world offset in the surface's tangent plane -> the matching UV offset.
fn world_to_uv(f: UvFrame, w: vec3<f32>) -> vec2<f32> {
    return vec2<f32>(dot(w, f.dpdu) / max(dot(f.dpdu, f.dpdu), 1e-12), dot(w, f.dpdv) / max(dot(f.dpdv, f.dpdv), 1e-12));
}

// Human eyeball radius (m): the sphere the cornea/iris geometry is reconstructed on.
const EYE_RADIUS: f32 = 0.0122;

// Filled by eye_refract(): the eye's optical axis and this texel's offset from the apex
// (in eyeball radii) — the iris/caustic normals for the EyeBxDF term. Zero axis = not computed.
var<private> eye_axis: vec3<f32> = vec3<f32>(0.0);
var<private> eye_off: vec3<f32> = vec3<f32>(0.0);

// MF_Eye_Refraction: refract the view ray at the cornea (IoR av.scalars[0].z) and intersect the
// iris plane, which lies av.scalars[0].w metres below the corneal apex along the optical axis.
// Returns the iris-plane UV.
fn eye_refract(uv: vec2<f32>, f: UvFrame, N: vec3<f32>, V: vec3<f32>) -> vec2<f32> {
    let p = av.scalars[0];
    let depth = p.w;
    if depth <= 0.0 || !fx(FX_EYE_REFRACT) {
        return uv;
    }
    let off = f.dpdu * (uv.x - 0.5) + f.dpdv * (uv.y - 0.5);
    let axis = normalize(N - off / EYE_RADIUS);
    eye_axis = axis;
    eye_off = off / EYE_RADIUS;
    let r = refract(-V, N, 1.0 / max(p.z, 1.0));
    // Height of this cornea point above the iris plane: apex depth minus the sphere's sag.
    let h = max(depth - dot(off, off) / (2.0 * EYE_RADIUS), 0.0);
    let t = h / max(dot(-r, axis), 0.2);
    let hit = off + r * t;
    let hit_t = hit - axis * dot(hit, axis);
    let iuv = vec2<f32>(0.5) + world_to_uv(f, hit_t);
    // Only through the cornea (the iris disc plus a little limbus).
    let rr = 0.11 * p.y;
    let w = 1.0 - smoothstep(rr * 1.05, rr * 1.25, length(uv - vec2<f32>(0.5)));
    return mix(uv, iuv, w);
}

// The slot varies per texel (non-uniform), so explicit gradients (taken in uniform flow by
// the caller).
// kind 0 = diffuse (t3..t8), 1 = MRAB (t9..t14), 2 = normal (t15..t20).
fn swatch(kind: i32, slot: i32, uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>) -> vec4<f32> {
    if slot < 0 || slot > 5 {
        return select(select(vec4<f32>(PIVOT, PIVOT, PIVOT, 1.0), vec4<f32>(0.0, 0.8, 1.0, 1.0), kind == 1), vec4<f32>(0.5, 0.5, 1.0, 1.0), kind == 2);
    }
    return tsg(u32(3 + kind * 6 + slot), uv, dx, dy);
}

struct Region {
    color: vec3<f32>,
    // x = metallic, y = roughness, z = AO (swatch MRAB x MRAB_Modifier)
    mra: vec3<f32>,
    // tangent-space detail normal xy (UE green-down), scaled by Normal_Intensity
    n: vec2<f32>,
}

fn region(id: u32, uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>) -> Region {
    let r = av.region[id];
    let rs = av.uv_rs[id];
    let suv = vec2<f32>(dot(uv, rs.xy), dot(uv, rs.zw)) + av.uv_bias[id].xy;
    let sdx = vec2<f32>(dot(dx, rs.xy), dot(dx, rs.zw));
    let sdy = vec2<f32>(dot(dy, rs.xy), dot(dy, rs.zw));
    let slot = i32(r.x);
    let s = swatch(0, slot, suv, sdx, sdy);
    let m = swatch(1, slot, suv, sdx, sdy);
    let nm = swatch(2, slot, suv, sdx, sdy);
    let detail = mix(vec3<f32>(PIVOT), s.rgb, r.y);
    let tint = pow(max(mix(av.tint_lo[id].rgb, av.tint_hi[id].rgb, s.a), vec3<f32>(0.0)), vec3<f32>(2.2));
    var o: Region;
    o.color = overlay_g(detail, tint);
    o.mra = clamp(m.rgb * av.mrab[id].rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    o.n = (nm.rg * 2.0 - 1.0) * r.w;
    return o;
}

// Filled by cloth(): the blended fabric surface for the PBR inputs.
var<private> cloth_mra: vec3<f32> = vec3<f32>(0.0, 0.8, 1.0);
var<private> cloth_n: vec2<f32> = vec2<f32>(0.0);
var<private> cloth_fuzz: f32 = 0.0;
var<private> cloth_scatter: f32 = 1.0;

fn cloth(uv: vec2<f32>) -> vec3<f32> {
    // Region ids are packed integers: fetch the nearest texel, never filter.
    let dim = vec2<f32>(tdim0());
    let px = vec2<i32>(clamp(fract(uv) * dim, vec2<f32>(0.0), dim - 1.0));
    let packed = u32(tload0(px).r * 255.0 + 0.5);
    let a = packed & 15u;
    let b = packed >> 4u;
    let blend = ts(1u, uv).r;
    let g = ts(2u, uv).r;
    // HL: a texel with no second region is all region A.
    let wb = select(blend, 0.0, b == 0u);
    let wa = 1.0 - wb;
    let dx = dpdx(uv);
    let dy = dpdy(uv);
    let ra = region(a, uv, dx, dy);
    let rb = region(b, uv, dx, dy);
    let col = ra.color * wa + rb.color * wb;
    cloth_mra = ra.mra * wa + rb.mra * wb;
    cloth_n = ra.n * wa + rb.n * wb;
    // MF_ClothShading: cloth amount = Fuzz[region] x Fuzz Intensity (folded in by the loader),
    // fuzz colour tinted by Scatter_Color[region] (grey).
    cloth_fuzz = av.uv_bias[a].z * wa + av.uv_bias[b].z * wb;
    cloth_scatter = av.uv_bias[a].w * wa + av.uv_bias[b].w * wb;
    if av.debug == 2u {
        return vec3<f32>(f32(a == 1u), f32(a == 0u), f32(a > 1u));
    }
    if av.debug == 3u {
        return col;
    }
    if av.debug == 4u {
        return cloth_mra;
    }
    // HL: base grey detail, lerp(0.5, base, SROD.a)^2.2, overlaid with desaturation.
    let srod = av.region[a].z * wa + av.region[b].z * wb;
    let blend_tex = pow(vec3<f32>(mix(0.5, g, srod)), vec3<f32>(2.2));
    let o = clamp(overlay_g(col, blend_tex), vec3<f32>(0.0), vec3<f32>(1.0));
    let avg_blend = min(1.0, (blend_tex.x + blend_tex.y + blend_tex.z) / 3.0 * 4.0);
    let avg = (o.x + o.y + o.z) / 3.0;
    return mix(vec3<f32>(avg), o, avg_blend);
}

// ---------------------------------------------------------------------------------------------
// rc181 painted characters (objects/portrait.rs): a body seated in an HL portrait is cut to its
// canvas, in every pass. `av.skinfx` (sub-type 8, packed by `portrait::pack`):
//   [1..3] = rows of the world -> canvas map: u, v across the canvas (0..1), d = metres in front;
//   [4] = (least d kept, frame mask bound 0/1, flatten k = 1 - HL FlattenPercent, -);
//   [5].xyz = the canvas normal (world). The frame mask (HL FrameMaskTexture) is fx0's red.
// ---------------------------------------------------------------------------------------------

const PORTRAIT_SFX: u32 = 8u;

fn portrait_on() -> bool {
    return u32(max(av.skinfx[0].x, 0.0) + 0.5) == PORTRAIT_SFX;
}

// Inside the canvas rectangle, in front of it, and inside the frame mask.
fn portrait_keep(P: vec3<f32>) -> bool {
    let q = vec4<f32>(P, 1.0);
    let c = vec3<f32>(dot(av.skinfx[1], q), dot(av.skinfx[2], q), dot(av.skinfx[3], q));
    if c.x < 0.0 || c.x > 1.0 || c.y < 0.0 || c.y > 1.0 || c.z < av.skinfx[4].x {
        return false;
    }
    if av.skinfx[4].y < 0.5 {
        return true;
    }
#ifdef BINDLESS
    let m = textureSampleLevel(bindless_textures_2d[ai.fx0], bindless_samplers_filtering[ai.s0], c.xy, 0.0).r;
#else
    let m = textureSampleLevel(fx0, s0, c.xy, 0.0).r;
#endif
    return m >= 0.5;
}

// The flatten is a scale by k along the canvas normal, so Bevy's skinned normals lean k^-1 toward
// it; HL's flatten only moves positions. Lean them back.
fn portrait_normal(n: vec3<f32>) -> vec3<f32> {
    let cn = av.skinfx[5].xyz;
    return normalize(n - cn * dot(n, cn) * (1.0 - av.skinfx[4].z));
}

#ifdef PREPASS_PIPELINE

// ---------------------------------------------------------------------------------------------
// Prepass and shadow pass: Bevy's pbr_prepass.wgsl fragment, except that hair takes the avatar's
// own opacity (DAO green + the same dither as the main pass) instead of the base
// StandardMaterial's texture alpha. The base's alpha is hlmaterial's (its hair bake, or none at
// all when that bake isn't on disk, which made the cards opaque quads in depth and shadows while
// the main pass cut them out).
// ---------------------------------------------------------------------------------------------

fn avatar_discard(in: VertexOutput) {
#ifdef VERTEX_OUTPUT_INSTANCE_INDEX
    load_material(in.instance_index);
#else
    load_material(0u);
#endif
    if portrait_on() && !portrait_keep(in.world_position.xyz) {
        discard;
    }
    if av.mode == MODE_HAIR {
#ifdef VERTEX_UVS_A
        var nv2 = 1.0;
#ifdef NORMAL_PREPASS
        let vv = normalize(view.world_position - in.world_position.xyz);
        let nd = dot(vv, normalize(in.world_normal));
        nv2 = nd * nd;
#endif
        let a = ts(0u, in.uv).g * hair_edge(in.uv, nv2);
#else
        let a = 1.0;
#endif
        if !hair_keep(a, in.position.xy) {
            discard;
        }
        return;
    }
    pbr_prepass_functions::prepass_alpha_discard(in);
}

#ifdef PREPASS_FRAGMENT
@fragment
fn fragment(in: VertexOutput, @builtin(front_facing) is_front: bool) -> FragmentOutput {
#ifdef BINDLESS
    let slot = mesh[in.instance_index].material_and_lightmap_bind_group_slot & 0xffffu;
    let flags = pbr_bindings::material_array[material_indices[slot].material].flags;
    let uv_transform = pbr_bindings::material_array[material_indices[slot].material].uv_transform;
#else
    let flags = pbr_bindings::material.flags;
    let uv_transform = pbr_bindings::material.uv_transform;
#endif

#ifdef VISIBILITY_RANGE_DITHER
    pbr_functions::visibility_range_dither(in.position, in.visibility_range_dither);
#endif

    avatar_discard(in);

    var out: FragmentOutput;

#ifdef UNCLIPPED_DEPTH_ORTHO_EMULATION
    out.frag_depth = in.unclipped_depth;
#endif

#ifdef NORMAL_PREPASS
    if (flags & pbr_types::STANDARD_MATERIAL_FLAGS_UNLIT_BIT) == 0u {
        let double_sided = (flags & pbr_types::STANDARD_MATERIAL_FLAGS_DOUBLE_SIDED_BIT) != 0u;
        let world_normal = pbr_functions::prepare_world_normal(in.world_normal, double_sided, is_front);
        var normal = world_normal;
#ifdef VERTEX_UVS
#ifdef VERTEX_TANGENTS
#ifdef STANDARD_MATERIAL_NORMAL_MAP
#ifdef STANDARD_MATERIAL_NORMAL_MAP_UV_B
        let nuv = (uv_transform * vec3(in.uv_b, 1.0)).xy;
#else
        let nuv = (uv_transform * vec3(in.uv, 1.0)).xy;
#endif
        let Nt = textureSampleBias(
#ifdef BINDLESS
            bindless_textures_2d[material_indices[slot].normal_map_texture],
            bindless_samplers_filtering[material_indices[slot].normal_map_sampler],
#else
            pbr_bindings::normal_map_texture,
            pbr_bindings::normal_map_sampler,
#endif
            nuv,
            view.mip_bias,
        ).rgb;
        let TBN = pbr_functions::calculate_tbn_mikktspace(normal, in.world_tangent);
        normal = pbr_functions::apply_normal_mapping(flags, TBN, double_sided, is_front, Nt);
#endif
#endif
#endif
        out.normal = vec4(normal * 0.5 + vec3(0.5), 1.0);
    } else {
        out.normal = vec4(in.world_normal * 0.5 + vec3(0.5), 1.0);
    }
#endif

#ifdef MOTION_VECTOR_PREPASS
    out.motion_vector = pbr_prepass_functions::calculate_motion_vector(in.world_position, in.previous_world_position);
#endif

    return out;
}
#else
@fragment
fn fragment(in: VertexOutput) {
    avatar_discard(in);
}
#endif // PREPASS_FRAGMENT

#else // PREPASS_PIPELINE

// ---------------------------------------------------------------------------------------------
// SkinFX (spellvfx/skinfx.rs; HL's `VFX_MF_SkinFX_*` layers of the permuted character
// materials, transcribed from the Creator Kit graphs). `av.skinfx` is packed by
// `spellvfx::skinfx::pack`; all lengths there are UE cm, positions world metres.
//   [0] = (sub-type, SkinFX_EnvelopeValue, SkinFX_Age s, blend alpha)
//   [1] = (ImpactPointAttached xyz m, SkinFX_EnvelopeAttackPhase)
//   [2] = (SkinFX_InitialBoundingSphere centre xyz m, radius cm)
//   [3] = (SkinFX_EnvelopeReleasePhase, SkinFX_EnvelopeSustainPhase, game time s, emissive gain)
//   [4..7] per sub-type (see each function).
// `OPENHL_SKINFX=0` never packs anything (sub-type 0: this whole block is skipped).
// ---------------------------------------------------------------------------------------------

const SFX_FORCE: u32 = 1u;
const SFX_CRUCIO: u32 = 2u;
const SFX_DEEPFREEZE: u32 = 3u;
const SFX_ARRESTO: u32 = 4u;
const SFX_DISILLUSION: u32 = 5u;
const SFX_PETRIFY: u32 = 6u;
const SFX_UNBLOCKABLE: u32 = 7u;

fn sfx_id() -> u32 {
    return u32(max(av.skinfx[0].x, 0.0) + 0.5);
}

// The SkinFX texture `k` (0..3) at `uv` with explicit gradients (taken in uniform control flow),
// wrapped (the avatar sampler clamps).
fn sfx_tex(k: u32, uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>) -> vec4<f32> {
    let w = fract(uv);
#ifdef BINDLESS
    var t = ai.fx0;
    switch k {
        case 1u: { t = ai.fx1; }
        case 2u: { t = ai.fx2; }
        case 3u: { t = ai.fx3; }
        default: {}
    }
    return textureSampleGrad(bindless_textures_2d[t], bindless_samplers_filtering[ai.s0], w, dx, dy);
#else
    switch k {
        case 1u: { return textureSampleGrad(fx1, s0, w, dx, dy); }
        case 2u: { return textureSampleGrad(fx2, s0, w, dx, dy); }
        case 3u: { return textureSampleGrad(fx3, s0, w, dx, dy); }
        default: { return textureSampleGrad(fx0, s0, w, dx, dy); }
    }
#endif
}

// UE `WorldAlignedTexture` / `VFX_MF_Preskinned_LocalTexture`: a tri-planar sample of texture
// `k` at position `q` (cm), `size` cm per repeat, blended by the normal (contrast 2, HL's
// `ProjectionTransitionContrast`). `dq*` = screen derivatives of `q`.
fn sfx_tri(k: u32, q: vec3<f32>, n: vec3<f32>, size: f32, dqx: vec3<f32>, dqy: vec3<f32>) -> vec4<f32> {
    var w = pow(abs(n), vec3<f32>(4.0));
    w = w / max(w.x + w.y + w.z, 1e-5);
    let s = 1.0 / max(size, 1e-3);
    let a = sfx_tex(k, q.xz * s, dqx.xz * s, dqy.xz * s);
    let b = sfx_tex(k, q.xy * s, dqx.xy * s, dqy.xy * s);
    let c = sfx_tex(k, q.zy * s, dqx.zy * s, dqy.zy * s);
    return a * w.y + b * w.z + c * w.x;
}

// UE `SphereMask`: saturate((1 - d / R) / (1 - hardness)).
fn sfx_sphere(d: f32, radius: f32, hardness: f32) -> f32 {
    if radius <= 0.0 {
        return 0.0;
    }
    return clamp((1.0 - d / radius) / max(1.0 - hardness, 1e-3), 0.0, 1.0);
}

// UE `Fresnel_Function` (pow(1 - N.V, exp), base reflect fraction), optionally inverted.
fn sfx_fresnel(N: vec3<f32>, V: vec3<f32>, e: f32, base: f32, invert: bool) -> f32 {
    let f = pow(1.0 - clamp(dot(N, V), 0.0, 1.0), max(e, 1e-3)) * (1.0 - base) + base;
    return select(f, 1.0 - f, invert);
}

// UE `HueShift`: rotation about the grey axis by `pct` of a full turn.
fn sfx_hue(c: vec3<f32>, pct: f32) -> vec3<f32> {
    let k = vec3<f32>(0.57735);
    let a = pct * 6.2831853;
    let ca = cos(a);
    return c * ca + cross(k, c) * sin(a) + k * dot(k, c) * (1.0 - ca);
}

// `VFX_MF_RingMask` (via `VFX_MF_CustomEdgeFade`) on the shell `radius - width .. radius` (cm)
// around a point `d` cm away: x = the ring (edge band), y = the sphere mask without the hole.
fn sfx_ring(d: f32, radius: f32, width: f32) -> vec2<f32> {
    let s = sfx_sphere(d, radius, (radius - width) / max(radius, 1e-3));
    let ring = clamp(4.0 * s * (1.0 - s), 0.0, 1.0);
    return vec2<f32>(ring, s);
}

// UE vectors (X fwd, Y right, Z up) as our axes, for pan directions.
fn sfx_ue(v: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(v.x, v.z, v.y);
}

// HL's 64^3 noise volumes as the 2D slice atlas `hlassets::export::texture::volume_atlas` decodes
// them to (8 x 8 cells of 64 + 2 wrap texels = 528 x 528).
const SFX_VOL_SIZE: f32 = 64.0;
const SFX_VOL_GRID: u32 = 8u;
const SFX_VOL_CELL: f32 = 66.0;
const SFX_VOL_ATLAS: u32 = 528u;

fn sfx_tex_width(k: u32) -> u32 {
#ifdef BINDLESS
    var t = ai.fx0;
    switch k {
        case 1u: { t = ai.fx1; }
        case 2u: { t = ai.fx2; }
        case 3u: { t = ai.fx3; }
        default: {}
    }
    return textureDimensions(bindless_textures_2d[t]).x;
#else
    switch k {
        case 1u: { return textureDimensions(fx1).x; }
        case 2u: { return textureDimensions(fx2).x; }
        case 3u: { return textureDimensions(fx3).x; }
        default: { return textureDimensions(fx0).x; }
    }
#endif
}

// Texture `k` holds a decoded noise volume (not a 2D texture, nor the white fallback).
fn sfx_is_vol(k: u32) -> bool {
    return sfx_tex_width(k) == SFX_VOL_ATLAS;
}

// UE's 3D `TextureSample` of a 64^3 volume (wrap, trilinear at mip 0) from its slice atlas:
// bilinear inside each slice (the wrap border makes the edge texels repeat), lerp between slices.
fn sfx_vol(k: u32, uvw: vec3<f32>) -> vec4<f32> {
    let w = fract(uvw);
    let z = w.z * SFX_VOL_SIZE - 0.5;
    let zf = floor(z);
    let t = z - zf;
    let z0 = u32(i32(zf) + 64) % 64u;
    let z1 = (z0 + 1u) % 64u;
    let inner = (vec2<f32>(1.0) + w.xy * SFX_VOL_SIZE) / f32(SFX_VOL_ATLAS);
    let c0 = vec2<f32>(f32(z0 % SFX_VOL_GRID), f32(z0 / SFX_VOL_GRID)) * SFX_VOL_CELL / f32(SFX_VOL_ATLAS);
    let c1 = vec2<f32>(f32(z1 % SFX_VOL_GRID), f32(z1 / SFX_VOL_GRID)) * SFX_VOL_CELL / f32(SFX_VOL_ATLAS);
    let a = sfx_tex(k, c0 + inner, vec2<f32>(0.0), vec2<f32>(0.0));
    let b = sfx_tex(k, c1 + inner, vec2<f32>(0.0), vec2<f32>(0.0));
    return mix(a, b, t);
}

// `VFX_MF_SkinFX_Disillusionment`'s four volume samples, node for node (Creator Kit graph,
// spellpass materials protocol 2026-10-28): fx0 = VFX_T_WorleyNoiseVolume01_VT, fx1 =
// VFX_T_CausticNoiseVolume01_VT. UE's ConstantBiasScale is (x + Bias) x Scale. HL samples at the
// body's PreSkinnedPosition (cm); ours is the body-centred world position (`SkinFX_InitialBoundingSphere`
// centre) in UE axes, so the noise follows the body but not each limb.
struct DisNoise {
    // TextureSample_0 (the erosion noise): rgb and FX_NoiseMult x (r - FX_NoiseAmount).
    erosion_rgb: vec3<f32>,
    n: f32,
    // TextureSample_1 (the caustic emissive swirl): rgb and r.
    caustic: vec4<f32>,
}

fn sfx_dis_noise(P: vec3<f32>) -> DisNoise {
    let s = av.skinfx;
    let ps = sfx_ue(P - s[2].xyz) * 100.0;
    let time = s[3].z;
    // Opacity erosion: Divide_3 = PS / D_Offset Tiling; Add_2 + Time / D_UVoffset Amount; x D_UVOffset
    // Tiling -> TextureSample_2; (rgb - 0.8) x 2 x D_UVOffset Strength offsets Divide_3 -> TextureSample_0.
    let d3 = ps / 440.46988;
    let ts2 = sfx_vol(0u, (d3 + vec3<f32>(time / 11.940032)) * 0.352381).rgb;
    let ts0 = sfx_vol(0u, d3 + (ts2 - vec3<f32>(0.8)) * 2.0);
    // Emissive swirl: Divide_0 = PS / FX_EM_Tiling; + Time x FX_EM_UVOffsetAmount; x FX_EM_UVOffset
    // Tiling -> TextureSample_3; (rgb - 0.8) x 2 x FX_EM_UVOffset Strength offsets Divide_0 -> TextureSample_1.
    let d0 = ps / vec3<f32>(204.31296, 200.0, 48.05107);
    let ts3 = sfx_vol(0u, (d0 + time * vec3<f32>(0.0, 0.0, 0.742248)) * 0.266667).rgb;
    let ts1 = sfx_vol(1u, d0 + (ts3 - vec3<f32>(0.8)) * 2.0);
    var o: DisNoise;
    o.erosion_rgb = ts0.rgb;
    o.n = (ts0.r - 0.342857) * 1.809523;
    o.caustic = ts1;
    return o;
}

// SphereMask_0 (the grown sphere, Saturate_5): sample point offset by (TextureSample_0.rgb - 0.8) x 2
// x FX_Radius / D_Erosion Offset by Radius (4), D_Hardness 0.3.
fn sfx_dis_sphere0(P: vec3<f32>, nz: DisNoise) -> f32 {
    let s = av.skinfx;
    let radius = max(s[5].w, 0.0);
    let off = sfx_ue((nz.erosion_rgb - vec3<f32>(0.8)) * 2.0 * radius / 4.0);
    return sfx_sphere(distance(P * 100.0 + off, s[5].xyz * 100.0), radius, 0.3);
}

struct SkinFxSurface {
    base: vec3<f32>,
    rough: f32,
    metal: f32,
    N: vec3<f32>,
    // Display-referred emissive (HL MF_AutoExposureAdaptation / MF_BloomAdaptation: x 0.25, no
    // exposure, as spell VFX) and scene-referred emissive (UE nits x EXPOSURE_GAIN x exposure).
    em_display: vec3<f32>,
    em_scene: vec3<f32>,
    // The body's own ambient occlusion (the graphs' GetMaterialAttributes AmbientOcclusion).
    ao: f32,
}

// `VFX_MF_SkinFX_ForceSpell` (hit flash of Levioso / Accio / Depulso / Descendo / Flipendo): a
// ring grows from the impact over `Duration` across the body (`SkinFX_InitialBoundingSphere`
// reach, `MaxRadius`, noise-distorted), its edge in `Ring Edge Glow Color`, the inside a
// hue-shifted fresnel glow; blend max(envelope, 1 - release phase).
//   [4] = Glow Color rgb, HueShiftAdd; [5] = Ring Edge Glow Color rgb, HueShiftNoise;
//   [6] = Ring Distortion Amount cm, Ring Width cm, Duration s, MaxRadius cm;
//   [7] = Glow_Base, Glow_Boost, NoiseStrength, fresnel Exp.
fn sfx_force(P: vec3<f32>, N: vec3<f32>, V: vec3<f32>, dqx: vec3<f32>, dqy: vec3<f32>) -> vec3<f32> {
    let s = av.skinfx;
    let E = s[0].y;
    let q = P * 100.0;
    let n = (sfx_tri(0u, q, N, 200.0, dqx, dqy).r - 0.5) * 2.0;
    let reach = min(distance(s[2].xyz, s[1].xyz) * 100.0 + s[2].w * 1.2, s[6].w) + n * s[6].x + s[6].y;
    let radius = s[0].z / max(s[6].z, 0.03) * reach;
    let rm = sfx_ring(distance(P, s[1].xyz) * 100.0, radius, s[6].y);
    var glow = sfx_fresnel(N, V, s[7].w, 0.054445, false) * s[4].rgb * (n * s[7].z + 1.0);
    glow = sfx_hue(glow, n * s[5].w + s[4].w) * (s[7].x + s[7].y * (1.0 - E) * s[1].w);
    let em = s[5].rgb * pow(rm.x, 3.0) + pow(rm.y, 3.0) * glow;
    return em * max(E, 1.0 - s[3].x);
}

// `VFX_MF_SkinFX_ArrestoMomentum`: the ForceSpell ring around the hit, a hue-shifted
// `VFX_MF_CustomEdgeFade` fresnel glow, while the envelope holds (WPO stretch not drawn).
//   [4] = Glow Color rgb, HueShift; [5] = Ring Edge Glow Color rgb, HueShiftNoise;
//   [6] = Ring Distortion Amount cm, Ring Width cm, Glow Edge Bias, Glow Center Falloff Softness;
//   [7] = Glow_Base, Glow_Boost, Glow Edge Falloff Softness, -.
fn sfx_arresto(P: vec3<f32>, N: vec3<f32>, V: vec3<f32>, dqx: vec3<f32>, dqy: vec3<f32>) -> vec3<f32> {
    let s = av.skinfx;
    let E = s[0].y;
    let q = P * 100.0;
    let n = (sfx_tri(0u, q, N, 200.0, dqx, dqy).r - 0.5) * 2.0;
    let reach = (distance(s[2].xyz, s[1].xyz) * 100.0 + s[2].w * 2.0) * max(E, 1.0 - s[1].w) + n * s[6].x * 100.0;
    let rm = sfx_ring(distance(P, s[1].xyz) * 100.0, reach, s[6].y);
    // CustomEdgeFade over the fresnel: centre^softness x (1 - edge)^softness, biased.
    let f = sfx_fresnel(N, V, 3.0, 0.04, false);
    let inner = pow(clamp(1.0 - f + s[6].z - 0.5, 0.0, 1.0), s[6].w);
    let outer = pow(clamp(1.0 - (f - s[6].z + 0.5), 0.0, 1.0), s[7].z);
    let fade = clamp(1.0 - inner * outer, 0.0, 1.0);
    var glow = fade * s[4].rgb;
    glow = sfx_hue(glow, 1.0 - (n * s[5].w + s[4].w)) * (s[7].x + s[7].y * (1.0 - E) * s[1].w);
    let em = s[5].rgb * pow(rm.x, 3.0) + pow(max(rm.y, 0.0), 3.0) * glow + glow * 0.25;
    return em * max(E, 1.0 - s[3].x);
}

// `VFX_MF_SkinFX_Crucio` (Crucio; `BP_SkinFX_Imperio` and Avada Kedavra's hit use it too):
// emissive from two panning textures (`VFX_T_FireballGeo_E` x `T_VolcanicAshall_DSP`) under an
// inverted fresnel, `lerp(Emiss Color Cool, Emiss Color Hot, x) * x` (x = that ^ `Exp (E)`),
// masked by two panning noises (`VFX_T_Noise05_D` x `VFX_T_Noise04_D`) and the angle-biased fade;
// blended in by a sphere (`SkinFXRadius`, `Hardness`) around the impact, x `Alpha`.
//   [4] = Emiss Color Cool rgb, SkinFXRadius cm; [5] = Emiss Color Hot rgb, Hardness;
//   [6] = Angle Baised Fade Amount, Exp (E), Power (E), Emissive_Mult;
//   [7] = Pan Speed (E_A), (E_B), (A_A), (A_B).
fn sfx_crucio(P: vec3<f32>, N: vec3<f32>, Nv: vec3<f32>, V: vec3<f32>, dqx: vec3<f32>, dqy: vec3<f32>) -> vec3<f32> {
    let s = av.skinfx;
    let t = s[3].z;
    // Pre-skinned local position ~ the position relative to the body (cm).
    let q = (P - s[2].xyz) * 100.0;
    let ea = sfx_tri(0u, q + sfx_ue(vec3<f32>(0.0, 0.1905, 0.1679)) * s[7].x * t, N, 20.0, dqx, dqy).r;
    let eb = sfx_tri(1u, q + sfx_ue(vec3<f32>(0.0, 0.161904, 0.694412)) * s[7].y * t, N, 40.0, dqx, dqy).r;
    let m9 = ea * eb * sfx_fresnel(N, V, s[6].z, 0.0, true);
    let p1 = pow(max(m9, 0.0), s[6].y);
    let col = mix(s[4].rgb, s[5].rgb, clamp(p1, 0.0, 1.0)) * p1;
    let aa = sfx_tri(2u, q + sfx_ue(vec3<f32>(0.0, 1.0, 3.0)) * s[7].z * t, N, 40.0, dqx, dqy).g;
    let ab = sfx_tri(3u, q + sfx_ue(vec3<f32>(0.0, -2.5, -1.0)) * s[7].w * t, N, 40.0, dqx, dqy).g;
    let angle = clamp(pow(clamp(dot(Nv, V), 0.0, 1.0), max(s[6].x, 0.0)), 0.0, 1.0);
    let alpha = sfx_sphere(distance(P, s[1].xyz) * 100.0, s[4].w, s[5].w) * s[0].w;
    return col * angle * aa * ab * s[6].w * alpha;
}

// `VFX_MF_SkinFX_DeepFreeze` (Glacius `Frozen`): HL's ice (`VFX_T_Ice_D/_R/_N`, world-aligned,
// `Ice_TextureSize`) eroded in by `Ice_R` x the iciness (less near the impact:
// `Impact_MinIciness`), tinting the rest `TintMinIce`; ice normals over `Normal_MinCoverage`;
// emissive caustics from two panning `VFX_T_SwirlNoise_05_Chroma_D` layers under the fresnel.
//   [4] = TintMinIce rgb, Caustics_EmStrength; [5] = Caustics_EmColor rgb, Caustics_EmScale;
//   [6] = ImpactRadius cm, ImpactHardness, Impact_MinIciness, Erosion Alpha (S) x Alpha;
//   [7] = Iciness_Sharpen (negative: the pre-2026-10-19 transcription, `OPENHL_SKINFX_ICE_GRAPH=0`),
//   Normal_MinCoverage, Roughness_Exp, Ice_TextureSize cm (negative: the pre-2026-10-15 caustic
//   mask, `OPENHL_SKINFX_ICE_KEEP=legacy`).
// 2026-10-19 graph port (stream C, re-read from the kit graph's expression list):
// - `VFX_MF_AlphaErosion_Soft` is saturate(tex x S + 1 - (S + 1)(1 - ErosionAlpha)), S = 1 + 5 x
//   Sharpen (its own graph), not a threshold / sharpen ramp;
// - the caustic mask's first term reads GetMaterialAttributes output 5, whose attribute GUID
//   E8EBD0AD-... is AmbientOcclusion (not Roughness, D1DD967C-...): max(1 - AO^2, (1 - erosion)^4),
//   so on an unoccluded body the caustics live only where the ice is thin (the hot night look came
//   from cloth roughness 0.6-0.8 opening the mask to 0.4-0.6 everywhere);
// - the caustics are x Alpha^2 (`Power_1`, UE's default exponent 2) inside the attribute blend by
//   Alpha: Alpha^3 overall.
fn sfx_deepfreeze(sf: ptr<function, SkinFxSurface>, P: vec3<f32>, N: vec3<f32>, V: vec3<f32>, dqx: vec3<f32>, dqy: vec3<f32>) {
    let s = av.skinfx;
    let a = s[0].w;
    let q = P * 100.0;
    let size = abs(s[7].w);
    // The body's own roughness (the graph's GetMaterialAttributes before the ice).
    let rough0 = (*sf).rough;
    let ice_d = sfx_tri(0u, q, N, size, dqx, dqy).rgb;
    let ice_r = sfx_tri(1u, q, N, size, dqx, dqy).g;
    let ice_n = sfx_tri(2u, q, N, size, dqx, dqy).rgb * 2.0 - 1.0;
    let near = sfx_sphere(distance(P, s[1].xyz) * 100.0, s[6].x, s[6].y);
    let icy = mix(s[6].z, 1.0, 1.0 - near);
    // VFX_MF_AlphaErosion_Soft: the texture value pushed through the erosion threshold.
    let graph = s[7].x >= 0.0;
    let sharpen = abs(s[7].x);
    let thr = 1.0 - s[6].w;
    var cov = clamp((ice_r * icy - thr) / max(sharpen, 1e-3) + 0.5, 0.0, 1.0) * step(1e-4, s[6].w);
    if graph {
        let k = 1.0 + 5.0 * sharpen;
        cov = clamp(ice_r * icy * k + 1.0 - (k + 1.0) * thr, 0.0, 1.0) * step(1e-4, s[6].w);
    }
    let base = mix((*sf).base * s[4].rgb, ice_d, cov);
    (*sf).base = mix((*sf).base, base, a);
    let rough = pow(clamp((1.0 - near) * ice_r, 0.0, 1.0), s[7].z);
    (*sf).rough = mix((*sf).rough, mix((*sf).rough, rough, cov), a);
    (*sf).metal = mix((*sf).metal, (*sf).metal * (1.0 - cov), a);
    // World-aligned normal: the ice's tangent-space XY tilts the surface normal.
    let tn = normalize((*sf).N + vec3<f32>(ice_n.x, 0.0, ice_n.y) * 0.5);
    (*sf).N = normalize(mix((*sf).N, tn, max(cov, s[7].y) * a));
    // Caustics.
    let t = s[3].z;
    let qq = (P - s[2].xyz) * 100.0;
    let c1 = sfx_tri(3u, qq + refract(-V, N, 1.0 / 1.064227) * 12.0 + sfx_ue(vec3<f32>(0.311111, -0.304762, 1.0)) * -18.082619 * t, N, 75.0, dqx, dqy).rgb;
    let c2 = sfx_tri(3u, qq + refract(-V, N, 1.0 / 1.064227) * 18.0 + sfx_ue(vec3<f32>(0.088889, -0.158731, 1.0)) * 20.941904 * t, N, 125.0, dqx, dqy).rgb;
    // The graph multiplies the two layers' "XYZ Texture" (rgb) outputs, channel by channel.
    let caus = c1 * c2 * sfx_fresnel(N, V, 3.0, 0.0, true);
    // The graph's caustic mask: max(1 - Power(body AO, 2), (1 - erosion)^Exp 4) (see the header:
    // attribute 5 is AmbientOcclusion). Before 2026-10-19 it read the body's roughness (the old
    // path, `OPENHL_SKINFX_ICE_GRAPH=0`); before 2026-10-15 the ice's roughness (`..._ICE_KEEP=legacy`).
    var keep = max(1.0 - rough0 * rough0, pow(1.0 - cov, 4.0));
    var em_alpha = a;
    if graph {
        let ao = clamp((*sf).ao, 0.0, 1.0);
        keep = max(1.0 - ao * ao, pow(1.0 - cov, 4.0));
        em_alpha = a * a * a;
    }
    if s[7].w < 0.0 {
        keep = max(1.0 - (*sf).rough, pow(1.0 - cov, 4.0));
    }
    (*sf).em_display = (*sf).em_display + s[5].rgb * keep * caus * s[4].w * s[5].w * 1.1 * em_alpha;
}

// `VFX_MF_SkinFX_Disillusionment` (the self-cast status): the body desaturated
// (`FX_Desaturation`) and an emissive shell growing from the head (`FX_SphereMaskLocation`,
// `FX_EM_Radius`, `FX_EM_Hardness`) in `FX_EM_Color`; the scene behind refracted over the body
// (`sfx_refract`, when [7].z > 0). With HL's noise volumes bound (fx0 Worley, fx1 caustic; skinfx.rs
// `textures`) the graph runs node for node over them (`sfx_dis_noise`); else the 2D stand-in below.
//   [4] = FX_EM_Color rgb, FX_EM_Brightness; [5] = head xyz m, FX_Radius cm;
//   [6] = FX_EM_Radius cm, FX_EM_Hardness, FX_Desaturation, FX_EM_BrightnessFade;
//   [7] = D_Fresnel emissive amount, D_Emissive Power, refraction cover x envelope, offset scale.
// HL's `FX_EM_Power` (graph default; the bundle leaves it).
const SFX_DIS_EM_POWER: f32 = 1.523809;

fn sfx_disillusion(sf: ptr<function, SkinFxSurface>, P: vec3<f32>, N: vec3<f32>, V: vec3<f32>, dqx: vec3<f32>, dqy: vec3<f32>) {
    let s = av.skinfx;
    let a = s[0].w;
    let grey = dot((*sf).base, vec3<f32>(0.3, 0.59, 0.11));
    (*sf).base = mix((*sf).base, vec3<f32>(grey), clamp(s[6].z, 0.0, 1.0) * a);
    if s[5].w >= 0.0 && sfx_is_vol(0u) && sfx_is_vol(1u) {
        // The graph's emissive (Add_4 -> MF_BloomAdaptation), node for node over HL's volumes:
        // Max_0 = max((sat(SphereMask_2) x (1 - sat(SphereMask_2)) x caustic.r)^FX_EM_Power x
        // FX_EM_Brightness x FX_EM_Color x (1 - FX_EM_BrightnessFade), 0), SphereMask_2 at the
        // world position offset by caustic.rgb x 2 x FX_EM_Radius / FX_EM_Erosion Offset by Radius (2);
        // plus Multiply_12 = (1 - N.V)^D_Emissive Power x D_Fresnel color (white) x D_Emissive Amount
        // x the head fade x SphereMask_0.
        let nz = sfx_dis_noise(P);
        let off1 = sfx_ue(nz.caustic.rgb * 2.0 * s[6].x / 2.0);
        let sm2 = sfx_sphere(distance(P * 100.0 + off1, s[5].xyz * 100.0), s[6].x, s[6].y);
        let shell = pow(max(sm2 * (1.0 - sm2) * nz.caustic.r, 0.0), SFX_DIS_EM_POWER) * s[4].w;
        let swirl = max(s[4].rgb * shell * (1.0 - s[6].w), vec3<f32>(0.0));
        let head = sfx_sphere(distance(P, s[5].xyz) * 100.0, 25.0, 0.0);
        let head_fade = mix(1.0, 1.0 - head, clamp(s[0].y, 0.0, 1.0));
        let fres = pow(max(1.0 - dot(N, V), 0.0), max(s[7].y, 1e-3)) * s[7].x * head_fade * sfx_dis_sphere0(P, nz);
        (*sf).em_display = (*sf).em_display + (swirl + vec3<f32>(fres)) * a;
        return;
    }
    let d = distance(P, s[5].xyz) * 100.0;
    let shell = sfx_sphere(d, s[6].x, s[6].y);
    // The graph's shell: (saturate(mask) x (1 - mask) x volume noise)^FX_EM_Power x FX_EM_Brightness
    // x max(1 - FX_EM_BrightnessFade, 0): sparse wisps, not a solid band. HL's noise is the
    // VFX_T_WorleyNoiseVolume01_VT volume (not decodable here); HL's VFX_T_Noise04_D (fx0, the
    // shimmer's) stands in. Until 2026-10-15 this was a noiseless 4 s(1 - s) band: a solid,
    // blown-out lavender-white body during the cast's attack (sfxfix runs7 d_10).
    let q = (P - s[2].xyz) * 100.0;
    let noise = sfx_tri(0u, q, N, 200.0, dqx, dqy).r;
    let wisp = pow(clamp(shell * (1.0 - shell) * noise, 0.0, 1.0), SFX_DIS_EM_POWER);
    var fres = pow(1.0 - clamp(dot(N, V), 0.0, 1.0), max(s[7].y, 1e-3)) * s[7].x;
    if s[5].w >= 0.0 {
        // Graph port: the fresnel term lives inside the grown sphere, x the head fade (Multiply_12).
        let head = sfx_sphere(distance(P, s[5].xyz) * 100.0, 25.0, 0.0);
        fres = fres * sfx_sphere(distance(P, s[5].xyz) * 100.0, s[5].w, 0.3) * mix(1.0, 1.0 - head, clamp(s[0].y, 0.0, 1.0));
    }
    (*sf).em_display = (*sf).em_display + s[4].rgb * (wisp * s[4].w * max(1.0 - s[6].w, 0.0) + fres) * a;
}

// The graph port of Disillusionment's look (skinfx.rs `disillusion_graph`, 2026-10-19): the
// body's OPACITY in `VFX_MF_SkinFX_Disillusionment`. Inside a sphere from the head (`FX_Radius`
// [5].w cm, grown 0 -> 230 over the 2 s attack; `D_Hardness` 0.3; its sample point jittered by
// noise x FX_Radius / `D_Erosion Offset by Radius` 4) the opacity is
// saturate(Fit(N.V, 0.5, 1.2) x (noise - FX_NoiseAmount 0.342857) x FX_NoiseMult 1.809523) x the
// head fade (lerp(1, 1 - head sphere (D_HeadRadius 25 cm, hardness 0), FX_HeadFade = envelope));
// outside it, 1. HL's Worley noise volume is not decodable: `fx0` (VFX_T_Noise04_D) panned as
// HL pans it (`D_UVoffset Amount` 11.94 s per repeat) stands in. Returns (opacity, refraction
// amount 0..1 for `FX_Refraction Amount`).
fn sfx_dis_opacity(P: vec3<f32>, N: vec3<f32>, V: vec3<f32>, dqx: vec3<f32>, dqy: vec3<f32>) -> vec2<f32> {
    let s = av.skinfx;
    let radius = s[5].w;
    if sfx_is_vol(0u) && sfx_is_vol(1u) {
        // Node for node over HL's volumes: Opacity = lerp(1 (If_2: no custom-depth occluder),
        // sat(min(MF_Fit(sat(N.V), 0.5, 1.2), 1) x n) x head fade, SphereMask_0); refraction alpha
        // Multiply_5 = clamp(1 - head, FX_HeadOpacity, 1) x n, unclamped (IOR may dip below 1),
        // n = FX_NoiseMult x (Worley.r - FX_NoiseAmount).
        let nz = sfx_dis_noise(P);
        let inside_v = sfx_dis_sphere0(P, nz);
        let fit_v = clamp((clamp(dot(N, V), 0.0, 1.0) - 0.5) / 0.7, 0.0, 1.0);
        let head_v = sfx_sphere(distance(P, s[5].xyz) * 100.0, 25.0, 0.0);
        let fade_v = mix(1.0, 1.0 - head_v, clamp(s[0].y, 0.0, 1.0));
        let op_v = clamp(fit_v * nz.n, 0.0, 1.0) * fade_v;
        return vec2<f32>(mix(1.0, op_v, inside_v), clamp(1.0 - head_v, 0.447619, 1.0) * nz.n);
    }
    let t = s[3].z;
    let q = (P - s[2].xyz) * 100.0;
    let pan = vec3<f32>(0.0, t / 11.940032, 0.0) * 440.46988;
    let noise = sfx_tri(0u, q + pan, N, 440.46988 * 0.352381, dqx, dqy).r;
    let jitter = (sfx_tri(0u, q * 0.5 - pan, N, 200.0, dqx, dqy).g * 2.0 - 0.8) * radius / 4.0;
    let inside = sfx_sphere(max(distance(P, s[5].xyz) * 100.0 + jitter, 0.0), radius, 0.3);
    let fit = clamp((clamp(dot(N, V), 0.0, 1.0) - 0.5) / 0.7, 0.0, 1.0);
    let head = sfx_sphere(distance(P, s[5].xyz) * 100.0, 25.0, 0.0);
    let head_fade = mix(1.0, 1.0 - head, clamp(s[0].y, 0.0, 1.0));
    let n = (noise - 0.342857) * 1.809523;
    let op = clamp(fit * n, 0.0, 1.0) * head_fade;
    // FX_Refraction Amount: lerp(1, 1.009, clamp(1 - head, FX_HeadOpacity 0.447619) x noise term).
    let refr = clamp(max(1.0 - head, 0.447619) * n, 0.0, 1.0) * inside;
    return vec2<f32>(mix(1.0, op, inside), refr);
}

// Disillusionment's refraction: the opaque scene behind the body (Bevy's transmissive-phase copy,
// taken before the body draws: skinfx.rs routes the copies there) at a screen offset from the
// view-space normal plus a shimmer from HL's panned noise (`fx0`, two pans differenced so it is
// zero-mean), scaled down with distance so a far body bends as little of the screen as a near one.
fn sfx_refract(P: vec3<f32>, N: vec3<f32>, frag: vec2<f32>, dqx: vec3<f32>, dqy: vec3<f32>, graph_refr: f32) -> vec3<f32> {
    let s = av.skinfx;
    let t = s[3].z;
    let q = (P - s[2].xyz) * 100.0;
    let n1 = sfx_tri(0u, q + sfx_ue(vec3<f32>(0.0, 0.3, 1.0)) * 18.0 * t, N, 60.0, dqx, dqy).rg;
    let n2 = sfx_tri(0u, q + sfx_ue(vec3<f32>(0.2, -0.4, -1.0)) * 14.0 * t, N, 85.0, dqx, dqy).gr;
    let shimmer = n1 - n2;
    let nv = (view.view_from_world * vec4<f32>(N, 0.0)).xy;
    let dist = max(distance(view.world_position, P), 0.5);
    let k = s[7].w * clamp(2.5 / dist, 0.1, 1.0);
    // Bent hardest at the silhouette (a glass body: the rim refracts most), so the outline reads
    // against busy daylight backgrounds; the interior shimmers with the noise.
    let rim = pow(1.0 - clamp(dot(N, normalize(view.world_position - P)), 0.0, 1.0), 2.0);
    var off = (vec2<f32>(nv.x, -nv.y) * (0.012 + 0.05 * rim) + shimmer * 0.025) * k;
    if s[5].w >= 0.0 {
        // Graph port: UE's IOR refraction, a view-normal offset of (IOR - 1) in clip space
        // (x the projection scale), IOR = lerp(1, FX_Refraction Amount 1.009, the noise term).
        let ior1 = 0.009 * graph_refr;
        off = vec2<f32>(nv.x, -nv.y) * ior1 * view.clip_from_view[0][0] * 0.5 * s[7].w;
    }
    let suv = (frag - view.viewport.xy) / view.viewport.zw;
    let uv = clamp(suv + off, vec2<f32>(0.0), vec2<f32>(1.0));
    return textureSampleLevel(view_bindings::view_transmission_texture, view_bindings::view_transmission_sampler, uv, 0.0).rgb;
}

// `VFX_MF_SkinFX_PetrificusWipe` (Petrificus): HL's stone (`VFX_T_Petrificus_SkinFX_D_HDR`
// x `Base Color Mod`, `_R`, `_N`, the `_BPF_D` pattern) above a plane that `Petrificus_Position`
// sweeps down the body (0.5 -> -0.1), a noisy emissive band (`BandWidth`, `BandFalloff`) in
// `Unblockable_Color` x `Petrificus_Emissive` at the edge, all x `BlendAmount`.
//   [4] = Petrificus_Position, BandWidth, BlendAmount, NoiseStrenght;
//   [5] = Unblockable_Color rgb, Petrificus_Emissive; [6] = BandFalloff, Petrificus_BandSharpness,
//   Petrificus_Opacity, Base Color Mod; [7] = body bottom y m, body height m, -, -.
fn sfx_petrify(sf: ptr<function, SkinFxSurface>, P: vec3<f32>, N: vec3<f32>, dqx: vec3<f32>, dqy: vec3<f32>) {
    let s = av.skinfx;
    let blend = clamp(s[4].z, 0.0, 1.0);
    let q = (P - s[2].xyz) * 100.0;
    let h = (P.y - s[7].x) / max(s[7].y, 0.1);
    let pat = sfx_tri(3u, q, N, 30.0, dqx, dqy).g;
    let edge = h - s[4].x + (pat - 0.5) * 0.1 * s[4].w;
    let w = max(s[4].y * 0.05, 1e-3);
    let stone = clamp(edge / w + 0.5, 0.0, 1.0) * blend;
    let d = sfx_tri(0u, q, N, 30.0, dqx, dqy).rgb * s[6].w;
    let r = sfx_tri(2u, q, N, 30.0, dqx, dqy).g;
    let n = sfx_tri(1u, q, N, 30.0, dqx, dqy).rgb * 2.0 - 1.0;
    (*sf).base = mix((*sf).base, d, stone);
    (*sf).rough = mix((*sf).rough, r, stone);
    (*sf).metal = mix((*sf).metal, 0.0, stone);
    (*sf).N = normalize(mix((*sf).N, normalize((*sf).N + vec3<f32>(n.x, 0.0, n.y) * 0.5), stone));
    let band = pow(clamp(1.0 - abs(edge) / (w * max(s[6].x, 0.1)), 0.0, 1.0), max(s[6].y, 1e-3) * 4.0);
    (*sf).em_display = (*sf).em_display + s[5].rgb * band * s[5].w * 0.01 * s[6].z * blend;
}

// `VFX_MF_SkinFX_Unblockable` (`BP_SkinFX_DiffindoSlice`): a red band at `Unblockable_Position`
// up the body (`MF_BandCalculation`: width, falloff, `VFX_T_Noise_Soft_D` noise) in
// `Unblockable_Color` x `Unblockable_Emissive`, plus a scrolling fresnel glow
// (`Unblockable_FresnelEmissive` / `_FresnelBase`); scene-referred (no adaptation in the graph).
//   [4] = Unblockable_Color rgb, Unblockable_Emissive; [5] = Unblockable_Position,
//   Unblockable_Opacity, Unblockable_FresnelEmissive, Unblockable_FresnelBase;
//   [6] = Unblockable_BandSharpness, BandWidth, BandFalloff, Unblockable_FresnelScrollSpeed;
//   [7] = body bottom y m, body height m, -, -.
fn sfx_unblockable(sf: ptr<function, SkinFxSurface>, P: vec3<f32>, N: vec3<f32>, V: vec3<f32>, dqx: vec3<f32>, dqy: vec3<f32>) {
    let s = av.skinfx;
    let q = (P - s[2].xyz) * 100.0;
    let h = (P.y - s[7].x) / max(s[7].y, 0.1);
    let noise = sfx_tri(0u, q + vec3<f32>(0.0, s[3].z * s[6].w * 100.0, 0.0), N, 100.0, dqx, dqy).g;
    let band = pow(clamp(1.0 - abs(h - s[5].x + (noise - 0.5) * 0.75 * s[6].y) / max(s[6].y, 1e-3), 0.0, 1.0), max(s[6].z, 1e-3));
    let em_band = s[4].rgb * s[4].w * pow(band, max(s[6].x, 1e-3)) * s[5].y;
    let f = sfx_fresnel(N, V, 5.0, s[5].w, false);
    let em_fres = s[4].rgb * s[5].z * f * noise * s[5].y;
    (*sf).em_scene = (*sf).em_scene + em_band + em_fres;
}

// ---------------------------------------------------------------------------------------------
// Main pass.
// ---------------------------------------------------------------------------------------------

// The view-space depth Bevy picks shadow cascades by.
fn view_depth(p: vec4<f32>) -> f32 {
    return dot(vec4<f32>(view.view_from_world[0].z, view.view_from_world[1].z, view.view_from_world[2].z, view.view_from_world[3].z), p);
}

// Directional light i's radiance (colour x exposure x the atmosphere x its shadow at `sp`).
// The atmosphere factor is the one Bevy's own `directional_light` applies: 0 below the horizon.
// Without it (RC27) the twilight / night sun (sun_intensity keeps 10-16 klux at -4..-7 deg, and
// its shadow maps are off below daynight `NIGHT_BELOW_DEG`) lit hair, skin and cloth through
// the castle at night exposure: neon hair and hands indoors.
fn sun(i: u32, sp: vec4<f32>, n: vec3<f32>, frag: vec2<f32>, mesh_flags: u32) -> vec3<f32> {
    var s = 1.0;
    if (mesh_flags & MESH_FLAGS_SHADOW_RECEIVER_BIT) != 0u
        && (view_bindings::lights.directional_lights[i].flags & DIRECTIONAL_LIGHT_FLAGS_SHADOWS_ENABLED_BIT) != 0u {
        s = shadows::fetch_directional_shadow(i, sp, n, view_depth(sp), frag);
    }
    var atmo = lighting::openhl_directional_atmosphere(i, sp.xyz);
    if fx(FX_SUN_NO_ATMO) {
        atmo = vec3<f32>(1.0);
    }
    return view_bindings::lights.directional_lights[i].color.rgb * atmo * view.exposure * s;
}

// HAIR: Kajiya-Kay secondary (TRT) lobe in the fibre colour, shifted toward the root and broken
// up per strand by THV value, plus forward scattering through the thin cards when backlit (UE
// HairBxDF's TT; HL `BackLitAmount`). The primary R lobe is Bevy's anisotropic GGX.
// MM_HairSheet's brightness curve (Custom_4 -> LinearInterpolate_13, Scatter 1): the BaseColor scale
// for a colour of luminance `lum`.
fn hair_brightness(lum: f32) -> f32 {
    return 0.2 + 1.8 * (cos(2.5 * PI_AV * lum / 4.0 + PI_AV * 7.0 / 8.0) + 1.1);
}

fn hair_extra(P: vec4<f32>, N: vec3<f32>, V: vec3<f32>, S: vec3<f32>, base: vec3<f32>, frag: vec2<f32>, mesh_flags: u32) -> vec3<f32> {
    var o = vec3<f32>(0.0);
    // UE HairBSDF TRT: Mp x Np x Fp x Tp, Fp = (1 - f)^2 f with f = Hair_F(cos(phi / 2) / 2) (F0 0.046:
    // ~0.065 at the lobe's peak), Tp = BaseColor^(0.8 / cos theta_d). RC45 weighted the lobe 0.35 in the
    // raw fibre colour: ~10x UE's, the lime HairColorFemale023 "glowed" (render-157 face_me).
    let hl = !fx(FX_HAIR_RC45);
    let trt_w = select(0.35, 0.065, hl);
    // TRT passes through the fibre twice, so it carries the fibre's absorption (UE HairBxDF:
    // T = BaseColor^(0.8 / cos) per pass): about the base colour itself, never brighter. sqrt(base)
    // lifted dark hair's lobe ~5x (0.04 -> 0.2): in sun, dark-haired players read as grey/white
    // noisy hair, brighter than the cobbles (trailer f10/d5, render lead v24).
    let tint = select(max(base, vec3<f32>(0.0)), pow(max(base, vec3<f32>(1e-4)), vec3<f32>(0.8)), hl);
    let strand = hair_value;
    let t2 = normalize(S + N * (-0.1 + (strand - 0.5) * 0.2));
    let e = 48.0;
    let norm = (e + 2.0) / (8.0 * PI_AV);
    for (var i = 0u; i < view_bindings::lights.n_directional_lights; i = i + 1u) {
        // OpenHL: HL pseudo lights (directional flag bit 4) light no surface.
        if (view_bindings::lights.directional_lights[i].flags & 16u) != 0u { continue; }
        let L = view_bindings::lights.directional_lights[i].direction_to_light;
        let H = normalize(L + V);
        let th = dot(t2, H);
        let spec = pow(sqrt(max(1.0 - th * th, 0.0)), e) * norm;
        let nl = clamp(dot(N, L) * 0.75 + 0.25, 0.0, 1.0);
        o += sun(i, P, N, frag, mesh_flags) * tint * (trt_w * spec * nl * (0.5 + strand));
        // Light from behind the hair toward the eye. Its shadow is taken 5 cm toward the light,
        // past the hair's own cards, so walls and the head still block it.
        let back = pow(clamp(dot(-L, V), 0.0, 1.0), 6.0);
        if back > 0.001 {
            let sp = vec4<f32>(P.xyz + L * 0.05, 1.0);
            o += sun(i, sp, L, frag, mesh_flags) * base * (0.6 * back / PI_AV);
        }
    }
    return o;
}

// SKIN: pre-integrated skin (Penner) for the sun: the diffuse wraps past the terminator by
// curvature x scatter radius, per channel by T_Base_SSP's falloff (red furthest), tinted by its
// subsurface colour (av.colors[11]); what Lambert misses is added on top of Bevy's lighting.
fn skin_extra(P: vec4<f32>, N: vec3<f32>, base: vec3<f32>, curv: f32, frag: vec2<f32>, mesh_flags: u32) -> vec3<f32> {
    var o = vec3<f32>(0.0);
    let k = clamp(curv * av.scalars[2].x, 0.0, 1.0);
    // The profile's FalloffColor (T_Base_SSP: 1, 0.433, 0.37); the old builds had no per-head profile.
    var falloff = vec3<f32>(1.0, 0.433, 0.37);
    if fx(FX_SKIN_HL_SURFACE) && dot(av.skin[0].rgb, av.skin[0].rgb) > 0.0 {
        falloff = av.skin[0].rgb;
    }
    let w = k * falloff * 0.6;
    let tint = av.colors[11].rgb * av.scalars[2].y * skin_scatter * (1.0 - painted_hair);
    for (var i = 0u; i < view_bindings::lights.n_directional_lights; i = i + 1u) {
        // OpenHL: HL pseudo lights (directional flag bit 4) light no surface.
        if (view_bindings::lights.directional_lights[i].flags & 16u) != 0u { continue; }
        let L = view_bindings::lights.directional_lights[i].direction_to_light;
        let nl = dot(N, L);
        let wrapped = clamp((vec3<f32>(nl) + w) / (vec3<f32>(1.0) + w), vec3<f32>(0.0), vec3<f32>(1.0));
        let d = max(wrapped - vec3<f32>(clamp(nl, 0.0, 1.0)), vec3<f32>(0.0));
        if any(d > vec3<f32>(0.0)) {
            o += sun(i, P, N, frag, mesh_flags) * base * tint * d * (0.5 / PI_AV);
        }
    }
    return o;
}

// EYE: EyeBxDF's iris caustic (Power = lerp(12, 1, IrisNoL); Caustic = 0.8 + 0.2 (Power + 1)
// pow(CausticNoL, Power)) on the iris's Lambert term, which replaces the cornea-normal Lambert
// Bevy computed for those texels.
fn eye_extra(P: vec4<f32>, N: vec3<f32>, base: vec3<f32>, frag: vec2<f32>, mesh_flags: u32) -> vec3<f32> {
    var o = vec3<f32>(0.0);
    if iris_mask <= 0.0 || dot(eye_axis, eye_axis) < 0.5 {
        return o;
    }
    // The iris is concave (its normal leans toward the axis); the caustic normal is the cornea's
    // focus, leaning the other way.
    let iris_n = normalize(eye_axis - eye_off * 0.5);
    let caustic_n = normalize(eye_axis + eye_off * 0.8);
    for (var i = 0u; i < view_bindings::lights.n_directional_lights; i = i + 1u) {
        // OpenHL: HL pseudo lights (directional flag bit 4) light no surface.
        if (view_bindings::lights.directional_lights[i].flags & 16u) != 0u { continue; }
        let L = view_bindings::lights.directional_lights[i].direction_to_light;
        let inl = clamp(dot(iris_n, L), 0.0, 1.0);
        let power = mix(12.0, 1.0, inl);
        let caustic = 0.8 + 0.2 * (power + 1.0) * pow(clamp(dot(caustic_n, L), 0.0, 1.0), power);
        let delta = inl * caustic - clamp(dot(N, L), 0.0, 1.0);
        o += sun(i, P, N, frag, mesh_flags) * base * (delta * iris_mask / PI_AV);
    }
    return o;
}

// CLOTH: UE ClothBxDF's sheen lobe (Spec2 = D_InvGGX x Vis_Cloth x F_Schlick(fuzz colour)),
// weighted by the regions' cloth amount. `cloth_sheen` is WP-A's (hlmaterial/cloth_lib.wgsl).
fn cloth_extra(P: vec4<f32>, N: vec3<f32>, V: vec3<f32>, base: vec3<f32>, roughness: f32, frag: vec2<f32>, mesh_flags: u32) -> vec3<f32> {
    var o = vec3<f32>(0.0);
    if cloth_fuzz <= 0.0 {
        return o;
    }
    let fuzz_color = base * cloth_scatter;
    for (var i = 0u; i < view_bindings::lights.n_directional_lights; i = i + 1u) {
        // OpenHL: HL pseudo lights (directional flag bit 4) light no surface.
        if (view_bindings::lights.directional_lights[i].flags & 16u) != 0u { continue; }
        let L = view_bindings::lights.directional_lights[i].direction_to_light;
        let nl = clamp(dot(N, L), 0.0, 1.0);
        if nl > 0.0 {
            let H = normalize(L + V);
            o += sun(i, P, N, frag, mesh_flags) * cloth_sheen(fuzz_color, roughness, N, V, L, H) * (nl * cloth_fuzz);
        }
    }
    return o;
}

// SKIN (character-look pass): MF_Skin's surface (kit graph `MF_Skin`, High quality, not T3):
// - Normal = BlendAngleCorrectedNormals(Skin Normal, lerp((0,0,1), Detail Normal(UV x Detail Scale),
//   Detail Mask.G x Detail Amount)): T_Skin_N pores over the face's own normal map;
// - Specular = lerp(Skin Spec Min, Max, SRXO.R) (UE F0 = 0.08 x spec -> Bevy reflectance sqrt(spec / 2));
// - Roughness = SRXO.G x Skin Roughness Scale + (Detail Roughness.A x Detail Mask.G x Detail Amount
//   - 0.1) + Edge Roughness x Fresnel(exp 2) of the final normal ("Skin PeachFuzz": rougher toward the
//   silhouette), then the subsurface profile's dual-lobe factor (colors[11].a);
// - Opacity (the SSS amount) = lerp(Skin Scatter Min, Max, SRXO.B).
// render::shading's constants (reflectance 0.42, roughness >= 0.5) stay underneath for skin without
// an SRXO (and as the `OPENHL_SKIN_HL_SURFACE=0` A/B).
// MF_WrinkleMap / MF_WrinkleCompute (kit graphs). Set weights M1..4 = clamp(sum over that set's three
// mask textures of dot(mask.rgb, region weights)) (MF_WrinklePram), NonActive = 1 - clamp(sum M).
// Blend = lerp(additive, replace, clamp((sum M - 1) x 20)) with additive = sum Map_i M_i + Base x
// NonActive and replace = lerp(lerp(lerp(lerp(Map1, Map2, M2), Map3, M3), Map4, M4), Base, NonActive).
// Normal: Base 0.5, Remap 1 -> n = (blend - 0.5) x 2 (a tangent-space delta, x3 with a positive
// WrinkleMapOffset, faded out by a negative one). Cavity: Base 0.25, Remap 4 -> the diffuse multiplier
// (r^4 min r with a positive offset, 1 with a negative one). Fills `skin_cavity`, returns n.
fn skin_wrinkle(uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>) -> vec3<f32> {
    var m = vec4<f32>(0.0);
    for (var j = 0u; j < 12u; j = j + 1u) {
        let w = av.wrinkle[j].xyz;
        if any(w > vec3<f32>(0.0)) {
            let s = dot(tw(8u + j, uv, dx, dy).rgb, w);
            switch j / 3u {
                case 0u: { m.x += s; }
                case 1u: { m.y += s; }
                case 2u: { m.z += s; }
                default: { m.w += s; }
            }
        }
    }
    m = clamp(m, vec4<f32>(0.0), vec4<f32>(1.0));
    let total = m.x + m.y + m.z + m.w;
    let inactive = 1.0 - clamp(total, 0.0, 1.0);
    let overlap = clamp((total - 1.0) * 20.0, 0.0, 1.0);
    let off = av.wrinkle[0].w;
    let pos = max(off, 0.0);
    let neg = max(-off, 0.0);
    var nm = array<vec3<f32>, 4>(vec3<f32>(0.5), vec3<f32>(0.5), vec3<f32>(0.5), vec3<f32>(0.5));
    var cv = array<vec3<f32>, 4>(vec3<f32>(0.25), vec3<f32>(0.25), vec3<f32>(0.25), vec3<f32>(0.25));
    for (var i = 0u; i < 4u; i = i + 1u) {
        if m[i] > 0.0 {
            nm[i] = tw(i, uv, dx, dy).rgb;
            cv[i] = tw(4u + i, uv, dx, dy).rgb;
        }
    }
    let add_n = nm[0] * m.x + nm[1] * m.y + nm[2] * m.z + nm[3] * m.w + vec3<f32>(0.5) * inactive;
    let rep_n = mix(mix(mix(mix(nm[0], nm[1], m.y), nm[2], m.z), nm[3], m.w), vec3<f32>(0.5), inactive);
    var n = (mix(add_n, rep_n, overlap) - 0.5) * 2.0;
    n = mix(mix(n, n * 3.0, pos), vec3<f32>(0.0), neg);
    let add_c = cv[0] * m.x + cv[1] * m.y + cv[2] * m.z + cv[3] * m.w + vec3<f32>(0.25) * inactive;
    let rep_c = mix(mix(mix(mix(cv[0], cv[1], m.y), cv[2], m.z), cv[3], m.w), vec3<f32>(0.25), inactive);
    let r = mix(add_c, rep_c, overlap) * 4.0;
    skin_cavity = mix(mix(r, min(r * r * r * r, r), pos), vec3<f32>(1.0), neg);
    return n;
}

fn skin_surface(in: VertexOutput, uv: vec2<f32>, uv_dx: vec2<f32>, uv_dy: vec2<f32>, pbr: ptr<function, PbrInput>) {
    let detail = has(F_DETAIL);
    let ds = av.skin[1].x;
    let duv = uv * ds;
    let ddx = uv_dx * ds;
    let ddy = uv_dy * ds;
    var pore = 0.0;
    if detail {
        pore = ts(13u, uv).g * av.skin[0].w;
    }
#ifdef VERTEX_TANGENTS
    if detail && fx(FX_SKIN_DETAIL_N) {
        let d = (tsg(11u, duv, ddx, ddy).rg * 2.0 - 1.0) * pore;
        let N0 = (*pbr).N;
        let t = normalize(in.world_tangent.xyz - N0 * dot(N0, in.world_tangent.xyz));
        let bt = cross(N0, t) * sign(in.world_tangent.w);
        // UE normal maps are green-down (as the cloth swatches above).
        (*pbr).N = normalize(N0 + t * d.x - bt * d.y);
    }
    if has(F_WRINKLE) && fx(FX_SKIN_WRINKLE) && av.wrinkle[1].w > 0.0 {
        let n = skin_wrinkle(uv, uv_dx, uv_dy);
        let N0 = (*pbr).N;
        let t = normalize(in.world_tangent.xyz - N0 * dot(N0, in.world_tangent.xyz));
        let bt = cross(N0, t) * sign(in.world_tangent.w);
        // MF_Skin: Normalize(skin normal + MF_WrinkleMap Normal), tangent space (UE green-down).
        (*pbr).N = normalize(N0 + t * n.x - bt * n.y + N0 * n.z);
    }
#endif
    if !has(F_SRXO) || !fx(FX_SKIN_HL_SURFACE) {
        return;
    }
    let s = ts(10u, uv);
    let q = av.scalars[3];
    let spec = clamp(mix(q.x, q.y, s.r), 0.0, 1.0);
    (*pbr).material.reflectance = vec3<f32>(sqrt(spec * 0.5));
    var rough = s.g * q.z;
    if detail {
        rough += tsg(12u, duv, ddx, ddy).a * pore - 0.1;
    }
    let nv = clamp(dot((*pbr).N, (*pbr).V), 0.0, 1.0);
    rough += q.w * (1.0 - nv) * (1.0 - nv);
    (*pbr).material.perceptual_roughness = clamp(clamp(rough, 0.0001, 1.0) * av.colors[11].a, 0.045, 1.0);
    skin_scatter = clamp(mix(av.scalars[2].z, av.scalars[2].w, s.b), 0.0, 1.0);
}

// <rig> generated from render/charrig.rs RIG (test `wgsl_rig_constants_match`)
const RIG_P0: vec3<f32> = vec3<f32>(1.42235, 0.02354, 1.46667);
const RIG_D0: vec3<f32> = vec3<f32>(-0.91222, 0.00001, -0.40970);
const RIG_L0: vec4<f32> = vec4<f32>(0.76604, 2.00000, 0.04800, 0.01200);
const RIG_S0: vec2<f32> = vec2<f32>(0.50000, 1.0);
const RIG_P1: vec3<f32> = vec3<f32>(-0.02876, 0.92407, 1.45513);
const RIG_D1: vec3<f32> = vec3<f32>(0.07059, -0.91300, -0.40181);
const RIG_L1: vec4<f32> = vec4<f32>(0.64279, 1.50000, 1.60000, 1.20000);
const RIG_S1: vec2<f32> = vec2<f32>(0.50000, 0.0);
const RIG_P2: vec3<f32> = vec3<f32>(-0.07059, -1.07011, 1.49863);
const RIG_D2: vec3<f32> = vec3<f32>(0.05799, 0.94082, -0.33392);
const RIG_L2: vec4<f32> = vec4<f32>(0.64279, 1.50000, 1.60000, 1.20000);
const RIG_S2: vec2<f32> = vec2<f32>(0.50000, 0.0);
const RIG_P3: vec3<f32> = vec3<f32>(-0.29470, -0.02024, 2.02197);
const RIG_D3: vec3<f32> = vec3<f32>(0.43957, -0.00901, -0.89816);
const RIG_L3: vec4<f32> = vec4<f32>(0.76604, 1.20000, 0.56000, 0.40000);
const RIG_S3: vec2<f32> = vec2<f32>(1.00000, 0.0);
const RIG_COLOR: vec3<f32> = vec3<f32>(1.00000, 0.94528, 0.89517);
// </rig>

// HL's character light rig (render/charrig.rs, `BP_Avatar_Dynamic_LightRig`): four shadowless spot
// lights on lighting channel 1, hung from the actor (origin at the capsule centre, here from the
// feet: the avatar mesh's origin), so they light the character and nothing around it. Per light:
// RIG_P position (m: forward, right, up), RIG_D spot axis, RIG_L (cos outer angle, radius m, day cd,
// night cd), RIG_S (specular scale, fill flag). The MeshTag carries the actor's facing in the mesh's
// own frame, the gain (HL's eye adaptation x scenario), the fill percentage and the night lerp.
fn rig_one(P: vec3<f32>, N: vec3<f32>, V: vec3<f32>, diffuse: vec3<f32>, F0: vec3<f32>, alpha: f32, origin: vec3<f32>, fw: vec3<f32>, rt: vec3<f32>, lp: vec3<f32>, ld: vec3<f32>, l: vec4<f32>, s: vec2<f32>, night: f32, fill: f32) -> vec3<f32> {
    let lpos = origin + fw * lp.x + rt * lp.y + vec3<f32>(0.0, lp.z, 0.0);
    let axis = fw * ld.x + rt * ld.y + vec3<f32>(0.0, ld.z, 0.0);
    let tl = lpos - P;
    let d2 = max(dot(tl, tl), 1e-4);
    let L = tl * inverseSqrt(d2);
    // UE: inverse square with the radius window (1 - (d/R)^4)^2, spot (saturate((cos - cos outer) /
    // (1 - cos outer)))^2 (inner cone 0).
    let q = d2 / (l.y * l.y);
    let win = clamp(1.0 - q * q, 0.0, 1.0);
    let sp = clamp((dot(-L, axis) - l.x) / (1.0 - l.x), 0.0, 1.0);
    let nl = clamp(dot(N, L), 0.0, 1.0);
    let cd = mix(l.z, l.w, night) * select(1.0, fill, s.y > 0.5);
    let e = cd * win * win * sp * sp * nl / d2;
    if e <= 0.0 {
        return vec3<f32>(0.0);
    }
    let H = normalize(L + V);
    let nh = clamp(dot(N, H), 0.0, 1.0);
    let nv = clamp(dot(N, V), 1e-4, 1.0);
    let a2 = alpha * alpha;
    let dd = nh * nh * (a2 - 1.0) + 1.0;
    let D = a2 / (PI_AV * dd * dd);
    let vis = 0.5 / max(nl * (nv * (1.0 - alpha) + alpha) + nv * (nl * (1.0 - alpha) + alpha), 1e-4);
    let F = F0 + (vec3<f32>(1.0) - F0) * pow(1.0 - clamp(dot(L, H), 0.0, 1.0), 5.0);
    return e * (diffuse / PI_AV + D * vis * F * s.x);
}

fn rig_light(instance: u32, P: vec3<f32>, N: vec3<f32>, V: vec3<f32>, albedo: vec3<f32>, metallic: f32, reflectance: vec3<f32>, perceptual_roughness: f32) -> vec3<f32> {
    let tag = mesh_functions::get_tag(instance);
    let g = (tag >> 10u) & 255u;
    if g == 0u {
        return vec3<f32>(0.0);
    }
    let a = f32(tag & 1023u) / 1024.0 * 2.0 * PI_AV;
    let gain = exp2((f32(g) - 128.0) / 8.0);
    let fill = f32((tag >> 18u) & 127u) * 0.02;
    let night = f32((tag >> 25u) & 127u) / 127.0;
    let m = mesh_functions::get_world_from_local(instance);
    let origin = m[3].xyz;
    let fv = (m * vec4<f32>(cos(a), 0.0, sin(a), 0.0)).xyz;
    let fw = normalize(vec3<f32>(fv.x, 0.0, fv.z) + vec3<f32>(0.0, 0.0, 1e-6));
    let rt = cross(fw, vec3<f32>(0.0, 1.0, 0.0));
    let diffuse = albedo * (1.0 - metallic);
    let F0 = 0.16 * reflectance * reflectance * (1.0 - metallic) + albedo * metallic;
    let alpha = clamp(perceptual_roughness * perceptual_roughness, 0.002, 1.0);
    var o = rig_one(P, N, V, diffuse, F0, alpha, origin, fw, rt, RIG_P0, RIG_D0, RIG_L0, RIG_S0, night, fill);
    o += rig_one(P, N, V, diffuse, F0, alpha, origin, fw, rt, RIG_P1, RIG_D1, RIG_L1, RIG_S1, night, fill);
    o += rig_one(P, N, V, diffuse, F0, alpha, origin, fw, rt, RIG_P2, RIG_D2, RIG_L2, RIG_S2, night, fill);
    o += rig_one(P, N, V, diffuse, F0, alpha, origin, fw, rt, RIG_P3, RIG_D3, RIG_L3, RIG_S3, night, fill);
    // world::light_units::EXPOSURE_GAIN (HL candela -> our photometric scale), then the view exposure.
    return o * RIG_COLOR * gain * 0.071794 * view.exposure;
}

// SKIN: subsurface scattering for every light. HL blurs the diffuse lighting of SubsurfaceProfile
// pixels in screen space (separable SSS, ~1.2 cm per the profile, red widest), scaled by the scatter
// amount; that removes the sub-centimetre normal detail (pores, the normal map's fine creases) from
// diffuse light, while the specular keeps it. Bevy's lighting is linear in the albedo, so the
// albedo is split per channel: the scattered share (scatter x FalloffColor) is lit with the
// geometric normal and no specular, the rest (and all of the specular) with the detailed normal.
// Two lighting passes on skin pixels only.
fn skin_lighting(pbr: PbrInput) -> vec4<f32> {
    let w = clamp(skin_scatter * av.skin[0].rgb * (1.0 - painted_hair), vec3<f32>(0.0), vec3<f32>(1.0));
    let albedo = pbr.material.base_color.rgb;
    var sharp = pbr;
    sharp.material.base_color = vec4<f32>(albedo * (vec3<f32>(1.0) - w), pbr.material.base_color.a);
    let a = apply_pbr_lighting(sharp);
    if all(w <= vec3<f32>(0.0)) {
        return a;
    }
    var soft = pbr;
    soft.material.base_color = vec4<f32>(albedo * w, pbr.material.base_color.a);
    soft.material.reflectance = vec3<f32>(0.0);
    soft.material.emissive = vec4<f32>(0.0);
    soft.material.clearcoat = 0.0;
    soft.material.specular_transmission = 0.0;
    soft.material.diffuse_transmission = 0.0;
    soft.N = pbr.world_normal;
    soft.clearcoat_N = pbr.world_normal;
    let b = apply_pbr_lighting(soft);
    return vec4<f32>(a.rgb + b.rgb, a.a);
}

@fragment
fn fragment(in: VertexOutput, @builtin(front_facing) is_front: bool) -> FragmentOutput {
    load_material(in.instance_index);
    var pbr_input = pbr_input_from_standard_material(in, is_front);
#ifdef VERTEX_UVS_A
    let uv = in.uv;
#else
    let uv = vec2<f32>(0.0);
#endif
    // Screen-space derivatives, taken in uniform control flow for the modes below.
    let frame = uv_frame(in.world_position.xyz, uv);
    let uv_dx = dpdx(uv);
    let uv_dy = dpdy(uv);
    let curv = length(fwidth(in.world_normal)) / max(length(fwidth(in.world_position.xyz)), 1e-5);
    // SkinFX texture gradients (cm), in uniform control flow.
    let sfx_dqx = dpdx(in.world_position.xyz * 100.0);
    let sfx_dqy = dpdy(in.world_position.xyz * 100.0);
    // rc181: a painted character is cut to its canvas (and drawn with its own normals).
    let portrait = portrait_on();
    if portrait && !portrait_keep(in.world_position.xyz) {
        discard;
    }
    var base = pbr_input.material.base_color;
    // Debug views (OPENHL_AVATAR_DEBUG): 10+k = texture slot k's rgb, 30+k = its alpha.
    if av.debug >= 10u {
        let k = (av.debug - 10u) % 20u;
        var t = vec4<f32>(0.0);
        switch k {
            case 0u: { t = ts(0u, uv); }
            case 1u: { t = ts(1u, uv); }
            case 2u: { t = ts(2u, uv); }
            case 3u: { t = ts(3u, uv); }
            case 4u: { t = ts(4u, uv); }
            case 5u: { t = ts(5u, uv); }
            case 6u: { t = ts(6u, uv); }
            case 7u: { t = ts(7u, uv); }
            case 8u: { t = ts(8u, uv); }
            default: { t = ts(9u, uv); }
        }
        var out_dbg: FragmentOutput;
        out_dbg.color = select(vec4<f32>(t.rgb, 1.0), vec4<f32>(t.aaa, 1.0), av.debug >= 30u);
        return out_dbg;
    }
    var hair_s = vec3<f32>(0.0);
    switch av.mode {
        case 1u: {
            base = vec4<f32>(skin(uv), base.a);
            skin_surface(in, uv, uv_dx, uv_dy, &pbr_input);
            base = vec4<f32>(base.rgb * skin_cavity, base.a);
            // HL's hair-cap layer SRXO is (0.4, 0.7, ...): a rough, weak highlight.
            pbr_input.material.perceptual_roughness = mix(pbr_input.material.perceptual_roughness, 0.75, painted_hair);
            pbr_input.material.reflectance = pbr_input.material.reflectance * (1.0 - 0.7 * painted_hair);
        }
        case 2u: {
            base = hair(uv);
            // The same edge fade as the prepass (both only with the view's normal prepass).
            var nv2 = 1.0;
#ifdef NORMAL_PREPASS
            let nd = dot(pbr_input.V, normalize(in.world_normal));
            nv2 = nd * nd;
#endif
            base.a *= hair_edge(uv, nv2);
            if !hair_keep(base.a, in.position.xy) {
                discard;
            }
            base.a = 1.0;
            hair_fibre = clamp(base.rgb, vec3<f32>(0.001), vec3<f32>(0.999));
            if !fx(FX_HAIR_LINEAR_ALBEDO) && !fx(FX_HAIR_RC45) {
                // MM_HairSheet's BaseColor is the colour x LinearInterpolate_12 = lerp(0.5,
                // lerp(0.2, 2.0, cos(2.5 pi lum / 4 + 7 pi / 8) + 1.1), Scatter 1): ~0.5 for mid and
                // dark colours (lime 0.39 -> 0.51, dark brown 0.06 -> 0.45). MSM_Hair's diffuse is then
                // sqrt(BaseColor) x Metallic, Metallic = Desaturation_0 x Scatter (the luminance).
                hair_fibre = min(hair_fibre * hair_brightness(hair_lum), vec3<f32>(1.0));
                base = vec4<f32>(sqrt(hair_fibre) * hair_lum, base.a);
            } else if !fx(FX_HAIR_LINEAR_ALBEDO) {
                // MM_HairSheet is MSM_Hair (Scatter 1 > 0): UE's HairShading has no Lambert base. Its
                // diffuse is the Kajiya-Kay multiple-scatter hack, sqrt(BaseColor) x GBuffer.Metallic,
                // and HL's graph writes Metallic = Desaturation(BaseColor) x Scatter (the colour's
                // luminance). Lit as Lambert albedo the fibre colour itself read ~1.5x brighter and far
                // more saturated: HL's lime HairColorFemale023 (0.28, 0.61, 0.11) drew as neon green;
                // this gives (0.26, 0.39, 0.17), and dark hair stays near-black under its specular.
                let lum = dot(hair_fibre, vec3<f32>(0.3, 0.59, 0.11));
                base = vec4<f32>(sqrt(hair_fibre) * lum, base.a);
            }
            // Strand direction: up the THV root->tip gradient (data-driven, whatever the sheet's
            // layout), the V axis where the gradient is flat.
            var g = vec2<f32>(0.0);
            if has(F_THV) {
                let dim = vec2<f32>(tdim1());
                let lod = max(log2(max(dim.x, dim.y) / 256.0), 0.0);
                let e = 1.0 / 256.0;
                g = vec2<f32>(
                    tsl1(uv + vec2<f32>(e, 0.0), lod).r - tsl1(uv - vec2<f32>(e, 0.0), lod).r,
                    tsl1(uv + vec2<f32>(0.0, e), lod).r - tsl1(uv - vec2<f32>(0.0, e), lod).r,
                );
            }
            let gl = length(g);
            let dir_uv = select(vec2<f32>(0.0, 1.0), g / max(gl, 1e-6), gl > 0.02);
            let N = pbr_input.N;
            var s = frame.dpdu * dir_uv.x + frame.dpdv * dir_uv.y;
            s = s - N * dot(N, s);
            let sl = length(s);
            // Never Bevy's own mesh-tangent frame (degenerate on chunk hair: NaN patches).
            pbr_input.anisotropy_strength = 0.0;
            let any_t = normalize(cross(N, select(vec3<f32>(1.0, 0.0, 0.0), vec3<f32>(0.0, 1.0, 0.0), abs(N.x) > 0.9)));
            pbr_input.anisotropy_T = any_t;
            pbr_input.anisotropy_B = cross(N, any_t);
            if sl > 1e-8 {
                hair_s = s / sl;
                if fx(FX_HAIR_ANISO) {
                    // Bevy's anisotropic GGX stretches the lobe along anisotropy_T: across the
                    // strands, which is how a fibre's highlight band runs.
                    pbr_input.anisotropy_strength = 0.8;
                    pbr_input.anisotropy_T = normalize(cross(N, hair_s));
                    pbr_input.anisotropy_B = hair_s;
                    var hr = av.scalars[0].z;
                    if fx(FX_HAIR_HL_PARAMS) {
                        // MM_HairSheet: Roughness = lerp(Hair Roughness, Dye Roughness, DAO.R x Dye Opacity).
                        hr = mix(hr, av.scalars[1].x, clamp(ts(0u, uv).r * av.scalars[0].x, 0.0, 1.0));
                    }
                    pbr_input.material.perceptual_roughness = clamp(hr, 0.3, 0.55);
                }
            }
        }
        case 3u: {
            let iuv = eye_refract(uv, frame, pbr_input.N, pbr_input.V);
            base = vec4<f32>(eye(uv, iuv), base.a);
            if fx(FX_EYE_WET) {
                // MM_Eye `Sclera Spec` / `Iris Spec` (UE F0 = spec x 0.08 -> Bevy reflectance
                // sqrt(spec / 2)) under the clear-coat cornea; a near-mirror wet surface.
                let spec = mix(av.scalars[1].w, av.scalars[2].x, iris_mask);
                pbr_input.material.reflectance = vec3<f32>(sqrt(max(spec, 0.0) * 0.5));
                pbr_input.material.perceptual_roughness = mix(0.2, 0.12, iris_mask);
            }
        }
        case 4u: {
            base = vec4<f32>(cloth(uv), base.a);
            // Fabric surface from the swatches: MRAB roughness / metal / AO (over the garment's own
            // packed roughness), and the tiled swatch normal on top of the garment normal.
            pbr_input.material.perceptual_roughness = clamp(mix(pbr_input.material.perceptual_roughness, cloth_mra.y, 0.75), 0.089, 1.0);
            pbr_input.material.metallic = cloth_mra.x;
            pbr_input.diffuse_occlusion *= cloth_mra.z;
#ifdef VERTEX_TANGENTS
            let t = normalize(in.world_tangent.xyz - pbr_input.N * dot(pbr_input.N, in.world_tangent.xyz));
            let bt = cross(pbr_input.N, t) * sign(in.world_tangent.w);
            // UE normal maps are green-down (hlmaterial flips Y the same way).
            pbr_input.N = normalize(pbr_input.N + t * cloth_n.x - bt * cloth_n.y);
#endif
            if fx(FX_CLOTH_SHEEN) {
                // UE: Specular = lerp(GGX, sheen, Cloth); the GGX part is Bevy's, so thin it.
                pbr_input.material.reflectance = pbr_input.material.reflectance * (1.0 - 0.5 * clamp(cloth_fuzz, 0.0, 1.0));
            }
        }
        default: {}
    }
    // SkinFX: the surface parts (ice, stone, desaturation) before lighting, emissive after.
    var sfx: SkinFxSurface;
    sfx.em_display = vec3<f32>(0.0);
    sfx.em_scene = vec3<f32>(0.0);
    if portrait {
        pbr_input.N = portrait_normal(pbr_input.N);
        pbr_input.world_normal = portrait_normal(pbr_input.world_normal);
    }
    let sid = select(sfx_id(), 0u, portrait);
    if sid != 0u {
        sfx.base = base.rgb;
        sfx.rough = pbr_input.material.perceptual_roughness;
        sfx.metal = pbr_input.material.metallic;
        sfx.N = pbr_input.N;
        sfx.ao = pbr_input.diffuse_occlusion.x;
        let P = in.world_position.xyz;
        let V = pbr_input.V;
        let N = pbr_input.N;
        switch sid {
            case 1u: { sfx.em_display = sfx_force(P, N, V, sfx_dqx, sfx_dqy); }
            case 2u: { sfx.em_display = sfx_crucio(P, N, normalize(in.world_normal), V, sfx_dqx, sfx_dqy); }
            case 3u: { sfx_deepfreeze(&sfx, P, N, V, sfx_dqx, sfx_dqy); }
            case 4u: { sfx.em_display = sfx_arresto(P, N, V, sfx_dqx, sfx_dqy); }
            case 5u: { sfx_disillusion(&sfx, P, N, V, sfx_dqx, sfx_dqy); }
            case 6u: { sfx_petrify(&sfx, P, N, sfx_dqx, sfx_dqy); }
            case 7u: { sfx_unblockable(&sfx, P, N, V, sfx_dqx, sfx_dqy); }
            default: {}
        }
        base = vec4<f32>(sfx.base, base.a);
        pbr_input.material.perceptual_roughness = clamp(sfx.rough, 0.045, 1.0);
        pbr_input.material.metallic = clamp(sfx.metal, 0.0, 1.0);
        pbr_input.N = normalize(sfx.N);
        // A Disillusionment copy carries a token specular transmission only to draw in the
        // transmissive phase (skinfx.rs `ROUTE_TRANSMISSION`): Bevy's own transmission term off.
        pbr_input.material.specular_transmission = 0.0;
    }
    pbr_input.material.base_color = alpha_discard(pbr_input.material, base);

    var out: FragmentOutput;
    if av.debug != 0u {
        out.color = vec4<f32>(base.rgb, 1.0);
    } else {
        let albedo = pbr_input.material.base_color.rgb;
        if av.mode == MODE_SKIN && fx(FX_SKIN_SSS_ALL) && sid == 0u {
            out.color = skin_lighting(pbr_input);
        } else {
            out.color = apply_pbr_lighting(pbr_input);
        }
        let P = pbr_input.world_position;
        let N = pbr_input.N;
        let frag = in.position.xy;
        // HL's character light rig (channel 1): a direct-light term like the extras below.
        var extra = rig_light(in.instance_index, P.xyz, N, pbr_input.V, albedo, pbr_input.material.metallic, pbr_input.material.reflectance, pbr_input.material.perceptual_roughness);
        switch av.mode {
            case 1u: {
                if fx(FX_SKIN_SSS) {
                    extra = skin_extra(P, N, albedo, curv, frag, pbr_input.flags);
                }
            }
            case 2u: {
                if fx(FX_HAIR_KK) && dot(hair_s, hair_s) > 0.5 {
                    extra = hair_extra(P, N, pbr_input.V, hair_s, select(albedo, hair_fibre, !fx(FX_HAIR_LINEAR_ALBEDO)), frag, pbr_input.flags);
                }
            }
            case 3u: {
                if fx(FX_EYE_CAUSTIC) {
                    extra = eye_extra(P, N, albedo, frag, pbr_input.flags);
                }
            }
            case 4u: {
                if fx(FX_CLOTH_SHEEN) {
                    extra = cloth_extra(P, N, pbr_input.V, albedo, pbr_input.material.perceptual_roughness, frag, pbr_input.flags);
                }
            }
            default: {}
        }
        // OPENHL_PBR_DEBUG single-term views (vendored bevy_pbr): the avatar extras (skin SSS,
        // hair strand highlight / backlight, eye caustic, cloth sheen) are direct-light terms, so
        // they belong to the `direct` view only; every other view shows its term alone.
#ifdef OPENHL_PBR_DEBUG_IVOL
        extra = vec3<f32>(0.0);
#endif
#ifdef OPENHL_PBR_DEBUG_ENVD
        extra = vec3<f32>(0.0);
#endif
#ifdef OPENHL_PBR_DEBUG_ENVS
        extra = vec3<f32>(0.0);
#endif
#ifdef OPENHL_PBR_DEBUG_AMBIENT
        extra = vec3<f32>(0.0);
#endif
#ifdef OPENHL_PBR_DEBUG_EMISSIVE
        extra = vec3<f32>(0.0);
#endif
#ifdef OPENHL_PBR_DEBUG_TRANSMITTED
        extra = vec3<f32>(0.0);
#endif
#ifdef OPENHL_PBR_DEBUG_NONE
        extra = vec3<f32>(0.0);
#endif
        out.color = vec4<f32>(max(out.color.rgb + extra, vec3<f32>(0.0)), out.color.a);
        // SkinFX emissive: display-referred x the pack's gain (HL's exposure adaptation, as spell
        // VFX), scene-referred x EXPOSURE_GAIN (world/mod.rs light_units) x the view's exposure.
        let sfx_em = max(sfx.em_display, vec3<f32>(0.0)) * av.skinfx[3].w + max(sfx.em_scene, vec3<f32>(0.0)) * 0.071794 * view.exposure;
        let refract = select(0.0, clamp(av.skinfx[7].z, 0.0, 1.0), sid == SFX_DISILLUSION);
        if refract > 0.0 {
            // Disillusionment: the body (fogged as usual) gives way to the refracted scene (already
            // fogged at its own depth), the shell's emissive on top.
            let body = main_pass_post_lighting_processing(pbr_input, out.color);
            var w = 0.0;
            var graph_refr = 0.0;
            if av.skinfx[5].w >= 0.0 {
                // Graph port: HL's own opacity (translucent body: 1 - opacity shows the scene).
                let o = sfx_dis_opacity(in.world_position.xyz, pbr_input.N, pbr_input.V, sfx_dqx, sfx_dqy);
                w = 1.0 - o.x;
                graph_refr = o.y;
            } else {
                // The rim keeps a little of the (desaturated) body, so the silhouette reads as a
                // refracting shape rather than vanishing (RC39 by day: fully invisible).
                let rim = pow(1.0 - clamp(dot(pbr_input.N, pbr_input.V), 0.0, 1.0), 3.0);
                w = refract * (1.0 - 0.45 * rim);
            }
            let scene = sfx_refract(in.world_position.xyz, pbr_input.N, in.position.xy, sfx_dqx, sfx_dqy, graph_refr);
            out.color = vec4<f32>(mix(body.rgb, scene, w) + sfx_em, body.a);
        } else {
            out.color = vec4<f32>(out.color.rgb + sfx_em, out.color.a);
            out.color = main_pass_post_lighting_processing(pbr_input, out.color);
        }
    }
    return out;
}

#endif // PREPASS_PIPELINE
