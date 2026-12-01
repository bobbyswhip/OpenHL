// OpenHL WP-A layered environment masters (crates/client/src/hlmaterial/layers.rs).
//
// Extends the StandardMaterial hlmaterial built (its slots hold HL's *raw* textures: albedo,
// normal and the packed mask in the metallic-roughness slot, whose channels this shader reads
// in the master's own layout) with HL's math, transcribed from the Creator Kit master graphs at
// High material quality. Extra textures are in the extension's bindless slots `t0..t15`.
//
// Shared conventions:
// - UE normal maps (DirectX, green down) are unpacked like the StandardMaterial path (Y flipped).
// - UE BaseColor / Metallic / Roughness / Specular / AO are saturated at the end (the GBuffer
//   does that in UE). Specular s → Bevy reflectance sqrt(0.5 s) (F0 = 0.08 s = 0.16 r²).
// - AO goes into diffuse_occlusion with Bevy's own min(texture AO, SSAO) rule.
// - Vertex colours: HL's ATTRIBUTE_HL_VC, bound at the colour location (VERTEX_COLORS). Without
//   them (older caches) MOSS uses UE's colourless default (white) and the layer blends black
//   (layer A only), so a mesh never turns into its B/C layer for want of its painted mask.
//
// Modes (layers.rs MODE_*), each documented with its parameter vector layout in layers.rs:
// 1 BASIC   MM_BasicMRO / MM_BasicSRO
// 2 DETAIL  MM_BasicMRO_Detail / MM_BasicSRO_Detail
// 3 MOSS    M_P_DetailLayer_Moss_HRO
// 4 LAYERS2 MM_2LayersBlend
// 5 LAYERS3 MM_3layersBlend
// 6 FOLIAGE MM_Foliage_Master / crosshatch imposters (TwoSidedFoliage): StandardMaterial shading
//           + UE TwoSidedBxDF transmission (directional lights)
// 7 CLIFF   TEST_MM_CliffRocks_ObjectDistanceBlend_Moss_New (Overland cliffs and rocks)
// 8 MASKED  MM_BasicMROA / MM_BasicSROA (opacity from the packed mask, which sits in the
//           base-colour slot so Bevy's prepass / shadow cut-out uses it too)
// 9 CLOTH   MM_Cloth (colour-mask palette, FuzzyShading, flattened detail normal)
// 10 POM    MM_BlendPOM (layer A parallax-occlusion mapped, HeightLerp to B by vertex red)
// 11 LAMP   MM_LampInterior (parallax flame / interior picture under a top layer, always lit)
// 12 SIMPLE_MOSS MM_Blend_Detail_Moss (top-projected world moss on up-facing painted faces)
// 13 GLASS_OPAQUE MM_GlassOpaque (view-dependent fake glass panes)
// 14 RUGS   MM_HW_Rugs (colour-mask palette, worn patches, fuzz)
// 15 GLASS_TEX MM_Glass_Basic_Texture (translucent: fresnel opacity + dirt)
// 16 RIVERBANK MM_OL_RiverBank_A (object textures under a radius-tiled moss/dirt top layer)
// 17 WA_BLEND MM_WorldAligned_DetailBlend (two world-aligned layers by height over a UV0 base)
// 18 TRANSFIG MM_TransfigurationColorSwap_MROA (swatch recolour, metal/roughness variation, glow pulse)
// 19 CANDLE MM_Candles (Fresnel-shaped, flickering emissive)
// 20 LAYERED MM_LayeredDetailBlend (two DetailTexturing layers by vertex colour + double-layer distortion)
// 21 ICICLE MM_Icicle (parallax bubbles, fuzzy ice colour, up-facing frost)
// 22 WA_SRO MM_WorldAligned_SRO (world-aligned diffuse / normal / SRO)
// 23 CLOTH_MASKED MM_ClothMasked (palette, fuzz, flattened detail normal; mask in the base slot)
// 24 FLATTEN BaseFlattenMaterial with packed / separate property textures
// 25 PROP MM_Prop (mask selection, view-angle darkening, flickering Fresnel emissive)
// 26 SIMPLE straight-wired small masters (layers.rs SIMPLE table)
// 27 WORLD_GRID WorldGridMaterial; 28 PAINTING VFX_M_AmbientPainting
// 29 GLASS_FAKESPEC MM_Glass_Advanced_FakeSpec (sun fake specular, bump-offset content mask)
// 30 COBWEB MM_Cobweb_Additive / _Additive_Shimmer / _Masked (spider webs; layers.rs `cobweb`)

#import bevy_pbr::{
    pbr_fragment::pbr_input_from_standard_material,
    forward_io::{VertexOutput, FragmentOutput},
    pbr_functions::{apply_pbr_lighting, main_pass_post_lighting_processing, alpha_discard, calculate_tbn_mikktspace},
    pbr_types,
    pbr_types::PbrInput,
    pbr_bindings,
    lighting,
    mesh_view_bindings::view,
    mesh_view_bindings::lights,
    mesh_view_bindings::globals,
    mesh_view_types,
    mesh_types::MESH_FLAGS_SHADOW_RECEIVER_BIT,
    shadows,
    mesh_functions,
}
#import openhl::height_shadow::{HS_FIRST_M, HS_GROWTH, HS_MAX_M, HS_STEPS, HS_SUN_MATCH, hs_occlusion, hs_sun_fade, hs_sun_loss, hs_sun_loss_pbr, hs_uv}
#import openhl::imposter
#import openhl::wetness_view::openhl_wetness
#ifdef VISIBILITY_RANGE_DITHER
#import bevy_pbr::pbr_functions::visibility_range_dither
#endif
#ifdef SCREEN_SPACE_AMBIENT_OCCLUSION
#import bevy_pbr::mesh_view_bindings::screen_space_ambient_occlusion_texture
#endif
#ifdef BINDLESS
#import bevy_render::bindless::{bindless_samplers_filtering, bindless_textures_2d}
#import bevy_pbr::pbr_bindings::{material_indices, material_array}
#import bevy_pbr::mesh_bindings::mesh
#endif

struct LayersParams {
    mode: u32,
    flags: u32,
    tex: u32,
    gain: f32,
    v: array<vec4<f32>, 16>,
}

