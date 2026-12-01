// HL's enemy health bar material (`/Game/UI/Actor/NewEnemyHealthBar/UI_M_HealthBar_Material_A`,
// drawn by `UI_BP_FancyEnemyHealthBar`'s `TheBar`), rebuilt from its graph (read from the
// Creator Kit only to understand it; every value and texture comes from the retail
// `UI_MI_HealthBar_A` instance at runtime, crates/client/src/hlui/uimat.rs):
//
//  - two noise textures (Texture_A / Texture_B), tiled, scaled about the centre and panned,
//    their UVs warped by two panned normal maps (Distortion_A, itself warped by
//    Distortion_Secondary_A; B and the secondary lookup also rotated, as HL's CustomRotator);
//  - x = saturate(A^2 + B^2).r indexes HL's gradient atlas (UI_CA_EnemyHealthBar) on the row
//    LUT Selector picks: the filled part shimmers through HL's colour curve;
//  - past Progress: the ghost (recent damage, 0.75 grey) up to GhostProgress, then near-black.
//    Depleting lerps the fill to the ghost grey.

#import bevy_ui::ui_vertex_output::UiVertexOutput
#import bevy_render::globals::Globals

@group(0) @binding(1) var<uniform> globals: Globals;

struct BarParams {
    // progress, ghost progress, depleting, gradient row (v)
    state: vec4<f32>,
    // tile x, tile y, texture scale, global panner speed
    tile: vec4<f32>,
    // Texture_A panner (xy), Texture_B panner (zw)
    pan_tex: vec4<f32>,
    // Distortion_A panner (xy), Distortion_Secondary_A panner (zw)
    pan_dist: vec4<f32>,
    // Texture_A, Texture_B, Distortion_A, Distortion_Secondary speeds
    speeds: vec4<f32>,
};

@group(1) @binding(0) var<uniform> p: BarParams;
@group(1) @binding(1) var gradient: texture_2d<f32>;
@group(1) @binding(2) var gradient_smp: sampler;
@group(1) @binding(3) var tex_a: texture_2d<f32>;
@group(1) @binding(4) var tex_a_smp: sampler;
@group(1) @binding(5) var tex_b: texture_2d<f32>;
@group(1) @binding(6) var tex_b_smp: sampler;
@group(1) @binding(7) var dist_a: texture_2d<f32>;
@group(1) @binding(8) var dist_a_smp: sampler;
@group(1) @binding(9) var dist_s: texture_2d<f32>;
@group(1) @binding(10) var dist_s_smp: sampler;

fn scale_about_centre(uv: vec2<f32>, s: f32) -> vec2<f32> {
    return (uv - vec2<f32>(0.5)) * s + vec2<f32>(0.5);
}

// UE's CustomRotator (centre 0.5, angle in turns).
fn rotate(uv: vec2<f32>, turns: f32) -> vec2<f32> {
    let a = turns * 6.2831853;
    let c = cos(a);
    let s = sin(a);
    let d = uv - vec2<f32>(0.5);
    return vec2<f32>(d.x * c - d.y * s, d.x * s + d.y * c) + vec2<f32>(0.5);
}

@fragment
fn fragment(in: UiVertexOutput) -> @location(0) vec4<f32> {
    let t = globals.time;
    let g = p.tile.w;
    let uvt = in.uv * p.tile.xy;
    // Distortion_Secondary_A (normal map, UE unpacks to -1..1).
    let ds_uv = rotate(scale_about_centre(uvt, 0.75) + p.pan_dist.zw * (p.speeds.w * g) * t, 0.25);
    let ds = textureSample(dist_s, dist_s_smp, ds_uv).rg * 2.0 - vec2<f32>(1.0);
    // Distortion_A, warped by the secondary.
    let da_uv = scale_about_centre(uvt, 1.125) + ds * 0.05 + p.pan_dist.xy * (p.speeds.z * g) * t;
    let da = textureSample(dist_a, dist_a_smp, da_uv).rg * 2.0 - vec2<f32>(1.0);
    // The two noise layers.
    let base = scale_about_centre(uvt, p.tile.z) + da * 0.03;
    let a = textureSample(tex_a, tex_a_smp, base + p.pan_tex.xy * (p.speeds.x * g) * t).rgb;
    let b = textureSample(tex_b, tex_b_smp, rotate(base + p.pan_tex.zw * (p.speeds.y * g) * t, 0.125)).rgb;
    let x = clamp((a * a + b * b).r, 0.0, 1.0);
    let grad = textureSample(gradient, gradient_smp, vec2<f32>(x, p.state.w)).rgb;
    let filled = mix(grad, vec3<f32>(0.75), p.state.z);
    let u = in.uv.x;
    var c = filled;
    if u > p.state.x {
        c = select(vec3<f32>(0.75), vec3<f32>(0.01), u > p.state.y);
    }
    return vec4<f32>(c, 1.0);
}
