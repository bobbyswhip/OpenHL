// OpenHL wind sway (crates/client/src/objects/wind.rs): the displacement shared by
// the main-pass and prepass vertex shaders, so depth, shadows and motion vectors match.
#define_import_path openhl::wind

#import bevy_pbr::mesh_bindings::mesh

struct WindParams {
    // kind (0 grass, 1 simple/ivy, 2 leaves, 3 cloth), intensity, speed, weight
    a: vec4<f32>,
    // wind dir x, wind dir z, amplitude (m), height reference (m)
    b: vec4<f32>,
#ifdef OPENHL_GRASS_VT
    // rc90 light (terrain/grass.rs `GrassParams`, grass pipelines only): the terrain blend,
    // c = Distance_Near, Distance_Far (m), Z_Offset_Near, Z_Offset_Far; d = Z_Contrast,
    // Value_Blend_Offset, Value_Blend_Range (m), on (1)
    c: vec4<f32>,
    d: vec4<f32>,
#endif
}

// Bindless (docs/design/render-performance.md): every wind material sits in the shared
// StandardMaterial slabs, so foliage multi-draws in a few batch sets instead of one per
// material. `wind_load` fetches this draw's parameters into `wind`.
#ifdef BINDLESS
struct WindIndices {
    material: u32,
#ifdef OPENHL_GRASS_VT
    // rc90 light: terrain/vt.rs HEIGHT / ALBEDO (GrassExt bindings 51..54)
    tvh: u32, svh: u32, tva: u32, sva: u32,
#endif
}
@group(#{MATERIAL_BIND_GROUP}) @binding(100) var<storage> wind_indices: array<WindIndices>;
@group(#{MATERIAL_BIND_GROUP}) @binding(101) var<storage> wind_array: array<WindParams>;
#else
@group(#{MATERIAL_BIND_GROUP}) @binding(50) var<uniform> wind_uniform: WindParams;
#ifdef OPENHL_GRASS_VT
@group(#{MATERIAL_BIND_GROUP}) @binding(51) var grass_vt_height: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(52) var grass_vt_height_sampler: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(53) var grass_vt_albedo: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(54) var grass_vt_albedo_sampler: sampler;
#endif
#endif

var<private> wind: WindParams;

#ifdef OPENHL_GRASS_VT
#ifdef BINDLESS
#import bevy_render::bindless::{bindless_samplers_filtering, bindless_textures_2d}
#endif
// rc90 light: the terrain-blend stand-in (terrain/vt.rs, as layers.wgsl `vt_sample`) at world XZ
// `p`: x = ground height (m; < -9000 = none), yzw = ground colour.
fn grass_vt_sample(instance_index: u32, p: vec2<f32>) -> vec4<f32> {
    let uv = p / (1024.0 * 2.0);
#ifdef BINDLESS
    let slot = mesh[instance_index].material_and_lightmap_bind_group_slot & 0xffffu;
    let x = wind_indices[slot];
    let h = textureSampleLevel(bindless_textures_2d[x.tvh], bindless_samplers_filtering[x.svh], uv, 0.0).rg;
    let c = textureSampleLevel(bindless_textures_2d[x.tva], bindless_samplers_filtering[x.sva], uv, 0.0).rgb;
#else
    let h = textureSampleLevel(grass_vt_height, grass_vt_height_sampler, uv, 0.0).rg;
    let c = textureSampleLevel(grass_vt_albedo, grass_vt_albedo_sampler, uv, 0.0).rgb;
#endif
    return vec4<f32>(h.r + h.g, c);
}
#endif

fn wind_load(instance_index: u32) {
#ifdef BINDLESS
    let slot = mesh[instance_index].material_and_lightmap_bind_group_slot & 0xffffu;
    wind = wind_array[wind_indices[slot].material];
#else
    wind = wind_uniform;
#endif
}

fn hash13(p: vec3<f32>) -> f32 {
    var q = fract(p * 0.1031);
    q += dot(q, q.zyx + 31.32);
    return fract((q.x + q.y) * q.z);
}

// World-space offset of a vertex at `world` (mesh origin `pivot`, first UV `uv`) at time `t`.
fn wind_offset(world: vec3<f32>, pivot: vec3<f32>, uv: vec2<f32>, t: f32) -> vec3<f32> {
    let kind = u32(wind.a.x + 0.5);
    let speed = max(wind.a.z, 0.05);
    let dir = normalize(vec3<f32>(wind.b.x, 0.0, wind.b.y));
    let amp = wind.b.z;
    // Gusts: a slow wave travelling along the wind across the world.
    let gust = 0.55 + 0.45 * sin(t * speed * 1.7 - dot(world.xz, dir.xz) * 0.12);
    let seed = hash13(floor(pivot * 4.0)) * 6.2831;
    if kind == 0u {
        // Grass / plants: bend along the wind, quadratic in height above the pivot.
        let h = clamp((world.y - pivot.y) / max(wind.b.w, 0.05), 0.0, 1.5);
        let w = h * h;
        let sway = 0.35 + 0.65 * sin(t * speed * 5.0 + seed + dot(world.xz, dir.xz) * 0.6);
        let flutter = sin(t * speed * 17.0 + dot(world, vec3<f32>(3.1, 1.7, 2.3))) * 0.15;
        return (dir * (sway + flutter) * gust + vec3<f32>(0.0, -0.25 * abs(sway), 0.0)) * amp * w;
    }
    if kind == 4u {
        // Trees / shrubs (HL's MM_Foliage_Master sway set, objects/wind.rs `tree_params`): one bend of
        // the whole plant about its pivot, the same for leaves and bark (phase and gust from the
        // pivot only), (height / Object Height)^(1 + Sway_Exponent); leaves add a flutter (a.y).
        let hn = clamp((world.y - pivot.y) / max(wind.b.w, 0.3), 0.0, 1.3);
        let w = pow(hn, 1.0 + max(wind.a.w, 0.0));
        let tg = 0.55 + 0.45 * sin(t * speed * 0.37 - dot(pivot.xz, dir.xz) * 0.05);
        let sway = 0.5 + 0.3 * sin(t * speed + seed) + 0.2 * sin(t * speed * 2.31 + seed * 1.7);
        let side = normalize(cross(vec3<f32>(0.0, 1.0, 0.0), dir) + vec3<f32>(1e-4));
        var off = (dir * sway * tg + side * 0.2 * sin(t * speed * 0.83 + seed * 2.3)) * amp * w;
        let f = sin(t * speed * 9.0 + hash13(floor(world * 6.0)) * 6.2831) * wind.a.y * tg * smoothstep(0.15, 0.5, hn);
        off += vec3<f32>(dir.x * f, f * 0.6, dir.z * f);
        return off;
    }
    if kind == 3u {
        // Cloth (banners, tarps): hangs from its top edge (UV v = 0); ripples travel down it.
        let w = pow(clamp(uv.y, 0.0, 1.0), 1.3);
        let ripple = sin(t * speed * 6.0 - uv.y * 7.0 + uv.x * 2.5 + seed);
        let billow = 0.5 + 0.5 * sin(t * speed * 2.3 + seed);
        let side = normalize(cross(vec3<f32>(0.0, 1.0, 0.0), dir) + vec3<f32>(1e-4));
        return (dir * (0.6 * billow + 0.4 * ripple) * gust + side * ripple * 0.25) * amp * w;
    }
    // Leaves / ivy: small per-vertex flutter.
    let f = sin(t * speed * 11.0 + hash13(floor(world * 8.0)) * 6.2831) * gust;
    return (dir * f + vec3<f32>(0.0, f * 0.5, 0.0)) * amp;
}