#ifdef BINDLESS
struct LayersIndices {
    params: u32,
    t0_: u32, s0_: u32, t1_: u32, s1_: u32, t2_: u32, s2_: u32, t3_: u32, s3_: u32,
    t4_: u32, s4_: u32, t5_: u32, s5_: u32, t6_: u32, s6_: u32, t7_: u32, s7_: u32,
    t8_: u32, s8_: u32, t9_: u32, s9_: u32, t10_: u32, s10_: u32, t11_: u32, s11_: u32,
    t12_: u32, s12_: u32, t13_: u32, s13_: u32, t14_: u32, s14_: u32, t15_: u32, s15_: u32,
    // terrain/heightshadow.rs HEIGHT_TEXTURE (the far terrain sun shadow)
    th: u32, sh: u32,
    // terrain/vt.rs HEIGHT / ALBEDO (the terrain blend)
    tvh: u32, svh: u32, tva: u32, sva: u32,
}
@group(#{MATERIAL_BIND_GROUP}) @binding(100) var<storage> layers_indices: array<LayersIndices>;
@group(#{MATERIAL_BIND_GROUP}) @binding(101) var<storage> layers_array: array<LayersParams>;
#else
@group(#{MATERIAL_BIND_GROUP}) @binding(50) var<uniform> layers_uniform: LayersParams;
@group(#{MATERIAL_BIND_GROUP}) @binding(51) var t0: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(52) var s0: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(53) var t1: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(54) var s1: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(55) var t2: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(56) var s2: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(57) var t3: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(58) var s3: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(59) var t4: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(60) var s4: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(61) var t5: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(62) var s5: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(63) var t6: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(64) var s6: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(65) var t7: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(66) var s7: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(67) var t8: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(68) var s8: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(69) var t9: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(70) var s9: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(71) var t10: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(72) var s10: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(73) var t11: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(74) var s11: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(75) var t12: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(76) var s12: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(77) var t13: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(78) var s13: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(79) var t14: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(80) var s14: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(81) var t15: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(82) var s15: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(83) var th: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(84) var sh: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(85) var tvh: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(86) var svh: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(87) var tva: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(88) var sva: sampler;
#endif

var<private> lp: LayersParams;
var<private> mslot: u32;

const F_SAT: u32 = 1u;
const F_BUMP: u32 = 2u;
const F_MASK_METAL: u32 = 4u;
const F_WORLD_ALIGNED: u32 = 8u;
const F_UP_MASK: u32 = 16u;
const F_DETAIL_WHITE: u32 = 32u;
const F_FRESNEL: u32 = 64u;
const F_A_SRO: u32 = 128u;
const F_B_SRO: u32 = 256u;
const F_C_SRO: u32 = 512u;
const F_METAL_CONST: u32 = 1024u;
const F_MASK_IN_BASE: u32 = 2048u;
const F_PACKED_ALPHA: u32 = 4096u;
const F_WORLD_COLOR_MASK: u32 = 8192u;
const F_USE_MROH: u32 = 16384u;
const F_USE_MRO: u32 = 32768u;
const F_TWO_LAYERS: u32 = 65536u;
const F_GROUND_SRO: u32 = 131072u;
const F_SSS_TEX: u32 = 262144u;
const F_SECOND_MASKS: u32 = 524288u;
const F_WRINKLES: u32 = 1048576u;
const F_TERRAIN_BLEND: u32 = 4194304u;
const F_HUE: u32 = 536870912u;
const F_SRO_MOSS: u32 = 1073741824u;
const F_MASK_SPEC: u32 = 2147483648u;
// FOLIAGE only (shared bits with F_WA_B / F_WA_VC; layers.rs).
const F_FOL_BACKFACE_FIX: u32 = 16777216u;
const F_FOL_UP_NORMALS: u32 = 33554432u;
const F_WA_B: u32 = 16777216u;
const F_WA_VC: u32 = 33554432u;
const F_WA_BASE: u32 = 67108864u;
const F_WA_A_DN: u32 = 134217728u;
const F_WA_B_DN: u32 = 268435456u;
// terrain/vt.rs CELL_M / N, and its consumers' 700 m range
const VT_CELL_M: f32 = 2.0;
const VT_N: f32 = 1024.0;
const VT_RADIUS_M: f32 = 700.0;

fn load_params(in: VertexOutput) {
#ifdef BINDLESS
    mslot = mesh[in.instance_index].material_and_lightmap_bind_group_slot & 0xffffu;
    lp = layers_array[layers_indices[mslot].params];
#else
    lp = layers_uniform;
#endif
}

// The world's landscape max height at world XZ `p` (terrain/heightshadow.rs).
fn hs_height(p: vec2<f32>) -> f32 {
#ifdef BINDLESS
    let x = layers_indices[mslot];
    let n = f32(textureDimensions(bindless_textures_2d[x.th]).x);
    return textureSampleLevel(bindless_textures_2d[x.th], bindless_samplers_filtering[x.sh], hs_uv(p, n), 0.0).r;
#else
    let n = f32(textureDimensions(th).x);
    return textureSampleLevel(th, sh, hs_uv(p, n), 0.0).r;
#endif
}

// terrain.wgsl's far terrain shadow for the rock / ground modes (CLIFF, RIVERBANK, MOSS,
// SIMPLE_MOSS): the same march over the same texture (openhl::height_shadow).
fn hs_visibility(p: vec3<f32>, l: vec3<f32>) -> f32 {
    var t = HS_FIRST_M;
    var vis = 1.0;
    for (var i = 0; i < HS_STEPS; i++) {
        let q = p + l * t;
        vis = min(vis, hs_occlusion(q.y, hs_height(q.xz), t));
        t = t * HS_GROWTH;
        if (vis <= 0.0 || t > HS_MAX_M) {
            break;
        }
    }
    return vis;
}

// The terrain blend stand-in at world XZ `p`: x = ground height (m; < -9000 = none), yzw = colour.
fn vt_sample(p: vec2<f32>) -> vec4<f32> {
    let uv = p / (VT_N * VT_CELL_M);
#ifdef BINDLESS
    let x = layers_indices[mslot];
    let h = textureSampleLevel(bindless_textures_2d[x.tvh], bindless_samplers_filtering[x.svh], uv, 0.0).rg;
    let c = textureSampleLevel(bindless_textures_2d[x.tva], bindless_samplers_filtering[x.sva], uv, 0.0).rgb;
#else
    let h = textureSampleLevel(tvh, svh, uv, 0.0).rg;
    let c = textureSampleLevel(tva, sva, uv, 0.0).rgb;
#endif
    return vec4<f32>(h.r + h.g, c);
}

// `OPENHL_TERRAIN_BLEND_DEBUG=1` (diagnostic view, render lead v11, river blocks): r = blend amount,
// g = height match (`near`), b = up factor, written straight to the output.
var<private> openhl_blend_dbg: vec3<f32> = vec3<f32>(0.0);

// MF_Virtual_Texturing_Terrain_Blend (layers.rs `terrain_blend`): blends `s` toward the ground.
fn terrain_blend(s: ptr<function, Surf>, wp: vec3<f32>, n_vertex: vec3<f32>) {
    let d = length(view.world_position.xyz - wp);
    if (d > VT_RADIUS_M) {
        return;
    }
    let g = vt_sample(wp.xz);
    if (g.x < -9000.0) {
        return;
    }
    let v = lp.v;
    let dist_d = mix(v[15].x, v[15].y, clamp((d - v[13].y) / max(v[13].z, 0.01), 0.0, 1.0));
    let near = 1.0 - clamp(abs(g.x - wp.y) / max(dist_d, 0.001), 0.0, 1.0);
    if (near <= 0.0) {
        return;
    }
    let off = mix(v[15].z, v[15].w, clamp((d - 30.0) / 250.0, 0.0, 1.0));
    let c = v[13].x;
    let up = clamp(mix(-c, 1.0 + c, n_vertex.y + off), 0.0, 1.0);
    let m = clamp(near * up, 0.0, 1.0);
    openhl_blend_dbg = vec3<f32>(m, near, up);
    // The ground's normal from the height texture (central differences over one texel).
    let e = VT_CELL_M;
    let hx = vt_sample(wp.xz + vec2<f32>(e, 0.0)).x - vt_sample(wp.xz - vec2<f32>(e, 0.0)).x;
    let hz = vt_sample(wp.xz + vec2<f32>(0.0, e)).x - vt_sample(wp.xz - vec2<f32>(0.0, e)).x;
    let gn = normalize(vec3<f32>(-hx, 2.0 * e, -hz));
    (*s).color = mix((*s).color, g.yzw, m);
    (*s).rough = mix((*s).rough, 0.85, m);
    (*s).spec = mix((*s).spec, 0.5, m);
    (*s).ao = mix((*s).ao, 1.0, m);
    if (abs(hx) < 50.0 && abs(hz) < 50.0) {
        if ((*s).nw.w > 0.0) {
            (*s).nw = vec4<f32>(normalize(mix((*s).nw.xyz, gn, near)), max((*s).nw.w, near));
        } else {
            (*s).nw = vec4<f32>(gn, near);
        }
    }
}

fn has(f: u32) -> bool {
    return (lp.flags & f) != 0u;
}

// Extension slot `i` holds its (streamed) texture.
fn has_tex(i: u32) -> bool {
    return (lp.tex & (1u << i)) != 0u;
}

// ---------------------------------------------------------------- texture access
// Every sample takes the camera's mip bias (`view.mip_bias`: -1 under TAA, Bevy's `MipBias`, else 0), as
// `StandardMaterial`'s own samples do: without it the HL masters drew one level softer than plain
// materials under TAA (texture sharpness, owner report 2026-10-12).

fn ext(i: u32, uv: vec2<f32>) -> vec4<f32> {
#ifdef BINDLESS
    let x = layers_indices[mslot];
    switch i {
        case 0u: { return textureSampleBias(bindless_textures_2d[x.t0_], bindless_samplers_filtering[x.s0_], uv, view.mip_bias); }
        case 1u: { return textureSampleBias(bindless_textures_2d[x.t1_], bindless_samplers_filtering[x.s1_], uv, view.mip_bias); }
        case 2u: { return textureSampleBias(bindless_textures_2d[x.t2_], bindless_samplers_filtering[x.s2_], uv, view.mip_bias); }
        case 3u: { return textureSampleBias(bindless_textures_2d[x.t3_], bindless_samplers_filtering[x.s3_], uv, view.mip_bias); }
        case 4u: { return textureSampleBias(bindless_textures_2d[x.t4_], bindless_samplers_filtering[x.s4_], uv, view.mip_bias); }
        case 5u: { return textureSampleBias(bindless_textures_2d[x.t5_], bindless_samplers_filtering[x.s5_], uv, view.mip_bias); }
        case 6u: { return textureSampleBias(bindless_textures_2d[x.t6_], bindless_samplers_filtering[x.s6_], uv, view.mip_bias); }
        case 7u: { return textureSampleBias(bindless_textures_2d[x.t7_], bindless_samplers_filtering[x.s7_], uv, view.mip_bias); }
        case 8u: { return textureSampleBias(bindless_textures_2d[x.t8_], bindless_samplers_filtering[x.s8_], uv, view.mip_bias); }
        case 9u: { return textureSampleBias(bindless_textures_2d[x.t9_], bindless_samplers_filtering[x.s9_], uv, view.mip_bias); }
        case 10u: { return textureSampleBias(bindless_textures_2d[x.t10_], bindless_samplers_filtering[x.s10_], uv, view.mip_bias); }
        case 11u: { return textureSampleBias(bindless_textures_2d[x.t11_], bindless_samplers_filtering[x.s11_], uv, view.mip_bias); }
        case 12u: { return textureSampleBias(bindless_textures_2d[x.t12_], bindless_samplers_filtering[x.s12_], uv, view.mip_bias); }
        case 13u: { return textureSampleBias(bindless_textures_2d[x.t13_], bindless_samplers_filtering[x.s13_], uv, view.mip_bias); }
        case 14u: { return textureSampleBias(bindless_textures_2d[x.t14_], bindless_samplers_filtering[x.s14_], uv, view.mip_bias); }
        case 15u: { return textureSampleBias(bindless_textures_2d[x.t15_], bindless_samplers_filtering[x.s15_], uv, view.mip_bias); }
        default: { return vec4<f32>(0.0); }
    }
#else
    switch i {
        case 0u: { return textureSampleBias(t0, s0, uv, view.mip_bias); }
        case 1u: { return textureSampleBias(t1, s1, uv, view.mip_bias); }
        case 2u: { return textureSampleBias(t2, s2, uv, view.mip_bias); }
        case 3u: { return textureSampleBias(t3, s3, uv, view.mip_bias); }
        case 4u: { return textureSampleBias(t4, s4, uv, view.mip_bias); }
        case 5u: { return textureSampleBias(t5, s5, uv, view.mip_bias); }
        case 6u: { return textureSampleBias(t6, s6, uv, view.mip_bias); }
        case 7u: { return textureSampleBias(t7, s7, uv, view.mip_bias); }
        case 8u: { return textureSampleBias(t8, s8, uv, view.mip_bias); }
        case 9u: { return textureSampleBias(t9, s9, uv, view.mip_bias); }
        case 10u: { return textureSampleBias(t10, s10, uv, view.mip_bias); }
        case 11u: { return textureSampleBias(t11, s11, uv, view.mip_bias); }
        case 12u: { return textureSampleBias(t12, s12, uv, view.mip_bias); }
        case 13u: { return textureSampleBias(t13, s13, uv, view.mip_bias); }
        case 14u: { return textureSampleBias(t14, s14, uv, view.mip_bias); }
        case 15u: { return textureSampleBias(t15, s15, uv, view.mip_bias); }
        default: { return vec4<f32>(0.0); }
    }
#endif
}

// Extension slot 0 or 1 at mip 0 with UE's clamped addressing (texel centres kept inside the
// texture, whatever sampler the companion image has): swatch strips.
fn ext_clamped(i: u32, uv: vec2<f32>) -> vec4<f32> {
#ifdef BINDLESS
    let x = layers_indices[mslot];
    if i == 0u {
        let d = vec2<f32>(textureDimensions(bindless_textures_2d[x.t0_]));
        return textureSampleLevel(bindless_textures_2d[x.t0_], bindless_samplers_filtering[x.s0_], clamp(uv, 0.5 / d, 1.0 - 0.5 / d), 0.0);
    }
    let d = vec2<f32>(textureDimensions(bindless_textures_2d[x.t1_]));
    return textureSampleLevel(bindless_textures_2d[x.t1_], bindless_samplers_filtering[x.s1_], clamp(uv, 0.5 / d, 1.0 - 0.5 / d), 0.0);
#else
    if i == 0u {
        let d = vec2<f32>(textureDimensions(t0));
        return textureSampleLevel(t0, s0, clamp(uv, 0.5 / d, 1.0 - 0.5 / d), 0.0);
    }
    let d = vec2<f32>(textureDimensions(t1));
    return textureSampleLevel(t1, s1, clamp(uv, 0.5 / d, 1.0 - 0.5 / d), 0.0);
#endif
}

// Extension slot `i`, or `d` (the master's default texture value) until/unless it is there.
fn ext_or(i: u32, uv: vec2<f32>, d: vec4<f32>) -> vec4<f32> {
    let s = ext(i, uv);
    return select(d, s, has_tex(i));
}

fn base_tex(uv: vec2<f32>) -> vec4<f32> {
#ifdef BINDLESS
    return textureSampleBias(bindless_textures_2d[material_indices[mslot].base_color_texture], bindless_samplers_filtering[material_indices[mslot].base_color_sampler], uv, view.mip_bias);
#else
    return textureSampleBias(pbr_bindings::base_color_texture, pbr_bindings::base_color_sampler, uv, view.mip_bias);
#endif
}

fn normal_tex(uv: vec2<f32>) -> vec4<f32> {
#ifdef BINDLESS
    return textureSampleBias(bindless_textures_2d[material_indices[mslot].normal_map_texture], bindless_samplers_filtering[material_indices[mslot].normal_map_sampler], uv, view.mip_bias);
#else
    return textureSampleBias(pbr_bindings::normal_map_texture, pbr_bindings::normal_map_sampler, uv, view.mip_bias);
#endif
}

fn occlusion_tex(uv: vec2<f32>) -> vec4<f32> {
#ifdef BINDLESS
    return textureSampleBias(bindless_textures_2d[material_indices[mslot].occlusion_texture], bindless_samplers_filtering[material_indices[mslot].occlusion_sampler], uv, view.mip_bias);
#else
    return textureSampleBias(pbr_bindings::occlusion_texture, pbr_bindings::occlusion_sampler, uv, view.mip_bias);
#endif
}

fn mask_tex_grad(uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>) -> vec4<f32> {
#ifdef BINDLESS
    return textureSampleGrad(bindless_textures_2d[material_indices[mslot].metallic_roughness_texture], bindless_samplers_filtering[material_indices[mslot].metallic_roughness_sampler], uv, dx * exp2(view.mip_bias), dy * exp2(view.mip_bias));
#else
    return textureSampleGrad(pbr_bindings::metallic_roughness_texture, pbr_bindings::metallic_roughness_sampler, uv, dx * exp2(view.mip_bias), dy * exp2(view.mip_bias));
#endif
}

fn mask_tex(uv: vec2<f32>) -> vec4<f32> {
#ifdef BINDLESS
    return textureSampleBias(bindless_textures_2d[material_indices[mslot].metallic_roughness_texture], bindless_samplers_filtering[material_indices[mslot].metallic_roughness_sampler], uv, view.mip_bias);
#else
    return textureSampleBias(pbr_bindings::metallic_roughness_texture, pbr_bindings::metallic_roughness_sampler, uv, view.mip_bias);
#endif
}

// ---------------------------------------------------------------- UE helpers

// Tangent-space normal from a normal-map sample (two-channel and RGB maps alike), UE → Bevy Y.
fn unpack_n(t: vec4<f32>) -> vec3<f32> {
    let xy = t.rg * 2.0 - 1.0;
    let z = sqrt(max(1.0 - dot(xy, xy), 0.0));
    return vec3<f32>(xy.x, -xy.y, z);
}

// The material's normal-map slot, or flat until it is there.
fn base_normal(flags: u32, uv: vec2<f32>) -> vec3<f32> {
#ifdef STANDARD_MATERIAL_NORMAL_MAP
    return unpack_n(normal_tex(uv));
#else
    return vec3<f32>(0.0, 0.0, 1.0);
#endif
}

fn ext_normal(i: u32, uv: vec2<f32>) -> vec3<f32> {
    let n = unpack_n(ext(i, uv));
    return select(vec3<f32>(0.0, 0.0, 1.0), n, has_tex(i));
}

// The packed mask (metallic-roughness slot), or `d` until it is there.
fn base_mask(flags: u32, uv: vec2<f32>, d: vec4<f32>) -> vec4<f32> {
    let s = mask_tex(uv);
    return select(d, s, (flags & pbr_types::STANDARD_MATERIAL_FLAGS_METALLIC_ROUGHNESS_TEXTURE_BIT) != 0u);
}

// MF_NormalHeight: normalize(float3(n.xy * HeightScale, n.z)).
fn normal_height(n: vec3<f32>, h: f32) -> vec3<f32> {
    return normalize(vec3<f32>(n.xy * h, n.z));
}

// UE Desaturation (luminance factors 0.3/0.59/0.11; fraction may be negative: oversaturate).
fn desaturate(c: vec3<f32>, f: f32) -> vec3<f32> {
    return mix(c, vec3<f32>(dot(c, vec3<f32>(0.3, 0.59, 0.11))), f);
}

// UE CheapContrast.
fn cheap_contrast(x: f32, c: f32) -> f32 {
    return clamp(mix(-c, 1.0 + c, x), 0.0, 1.0);
}

// UE HeightLerp's alpha: CheapContrast(saturate(Height - 1 + 2 * TransitionPhase), Contrast).
fn height_alpha(w: f32, height: f32, contrast: f32) -> f32 {
    return cheap_contrast(clamp(height - 1.0 + 2.0 * w, 0.0, 1.0), contrast);
}

// The DetailTexturing / layer masks' "x * 2 - 1 + max(grunge)" Custom node, saturated.
fn mask_custom(x: f32, y: vec4<f32>) -> f32 {
    let m = clamp(max(y.r, max(y.g, max(y.b, y.a))), 0.0, 1.0);
    return clamp(x * 2.0 - 1.0 + m, 0.0, 1.0);
}

// Tangent-space view vector (x along the tangent, y along the UE (DirectX) bitangent).
fn view_ts(in: VertexOutput, N: vec3<f32>, V: vec3<f32>) -> vec2<f32> {
#ifdef VERTEX_TANGENTS
    let T = normalize(in.world_tangent.xyz - N * dot(N, in.world_tangent.xyz));
    let B = cross(N, T) * sign(in.world_tangent.w);
    return vec2<f32>(dot(V, T), -dot(V, B));
#else
    return vec2<f32>(0.0);
#endif
}

// UE BumpOffset (ReferencePlane 0.5).
fn bump_offset(uv: vec2<f32>, vts: vec2<f32>, height: f32, ratio: f32) -> vec2<f32> {
    return uv + vts * ((height - 0.5) * ratio);
}

// Tangent → world with the mesh's mikktspace basis (Bevy's apply_normal_mapping, our Nt).
fn to_world(in: VertexOutput, p: PbrInput, is_front: bool, nt_in: vec3<f32>) -> vec3<f32> {
#ifdef VERTEX_TANGENTS
    let TBN = calculate_tbn_mikktspace(p.world_normal, in.world_tangent);
    var nt = nt_in;
    let double_sided = (p.material.flags & pbr_types::STANDARD_MATERIAL_FLAGS_DOUBLE_SIDED_BIT) != 0u;
    if double_sided && !is_front {
        nt = -nt;
    }
    return normalize(nt.x * TBN[0] + nt.y * TBN[1] + nt.z * TBN[2]);
#else
    return normalize(p.world_normal);
#endif
}

fn set_uv(v: ptr<function, VertexOutput>, uv: vec2<f32>) {
#ifdef VERTEX_UVS_A
    (*v).uv = uv;
#endif
}

fn uv0(in: VertexOutput) -> vec2<f32> {
#ifdef VERTEX_UVS_A
    return in.uv;
#else
    return vec2<f32>(0.0);
#endif
}

// FuzzyShading: base * ((1 - d * CoreDarkness) + (1 - d)^Power * EdgeBrightness), d = saturate(V . N).
fn fuzzy(base: vec3<f32>, n: vec3<f32>, v: vec3<f32>, core: f32, power: f32, edge: f32) -> vec3<f32> {
    let d = clamp(dot(v, n), 0.0, 1.0);
    return base * ((1.0 - d * core) + pow(1.0 - d, power) * edge);
}

// HL world position in UE units (cm, Z up) from ours (m, Y up; the exporter's (x, z, y) * 0.01).
fn ue_pos(p: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(p.x, p.z, p.y) * 100.0;
}

// ---------------------------------------------------------------- the surface being built

struct Surf {
    color: vec3<f32>,
    // tangent-space normal (unnormalised sums are normalised at the end, as UE's base pass does)
    n: vec3<f32>,
    rough: f32,
    metal: f32,
    spec: f32,
    ao: f32,
    // world-space normal override (world-aligned layers); w = weight
    nw: vec4<f32>,
    // emissive multiplier (LAMP: where the top layer covers the flame)
    emis: f32,
    // opacity override (< 0: keep the StandardMaterial's)
    alpha: f32,
    // emissive added (UE units, × the exposure gain): MF_DoubleLayers_Distortions
    e: vec3<f32>,
}

fn surf_new() -> Surf {
    var s: Surf;
    s.color = vec3<f32>(0.5);
    s.n = vec3<f32>(0.0, 0.0, 1.0);
    s.rough = 0.5;
    s.metal = 0.0;
    s.spec = 0.5;
    s.ao = 1.0;
    s.nw = vec4<f32>(0.0);
    s.emis = 1.0;
    s.alpha = -1.0;
    s.e = vec3<f32>(0.0);
    return s;
}

// ---------------------------------------------------------------- 1 BASIC / 2 DETAIL

fn basic(in: VertexOutput, p: PbrInput, is_front: bool, uv_raw: vec2<f32>, uvt: vec2<f32>) -> Surf {
    let v = lp.v;
    var s = surf_new();
    let flags = p.material.flags;
    // Base colour: Diffuse * Diffuse Brightness (the base slot's sample at the material's UVs).
    var c = p.material.base_color.rgb * v[2].rgb;
    let mk = base_mask(flags, uvt, vec4<f32>(0.0, 0.5, 1.0, 0.5));
    var nt = normal_height(base_normal(flags, uvt), v[0].w);
    var metal = select(v[1].w, mk.r + v[0].y, has(F_MASK_METAL));
    var rough = mk.g + v[0].x;
    var ao = mk.b + v[0].z;
    var spec = 0.5;
    if lp.mode == 2u && has(F_WORLD_ALIGNED) {
        // MF_WorldAlignedDetailTexturing (MM_BasicMRO_Detail `Use WorldAligned Detail`): the same
        // math with MF_WorldAlignedTextureFast samples (size = the second `Detail Scale`, cm); no
        // detail mask on metal / roughness / AO.
        let geo_n = normalize(p.world_normal) * select(-1.0, 1.0, is_front);
        let white = vec4<f32>(select(0.5, 1.0, has(F_DETAIL_WHITE)));
        let dd = wa_color(0u, p, geo_n, v[4].x, 0.576, white).rgb;
        c = clamp(c * mix(vec3<f32>(1.0), vec3<f32>(0.5) + dd, v[4].y), vec3<f32>(0.0), vec3<f32>(1.0));
        if has_tex(1u) {
            let dn = to_tangent(in, p, is_front, wa_normal(1u, p, geo_n, v[4].x, 0.576));
            nt = nt + vec3<f32>(dn.xy * v[4].z, 0.0);
        }
    } else if lp.mode == 2u {
        // DetailTexturing: UV0 * Detail Scale; diffuse *= lerp(1, 0.5 + detail, I); normal += (dn.xy * I, 0).
        let uvd = uv_raw * v[4].x;
        let white = vec4<f32>(select(0.5, 1.0, has(F_DETAIL_WHITE)));
        let dd = ext_or(0u, uvd, white).rgb;
        c = clamp(c * mix(vec3<f32>(1.0), vec3<f32>(0.5) + dd, v[4].y), vec3<f32>(0.0), vec3<f32>(1.0));
        let dn = ext_normal(1u, uvd);
        nt = nt + vec3<f32>(dn.xy * v[4].z, 0.0);
        // Detail mask (UV0 * Detail Scale): lerp(1, mask, intensity) multiplies the base mask terms
        // (only once it has streamed in: a missing mask is neutral, not black).
        if has_tex(2u) {
            let dm = ext(2u, uvd);
            rough = mix(1.0, dm.g, v[5].y) * rough;
            ao = mix(1.0, dm.b, v[5].z) * ao;
            if has(F_MASK_METAL) {
                metal = mix(1.0, dm.r, v[5].x) * metal;
            } else {
                spec = mix(0.5, dm.r, v[5].x);
            }
        }
    } else {
        c = clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
    }
    if has(F_SAT) {
        c = desaturate(c, v[1].x);
    }
    s.color = c;
    s.n = nt;
    s.rough = rough;
    s.metal = metal;
    s.spec = spec;
    s.ao = ao;
    return s;
}

// ---------------------------------------------------------------- 8 MASKED

fn masked(p: PbrInput, uvt: vec2<f32>) -> Surf {
    let v = lp.v;
    var s = surf_new();
    let flags = p.material.flags;
    var mk: vec4<f32>;
    var diff: vec3<f32>;
    if has(F_MASK_IN_BASE) {
        // The base slot's sample *is* the raw mask (its alpha already drives the cut-out).
        mk = p.material.base_color;
        diff = ext_or(0u, uvt, vec4<f32>(1.0)).rgb;
    } else {
        diff = p.material.base_color.rgb;
        mk = base_mask(flags, uvt, vec4<f32>(0.5, 1.0, 1.0, 1.0));
    }
    s.color = diff * v[2].rgb;
    s.n = normal_height(base_normal(flags, uvt), v[0].w);
    if has(F_PACKED_ALPHA) {
        s.rough = 1.0;
        s.ao = 1.0;
        s.metal = 0.0;
    } else {
        s.rough = mk.g + v[0].x;
        s.ao = mk.b + v[0].z;
        s.metal = select(0.0, mk.r + v[0].y, has(F_MASK_METAL));
    }
    s.spec = 0.5;
    return s;
}

// ---------------------------------------------------------------- 18 TRANSFIG

// MM_TransfigurationColorSwap_MROA (layers.rs `transfig` has the graph's formulas).
fn transfig(p: PbrInput, uvt: vec2<f32>) -> Surf {
    let v = lp.v;
    var s = surf_new();
    let flags = p.material.flags;
    let d = p.material.base_color;
    let mk = base_mask(flags, uvt, vec4<f32>(0.0, 0.5, 1.0, 1.0));
    let a = select(mk.a, 0.0, v[3].z > 0.5);
    let lum = vec3<f32>(0.3, 0.59, 0.11);
    var c = d.rgb;
    if has_tex(0u) {
        let g = clamp(cheap_contrast(a, v[1].z) + v[1].w, 0.0, 1.0);
        let sw = ext_clamped(0u, vec2<f32>(0.0, g)).rgb;
        let ref_a = dot(ext_clamped(0u, vec2<f32>(0.0, 0.7)).rgb, lum);
        let ref_b = select(0.0, dot(ext_clamped(1u, vec2<f32>(0.0, 0.7)).rgb, lum), has_tex(1u));
        let l = dot(d.rgb, lum) + v[3].x + (ref_a - ref_b) * v[3].y;
        let ln = select(vec3<f32>(0.0), normalize(sw), dot(sw, sw) > 0.0) * l;
        let k = clamp(cheap_contrast(1.0 - a + v[2].y, v[2].x), 0.0, 1.0);
        c = mix(mix(mix(sw, ln, v[2].w), d.rgb, k), d.rgb, v[2].z);
        s.metal = mix(0.0, mix(v[0].z, v[0].w, mk.r), k);
        s.rough = mix(clamp(mix(v[1].x, v[1].y, mk.g), 0.0, 1.0), mk.g, k);
    } else {
        // Swatch still streaming: the graph's k = 1 branch (the diffuse as it is).
        s.metal = mix(v[0].z, v[0].w, mk.r);
        s.rough = mk.g;
    }
    s.color = c;
    s.ao = mk.b;
    s.n = normal_height(base_normal(flags, uvt), v[0].x);
    if v[3].w > 0.5 {
        // MF_PotionTablesOvenPulse: VFX_T_Noise04_D.B panned by (t, 0.1468 t).
        var t = globals.time * v[4].z;
        if v[4].w != 0.0 {
            let w = ue_pos(p.world_position.xyz);
            t = t + (w.x - w.y - w.z) / v[4].w;
        }
        let pulse = ext_or(2u, vec2<f32>(t, 0.1468 * t), vec4<f32>(0.5)).b;
        s.emis = (1.0 - d.a) * mix(v[4].x, v[4].y, pulse);
    }
    return s;
}

// ---------------------------------------------------------------- 20 LAYERED

// MF_Distort_Texture: one distorted layer (layers.rs `double_distortion`); xyz colour, w alpha,
// and the bumped UV through `uv_out`.
fn distort_layer(i: u32, uv_raw: vec2<f32>, vts: vec2<f32>, tiling: f32, ratio: f32, strength: f32, speed: vec2<f32>, uv_out: ptr<function, vec2<f32>>) -> vec4<f32> {
    let v = lp.v;
    let dm = ext_or(DISTORT_FIRST + 2u, uv_raw * v[10].x + globals.time * speed, vec4<f32>(0.5)).rg;
    let d = dm * 2.0 * strength + (1.0 - strength);
    let uv = uv_raw * tiling * d;
    let h = mix(1.0 - ext_or(i, uv, vec4<f32>(1.0)).a, 0.0, v[10].z);
    let uvb = uv + vts * ((h - 0.5) * ratio);
    *uv_out = uvb;
    return ext_or(i, uvb, vec4<f32>(1.0, 1.0, 1.0, 0.0));
}

// layers.rs `double_distortion(b, 7)`: the bottom / top / map / mask slots.
const DISTORT_FIRST: u32 = 7u;

// MF_DoubleLayers_Distortions over a surface (WA_BLEND, LAYERED): bottom then top layer by their
// alpha × opacity × VertexColor.B, on the base colour and (from black) the emissive.
fn double_distort(s: ptr<function, Surf>, in: VertexOutput, uv_raw: vec2<f32>, vc: vec4<f32>) {
    let v = lp.v;
    if v[10].w < 0.5 {
        return;
    }
    let n0 = normalize(in.world_normal);
    let v0 = normalize(view.world_position.xyz - in.world_position.xyz);
    let vts = view_ts(in, n0, v0);
    let f = DISTORT_FIRST;
    var uvb: vec2<f32>;
    var uvt: vec2<f32>;
    let bot = distort_layer(f, uv_raw, vts, v[7].x, v[7].y, v[7].z, v[9].xy, &uvb);
    let top = distort_layer(f + 1u, uv_raw, vts, v[8].x, v[8].y, v[8].z, v[9].zw, &uvt);
    let ab = bot.a * v[7].w * vc.b;
    let at = top.a * v[8].w * vc.b;
    (*s).color = mix(mix((*s).color, bot.rgb, ab), top.rgb, at);
    let mask = ext_or(f + 3u, uvb, vec4<f32>(1.0)).rgb;
    (*s).e = mix(mix(vec3<f32>(0.0), bot.rgb, ab), top.rgb, at) * v[10].y * mask;
}

// One DetailTexturing layer of MM_LayeredDetailBlend: colour, tangent normal, mask terms.
struct LdLayer {
    c: vec3<f32>,
    n: vec3<f32>,
    // metal, rough, ao, spec
    m: vec4<f32>,
}

fn ld_layer(d: vec3<f32>, n: vec3<f32>, mk: vec4<f32>, uvd: vec2<f32>, dd_slot: u32, dn_slot: u32, white: f32, di: f32, ni: f32, bright: f32, desat: f32, nh: f32, adj: vec4<f32>, sro: bool) -> LdLayer {
    var l: LdLayer;
    let dd = ext_or(dd_slot, uvd, vec4<f32>(white)).rgb;
    var c = clamp(d * mix(vec3<f32>(1.0), vec3<f32>(0.5) + dd, di), vec3<f32>(0.0), vec3<f32>(1.0)) * bright;
    if desat != 0.0 {
        c = desaturate(c, desat);
    }
    l.c = c;
    let dn = ext_normal(dn_slot, uvd);
    l.n = normal_height(n + vec3<f32>(dn.xy * ni, 0.0), nh);
    l.m = vec4<f32>(select(mk.r, 0.0, sro), mk.g, mk.b, select(0.5, mk.r, sro)) + adj;
    return l;
}

fn layered(in: VertexOutput, p: PbrInput, uv_raw: vec2<f32>, uvt: vec2<f32>, vc: vec4<f32>) -> Surf {
    let v = lp.v;
    var s = surf_new();
    let flags = p.material.flags;
    let white_a = select(0.5, 1.0, has(F_DETAIL_WHITE));
    let a = ld_layer(p.material.base_color.rgb, base_normal(flags, uvt), base_mask(flags, uvt, vec4<f32>(1.0)), uv_raw * v[0].z, 0u, 1u, white_a, v[1].x, v[1].z, v[2].x, v[2].z, v[3].x, v[4], has(F_A_SRO));
    // Layer B at UV0 × UV scale B, BumpOffset by its mask's A at UV0 (`Use Bump Offset B`).
    var uvb = uv_raw * v[0].y;
    if v[3].w != 0.0 {
        let n0 = normalize(in.world_normal);
        let v0 = normalize(view.world_position.xyz - in.world_position.xyz);
        let hb = ext_or(4u, uv_raw, vec4<f32>(1.0)).a;
        uvb = uvb + view_ts(in, n0, v0) * ((hb - 0.5) * v[3].w);
    }
    let b = ld_layer(ext_or(2u, uvb, vec4<f32>(1.0)).rgb, ext_normal(3u, uvb), ext_or(4u, uvb, vec4<f32>(1.0)), uv_raw * v[0].w, 5u, 6u, v[6].w, v[1].y, v[1].w, v[2].y, v[2].w, v[3].y, v[5], has(F_B_SRO));
    // MF_HeightVC: clamp(VC.R × lerp(1, lerp(h, 1 − h, invert), strength) × opacity).
    let h = ext_or(11u, uv_raw, vec4<f32>(1.0)).a;
    let al = clamp(vc.r * mix(1.0, mix(h, 1.0 - h, v[6].x), v[6].y) * v[6].z, 0.0, 1.0);
    s.color = mix(a.c, b.c, al);
    s.n = mix(a.n, b.n, al);
    let m = mix(a.m, b.m, al);
    s.metal = m.x;
    s.rough = m.y;
    s.ao = m.z;
    s.spec = m.w;
    double_distort(&s, in, uv_raw, vc);
    return s;
}

// ---------------------------------------------------------------- 26 SIMPLE

fn pick_ch(mk: vec4<f32>, ch: f32, c: f32) -> f32 {
    let i = u32(ch + 0.5);
    if i >= 4u {
        return c;
    }
    return mk[i];
}

fn simple(p: PbrInput, uvt: vec2<f32>) -> Surf {
    let v = lp.v;
    var s = surf_new();
    let flags = p.material.flags;
    s.color = p.material.base_color.rgb * v[2].rgb;
    s.n = base_normal(flags, uvt);
    let mk = base_mask(flags, uvt, vec4<f32>(v[0].x, v[0].y, 1.0, v[0].z));
    s.metal = pick_ch(mk, v[1].x, v[0].x);
    s.rough = pick_ch(mk, v[1].y, v[0].y);
    s.ao = pick_ch(mk, v[1].z, v[0].w);
    s.spec = pick_ch(mk, v[1].w, v[0].z);
    return s;
}

// ---------------------------------------------------------------- 28 PAINTING

// VFX_M_AmbientPainting from HL's compiled base pass (layers.rs MODE_PAINTING). The base slot
// holds the canvas (video frame / poster, cell via uv_transform) already sampled at the
// MF_BrushStroke-distorted UV (fragment entry); normal slot = BrushNormal, mask slot = BrushMap,
// both at UV0 × BrushTiling. v0 (BrushTiling, Distortion, Divider, Fuzz), v1 (FuzzCoreDarkness,
// FuzzPower, FuzzEdgeBrightness, RoughnessMultiplier), v2 FrameScaleOffset.
fn painting(in: VertexOutput, p: PbrInput, is_front: bool, uv_raw: vec2<f32>) -> Surf {
    let v = lp.v;
    var s = surf_new();
    let buv = uv_raw * v[0].x;
    // Until BrushMap streams in: no strokes (A = 0), no overlay (B = 0), mid roughness.
    let bm = base_mask(p.material.flags, buv, vec4<f32>(0.25, 0.5, 0.0, 0.0));
    let c0 = p.material.base_color.rgb;
    // MF_BrushStroke colour: posterised luminance (Divider) → desaturate + CheapContrast_RGB by it,
    // then MF_Blend_Overlay (sRGB form, gamma 2.2) with BrushMap.B.
    let lum = dot(c0, vec3<f32>(0.3, 0.59, 0.11));
    let dv = v[0].z;
    let c = select(0.0, clamp(ceil(lum * bm.a * bm.b * dv) / dv * 4.0, 0.0, 1.0), dv > 0.0);
    let des = mix(c0, vec3<f32>(lum), c);
    let con = clamp(des * (2.0 * c + 1.0) - c, vec3<f32>(0.0), vec3<f32>(1.0));
    let l6 = mix(c0, con, c);
    let bl = select(0.0, pow(bm.b, 2.2), bm.b > 0.0);
    let hi = 1.0 - (1.0 - l6) * 1.27818 * (1.0 - bl);
    let lo = l6 * bl * 4.594794;
    let ov = select(lo, hi, l6 >= vec3<f32>(0.217638));
    var nt = vec3<f32>(0.0, 0.0, 1.0);
#ifdef STANDARD_MATERIAL_NORMAL_MAP
    nt = unpack_n(normal_tex(buv));
#endif
    let nw = to_world(in, p, is_front, nt);
    var x = mix(ov, fuzzy(ov, nw, p.V, v[1].x, v[1].y, v[1].z), v[0].w);
    // Custom node `tan(2*x-1)/PI+0.5`, then `x*0.85+0.05` (the vignette lerp is the identity:
    // VignetteColor.a is 0 in the master and every MI / MID).
    x = tan(2.0 * x - 1.0) * 0.318310 + 0.5;
    s.color = clamp(x * 0.85 + 0.05, vec3<f32>(0.0), vec3<f32>(1.0));
    // MF_BrushStroke Roughness × RoughnessMultiplier, and the material's own × RoughnessMultiplier
    // (the same parameter twice).
    s.rough = clamp((0.3 - 0.1 * bm.g) * v[1].w * v[1].w, 0.0, 1.0);
    s.metal = 0.0;
    s.spec = 0.5;
    s.n = nt;
    return s;
}

// ---------------------------------------------------------------- 27 WORLD_GRID

// WorldGridMaterial from HL's compiled base pass (layers.rs `world_grid`). Base slot = Grid_M,
// normal slot = Grid_N, both raw; UE PixelDepth (cm) fades the fine checker out by 15 m.
fn world_grid(in: VertexOutput, p: PbrInput, uv_raw: vec2<f32>) -> Surf {
    var s = surf_new();
    let fwd = vec3<f32>(view.view_from_world[0].z, view.view_from_world[1].z, view.view_from_world[2].z);
    let depth_cm = abs(dot(fwd, in.world_position.xyz) + view.view_from_world[3].z) * 100.0;
    let fade = clamp((depth_cm - 24.0) * 0.000667, 0.0, 1.0);
    let a = base_tex(uv_raw * 20.0).r * 0.6 + 0.4;
    let b = base_tex(uv_raw * 5.0).g;
    let c = base_tex(uv_raw * 0.5).g;
    let bf = mix(b, 1.0, fade);
    let k = (c + b * (1.0 - fade)) * 0.5 + 0.25;
    s.color = vec3<f32>(clamp(mix(a, 1.0 - a, bf) * (k * 0.365 + 0.295) * 0.5, 0.0, 1.0));
    s.rough = clamp(c * 0.5 + mix(b * 0.3 + 0.7, 1.0, fade), 0.0, 1.0);
    s.metal = 0.0;
    s.spec = 0.5;
    let n = base_normal(p.material.flags, uv_raw * 10.0);
    s.n = vec3<f32>(n.xy * 0.3, n.z);
    return s;
}

// ---------------------------------------------------------------- 25 PROP

fn prop(in: VertexOutput, p: PbrInput, is_front: bool, uv_raw: vec2<f32>, uvt: vec2<f32>) -> Surf {
    let v = lp.v;
    var s = surf_new();
    let flags = p.material.flags;
    let d = p.material.base_color;
    let n0 = normalize(in.world_normal) * select(-1.0, 1.0, is_front);
    let edge = pow(clamp(1.0 - dot(n0, p.V), 1e-6, 1.0), v[1].x);
    s.color = v[2].rgb * d.rgb * edge;
    let mro = base_mask(flags, uvt, vec4<f32>(0.0, 0.5, 1.0, 1.0));
    let sro = ext_or(0u, uvt, vec4<f32>(0.5, 0.5, 1.0, 1.0));
    let mros = ext_or(1u, uvt, vec4<f32>(0.0, 0.5, 1.0, 0.5));
    let si = v[0].x;
    let bo = v[0].y;
    s.metal = mix(mro.r, mix(0.0, mros.r, bo), si);
    s.spec = mix(0.5, mix(sro.r, mros.a, bo), si);
    s.rough = mix(mro.g, mix(sro.g, mros.g, bo), si);
    s.ao = mix(mro.b, mix(sro.b, mros.b, bo), si);
    // d.a already carries the factor's `Mask Opacity Multiplier` (the cut-out of every pass).
    s.alpha = mix(mix(mro.a, sro.a, si) * v[0].w, d.a, v[0].z);
    s.n = normal_height(base_normal(flags, uvt), v[1].y);
    if dot(v[3].rgb, v[3].rgb) > 0.0 {
        let nw = to_world(in, p, is_front, normalize(s.n));
        let fr = ue_fresnel(nw, p.V, 5.0, 0.04);
        let c = sin(globals.time * 0.01 * v[4].z) - 1.0;
        let flick = mix(v[4].x, v[4].y, clamp(ext_or(3u, vec2<f32>(c, c), vec4<f32>(0.5)).r, 0.0, 1.0));
        s.e = mix(v[1].z, v[1].w, fr) * ext_or(2u, uv_raw, vec4<f32>(1.0)).rgb * v[3].rgb * flick;
    }
    return s;
}

// ---------------------------------------------------------------- 24 FLATTEN

fn flatten(p: PbrInput, uv_raw: vec2<f32>) -> Surf {
    let v = lp.v;
    var s = surf_new();
    s.color = p.material.base_color.rgb;
    s.n = base_normal(p.material.flags, uv_raw);
    let pk = ext_or(0u, uv_raw, vec4<f32>(v[0].x, v[0].y, v[0].z, 1.0));
    s.metal = select(select(v[0].x, ext_or(1u, uv_raw, vec4<f32>(v[0].x)).r, v[2].x > 0.5), pk.r, v[1].x > 0.5);
    s.rough = select(select(v[0].y, ext_or(2u, uv_raw, vec4<f32>(v[0].y)).r, v[2].y > 0.5), pk.g, v[1].y > 0.5);
    s.spec = select(select(v[0].z, ext_or(3u, uv_raw, vec4<f32>(v[0].z)).r, v[2].z > 0.5), pk.b, v[1].z > 0.5);
    s.ao = select(v[0].w, ext_or(4u, uv_raw, vec4<f32>(v[0].w)).r, v[1].w > 0.5);
    return s;
}

// ---------------------------------------------------------------- 23 CLOTH_MASKED

fn cloth_masked(in: VertexOutput, p: PbrInput, is_front: bool, uv_raw: vec2<f32>) -> Surf {
    let v = lp.v;
    var s = surf_new();
    let flags = p.material.flags;
    // The base slot's sample is the raw MROA mask (its alpha × opacity already cut the pixel).
    let mk = p.material.base_color;
    let d = ext_or(0u, uv_raw, vec4<f32>(1.0));
    let cm = ext_or(2u, uv_raw, vec4<f32>(1.0));
    var c = d.rgb * mix(vec3<f32>(1.0), v[2].rgb, cm.r) * mix(vec3<f32>(1.0), v[3].rgb, cm.g) * mix(vec3<f32>(1.0), v[4].rgb, cm.b) * v[0].w;
    // Detail normal: FlattenNormal(dn, 1 − D.A), lerp from flat by Detail Amount, RNM onto the base.
    let dn = ext_normal(1u, uv_raw * v[1].x);
    let flat = vec3<f32>(0.0, 0.0, 1.0);
    let detail = mix(flat, mix(dn, flat, 1.0 - d.a), v[1].y);
    s.n = rnm(base_normal(flags, uv_raw), normalize(detail));
    if v[1].w > 0.5 {
        let nw = to_world(in, p, is_front, normalize(s.n));
        c = mix(c, fuzzy(c, nw, p.V, 0.2, 10.0, 1.2), d.a * v[1].z);
    }
    s.color = c;
    s.metal = mk.r + v[0].x;
    s.rough = mk.g + v[0].y;
    s.ao = mk.b + v[0].z;
    return s;
}

// ---------------------------------------------------------------- 22 WA_SRO

fn wa_sro(p: PbrInput, is_front: bool) -> Surf {
    let v = lp.v;
    var s = surf_new();
    let geo_n = normalize(p.world_normal) * select(-1.0, 1.0, is_front);
    s.color = wa_color(0u, p, geo_n, v[0].x, 0.576, vec4<f32>(1.0)).rgb;
    if has_tex(1u) {
        s.nw = vec4<f32>(wa_normal(1u, p, geo_n, v[0].x, 0.576), 1.0);
    }
    let mk = wa_color(2u, p, geo_n, v[0].x, 0.576, vec4<f32>(0.5, 0.5, 1.0, 1.0));
    s.rough = mk.g;
    s.ao = mk.b;
    return s;
}

// ---------------------------------------------------------------- 21 ICICLE

// UE Fresnel(Exponent, BaseReflectFraction) for a world normal.
fn ue_fresnel(n: vec3<f32>, v: vec3<f32>, e: f32, b: f32) -> f32 {
    return b + (1.0 - b) * pow(1.0 - max(dot(n, v), 0.0), e);
}

// MM_Icicle + ML_Icicle (layers.rs `icicle`).
fn icicle(in: VertexOutput, p: PbrInput, is_front: bool, uv_raw: vec2<f32>) -> Surf {
    let v = lp.v;
    var s = surf_new();
    let flags = p.material.flags;
    let n0 = normalize(in.world_normal) * select(-1.0, 1.0, is_front);
    let vts = view_ts(in, n0, p.V);
    let uv = uv_raw * v[0].x;
    let c = ext_or(0u, uv, vec4<f32>(0.5));
    let r1 = ext_or(1u, uv * v[0].y + vts * ((c.g - 0.3) * -0.2), vec4<f32>(0.0)).r;
    let g2 = ext_or(1u, uv * v[0].z + vts * ((c.g - 0.2) * -0.5), vec4<f32>(0.0)).g;
    let b3 = ext_or(1u, uv * v[0].w + vts * ((c.g - 0.3) * -1.0), vec4<f32>(0.0)).b;
    let m = r1 * v[1].x * 0.2 + g2 * v[1].y * 0.15 + b3 * v[1].z * 0.05;
    let n_map = base_normal(flags, uv_raw);
    let ice_n = to_world(in, p, is_front, normal_height(n_map, v[5].w));
    let base = fuzzy(mix(v[2].rgb, v[3].rgb, m * v[1].w), ice_n, p.V, v[5].x, v[5].y, v[5].z);
    // Frost: (LocalPosition / ObjectBounds).z + VertexNormalWS.z, from the MeshTag bounds.
    var f = 0.0;
    var col = base;
    if v[6].z > 0.5 {
        var lz = 0.0;
#ifdef VERTEX_OUTPUT_INSTANCE_INDEX
        let tag = mesh_functions::get_tag(in.instance_index);
        let size = unpack2x16float(tag).x;
        let local = mesh_functions::get_local_from_world(in.instance_index) * vec4<f32>(in.world_position.xyz, 1.0);
        lz = select(0.0, local.y / size, size > 1e-4);
#endif
        let k = pow(clamp((lz + n0.y + 2.0) * 0.25, 0.0, 1.0), 2.0) * v[3].w;
        f = clamp(3.0 * max(max(b3, max(r1, g2)), k) * k, 0.0, 1.0);
        let f6 = ue_fresnel(n0, p.V, 6.0, 0.0);
        let frosted = mix(mix(mix(v[4].rgb, vec3<f32>(0.0), ue_fresnel(n0, p.V, 0.8, 0.001)), vec3<f32>(0.6), f6), v[3].rgb, f6 * m);
        col = mix(base, frosted, f * v[4].a);
    }
    s.color = clamp(col, vec3<f32>(0.0), vec3<f32>(0.95));
    let mk = base_mask(flags, uv_raw, vec4<f32>(1.0));
    let r = v[6].x;
    let lr = mix(f, 1.0, r);
    s.rough = select(r, mix(r, lr * lr, f), v[6].z > 0.5) * mk.g;
    s.spec = mk.r;
    s.ao = mk.b;
    s.metal = 0.0;
    let layer_n = normalize(normal_height(n_map, select(0.2, mix(0.2, 0.8, f), v[6].z > 0.5)));
    s.n = normal_height(layer_n, v[6].y);
    return s;
}

// ---------------------------------------------------------------- 19 CANDLE

// MM_Candles (layers.rs `candle`). The emissive factor × Emissive Map arrive in the
// StandardMaterial emissive; this scales it by the Fresnel falloff and the flicker.
fn candle(in: VertexOutput, p: PbrInput, is_front: bool, uvt: vec2<f32>) -> Surf {
    let v = lp.v;
    var s = surf_new();
    s.color = p.material.base_color.rgb * v[0].rgb;
    s.metal = v[0].w;
    s.spec = v[1].x;
    s.rough = v[1].y;
    s.n = base_normal(p.material.flags, uvt);
    // UE Fresnel(Exponent, BaseReflectFraction) of the pixel normal.
    let nw = to_world(in, p, is_front, normalize(s.n));
    let f = v[1].w + (1.0 - v[1].w) * pow(1.0 - max(dot(nw, p.V), 0.0), v[1].z);
    let shape = mix(1.0, pow(max(1.0 - f, 0.0), v[2].x), v[2].y);
    // MF_Flicker: T_FlickerNoice_MSK.R at sin(Time × 0.01 × frequency) − 1 (Offset 0 → bias −1).
    let c = sin(globals.time * 0.01 * v[3].x) - 1.0;
    let flick = mix(v[2].z, v[2].w, clamp(ext_or(0u, vec2<f32>(c, c), vec4<f32>(0.5)).r, 0.0, 1.0));
    s.emis = shape * flick;
    return s;
}

// ---------------------------------------------------------------- 17 WA_BLEND

// One world-aligned layer of MM_WorldAligned_DetailBlend: colour, world normal and the mask terms.
struct WaLayer {
    c: vec3<f32>,
    nw: vec3<f32>,
    // metal, rough, ao, spec
    m: vec4<f32>,
}

fn wa_layer(p: PbrInput, geo_n: vec3<f32>, d: u32, n: u32, mk: u32, size: f32, bright: f32, desat: f32, adj: vec4<f32>, sro: bool, dn_only: bool) -> WaLayer {
    var l: WaLayer;
    l.c = wa_color(d, p, geo_n, size, 0.576, vec4<f32>(0.5)).rgb * bright;
    if desat > 0.0 {
        l.c = desaturate(l.c, desat);
    }
    l.nw = select(geo_n, wa_normal(n, p, geo_n, size, 0.576), has_tex(n));
    if dn_only {
        l.m = vec4<f32>(0.0, 0.5, 1.0, 0.5);
    } else {
        let t = wa_color(mk, p, geo_n, size, 0.576, vec4<f32>(1.0));
        l.m = vec4<f32>(select(t.r, 0.0, sro), t.g, t.b, select(0.5, t.r, sro)) + adj;
    }
    return l;
}

fn wa_blend(in: VertexOutput, p: PbrInput, is_front: bool, uv_raw: vec2<f32>, vc: vec4<f32>) -> Surf {
    let v = lp.v;
    var s = surf_new();
    let flags = p.material.flags;
    let geo_n = normalize(p.world_normal) * select(-1.0, 1.0, is_front);
    let a = wa_layer(p, geo_n, 0u, 1u, 2u, v[0].x, v[1].x, v[6].y, v[2], has(F_A_SRO), has(F_WA_A_DN));
    var c = a.c;
    var m = a.m;
    var na = to_tangent(in, p, is_front, a.nw);
    na = normal_height(na, v[0].z);
    var nt = na;
    if has(F_WA_B) {
        let b = wa_layer(p, geo_n, 3u, 4u, 5u, v[0].y, v[1].y, v[6].z, v[3], has(F_B_SRO), has(F_WA_B_DN));
        let h = ext_or(6u, uv_raw, vec4<f32>(1.0)).g;
        var al = 0.0;
        if has(F_WA_VC) {
            let hh = h + v[5].x;
            al = clamp(vc.r * mix(1.0, mix(hh, 1.0 - hh, v[5].z), v[5].w) * v[6].x, 0.0, 1.0);
        } else {
            let d = mix(h, 1.0 - h, v[5].z) + v[5].x;
            al = clamp(mix(1.0, cheap_contrast(d, v[5].y), v[5].w) * v[6].x, 0.0, 1.0);
        }
        c = mix(c, b.c, al);
        m = mix(m, b.m, al);
        let nb = normal_height(to_tangent(in, p, is_front, b.nw), v[0].w);
        nt = mix(na, nb, al);
    }
    // The UV0 base normal under the layers (BlendAngleCorrectedNormals = RNM).
    let base_n = normal_height(base_normal(flags, uv_raw), v[1].z);
    s.n = rnm(base_n, normalize(nt));
    if has(F_WA_BASE) {
        let bm = base_mask(flags, uv_raw, vec4<f32>(1.0));
        m = vec4<f32>(select(bm.r, 0.0, has(F_C_SRO)), bm.g, bm.b, select(0.5, bm.r, has(F_C_SRO))) + v[4];
    }
    s.color = c;
    s.metal = m.x;
    // MF_RoughnessClamp: roughness no lower than 0.03.
    s.rough = max(m.y, 0.03);
    s.ao = m.z;
    s.spec = m.w;
    return s;
}

// ---------------------------------------------------------------- 16 RIVERBANK

fn riverbank(p: PbrInput, uv_raw: vec2<f32>, r: f32) -> Surf {
    let v = lp.v;
    var s = surf_new();
    let flags = p.material.flags;
    let mk = base_mask(flags, uv_raw, vec4<f32>(0.5, 0.8, 1.0, 1.0));
    s.color = p.material.base_color.rgb;
    s.n = base_normal(flags, uv_raw);
    s.rough = mk.g * v[0].x;
    s.ao = mk.b;
    s.metal = 0.0;
    s.spec = 0.5;
    if v[0].z > 0.0 {
        let a = v[0].z * ext_or(0u, uv_raw, vec4<f32>(0.0)).a;
        let uvt = uv_raw * v[0].y * r;
        let ts = ext_or(3u, uvt, vec4<f32>(0.5, 0.8, 1.0, 0.0));
        s.color = mix(s.color, v[2].rgb * ext_or(1u, uvt, vec4<f32>(0.5)).rgb, a);
        s.n = mix(s.n, ext_normal(2u, uvt), a);
        s.rough = mix(s.rough, ts.g, a);
        s.ao = mix(s.ao, ts.b, a);
        s.spec = mix(s.spec, 0.25, a);
    }
    return s;
}

// ---------------------------------------------------------------- 15 GLASS_TEX

fn glass_tex(in: VertexOutput, p: PbrInput, is_front: bool, uv_raw: vec2<f32>) -> Surf {
    let v = lp.v;
    var s = surf_new();
    let flags = p.material.flags;
    let diff = p.material.base_color;
    let mk = base_mask(flags, uv_raw, vec4<f32>(0.0, 0.5, 1.0, 1.0));
    let dirt = ext_or(0u, uv_raw, vec4<f32>(0.0));
    let d = mix(v[1].x, v[1].y, dirt.a);
    s.color = mix(diff.rgb * v[2].rgb, dirt.rgb, d);
    s.n = base_normal(flags, uv_raw);
    let nov = clamp(dot(to_world(in, p, is_front, s.n), p.V), 0.0, 1.0);
    let fres = 0.04 + 0.96 * pow(1.0 - nov, v[0].z);
    s.alpha = clamp(d + mix(v[0].x, v[0].y, fres * mix(diff.a, mk.g, v[0].w)), 0.0, 1.0);
    // TLM_VolumetricPerVertexDirectional (HL's compiled PS): DiffuseColor += 0.45 × SpecularColor
    // (0.04), SpecularColor = 0.
    s.color = clamp(s.color, vec3<f32>(0.0), vec3<f32>(1.0)) + vec3<f32>(0.018);
    s.rough = 0.5;
    s.metal = 0.0;
    s.ao = mk.b;
    s.spec = 0.0;
    if v[3].w > 0.5 {
        s.e = glass_fake_pbr(in, p, to_world(in, p, is_front, s.n), mk.g);
    }
    return s;
}

// ---------------------------------------------------------------- 30 COBWEB

// |ObjectScale| / |(1,1,1)| of the instance (the webs' mesh UV scalar).
fn cobweb_uv_scale(in: VertexOutput) -> f32 {
    var scale = 1.0;
#ifdef VERTEX_OUTPUT_INSTANCE_INDEX
    let m = mesh_functions::get_world_from_local(in.instance_index);
    scale = sqrt(dot(m[0].xyz, m[0].xyz) + dot(m[1].xyz, m[1].xyz) + dot(m[2].xyz, m[2].xyz)) * 0.57735027;
#endif
    return mix(1.0, scale, lp.v[3].x) * lp.v[3].y;
}

// UE DitherTemporalAA: threshold + d - 0.5, d = (mod(x + 2y, 5) + Random * noise) / 6.
fn cobweb_dither(t: f32, random: f32, frag: vec2<f32>) -> f32 {
    let q = vec2<u32>(frag);
    let pat = f32((q.x + 2u * q.y) % 5u);
    let noise = fract(52.9829189 * fract(dot(frag + vec2<f32>(f32(globals.frame_count % 64u) * 5.588238), vec2<f32>(0.06711056, 0.00583715))));
    return t + (pat + random * noise) / 6.0 - 0.5;
}

fn cobweb(in: VertexOutput, p: PbrInput, uv_raw: vec2<f32>, uv: vec2<f32>) -> Surf {
    let v = lp.v;
    var s = surf_new();
    let flags = p.material.flags;
    let d = p.material.base_color;
    let am = ext_or(0u, uv, vec4<f32>(1.0)).r;
    if v[3].z > 1.5 {
        // Masked: Diffuse × tint, SROA specular / roughness / AO, MF_EdgeMask dithered opacity.
        s.color = d.rgb * v[1].rgb;
        let mk = base_mask(flags, uv, vec4<f32>(0.5, 0.5, 1.0, 1.0));
        s.spec = mk.r;
        s.rough = mk.g;
        s.ao = mk.b;
        let src = select(select(am, mk.a, v[4].w > 0.5), d.a, v[3].w > 0.5);
        let a = clamp(src, 0.0, 1.0) * v[2].a;
        let t = (max(a, v[4].x) - a) * a;
        s.alpha = mix(a, cobweb_dither(t, v[4].y, in.position.xy), clamp(t * 10.0, 0.0, 1.0) * v[4].z);
        return s;
    }
    let ch = dot(d, v[0]);
    s.color = vec3<f32>(ch) * v[1].rgb;
    let m = select(ch * am, select(am, ch, v[3].w > 0.5), v[3].z > 0.5);
    s.alpha = clamp(m, 0.0, 1.0) * v[2].a;
    // UE saturates a translucent material's Opacity output (MaterialTemplate `GetMaterialOpacity`).
    // RC45b: `Opacity_Multiplier` 3 (MI_Cobweb_Thin_01_Sticky_Burn, the Forbidden Forest's spider-nest
    // strands) made the additive webs 3x HL's: solid blue bars in the deep forest (render-157 ff-sheet,
    // judged as godray cards). OPENHL_COBWEB_OPACITY_SAT=0 (v7.x = 1): RC45's unclamped product.
    if v[7].x < 0.5 {
        s.alpha = clamp(s.alpha, 0.0, 1.0);
    }
    // TLM_VolumetricPerVertexNonDirectional: diffuse only.
    s.spec = 0.0;
    s.rough = 1.0;
    s.e = v[2].rgb;
    if v[3].z > 0.5 {
        let n0 = ext_or(1u, uv_raw, vec4<f32>(0.0)).r;
        let n1 = ext_or(1u, uv_raw * v[4].x + vec2<f32>(n0), vec4<f32>(0.0)).r;
        let n2 = ext_or(1u, uv_raw * v[4].y, vec4<f32>(0.0)).r;
        let nv = dot(normalize(in.world_normal), p.V);
        let sparkle = clamp((fract(n1 + (n2 + nv) * 10.0) - v[4].z) * 1000.0, 0.0, 1.0) * v[4].w;
        let dist = length(ue_pos(in.world_position.xyz) + v[6].xyz);
        s.e = s.e + vec3<f32>(sparkle * (1.0 - clamp((dist + v[5].x) / max(v[5].y, 1e-3), 0.0, 1.0)));
    }
    return s;
}

// ---------------------------------------------------------------- 29 GLASS_FAKESPEC

// The sun's direction (View.AtmosphereLightDirection[0]): the first shadowed directional light.
fn sun_dir() -> vec3<f32> {
    let n = lights.n_directional_lights;
    for (var i = 0u; i < n; i++) {
        let l = lights.directional_lights[i];
        if (l.flags & mesh_view_types::DIRECTIONAL_LIGHT_FLAGS_SHADOWS_ENABLED_BIT) != 0u {
            return l.direction_to_light;
        }
    }
    if n > 0u {
        return lights.directional_lights[0].direction_to_light;
    }
    return vec3<f32>(0.0, 1.0, 0.0);
}

// MM_Glass_Advanced_FakeSpec from HL's compiled translucent base pass (layers.rs `glass_fakespec`).
fn glass_fakespec(in: VertexOutput, p: PbrInput, is_front: bool, uv_raw: vec2<f32>) -> Surf {
    let v = lp.v;
    var s = surf_new();
    let flags = p.material.flags;
    s.n = base_normal(flags, uv_raw);
    let n = to_world(in, p, is_front, s.n);
    let vv = p.V;
    let l = sun_dir();
    let h = normalize(vv + l);
    let noh = max(dot(h, n), 0.0);
    let c5 = clamp(dot(l, n), 0.0, 1.0);
    let c6 = clamp(1.0 - dot(vv, n), 0.0, 1.0);
    let r = mix(v[0].x, v[0].y, ext_or(0u, uv_raw, vec4<f32>(1.0)).r);
    // MF_AdvancedFakeSpec, full calculation (SimpleCalculation off), High quality.
    let lit_k = 0.1 + min(noh, 1.0) * c5 * c6 * (0.9 * v[6].x);
    let e = select(15000.0 - 14997.0 * pow(max(r, 1e-8), 0.08), 15000.0, r <= 0.0);
    let p2 = select(pow(max(min(noh, 1.0), 1e-8), e), 0.0, noh <= 0.0);
    let m = min(noh, 0.5) * c6;
    let m0 = m * m;
    let spec = lit_k * clamp(max(p2, m0 * m0 * 0.5) * (2.9 - 2.8 * r), 0.0, 0.5);
    let sss = v[2].rgb * (mix(1.0 - c6, c6 * c6, c5) * mix(0.3, 0.8, c5) + m0);
    s.e = min(max((v[0].z * spec + sss) * v[0].w, vec3<f32>(0.0)), vec3<f32>(v[1].x));
    // Content mask: two bump-offset samples (BumpOffset ratio 0.05, reference plane 0.5).
    let n0 = normalize(in.world_normal) * select(-1.0, 1.0, is_front);
    let vts = view_ts(in, n0, vv);
    let cr = ext_or(1u, uv_raw * v[3].w + vts * (v[5].x * 0.05 - 0.025), vec4<f32>(0.0)).r;
    let cg = ext_or(1u, uv_raw * v[4].w + vts * (v[5].y * 0.05 - 0.025), vec4<f32>(0.0));
    let c = (cr * v[5].z + cg.g * v[5].w) * (1.0 - r);
    let fr = pow(max(abs(1.0 - max(dot(n, vv), 0.0)), 1e-4), v[1].y);
    let f = mix(c, 1.0, fr);
    s.color = clamp(mix(v[4].rgb, v[3].rgb * clamp(f, 0.0, 1.0), f), vec3<f32>(0.0), vec3<f32>(1.0)) + vec3<f32>(0.018);
    let o = clamp(max(f, cg.b * v[1].z), 0.0, 1.0);
    s.alpha = clamp(mix(v[2].w, v[1].w, o) + r, 0.0, 1.0);
    s.rough = 0.5;
    s.metal = 0.0;
    s.spec = 0.0;
    s.ao = 1.0;
    return s;
}

// A UE/D3D cube-map direction → the 6-face strip (hlassets `cube_strip`), as surfaces.wgsl.
fn cube_strip_uv(d: vec3<f32>) -> vec2<f32> {
    let a = abs(d);
    var f = 0.0;
    var st = vec2<f32>(0.0);
    var ma = 1.0;
    if a.x >= a.y && a.x >= a.z {
        ma = a.x;
        if d.x > 0.0 { f = 0.0; st = vec2<f32>(-d.z, -d.y); } else { f = 1.0; st = vec2<f32>(d.z, -d.y); }
    } else if a.y >= a.z {
        ma = a.y;
        if d.y > 0.0 { f = 2.0; st = vec2<f32>(d.x, d.z); } else { f = 3.0; st = vec2<f32>(d.x, -d.z); }
    } else {
        ma = a.z;
        if d.z > 0.0 { f = 4.0; st = vec2<f32>(d.x, -d.y); } else { f = 5.0; st = vec2<f32>(-d.x, -d.y); }
    }
    let uv = clamp((st / max(ma, 1e-6) + 1.0) * 0.5, vec2<f32>(0.002), vec2<f32>(0.998));
    return vec2<f32>((f + uv.x) / 6.0, uv.y);
}

// MM_Glass_Basic_Texture `UseFakePBR` (layers.rs `glass_tex`): MF_InteriorGlassReflection →
// MF_AdvancedFakeSpec (SimpleCalculation, High quality), from HL's compiled translucent PS. All in
// UE world space (cm, Z up). Returns the emissive in UE units (× gain at the end).
fn glass_fake_pbr(in: VertexOutput, p: PbrInput, n_world: vec3<f32>, rough_tex: f32) -> vec3<f32> {
    let v = lp.v;
    let n = vec3<f32>(n_world.x, n_world.z, n_world.y);
    let vv = normalize(vec3<f32>(p.V.x, p.V.z, p.V.y));
    var actor = in.world_position.xyz;
#ifdef VERTEX_OUTPUT_INSTANCE_INDEX
    actor = mesh_functions::get_world_from_local(in.instance_index)[3].xyz;
#endif
    let a = ue_pos(actor);
    let dist = distance(a, ue_pos(view.world_position.xyz));
    let k = 1.0 + 2.0 * min(0.0005 * clamp(dist - 200.0, 0.0, dist), 1.0);
    let l = normalize(v[3].xyz - a);
    let h = normalize(vv + l);
    let noh = max(dot(h, n), 0.0);
    let c13 = min(noh, 1.0);
    let r = mix(v[4].y, v[4].z, rough_tex);
    let e = select(15000.0 - 14997.0 * pow(max(r, 1e-8), 0.08), 15000.0, r <= 0.0);
    let p2 = select(pow(max(c13, 1e-8), e), 0.0, c13 <= 0.0);
    let nov = dot(n, vv);
    let c6 = clamp(1.0 - nov, 0.0, 1.0);
    let m = min(noh, 0.5) * c6;
    let m0 = m * m;
    let spec = max(p2, m0 * m0 * 0.5) * (2.9 - 2.8 * r) * k;
    // Interior_Cube_Map at mip 0: the reflection vector rotated about the axis (RotateAboutAxis).
    var sss = vec3<f32>(0.0);
    if has_tex(1u) {
        let rv = 2.0 * n * nov - vv;
        let ax = v[6].xyz;
        let d = dot(ax, rv);
        let u = rv - ax * d;
        let w = cross(ax, u);
        let rr = normalize(u * cos(v[5].y) + w * sin(v[5].y) + ax * d);
        sss = ext_clamped(1u, cube_strip_uv(rr)).rgb * v[7].rgb;
    }
    let c5 = clamp(dot(l, n), 0.0, 1.0);
    let lit = mix(1.0 - c6, c6 * c6, c5) * mix(0.3, 0.8, c5);
    let em = (v[4].x * spec + sss * (lit + m0)) * v[4].w;
    return min(max(em, vec3<f32>(0.0)), vec3<f32>(v[5].x));
}

// ---------------------------------------------------------------- 14 RUGS

// UE Blend_Overlay (Base decides the branch).
fn overlay(base: f32, blend: f32) -> f32 {
    return select(1.0 - 2.0 * (1.0 - base) * (1.0 - blend), 2.0 * base * blend, base < 0.5);
}

fn rugs(in: VertexOutput, p: PbrInput, is_front: bool, uv_raw: vec2<f32>, uvt: vec2<f32>) -> Surf {
    let v = lp.v;
    var s = surf_new();
    let flags = p.material.flags;
    // Palette by the colour masks (UV0).
    let cm = ext_or(0u, uv_raw, vec4<f32>(0.0));
    var pal = mix(mix(mix(v[2].rgb, v[3].rgb, cm.r), v[4].rgb, cm.g), v[5].rgb, cm.b);
    if has(F_SECOND_MASKS) {
        let cm2 = ext_or(1u, uv_raw, vec4<f32>(0.0));
        pal = mix(mix(mix(pal, v[6].rgb, cm2.r), v[7].rgb, cm2.g), v[8].rgb, cm2.b);
    }
    // Fine / worn layers at UV0 × Texture Scale (the slots' uv_transform).
    let fine = base_mask(flags, uvt, vec4<f32>(0.5, 0.8, 1.0, 1.0));
    let worn = ext_or(3u, uvt, vec4<f32>(0.5, 0.8, 1.0, 1.0));
    let wm = dot(ext_or(4u, uv_raw * v[1].xy, vec4<f32>(0.0)).rgb, v[9].rgb);
    let w = clamp(overlay(wm * v[0].z, worn.r) + v[0].y, 0.0, 1.0);
    let c = mix(desaturate(pal * fine.r, v[0].w), p.material.base_color.rgb, w);
    var nt = mix(base_normal(flags, uvt), ext_normal(2u, uvt), w);
    if has(F_WRINKLES) {
        let a = v[10].x * 6.283185307;
        let q = uv_raw * v[1].zw - vec2<f32>(0.5);
        let r = vec2<f32>(q.x * cos(a) - q.y * sin(a), q.x * sin(a) + q.y * cos(a)) + vec2<f32>(0.5);
        nt = rnm(nt, ext_normal(5u, r));
    }
    s.n = normalize(nt);
    let fz = fuzzy(c, to_world(in, p, is_front, s.n), p.V, 0.2, 10.0, 1.2);
    s.color = mix(c, fz, v[0].x);
    s.rough = mix(fine.g, worn.g, w);
    s.ao = mix(fine.b, worn.b, w);
    s.metal = 0.0;
    s.spec = 0.5;
    return s;
}

// ---------------------------------------------------------------- 13 GLASS_OPAQUE

fn glass_opaque(in: VertexOutput, p: PbrInput, is_front: bool, uv_raw: vec2<f32>) -> Surf {
    let v = lp.v;
    var s = surf_new();
    let flags = p.material.flags;
    let base = p.material.base_color;
    let mk = base_mask(flags, uv_raw, vec4<f32>(0.0, 0.0, 1.0, 0.0));
    s.n = base_normal(flags, uv_raw);
    let n = to_world(in, p, is_front, s.n);
    let nov = clamp(dot(n, p.V), 0.0, 1.0);
    let c = mix(base.rgb * v[2].rgb, base.rgb, base.a);
    let h = mk.a;
    let fh = h * pow(1.0 - nov, 3.0 * h);
    let pane = c * clamp(pow(nov, v[0].x) * pow(max(1.0 - fh, 0.0), v[0].x * 10.0), 0.0, 1.0);
    let c10 = mix(pane, c * v[0].y * 2.0, pow(1.0 - nov, 6.0));
    s.color = clamp(mix(c10, c, base.a), vec3<f32>(0.03), vec3<f32>(1.0));
    s.rough = mix(v[0].z, v[0].w, mk.g);
    s.ao = mk.b;
    s.metal = 0.0;
    s.spec = 0.5;
    return s;
}

// ---------------------------------------------------------------- 12 SIMPLE_MOSS

fn simple_moss(in: VertexOutput, p: PbrInput, is_front: bool, uv_raw: vec2<f32>, uvt: vec2<f32>, vc: vec4<f32>) -> Surf {
    let v = lp.v;
    var s = surf_new();
    let flags = p.material.flags;
    let flat = vec3<f32>(0.0, 0.0, 1.0);
    let sro = has(F_SRO_MOSS);
    let mk = base_mask(flags, uvt, vec4<f32>(0.0, 0.7, 1.0, 1.0));
    var nt = mix(flat, base_normal(flags, uvt), v[0].x);
    s.color = p.material.base_color.rgb;
    s.rough = mk.g;
    s.ao = mk.b;
    s.metal = select(mk.r, v[1].z, has(F_METAL_CONST));
    s.spec = 0.5;
    if sro {
        // MM_BasicSRO_Moss: the BasicSRO base with its adjusters; SRO.R is specular.
        nt = normal_height(base_normal(flags, uvt), v[0].x);
        s.color = s.color * v[2].w;
        s.spec = mk.r + v[2].x;
        s.rough = mk.g + v[2].y;
        s.ao = mk.b + v[2].z;
        s.metal = 0.0;
    }
    s.n = nt;
    // Moss: the world XY (top) projection, WorldPosition × tiling / 10024 cm.
    let wp = ue_pos(p.world_position.xyz) * v[1].x / 10024.0;
    var md = ext_or(0u, wp.xy, vec4<f32>(0.0)).rgb;
    let mn = ext_normal(1u, wp.xy);
    // Tangent of the top projection = world X / Y (UE), green down (ours was flipped on unpack).
    let mn_ue = vec3<f32>(mn.x, -mn.y, mn.z);
    if sro {
        // MF_Overland_Moss: FuzzyShading(moss, moss normal) × Moss Color.
        md = fuzzy(md, normalize(vec3<f32>(mn_ue.x, mn_ue.z, mn_ue.y)), p.V, v[4].x, v[4].y, v[4].z) * v[3].rgb;
    }
    let ms = ext_or(2u, uv_raw, vec4<f32>(0.5, 0.5, 1.0, 1.0));
    let n_up = to_world(in, p, is_front, normalize(mix(flat, nt, v[0].y)));
    let up = (dot(n_up, vec3<f32>(0.0, 1.0, 0.0)) + 1.0) * 0.5;
    let a = clamp(mix(-4.0, v[0].z, up), 0.0, 1.0) * vc.a * v[0].w;
    s.color = mix(s.color, md, a);
    s.rough = mix(s.rough, ms.g + v[1].y, a);
    s.ao = mix(s.ao, ms.b, a);
    s.spec = mix(s.spec, select(0.5, ms.r, has(F_GROUND_SRO) || sro), a);
    s.metal = mix(s.metal, 0.0, a);
    s.nw = vec4<f32>(normalize(vec3<f32>(mn_ue.x, mn_ue.z, mn_ue.y)), a);
    return s;
}

// ---------------------------------------------------------------- 31 ODB_MOSS

// MM_ObjectDistanceBlend_Moss (layers.rs `odb_moss`): ground -> object by painted VertexColor.R,
// then the Overland moss on top (MF_Overland_OpacityMaskMoss, as SIMPLE_MOSS's SRO path).
fn odb_moss(in: VertexOutput, p: PbrInput, is_front: bool, uv_raw: vec2<f32>, uvt: vec2<f32>, vc: vec4<f32>) -> Surf {
    let v = lp.v;
    var s = surf_new();
    let flags = p.material.flags;
    let flat = vec3<f32>(0.0, 0.0, 1.0);
    var a = 1.0;
    if v[5].z > 0.5 {
        a = vc.r;
        if v[5].w > 0.5 {
            let noise = ext_or(5u, uv_raw * v[5].x, vec4<f32>(1.0)).r * v[5].y;
            a = vc.r / max(noise, 1e-4);
        }
        a = clamp(a, 0.0, 1.0);
    }
    let omk = base_mask(flags, uvt, vec4<f32>(0.0, 0.5, 1.0, 1.0));
    // WorldAlignedTexture's Z Texture: WorldPosition / -TextureSize, UE XY.
    let gp = ue_pos(p.world_position.xyz) / -max(v[6].x, 1.0);
    let gc = ext_or(3u, gp.xy, vec4<f32>(0.5)).rgb;
    let gm = ext_or(4u, uv_raw, vec4<f32>(0.0, 0.5, 1.0, 1.0));
    s.color = mix(gc, p.material.base_color.rgb, a);
    s.rough = mix(gm.g, omk.g, a);
    s.ao = mix(gm.b, omk.b, a);
    s.metal = mix(select(gm.r, 0.0, v[6].y > 0.5), select(omk.r, 0.0, v[6].z > 0.5), a);
    s.spec = 0.5;
    let nt = base_normal(flags, uvt);
    s.n = nt;
    // Moss: top projection at WorldPosition x Tiling_1 / 10024 cm, FuzzyShading x Moss Color.
    let wp = ue_pos(p.world_position.xyz) * v[1].x / 10024.0;
    var md = ext_or(0u, wp.xy, vec4<f32>(0.0)).rgb;
    let mn = ext_normal(1u, wp.xy);
    let mn_ue = vec3<f32>(mn.x, -mn.y, mn.z);
    let mnw = normalize(vec3<f32>(mn_ue.x, mn_ue.z, mn_ue.y));
    md = fuzzy(md, mnw, p.V, v[4].x, v[4].y, v[4].z) * v[3].rgb;
    let ms = ext_or(2u, uv_raw, vec4<f32>(0.5, 0.5, 1.0, 1.0));
    let n_up = to_world(in, p, is_front, normalize(mix(flat, nt, v[0].y)));
    let up = (dot(n_up, vec3<f32>(0.0, 1.0, 0.0)) + 1.0) * 0.5;
    // No moss until its diffuse has streamed in (else a black layer flashes in first).
    let ma = select(0.0, clamp(mix(-4.0, v[0].z, up), 0.0, 1.0) * vc.a * v[0].w, has_tex(0u));
    s.color = mix(s.color, md, ma);
    s.rough = mix(s.rough, ms.g + v[1].y, ma);
    s.ao = mix(s.ao, ms.b, ma);
    s.spec = mix(s.spec, ms.r, ma);
    s.metal = mix(s.metal, 0.0, ma);
    s.nw = vec4<f32>(mnw, ma);
    return s;
}

// ---------------------------------------------------------------- 11 LAMP

fn lamp(p: PbrInput, uv_raw: vec2<f32>) -> Surf {
    let v = lp.v;
    var s = surf_new();
    let flags = p.material.flags;
    // Top Layer Base Color (UV0) over the parallax-offset lamp picture (the base slot's sample).
    let top = ext_or(0u, uv_raw, vec4<f32>(0.0));
    s.color = mix(p.material.base_color.rgb, top.rgb, top.a);
    s.n = normal_height(base_normal(flags, uv_raw), v[0].z);
    if has(F_USE_MRO) {
        let mk = base_mask(flags, uv_raw, vec4<f32>(0.0, 0.5, 1.0, 1.0));
        s.metal = mk.r;
        s.rough = mk.g;
        s.ao = mk.b;
    } else {
        s.metal = 0.0;
        s.rough = top.a;
        s.ao = 1.0;
    }
    s.spec = 0.5;
    s.emis = 1.0 - top.a;
    return s;
}

// ---------------------------------------------------------------- 10 POM

// UE ParallaxOcclusionMapping (Reference Plane 1, height in the mask's A): `vts` = the camera
// vector in (UE) tangent space. Steps = floor(lerp(Max, Min, |V.N|)), UV step = -V.xy / V.z ×
// ratio / steps; the first sample under the ray is refined linearly. Returns the offset UV.
fn pom_uv(uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>, vts: vec3<f32>, ratio: f32, min_steps: f32, max_steps: f32) -> vec2<f32> {
    let steps = clamp(floor(mix(max_steps, min_steps, clamp(abs(vts.z), 0.0, 1.0))), 1.0, 64.0);
    let stepsize = 1.0 / steps;
    let uvdist = -vts.xy / max(vts.z, 0.05) * ratio * stepsize;
    var ray = 1.0;
    var old_ray = 1.0;
    var old_tex = 1.0;
    var offset = vec2<f32>(0.0);
    let n = i32(steps) + 2;
    for (var i = 0; i < n; i = i + 1) {
        let t = mask_tex_grad(uv + offset, dx, dy).a;
        if ray < t {
            let x = (t - ray) / max((old_ray - old_tex) + (t - ray), 1e-5);
            offset = offset - x * uvdist;
            break;
        }
        old_ray = ray;
        ray = ray - stepsize;
        offset = offset + uvdist;
        old_tex = t;
    }
    return uv + offset;
}

fn pom(p: PbrInput, uva: vec2<f32>, uvs: vec2<f32>, vc: vec4<f32>) -> Surf {
    let v = lp.v;
    var s = surf_new();
    let flags = p.material.flags;
    let a_mk = base_mask(flags, uva, vec4<f32>(1.0));
    let b_mk = ext_or(2u, uvs, vec4<f32>(1.0));
    let h = mix(b_mk.a, a_mk.a, v[5].z);
    let al = height_alpha(vc.r * v[5].x, h, v[5].y);
    s.color = mix(p.material.base_color.rgb * v[6].x, ext_or(0u, uvs, vec4<f32>(1.0)).rgb * v[6].y, al);
    s.n = mix(normal_height(base_normal(flags, uva), v[6].z), normal_height(ext_normal(1u, uvs), v[6].w), al);
    s.rough = mix(a_mk.g + v[7].x, b_mk.g + v[7].y, al);
    s.ao = mix(a_mk.b, b_mk.b, al);
    let r = mix(a_mk.r, b_mk.r, al);
    if has(F_USE_MROH) {
        s.spec = 0.5 + v[7].z;
        s.metal = r + v[7].w;
    } else {
        s.spec = r + v[7].z;
        s.metal = v[7].w;
    }
    return s;
}

// ---------------------------------------------------------------- 9 CLOTH

fn cloth(in: VertexOutput, p: PbrInput, is_front: bool, uv_raw: vec2<f32>) -> Surf {
    let v = lp.v;
    var s = surf_new();
    let flags = p.material.flags;
    let diff = p.material.base_color;
    // Colour mask palette (UV0, or world XY / -|ColorSize| with WorldAlignedColorMask).
    var uvm = uv_raw;
    if has(F_WORLD_COLOR_MASK) {
        uvm = (ue_pos(p.world_position.xyz) / -v[5].xyz).xy;
    }
    let m = ext_or(1u, uvm, vec4<f32>(1.0));
    let one = vec3<f32>(1.0);
    let pal = mix(one, v[2].rgb, m.r) * mix(one, v[3].rgb, m.g) * mix(one, v[4].rgb, m.b);
    let c = diff.rgb * pal * v[0].w;
    // Detail normal (UV0 × Detail Scale) flattened by 1 − Diffuse.A, × Detail Amount, RNM onto the normal.
    let flat = vec3<f32>(0.0, 0.0, 1.0);
    let dn = mix(ext_normal(0u, uv_raw * v[1].x), flat, 1.0 - diff.a);
    let nt = normalize(rnm(base_normal(flags, uv_raw), mix(flat, dn, v[1].y)));
    s.n = nt;
    let fz = fuzzy(c, to_world(in, p, is_front, nt), p.V, 0.2, 10.0, 1.2);
    s.color = mix(c, fz, diff.a * v[1].z);
    let mk = base_mask(flags, uv_raw, vec4<f32>(0.0, 0.8, 1.0, 1.0));
    s.metal = mk.r + v[0].y;
    s.rough = mk.g + v[0].x;
    s.ao = mk.b + v[0].z;
    s.spec = 0.5;
    return s;
}

// ---------------------------------------------------------------- 3 MOSS

// MF_WorldAlignedTextureFast's weights: max(|N| - Tightening, 0), normalised (UE axes).
fn wa_weights(n_ue: vec3<f32>, tightening: f32) -> vec3<f32> {
    let w = max(abs(n_ue) - vec3<f32>(tightening), vec3<f32>(0.0));
    return w / max(w.x + w.y + w.z, 1e-4);
}

fn moss(in: VertexOutput, p: PbrInput, is_front: bool, uv_raw: vec2<f32>, uvt: vec2<f32>, vc: vec4<f32>) -> Surf {
    let v = lp.v;
    var s = surf_new();
    let flags = p.material.flags;
    var diff = p.material.base_color.rgb;
    var mk = base_mask(flags, uvt, vec4<f32>(1.0));
    var nbase = base_normal(flags, uvt);
    if has(F_TWO_LAYERS) {
        // M_P_Detail2Layers_Moss_HRO: HeightLerp(A, B, VertexColor.R × Opcity B, SROH A.A, contrast).
        let uvb = uv_raw * v[14].y;
        let al = height_alpha(vc.r * v[14].z, mk.a, v[14].w);
        diff = mix(diff, ext_or(6u, uvb, vec4<f32>(0.5)).rgb, al);
        mk = mix(mk, ext_or(8u, uvb, vec4<f32>(1.0)), al);
        nbase = mix(nbase, ext_normal(7u, uvb), al);
    }
    // Base: DetailTexturing(Scale, Diffuse, Detail Diffuse, I, NormalHeight(Normal), Detail Normal, I).
    let uvd = uv_raw * v[4].x;
    let dd = ext_or(0u, uvd, vec4<f32>(0.5)).rgb;
    var c = clamp(diff * mix(vec3<f32>(1.0), vec3<f32>(0.5) + dd, v[4].y), vec3<f32>(0.0), vec3<f32>(1.0));
    // Diffuse Brightness * Desaturation(detail * Diffuse Adjuster, Diffuse Desaturation).
    c = v[5].w * desaturate(c * v[5].rgb, v[1].x);
    let dn = ext_normal(1u, uvd);
    let nt = normal_height(nbase, v[0].w) + vec3<f32>(dn.xy * v[4].z, 0.0);
    s.color = c;
    s.n = nt;
    s.rough = mk.g + v[0].x;
    s.ao = mk.b + v[0].z;
    s.metal = v[1].w;
    s.spec = 0.5;

    // Moss layer (MF_WTombMoss / MF_WTombMoss_NonTile).
    var md: vec3<f32>;
    var mn = vec3<f32>(0.0, 0.0, 1.0);
    var ms: vec4<f32>;
    var mnw = vec3<f32>(0.0);
    let geo_n = normalize(p.world_normal) * select(-1.0, 1.0, is_front);
    if has(F_WORLD_ALIGNED) {
        md = wa_color(2u, p, geo_n, v[8].x, v[8].y, vec4<f32>(0.0)).rgb;
        ms = wa_color(4u, p, geo_n, v[8].x, v[8].y, vec4<f32>(0.5, 0.8, 1.0, 0.0));
        mnw = wa_normal(3u, p, geo_n, v[8].x, v[8].y);
        md = fuzzy(md, geo_n, p.V, v[10].x, v[10].y, v[10].z) * v[8].w;
    } else {
        let uvm = uv_raw * v[8].x;
        md = ext_or(2u, uvm, vec4<f32>(0.0)).rgb * v[9].rgb;
        md = fuzzy(md, geo_n, p.V, v[10].x, v[10].y, v[10].z);
        let n = ext_normal(3u, uvm);
        mn = normalize(n * vec3<f32>(v[8].z, v[8].z, 1.0));
        ms = ext_or(4u, uvm, vec4<f32>(0.5, 0.8, 1.0, 0.0));
    }
    // Blend alpha: VertexColor.A * saturate(lerp(-4, WorldLandMask, (N_world . up + 1) / 2)),
    // N = lerp(flat, final normal, blend normal); grunge via the Custom node; × MossOpacity (not clamped).
    let n_mask = to_world(in, p, is_front, mix(vec3<f32>(0.0, 0.0, 1.0), normalize(nt), v[6].z));
    let upf = (dot(n_mask, vec3<f32>(0.0, 1.0, 0.0)) + 1.0) * 0.5;
    let land = clamp(mix(-4.0, v[6].y, upf), 0.0, 1.0);
    let x = land * vc.a;
    let grunge = ext_or(5u, uv_raw * v[6].w, vec4<f32>(0.0)) * v[7];
    // No moss until its diffuse has streamed in (else a black layer flashes in first).
    let a = select(0.0, mask_custom(x, grunge) * v[6].x, has_tex(2u));
    // MatLayerBlend_Standard: lerp every attribute (moss has Metallic 0).
    s.color = mix(s.color, md, a);
    s.rough = mix(s.rough, ms.g + v[11].y, a);
    s.ao = mix(s.ao, ms.b + v[11].z, a);
    s.spec = mix(s.spec, ms.r + v[11].x, a);
    s.metal = mix(s.metal, 0.0, a);
    if has(F_WORLD_ALIGNED) {
        s.nw = vec4<f32>(mnw, a);
    } else {
        s.n = mix(normalize(s.n), mn, a);
    }
    return s;
}

// MF_WorldAlignedTextureFast "Base": UV = WorldPosition / -TextureSize (UE cm); planes yz / xz /
// xy weighted by max(|N| - Tightening, 0) normalised (UE axes); `geo_n` = our world normal.
fn wa_color(i: u32, p: PbrInput, geo_n: vec3<f32>, size: f32, tightening: f32, d: vec4<f32>) -> vec4<f32> {
    let wp = ue_pos(p.world_position.xyz) / -max(abs(size), 1.0);
    let w = wa_weights(vec3<f32>(geo_n.x, geo_n.z, geo_n.y), tightening);
    return w.x * ext_or(i, wp.yz, d) + w.y * ext_or(i, wp.xz, d) + w.z * ext_or(i, wp.xy, d);
}

// MF_WorldAlignedTextureFast "Normal" in world space (ours): each plane's tangent normal around
// the geometric normal (the Custom node's cross / ortho frames), summed by weight.
fn wa_normal(i: u32, p: PbrInput, geo_n: vec3<f32>, size: f32, tightening: f32) -> vec3<f32> {
    let wp = ue_pos(p.world_position.xyz) / -max(abs(size), 1.0);
    let nu = vec3<f32>(geo_n.x, geo_n.z, geo_n.y);
    let w = wa_weights(nu, tightening);
    let nx = ext_normal(i, wp.yz);
    let ny = ext_normal(i, wp.xz);
    let nz = ext_normal(i, wp.xy);
    let up_ue = vec3<f32>(0.0, 0.0, 1.0);
    let fx = frame_n(nu, up_ue, vec3<f32>(select(-1.0, 1.0, nu.x >= 0.0) * nx.x, nx.y, nx.z));
    let fy = frame_n(nu, up_ue, vec3<f32>(select(1.0, -1.0, nu.y >= 0.0) * ny.x, ny.y, ny.z));
    let fz = frame_n(nu, vec3<f32>(0.0, 1.0, 0.0), vec3<f32>(select(-1.0, 1.0, nu.z >= 0.0) * nz.x, nz.y, nz.z));
    let n_ue = normalize(w.x * fx + w.y * fy + w.z * fz);
    return vec3<f32>(n_ue.x, n_ue.z, n_ue.y);
}

// A world-space direction in the mesh's tangent space (the inverse of `to_world`).
fn to_tangent(in: VertexOutput, p: PbrInput, is_front: bool, w: vec3<f32>) -> vec3<f32> {
#ifdef VERTEX_TANGENTS
    let TBN = calculate_tbn_mikktspace(p.world_normal, in.world_tangent);
    var t = vec3<f32>(dot(w, normalize(TBN[0])), dot(w, normalize(TBN[1])), dot(w, normalize(TBN[2])));
    let double_sided = (p.material.flags & pbr_types::STANDARD_MATERIAL_FLAGS_DOUBLE_SIDED_BIT) != 0u;
    if double_sided && !is_front {
        t = -t;
    }
    return t;
#else
    return vec3<f32>(0.0, 0.0, 1.0);
#endif
}

// One world-aligned plane's normal: tangent normal `t` in the frame around the unit normal `n`
// built from `axis` (MF_WorldAlignedTextureFast Custom node, UE axes).
fn frame_n(n: vec3<f32>, axis: vec3<f32>, t: vec3<f32>) -> vec3<f32> {
    let c = cross(n, axis);
    let cl = length(c);
    if cl < 1e-4 {
        return n;
    }
    let cn = c / cl;
    let o = normalize(cross(c, n));
    // signedNorm = sampled * (sign, -1, 1): UE's green is down; ours is already flipped.
    return cn * t.x + o * t.y + n * t.z;
}

// ---------------------------------------------------------------- 4 LAYERS2 / 5 LAYERS3

fn layer_metal(mk: vec4<f32>, sro: bool) -> f32 {
    return select(mk.r, 0.0, sro);
}

fn layers2(in: VertexOutput, p: PbrInput, uv_raw: vec2<f32>, uva: vec2<f32>, uvs: vec2<f32>, h_raw: f32, vc: vec4<f32>) -> Surf {
    let v = lp.v;
    var s = surf_new();
    let flags = p.material.flags;
    let uvb = uvs * v[4].z;
    let a_mk = base_mask(flags, uva, vec4<f32>(1.0));
    let b_mk = ext_or(2u, uvb, vec4<f32>(1.0));
    let h = 1.0 - h_raw;
    // Transition phase: the Custom node on vertex red (or the wind-response up mask) and grunge.
    var x = vc.r;
    if has(F_UP_MASK) {
        let up = clamp((dot(normalize(p.world_normal), vec3<f32>(0.0, 1.0, 0.0)) + v[11].y) * v[11].z, 0.0, 1.0) + v[11].w;
        x = mix(0.0, vc.r, v[11].x) + up;
    }
    let grunge = ext_or(3u, uv_raw * v[10].x, vec4<f32>(0.0)) * v[9];
    let w = mask_custom(x, grunge) * v[5].x;
    let al = height_alpha(w, h, v[5].y);
    let ca = p.material.base_color.rgb * v[6].x;
    let cb = ext_or(0u, uvb, vec4<f32>(1.0)).rgb * v[6].y;
    s.color = mix(ca, cb, al);
    let na = normal_height(base_normal(flags, uva), v[6].z);
    let nb = normal_height(ext_normal(1u, uvb), v[6].w);
    s.n = mix(na, nb, al);
    s.rough = mix(a_mk.g + v[7].x, b_mk.g + v[7].y, al);
    s.ao = mix(a_mk.b + v[7].z, b_mk.b + v[7].w, al);
    s.metal = mix(layer_metal(a_mk, has(F_A_SRO)) + v[8].x, layer_metal(b_mk, has(F_B_SRO)) + v[8].y, al);
    s.spec = 0.5;
    return s;
}

fn layers3(in: VertexOutput, p: PbrInput, uv_raw: vec2<f32>, uva: vec2<f32>, uvs: vec2<f32>, h_raw: f32, vc: vec4<f32>) -> Surf {
    let v = lp.v;
    var s = surf_new();
    let flags = p.material.flags;
    let uvb = uvs * v[4].z;
    let uvc = uvs * v[4].w;
    let a_mk = base_mask(flags, uva, vec4<f32>(1.0));
    let b_mk = ext_or(2u, uvb, vec4<f32>(1.0));
    let c_mk = ext_or(5u, uvc, vec4<f32>(1.0));
    let h = 1.0 - h_raw;
    // Layer weights: B = VertexColor.G * Opcity B; C = dot(VertexColor.rgb, Layer C Vertex Channel) * Opcity C.
    let wb = vc.g * v[5].x;
    let wc = dot(vc.rgb, v[10].rgb) * v[5].z;
    let ab = height_alpha(wb, h, v[5].y);
    let ac = height_alpha(wc, h, v[5].w);
    let ca = p.material.base_color.rgb * v[6].x;
    let cb = ext_or(0u, uvb, vec4<f32>(1.0)).rgb * v[6].y;
    let cc = ext_or(3u, uvc, vec4<f32>(1.0)).rgb * v[9].rgb;
    s.color = mix(mix(ca, cb, ab), cc, ac);
    // Raw normals at High (the graph's NormalHeight nodes feed only the Low branch).
    let na = base_normal(flags, uva);
    let nb = ext_normal(1u, uvb);
    let nc = ext_normal(4u, uvc);
    s.n = mix(mix(na, nb, ab), nc, ac);
    s.rough = mix(mix(a_mk.g + v[7].x, b_mk.g + v[7].y, ab), c_mk.g + v[7].z, ac);
    s.ao = mix(mix(a_mk.b, b_mk.b, ab), c_mk.b, ac);
    if has(F_METAL_CONST) {
        s.metal = v[8].x;
    } else {
        s.metal = mix(mix(layer_metal(a_mk, has(F_A_SRO)), layer_metal(b_mk, has(F_B_SRO)), ab), layer_metal(c_mk, has(F_C_SRO)), ac);
    }
    s.spec = 0.5;
    return s;
}

// ---------------------------------------------------------------- 7 CLIFF

// UE BlendAngleCorrectedNormals (reoriented normal mapping, unnormalised).
fn rnm(base: vec3<f32>, add: vec3<f32>) -> vec3<f32> {
    let t = vec3<f32>(base.xy, base.z + 1.0);
    let u = vec3<f32>(-add.xy, add.z);
    return t * dot(t, u) - u * t.z;
}

// MF_PerInstanceObjectRadius "pre-multiplied": ObjectRadius × 0.001 (v1.z) × the instance's scale
// (distance between the world images of the local origin and of normalize(1, 1, 1)).
fn cliff_radius(in: VertexOutput) -> f32 {
#ifdef VERTEX_OUTPUT_INSTANCE_INDEX
    let m = mesh_functions::get_world_from_local(in.instance_index);
    let scale = length((m * vec4<f32>(vec3<f32>(0.57735027), 0.0)).xyz);
#else
    let scale = 1.0;
#endif
    return lp.v[1].z * scale;
}

fn cliff(in: VertexOutput, p: PbrInput, is_front: bool, uv_raw: vec2<f32>, uvb: vec2<f32>, r: f32) -> Surf {
    let v = lp.v;
    var s = surf_new();
    let flags = p.material.flags;
    // RGBA_Mask at UV0 warped by T_Waves_N(UV0 × Noise_Breakup_Scale).rg × Mask_Warp × 0.01.
    var uvm = uv_raw;
    if has_tex(14u) {
        uvm = uv_raw + (ext(14u, uv_raw * v[2].x).rg * 2.0 - 1.0) * v[2].y;
    }
    let mask = ext_or(3u, uvm, vec4<f32>(0.0));
    let uvbl = uv_raw * v[1].y * r;
    // Normals: RNM(Object_Normal × (I, I, 1), (lerp(base, blend, R).xy × Base Normal Intensity, 1)),
    // then DetailTexturing's detail normal (UV0 × Detail_Scale).
    let n_obj = ext_normal(4u, uv_raw) * vec3<f32>(v[0].x, v[0].x, 1.0);
    let nmix = mix(base_normal(flags, uvb), ext_normal(1u, uvbl), mask.r);
    let n49 = rnm(n_obj, vec3<f32>(nmix.xy * v[0].y, 1.0));
    let dn = ext_normal(5u, uv_raw * v[0].z);
    let n45 = n49 + vec3<f32>(dn.xy * v[0].w, 0.0);
    // Colour: lerp(saturate(base × tint), blend × tint, R), × Wear_Lightness by G, world noise.
    let cb = clamp(p.material.base_color.rgb * v[4].rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    let cbl = ext_or(0u, uvbl, vec4<f32>(1.0)).rgb * v[5].rgb;
    let c38 = mix(cb, cbl, mask.r);
    let c39 = mix(c38, c38 * v[1].w, mask.g);
    var c = c39;
    if has_tex(15u) {
        // MF_WorldNoise: MF_WorldAlignedTextureCheap (the dominant axis' plane, 8000 cm tiles).
        let nw = normalize(p.world_normal);
        let nu = vec3<f32>(nw.x, nw.z, nw.y);
        var w = pow(abs(nu), vec3<f32>(64.0));
        w = round(w / max(w.x + w.y + w.z, 1e-6));
        let pp = ue_pos(p.world_position.xyz) / 8000.0;
        let uvn = mix(mix(pp.yz, pp.xz, w.y), pp.xy, w.z);
        let t = cheap_contrast(1.0 - ext(15u, uvn).r, v[2].z);
        c = mix(c39, mix(c39, v[3].rgb * c39, t), v[2].w);
    }
    // MF_TEST_Lichen_Cavity_Cheap (cavity by mask B, lichen by its own alpha), UVs × the radius.
    let uvc = uv_raw * v[6].x * r;
    let uvl = uv_raw * v[7].x * r;
    let cav_c = v[8].rgb * ext_or(6u, uvc, vec4<f32>(1.0)).rgb;
    let cav_n = ext_normal(7u, uvc) * v[6].w;
    let lic = ext_or(8u, uvl, vec4<f32>(0.0));
    let lic_c = v[9].rgb * lic.rgb;
    let lic_n = ext_normal(9u, uvl);
    let a_cav = mix(0.0, cheap_contrast(mask.b, v[6].z), v[6].y);
    let flat = vec3<f32>(0.0, 0.0, 1.0);
    let n19 = rnm(mix(flat, cav_n, a_cav), mix(flat, lic_n, v[7].z));
    let c14 = mix(c, lic_c, lic.a);
    let c15 = mix(c, c14, v[7].y);
    let c13 = mix(c, cav_c, v[6].y);
    s.color = mix(c15, c13, mask.b);
    s.n = normalize(rnm(n45, n19));
    let mb = base_mask(flags, uvb, vec4<f32>(0.0, 0.7, 1.0, 0.5));
    let mbl = ext_or(2u, uvbl, vec4<f32>(0.0, 0.7, 1.0, 0.5));
    let m40 = mix(mb.rgb, mbl.rgb, mask.r);
    s.rough = m40.g;
    // Blend_Screen(AO, mask A).
    s.ao = 1.0 - (1.0 - m40.b) * (1.0 - mask.a);
    s.metal = 0.0;
    s.spec = 0.5;
    if v[14].w > 0.5 {
        // MM_TreeBark_ObjectDistanceBlend_Moss's wet streaks (layers.rs `cliff`), UE axes / cm.
        let wpu = ue_pos(p.world_position.xyz);
        let nv = normalize(in.world_normal);
        let ws = wpu * v[13].x;
        let a = clamp(mix(0.5, abs(nv.z), 3.0), 0.0, 1.0);
        let noise = mix(ext(14u, ws.yz).g, ext(14u, ws.xz).g, a);
        let m0 = max(clamp(length(wpu) * v[14].x, 0.0, 1.0), abs(nv.y));
        let dry = max(clamp((noise - v[13].y) * v[13].z, 0.0, 1.0), m0);
        s.rough = clamp(mix(v[13].w, s.rough, dry), 0.0, 1.0);
        s.color = mix(s.color, s.color * mix(v[14].y, 1.0, m0), dry);
    }
    // MF_TEST_Moss_Cheap top blend on up-facing faces (object normal blended by TopBlend_N_Blend).
    if v[10].y > 0.0 {
        let uvt = uv_raw * v[10].x * r;
        let tc = v[12].rgb * ext_or(10u, uvt, vec4<f32>(0.5)).rgb;
        let tn = rnm(n49, ext_normal(11u, uvt));
        let ts = ext_or(12u, uvt, vec4<f32>(0.5, 0.8, 1.0, 0.0));
        let n_up = to_world(in, p, is_front, normalize(mix(flat, n_obj, v[10].z)));
        let up = (dot(n_up, vec3<f32>(0.0, 1.0, 0.0)) + 1.0) * 0.5;
        var a = clamp(mix(-4.0, v[10].w, up), 0.0, 1.0) * v[10].y;
        if v[11].y > 0.0 {
            let tm = ext_or(13u, uv_raw * v[11].x, vec4<f32>(1.0)).r;
            a = a * mix(1.0, cheap_contrast(tm, 0.5), v[11].y);
        }
        s.color = mix(s.color, tc, a);
        s.n = mix(s.n, tn, a);
        s.rough = mix(s.rough, ts.g, a);
        s.ao = mix(s.ao, ts.b, a);
    }
    return s;
}

// ---------------------------------------------------------------- 6 FOLIAGE

// UE D_GGX(a2, NoH).
fn d_ggx(a2: f32, NoH: f32) -> f32 {
    let d = (NoH * a2 - NoH) * NoH + 1.0;
    return a2 / (3.141592653589793 * d * d);
}

// UE TwoSidedBxDF's transmission for the directional lights (sun / moon), unexposed:
// Falloff * saturate((-N.L + 0.5) / 1.5^2) * D_GGX(0.6^2, saturate(-V.L)) * SubsurfaceColor,
// SubsurfaceColor = Desaturation(base, 1 - SSS Saturation) * SSS Tint *
// max(lerp(SSS Opacity Min, SSS Opacity Max, MROA.B), SSS OpacityClamp). The light through the
// leaf is shadowed like Bevy's own transmitted lobe (the shadow map seen from the back face).
// UE HueShift: the colour rotated about the grey axis by `amount` turns.
fn hue_shift(c: vec3<f32>, amount: f32) -> vec3<f32> {
    let k = vec3<f32>(0.57735027);
    let a = amount * 6.2831853;
    let ca = cos(a);
    return c * ca + cross(k, c) * sin(a) + k * dot(k, c) * (1.0 - ca);
}

// MF_WorldPositionHueShift's per-instance amount (kit graph): (noise × 2 − 1) × `Hue Shift
// Range`, noise = T_FlickerNoice_MSK.R at (s, s), s = Σ sin(ObjectPositionWS / (`Hue Shift
// Sensitivity` / 50000)) in UE cm (ext 1). Until the noise texture is there: a hash of the position.
fn instance_hue(instance_index: u32) -> f32 {
    let o = mesh_functions::get_world_from_local(instance_index)[3].xyz;
    var h: f32;
    if has_tex(1u) {
        let w = sin(ue_pos(o) / max(lp.v[11].y / 50000.0, 1e-9));
        let c = w.x + w.y + w.z;
        h = ext(1u, vec2<f32>(c, c)).r;
    } else {
        let q = fract(floor(o * 2.0) * vec3<f32>(0.1031, 0.1030, 0.0973));
        h = fract((q.x + q.y + q.z + dot(q, q.yzx + 33.33)) * (q.x + q.z));
    }
    return (h * 2.0 - 1.0) * lp.v[11].x;
}

var<private> foliage_hue: f32 = 0.0;

fn foliage_transmission(p: PbrInput, uv: vec2<f32>) -> vec3<f32> {
    let v = lp.v;
    var mb = 1.0;
    if (p.material.flags & pbr_types::STANDARD_MATERIAL_FLAGS_OCCLUSION_TEXTURE_BIT) != 0u {
        mb = occlusion_tex(uv).r;
    }
    let opacity = max(mix(v[13].x, v[13].y, mb), v[13].z);
    var sss = desaturate(p.material.base_color.rgb, v[12].a) * v[12].rgb * opacity;
    if has(F_SSS_TEX) {
        // MM_LeafStatics_MRO: Subsurface texture × Subsurface Color.
        sss = ext_or(0u, uv, vec4<f32>(0.0)).rgb * v[12].rgb;
        if has(F_HUE) {
            sss = max(hue_shift(sss, foliage_hue), vec3<f32>(0.0));
        }
    }
    let view_z = dot(vec4<f32>(view.view_from_world[0].z, view.view_from_world[1].z, view.view_from_world[2].z, view.view_from_world[3].z), p.world_position);
    var t = vec3<f32>(0.0);
    let n = lights.n_directional_lights;
    for (var i: u32 = 0u; i < n; i = i + 1u) {
        // OpenHL: HL pseudo lights (directional flag bit 4) light no surface.
        if (lights.directional_lights[i].flags & 16u) != 0u { continue; }
        let L = lights.directional_lights[i].direction_to_light;
        let wrap_nol = clamp((-dot(p.N, L) + 0.5) / 2.25, 0.0, 1.0);
        let scatter = d_ggx(0.36, clamp(-dot(p.V, L), 0.0, 1.0));
        var shadow = 1.0;
        if (p.flags & MESH_FLAGS_SHADOW_RECEIVER_BIT) != 0u && (lights.directional_lights[i].flags & mesh_view_types::DIRECTIONAL_LIGHT_FLAGS_SHADOWS_ENABLED_BIT) != 0u {
            shadow = shadows::fetch_directional_shadow(i, p.world_position, -p.world_normal, view_z, p.frag_coord.xy);
        }
        // The atmosphere's transmittance as Bevy applies it to the light (0 below the horizon,
        // where the twilight sun's shadow maps are off).
        t += lights.directional_lights[i].color.rgb * lighting::openhl_directional_atmosphere(i, p.world_position.xyz) * (wrap_nol * scatter * shadow);
    }
    return t * sss;
}

// ---------------------------------------------------------------- entry

@fragment
fn fragment(in_raw: VertexOutput, @builtin(front_facing) is_front: bool) -> FragmentOutput {
#ifdef LAYERS_IMPOSTER
    // Crosshatch imposter (far-field, openhl::imposter): the card's plane normal in uniform control flow.
    let imp_face_n = imposter::face_normal(in_raw.world_position.xyz);
#endif
#ifdef VISIBILITY_RANGE_DITHER
    visibility_range_dither(in_raw.position, in_raw.visibility_range_dither);
#endif
    load_params(in_raw);
#ifdef LAYERS_FOLIAGE
    // FOLIAGE pipelines (layers.rs LayersKey) compile only this path: the lean shader for the
    // heaviest overdraw in the game.
    {
        var inf = in_raw;
#ifdef VERTEX_COLORS
        inf.color = vec4<f32>(1.0);
#endif
        var pf = pbr_input_from_standard_material(inf, is_front);
        pf.material.base_color = alpha_discard(pf.material, pf.material.base_color);
        if has(F_MASK_SPEC) {
            // MM_PlantsGrassMRO: the mask's R (the plain mapping's metallic) is Specular.
            pf.material.reflectance = vec3<f32>(sqrt(0.5 * clamp(pf.material.metallic, 0.0, 1.0)));
            pf.material.metallic = 0.0;
        }
#ifdef VERTEX_OUTPUT_INSTANCE_INDEX
        if has(F_HUE) {
            foliage_hue = instance_hue(in_raw.instance_index);
            pf.material.base_color = vec4<f32>(max(hue_shift(pf.material.base_color.rgb, foliage_hue), vec3<f32>(0.0)), pf.material.base_color.a);
        }
#endif
#ifdef BINDLESS
        let uvf = (material_array[material_indices[mslot].material].uv_transform * vec3<f32>(uv0(in_raw), 1.0)).xy;
#else
        let uvf = (pbr_bindings::material.uv_transform * vec3<f32>(uv0(in_raw), 1.0)).xy;
#endif
#ifdef LAYERS_IMPOSTER
        // MM_CombinedCrosshatch_Fixed_Normals: cards dither out edge-on (the prepass makes the same
        // test) and shade by the camera-space normal map, never by their own orientation.
        if !imposter::keep(in_raw.world_position.xyz, imp_face_n, in_raw.position.xy) {
            discard;
        }
#ifdef STANDARD_MATERIAL_NORMAL_MAP
        pf.N = imposter::camera_normal(normal_tex(uvf), is_front);
#else
        pf.N = imposter::camera_facing_normal();
#endif
        pf.clearcoat_N = pf.N;
#endif
        // MM_Foliage_Master's Normal (HL's compiled base pass). UE flips the world normal on back
        // faces (TwoSidedSign), as Bevy's double-sided mapping does; `Use Backface Normal fix`
        // also negates the tangent normal first, so back faces keep the front normal.
        if has(F_FOL_BACKFACE_FIX | F_FOL_UP_NORMALS) {
            let back = (pf.material.flags & pbr_types::STANDARD_MATERIAL_FLAGS_DOUBLE_SIDED_BIT) != 0u && !is_front;
            let sgn = select(1.0, -1.0, back);
            if has(F_FOL_BACKFACE_FIX) {
                pf.N = pf.N * sgn;
            } else {
                // MF_Grass_Upward_Normals: n' = lerp(n, ToTangent(lerp(N, ObjectUp, Far)) × sign,
                // lerp(Near, 1, saturate(d / Range))), then UE's back-face flip; roughness toward
                // saturate(r + offset) by saturate(d / Range) × Far. d = camera distance (cm).
                let u = lp.v[10];
                let nw = pf.N * sgn;
                var up = vec3<f32>(0.0, 1.0, 0.0);
#ifdef VERTEX_OUTPUT_INSTANCE_INDEX
                up = normalize((mesh_functions::get_world_from_local(in_raw.instance_index) * vec4<f32>(0.0, 1.0, 0.0, 0.0)).xyz);
#endif
                let d = distance(in_raw.world_position.xyz, view.world_position.xyz) * 100.0;
                let t = clamp(d / max(u.z, 1e-3), 0.0, 1.0);
                let a = mix(u.x, 1.0, t);
                pf.N = normalize(sgn * (1.0 - a) * nw + a * mix(nw, up, u.y));
                let r = pf.material.perceptual_roughness;
                pf.material.perceptual_roughness = mix(r, clamp(r + u.w, 0.0, 1.0), t * u.y);
            }
            pf.clearcoat_N = pf.N;
        }
        var outf: FragmentOutput;
        outf.color = apply_pbr_lighting(pf);
        outf.color = vec4<f32>(outf.color.rgb + view.exposure * foliage_transmission(pf, uvf), outf.color.a);
        outf.color = main_pass_post_lighting_processing(pf, outf.color);
#ifdef LAYERS_IMPOSTER_DEBUG
        outf.color = vec4<f32>(mix(outf.color.rgb, vec3<f32>(1.0, 0.0, 1.0), 0.6), outf.color.a);
#endif
        return outf;
    }
#else
    var in = in_raw;
    // Vertex colours are HL's masks: never let the StandardMaterial code tint by them.
    // Without HL's colours: UE's white alpha for the moss mask, black for every layer weight.
    var vc = vec4<f32>(0.0, 0.0, 0.0, select(0.0, 1.0, lp.mode == 3u || lp.mode == 12u));
    if lp.mode == 31u {
        // UE's white for meshes without colours: the object layer, full moss mask.
        vc = vec4<f32>(1.0);
    }
#ifdef VERTEX_COLORS
    vc = in_raw.color;
    in.color = vec4<f32>(1.0);
#endif
    let v = lp.v;
    let uv_raw = uv0(in_raw);
    // UV0 derivatives in uniform control flow (explicit-gradient samples in loops / branches).
    let duv_dx = dpdx(uv_raw);
    let duv_dy = dpdy(uv_raw);
    // UVs the StandardMaterial slots are sampled at (uv_transform = the master's main UV scale);
    // BumpOffset moves them in UV0 space before the standard sampling.
#ifdef BINDLESS
    let uvT = material_array[material_indices[mslot].material].uv_transform;
#else
    let uvT = pbr_bindings::material.uv_transform;
#endif
    let main_scale = max(abs(uvT[0].x), 1e-4);
    var h_raw = 1.0;
    var uvs = uv_raw;
    var cliff_r = 1.0;
    if lp.mode == 7u {
        // Base layer at UV0 × Tiling_Base × the instance radius (the slots' uv_transform is 1).
        cliff_r = cliff_radius(in_raw);
        set_uv(&in, uv_raw * v[1].x * cliff_r);
    } else if lp.mode == 16u {
        cliff_r = cliff_radius(in_raw);
    } else if lp.mode == 30u {
        // COBWEB: UV0 × tiling × the instance's mesh UV scalar.
        set_uv(&in, uv_raw * cobweb_uv_scale(in_raw));
    }
    if lp.mode == 28u {
        // PAINTING: MF_BrushStroke's UV offset Distortion × (4 BrushMap.R − 1), added in the
        // cell's UV space (UV0 × FrameScale + FrameOffset) = UV0 + offset / FrameScale.
        let r = mask_tex(uv_raw * v[0].x).r;
        let off = v[0].y * (4.0 * r - 1.0);
        set_uv(&in, uv_raw + vec2<f32>(off) / max(abs(v[2].xy), vec2<f32>(1e-4)));
    }
    if lp.mode == 4u || lp.mode == 5u {
        // LAYERS: layer A's height (MROH A) sampled at UV0 * (UV scale Base Heightmap | UV scale A).
        let hscale = select(v[4].y, v[4].w, lp.mode == 4u);
        h_raw = mask_tex(uv_raw * hscale).a;
        uvs = uv_raw * v[4].x;
    }
    if has(F_BUMP) {
        let n0 = normalize(in_raw.world_normal);
        let v0 = normalize(view.world_position.xyz - in_raw.world_position.xyz);
        let vts = view_ts(in_raw, n0, v0);
        if lp.mode == 10u {
            // Layer A ray-marched in UV0 × UV scale space (the material's uv_transform).
            uvs = uv_raw * v[4].x;
            let puv = pom_uv(uvs, duv_dx * v[4].x, duv_dy * v[4].x, vec3<f32>(vts, dot(v0, n0)), v[4].y, v[4].z, v[4].w);
            set_uv(&in, puv / max(v[4].x, 1e-4));
        } else if lp.mode == 11u {
            // MM_LampInterior: BumpOffset(UV0, height = Parallax Depth, Height Ratio).
            set_uv(&in, bump_offset(uv_raw, vts, v[0].x, v[0].y));
        } else if lp.mode == 20u {
            // MM_LayeredDetailBlend `Use Bump Offset A`: MROH A's A at UV0, Height Ratio A.
            let ha = mask_tex(uv_raw).a;
            let off = vts * ((ha - 0.5) * v[3].z);
            set_uv(&in, uv_raw + off / main_scale);
        } else if lp.mode == 4u {
            let off = vts * ((h_raw - 0.5) * v[1].y);
            uvs = uvs + off;
            set_uv(&in, uv_raw + off / max(v[4].x, 1e-4));
        } else {
            // MM_BasicSRO: SRO.A at UV0, Coordinate = UV0 * UV scale.
            let hb = mask_tex(uv_raw).a;
            let off = vts * ((hb - 0.5) * v[1].y);
            set_uv(&in, uv_raw + off / main_scale);
        }
    }
    var p = pbr_input_from_standard_material(in, is_front);
    let uvt = (uvT * vec3<f32>(uv0(in), 1.0)).xy;

    var s: Surf;
    switch lp.mode {
        case 1u, 2u: { s = basic(in, p, is_front, uv_raw, uvt); }
        case 3u: { s = moss(in, p, is_front, uv_raw, uvt, vc); }
        case 4u: { s = layers2(in, p, uv_raw, uvt, uvs, h_raw, vc); }
        case 5u: { s = layers3(in, p, uv_raw, uvt, uvs, h_raw, vc); }
        case 7u: { s = cliff(in, p, is_front, uv_raw, uvt, cliff_r); }
        case 8u: { s = masked(p, uvt); }
        case 9u: { s = cloth(in, p, is_front, uv_raw); }
        case 10u: { s = pom(p, uvt, uv_raw * v[4].x, vc); }
        case 11u: { s = lamp(p, uv_raw); }
        case 12u: { s = simple_moss(in, p, is_front, uv_raw, uvt, vc); }
        case 13u: { s = glass_opaque(in, p, is_front, uv_raw); }
        case 14u: { s = rugs(in, p, is_front, uv_raw, uvt); }
        case 15u: { s = glass_tex(in, p, is_front, uv_raw); }
        case 16u: { s = riverbank(p, uv_raw, cliff_r); }
        case 17u: { s = wa_blend(in, p, is_front, uv_raw, vc); double_distort(&s, in, uv_raw, vc); }
        case 18u: { s = transfig(p, uvt); }
        case 19u: { s = candle(in, p, is_front, uvt); }
        case 20u: { s = layered(in, p, uv_raw, uvt, vc); }
        case 21u: { s = icicle(in, p, is_front, uv_raw); }
        case 22u: { s = wa_sro(p, is_front); }
        case 23u: { s = cloth_masked(in, p, is_front, uv_raw); }
        case 24u: { s = flatten(p, uv_raw); }
        case 25u: { s = prop(in, p, is_front, uv_raw, uvt); }
        case 26u: { s = simple(p, uvt); }
        case 27u: { s = world_grid(in, p, uv_raw); }
        case 28u: { s = painting(in, p, is_front, uv_raw); }
        case 29u: { s = glass_fakespec(in, p, is_front, uv_raw); }
        case 30u: { s = cobweb(in, p, uv_raw, uv_raw * cobweb_uv_scale(in_raw)); }
        case 31u: { s = odb_moss(in, p, is_front, uv_raw, uvt, vc); }
        default: { s = surf_new(); s.color = p.material.base_color.rgb; }
    }
    if has(F_TERRAIN_BLEND) {
        terrain_blend(&s, in.world_position.xyz, normalize(in.world_normal));
    }

    // Write the surface into the PbrInput (UE's GBuffer saturation).
    p.material.base_color = vec4<f32>(clamp(s.color, vec3<f32>(0.0), vec3<f32>(1.0)), select(p.material.base_color.a, s.alpha, s.alpha >= 0.0));
    p.material.perceptual_roughness = clamp(s.rough, 0.0, 1.0);
    p.material.metallic = clamp(s.metal, 0.0, 1.0);
    p.material.reflectance = vec3<f32>(sqrt(0.5 * clamp(s.spec, 0.0, 1.0)));
    var n = to_world(in, p, is_front, normalize(s.n));
    if s.nw.w > 0.0 {
        n = normalize(mix(n, s.nw.xyz, clamp(s.nw.w, 0.0, 1.0)));
    }
    p.N = n;
    p.clearcoat_N = n;
    // atmos: wetness (HL's rain decal multipliers on the resolved surface; render/rainocc/wetness.rs)
    {
        let wet = openhl_wetness(in.world_position.xyz, n);
        p.material.base_color = vec4<f32>(p.material.base_color.rgb * wet.x, p.material.base_color.a);
        p.material.perceptual_roughness = p.material.perceptual_roughness * wet.y;
    }
    p.diffuse_occlusion = min(p.diffuse_occlusion, vec3<f32>(clamp(s.ao, 0.0, 1.0)));
    p.material.emissive = vec4<f32>(p.material.emissive.rgb * s.emis + s.e * lp.gain, p.material.emissive.a);
#ifdef VERTEX_OUTPUT_INSTANCE_INDEX
    // RC34 per-instance lamp / candle glow (objects/light.rs `drive_emissive`): HL's
    // BP_LightFixture_Master / BP_Candles switch the fixture's own MID (Emissive Multiplier 0,
    // MI_Candles_Noglow) with its day/night state. MeshTag low 16 bits = the "off" amount
    // (0 = lit, the default for every untagged entity; 65535 = off).
    if lp.mode == 11u || lp.mode == 19u {
        let off = f32(mesh_functions::get_tag(in_raw.instance_index) & 0xFFFFu) / 65535.0;
        p.material.emissive = vec4<f32>(p.material.emissive.rgb * (1.0 - off), p.material.emissive.a);
    }
#endif
#ifdef SCREEN_SPACE_AMBIENT_OCCLUSION
    {
        // Bevy's SSAO specular occlusion, with the shaded roughness and normal.
        let ssao = textureLoad(screen_space_ambient_occlusion_texture, vec2<i32>(in.position.xy), 0i).r;
        let NdotV = max(dot(p.N, p.V), 0.0001);
        let r = lighting::perceptualRoughnessToRoughness(p.material.perceptual_roughness);
        p.specular_occlusion = clamp(pow(NdotV + ssao, exp2(-16.0 * r - 1.0)) - 1.0 + ssao, 0.0, 1.0);
    }
#endif
    if has(F_FRESNEL) {
        // MM_BasicMRO: lerp(emissive, Emissive Fresnel Color, saturate(Fresnel(power) * strength)).
        let f = 0.04 + 0.96 * pow(1.0 - max(dot(p.N, p.V), 0.0), max(v[2].w, 0.0));
        let e = mix(p.material.emissive.rgb, v[3].rgb * lp.gain, clamp(f * v[3].w, 0.0, 1.0));
        p.material.emissive = vec4<f32>(e, p.material.emissive.a);
    }
    p.material.base_color = alpha_discard(p.material, p.material.base_color);
    var out: FragmentOutput;
    out.color = apply_pbr_lighting(p);
    if (lp.mode == 7u || lp.mode == 16u || lp.mode == 3u || lp.mode == 12u) {
        let sun = hs_sun_fade(in.world_position.xyz);
        if (sun.w > 0.0 && dot(p.N, sun.xyz) > 0.0) {
            let vis = hs_visibility(in.world_position.xyz, sun.xyz);
            var loss = vec3<f32>(0.0);
            if (HS_SUN_MATCH) {
                loss = hs_sun_loss_pbr(p, vis, sun);
            } else {
                loss = hs_sun_loss(p.material.base_color.rgb, p.N, vis, sun);
            }
            out.color = vec4<f32>(max(out.color.rgb - loss, vec3<f32>(0.0)), out.color.a);
        }
    }
    out.color = main_pass_post_lighting_processing(p, out.color);
#ifdef LAYERS_BLEND_DEBUG
    out.color = vec4<f32>(openhl_blend_dbg / max(view.exposure, 1e-6), 1.0);
#endif
    return out;
#endif
}
