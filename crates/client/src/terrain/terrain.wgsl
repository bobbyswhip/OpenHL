// OpenHL terrain splat (crates/client/src/terrain/material.rs).
//
// Extends StandardMaterial: the PBR lighting path is Bevy's; this shader only
// replaces base colour, roughness and the shading normal with a weight-blended
// mix of up to MAX_ALLOCS HL paint layers.
//
// - weights: per component, RGBA8 2D array, one texel per landscape vertex;
//   allocation i lives in slice i / 4, channel i % 4. UV0 is (x, y) / quads, so
//   texel centres are at (uv * quads + 0.5) / verts.
// - diffuse / normals: per terrain, 2D arrays of every layer's texture (BC1 sRGB
//   / BC5, same size), tiled in world space: uv = world.xz * tile_per_m (world X
//   = UE X, world Z = UE Y, the axes UE's landscape UVs follow).
// - Normal maps are UE tangent space (DirectX green): x along +U (world +X),
//   y along +V (world +Z), z along the surface normal.
// - HL layer shading (WP-C, terrain_shading.json; layer2.w LF_SHADED): each layer is its kit
//   layer function's tiers — the Tile tier, the `Tile Low` tier faded in by the layer's
//   `Fade Blend` ((d / fade)², else the global (d / 61.44 m)^5) and the `Tile Lowest` tier of
//   the "Low" textures faded in by its own (d / fade)²; packed mask G roughness × `Rough`,
//   B AO, A height; Specular = lerp(0.5, height, HeightStrength); UE's LB_HeightBlend
//   (w' = clamp(lerp(-1, 1, w) + height, 0.0001, 1), all weights renormalised). Paint layers
//   outside the master's attribute blend (LF_IGNORED: foliage scatter, wetness) add nothing.

#import bevy_pbr::{
    pbr_fragment::pbr_input_from_standard_material,
    pbr_functions::alpha_discard,
    mesh_view_bindings::view,
}

#ifdef PREPASS_PIPELINE
#import bevy_pbr::{
    prepass_io::{VertexOutput, FragmentOutput},
    pbr_deferred_functions::deferred_output,
}
#else
#import bevy_pbr::{
    forward_io::{VertexOutput, FragmentOutput},
    pbr_functions::{apply_pbr_lighting, main_pass_post_lighting_processing},
}
#import openhl::height_shadow::{HS_FIRST_M, HS_GROWTH, HS_MAX_M, HS_STEPS, HS_SUN_MATCH, hs_occlusion, hs_sun_fade, hs_sun_loss, hs_sun_loss_pbr, hs_uv}
#import openhl::wetness_view::openhl_wetness
#endif

const MAX_ALLOCS: u32 = 24u;
const NO_TEX: u32 = 0xffffu;
// layer2.w (material.rs F_*)
const LF_SHADED: u32 = 1u;
const LF_HEIGHT_BLEND: u32 = 2u;
const LF_MID: u32 = 4u;
const LF_FAR: u32 = 8u;
const LF_IGNORED: u32 = 16u;
const LF_MID_LOW: u32 = 32u;
const LF_MASK_UV0: u32 = 64u;
const LF_WETNESS: u32 = 128u;
// RC32 blend pair (material.rs F_BLEND_*): the paint weight split by a noise mask between two
// consecutive allocations (A: × (1 − m), B: × m); the mask's array layer sits in layer.z >> 16,
// its tiling in fades.z, CheapContrast in fades.w, offset in tint.w.
const LF_BLEND_A: u32 = 256u;
const LF_BLEND_B: u32 = 512u;
// material.rs F_DIRT_ADJUST (data::dirt_adjust): a kit dirt function's High/Epic grade; the
// desaturation fraction sits in fades.z, the tint in tint.rgb.
const LF_DIRT_ADJUST: u32 = 1024u;

