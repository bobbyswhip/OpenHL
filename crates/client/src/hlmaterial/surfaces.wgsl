// OpenHL special surfaces (crates/client/src/hlmaterial/surfaces.rs).
//
// Extends the StandardMaterial hlmaterial built (its texture slots stream as usual) with
// HL's own math for material families StandardMaterial can't express. Slot use per mode:
//
// 1 DECAL     base = colour (+ alpha), emissive = second mask (Opacity / OpacityMap /
//             packed grunge), normal + metallic-roughness as usual. HL M_P_Decal_*:
//             colour = desaturate(tex, D_Desaturation) * D_Brightness * D_Tint,
//             opacity = CheapContrast(0.75 * mask * Opacity Global, Opacity Contrast)
//             [* CheapContrast(RadialGradient)] [* SphereMask^softness] [lerp grunge];
//             DBM_Stain decals multiply the surface (AlphaMode::Multiply, unlit).
//   v0 rgb colour multiplier, a desaturation      v1 x mask scale, y contrast, z mask channel, w final scale
//   v2 xy radial centre, z radius, w radial contrast   v3 x grunge tiling, y grunge lerp, z grunge channel, w sphere exponent
//   v4 x roughness / bias, y metallic (<0 keep), z 1 = roughness = tex.r + x, w sphere hardness
//   v5 rgb constant colour                         v6 x grey exponent, y grey channel
//             F_PROJECTED: a deferred decal (DecalComponent) drawn as its projector box: the
//             visible surface is rebuilt from the depth prepass and mapped into the box (UE
//             DeferredDecal: UV = local (gl y, -gl z) * 0.5 + 0.5, outside the box discarded).
// 2 GLASS     MM_Glass_Textured_OpaqueCubeMap (kit graph, checked against HL's compiled base pass):
//             R3 = Color Glass, or with FakeExtSwitch lerp(fake exterior * FakeExtColorTint, Color
//             Glass, Opacity * A) where the fake exterior is RealExtCube (MF_CubeParallax, UseHDR)
//             or FakeExtDiffuse (BumpOffset(UV1), mip Fake Ext Blur); emissive (UE nits) =
//             Int Ext Switch >= 0: R3^2 * ColorTint_Locked * EmissiveIntensity_Locked (LockSwitch >= 0)
//             else (UseFakeInt ? FakeIntStrength * NightMask(UV1) : 1) * NightTimeColor * R3 *
//             (LockSwitch >= 0 ? Day Value : MF_DayNightWindowModulate), * (1 - MRO.R) (UseMaskSwitch).
//             emissive slot = RealExtCube (6-face strip) or FakeExtDiffuse, occlusion slot = NightMask.
//   v0 rgb ColorTint_Locked * EmissiveIntensity_Locked   v1 Int Ext, LockSwitch, FakeExtSwitch, UseMaskSwitch
//   v2 UseHDR, UseFakeInt, Opacity, FakeIntStrength       v3 rgb NightTimeColor, a Day Value
//   v4 rgb FakeExtColorTint, a RealExtBrightness           v5 Parallax Depth, Height Ratio, Fake Ext Blur, group lights off
//   v6 xyz Center Offset (V3) (UE cm), w Night Intensity ON   v7 xyz Max Parallax Size (UE cm), w Night Intensity OFF
// 3 WINDOW    MM_Window_Opaque: base = lerp(interior(BumpOffset(UV1)) * tint, glass.rgb, glass.a);
//             night emissive = interior emissive * Interior Color * brightness * (1 - glass.a).
//             emissive slot = InteriorDiffuse, occlusion slot = InteriorEmissive.
//   v0 rgb interior tint   v1 rgb Interior Color   v2 x parallax depth, y height ratio, z brightness
// 4 FAKE_EXT  MM_Glass_Emiss_Int_Cube: emissive = lerp(fake exterior (BumpOffset(UV1), blurred)
//             * tint * scattered-light transmission * scene light, surface * ..., Opacity * surface.a).
//   v0 rgb day tint   v1 rgb night tint   v2 x parallax depth, y height ratio, z opacity, w blur mip
//   v3 x/y day/night fake-ext transmission, z/w day/night surface transmission
// 5 WATER     UE Single Layer Water mesh: absorption / scattering per metre (HL's graphs),
//             world-space detail normals (emissive slot) scrolled along the river flow, foam
//             noise (occlusion slot) on rapids, depth-prepass water column.
//   v0 rgb absorption /m, a normal tile (m)   v1 rgb scattering /m, a normal intensity
//   v2 x flow speed (m/s), y foam amount, z reflectance, w column depth without prepass (m)
//   v3 rgb foam tint, a foam tile (m)
// 6 WATERFALL MM_waterfall*: two panned foam layers (emissive slot) over the deep water colour.
//   v0 rgb deep colour, a base opacity   v1 rgb foam colour, a foam strength
//   v2 xy tiling, zw speed (uv/s)        v3 x layer-2 tiling scale, y layer-2 speed scale, z depth fade (m)
// 7 SKYDOME   The Great Hall's enchanted ceiling (kit graphs, hlmaterial `sky_dome`), unlit, alpha
//             blended; the colour is display-referred (gain 1). The masked skies' DitherTemporalAA
//             is drawn as its TAA-resolved coverage (`dither_resolve`). Vertex colours via `hl_vc`.
//   F_SKY_DAY    base = Emissive Map.
//     v0 rgb SunGlow * SunGlow Brightness, a Emissive Brightness   v1 rgb Emissive Fresnel Color, a strength
//     v2 x Fresnel power, y desaturation fraction, z Vertex_Mult, w Opacity
//   F_SKY_STARS  base = CloudTexture, emissive = Sky Mask, occlusion = Moon Glow.
//     v0 rgb CloudColor, a Stars_Mult   v1 rgb MoonGlow Low * brightness, a FarStar_BumpOffset
//     v2 rgb MoonGlow High * brightness, a NearStar_BumpOffset   v3 xy MoonGlow offset, z mask threshold scale
//   F_SKY_CLOUDS base = Cloud Texture, emissive = Cloud Edge, occlusion = Cloude Edge Mask,
//             metallic-roughness = DistortionTexture, normal = Cloud Far Texture (F_SKY_FAR).
//     v0 near tile xy, Cloud Speed, near opacity   v1 far tile xy, far speed, far opacity
//     v2 / v3 near / far distortion tile xy, pan xy   v4 x/y near/far distortion strength, z far bump, w Edge Softness
//     v5 rgb Shadow Low, a edge-mask offset U   v6 rgb Shadow High, a offset V   (both * Emissive Opacity)
//     v7 rgb Rim Low, a VertexMesh_Mask * Opacity Intensity   v8 rgb Rim High, a edge mask intensity
//             (rims * Cloud Edge Emissive Intensity * Emissive Opacity)

#import bevy_pbr::{
    pbr_fragment::pbr_input_from_standard_material,
    forward_io::{VertexOutput, FragmentOutput},
    pbr_functions::{apply_pbr_lighting, main_pass_post_lighting_processing},
    pbr_bindings,
    pbr_types::{PbrInput, STANDARD_MATERIAL_FLAGS_FOG_ENABLED_BIT},
    mesh_view_bindings as vb,
    view_transformations::{frag_coord_to_ndc, position_ndc_to_world},
    mesh_functions,
}
#ifdef DEPTH_PREPASS
#import bevy_pbr::prepass_utils::prepass_depth
#endif
#ifdef BINDLESS
#import bevy_render::bindless::{bindless_samplers_filtering, bindless_textures_2d}
#import bevy_pbr::pbr_bindings::{material_indices, material_array}
#import bevy_pbr::mesh_bindings::mesh
#endif

struct SurfaceParams {
    mode: u32,
    flags: u32,
    night: f32,
    gain: f32,
    v: array<vec4<f32>, 10>,
}

