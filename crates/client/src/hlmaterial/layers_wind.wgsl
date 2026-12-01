// OpenHL layers (crates/client/src/hlmaterial/layers.rs): the vertex-stage helpers both layers
// vertex shaders share — the material's parameters and HL's wind sway for the TwoSidedFoliage
// twins that take over swaying foliage from objects::wind (FOLIAGE mode with F_WIND).
//
// `layers_wind_offset` is objects/wind_lib.wgsl's `wind_offset` with the parameters passed in
// (that module keeps them in a private it fills from its own bindings, which this material
// doesn't have). Keep the two in sync: the same displacement must come out for the same params.
#define_import_path openhl::layers_wind

#import bevy_pbr::mesh_bindings::mesh

struct LayersParams {
    mode: u32,
    flags: u32,
    tex: u32,
    gain: f32,
    v: array<vec4<f32>, 16>,
}

#ifdef BINDLESS
// Field names never end in a digit: naga renames such identifiers (`t0` -> `t0_`), which naga_oil
// rejects in composable modules ("identifiers must not require substitution", ui-3 B).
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
#endif

// layers.rs F_WIND: v14 = WindParams.a, v15 = WindParams.b.
const F_WIND: u32 = 2097152u;

fn layers_params(instance_index: u32) -> LayersParams {
#ifdef BINDLESS
    let slot = mesh[instance_index].material_and_lightmap_bind_group_slot & 0xffffu;
    return layers_array[layers_indices[slot].params];
#else
    return layers_uniform;
#endif
}

fn layers_hash13(p: vec3<f32>) -> f32 {
    var q = fract(p * 0.1031);
    q += dot(q, q.zyx + 31.32);
    return fract((q.x + q.y) * q.z);
}

// World-space offset of a vertex at `world` (mesh origin `pivot`, first UV `uv`) at time `t`, for
// the wind parameters `a` (kind, intensity, speed, weight) and `b` (dir x, dir z, amplitude, height ref).
fn layers_wind_offset(world: vec3<f32>, pivot: vec3<f32>, uv: vec2<f32>, t: f32, a: vec4<f32>, b: vec4<f32>) -> vec3<f32> {
    let kind = u32(a.x + 0.5);
    let speed = max(a.z, 0.05);
    let dir = normalize(vec3<f32>(b.x, 0.0, b.y));
    let amp = b.z;
    let gust = 0.55 + 0.45 * sin(t * speed * 1.7 - dot(world.xz, dir.xz) * 0.12);
    let seed = layers_hash13(floor(pivot * 4.0)) * 6.2831;
    if kind == 0u {
        let h = clamp((world.y - pivot.y) / max(b.w, 0.05), 0.0, 1.5);
        let w = h * h;
        let sway = 0.35 + 0.65 * sin(t * speed * 5.0 + seed + dot(world.xz, dir.xz) * 0.6);
        let flutter = sin(t * speed * 17.0 + dot(world, vec3<f32>(3.1, 1.7, 2.3))) * 0.15;
        return (dir * (sway + flutter) * gust + vec3<f32>(0.0, -0.25 * abs(sway), 0.0)) * amp * w;
    }
    if kind == 4u {
        // Trees / shrubs: objects/wind_lib.wgsl's kind 4, verbatim (leaves and bark must match).
        let hn = clamp((world.y - pivot.y) / max(b.w, 0.3), 0.0, 1.3);
        let w = pow(hn, 1.0 + max(a.w, 0.0));
        let tg = 0.55 + 0.45 * sin(t * speed * 0.37 - dot(pivot.xz, dir.xz) * 0.05);
        let sway = 0.5 + 0.3 * sin(t * speed + seed) + 0.2 * sin(t * speed * 2.31 + seed * 1.7);
        let side = normalize(cross(vec3<f32>(0.0, 1.0, 0.0), dir) + vec3<f32>(1e-4));
        var off = (dir * sway * tg + side * 0.2 * sin(t * speed * 0.83 + seed * 2.3)) * amp * w;
        let f = sin(t * speed * 9.0 + layers_hash13(floor(world * 6.0)) * 6.2831) * a.y * tg * smoothstep(0.15, 0.5, hn);
        off += vec3<f32>(dir.x * f, f * 0.6, dir.z * f);
        return off;
    }
    if kind == 3u {
        let w = pow(clamp(uv.y, 0.0, 1.0), 1.3);
        let ripple = sin(t * speed * 6.0 - uv.y * 7.0 + uv.x * 2.5 + seed);
        let billow = 0.5 + 0.5 * sin(t * speed * 2.3 + seed);
        let side = normalize(cross(vec3<f32>(0.0, 1.0, 0.0), dir) + vec3<f32>(1e-4));
        return (dir * (0.6 * billow + 0.4 * ripple) * gust + side * ripple * 0.25) * amp * w;
    }
    let f = sin(t * speed * 11.0 + layers_hash13(floor(world * 8.0)) * 6.2831) * gust;
    return (dir * f + vec3<f32>(0.0, f * 0.5, 0.0)) * amp;
}

// The sway for this draw at time `t` (zero unless the material carries wind).
fn layers_sway(instance_index: u32, world: vec3<f32>, pivot: vec3<f32>, uv: vec2<f32>, t: f32) -> vec3<f32> {
    let p = layers_params(instance_index);
    if (p.flags & F_WIND) == 0u {
        return vec3<f32>(0.0);
    }
    return layers_wind_offset(world, pivot, uv, t, p.v[14], p.v[15]);
}
