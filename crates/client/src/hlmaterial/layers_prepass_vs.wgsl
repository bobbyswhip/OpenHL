// Prepass (depth / normal / motion vectors / shadows) vertex shader of the layers materials
// that carry wind (hlmaterial/layers.rs, F_WIND twins only): Bevy's prepass.wgsl vertex (bevy_pbr
// 0.19.1) + the same wind sway as layers_vs.wgsl, and last frame's sway for the motion vector.
#import bevy_pbr::{
    mesh_functions,
    skinning,
    prepass_io::{Vertex, VertexOutput},
    view_transformations::position_world_to_clip,
}
#import openhl::layers_wind::layers_sway

// The prepass view layout's globals (binding 1), shared with bevy_pbr's mesh_functions (rc176).
#import bevy_pbr::openhl_prepass_globals::prepass_globals

@vertex
fn vertex(vertex: Vertex) -> VertexOutput {
    var out: VertexOutput;

    let mesh_world_from_local = mesh_functions::get_world_from_local(vertex.instance_index);

#ifdef SKINNED
    var world_from_local = skinning::skin_model(vertex.joint_indices, vertex.joint_weights, vertex.instance_index);
#else
    var world_from_local = mesh_world_from_local;
#endif

#ifdef VERTEX_UVS_A
    let uv = vertex.uv;
#else
    let uv = vec2<f32>(0.5);
#endif
    let pivot = mesh_world_from_local[3].xyz;
    let t = prepass_globals.time;

    out.world_position = mesh_functions::mesh_position_local_to_world(world_from_local, vec4<f32>(vertex.position, 1.0));
    out.world_position = vec4<f32>(out.world_position.xyz + layers_sway(vertex.instance_index, out.world_position.xyz, pivot, uv, t), 1.0);
    out.position = position_world_to_clip(out.world_position.xyz);
#ifdef UNCLIPPED_DEPTH_ORTHO_EMULATION
    out.unclipped_depth = out.position.z;
    out.position.z = min(out.position.z, 1.0);
#endif

#ifdef VERTEX_UVS_A
    out.uv = vertex.uv;
#endif
#ifdef VERTEX_UVS_B
    out.uv_b = vertex.uv_b;
#endif

#ifdef NORMAL_PREPASS_OR_DEFERRED_PREPASS
#ifdef VERTEX_NORMALS
#ifdef SKINNED
    out.world_normal = skinning::skin_normals(world_from_local, vertex.normal);
#else
    out.world_normal = mesh_functions::mesh_normal_local_to_world(vertex.normal, vertex.instance_index);
#endif
#endif
#ifdef VERTEX_TANGENTS
    out.world_tangent = mesh_functions::mesh_tangent_local_to_world(world_from_local, vertex.tangent, vertex.instance_index);
#endif
#endif

#ifdef VERTEX_COLORS
    out.color = vertex.color;
#endif

#ifdef MOTION_VECTOR_PREPASS
    let prev_model = mesh_functions::get_previous_world_from_local(vertex.instance_index);
    let prev = mesh_functions::mesh_position_local_to_world(prev_model, vec4<f32>(vertex.position, 1.0));
    out.previous_world_position = vec4<f32>(prev.xyz + layers_sway(vertex.instance_index, prev.xyz, prev_model[3].xyz, uv, t - prepass_globals.delta_time), 1.0);
#endif

#ifdef VERTEX_OUTPUT_INSTANCE_INDEX
    out.instance_index = vertex.instance_index;
#endif

#ifdef VISIBILITY_RANGE_DITHER
    out.visibility_range_dither = mesh_functions::get_visibility_range_dither_level(vertex.instance_index, mesh_world_from_local[3]);
#else
    // rc176 fade: shadow passes switch a fading mesh's shadow here (bevy_pbr prepass.wgsl).
    if (!mesh_functions::openhl_fade_casts_shadow(vertex.instance_index)) {
        out.position = vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }
#endif

    return out;
}