struct TerrainParams {
    // allocations used (<= MAX_ALLOCS)
    count: u32,
    // weight texture side (landscape verts per component side)
    verts: f32,
    // 0 = shaded, 1 = dominant layer false colour, 2 = shading normal, 3 = LOD tint
    debug: u32,
    // LOD stride (debug 3)
    lod: u32,
    // x = global near → Tile Low blend distance (m), y = its power
    global: vec4<f32>,
    // x = diffuse array layer, y = normal array layer (NO_TEX = none), z = palette index (terrain.json layers), w = mask layer
    layer: array<vec4<u32>, 24>,
    // x / y / z = far ("Low") diffuse / normal / mask layers, w = LF_* flags
    layer2: array<vec4<u32>, 24>,
    // x = tile per metre, y = normal intensity, z = roughness (LF_SHADED: the mask's multiplier), w = HeightStrength
    params: array<vec4<f32>, 24>,
    // x = Tile Low, y = its normal intensity, z = Tile Lowest, w = its normal intensity
    params2: array<vec4<f32>, 24>,
    // x = mid fade (m, 0 = global), y = far fade (m)
    fades: array<vec4<f32>, 24>,
    // rgb = tint multiplier
    tint: array<vec4<f32>, 24>,
}

@group(#{MATERIAL_BIND_GROUP}) @binding(100) var<uniform> terrain: TerrainParams;
@group(#{MATERIAL_BIND_GROUP}) @binding(101) var weights: texture_2d_array<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(102) var weights_sampler: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(103) var layer_diffuse: texture_2d_array<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(104) var layer_sampler: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(105) var layer_normals: texture_2d_array<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(108) var layer_masks: texture_2d_array<f32>;
// Far sun shadow (terrain/heightshadow.rs): the world's landscape max heights, HS_CELL_M texels,
// toroidal in world XZ (uv = xz / (N * HS_CELL_M), repeat).
@group(#{MATERIAL_BIND_GROUP}) @binding(106) var height_tex: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(107) var height_sampler: sampler;
// HL's path ribbons painted top-down (terrain/paths.rs: rgb albedo, a coverage; toroidal,
// PATH_N texels of PATH_CELL_M, uv = world.xz / (PATH_N * PATH_CELL_M)); used within PATH_FADE_M
// of the camera, inside the half window minus the rebuild distance.
@group(#{MATERIAL_BIND_GROUP}) @binding(109) var path_tex: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(110) var path_sampler: sampler;
const PATH_CELL_M: f32 = 1.0;
const PATH_N: f32 = 1024.0;
const PATH_FADE_M: f32 = 380.0;

#ifndef PREPASS_PIPELINE
fn hs_height(p: vec2<f32>) -> f32 {
    let n = f32(textureDimensions(height_tex).x);
    return textureSampleLevel(height_tex, height_sampler, hs_uv(p, n), 0.0).r;
}

// The march (openhl::height_shadow) over this material's height texture.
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
#endif

// One tier of a shaded layer at tiling `tile` (diffuse `d`, normal `n`, mask `m` array layers).
struct Tier {
    color: vec3<f32>,
    n: vec2<f32>,
    mask: vec4<f32>,
}

fn tier(wp: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>, tile: f32, mask_tile: f32, d: u32, n: u32, m: u32, ni: f32) -> Tier {
    var t: Tier;
    let uv = wp * tile;
    let gx = dx * tile;
    let gy = dy * tile;
    t.color = vec3<f32>(0.35, 0.35, 0.3);
    if (d != NO_TEX) {
        t.color = textureSampleGrad(layer_diffuse, layer_sampler, uv, i32(d), gx, gy).rgb;
    }
    t.n = vec2<f32>(0.0);
    if (n != NO_TEX) {
        t.n = (textureSampleGrad(layer_normals, layer_sampler, uv, i32(n), gx, gy).rg * 2.0 - 1.0) * ni;
    }
    t.mask = vec4<f32>(0.5, 0.8, 1.0, 0.5);
    if (m != NO_TEX) {
        t.mask = textureSampleGrad(layer_masks, layer_sampler, wp * mask_tile, i32(m), dx * mask_tile, dy * mask_tile);
    }
    return t;
}

fn cheap_contrast(x: f32, c: f32) -> f32 {
    return clamp(mix(-c, 1.0 + c, x), 0.0, 1.0);
}

// MF_OL_LandscapeWetness (kit graph; spring, High): the painted `Wetness` layer `w` darkens the
// ground toward the puddle colour, drops its roughness and flattens its normal where the
// ground is flat. HeightLerp by the inverse specular (the layers' height), so puddles fill the
// low parts first.
fn landscape_wetness(w: f32, n_geo: vec3<f32>, spec: f32, albedo: ptr<function, vec3<f32>>, rough: ptr<function, f32>, nts: ptr<function, vec3<f32>>) {
    let s = n_geo.y - 0.498;
    let flatness = clamp(max(cheap_contrast(s, 350.0), cheap_contrast(s, 20.0)), 0.0, 1.0);
    let wet = min(clamp(w, 0.0, 0.58), clamp(mix(0.5, 1.0, flatness), 0.0, 1.0));
    let a = cheap_contrast(clamp((1.0 - spec) - 1.0 + 2.0 * wet, 0.0, 1.0), 1.0);
    let puddle = min(a, flatness);
    *rough = mix(*rough, 0.0, mix(a, puddle, 0.5));
    let lum = normalize(max(*albedo, vec3<f32>(1e-4))) * 0.2;
    *albedo = mix(*albedo, min(*albedo, lum), clamp((a - 0.6) * 6.0, 0.0, 1.0));
    *albedo = mix(*albedo, vec3<f32>(0.05134, 0.04573, 0.03802), a * 0.8);
    *nts = normalize(mix(*nts, vec3<f32>(0.0, 0.0, 1.0), puddle));
}

// UE `Desaturation` (default luminance factors).
fn ue_desaturate(c: vec3<f32>, f: f32) -> vec3<f32> {
    return mix(c, vec3<f32>(dot(c, vec3<f32>(0.3, 0.59, 0.11))), f);
}

// The kit dirt functions' High/Epic colour (MF_OL_DirtRed_A1 / F_Landscape_DirtPath_Layer1):
// lerp(Desaturation(c, d) × tint, c, MF_Dirt_Foliage_Mask(c)); the mask is
// saturate((Desaturation(Luminosity_And_Color(c, 1), -1).g - 0.4714) × 5), Luminosity_And_Color
// being normalize(colour) × luminosity: it keeps the texture's green (moss) texels.
fn dirt_adjust(c: vec3<f32>, d: f32, tint: vec3<f32>) -> vec3<f32> {
    let n = normalize(max(c, vec3<f32>(1e-5)));
    let m = clamp((ue_desaturate(n, -1.0).g - 0.4714) * 5.0, 0.0, 1.0);
    return mix(ue_desaturate(c, d) * tint, c, m);
}

fn hash_color(i: u32) -> vec3<f32> {
    let h = (i * 2654435761u) ^ (i * 40503u);
    return vec3<f32>(f32(h & 255u), f32((h >> 8u) & 255u), f32((h >> 16u) & 255u)) / 255.0;
}

@fragment
fn fragment(in: VertexOutput, @builtin(front_facing) is_front: bool) -> FragmentOutput {
    var pbr_input = pbr_input_from_standard_material(in, is_front);

    let n_geo = normalize(in.world_normal);
#ifdef VERTEX_UVS_A
    let q = terrain.verts - 1.0;
    let wuv = (in.uv * q + 0.5) / terrain.verts;
#else
    let wuv = vec2<f32>(0.5);
#endif
    let wp = in.world_position.xz;
    // The camera's mip bias (TAA: -1, Bevy's `MipBias`; 0 otherwise), as `StandardMaterial` samples get it:
    // the layer arrays are fully resident, so the jittered history resolves one level more detail.
    let lod_k = exp2(view.mip_bias);
    let ddx_wp = dpdx(wp) * lod_k;
    let ddy_wp = dpdy(wp) * lod_k;

    var albedo = vec3<f32>(0.0);
    var nts = vec3<f32>(0.0);
    var rough = 0.0;
    var ao = 0.0;
    var spec = 0.0;
    var total = 0.0;
    var wetness = 0.0;
    let dist = length(view.world_position.xyz - in.world_position.xyz);
    var best_w = 0.0;
    var best_i = 0u;
    let count = min(terrain.count, MAX_ALLOCS);
    let slices = (count + 3u) / 4u;
    for (var s = 0u; s < slices; s++) {
        let w4 = textureSampleLevel(weights, weights_sampler, wuv, i32(s), 0.0);
        for (var c = 0u; c < 4u; c++) {
            let i = s * 4u + c;
            if (i >= count) {
                break;
            }
            var w = w4[c];
            if (w < 0.004) {
                continue;
            }
            let lay = terrain.layer[i];
            let l2 = terrain.layer2[i];
            let p = terrain.params[i];
            if ((l2.w & LF_IGNORED) != 0u) {
                if ((l2.w & LF_WETNESS) != 0u) {
                    wetness = max(wetness, w);
                }
                continue;
            }
            if ((l2.w & (LF_BLEND_A | LF_BLEND_B)) != 0u) {
                // HL's MF_OL_MossLeavesBlend_A: BlendMaterialAttributes(A, B, CheapContrast(noise +
                // offset, contrast)); the noise is an sRGB colour texture read linear.
                let fd = terrain.fades[i];
                let mt = fd.z;
                let raw = textureSampleGrad(layer_masks, layer_sampler, wp * mt, i32(lay.z >> 16u), ddx_wp * mt, ddy_wp * mt).r;
                let m = cheap_contrast(pow(max(raw, 0.0), 2.2) + terrain.tint[i].w, fd.w);
                w = select(w * (1.0 - m), w * m, (l2.w & LF_BLEND_B) != 0u);
                if (w < 0.004) {
                    continue;
                }
            }
            if (w > best_w) {
                best_w = w;
                best_i = lay.z & 0xffffu;
            }
            if ((l2.w & LF_SHADED) != 0u) {
                let p2 = terrain.params2[i];
                let fd = terrain.fades[i];
                var a_mid = 0.0;
                if ((l2.w & LF_MID) != 0u) {
                    if (fd.x > 0.0) {
                        a_mid = clamp(pow(dist / fd.x, 2.0), 0.0, 1.0);
                    } else {
                        a_mid = clamp(pow(dist / terrain.global.x, terrain.global.y), 0.0, 1.0);
                    }
                }
                var a_far = 0.0;
                if ((l2.w & LF_FAR) != 0u) {
                    a_far = clamp(pow(dist / max(fd.y, 1.0), 2.0), 0.0, 1.0);
                }
                let uv0 = (l2.w & LF_MASK_UV0) != 0u;
                let far_m = select(lay.w, l2.z, l2.z != NO_TEX);
                let far_n = select(lay.y, l2.y, l2.y != NO_TEX);
                let k_near = (1.0 - a_mid) * (1.0 - a_far);
                let k_mid = a_mid * (1.0 - a_far);
                var c = vec3<f32>(0.0);
                var nn = vec2<f32>(0.0);
                var mk = vec4<f32>(0.0);
                if (k_near > 0.001) {
                    let t = tier(wp, ddx_wp, ddy_wp, p.x, select(p.x, 1.0, uv0), lay.x, lay.y, lay.w, p.y);
                    c += t.color * k_near;
                    nn += t.n * k_near;
                    mk += t.mask * k_near;
                }
                if (k_mid > 0.001) {
                    let ml = (l2.w & LF_MID_LOW) != 0u;
                    let t = tier(wp, ddx_wp, ddy_wp, p2.x, select(p2.x, 1.0, uv0), select(lay.x, l2.x, ml), select(lay.y, far_n, ml), lay.w, p2.y);
                    c += t.color * k_mid;
                    nn += t.n * k_mid;
                    mk += t.mask * k_mid;
                }
                if (a_far > 0.001) {
                    let t = tier(wp, ddx_wp, ddy_wp, p2.z, select(p2.z, 1.0, uv0), l2.x, far_n, far_m, p2.w);
                    c += t.color * a_far;
                    nn += t.n * a_far;
                    mk += t.mask * a_far;
                }
                let h = mk.a;
                var we = w;
                if ((l2.w & LF_HEIGHT_BLEND) != 0u) {
                    we = clamp(mix(-1.0, 1.0, w) + h, 0.0001, 1.0);
                }
                let nz = sqrt(max(0.0, 1.0 - dot(nn, nn)));
                var tc = c * terrain.tint[i].rgb;
                if ((l2.w & LF_DIRT_ADJUST) != 0u) {
                    tc = dirt_adjust(c, fd.z, terrain.tint[i].rgb);
                }
                albedo += min(tc, vec3<f32>(1.0)) * we;
                nts += vec3<f32>(nn, nz) * we;
                rough += clamp(mk.g * p.z, 0.0, 1.0) * we;
                ao += mk.b * we;
                spec += mix(0.5, h, p.w) * we;
                total += we;
                continue;
            }
            let uv = wp * p.x;
            let gx = ddx_wp * p.x;
            let gy = ddy_wp * p.x;
            var d = vec3<f32>(0.35, 0.35, 0.3);
            if (lay.x != NO_TEX) {
                d = textureSampleGrad(layer_diffuse, layer_sampler, uv, i32(lay.x), gx, gy).rgb;
            }
            d = min(d * terrain.tint[i].rgb, vec3<f32>(1.0));
            var n = vec3<f32>(0.0, 0.0, 1.0);
            if (lay.y != NO_TEX) {
                let t = textureSampleGrad(layer_normals, layer_sampler, uv, i32(lay.y), gx, gy).rg * 2.0 - 1.0;
                let tt = t * p.y;
                n = vec3<f32>(tt, sqrt(max(0.0, 1.0 - dot(t, t))));
            }
            albedo += d * w;
            nts += n * w;
            rough += p.z * w;
            ao += w;
            // The plain splat keeps material::base()'s reflectance 0.35 (s = 2 × 0.35²).
            spec += 0.245 * w;
            total += w;
        }
    }
    if (total > 0.0) {
        albedo /= total;
        rough /= total;
        ao /= total;
        spec /= total;
        nts = normalize(nts);
    } else {
        albedo = vec3<f32>(0.25, 0.3, 0.18);
        rough = 0.9;
        ao = 1.0;
        spec = 0.245;
        nts = vec3<f32>(0.0, 0.0, 1.0);
    }

    // HL's path ribbons (its RVT pass): their colour over the paint layers, trodden flat.
    if (dist < PATH_FADE_M) {
        let pc = textureSample(path_tex, path_sampler, wp / (PATH_N * PATH_CELL_M));
        let pf = pc.a * (1.0 - smoothstep(PATH_FADE_M - 60.0, PATH_FADE_M, dist));
        if (pf > 0.001) {
            albedo = mix(albedo, pc.rgb, pf);
            nts = normalize(mix(nts, vec3<f32>(0.0, 0.0, 1.0), pf * 0.7));
            rough = mix(rough, 0.9, pf * 0.5);
        }
    }

    if (wetness > 0.004) {
        landscape_wetness(wetness, n_geo, spec, &albedo, &rough, &nts);
    }

    // Tangent frame of a heightfield: U along world +X, V along world +Z, projected onto the surface.
    let t_axis = normalize(vec3<f32>(1.0, 0.0, 0.0) - n_geo * n_geo.x);
    let b_axis = normalize(vec3<f32>(0.0, 0.0, 1.0) - n_geo * n_geo.z);
    let n_shade = normalize(t_axis * nts.x + b_axis * nts.y + n_geo * nts.z);

#ifndef PREPASS_PIPELINE
    // atmos: wetness (HL's rain decal multipliers, render/rainocc/wetness.rs; main pass only: the
    // prepass view layout has no bindings 40 / 41)
    {
        let wet = openhl_wetness(in.world_position.xyz, n_shade);
        albedo *= wet.x;
        rough *= wet.y;
    }
#endif

    if (terrain.debug == 1u) {
        albedo = hash_color(best_i + 1u) * (0.4 + 0.6 * best_w);
    } else if (terrain.debug == 2u) {
        albedo = n_shade * 0.5 + 0.5;
    } else if (terrain.debug == 3u) {
        // stride 1 red, 2 orange, 3 yellow, 6 green, 9 blue, 18 magenta
        switch terrain.lod {
            case 1u: { albedo = vec3<f32>(0.8, 0.05, 0.05); }
            case 2u: { albedo = vec3<f32>(0.8, 0.35, 0.02); }
            case 3u: { albedo = vec3<f32>(0.7, 0.7, 0.05); }
            case 6u: { albedo = vec3<f32>(0.05, 0.6, 0.1); }
            case 9u: { albedo = vec3<f32>(0.05, 0.15, 0.8); }
            default: { albedo = vec3<f32>(0.6, 0.05, 0.6); }
        }
        albedo *= 0.55 + 0.45 * max(dot(n_geo, normalize(vec3<f32>(0.4, 0.8, 0.3))), 0.0);
    }

    pbr_input.material.base_color = vec4<f32>(albedo, 1.0);
    pbr_input.material.perceptual_roughness = clamp(rough, 0.089, 1.0);
    pbr_input.material.metallic = 0.0;
    // UE Specular s → Bevy reflectance sqrt(0.5 s) (F0 = 0.08 s = 0.16 r²); AO with Bevy's min(AO, SSAO).
    pbr_input.material.reflectance = vec3<f32>(sqrt(0.5 * clamp(spec, 0.0, 1.0)));
    pbr_input.diffuse_occlusion = min(pbr_input.diffuse_occlusion, vec3<f32>(clamp(ao, 0.0, 1.0)));
    pbr_input.N = n_shade;
    pbr_input.material.base_color = alpha_discard(pbr_input.material, pbr_input.material.base_color);

#ifdef PREPASS_PIPELINE
    let out = deferred_output(in, pbr_input);
#else
    var out: FragmentOutput;
    if (terrain.debug != 0u) {
        out.color = vec4<f32>(albedo, 1.0);
    } else {
        out.color = apply_pbr_lighting(pbr_input);
        // Beyond the shadowed sun's last cascade, take the heightfield-occluded share of its
        // diffuse term away.
        let sun = hs_sun_fade(in.world_position.xyz);
        if (sun.w > 0.0 && dot(n_shade, sun.xyz) > 0.0) {
            let vis = hs_visibility(in.world_position.xyz, sun.xyz);
            var loss = vec3<f32>(0.0);
            if (HS_SUN_MATCH) {
                loss = hs_sun_loss_pbr(pbr_input, vis, sun);
            } else {
                loss = hs_sun_loss(albedo, n_shade, vis, sun);
            }
            out.color = vec4<f32>(max(out.color.rgb - loss, vec3<f32>(0.0)), out.color.a);
        }
        out.color = main_pass_post_lighting_processing(pbr_input, out.color);
    }
#endif
    return out;
}
