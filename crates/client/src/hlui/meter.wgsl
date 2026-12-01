// HL's spell-slot meter (`/Game/UI/FX/MM_UI_ProgressMeter`, instances `MI_UI_ActionItemIcon` /
// `MI_UI_ActionItemMeter` in `UI_BP_ActionRingItem`), as its graph (UseFresnel off): the meter
// texture is lit where the spell-path gradient is past (1 - Amount) and darkened to UnFillColor
// where it isn't, ChargedColor once full; a ripple line rides the fill edge. (Graph read from the
// Creator Kit only to understand it; textures and values come from the install, uimat.rs.)

#import bevy_ui::ui_vertex_output::UiVertexOutput
#import bevy_render::globals::Globals

@group(0) @binding(1) var<uniform> globals: Globals;

struct MeterParams {
    // Amount, FilledOpacity, RippleOpacity, DistoredStrength
    state: vec4<f32>,
    meter_color: vec4<f32>,
    unfill_color: vec4<f32>,
    charged_color: vec4<f32>,
    ripple_color: vec4<f32>,
    // DistoredSpeed, unused x3
    extra: vec4<f32>,
};

@group(1) @binding(0) var<uniform> p: MeterParams;
@group(1) @binding(1) var meter_tex: texture_2d<f32>;
@group(1) @binding(2) var meter_smp: sampler;
@group(1) @binding(3) var path_tex: texture_2d<f32>;
@group(1) @binding(4) var path_smp: sampler;
@group(1) @binding(5) var ripple_tex: texture_2d<f32>;
@group(1) @binding(6) var ripple_smp: sampler;

@fragment
fn fragment(in: UiVertexOutput) -> @location(0) vec4<f32> {
    let amount = p.state.x;
    let c = textureSample(meter_tex, meter_smp, in.uv);
    let path = textureSample(path_tex, path_smp, in.uv).r;
    // Normalize(-(path - (1 - Amount))): +1 unfilled, -1 filled.
    let n = select(-1.0, 1.0, path <= 1.0 - amount);
    var tint = mix(vec3<f32>(1.0), p.unfill_color.rgb, n);
    if amount >= 1.0 - 0.001 {
        tint = p.charged_color.rgb;
    }
    var e = p.meter_color.rgb * c.rgb * tint;
    // The ripple line at the fill edge (MF_Distort_Texture: a small time wobble).
    let wob = sin(globals.time * p.extra.x * 6.2831853 + in.uv.x * 12.0) * p.state.w;
    let r = textureSample(ripple_tex, ripple_smp, vec2<f32>(in.uv.x, in.uv.y + amount - 0.5 + wob)).r;
    if amount < 1.0 - 0.001 {
        e = mix(e, p.ripple_color.rgb, clamp(r * p.state.z, 0.0, 1.0));
    }
    let a = mix(max(1.0 - n, 0.0) * c.a, c.a, p.state.y) * p.meter_color.a;
    return vec4<f32>(e, a);
}
