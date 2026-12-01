// OpenHL water surface (crates/client/src/water/material.rs).
//
// Extends StandardMaterial (premultiplied alpha): Bevy's sun, shadows and sky
// environment map light it; this shader supplies HL's lake inputs:
// - data texture (per body, world XZ): R = sqrt(depth / depth_scale), G = signed
//   coast distance (0.5 + d / (2 * range)), used for the lake mask, depth
//   fallback and wave coast falloff;
// - shading normal = Gerstner waves (analytic, LOD 0 only) + two scrolling
//   detail normal samples + one large "macro" sample, faded by distance like
//   HL's material (soften / flatten bands);
// - body colour: single-scatter albedo sigma_s / sigma_t lit by Bevy's diffuse
//   lighting, opacity 1 - exp(-sigma_t * path) where the path through the water
//   comes from the depth prepass (else the baked depth), soft shoreline fade;
// - specular: Bevy's PBR (Fresnel f0 ~ 0.02, sky reflections, sun glint) with
//   the full shading normal, not attenuated by the water's opacity;
// - fog: Bevy draws the atmosphere's aerial perspective over opaque pixels only
//   (before transparents), so the water applies HL's height fog itself:
//   analytic exponential height fog transmittance, in-scatter = the sky
//   environment map at the horizon in the view direction.

#import bevy_pbr::{
    pbr_fragment::pbr_input_from_standard_material,
    forward_io::{VertexOutput, FragmentOutput},
    pbr_functions::{apply_pbr_lighting, main_pass_post_lighting_processing},
    mesh_view_bindings as vb,
    view_transformations::{frag_coord_to_ndc, position_ndc_to_world},
}
#ifdef DEPTH_PREPASS
#import bevy_pbr::prepass_utils::prepass_depth
#endif

const MAX_WAVES: u32 = 16u;

struct WaterParams {
    // x, y = data min (world x, z), z = data size (m), w = surface y
    data: vec4<f32>,
    // rgb = absorption (1/m), w = depth scale (m)
    absorption: vec4<f32>,
    // rgb = scattering (1/m), w = coast range (m)
    scattering: vec4<f32>,
    // rgb = foam colour, w = shore foam strength
    foam: vec4<f32>,
    // tile (m), intensity, speed (m/s), flatten amount
    detail: vec4<f32>,
    detail_dist: vec4<f32>,
    // tile (m), intensity, speed (m/s), enabled
    large: vec4<f32>,
    wave_dist: vec4<f32>,
    // wave normal strength, wave flatten amount, coast falloff (m), LOD
    misc: vec4<f32>,
    // fog extinction at base (1/m), fog base y, scale height (m), constant extinction (1/m)
    fog: vec4<f32>,
    // reflectance, shore fade depth (m), coast discard margin (m), debug view
    surface: vec4<f32>,
    // x = LOD 0 shading (waves, shore foam) fade end (m), y = detail normal fade end (m); each starts at 0.7x
    lod_fade: vec4<f32>,
    waves: array<vec4<f32>, 16>,
    waves2: array<vec4<f32>, 16>,
    // HL's absorption / scattering (1/m) over the depth mask (data R), 8 samples
    abs_curve: array<vec4<f32>, 8>,
    sca_curve: array<vec4<f32>, 8>,
    wave_count: u32,
}

