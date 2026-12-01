#define_import_path openhl::wetness_view

// HL's rain-wet surfaces for a lit surface point (render/rainocc/wetness.rs): reads the vendored
// mesh view bindings 40 (parameters + cover map) and 41 (HL's VFX_T_NoiseTiled_1_D) and returns
// (albedo multiplier, roughness multiplier). Main pass only: the prepass layouts don't bind 40 / 41,
// so callers in a shader that also builds a prepass variant keep the call under
// `#ifndef PREPASS_PIPELINE`. Dry weather costs one uniform branch.

#import bevy_pbr::mesh_view_bindings::{view, openhl_weather, openhl_weather_noise}
#import openhl::wetness::{WetParams, wet_multipliers, wet_rain_mask, wet_noise_uv1, wet_noise_uv2}

fn wet_params() -> WetParams {
    var w: WetParams;
    w.cov = openhl_weather.params[0];
    w.color = openhl_weather.params[1];
    w.rough = openhl_weather.params[2];
    w.edge = openhl_weather.params[3];
    w.noise = openhl_weather.params[4];
    w.map = openhl_weather.params[5];
    return w;
}

fn wet_wrap(i: vec2<i32>, dim: vec2<i32>) -> vec2<i32> {
    return ((i % dim) + dim) % dim;
}

// The noise's R, bilinear with repeat (UE's wrap sampler), at the mip whose texels match
// `footprint` (UV per pixel). textureLoad only: no sampler is bound.
fn wet_noise(uv: vec2<f32>, footprint: f32) -> f32 {
    let levels = i32(textureNumLevels(openhl_weather_noise));
    let size0 = f32(textureDimensions(openhl_weather_noise, 0).x);
    let lod = clamp(i32(round(log2(max(footprint * size0, 1.0)))), 0, levels - 1);
    let dim = vec2<i32>(textureDimensions(openhl_weather_noise, lod));
    let p = uv * vec2<f32>(dim) - 0.5;
    let i = vec2<i32>(floor(p));
    let f = p - floor(p);
    let r00 = textureLoad(openhl_weather_noise, wet_wrap(i, dim), lod).r;
    let r10 = textureLoad(openhl_weather_noise, wet_wrap(i + vec2<i32>(1, 0), dim), lod).r;
    let r01 = textureLoad(openhl_weather_noise, wet_wrap(i + vec2<i32>(0, 1), dim), lod).r;
    let r11 = textureLoad(openhl_weather_noise, wet_wrap(i + vec2<i32>(1, 1), dim), lod).r;
    return mix(mix(r00, r10, f.x), mix(r01, r11, f.x), f.y);
}

// Cover top y of cell `c` (open sky / outside the map: very low, rain mask 1).
fn wet_cover(w: WetParams, c: vec2<i32>) -> f32 {
    let n = i32(w.map.w);
    if c.x < 0 || c.y < 0 || c.x >= n || c.y >= n {
        return -60000.0;
    }
    let idx = u32(c.y * n + c.x);
    let h = unpack2x16float(openhl_weather.cover[idx / 8u][(idx / 2u) % 4u]);
    return select(h.x, h.y, (idx & 1u) == 1u);
}

// HL's rain mask from the cover map, bilinear over the four nearest cells (HL's top-down height
// map is filtered too).
fn wet_mask(w: WetParams, wp: vec3<f32>) -> f32 {
    let p = (wp.xz - w.map.xy) / max(w.map.z, 1e-3) - 0.5;
    let i = vec2<i32>(floor(p));
    let f = p - floor(p);
    let m00 = wet_rain_mask(w, wp.y, wet_cover(w, i));
    let m10 = wet_rain_mask(w, wp.y, wet_cover(w, i + vec2<i32>(1, 0)));
    let m01 = wet_rain_mask(w, wp.y, wet_cover(w, i + vec2<i32>(0, 1)));
    let m11 = wet_rain_mask(w, wp.y, wet_cover(w, i + vec2<i32>(1, 1)));
    return mix(mix(m00, m10, f.x), mix(m01, m11, f.x), f.y);
}

// (albedo ×, roughness ×) at world position `wp` with shading normal `n` (world, Y up).
fn openhl_wetness(wp: vec3<f32>, n: vec3<f32>) -> vec2<f32> {
    if openhl_weather.params[0].x <= 0.0 {
        return vec2<f32>(1.0);
    }
    let w = wet_params();
    let rm = wet_mask(w, wp);
    // Pixel footprint (m) from the projection: no derivatives, so callers need no uniform flow.
    let d = distance(view.world_position.xyz, wp);
    let px = 2.0 * d / max(view.clip_from_view[1][1] * view.viewport.w, 1e-3);
    let n1 = wet_noise(wet_noise_uv1(w, wp), px * w.noise.x);
    let n2 = wet_noise(wet_noise_uv2(w, wp), px * w.noise.y);
    return wet_multipliers(w, wp, n, view.world_position.xyz, rm, n1, n2);
}
