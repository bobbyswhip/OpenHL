// HL's rising glitter UI material (`/Game/UI/FX/MM_UI_GlitterRise`, e.g. `MI_UI_GlitterReticle`
// on the lock-on reticle), as its graph: three panned lookups of the glitter mask (g, r, b
// channels), a panned smoke mask, all warped by a panned cloud-distortion map, inside the
// instance's effect mask, plus a back light; colour = lerp(Smoke Dark, Smoke Bright, that);
// additive (colour x opacity). Graph read from the Creator Kit only to understand it; values
// and textures come from the retail instance at runtime (uimat.rs).

#import bevy_ui::ui_vertex_output::UiVertexOutput
#import bevy_render::globals::Globals

@group(0) @binding(1) var<uniform> globals: Globals;

struct GlitterParams {
    // speeds A (xy), B (zw)
    speed_ab: vec4<f32>,
    // speed C (xy), smoke speed (zw)
    speed_c_smoke: vec4<f32>,
    // mask move (xy), mask scale (zw)
    mask: vec4<f32>,
    // tiling U, tiling V, UV multiplier, glitter
    tiling: vec4<f32>,
    // back light, unused x3
    extra: vec4<f32>,
    dark: vec4<f32>,
    bright: vec4<f32>,
};

@group(1) @binding(0) var<uniform> p: GlitterParams;
@group(1) @binding(1) var glitter_tex: texture_2d<f32>;
@group(1) @binding(2) var glitter_smp: sampler;
@group(1) @binding(3) var smoke_tex: texture_2d<f32>;
@group(1) @binding(4) var smoke_smp: sampler;
@group(1) @binding(5) var distort_tex: texture_2d<f32>;
@group(1) @binding(6) var distort_smp: sampler;
@group(1) @binding(7) var mask_tex: texture_2d<f32>;
@group(1) @binding(8) var mask_smp: sampler;

@fragment
fn fragment(in: UiVertexOutput) -> @location(0) vec4<f32> {
    let t = globals.time;
    let tile = p.tiling.xy;
    let d = textureSample(distort_tex, distort_smp, in.uv + p.speed_c_smoke.zw * t).rg;
    let uvm = in.uv + d * p.tiling.z;
    let g1 = textureSample(glitter_tex, glitter_smp, uvm * tile + p.speed_ab.xy * t).g;
    let g2 = textureSample(glitter_tex, glitter_smp, uvm * tile + p.speed_ab.zw * t).r;
    let g3 = textureSample(glitter_tex, glitter_smp, uvm * tile + p.speed_c_smoke.xy * t).b;
    let smoke = textureSample(smoke_tex, smoke_smp, uvm * tile + p.speed_c_smoke.zw * t).b;
    // ScaleUVsByCenter((UV + move), scale).
    let muv = (in.uv + p.mask.xy - vec2<f32>(0.5)) / max(p.mask.zw, vec2<f32>(0.01)) + vec2<f32>(0.5);
    let m = textureSample(mask_tex, mask_smp, muv).r;
    let a = clamp((g1 + g2 + g3) * p.tiling.w * smoke * m + m * p.extra.x, 0.0, 1.0);
    let c = mix(p.dark.rgb, p.bright.rgb, a);
    return vec4<f32>(c * a, a);
}
