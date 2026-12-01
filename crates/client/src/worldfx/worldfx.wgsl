// Spell ↔ world interactions (crates/client/src/worldfx/mod.rs,
// docs/design/spell-world-interactions.md): the overlay HL draws on a frozen / burning object
// and the ground frost / scorch marks, on top of a StandardMaterial (lit by Bevy's PBR).
//
// HL's frost is the `Skinfx_Glacius` / `Deepfreeze` material permutation (VFX_T_IceB_D / _N /
// _mask_D, caustic noise) faded by BP_SkinFX_DeepFreeze's envelope; its burn is the
// MaterialPropertyData burn front: a ring `BurnRingWidth` wide that grows from the hit point at
// `BurnRate`, glowing (VFX_T_Burnt_E) at the front and charred behind it. We can't run HL's
// permuted materials, so the shell reproduces those inputs with HL's textures, world-space
// tri-planar (the shell has no UV layout of its own to rely on).
//
//   a: x frost 0..1, y char 0..1 (how dark the burnt part is), z ember 0..1, w gone fade 0..1
//   b: xyz burn origin (world), w burn front radius (m, <0 = no burn)
//   c: x ring width (m), y time (s), z texture scale (1/m), w mode (0 object shell, 1 ground mark)
//   d: x mark opacity, y mark ember glow, z mark kind (1 frost, 2 scorch), w emissive scale
//   e, f: HL's DeepFreeze layer (worldfx/mod.rs `ice_params`, 2026-10-19): e.xyz impact point
//      (world m), e.w Erosion Alpha (S) x Alpha (< 0: the older rime overlay); f.x Iciness_Sharpen,
//      f.y caustic emissive (display-referred, gain included), f.z Alpha, f.w ImpactRadius cm.
//   c.w modes: 0 object shell (alpha blend), 1 ground mark, 2 the ice tint (multiply blend),
//      3 object shell drawn premultiplied (HL ice on: its caustics add over the prop).
//
// HL ice is `VFX_MF_SkinFX_DeepFreeze` (the props' `VFX_MF_SkinFX_Object_Include`), the same graph
// as the body layer (appearance/avatar.wgsl `sfx_deepfreeze`): base = lerp(base, lerp(base x
// TintMinIce, Ice_D, eroded), Alpha); the shell can't read the prop's base, so a multiply shell
// draws the tinted part and this one the ice over it (exact for the diffuse colour).

#import bevy_pbr::{
    pbr_fragment::pbr_input_from_standard_material,
    forward_io::{VertexOutput, FragmentOutput},
    pbr_functions::{apply_pbr_lighting, main_pass_post_lighting_processing},
}

struct WorldFxParams {
    a: vec4<f32>,
    b: vec4<f32>,
    c: vec4<f32>,
    d: vec4<f32>,
    e: vec4<f32>,
    f: vec4<f32>,
}

