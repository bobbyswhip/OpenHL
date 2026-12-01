// OpenHL night sky: HL's star catalog, the Milky Way stripe and the moon disk
// (daynight/sky_objects.rs). Drawn in the transparent pass after the atmosphere, at
// the far end of the depth range so only sky pixels show them, added on top of the
// sky (premultiplied, alpha 0). Output is display-referred (not scaled by the view exposure).

#import bevy_pbr::mesh_view_bindings::view

struct NightParams {
    // Celestial (equatorial) → world rotation.
    world_from_celestial: mat4x4<f32>,
    // x = gain (Bevy luminance units, exposure-normalised), y = mode (0 stars, 1 Milky Way,
    // 2 moon), z = moon angular radius (rad), w = has texture.
    params: vec4<f32>,
    // Towards the moon (world).
    moon_dir: vec4<f32>,
};

@group(#{MATERIAL_BIND_GROUP}) @binding(0) var<uniform> p: NightParams;
@group(#{MATERIAL_BIND_GROUP}) @binding(1) var tex: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(2) var smp: sampler;

struct Vertex {
    @location(0) position: vec3<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) color: vec4<f32>,
};

struct VOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
    @location(2) dir: vec3<f32>,
};

// Depth just in front of the (reverse-Z, infinite) far plane: behind all geometry.
const FAR_DEPTH: f32 = 1e-7;
const R: f32 = 1000.0;

@vertex
fn vertex(v: Vertex) -> VOut {
    var o: VOut;
    let mode = p.params.y;
    let cam = view.world_position;
    var dir: vec3<f32>;
    var clip: vec4<f32>;
    if (mode > 1.5) {
        // Moon: a view-facing quad of the disk's angular size.
        dir = normalize(p.moon_dir.xyz);
        let right = normalize(cross(dir, vec3(0.0, 1.0, 0.0) + dir * 1e-4));
        let up = cross(right, dir);
        let h = R * tan(p.params.z);
        clip = view.clip_from_world * vec4(cam + dir * R + (right * v.uv.x + up * v.uv.y) * h, 1.0);
    } else {
        dir = normalize((p.world_from_celestial * vec4(v.position, 0.0)).xyz);
        clip = view.clip_from_world * vec4(cam + dir * R, 1.0);
        if (mode < 0.5) {
            // Stars: a few-pixel sprite around the projected point (size in color.a).
            let px = v.uv * v.color.a * 2.0 / view.viewport.zw;
            clip = vec4(clip.xy + px * clip.w, clip.zw);
        }
    }
    o.clip = vec4(clip.xy, FAR_DEPTH * clip.w, clip.w);
    o.uv = v.uv;
    o.color = v.color;
    o.dir = dir;
    return o;
}

@fragment
fn fragment(i: VOut) -> @location(0) vec4<f32> {
    let mode = p.params.y;
    // Fade into the horizon haze (HL: HorizonFadePower).
    let horizon = smoothstep(-0.01, 0.12, i.dir.y);
    var rgb = vec3(0.0);
    if (mode < 0.5) {
        // Energy of the star spread over its sprite: peak = E / (pixel solid angle · sprite area).
        let s = i.color.a;
        let px_sr = pow(2.0 / (view.clip_from_view[1][1] * view.viewport.w), 2.0);
        let a = exp(-4.0 * dot(i.uv, i.uv));
        rgb = i.color.rgb * a / (px_sr * s * s * 0.785);
    } else if (mode < 1.5) {
        // Milky Way stripe: v fades to the band edges.
        let t = textureSampleLevel(tex, smp, i.uv, 0.0).rgb;
        let edge = smoothstep(0.0, 0.25, i.uv.y) * smoothstep(1.0, 0.75, i.uv.y);
        rgb = t * edge;
    } else {
        let r2 = dot(i.uv, i.uv);
        if (r2 > 1.0) {
            discard;
        }
        if (p.params.w > 0.5) {
            rgb = textureSampleLevel(tex, smp, i.uv * 0.5 + 0.5, 0.0).rgb;
        } else {
            rgb = vec3(0.8 - 0.25 * r2);
        }
        rgb *= smoothstep(1.0, 0.97, r2);
    }
    // Not multiplied by `view.exposure`: the gains are display-referred (render-97: auto exposure
    // adapts only ~+2.3 stops at night, so the exposure-scaled stars and moon came out ~0.001, black).
    return vec4(rgb * p.params.x * horizon, 0.0);
}
