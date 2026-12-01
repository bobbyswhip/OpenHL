// Prepass fragment (depth / normal / motion vectors / shadows) of the crosshatch imposter twins
// (layers.rs `LayersKey::imposter`): Bevy 0.19.1's pbr_prepass.wgsl fragment plus the imposter's
// view-angle fade (openhl::imposter::keep, the same test the main FOLIAGE pass makes) and its
// camera-space normal in the normal prepass. Works with both the wind and plain vertex shaders.
#import bevy_pbr::{
    pbr_prepass_functions,
    pbr_bindings,
    pbr_functions,
    prepass_io,
    mesh_bindings::mesh,
}
#import bevy_render::bindless::{bindless_samplers_filtering, bindless_textures_2d}
#import openhl::imposter

#ifdef BINDLESS
#import bevy_pbr::pbr_bindings::material_indices
#endif

#ifdef PREPASS_FRAGMENT
@fragment
fn fragment(in: prepass_io::VertexOutput, @builtin(front_facing) is_front: bool) -> prepass_io::FragmentOutput {
    let wp = in.world_position.xyz;
    let face_n = imposter::face_normal(wp);
#ifdef VISIBILITY_RANGE_DITHER
    pbr_functions::visibility_range_dither(in.position, in.visibility_range_dither);
#endif
    pbr_prepass_functions::prepass_alpha_discard(in);
    if !imposter::keep(wp, face_n, in.position.xy) {
        discard;
    }

    var out: prepass_io::FragmentOutput;
#ifdef UNCLIPPED_DEPTH_ORTHO_EMULATION
    out.frag_depth = in.unclipped_depth;
#endif

#ifdef NORMAL_PREPASS
    var n = imposter::camera_facing_normal();
#ifdef VERTEX_UVS_A
#ifdef STANDARD_MATERIAL_NORMAL_MAP
#ifdef BINDLESS
    let slot = mesh[in.instance_index].material_and_lightmap_bind_group_slot & 0xffffu;
    let uv_transform = pbr_bindings::material_array[material_indices[slot].material].uv_transform;
    let uv = (uv_transform * vec3<f32>(in.uv, 1.0)).xy;
    let t = textureSample(bindless_textures_2d[material_indices[slot].normal_map_texture], bindless_samplers_filtering[material_indices[slot].normal_map_sampler], uv);
#else
    let uv = (pbr_bindings::material.uv_transform * vec3<f32>(in.uv, 1.0)).xy;
    let t = textureSample(pbr_bindings::normal_map_texture, pbr_bindings::normal_map_sampler, uv);
#endif
    n = imposter::camera_normal(t, is_front);
#endif
#endif
    out.normal = vec4<f32>(n * 0.5 + vec3<f32>(0.5), 1.0);
#endif

#ifdef MOTION_VECTOR_PREPASS
    out.motion_vector = pbr_prepass_functions::calculate_motion_vector(in.world_position, in.previous_world_position);
#endif
    return out;
}
#else
@fragment
fn fragment(in: prepass_io::VertexOutput) {
    let wp = in.world_position.xyz;
    let face_n = imposter::face_normal(wp);
    pbr_prepass_functions::prepass_alpha_discard(in);
    if !imposter::keep(wp, face_n, in.position.xy) {
        discard;
    }
}
#endif
