// The HUD minimap view: HL's painted overland map (`UI_T_MiniMap_Overland_2048_D`, the art HL's
// `UI_BP_MinimapOverland` draws) around the player, turned so the camera's forward is up, in
// HL's round minimap window (soft circular edge). HL's own minimap material is set up by native
// code we can't read; this draws its texture the way the HUD shows it.

#import bevy_ui::ui_vertex_output::UiVertexOutput

struct MinimapParams {
    // centre uv (xy), camera forward in map uv (zw)
    view: vec4<f32>,
    // uv span across the window, edge softness, u scale (0 = 1: a non-square map texture),
    // edge radius (0 = 0.5: the whole node)
    span: vec4<f32>,
    // brightness gain, saturation (0 = untouched), unused, unused
    look: vec4<f32>,
};

@group(1) @binding(0) var<uniform> p: MinimapParams;
@group(1) @binding(1) var map_tex: texture_2d<f32>;
@group(1) @binding(2) var map_smp: sampler;

@fragment
fn fragment(in: UiVertexOutput) -> @location(0) vec4<f32> {
    let d = in.uv - vec2<f32>(0.5);
    let f = p.view.zw;
    let right = vec2<f32>(-f.y, f.x);
    let su = select(1.0, p.span.z, p.span.z > 0.0);
    let uv = p.view.xy + (d.x * right - d.y * f) * p.span.x * vec2<f32>(su, 1.0);
    var c = textureSample(map_tex, map_smp, uv);
    if (p.look.x > 0.0) {
        let grey = dot(c.rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
        c = vec4<f32>(clamp(mix(vec3<f32>(grey), c.rgb, p.look.y) * p.look.x, vec3<f32>(0.0), vec3<f32>(1.0)), c.a);
    }
    let r = length(d);
    let edge = select(0.5, p.span.w, p.span.w > 0.0);
    let a = 1.0 - smoothstep(edge - p.span.y, edge, r);
    return vec4<f32>(c.rgb, c.a * a);
}
