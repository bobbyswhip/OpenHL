// HL's map "paper transition" (`/Game/Levels/UI/Materials/MF_MapPaperTransition`, driven by the
// `MP_MapPaperTransition` collection and `BP_MapPaperTransitionController`'s
// `C_PaperTransitionCurve_*`): as the map opens, the painted scene spreads out from the camera's
// focus over blank paper. Inside a sphere mask around `Origin` (radius = (MaxRadius +
// smoothstep(0.95, 1, alpha) * 1e6) * saturate(alpha), its edge broken up by the projected
// `VFX_T_Noise12_D` x NoiseStrength) the material is itself; outside it, its colour is
// desaturated and mapped onto the paper tone ((grey + MapTransition_ColorAdd) x
// MapTransition_ColorMul) through a soft alpha-erosion edge (`VFX_MF_AlphaErosion_Soft`).
// HL also flattens the unrevealed part onto the paper plane (world position offset); not done here.
//
//   origin: xyz world position of the focus, w radius (m; already includes the alpha terms)
//   p:      x mask hardness, y transition alpha (>= 1: finished, nothing to do), z erosion
//           alpha, w noise strength (m)
//   q:      x noise tiling size (m), y erosion sharpen, zw unused
//   color_add / color_mul: HL's MapTransition_ColorAdd / MapTransition_ColorMul

#import bevy_pbr::{
    pbr_fragment::pbr_input_from_standard_material,
    forward_io::{VertexOutput, FragmentOutput},
    pbr_functions::{alpha_discard, main_pass_post_lighting_processing},
}

struct PaperParams {
    origin: vec4<f32>,
    p: vec4<f32>,
    q: vec4<f32>,
    color_add: vec4<f32>,
    color_mul: vec4<f32>,
}

@group(#{MATERIAL_BIND_GROUP}) @binding(100) var<uniform> paper: PaperParams;
@group(#{MATERIAL_BIND_GROUP}) @binding(101) var noise_tex: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(102) var noise_smp: sampler;

@fragment
fn fragment(in: VertexOutput, @builtin(front_facing) is_front: bool) -> FragmentOutput {
    var p = pbr_input_from_standard_material(in, is_front);
    p.material.base_color = alpha_discard(p.material, p.material.base_color);
    var c = p.material.base_color;
    if (paper.p.y < 1.0) {
        let d = in.world_position.xyz - paper.origin.xyz;
        let n = textureSample(noise_tex, noise_smp, d.xz / max(paper.q.x, 1e-3)).r;
        let r = max(paper.origin.w + n * paper.p.w, 1e-4);
        // UE SphereMask: saturate((1 - distance / radius) / (1 - hardness)).
        let mask = clamp((1.0 - length(d) / r) / max(1.0 - paper.p.x, 1e-3), 0.0, 1.0);
        // Soft alpha erosion of (1 - mask) at HL's erosion alpha / sharpen.
        let e = 1.0 - mask;
        let w = mix(0.5, 0.02, clamp(paper.q.y, 0.0, 1.0));
        let erode = smoothstep(paper.p.z - w, paper.p.z + w, e);
        let grey = dot(c.rgb, vec3<f32>(0.3, 0.59, 0.11));
        let tone = (vec3<f32>(grey) + paper.color_add.rgb) * paper.color_mul.rgb;
        c = vec4<f32>(mix(c.rgb, tone, erode), c.a);
    }
    var out: FragmentOutput;
    out.color = main_pass_post_lighting_processing(p, c);
    return out;
}
