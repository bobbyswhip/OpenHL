// OpenHL cloud layer: a slab between `base` and `top` (world metres), density from a
// tileable noise texture drifting with the wind, ray-marched from a large plane at
// the slab base. Lit by the day/night cycle's light (sun or moon, `light`/`light_dir`,
// with a short light march for self-shadowing) and a sky ambient term. Output is premultiplied and already
// multiplied by the view exposure (custom materials bypass the PBR exposure).

#import bevy_pbr::{
    forward_io::VertexOutput,
    mesh_view_bindings::{view, globals},
}

struct CloudParams {
    base: f32,
    top: f32,
    coverage: f32,
    density: f32,
    wind: vec2<f32>,
    tile: f32,
    fade: f32,
    ambient: vec4<f32>,
    light_dir: vec4<f32>,
    light: vec4<f32>,
    steps: u32,
    light_steps: u32,
    time: f32,
    // Width of the coverage edge (0.25 by day; softer under the moon, clouds.rs `update_clouds`).
    edge: f32,
    // HL `OutputBlend` (VolumetricClouds.usf `ScatteredLight *= OutputBlend`): radiance only.
    output: f32,
};

@group(#{MATERIAL_BIND_GROUP}) @binding(0) var<uniform> p: CloudParams;
@group(#{MATERIAL_BIND_GROUP}) @binding(1) var noise_tex: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(2) var noise_smp: sampler;

fn cloud_density(pos: vec3<f32>) -> f32 {
    let h = saturate((pos.y - p.base) / (p.top - p.base));
    let uv = (pos.xz + p.wind * p.time) / p.tile;
    // The 2D tile used to be extruded straight up: every cloud was a vertical prism with the same
    // footprint at every height, a flat cut-out card from the side (trailer f10, v24). The shape now
    // leans and the erosion detail drifts with height, so sides bulge and break up in 3D.
    let n = textureSampleLevel(noise_tex, noise_smp, uv + h * vec2(0.011, 0.006), 0.0);
    let detail = textureSampleLevel(noise_tex, noise_smp, uv * 5.3 + vec2(0.37, 0.71) + h * vec2(0.29, -0.21), 0.0).g;
    // Flat-ish bases, rounded tops.
    let profile = saturate(h * 6.0) * saturate((1.0 - h) * 2.0);
    // Coverage threshold with a soft but defined edge, then detail erosion.
    var c = smoothstep(1.0 - p.coverage, 1.0 - p.coverage + p.edge, n.r * profile);
    c -= (1.0 - detail) * 0.35 * (1.0 - 0.5 * h);
    return max(c, 0.0) * p.density;
}

fn hg(cos_t: f32, g: f32) -> f32 {
    let g2 = g * g;
    return (1.0 - g2) / (12.566371 * pow(1.0 + g2 - 2.0 * g * cos_t, 1.5));
}

// Interleaved gradient noise (per pixel, per frame) to hide banding; TAA resolves it.
fn ign(px: vec2<f32>, frame: u32) -> f32 {
    let q = px + 5.588238 * f32(frame % 64u);
    return fract(52.9829189 * fract(dot(q, vec2(0.06711056, 0.00583715))));
}

@fragment
fn fragment(in: VertexOutput) -> @location(0) vec4<f32> {
    let cam = view.world_position;
    let dir = normalize(in.world_position.xyz - cam);
    if (abs(dir.y) < 1e-4) {
        discard;
    }
    let t0 = (p.base - cam.y) / dir.y;
    let t1 = (p.top - cam.y) / dir.y;
    let t_near = max(min(t0, t1), 0.0);
    let t_far = min(max(t0, t1), t_near + 8000.0);
    if (t_far <= t_near) {
        discard;
    }
    let fade = 1.0 - smoothstep(p.fade * 0.4, p.fade, t_near);
    if (fade <= 0.0) {
        discard;
    }

    // The day/night cycle's light (sun, or the moon at night), set per frame.
    var sun_dir = p.light_dir.xyz;
    // Lit from below the horizon: only the sky ambient.
    let sun_col = p.light.rgb * smoothstep(-0.08, 0.02, sun_dir.y);
    sun_dir.y = max(sun_dir.y, 0.02);
    sun_dir = normalize(sun_dir);
    let cos_t = dot(dir, sun_dir);
    // Forward silver lining + some back scatter.
    let phase = mix(hg(cos_t, 0.55), hg(cos_t, -0.25), 0.3);

    let steps = max(p.steps, 1u);
    let dt = (t_far - t_near) / f32(steps);
    let jitter = ign(in.position.xy, globals.frame_count);
    let light_len = (p.top - p.base) * 0.5 / max(sun_dir.y, 0.25);
    let ls = light_len / f32(max(p.light_steps, 1u));

    var transmittance = 1.0;
    var radiance = vec3(0.0);
    for (var i = 0u; i < steps; i++) {
        let pos = cam + dir * (t_near + (f32(i) + jitter) * dt);
        let d = cloud_density(pos);
        if (d <= 0.0) {
            continue;
        }
        var od = 0.0;
        for (var k = 1u; k <= p.light_steps; k++) {
            od += cloud_density(pos + sun_dir * (f32(k) * ls)) * ls;
        }
        // Beer + powder (dark edges facing away from the sun).
        let sun_t = exp(-od) * (1.0 - exp(-2.0 * od - 0.2));
        let h = saturate((pos.y - p.base) / (p.top - p.base));
        let s = sun_col * sun_t * phase * 2.0 + p.ambient.rgb * mix(0.55, 1.0, h);
        let step_t = exp(-d * dt);
        radiance += transmittance * s * (1.0 - step_t);
        transmittance *= step_t;
        if (transmittance < 0.01) {
            break;
        }
    }
    let alpha = (1.0 - transmittance) * fade;
    return vec4(radiance * p.output * fade * view.exposure, alpha);
}
