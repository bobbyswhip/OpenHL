// OpenHL: HL's horizon-to-zenith sky tint (skyart.rs). A far dome with multiply blending, drawn
// first among the transparents, so it scales only the sky luminance the atmosphere pass wrote
// (pixels with nothing nearer than the dome). Output = the tint factor (1 = untouched).

#import bevy_pbr::{
    forward_io::VertexOutput,
    mesh_view_bindings::view,
}

struct TintParams {
    // x = U (sun altitude curve), y = intensity weight (0..1 x strength), z = gain (1).
    p: vec4<f32>,
};

@group(#{MATERIAL_BIND_GROUP}) @binding(0) var<uniform> t: TintParams;
@group(#{MATERIAL_BIND_GROUP}) @binding(1) var h2z_tex: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(2) var h2z_smp: sampler;

@fragment
fn fragment(in: VertexOutput) -> @location(0) vec4<f32> {
    let dir = normalize(in.world_position.xyz - view.world_position);
    // View elevation 0..90 deg -> V 0 (horizon, top row) .. 1 (zenith, last row); below the
    // horizon the horizon row. The texture holds HL's texels as relative tints (skyart.rs
    // `relative_tint`: each column averages to white).
    let elev = asin(clamp(dir.y, 0.0, 1.0));
    let v = elev / 1.5707964;
    let c = textureSampleLevel(h2z_tex, h2z_smp, vec2(t.p.x, v), 0.0).rgb * t.p.z;
    let tint = max(mix(vec3(1.0), c, t.p.y), vec3(0.0));
    return vec4(tint, 1.0);
}