// Bindless (docs/design/render-performance.md): every surface material shares the
// StandardMaterial slabs, so they multi-draw together instead of one batch set each.
// `load_params` fills `sp` (and the draw's slot) at the start of the fragment shader; the
// StandardMaterial texture slots are read through the accessors below.
#ifdef BINDLESS
struct SurfaceIndices {
    params: u32,
}
@group(#{MATERIAL_BIND_GROUP}) @binding(100) var<storage> surface_indices: array<SurfaceIndices>;
@group(#{MATERIAL_BIND_GROUP}) @binding(101) var<storage> surface_array: array<SurfaceParams>;
#else
@group(#{MATERIAL_BIND_GROUP}) @binding(50) var<uniform> surface_uniform: SurfaceParams;
#endif

var<private> sp: SurfaceParams;
var<private> mslot: u32;

fn load_params(in: VertexOutput) {
#ifdef BINDLESS
    mslot = mesh[in.instance_index].material_and_lightmap_bind_group_slot & 0xffffu;
    sp = surface_array[surface_indices[mslot].params];
#else
    sp = surface_uniform;
#endif
}

fn uv_transform() -> mat3x3<f32> {
#ifdef BINDLESS
    return material_array[material_indices[mslot].material].uv_transform;
#else
    return pbr_bindings::material.uv_transform;
#endif
}

// Emissive / occlusion slot samples (the slots this module repurposes).
#ifdef BINDLESS
fn emissive_sample(uv: vec2<f32>) -> vec4<f32> {
    return textureSample(bindless_textures_2d[material_indices[mslot].emissive_texture], bindless_samplers_filtering[material_indices[mslot].emissive_sampler], uv);
}
fn emissive_sample_level(uv: vec2<f32>, lod: f32) -> vec4<f32> {
    return textureSampleLevel(bindless_textures_2d[material_indices[mslot].emissive_texture], bindless_samplers_filtering[material_indices[mslot].emissive_sampler], uv, lod);
}
fn emissive_sample_bias(uv: vec2<f32>, bias: f32) -> vec4<f32> {
    return textureSampleBias(bindless_textures_2d[material_indices[mslot].emissive_texture], bindless_samplers_filtering[material_indices[mslot].emissive_sampler], uv, bias);
}
fn emissive_sample_grad(uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>) -> vec4<f32> {
    return textureSampleGrad(bindless_textures_2d[material_indices[mslot].emissive_texture], bindless_samplers_filtering[material_indices[mslot].emissive_sampler], uv, dx, dy);
}
fn occlusion_sample(uv: vec2<f32>) -> vec4<f32> {
    return textureSample(bindless_textures_2d[material_indices[mslot].occlusion_texture], bindless_samplers_filtering[material_indices[mslot].occlusion_sampler], uv);
}
fn occlusion_sample_grad(uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>) -> vec4<f32> {
    return textureSampleGrad(bindless_textures_2d[material_indices[mslot].occlusion_texture], bindless_samplers_filtering[material_indices[mslot].occlusion_sampler], uv, dx, dy);
}
fn occlusion_sample_level(uv: vec2<f32>, lod: f32) -> vec4<f32> {
    return textureSampleLevel(bindless_textures_2d[material_indices[mslot].occlusion_texture], bindless_samplers_filtering[material_indices[mslot].occlusion_sampler], uv, lod);
}
fn textureDimensions_emissive() -> vec2<u32> {
    return textureDimensions(bindless_textures_2d[material_indices[mslot].emissive_texture]);
}
fn base_sample(uv: vec2<f32>) -> vec4<f32> {
    return textureSample(bindless_textures_2d[material_indices[mslot].base_color_texture], bindless_samplers_filtering[material_indices[mslot].base_color_sampler], uv);
}
fn mr_sample(uv: vec2<f32>) -> vec4<f32> {
    return textureSample(bindless_textures_2d[material_indices[mslot].metallic_roughness_texture], bindless_samplers_filtering[material_indices[mslot].metallic_roughness_sampler], uv);
}
fn normal_slot_sample_bias(uv: vec2<f32>, bias: f32) -> vec4<f32> {
    return textureSampleBias(bindless_textures_2d[material_indices[mslot].normal_map_texture], bindless_samplers_filtering[material_indices[mslot].normal_map_sampler], uv, bias);
}
#else
fn emissive_sample(uv: vec2<f32>) -> vec4<f32> {
    return textureSample(pbr_bindings::emissive_texture, pbr_bindings::emissive_sampler, uv);
}
fn emissive_sample_level(uv: vec2<f32>, lod: f32) -> vec4<f32> {
    return textureSampleLevel(pbr_bindings::emissive_texture, pbr_bindings::emissive_sampler, uv, lod);
}
fn emissive_sample_bias(uv: vec2<f32>, bias: f32) -> vec4<f32> {
    return textureSampleBias(pbr_bindings::emissive_texture, pbr_bindings::emissive_sampler, uv, bias);
}
fn emissive_sample_grad(uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>) -> vec4<f32> {
    return textureSampleGrad(pbr_bindings::emissive_texture, pbr_bindings::emissive_sampler, uv, dx, dy);
}
fn occlusion_sample(uv: vec2<f32>) -> vec4<f32> {
    return textureSample(pbr_bindings::occlusion_texture, pbr_bindings::occlusion_sampler, uv);
}
fn occlusion_sample_grad(uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>) -> vec4<f32> {
    return textureSampleGrad(pbr_bindings::occlusion_texture, pbr_bindings::occlusion_sampler, uv, dx, dy);
}
fn occlusion_sample_level(uv: vec2<f32>, lod: f32) -> vec4<f32> {
    return textureSampleLevel(pbr_bindings::occlusion_texture, pbr_bindings::occlusion_sampler, uv, lod);
}
fn textureDimensions_emissive() -> vec2<u32> {
    return textureDimensions(pbr_bindings::emissive_texture);
}
fn base_sample(uv: vec2<f32>) -> vec4<f32> {
    return textureSample(pbr_bindings::base_color_texture, pbr_bindings::base_color_sampler, uv);
}
fn mr_sample(uv: vec2<f32>) -> vec4<f32> {
    return textureSample(pbr_bindings::metallic_roughness_texture, pbr_bindings::metallic_roughness_sampler, uv);
}
fn normal_slot_sample_bias(uv: vec2<f32>, bias: f32) -> vec4<f32> {
    return textureSampleBias(pbr_bindings::normal_map_texture, pbr_bindings::normal_map_sampler, uv, bias);
}
#endif

const F_STAIN: u32 = 1u;
const F_RADIAL: u32 = 2u;
const F_SPHERE: u32 = 4u;
const F_GRUNGE: u32 = 8u;
const F_GRUNGE_INVERT: u32 = 16u;
const F_OPACITY_TEX: u32 = 32u;
const F_GREY_BASE: u32 = 64u;
const F_CONST_COLOR: u32 = 128u;
const F_TEX_A: u32 = 256u;
const F_TEX_B: u32 = 512u;
const F_RIVER: u32 = 1024u;
const F_DEBUG_N: u32 = 2048u;
const F_DEBUG_PATH: u32 = 4096u;
const F_DEBUG_L: u32 = 8192u;
const F_DEBUG_NOFOAM: u32 = 16384u;
const F_PROJECTED: u32 = 32768u;
const F_WET: u32 = 65536u;
// Water (MM_RiverDefault static switches, surfaces.rs): Blend River To Lake, Use texture for time
// offset, Brightenfoam, Foam scattering and absorption controls.
const F_LAKE: u32 = 131072u;
const F_FOAM_OFFSET: u32 = 262144u;
const F_BRIGHTEN_FOAM: u32 = 524288u;
const F_FOAM_CTRL: u32 = 1048576u;
const F_WATER_PROBES: u32 = 2097152u;
const F_SHEEN: u32 = 67108864u;
const F_SHEEN_PASS: u32 = 134217728u;
const F_SKY_DAY: u32 = 268435456u;
const F_SKY_STARS: u32 = 536870912u;
const F_SKY_CLOUDS: u32 = 1073741824u;
const F_SKY_FAR: u32 = 2147483648u;

fn has(f: u32) -> bool {
    return (sp.flags & f) != 0u;
}

fn channel(c: vec4<f32>, i: f32) -> f32 {
    let k = u32(i + 0.5);
    if k == 0u { return c.a; }
    if k == 1u { return c.r; }
    if k == 2u { return c.g; }
    return c.b;
}

// UE CheapContrast.
fn cheap_contrast(x: f32, c: f32) -> f32 {
    return clamp(mix(-c, 1.0 + c, x), 0.0, 1.0);
}

// UE Desaturation (fraction may be negative: oversaturate).
fn desaturate(c: vec3<f32>, f: f32) -> vec3<f32> {
    return mix(c, vec3<f32>(dot(c, vec3<f32>(0.3, 0.59, 0.11))), f);
}

fn uv0(in: VertexOutput) -> vec2<f32> {
#ifdef VERTEX_UVS_A
    return in.uv;
#else
    return vec2<f32>(0.0);
#endif
}

fn uv1(in: VertexOutput) -> vec2<f32> {
#ifdef VERTEX_UVS_B
    return in.uv_b;
#else
    return uv0(in);
#endif
}

// The material's own uv_transform (atlas cell / UV scale) applied to UV0.
fn uv0_t(in: VertexOutput) -> vec2<f32> {
    return (uv_transform() * vec3<f32>(uv0(in), 1.0)).xy;
}

// Outgoing radiance of a white Lambert surface here (sun, sky, GI; exposure applied): HL's
// "scene light" for its physically lit emissives and our water body colour.
// rc88: the lighting input (lit in `resolve`).
fn white_lambert(p: PbrInput) -> PbrInput {
    var q = p;
    q.material.base_color = vec4<f32>(1.0);
    q.material.metallic = 0.0;
    q.material.reflectance = vec3<f32>(0.0);
    q.material.emissive = vec4<f32>(0.0);
    q.diffuse_occlusion = vec3<f32>(1.0);
    return q;
}

// Tangent-space view vector (x along the mesh tangent, y along the bitangent).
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

// Water column behind this pixel (m along the view ray) from the depth prepass, else `fallback`.
fn behind(in: VertexOutput, wp: vec3<f32>, fallback: f32) -> f32 {
#ifdef DEPTH_PREPASS
    let z = prepass_depth(in.position, 0u);
    if (z > 0.0) {
        let s = position_ndc_to_world(frag_coord_to_ndc(vec4<f32>(in.position.xy, z, 1.0)));
        return distance(s, wp);
    }
#endif
    return fallback;
}

fn finish(p: PbrInput, c: vec4<f32>) -> FragmentOutput {
    var out: FragmentOutput;
    out.color = main_pass_post_lighting_processing(p, c);
    return out;
}

// rc88 (owner: "loaded me into the game early ... dark everywhere ... my character is invisible"):
// the driver inlines Bevy's whole lighting (clusters, shadows, probes, atmosphere) at every call
// site, and this module had ~15 of them across its families, so every pipeline variant took 15-22 s
// to create on a cold driver cache. Each family now only says how its pixel is lit: up to two
// lighting inputs and how to combine them; `resolve` lights them at its one call site.
//   colour = lit(a).rgb * ka + lit(b).rgb * kb + c, alpha = lit(a).a (keep_alpha) or `alpha`.
// `surfaces_legacy.wgsl` is the rc87 module (`OPENHL_SURFACE_ONE_LIGHT=0`).
struct Shade {
    a: PbrInput,
    b: PbrInput,
    n: u32,
    ka: vec3<f32>,
    kb: vec3<f32>,
    c: vec3<f32>,
    alpha: f32,
    keep_alpha: bool,
    fog: bool,
}

// No lighting: `c` as it is.
fn shade_direct(p: PbrInput, c: vec4<f32>) -> Shade {
    var s: Shade;
    s.a = p;
    s.b = p;
    s.n = 0u;
    s.ka = vec3<f32>(0.0);
    s.kb = vec3<f32>(0.0);
    s.c = c.rgb;
    s.alpha = c.a;
    s.keep_alpha = false;
    s.fog = true;
    return s;
}

// Bevy's lighting of `p`, its alpha kept.
fn shade_lit(p: PbrInput) -> Shade {
    var s = shade_direct(p, vec4<f32>(0.0));
    s.n = 1u;
    s.ka = vec3<f32>(1.0);
    s.keep_alpha = true;
    return s;
}

// Bevy's lighting of `p` with the alpha `alpha`.
fn shade_lit_alpha(p: PbrInput, alpha: f32) -> Shade {
    var s = shade_lit(p);
    s.keep_alpha = false;
    s.alpha = alpha;
    return s;
}

// The one lighting call site (see `Shade`); `base` finishes the pixel (fog, premultiply).
fn resolve(base: PbrInput, s: Shade) -> FragmentOutput {
    var la = vec4<f32>(0.0);
    var lb = vec4<f32>(0.0);
    for (var i = 0u; i < s.n; i = i + 1u) {
        var q = s.a;
        if i == 1u {
            q = s.b;
        }
        let l = apply_pbr_lighting(q);
        if i == 0u {
            la = l;
        } else {
            lb = l;
        }
    }
    var fp = base;
    if !s.fog {
        fp.material.flags = fp.material.flags & ~STANDARD_MATERIAL_FLAGS_FOG_ENABLED_BIT;
    }
    return finish(fp, vec4<f32>(la.rgb * s.ka + lb.rgb * s.kb + s.c, select(s.alpha, la.a, s.keep_alpha)));
}

// UE RadialGradientExponential (CenterPosition 0.5, Radius 0.5, Invert Density off) over
// ExponentialDensity with its default Use Exp2: 1 - exp(-(x * Density)^2), x = 1 - |uv - c| / r
// (ExponentialDensity is 1 for x <= 0, so the gradient is 0 outside the radius).
fn radial_exp(uv: vec2<f32>, density: f32) -> f32 {
    let x = 1.0 - distance(uv, vec2<f32>(0.5)) / 0.5;
    if x <= 0.0 {
        return 0.0;
    }
    let e = x * density;
    return 1.0 - exp(-e * e);
}

// A stain decal's wet layer (F_SHEEN_PASS, AlphaMode::Add): the specular of a black dielectric at
// the decal's roughness / specular / normal, added over the multiplied surface. UE's stain decal
// replaces the GBuffer roughness, so this is the wet surface's own specular; the dry surface's is
// kept underneath. No distance fog on an additive term.
fn wet_sheen(p_in: PbrInput, rough: f32, specular: f32, op: f32) -> Shade {
    var p = p_in;
    p.material.base_color = vec4<f32>(0.0, 0.0, 0.0, 1.0);
    p.material.metallic = 0.0;
    p.material.perceptual_roughness = clamp(rough, 0.089, 1.0);
    // UE F0 = 0.08 * Specular; Bevy F0 = 0.16 * reflectance^2.
    p.material.reflectance = vec3<f32>(sqrt(0.5 * clamp(specular, 0.0, 1.0)));
    p.material.emissive = vec4<f32>(0.0);
    var s = shade_lit_alpha(p, op);
    s.fog = false;
    return s;
}

// MM_P_Decal_Wetness_drips (DBM_Stain, kit graph): BaseColor multiplies the surface, Roughness =
// lerp(Min, Max, mask) wets it. Forward: the twin multiplies by BaseColor per channel
// (AlphaMode::Multiply: dst * mix(1, BaseColor, op)), the F_SHEEN_PASS child adds the wet specular
// (a black dielectric, UE Specular 0.5).
//   v0 rgb BaseColor   v1 x Opacity Global, y Opacity Contrast   v2 x Radial Density, y mask on,
//   z roughness min, w roughness max   v3 x invert roughness
fn wet_decal(p_in: PbrInput, tex: vec4<f32>, raw: vec2<f32>) -> Shade {
    let v = sp.v;
    let r = tex.r;
    var op = radial_exp(raw, v[2].x);
    if v[2].y > 0.5 {
        op *= cheap_contrast(r * v[1].x, v[1].y);
    }
    op = clamp(op, 0.0, 1.0);
    if has(F_SHEEN_PASS) {
        let m = select(r, 1.0 - r, v[3].x > 0.5);
        return wet_sheen(p_in, mix(v[2].z, v[2].w, m), 0.5, op);
    }
    return shade_direct(p_in, vec4<f32>(max(v[0].rgb, vec3<f32>(0.0)), op));
}

// ---------------------------------------------------------------- 1 DECAL
fn decal(in: VertexOutput, p_in: PbrInput) -> Shade {
    var p = p_in;
    let v = sp.v;
    let tex = p.material.base_color; // base factor is white: the texture at the atlas cell
    let raw = uv0(in);
    if has(F_WET) {
        return wet_decal(p, tex, raw);
    }
    // Second mask: sampled in uniform control flow (implicit derivatives).
    var mask2 = vec4<f32>(1.0);
    if has(F_OPACITY_TEX) || has(F_GRUNGE) {
        let uvm = select(uv0_t(in), raw * v[3].x, has(F_GRUNGE));
        mask2 = emissive_sample(uvm);
    }

    // opacity
    var src = channel(tex, v[1].z);
    if has(F_OPACITY_TEX) {
        src = channel(mask2, v[1].z);
    }
    var op = cheap_contrast(src * v[1].x, v[1].y);
    if has(F_RADIAL) {
        let g = clamp(1.0 - distance(raw, v[2].xy) / max(v[2].z, 1e-3), 0.0, 1.0);
        op *= cheap_contrast(g, v[2].w);
    }
    if has(F_SPHERE) {
        // UE SphereMask(A, B, Radius, Hardness).
        let d = distance(raw, v[2].xy) / max(v[2].z, 1e-3);
        let m = clamp((1.0 - d) / max(1.0 - v[4].w, 1e-3), 0.0, 1.0);
        op *= pow(m, max(v[3].w, 0.01));
    }
    if has(F_GRUNGE) {
        var g = channel(mask2, v[3].z);
        if has(F_GRUNGE_INVERT) {
            g = 1.0 - g;
        }
        op = mix(op, g, v[3].y);
    }
    op = clamp(op * v[1].w, 0.0, 1.0);

    // colour
    var col: vec3<f32>;
    if has(F_CONST_COLOR) {
        col = v[5].rgb;
    } else if has(F_GREY_BASE) {
        col = vec3<f32>(pow(max(channel(tex, v[6].y), 0.0), max(v[6].x, 0.01))) * v[0].rgb;
    } else {
        col = max(desaturate(tex.rgb, v[0].a), vec3<f32>(0.0)) * v[0].rgb;
    }

    if has(F_STAIN) {
        if has(F_SHEEN_PASS) {
            // MM_Sanc_Decal_Atlas: Roughness = tex.R * 0.75 * Roughness Flattening + Roughness Bias,
            // Specular = Specular Bias + 0.5, Normal = the Normal map (in `p`).
            return wet_sheen(p, tex.r * v[4].x + v[4].y, v[4].z, op);
        }
        // AlphaMode::Multiply: result = dst * mix(1, col, op) (premultiplied in post-processing).
        return shade_direct(p, vec4<f32>(col, op));
    }
    if v[4].z > 0.5 {
        p.material.perceptual_roughness = clamp(tex.r + v[4].x, 0.089, 1.0);
    }
    if v[4].y >= 0.0 {
        p.material.metallic = v[4].y;
    }
    p.material.base_color = vec4<f32>(col, op);
    return shade_lit_alpha(p, op);
}

// ---------------------------------------------------------------- 2 GLASS

// UE world (cm, Z up) from ours (m, Y up): the exporter's (x, z, y) * 0.01.
fn ue_vec(p: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(p.x, p.z, p.y) * 100.0;
}

// A UE/D3D cube-map direction → the 6-face strip (hlassets `cube_strip`): face +X −X +Y −Y +Z −Z.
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
    // Keep half a texel off the face edges (the strip's neighbours are other faces).
    let uv = clamp((st / max(ma, 1e-6) + 1.0) * 0.5, vec2<f32>(0.002), vec2<f32>(0.998));
    return vec2<f32>((f + uv.x) / 6.0, uv.y);
}

fn glass(in: VertexOutput, p_in: PbrInput) -> Shade {
    var p = p_in;
    let v = sp.v;
    let c = p.material.base_color;
    var r3 = c.rgb;
    if v[1].z >= 0.0 {
        // FakeExtSwitch: a fake exterior behind the glass.
        var fake = vec3<f32>(0.0);
        if v[2].x >= 0.0 {
            // UseHDR: RealExtCube × RealExtBrightness, MF_CubeParallax (ParallaxExterior off): the
            // view ray's exit from the box (actor − Center Offset) ± Max Parallax Size.
            if has(F_TEX_A) {
                let wp = ue_vec(in.world_position.xyz);
                var obj = vec3<f32>(0.0);
#ifdef VERTEX_OUTPUT_INSTANCE_INDEX
                obj = ue_vec(mesh_functions::get_world_from_local(in.instance_index)[3].xyz);
#endif
                let ray = -normalize(ue_vec(p.V));
                let centre = obj - v[6].xyz;
                let t1 = (centre + v[7].xyz - wp) / ray;
                let t0 = (centre - v[7].xyz - wp) / ray;
                let tf = max(t0, t1);
                let t = min(min(tf.x, tf.y), tf.z);
                let d = wp + ray * t - centre;
                let suv = cube_strip_uv(d);
                // Mip from the screen-space rate of the direction (the strip jumps at face edges).
                let g = max(length(dpdx(d)), length(dpdy(d))) / max(length(d), 1e-3);
                let n = f32(textureDimensions_emissive().y);
                fake = emissive_sample_level(suv, max(log2(g * n), 0.0)).rgb * v[4].w;
            }
        } else if has(F_TEX_A) {
            // FakeExtDiffuse: BumpOffset(UV1, Parallax Depth × its alpha at UV0, Height Ratio).
            let vts = view_ts(in, p.N, p.V);
            let h = emissive_sample(uv0(in)).a * v[5].x;
            fake = emissive_sample_level(bump_offset(uv1(in), vts, h, v[5].y), v[5].z).rgb;
        }
        r3 = mix(fake * v[4].rgb, c.rgb, clamp(v[2].z * c.a, 0.0, 1.0));
    }
    var e = vec3<f32>(0.0);
    if v[1].x >= 0.0 {
        // Locked. (LockSwitch < 0 selects the NonPhysical / physical window branches, which no
        // cooked MI uses; they would need HL's native MP_EnvironmentalGlobals light colours.)
        e = r3 * r3 * v[0].rgb;
    } else {
        var m = v[3].rgb;
        if v[2].y >= 0.0 {
            // UseFakeInt: FakeIntStrength × NightMask (UV1, mip 0) × NightTimeColor.
            let nm = select(vec3<f32>(1.0), occlusion_sample_level(uv1(in), 0.0).rgb, has(F_TEX_B));
            m = v[2].w * nm * v[3].rgb;
            p.diffuse_occlusion = vec3<f32>(1.0);
        }
        m = m * r3;
        if v[1].y >= 0.0 {
            e = v[3].w * m;
        } else {
            // MF_DayNightWindowModulate: lerp(Day Value, Night Intensity ON / OFF by the light
            // group's bit in WindowGroupLightsOffMask, MP Night).
            e = m * mix(v[3].w, mix(v[6].w, v[7].w, v[5].w), sp.night);
        }
    }
    if v[1].w >= 0.0 {
        e = e * (1.0 - p.material.metallic);
    }
    // The graph's only emissive (the slots hold the fake exterior / night mask, not emissive).
    p.material.emissive = vec4<f32>(e * sp.gain, 1.0);
    return shade_lit(p);
}

// ---------------------------------------------------------------- 3 WINDOW / 4 FAKE_EXT
fn window(in: VertexOutput, p_in: PbrInput, fake_ext: bool) -> Shade {
    var p = p_in;
    let v = sp.v;
    let uv = uv1(in);
    let vts = view_ts(in, p.N, p.V);
    // The picture's own alpha is its parallax height (HL: Parallax Depth * texture.a).
    let h = emissive_sample(uv).a * v[2].x;
    let puv = bump_offset(uv, vts, h, v[2].y);
    let surface = p.material.base_color;
    // The occlusion slot is not occlusion here (Bevy also derives specular occlusion from it).
    p.diffuse_occlusion = vec3<f32>(1.0);
    p.specular_occlusion = 1.0;
    if !fake_ext {
        let interior = emissive_sample(puv).rgb * v[0].rgb;
        let glow = occlusion_sample(puv).rgb;
        var inside = vec3<f32>(0.0);
        // Until the picture streams in, the slot holds Bevy's 1x1 white fallback: keep it dark.
        if has(F_TEX_A) && any(interior != v[0].rgb) {
            inside = interior;
        }
        p.material.base_color = vec4<f32>(mix(inside, surface.rgb, surface.a), 1.0);
        if has(F_TEX_B) && any(glow != vec3<f32>(1.0)) {
            let e = glow * v[1].rgb * v[2].z * (1.0 - surface.a) * sp.night * sp.gain;
            p.material.emissive = vec4<f32>(p.material.emissive.rgb + e, 1.0);
        }
        return shade_lit(p);
    }
    // FAKE_EXT: lit(p) + L * mix(fake transmission, surface transmission, a), L = the scene light.
    var fake = vec3<f32>(0.0);
    let fs = emissive_sample_level(puv, v[2].w).rgb;
    // (Bevy's white fallback until the picture streams in: nothing to show yet.)
    if has(F_TEX_A) && any(fs != vec3<f32>(1.0)) {
        fake = fs;
    }
    let tint = mix(v[0].rgb, v[1].rgb, sp.night);
    let fake_k = fake * tint * mix(v[3].x, v[3].y, sp.night);
    let surf_k = surface.rgb * mix(v[3].z, v[3].w, sp.night);
    let a = clamp(v[2].z * surface.a, 0.0, 1.0);
    var s = shade_lit_alpha(white_lambert(p), 1.0);
    s.ka = mix(fake_k, surf_k, a);
    s.b = p;
    s.kb = vec3<f32>(1.0);
    s.n = 2u;
    return s;
}

// ---------------------------------------------------------------- 5 WATER
// Two parameters packed as f16 bits in one f32 (surfaces.rs `halves`).
fn halves(x: f32) -> vec2<f32> {
    return unpack2x16float(bitcast<u32>(x));
}

fn nmap_a(p: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>) -> vec2<f32> {
    return emissive_sample_grad(p, dx, dy).rg * 2.0 - 1.0;
}

// The sky's mirror radiance towards `dir` at `rough` from the view's environment map (Bevy's mip
// pick), unscaled, pre-exposure; never a reflection probe's (water/water.wgsl `sky_reflection`).
fn water_sky_reflection(dir: vec3<f32>, rough: f32) -> vec3<f32> {
#ifdef ENVIRONMENT_MAP
    if (vb::light_probes.view_cubemap_index < 0) {
        return vec3<f32>(0.0);
    }
    var d = dir;
    d.z = -d.z; // cube maps are left-handed
#ifdef MULTIPLE_LIGHT_PROBES_IN_ARRAY
    let lvl = rough * f32(textureNumLevels(vb::specular_environment_maps[vb::light_probes.view_cubemap_index]) - 1u);
    return textureSampleLevel(vb::specular_environment_maps[vb::light_probes.view_cubemap_index], vb::environment_map_sampler, d, lvl).rgb;
#else
    let lvl = rough * f32(textureNumLevels(vb::specular_environment_map) - 1u);
    return textureSampleLevel(vb::specular_environment_map, vb::environment_map_sampler, d, lvl).rgb;
#endif
#else
    return vec3<f32>(0.0);
#endif
}

// Whether the view has a sky light (its environment map with a non-zero intensity).
fn water_sky_lit() -> bool {
#ifdef ENVIRONMENT_MAP
    return vb::light_probes.view_cubemap_index >= 0 && vb::light_probes.intensity_for_view > 0.0;
#else
    return false;
#endif
}

fn water(in: VertexOutput, p_in: PbrInput) -> Shade {
    var p = p_in;
    // The occlusion slot holds the foam noise, not occlusion (Bevy derives specular occlusion
    // from it too: left in, it etched the foam veins into the reflections).
    p.diffuse_occlusion = vec3<f32>(1.0);
    p.specular_occlusion = 1.0;
    let v = sp.v;
    let wp = in.world_position.xyz;
    let t = vb::globals.time;
    let V = p.V;
    // Water surfaces that are nearly level are level: the pool / river meshes' vertex normals
    // wobble a few degrees across their triangle fans, and a near-mirror turns that into star-shaped
    // highlight lines along the edges. Slopes (rapids, weirs) keep the mesh normal.
    let Nm = normalize(in.world_normal);
    let Ng = normalize(mix(Nm, vec3<f32>(0.0, sign(Nm.y + 1e-4), 0.0), smoothstep(0.8, 0.97, abs(Nm.y))));
    let tile = max(v[0].a, 0.05);
    let q = wp.xz / tile;
    let dx = dpdx(q);
    let dy = dpdy(q);
    // World XZ derivatives in uniform control flow (the foam samples sit in branches).
    let dwx = dpdx(wp.xz);
    let dwy = dpdy(wp.xz);
    // HL's vertex colours (UE reads white when a mesh has none).
    var vc = vec4<f32>(1.0);
#ifdef VERTEX_COLORS
    vc = in.color;
#endif
    // Flow: rivers from HL's flow (below); still water drifts slowly.
    var dir = vec2<f32>(0.6, 0.8);
    var speed = 0.03;
    // MF_GetFlowNormalized "Flow All Frequencies" (cm/s; UE world XY = our xz) and Global Speed.
    var flow_cm = vec2<f32>(0.0);
    var global_speed = 1.0;
#ifdef VERTEX_UVS_A
    if has(F_RIVER) {
        // HL's MF_GetFlowNormalized (kit: Plugins/Flow/.../Helpers/MF_GetFlowNormalized; its
        // inputs' preview defaults are UV0 and VertexColor.RG): the river meshes' UV0 *is* the
        // flow, baked from the river spline: High Frequency Flow = (UV0 − 0.5) × 2000 × High
        // Frequency Multiplier (cm/s, UE world X/Y), + Low Frequency Flow = (VertexColor.RG −
        // 0.5) × 2000 × Low Frequency Multiplier (raw unorm vertex colours; 128 ≈ still).
        // Flow = normalize(f) × clamp(|f|, Minimum, Maximum Flow Speed). The river MIs set the
        // multipliers 0.1 / 0.2 and the speeds 20..85 cm/s. UE world (X, Y) is Bevy (x, z).
        // v[2].x = round(Maximum Flow Speed) × 10 + Global Speed; v[9].x = (HF, LF multipliers),
        // v[9].w.x = Minimum Flow Speed (hlmaterial.rs, Family::Water).
        let max_flow = floor(v[2].x / 10.0);
        global_speed = v[2].x - max_flow * 10.0;
        let mult = halves(v[9].x);
        let min_flow = min(halves(v[9].w).x, max_flow);
        var f = (in.uv - vec2<f32>(0.5)) * 2000.0 * mult.x;
#ifdef VERTEX_COLORS
        f += (in.color.rg - vec2<f32>(0.5)) * 2000.0 * mult.y;
#endif
        let l = length(f);
        if l > 1e-3 {
            dir = f / l;
            flow_cm = dir * clamp(l, min_flow, max_flow);
            speed = length(flow_cm) * 0.01 * global_speed;
        } else {
            speed = 0.0;
        }
    }
#endif
    // Two phases a half cycle apart (flow-map style) so a curving flow never stretches.
    let cycle = 4.0;
    let ph0 = fract(t / cycle);
    let ph1 = fract(t / cycle + 0.5);
    let w0 = 1.0 - abs(2.0 * ph0 - 1.0);
    // Rivers: HL's normals (like its foam, below) sample UV + frac × flow, so the offset is
    // negated for the `q - off` taps; still water keeps its old drift.
    let off = dir * speed * cycle / tile * select(1.0, -1.0, has(F_RIVER));
    var pert = vec2<f32>(0.0);
    var noise = vec2<f32>(0.0);
    let s0 = nmap_a(q - off * ph0, dx, dy);
    let s1 = nmap_a(q - off * ph1 + vec2<f32>(0.37, 0.61), dx, dy);
    let r = mat2x2<f32>(0.8, 0.6, -0.6, 0.8);
    let s2 = nmap_a(r * q * 1.37 - off * 0.7 * ph0, r * dx * 1.37, r * dy * 1.37);
    // (Bevy's white fallback, (1, 1) here, until the normal map streams in.)
    if has(F_TEX_A) && any(s0 != vec2<f32>(1.0)) {
        pert = (mix(s1, s0, w0) * 0.7 + s2 * 0.3) * v[1].a;
        noise = s0 * s2;
    }
    // Geometry normal + world-xz perturbation (the surface is near-horizontal or a slope).
    let N = normalize(Ng + vec3<f32>(pert.x, 0.0, pert.y));
    p.N = N;

    // Water column: depth prepass, else the material's nominal depth.
    let path = behind(in, wp, v[2].w / max(abs(V.y), 0.05));
    let vdepth = path * max(abs(dot(V, Ng)), 0.05);
    // SLW coefficients (per m): v[1] scattering, v[0] absorption.
    var sig_s = v[1].rgb;
    var sig_a = v[0].rgb;
    // rc88: the body is L (white_lambert, lit in `resolve`) times `body`.

    // MM_RiverDefault's foam (kit graph, Flow plugin; scratch atmos\v4\water, v5 river_*.tree):
    // RiverDetail (occlusion slot) sampled twice along the flow, half a phase apart:
    // UV = World XY / tiling + frac(Time × Foam Speed × Global Speed [+ the time-offset texture's
    // B at two tilings × their intensities]) × Flow × Foam flow intensity, blended by
    // |2 frac − 1|. R shapes the foam surface, G the foam scattering. Player interaction (ripple
    // cascades, PlayerPosition) and MF_FoamMask (TEXCOORD_2, which the cache drops) are not
    // ported [I]; their terms are 0.
    var foam_op = 0.0;
    var foam_bc = vec3<f32>(0.0);
    if has(F_RIVER) && !has(F_DEBUG_NOFOAM) {
        let m8x = halves(v[8].x);
        let m8y = halves(v[8].y);
        let m8z = halves(v[8].z);
        let m8w = halves(v[8].w);
        let m9y = halves(v[9].y);
        let m9z = halves(v[9].z);
        let m9w = halves(v[9].w);
        var d = vec4<f32>(0.5);
        if has(F_TEX_B) {
            let ft = max(v[3].w, 0.05);
            var phase = t * m9w.y * global_speed;
            if has(F_FOAM_OFFSET) {
                let t1 = max(m9y.x, 0.05);
                let t2 = max(m9z.x, 0.05);
                phase += occlusion_sample_grad(wp.xz / t1, dwx / t1, dwy / t1).b * m9y.y + occlusion_sample_grad(wp.xz / t2, dwx / t2, dwy / t2).b * m9z.y;
            }
            let fa = fract(phase);
            let fb = fract(phase + 0.5);
            let fo = flow_cm * m8w.y;
            let base = wp.xz / ft;
            let da = occlusion_sample_grad(base + fa * fo, dwx / ft, dwy / ft);
            let db = occlusion_sample_grad(base + fb * fo, dwx / ft, dwy / ft);
            d = mix(da, db, abs(fa * 2.0 - 1.0));
        }
        // VertexNormalWS · Z (ours: Y up).
        let up = Nm.y;
        let edge = clamp(1.0 - vc.b, 1e-6, 1.0);
        // MF_FoamMask: ((|TEXCOORD_2.y − 0.5| × 10))², a band across the river. TEXCOORD_2 rides in
        // Bevy's UV_1 slot for river meshes (hlmaterial); without it (merged statics, meshes with no
        // set 2) the band term is 0 and only the VC.B edge and angle masks remain.
        var fm_foam = 0.0;
        var fm_scat = 0.0;
#ifdef VERTEX_UVS_B
        {
            let fm = pow((in.uv_b.y - 0.5) * 10.0, 2.0);
            let mf = halves(v[6].w);
            let ms = halves(v[7].w);
            // Foam: (FoamMask × intensity)^sharpness; scattering: FoamMask^sharpness × intensity.
            fm_foam = pow(max(fm * mf.y, 1e-6), mf.x);
            fm_scat = pow(max(fm, 1e-6), ms.x) * ms.y;
        }
#endif
        // Foam scattering and absorption controls (Energy based scattering is off in every river
        // MI): alpha = lerp(1, G, contrast) × max((1 − VC.B)^sharpness × intensity,
        // saturate((1 − N·Z) × angle sensitivity)); scattering lerps to Scattering.rgb × alpha'
        // × Scattering foam, absorption to Absorption foam.
        if has(F_FOAM_CTRL) {
            let detail = mix(1.0, d.g, v[4].w);
            let a_s = detail * max(pow(edge, m8x.x) * m8x.y, clamp(max((1.0 - up) * m8y.x, fm_scat), 0.0, 1.0));
            sig_s = mix(v[1].rgb, v[4].rgb * detail, a_s);
            sig_a = mix(v[0].rgb, v[5].rgb, a_s);
        }
        // SLW foam surface: BaseColor = Foam Tint × F, Opacity = depth fade × F (× Brighten Foam
        // toward grazing views), F = Foam Intensity × MF_Alpha_Erosion(R, a) (Alpha Min 0,
        // Softness 1: saturate(R) × a²), a = max(saturate((1 − N·Z) × angle), (1 − VC.B)^sharp ×
        // intensity).
        let a_f = max(clamp(max((1.0 - up) * m8w.x, fm_foam), 0.0, 1.0), pow(edge, m8z.x) * m8z.y);
        let foam = v[2].y * clamp(d.r, 0.0, 1.0) * a_f * a_f;
        foam_bc = clamp(v[3].rgb * foam, vec3<f32>(0.0), vec3<f32>(1.0));
        var op = clamp(path / max(m8y.y, 1e-3), 0.0, 1.0) * foam;
        if has(F_BRIGHTEN_FOAM) {
            op = mix(op * v[5].w, op, pow(clamp(dot(V, Nm), 1e-6, 1.0), 0.06));
        }
        foam_op = clamp(op, 0.0, 1.0);
    }
    if has(F_LAKE) {
        // Blend River To Lake: lerp(lake body, river, VC.A) for scattering, absorption and opacity.
        sig_s = mix(v[6].rgb, sig_s, vc.a);
        sig_a = mix(v[7].rgb, sig_a, vc.a);
        foam_op *= vc.a;
    }
    let sig_t = sig_a + sig_s;
    let T = exp(-sig_t * path);
    var body = (sig_s / max(sig_t, vec3<f32>(1e-4))) * (1.0 - T);
    var alpha = 1.0 - (T.r + T.g + T.b) / 3.0;
    // The foam surface (lit like an opaque white-lambert surface) over the water volume.
    body = mix(body, foam_bc, foam_op);
    alpha = mix(alpha, 1.0, foam_op);
    // Soft edge where the mesh meets the bank.
    let edge = smoothstep(0.0, 0.08, vdepth);
    body *= edge;
    alpha *= edge;

    var spec_in = p;
    spec_in.material.base_color = vec4<f32>(0.0, 0.0, 0.0, 1.0);
    spec_in.material.metallic = 0.0;
    spec_in.material.reflectance = vec3<f32>(v[2].z);
    spec_in.material.perceptual_roughness = 0.08;
    spec_in.material.emissive = vec4<f32>(0.0);
    // rc87 (owner: "all the water was missing"): the mirror term is the sky's, as the lakes'
    // (water/water.wgsl). Through Bevy's reflection probes a pool, pond, river or fountain inside one
    // of HL's box captures (dark at mirror roughness) reflected black, and the body of shallow water
    // is nearly clear, so the surface vanished. `OPENHL_SURFACE_WATER_PROBES=1` = the probe path.
    // No sky light on the view (a separate world: render::dungeon_envmap_off zeroes it, and the
    // cube map still holds the last Overland sky): the probe path, as before.
    // spec = (lit(spec_in) + sky) * edge (rc88: lit in `resolve`).
    var sky = vec3<f32>(0.0);
    if !(has(F_WATER_PROBES) || !water_sky_lit()) {
        let so = spec_in.specular_occlusion;
        spec_in.specular_occlusion = 0.0;
        let nv = clamp(dot(N, V), 0.0, 1.0);
        let f0 = 0.16 * v[2].z * v[2].z;
        let fres = f0 + (1.0 - f0) * pow(1.0 - nv, 5.0);
        var rdir = reflect(-V, N);
        rdir.y = max(rdir.y, 0.02);
        sky = fres * water_sky_reflection(normalize(rdir), spec_in.material.perceptual_roughness) * vb::view.exposure * so;
    }
    if has(F_DEBUG_L) {
        return shade_lit_alpha(white_lambert(p), 1.0);
    }
    if has(F_DEBUG_N) && has(F_DEBUG_PATH) {
        var s = shade_lit_alpha(spec_in, 1.0);
        s.ka = vec3<f32>(edge);
        s.c = sky * edge;
        return s;
    }
    if has(F_DEBUG_N) {
        return shade_direct(p, vec4<f32>(N * 0.5 + 0.5, 1.0));
    }
    if has(F_DEBUG_PATH) {
        return shade_direct(p, vec4<f32>(clamp(path / 10.0, 0.0, 1.0), clamp(vdepth / 2.0, 0.0, 1.0), f32(has(F_TEX_A)), 1.0));
    }
    // Premultiplied: L * body + spec.
    var s = shade_lit_alpha(white_lambert(p), alpha);
    s.ka = body;
    s.b = spec_in;
    s.kb = vec3<f32>(edge);
    s.c = sky * edge;
    s.n = 2u;
    return s;
}

// ---------------------------------------------------------------- 6 WATERFALL
fn waterfall(in: VertexOutput, p_in: PbrInput) -> Shade {
    var p = p_in;
    let v = sp.v;
    let t = vb::globals.time;
    let uv = uv0(in) * v[2].xy;
    var foam = 0.0;
    // Biased a little blurrier: the packed foam's streaks alias into hard lines at a distance.
    let a = emissive_sample_bias(uv + v[2].zw * t, 1.0);
    let b = emissive_sample_bias(uv * v[3].x + vec2<f32>(0.37, 0.11) + v[2].zw * v[3].y * t, 1.0);
    if has(F_TEX_A) {
        // Packed foam textures keep the foam streaks in R (VFX_T_WaterfallFoam_Packed_D: G spray
        // dots, B soft erosion blobs).
        // Two layers blended (not a hard max), broken up by the B erosion blobs like HL's
        // MF_Alpha_Erosion, so radial pool skirts read as soft foam rather than streaks.
        let fa = max(a.r, b.r) * 0.65 + min(a.r, b.r) * 0.35;
        foam = clamp(fa * v[1].a * mix(0.55, 1.0, 0.5 * (a.b + b.b)), 0.0, 1.0);
    }
    var alpha = clamp(v[0].a + foam, 0.0, 1.0);
    if v[4].x > 1.5 {
        // MM_waterfallBase: spray shaped by the painted vertex colours (G falloff, R edge mask).
        let vc = hl_vc(in);
        let m = clamp(max(a.r, b.r) * v[1].a * pow(max(vc.g, 0.0), v[4].y) * v[4].z, 0.0, 1.0);
        foam = 1.0;
        alpha = m * vc.r;
    } else if v[4].x > 0.5 && has(F_TEX_A) {
        // MM_waterfall_Whitewater: streaks M eroded by the painted vertex colours, edges by VC.a.
        let vc = hl_vc(in);
        let m = max(a.r * max(vc.g, a.b), b.r * max(vc.g, b.b)) * v[1].a;
        foam = clamp((m - 1.0 + (vc.g + vc.b) * v[4].y + v[4].z) * m, 0.0, 1.0);
        alpha = clamp(max(v[4].w + foam, v[0].a), 0.0, 1.0) * vc.a;
    }
    // Soft where it enters the pool / meets the rock behind.
    let wp = in.world_position.xyz;
    alpha *= clamp(behind(in, wp, 10.0) / max(v[3].z, 0.01), 0.0, 1.0);
    // HL's depth fade (FadeDistance) also fades the foam skirts lying on the plunge pools against
    // the water surface itself: Single Layer Water writes depth in UE, our transparent water
    // doesn't. Stand-in: near-horizontal parts of a waterfall mesh (those skirts) fade out.
    let ny = abs(normalize(in.world_normal).y);
    alpha *= smoothstep(0.97, 0.55, ny);
    p.material.base_color = vec4<f32>(mix(v[0].rgb, v[1].rgb, foam), alpha);
    p.material.metallic = 0.0;
    p.material.perceptual_roughness = 0.35;
    return shade_lit_alpha(p, alpha);
}

// ---------------------------------------------------------------- 7 SKYDOME
// HL's vertex colour (layers::ATTRIBUTE_HL_VC, bound at Bevy's colour location by surfaces.rs);
// UE's VertexColor is white on a mesh without colours.
fn hl_vc(in: VertexOutput) -> vec4<f32> {
#ifdef VERTEX_COLORS
    return in.color;
#else
    return vec4<f32>(1.0);
#endif
}

// UE Blend_Screen.
fn blend_screen(base: vec3<f32>, blend: vec3<f32>) -> vec3<f32> {
    return 1.0 - (1.0 - base) * (1.0 - blend);
}

// UE DitherTemporalAA (Random 1) under the masked clip value 1/3, resolved the way TAA converges
// it: the dither d = (mod(x + 2y, 5) + noise) / 6 is uniform on [0, 5/6] and the pixel survives
// where (T + d - 0.5) * O > 1/3. Returns (coverage, mean mask value over the surviving d).
fn dither_resolve(t: f32, o: f32) -> vec2<f32> {
    let dmax = 5.0 / 6.0;
    if o <= 0.0 {
        return vec2<f32>(0.0);
    }
    let lo = clamp(1.0 / (3.0 * o) + 0.5 - t, 0.0, dmax);
    return vec2<f32>((dmax - lo) / dmax, (t + 0.5 * (lo + dmax) - 0.5) * o);
}

fn sky_day(in: VertexOutput, p: PbrInput) -> Shade {
    let v = sp.v;
    var e = base_sample(uv0(in)).rgb * v[0].a;
    if v[1].a > 0.0 {
        // UE Fresnel (base reflect fraction 0.04) of the (flat-mapped) surface normal.
        let n = normalize(in.world_normal);
        let vv = normalize(vb::view.world_position.xyz - in.world_position.xyz);
        let f = 0.04 + 0.96 * pow(1.0 - clamp(abs(dot(n, vv)), 0.0, 1.0), max(v[2].x, 0.0));
        e = mix(e, v[1].rgb, clamp(f * v[1].a, 0.0, 1.0));
    }
    e = blend_screen(desaturate(e, v[2].y), v[0].rgb);
    let r = dither_resolve(hl_vc(in).g * v[2].z, v[2].w);
    return shade_direct(p, vec4<f32>(e * r.y * sp.gain, r.x));
}

fn sky_stars(in: VertexOutput, p: PbrInput) -> Shade {
    let v = sp.v;
    let uv = uv0(in);
    let n0 = normalize(in.world_normal);
    let v0 = normalize(vb::view.world_position.xyz - in.world_position.xyz);
    let vts = view_ts(in, n0, v0);
    let far = emissive_sample(bump_offset(uv * vec2<f32>(10.0, 8.0), vts, v[1].a, 0.05)).r;
    let near = emissive_sample(bump_offset(uv * vec2<f32>(7.0, 5.5), vts, v[2].a, 0.05)).r;
    let clouds = base_sample(uv * vec2<f32>(1.0, 2.0)).rgb * v[0].rgb;
    let moon = clamp(occlusion_sample(uv + v[3].xy).r, 0.0, 1.0);
    let vc = hl_vc(in);
    let e = blend_screen(clouds * ((far * 3.0 + near) * v[0].a), mix(v[1].rgb, v[2].rgb, moon)) * vc.rgb;
    let r = dither_resolve(vc.r * v[3].z, 1.0);
    return shade_direct(p, vec4<f32>(e * sp.gain, r.x));
}

// One cloud layer's UV: Panner(TileUV(1 - (1 - D) * (1 - uv)), t, (0.003, 0.005)) with D the
// flow-map distortion (1, -1) * DistortionTexture.GR(UV0 * tile + pan * (Time mod 1000)) * strength.
fn cloud_uv(uv0_: vec2<f32>, base: vec2<f32>, dist: vec4<f32>, strength: f32, tile: vec2<f32>, t: f32) -> vec2<f32> {
    let fl = mr_sample(uv0_ * dist.xy + dist.zw * (vb::globals.time % 1000.0)).rg;
    let d = vec2<f32>(1.0, -1.0) * fl.yx * strength;
    return (1.0 - (1.0 - d) * (1.0 - base)) * tile + vec2<f32>(0.003, 0.005) * t;
}

fn sky_clouds(in: VertexOutput, p: PbrInput) -> Shade {
    let v = sp.v;
    let uv = uv0(in);
    let time = vb::globals.time;
    let nuv = cloud_uv(uv, uv, v[2], v[4].x, v[0].xy, time * v[0].z);
    var a = base_sample(nuv).r * v[0].w;
    let edge = emissive_sample(nuv).r;
    if has(F_SKY_FAR) {
        let n0 = normalize(in.world_normal);
        let v0 = normalize(vb::view.world_position.xyz - in.world_position.xyz);
        let fuv = cloud_uv(uv, bump_offset(uv, view_ts(in, n0, v0), v[4].z, 0.05), v[3], v[4].y, v[1].xy, time * v[1].z);
        let far = normal_slot_sample_bias(fuv, 1.0).r;
        a = a + clamp(1.0 - smoothstep(0.0, 0.5, a), 0.0, 1.0) * far * v[1].w;
    }
    let em = occlusion_sample(uv + vec2<f32>(v[5].a, v[6].a)).r;
    let sa = clamp(a, 0.0, 1.0);
    // UE Power = ClampedPow: pow(max(|x|, 1e-6), y).
    let m = sa * pow(max(abs(1.0 - a), 1e-6), v[4].w) * edge * em * v[8].a;
    let e = mix(mix(v[5].rgb, v[6].rgb, a), mix(v[7].rgb, v[8].rgb, a), m);
    let op = clamp(hl_vc(in).r * v[7].a * sa, 0.0, 1.0);
    return shade_direct(p, vec4<f32>(e * sp.gain, op));
}

fn skydome(in: VertexOutput, p: PbrInput) -> Shade {
    if has(F_SKY_DAY) {
        return sky_day(in, p);
    }
    if has(F_SKY_STARS) {
        return sky_stars(in, p);
    }
    return sky_clouds(in, p);
}

// ---------------------------------------------------------------- projected (deferred) decals
// The box's own fragment is only a carrier: the surface it covers comes from the depth prepass.
struct Projected {
    vo: VertexOutput,
    inside: bool,
}

fn project(in: VertexOutput) -> Projected {
    var r: Projected;
    r.vo = in;
    r.inside = false;
#ifdef DEPTH_PREPASS
#ifdef VERTEX_OUTPUT_INSTANCE_INDEX
    let z = prepass_depth(in.position, 0u);
    let wp = position_ndc_to_world(frag_coord_to_ndc(vec4<f32>(in.position.xy, z, 1.0)));
    let m = mesh_functions::get_world_from_local(in.instance_index);
    // Inverse of the affine world_from_local.
    let a = m[0].xyz;
    let b = m[1].xyz;
    let c = m[2].xyz;
    let det = dot(a, cross(b, c));
    let inv_det = select(0.0, 1.0 / det, abs(det) > 1e-12);
    let r0 = cross(b, c) * inv_det;
    let r1 = cross(c, a) * inv_det;
    let r2 = cross(a, b) * inv_det;
    let d = wp - m[3].xyz;
    let lp = vec3<f32>(dot(r0, d), dot(r1, d), dot(r2, d));
    // Surface normal from the reconstructed positions (faces the camera). Across a depth edge
    // (an NPC's silhouette, a table edge, grazing distant floor) the screen derivatives mix two
    // surfaces and the normal is garbage (black / NaN lighting: the "black splotches" of tester
    // run living-2), so it is only trusted when it roughly agrees with the decal's projection
    // axis (local X); otherwise that axis is the normal, as for a decal on a flat surface.
    let axis = normalize(a);
    let nd = cross(dpdy(wp), dpdx(wp));
    let nl = length(nd);
    var n = axis;
    if nl > 1e-12 && abs(dot(nd / nl, axis)) > 0.6 {
        n = nd / nl;
    }
    if dot(n, vb::view.world_position.xyz - wp) < 0.0 {
        n = -n;
    }
    r.inside = z > 0.0 && all(abs(lp) <= vec3<f32>(1.0));
    r.vo.world_position = vec4<f32>(wp, 1.0);
    r.vo.world_normal = n;
#ifdef VERTEX_UVS_A
    r.vo.uv = vec2<f32>(0.5 * lp.y + 0.5, -0.5 * lp.z + 0.5);
#endif
#ifdef VERTEX_TANGENTS
    r.vo.world_tangent = vec4<f32>(normalize(b - n * dot(n, b)), 1.0);
#endif
#endif
#endif
    return r;
}

@fragment
fn fragment(in: VertexOutput, @builtin(front_facing) is_front: bool) -> FragmentOutput {
    load_params(in);
    // rc88: one material input and one lighting call (`Shade`) for every family and the projected
    // decal box alike.
    let projected = sp.mode == 1u && has(F_PROJECTED);
    var vo = in;
    var pin = in;
    var front = is_front;
    var inside = true;
    if projected {
        let pr = project(in);
        vo = pr.vo;
        pin = pr.vo;
        front = true;
        inside = pr.inside;
    } else {
        // HL vertex colours (only the dome's meshes keep them) are masks, never a tint.
#ifdef VERTEX_COLORS
        pin.color = vec4<f32>(1.0);
#endif
    }
    let p = pbr_input_from_standard_material(pin, front);
    var s: Shade;
    switch sp.mode {
        case 1u: { s = decal(vo, p); }
        case 2u: { s = glass(vo, p); }
        case 3u: { s = window(vo, p, false); }
        case 4u: { s = window(vo, p, true); }
        case 5u: { s = water(vo, p); }
        case 6u: { s = waterfall(vo, p); }
        case 7u: { s = skydome(vo, p); }
        default: { s = shade_lit(p); }
    }
    var out = resolve(p, s);
    if projected {
        if !inside {
            discard;
        }
        // OPENHL_DECAL_DEBUG=1: every projected texel magenta (where decals land).
        if has(F_DEBUG_N) {
            out.color = vec4<f32>(1.0, 0.0, 1.0, 0.7);
        }
    }
    return out;
}
