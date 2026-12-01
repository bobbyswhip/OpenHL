// HL's bottom-up meter fill (`/Game/UI/Icons/HUD/Ring_Marker_Icons/UI_M_HUD_Ring_Alert_Fill_Mat`,
// the stealth / suspicion ring in `UI_BP_TargetBlip`), as its graph: emissive = the texture's
// colour, opacity = step(1 - v <= Alpha) x the texture's alpha. (Graph read from the Creator Kit
// only to understand it; the texture is read from the install at runtime, uimat.rs.)

#import bevy_ui::ui_vertex_output::UiVertexOutput

struct FillParams {
    // x: Alpha (the fill, 0..1), yzw unused
    fill: vec4<f32>,
};

@group(1) @binding(0) var<uniform> p: FillParams;
@group(1) @binding(1) var tex: texture_2d<f32>;
@group(1) @binding(2) var smp: sampler;

@fragment
fn fragment(in: UiVertexOutput) -> @location(0) vec4<f32> {
    let c = textureSample(tex, smp, in.uv);
    let on = select(0.0, 1.0, 1.0 - in.uv.y <= p.fill.x);
    return vec4<f32>(c.rgb, c.a * on);
}