@group(#{MATERIAL_BIND_GROUP}) @binding(100) var<uniform> water: WaterParams;
@group(#{MATERIAL_BIND_GROUP}) @binding(101) var data_tex: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(102) var data_sampler: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(103) var normal_tex: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(104) var normal_sampler: sampler;

fn band(x: f32, start: f32, width: f32) -> f32 {
    return smoothstep(start - 0.5 * width, start + 0.5 * width, x);
}

// Tangent-space xy of the detail normal map (BC5), tiled in world metres.
fn nmap(p: vec2<f32>, tile: f32, dx: vec2<f32>, dy: vec2<f32>) -> vec2<f32> {
    return textureSampleGrad(normal_tex, normal_sampler, p / tile, dx / tile, dy / tile).rg * 2.0 - 1.0;
}

// The camera's environment light is the sky scaled by HL's SkyLight intensity
// (render::sky); a mirror should reflect the sky as seen, so undo that scale.
fn env_to_sky() -> f32 {
#ifdef ENVIRONMENT_MAP
    return 1.0 / max(vb::light_probes.intensity_for_view, 1e-3);
#else
    return 1.0;
#endif
}

// The sky's mirror radiance towards `dir` at `rough` (Bevy's mip pick), unscaled, pre-exposure.
fn sky_reflection(dir: vec3<f32>, rough: f32) -> vec3<f32> {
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

// Sky irradiance at normal `n` from the view's diffuse environment map (Bevy's own sample of it,
// scaled by the view's intensity, pre-exposure), or 0. Never a reflection probe's.
fn sky_irradiance(n: vec3<f32>) -> vec3<f32> {
#ifdef ENVIRONMENT_MAP
    if (vb::light_probes.view_cubemap_index < 0) {
        return vec3<f32>(0.0);
    }
    var d = n;
    d.z = -d.z; // cube maps are left-handed
#ifdef MULTIPLE_LIGHT_PROBES_IN_ARRAY
    let c = textureSampleLevel(vb::diffuse_environment_maps[vb::light_probes.view_cubemap_index], vb::environment_map_sampler, d, 0.0).rgb;
#else
    let c = textureSampleLevel(vb::diffuse_environment_map, vb::environment_map_sampler, d, 0.0).rgb;
#endif
    return c * vb::light_probes.intensity_for_view;
#else
    return vec3<f32>(0.0);
#endif
}

// Sky radiance towards `dir` from the view's environment map (unscaled, pre-exposure), or 0.
fn sky_radiance(dir: vec3<f32>) -> vec3<f32> {
#ifdef ENVIRONMENT_MAP
    if (vb::light_probes.view_cubemap_index < 0) {
        return vec3<f32>(0.0);
    }
    var d = dir;
    d.z = -d.z; // cube maps are left-handed
    let lvl = 0.5 * f32(vb::light_probes.smallest_specular_mip_level_for_view);
#ifdef MULTIPLE_LIGHT_PROBES_IN_ARRAY
    let c = textureSampleLevel(vb::specular_environment_maps[vb::light_probes.view_cubemap_index], vb::environment_map_sampler, d, lvl).rgb;
#else
    let c = textureSampleLevel(vb::specular_environment_map, vb::environment_map_sampler, d, lvl).rgb;
#endif
    return c;
#else
    return vec3<f32>(0.0);
#endif
}

@fragment
fn fragment(in: VertexOutput, @builtin(front_facing) is_front: bool) -> FragmentOutput {
    let wp = in.world_position.xyz;
    let ddx_wp = dpdx(wp.xz);
    let ddy_wp = dpdy(wp.xz);
    let t = vb::globals.time;
    let cam = vb::view.world_position.xyz;
    let dist = distance(cam, wp);
    let lod = u32(water.misc.w + 0.5);
    let debug = u32(water.surface.w + 0.5);
    // What the next LOD drops fades out per pixel by the chunk's switch-back distance, so the
    // per-chunk LOD switch cuts nothing still visible (no lighter 64 m squares at a lake's coast).
    let lod0_f = 1.0 - smoothstep(0.7 * water.lod_fade.x, water.lod_fade.x, dist);
    let lod1_f = 1.0 - smoothstep(0.7 * water.lod_fade.y, water.lod_fade.y, dist);
    // Before any discard: it may sample textures with implicit derivatives.
    var pbr_input = pbr_input_from_standard_material(in, is_front);
    let V = pbr_input.V;

    // ---- lake data: mask, baked depth, coast distance
    let duv = (wp.xz - water.data.xy) / water.data.z;
    if (any(duv < vec2<f32>(0.0)) || any(duv > vec2<f32>(1.0))) {
        discard;
    }
    let d = textureSampleLevel(data_tex, data_sampler, duv, 0.0);
    let baked_depth = water.absorption.w * d.r * d.r;
    let coast = (d.g - 0.5) * 2.0 * water.scattering.w;
    if (coast < -water.surface.z) {
        discard;
    }

    // ---- water column under this pixel: depth prepass if present, else baked
    var path = baked_depth / max(abs(V.y), 0.05);
    var vdepth = baked_depth;
#ifdef DEPTH_PREPASS
    let z = prepass_depth(in.position, 0u);
    if (z > 0.0) {
        let sp = position_ndc_to_world(frag_coord_to_ndc(vec4<f32>(in.position.xy, z, 1.0)));
        path = distance(sp, wp);
        vdepth = max(water.data.w - sp.y, 0.0);
    }
#endif

    // ---- shading normal (perturbation in world xz)
    var pert = vec2<f32>(0.0);
    let foot = max(length(ddx_wp), length(ddy_wp)); // metres per pixel
    if (lod == 0u && water.wave_count > 0u) {
        let wd = water.wave_dist;
        let fade = (1.0 - 0.5 * band(dist, wd.x, wd.y)) * (1.0 - water.misc.y * band(dist, wd.z, wd.w));
        let coast_f = smoothstep(0.0, water.misc.z, coast);
        var slope = vec2<f32>(0.0);
        for (var i = 0u; i < min(water.wave_count, MAX_WAVES); i++) {
            let w = water.waves[i];
            let w2 = water.waves2[i];
            let lambda = 6.2831853 / w.z;
            let aa = smoothstep(2.0 * foot, 6.0 * foot, lambda); // drop waves the pixel grid can't resolve
            let th = w.z * dot(w.xy, wp.xz) - w2.x * t + w2.y;
            slope += w.xy * (w.w * w.z * cos(th) * aa);
        }
        pert -= slope * water.misc.x * fade * coast_f * lod0_f;
    }
    var n1 = vec2<f32>(0.0);
    var n2 = vec2<f32>(0.0);
    let dd = water.detail_dist;
    let dn_int = water.detail.y * (1.0 - 0.5 * band(dist, dd.x, dd.y)) * (1.0 - water.detail.w * band(dist, dd.z, dd.w)) * lod1_f;
    if (dn_int > 0.0) {
        let tile = water.detail.x;
        let s = water.detail.z * t;
        n1 = nmap(wp.xz + vec2<f32>(0.6, 0.8) * s, tile, ddx_wp, ddy_wp);
        // second layer: rotated ~37 deg, scaled, drifting the other way
        let r = mat2x2<f32>(0.8, 0.6, -0.6, 0.8);
        n2 = nmap(r * wp.xz + vec2<f32>(-0.7, 0.35) * s, tile * 1.37, r * ddx_wp, r * ddy_wp);
        pert += (n1 + n2) * 0.5 * dn_int;
    }
    if (water.large.w > 0.5 && water.large.y > 0.0) {
        let s = water.large.z * t;
        pert += nmap(wp.xz + vec2<f32>(0.3, -0.95) * s, water.large.x, ddx_wp, ddy_wp) * water.large.y;
    }
    let N = normalize(vec3<f32>(pert.x, 1.0, pert.y));
    pbr_input.N = N;
    pbr_input.material.metallic = 0.0;

    // ---- lighting: specular (Fresnel, sky, sun) and white-Lambert irradiance
    var spec_in = pbr_input;
    spec_in.material.base_color = vec4<f32>(0.0, 0.0, 0.0, 1.0);
    spec_in.material.reflectance = vec3<f32>(water.surface.x);
    // The environment reflection is the sky's, taken here rather than through Bevy's reflection
    // probes: a mirror inside one of HL's box captures (baked for the castle and boathouse, raw
    // brightness for roughness < 0.1) showed that dark cube as a flat, ripple-less box with hard
    // edges on the Black Lake (trailer f10, render lead v24). HL's water gets the scene from SSR.
    // `OPENHL_WATER_PROBES=1` = the old probe path.
#ifdef OPENHL_WATER_PROBES
    spec_in.specular_occlusion *= env_to_sky();
    var spec = apply_pbr_lighting(spec_in).rgb;
#else
    spec_in.specular_occlusion = 0.0;
    var spec = apply_pbr_lighting(spec_in).rgb;
    let nv = clamp(dot(N, V), 0.0, 1.0);
    let f0 = 0.16 * water.surface.x * water.surface.x;
    let fres = f0 + (1.0 - f0) * pow(1.0 - nv, 5.0);
    var rdir = reflect(-V, N);
    rdir.y = max(rdir.y, 0.02);
    spec += fres * sky_reflection(normalize(rdir), pbr_input.material.perceptual_roughness) * vb::view.exposure * pbr_input.specular_occlusion;
#endif
    var diff_in = pbr_input;
    diff_in.material.base_color = vec4<f32>(1.0);
    diff_in.material.reflectance = vec3<f32>(0.0);
    diff_in.N = normalize(mix(vec3<f32>(0.0, 1.0, 0.0), N, 0.3));
#ifdef OPENHL_WATER_PROBE_DIFFUSE
    let E = apply_pbr_lighting(diff_in).rgb;
#else
    // The ambient term comes from the sky only. Bevy's environment diffuse takes, inside one of
    // HL's box reflection captures, that probe's irradiance instead of the sky's: the castle's
    // and the boathouse's boxes cross the Black Lake, and the water's body colour (E x albedo)
    // showed them as lighter axis-aligned rectangles on the lake at the cliff base at night
    // (RC54b/RC55b 23:30 vista). HL's water takes its ambient from the sky.
    // `OPENHL_WATER_PROBE_DIFFUSE=1` = the probe path.
    diff_in.diffuse_occlusion = vec3<f32>(0.0);
    let E = apply_pbr_lighting(diff_in).rgb + sky_irradiance(diff_in.N) * pbr_input.diffuse_occlusion * vb::view.exposure;
#endif

    // ---- water body (premultiplied): HL's coefficients at this texel's depth mask
    let ci = clamp(d.r, 0.0, 1.0) * 7.0;
    let c0 = u32(floor(ci));
    let c1 = min(c0 + 1u, 7u);
    let cf = ci - f32(c0);
    let sig_s = mix(water.sca_curve[c0].rgb, water.sca_curve[c1].rgb, cf);
    let sig_t = mix(water.abs_curve[c0].rgb, water.abs_curve[c1].rgb, cf) + sig_s;
    let albedo = sig_s / max(sig_t, vec3<f32>(1e-4));
    let T = exp(-sig_t * path);
    var body = E * albedo * (1.0 - T);
    var alpha = 1.0 - (T.r + T.g + T.b) / 3.0;

    if (water.foam.w > 0.0 && lod == 0u) {
        let noise = clamp(0.5 + 2.0 * (n1.x * n2.y - n1.y * n2.x), 0.0, 1.0);
        let fa = water.foam.w * (1.0 - smoothstep(0.02, 0.5, vdepth)) * noise * lod0_f;
        body = mix(body, E * water.foam.rgb * 0.6, fa);
        alpha = mix(alpha, 1.0, fa);
    }

    // soft shoreline
    let shore = smoothstep(0.0, water.surface.y, vdepth);
    body *= shore;
    alpha *= shore;
    spec *= shore;
    var rgb = body + spec;

    // ---- fog (analytic exponential height fog + constant sky extinction)
    let H = max(water.fog.z, 1.0);
    let yc = cam.y - water.fog.y;
    let yp = wp.y - water.fog.y;
    let dy = yp - yc;
    var od: f32;
    if (abs(dy) < 0.01) {
        od = water.fog.x * exp(-yc / H) * dist;
    } else {
        od = water.fog.x * H * (exp(-yc / H) - exp(-yp / H)) * dist / dy;
    }
    od += water.fog.w * dist;
    let Tf = exp(-max(od, 0.0));
    let ray = -V;
    let F = sky_radiance(normalize(vec3<f32>(ray.x, 0.03, ray.z))) * vb::view.exposure;
    rgb = rgb * Tf + F * (1.0 - Tf) * alpha;

    if (debug == 1u) {
        rgb = vec3<f32>(clamp(vdepth / 10.0, 0.0, 1.0), clamp(path / 30.0, 0.0, 1.0), 0.2);
        alpha = 1.0;
    } else if (debug == 2u) {
        rgb = N * 0.5 + 0.5;
        alpha = 1.0;
    } else if (debug == 3u) {
        rgb = select(vec3<f32>(0.8, 0.2, 0.1), vec3<f32>(0.1, 0.3, 0.9), coast > 0.0) * (0.3 + 0.7 * fract(coast / 8.0));
        alpha = 1.0;
    } else if (debug == 4u) {
        rgb = select(select(vec3<f32>(0.1, 0.2, 0.9), vec3<f32>(0.1, 0.8, 0.2), lod == 1u), vec3<f32>(0.9, 0.2, 0.1), lod == 0u);
        alpha = 1.0;
    }

    var out: FragmentOutput;
    out.color = main_pass_post_lighting_processing(pbr_input, vec4<f32>(rgb, alpha));
    return out;
}