@group(#{MATERIAL_BIND_GROUP}) @binding(100) var<uniform> fx: WorldFxParams;
@group(#{MATERIAL_BIND_GROUP}) @binding(101) var ice_tex: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(102) var ice_samp: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(103) var mask_tex: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(104) var mask_samp: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(105) var burnt_tex: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(106) var burnt_samp: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(107) var ice_d_tex: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(108) var ice_d_samp: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(109) var ice_r_tex: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(110) var ice_r_samp: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(111) var ice_n_tex: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(112) var ice_n_samp: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(113) var caus_tex: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(114) var caus_samp: sampler;

// `tri` for the SkinFX layer's textures (decoded with a clamping sampler): wrapped by hand, with
// the unwrapped gradients.
fn tri_wrap(t: texture_2d<f32>, s: sampler, pos: vec3<f32>, n: vec3<f32>, scale: f32) -> vec4<f32> {
    var w = abs(n);
    w = pow(w, vec3<f32>(4.0));
    w = w / max(w.x + w.y + w.z, 1e-4);
    let ux = pos.zy * scale;
    let uy = pos.xz * scale;
    let uz = pos.xy * scale;
    let x = textureSampleGrad(t, s, fract(ux), dpdx(ux), dpdy(ux));
    let y = textureSampleGrad(t, s, fract(uy), dpdx(uy), dpdy(uy));
    let z = textureSampleGrad(t, s, fract(uz), dpdx(uz), dpdy(uz));
    return x * w.x + y * w.y + z * w.z;
}

// UE `SphereMask`: saturate((1 - d / R) / (1 - hardness)).
fn sphere_mask(d: f32, radius: f32, hardness: f32) -> f32 {
    if radius <= 0.0 {
        return 0.0;
    }
    return clamp((1.0 - d / radius) / max(1.0 - hardness, 1e-3), 0.0, 1.0);
}

// UE vectors (X fwd, Y right, Z up) as our axes, for pan directions.
fn ue(v: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(v.x, v.z, v.y);
}

// `VFX_MF_SkinFX_DeepFreeze` on a prop: eroded ice coverage, ice roughness, and the caustic
// emissive (before the Alpha^3).
struct HlIce {
    cov: f32,
    rough: f32,
    caus: vec3<f32>,
}

fn hl_ice(wp: vec3<f32>, ir: f32, c1: vec3<f32>, c2: vec3<f32>, n: vec3<f32>, v: vec3<f32>) -> HlIce {
    var o: HlIce;
    let near = sphere_mask(distance(wp, fx.e.xyz) * 100.0, fx.f.w, 0.25);
    // RemapValueRange(1 - near, 0, 1, Impact_MinIciness 0.25, 1).
    let icy = mix(0.25, 1.0, 1.0 - near);
    // VFX_MF_AlphaErosion_Soft: saturate(tex x S + 1 - (S + 1)(1 - erosion alpha)), S = 1 + 5 sharpen.
    let k = 1.0 + 5.0 * fx.f.x;
    o.cov = clamp(ir * icy * k + 1.0 - (k + 1.0) * (1.0 - fx.e.w), 0.0, 1.0) * step(1e-4, fx.e.w);
    o.rough = pow(clamp((1.0 - near) * ir, 0.0, 1.0), 1.2);
    // Caustics: two panned noise layers x the inverted fresnel (exp 3), masked by
    // max(1 - AO^2, (1 - eroded)^4) with the prop's AO taken as 1, x Caustics_EmColor x 1.1.
    let fres = 1.0 - pow(1.0 - clamp(dot(n, v), 0.0, 1.0), 3.0);
    let keep = pow(1.0 - o.cov, 4.0);
    o.caus = vec3<f32>(0.11631966, 0.24887156, 1.0) * (c1 * c2) * fres * keep * fx.f.y * 1.1;
    return o;
}

fn tri(t: texture_2d<f32>, s: sampler, pos: vec3<f32>, n: vec3<f32>, scale: f32) -> vec4<f32> {
    var w = abs(n);
    w = pow(w, vec3<f32>(4.0));
    w = w / max(w.x + w.y + w.z, 1e-4);
    let x = textureSample(t, s, pos.zy * scale);
    let y = textureSample(t, s, pos.xz * scale);
    let z = textureSample(t, s, pos.xy * scale);
    return x * w.x + y * w.y + z * w.z;
}

@fragment
fn fragment(in: VertexOutput, @builtin(front_facing) is_front: bool) -> FragmentOutput {
    var p = pbr_input_from_standard_material(in, is_front);
    let wp = in.world_position.xyz;
    let n = normalize(in.world_normal);
    let scale = fx.c.z;
    // All samples up front (uniform control flow for the derivatives).
    let ice = tri(ice_tex, ice_samp, wp, n, scale);
    let mask = tri(mask_tex, mask_samp, wp, n, scale * 0.5);
    let burnt = tri(burnt_tex, burnt_samp, wp, n, scale * 2.0);
    // HL ice (DeepFreeze): world-aligned at Ice_TextureSize 150 cm; caustics at 75 / 125 cm,
    // panned (UE units) and inset along the refracted view ray (Refractive Index 1.064227).
    let q = wp * 100.0;
    let v = p.V;
    let rv = refract(-v, n, 1.0 / 1.064227);
    let t = fx.c.y;
    let ice_d = tri_wrap(ice_d_tex, ice_d_samp, q, n, 1.0 / 150.0).rgb;
    let ice_r = tri_wrap(ice_r_tex, ice_r_samp, q, n, 1.0 / 150.0).g;
    let ice_n = tri_wrap(ice_n_tex, ice_n_samp, q, n, 1.0 / 150.0).rgb * 2.0 - 1.0;
    let c1 = tri_wrap(caus_tex, caus_samp, q + rv * 12.0 + ue(vec3<f32>(0.311111, -0.304762, 1.0)) * -18.082619 * t, n, 1.0 / 75.0).rgb;
    let c2 = tri_wrap(caus_tex, caus_samp, q + rv * 18.0 + ue(vec3<f32>(0.088889, -0.158731, 1.0)) * 20.941904 * t, n, 1.0 / 125.0).rgb;

    var out: FragmentOutput;
    if fx.c.w > 1.5 && fx.c.w < 2.5 {
        // The ice tint (multiply): dst x M so that, under the ice shell's (Alpha x eroded) cover,
        // the prop reads lerp(base, base x TintMinIce, Alpha) where the ice is not.
        let o = hl_ice(wp, ice_r, c1, c2, n, v);
        let alpha = clamp(fx.f.z, 0.0, 1.0);
        let ai = alpha * o.cov;
        let tint = vec3<f32>(0.533, 0.7009785, 1.0);
        var m = tint;
        if 1.0 - ai > 1e-3 {
            m = ((1.0 - alpha) + alpha * (1.0 - o.cov) * tint) / (1.0 - ai);
        }
        m = mix(vec3<f32>(1.0), clamp(m, vec3<f32>(0.0), vec3<f32>(1.0)), step(0.0, fx.e.w) * (1.0 - fx.a.w));
        out.color = vec4<f32>(m, 1.0);
        return out;
    }
    if fx.c.w > 0.5 && fx.c.w < 1.5 {
        // Ground mark: a disc on a quad (uv 0..1), soft edge broken up by the mask texture.
        let uv = in.uv - vec2<f32>(0.5);
        let r = length(uv) * 2.0;
        let edge = 1.0 - smoothstep(0.55 + 0.3 * mask.r, 1.0, r);
        if fx.d.z < 1.5 {
            // Frost: HL's packed ice-blast decal → bright, slightly blue rime.
            let rime = mix(vec3<f32>(0.62, 0.78, 0.92), vec3<f32>(0.95, 0.98, 1.0), ice.r);
            p.material.base_color = vec4<f32>(rime, fx.d.x * edge * mix(0.55, 0.95, mask.r));
            p.material.perceptual_roughness = 0.2;
            p.material.reflectance = vec3<f32>(0.6);
        } else {
            // Scorch: soot, with the embers' glow fading out first.
            let soot = vec3<f32>(0.035, 0.028, 0.022);
            p.material.base_color = vec4<f32>(soot, fx.d.x * edge * mix(0.6, 0.95, mask.r));
            p.material.perceptual_roughness = 0.95;
            let glow = fx.d.y * edge * burnt.r;
            p.material.emissive = vec4<f32>(vec3<f32>(1.0, 0.32, 0.06) * glow * fx.d.w, 1.0);
        }
        out.color = main_pass_post_lighting_processing(p, apply_pbr_lighting(p));
        return out;
    }

    // Object shell.
    let frost = fx.a.x;
    var alpha = 0.0;
    var color = vec3<f32>(0.0);
    var emissive = vec3<f32>(0.0);
    // Burn front (HL MaterialPropertyData: ring of BurnRingWidth growing at BurnRate).
    if fx.b.w >= 0.0 {
        let d = distance(wp, fx.b.xyz);
        let front = fx.b.w;
        let ring = max(fx.c.x, 0.03);
        let behind = 1.0 - smoothstep(front - ring, front, d);          // charred side
        let band = exp(-pow((d - front) / ring, 2.0)) * step(0.001, front);
        let charred = behind * fx.a.y;
        color = mix(color, vec3<f32>(0.03, 0.022, 0.016), charred);
        alpha = max(alpha, charred * mix(0.75, 0.97, mask.r));
        // The glowing front is broken up by HL's burnt-ember texture, not a flat sheet.
        let ember = (band * (0.25 + 1.2 * burnt.r) + behind * 0.3 * burnt.r) * fx.a.z;
        emissive = vec3<f32>(1.0, 0.28, 0.05) * ember * fx.d.w;
        alpha = max(alpha, clamp(band * fx.a.z * (0.35 + 0.65 * burnt.r), 0.0, 1.0));
    }
    // Frost over the top.
    var caus = vec3<f32>(0.0);
    var rough = mix(0.9, 0.18, frost);
    var refl = mix(0.3, 0.7, frost);
    if frost > 0.0 && fx.e.w >= 0.0 {
        // HL's DeepFreeze: Ice_D where eroded in (x Alpha) over any burn colour, its roughness and
        // normal, the caustics.
        let o = hl_ice(wp, ice_r, c1, c2, n, v);
        let alpha_i = clamp(fx.f.z, 0.0, 1.0) * o.cov;
        let a0 = clamp(alpha, 0.0, 1.0);
        let a1 = a0 + alpha_i - a0 * alpha_i;
        color = (color * a0 * (1.0 - alpha_i) + ice_d * alpha_i) / max(a1, 1e-4);
        alpha = a1;
        rough = mix(rough, o.rough, o.cov);
        refl = 0.5;
        p.N = normalize(mix(p.N, normalize(p.N + vec3<f32>(ice_n.x, 0.0, ice_n.y) * 0.5), max(o.cov, 0.793651) * fx.f.z));
        // Alpha x Alpha^2 (the graph's Power_1 inside its attribute blend).
        caus = o.caus * fx.f.z * fx.f.z * fx.f.z;
    } else if frost > 0.0 {
        let rime = mix(vec3<f32>(0.55, 0.72, 0.9), vec3<f32>(0.92, 0.97, 1.0), ice.r);
        let cover = frost * mix(0.45, 0.88, clamp(mask.r * 1.2 + 0.15, 0.0, 1.0));
        color = mix(color, rime, cover);
        alpha = max(alpha, cover);
    }
    // Gone: darken and fade out (the death FX covers the moment).
    alpha = alpha * (1.0 - fx.a.w);
    p.material.base_color = vec4<f32>(color, clamp(alpha, 0.0, 1.0));
    p.material.emissive = vec4<f32>(emissive, 1.0);
    p.material.perceptual_roughness = rough;
    p.material.reflectance = vec3<f32>(refl);
    out.color = main_pass_post_lighting_processing(p, apply_pbr_lighting(p));
    if fx.c.w > 2.5 {
        // Premultiplied shell: the lit cover x its alpha, the display-referred caustics added
        // (HL's emissive is the prop's own, not covered by the shell's alpha).
        out.color = vec4<f32>(out.color.rgb * out.color.a + caus * (1.0 - fx.a.w), out.color.a);
    }
    return out;
}
