// HL's Revelio highlight (spellvfx/revelio.rs, stream C 2026-10-19): `VFX_MM_LocalStencil_Revelio_v03`
// through its `MI_LocalStencil_Revelio_v03_{Interactible,Important,Enemy}` instances.
//
// HL marks each revealed object in the custom-depth stencil (`MultiFX2_StencilEffect`, StencilValue
// 7 / 6 / 5) and draws that material over it: an outline from `MF_SobolBoxSampleStencil` (how many
// stencil taps in a box of `OutlineRadius` 3.5 px x the distance fade are inside: (1 - |count -
// 4.5| / 4.5)^`OutlineAlphaPower` 3 x `OutlineAlpha`, peaking on the silhouette and gone 3.5 px
// either side of it) and a fill (`FillAlpha` 0.2016 inside the stencil, x the scene normal's
// fresnel), both x `VFX_T_Noise07_D` panned in screen space, opacity x min(distance fade,
// `MaxOpacity` 0.8) x `FXMaterialStrength`; emissive `OutlineColor` x lerp(1, `VFX_T_Noise_Low_Packed_D`,
// `ColorNoise` 0.52) x the stencil adaptation (display-referred).
//
// We have no stencil buffer to sample, so each revealed mesh is drawn twice with this material:
// - mode 0 (the "inside" taps): the mesh itself, front faces, the outline's inner half measured
//   in pixels from the silhouette (N.V over its screen derivative) plus the fresnel fill;
// - mode 1 (the "outside" taps): back faces pushed `OutlineRadius` px out along the screen-space
//   normal, hidden by the object where it covers them, so only the 3.5 px band beyond the
//   silhouette draws; its distance out is the same N.V estimate on the pushed faces.
// Depth-tested like HL's non-`Occl` instances (the occluded `_Occl_` variants are the
// `RPG_SpellUpgrade_Revelio_Occuluded` talent's).
//
//   p.color: rgb OutlineColor x FinalIntensityMod x display gain, a FXMaterialStrength
//   p.misc: x mode (0 inside, 1 outside), y outline radius px (x the distance fade), z time s,
//           w min(distance fade, MaxOpacity)
//   p.obj: xyz object centre (world), w ColorNoise

#import bevy_pbr::{
    mesh_bindings::mesh,
    mesh_functions,
    skinning,
    morph::{morph_position, morph_normal, morph_tangent},
    forward_io::{Vertex, VertexOutput, FragmentOutput},
    view_transformations::position_world_to_clip,
    mesh_view_bindings::view,
}

struct RevelioParams {
    color: vec4<f32>,
    misc: vec4<f32>,
    obj: vec4<f32>,
}

