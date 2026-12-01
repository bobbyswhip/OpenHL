// The ghost look (crates/client/src/net/npcs.rs `GhostMaterial`, docs/design/ambient-life.md):
// HL's `Ghostify` permutation reproduced over the piece's own StandardMaterial — glowing
// relative to the scene light around it, translucent at the character's `Ghostify_Opacity`, tinted by its `Skin Base Color Tint`, a
// bright fresnel rim, a slowly rising aura noise, and a fade toward the feet.
//
//   tint: rgb tint, a opacity
//   b:    x rim power, y rim strength, z shared-clock offset (s, added to globals.time; changes
//         only when the clock sync moves), w feet height (world y, rewritten only on a > 3 cm move)

#import bevy_pbr::{
    pbr_fragment::pbr_input_from_standard_material,
    forward_io::{VertexOutput, FragmentOutput},
    pbr_functions::{apply_pbr_lighting, main_pass_post_lighting_processing},
    pbr_types::PbrInput,
    mesh_view_bindings::{view, globals},
}

// Luminance of a white Lambert surface here facing `n` (sun, sky, GI; exposure applied): the
// scene light the ghost's glow is measured against, so auto-exposure at night or in a dim
// room never blows it out (a fixed self-lit value would bloom into a white blob).
fn scene_light(p: PbrInput, n: vec3<f32>) -> f32 {
    var q = p;
    q.material.base_color = vec4<f32>(1.0);
    q.material.metallic = 0.0;
    q.material.reflectance = vec3<f32>(0.0);
    q.material.emissive = vec4<f32>(0.0);
    q.diffuse_occlusion = vec3<f32>(1.0);
    q.N = n;
    q.world_normal = n;
    return dot(apply_pbr_lighting(q).rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
}

struct GhostParams {
    tint: vec4<f32>,
    b: vec4<f32>,
    // x: glow floor in HDR target units (display floor / 2^applied eye stops); < 0 = legacy floor.
    c: vec4<f32>,
}

@group(#{MATERIAL_BIND_GROUP}) @binding(100) var<uniform> ghost: GhostParams;

fn hash3(p: vec3<f32>) -> f32 {
    let q = fract(p * 0.3183099 + vec3<f32>(0.71, 0.113, 0.419));
    let r = q * 17.0;
    return fract(r.x * r.y * r.z * (r.x + r.y + r.z));
}

// Smooth value noise.
fn noise3(p: vec3<f32>) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    let n000 = hash3(i);
    let n100 = hash3(i + vec3<f32>(1.0, 0.0, 0.0));
    let n010 = hash3(i + vec3<f32>(0.0, 1.0, 0.0));
    let n110 = hash3(i + vec3<f32>(1.0, 1.0, 0.0));
    let n001 = hash3(i + vec3<f32>(0.0, 0.0, 1.0));
    let n101 = hash3(i + vec3<f32>(1.0, 0.0, 1.0));
    let n011 = hash3(i + vec3<f32>(0.0, 1.0, 1.0));
    let n111 = hash3(i + vec3<f32>(1.0, 1.0, 1.0));
    let x00 = mix(n000, n100, u.x);
    let x10 = mix(n010, n110, u.x);
    let x01 = mix(n001, n101, u.x);
    let x11 = mix(n011, n111, u.x);
    return mix(mix(x00, x10, u.y), mix(x01, x11, u.y), u.z);
}

@fragment
fn fragment(in: VertexOutput, @builtin(front_facing) is_front: bool) -> FragmentOutput {
    let p = pbr_input_from_standard_material(in, is_front);
    let base = p.material.base_color.rgb;
    let lum = dot(base, vec3<f32>(0.299, 0.587, 0.114));
    let wp = in.world_position.xyz;
    let n = normalize(p.world_normal);
    let v = normalize(view.world_position.xyz - wp);
    let facing = abs(dot(n, v));
    let rim = pow(1.0 - facing, ghost.b.x);
    // Shared clock = this client's (hour-wrapped) time + the offset to the server clock, so the
    // material never changes per frame (each change re-prepared its bind group, render lead r52).
    let t = globals.time + ghost.b.z;
    // Aura: two octaves of noise rising slowly through the body.
    let a = noise3(wp * 3.1 + vec3<f32>(0.0, -t * 0.45, t * 0.12)) * 0.65 + noise3(wp * 7.3 + vec3<f32>(t * 0.2, -t * 0.9, 0.0)) * 0.35;
    // Fade toward the feet (HL: GhostifyOpacity-BottomOpacityScale): transparent at the floor.
    let height = clamp((wp.y - ghost.b.w) / 0.9, 0.0, 1.0);
    let tint = ghost.tint.rgb;
    // Scene light around the ghost (both faces, so the unlit side still glows), floored so a
    // pitch-black corner keeps a faint ghost. rc84: the floor is display-referred (the CPU divides
    // it by the eye's applied exposure); `view.exposure` is the camera's fixed exposure, before the
    // eye, so the old `0.3 x view.exposure` came out 2^12..2^16 too bright in a dark room.
    let floor = select(ghost.c.x, view.exposure * 0.3, ghost.c.x < 0.0);
    let s = max(max(scene_light(p, n), 0.6 * scene_light(p, -n)), floor);
    // The piece's own shading as faint detail; the body glows its (normalised) tint a little
    // brighter than a white wall would; the rim burns white-blue.
    let hue = tint / max(max(tint.r, max(tint.g, tint.b)), 1e-3);
    let body = hue * (0.45 + 0.8 * lum) * (0.85 + 0.3 * a) * s * 1.6;
    let edge = mix(hue, vec3<f32>(0.85, 0.95, 1.0), 0.6) * rim * (1.2 + ghost.b.y) * s * 2.5;
    let alpha = clamp((ghost.tint.a * (0.55 + 0.45 * a) + rim * ghost.b.y) * (0.25 + 0.75 * height), 0.0, 0.95) * p.material.base_color.a;
    var out: FragmentOutput;
    out.color = main_pass_post_lighting_processing(p, vec4<f32>(body + edge, alpha));
    return out;
}