@group(#{MATERIAL_BIND_GROUP}) @binding(100) var<uniform> p: RevelioParams;
@group(#{MATERIAL_BIND_GROUP}) @binding(101) var noise_tex: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(102) var noise_samp: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(103) var color_tex: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(104) var color_samp: sampler;

#ifdef MORPH_TARGETS
fn morph_vertex(vertex_in: Vertex, instance_index: u32) -> Vertex {
    var vertex = vertex_in;
    let first_vertex = mesh[instance_index].first_vertex_index;
    let vertex_index = vertex.index - first_vertex;
    let weight_count = bevy_pbr::morph::layer_count(instance_index);
    for (var i: u32 = 0u; i < weight_count; i ++) {
        let weight = bevy_pbr::morph::weight_at(i, instance_index);
        if weight == 0.0 {
            continue;
        }
        vertex.position += weight * morph_position(vertex_index, i, instance_index);
#ifdef VERTEX_NORMALS
        vertex.normal += weight * morph_normal(vertex_index, i, instance_index);
#endif
#ifdef VERTEX_TANGENTS
        vertex.tangent += vec4(weight * morph_tangent(vertex_index, i, instance_index), 0.0);
#endif
    }
    return vertex;
}
#endif

// Bevy's mesh vertex stage (bevy_pbr mesh.wgsl), plus mode 1's screen-space push.
@vertex
fn vertex(vertex_no_morph: Vertex) -> VertexOutput {
    var out: VertexOutput;
#ifdef MORPH_TARGETS
    var vertex = morph_vertex(vertex_no_morph, vertex_no_morph.instance_index);
#else
    var vertex = vertex_no_morph;
#endif
    let mesh_world_from_local = mesh_functions::get_world_from_local(vertex_no_morph.instance_index);
#ifdef SKINNED
    var world_from_local = skinning::skin_model(vertex.joint_indices, vertex.joint_weights, vertex_no_morph.instance_index);
#else
    var world_from_local = mesh_world_from_local;
#endif
    var n = vec3<f32>(0.0, 1.0, 0.0);
#ifdef VERTEX_NORMALS
#ifdef SKINNED
    n = skinning::skin_normals(world_from_local, vertex.normal);
#else
    n = mesh_functions::mesh_normal_local_to_world(vertex.normal, vertex_no_morph.instance_index);
#endif
    out.world_normal = n;
#endif
#ifdef VERTEX_POSITIONS
    out.world_position = mesh_functions::mesh_position_local_to_world(world_from_local, vec4<f32>(vertex.position, 1.0));
    var clip = position_world_to_clip(out.world_position.xyz);
    if p.misc.x > 0.5 {
        // Push out along the normal's screen direction by the outline radius (in pixels).
        let nc = (view.clip_from_world * vec4<f32>(n, 0.0)).xy * view.viewport.zw;
        let len = length(nc);
        if len > 1e-6 {
            clip = vec4<f32>(clip.xy + (nc / len) * p.misc.y * 2.0 / view.viewport.zw * clip.w, clip.zw);
        }
    }
    out.position = clip;
#endif
#ifdef VERTEX_UVS_A
    out.uv = vertex.uv;
#endif
#ifdef VERTEX_UVS_B
    out.uv_b = vertex.uv_b;
#endif
#ifdef VERTEX_TANGENTS
    out.world_tangent = mesh_functions::mesh_tangent_local_to_world(world_from_local, vertex.tangent, vertex_no_morph.instance_index);
#endif
#ifdef VERTEX_COLORS
    out.color = vertex.color;
#endif
#ifdef VERTEX_OUTPUT_INSTANCE_INDEX
    out.instance_index = vertex_no_morph.instance_index;
#endif
#ifdef VISIBILITY_RANGE_DITHER
    out.visibility_range_dither = mesh_functions::get_visibility_range_dither_level(vertex_no_morph.instance_index, mesh_world_from_local[3]);
#endif
    return out;
}

// The object's screen position (HL's noise UVs are screen space around `ObjectPositionWS`).
fn obj_screen() -> vec2<f32> {
    let c = view.clip_from_world * vec4<f32>(p.obj.xyz, 1.0);
    let ndc = c.xy / max(abs(c.w), 1e-4);
    return vec2<f32>(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
}

@fragment
fn fragment(in: VertexOutput, @builtin(front_facing) is_front: bool) -> FragmentOutput {
    let wp = in.world_position.xyz;
    let v = normalize(view.world_position - wp);
    let n = normalize(in.world_normal);
    // Signed facing: > 0 on front faces, < 0 on the pushed back faces.
    let ndv = dot(n, v);
    // Pixels from where N.V crosses 0 (the silhouette), first order.
    let grad = max(fwidth(ndv), 1e-5);
    let px = abs(ndv) / grad;
    let radius = max(p.misc.y, 1e-3);
    // Screen-space noise around the object (`VFX_MF_TilePanMod`: Tiling_All 5.71 x the object's
    // distance in km, panned 0.0254 / 0.0317 per s).
    let suv = (in.position.xy - view.viewport.xy) / view.viewport.zw;
    let aspect = view.viewport.z / max(view.viewport.w, 1.0);
    let dist_km = max(distance(view.world_position, p.obj.xyz) * 0.001, 0.0001);
    let nuv = (suv - obj_screen()) * vec2<f32>(aspect, 1.0) * 5.711901 * dist_km * 100.0 + vec2<f32>(0.025397, 0.031746) * p.misc.z;
    // The SkinFX decode clamps (no repeat sampler): wrap by hand with the unwrapped gradients.
    let nuv2 = nuv * 0.5;
    let noise = textureSampleGrad(noise_tex, noise_samp, fract(nuv), dpdx(nuv), dpdy(nuv)).r;
    let cnoise = textureSampleGrad(color_tex, color_samp, fract(nuv2), dpdx(nuv2), dpdy(nuv2)).rgb;

    var outline = 0.0;
    var fill = 0.0;
    if p.misc.x > 0.5 {
        // Outside the silhouette: the pushed face's own silhouette is `radius` px out.
        let out_px = clamp(radius - px, 0.0, radius);
        outline = pow(clamp(1.0 - out_px / radius, 0.0, 1.0), 3.0);
    } else {
        // Inside: the outline's inner half, and the fill x the normal's fresnel (UE
        // Fresnel_Function defaults: exponent 5, base 0.04).
        outline = pow(clamp(1.0 - px / radius, 0.0, 1.0), 3.0);
        let fres = pow(1.0 - clamp(ndv, 0.0, 1.0), 5.0) * 0.96 + 0.04;
        fill = 0.201587 * fres;
    }
    let op = clamp(noise * max(outline, fill), 0.0, 1.0) * clamp(p.misc.w, 0.0, 1.0) * clamp(p.color.a, 0.0, 1.0);
    let e = p.color.rgb * mix(vec3<f32>(1.0), cnoise, p.obj.w);
    var out: FragmentOutput;
    // Premultiplied: HL's translucent emissive over the scene.
    out.color = vec4<f32>(e * op, op);
    return out;
}
