// Landscape vertex stage with LOD geomorphing (crates/client/src/terrain/data.rs `build_lod_morph`).
// UE's landscape morphs each LOD toward the next coarser one as the camera recedes, so a LOD
// switch changes nothing on screen; ours swapped whole component meshes (strides 1/2/3/6/9/18 at
// 90/180/360/700/1400 m), a visible pop of every component crossing a threshold (RC24 owner:
// "terrain flicker" while flying). Every vertex carries the next LOD's surface under it
// (location 14: offset xyz + the distance T that LOD takes over; location 15: its normal) and
// moves onto it between MORPH_START·T and MORPH_END·T of camera distance. `update_lod` switches
// to the coarser mesh only past 1.1·T (and back below 0.9·T) of the component's *box* distance,
// which no vertex is nearer than, so both meshes then draw the same surface.
// Distances use `view.lod_view_world_position` (the main camera's, also in shadow views), so the
// depth prepass, the shadow maps and the main pass morph alike. Same structure as grass.wgsl:
// one file for both pipelines (PREPASS_PIPELINE selects the prepass IO).
#import bevy_pbr::{
    mesh_functions,
    view_transformations::position_world_to_clip,
    mesh_view_bindings::view,
}

#ifdef PREPASS_PIPELINE
#import bevy_pbr::prepass_io::VertexOutput
#else
#import bevy_pbr::forward_io::VertexOutput
#endif

struct Vertex {
    @builtin(instance_index) instance_index: u32,
    @location(0) position: vec3<f32>,
#ifdef PREPASS_PIPELINE
#ifdef VERTEX_UVS_A
    @location(1) uv: vec2<f32>,
#endif
#ifdef VERTEX_UVS_B
    @location(2) uv_b: vec2<f32>,
#endif
#ifdef NORMAL_PREPASS_OR_DEFERRED_PREPASS
#ifdef VERTEX_NORMALS
    @location(3) normal: vec3<f32>,
#endif
#ifdef VERTEX_TANGENTS
    @location(4) tangent: vec4<f32>,
#endif
#endif
#else
#ifdef VERTEX_NORMALS
    @location(1) normal: vec3<f32>,
#endif
#ifdef VERTEX_UVS_A
    @location(2) uv: vec2<f32>,
#endif
#ifdef VERTEX_UVS_B
    @location(3) uv_b: vec2<f32>,
#endif
#ifdef VERTEX_TANGENTS
    @location(4) tangent: vec4<f32>,
#endif
#endif
    @location(14) morph: vec4<f32>,
    @location(15) morph_normal: vec4<f32>,
};

// Morph band, as fractions of the coarser LOD's take-over distance T (it is complete before
// the 0.9·T hysteresis edge of `update_lod`).
const MORPH_START: f32 = 0.6;
const MORPH_END: f32 = 0.85;

fn morph_alpha(world_from_local: mat4x4<f32>, position: vec3<f32>, t: f32) -> f32 {
    if t <= 0.0 {
        return 0.0;
    }
    let w = mesh_functions::mesh_position_local_to_world(world_from_local, vec4<f32>(position, 1.0)).xyz;
    let d = distance(view.lod_view_world_position.xyz, w);
    return saturate((d - MORPH_START * t) / ((MORPH_END - MORPH_START) * t));
}

@vertex
fn vertex(vertex: Vertex) -> VertexOutput {
    var out: VertexOutput;
    let world_from_local = mesh_functions::get_world_from_local(vertex.instance_index);
    let a = morph_alpha(world_from_local, vertex.position, vertex.morph.w);
    let local = vertex.position + vertex.morph.xyz * a;
    let world = mesh_functions::mesh_position_local_to_world(world_from_local, vec4<f32>(local, 1.0));
    out.world_position = world;
    out.position = position_world_to_clip(world.xyz);
#ifdef PREPASS_PIPELINE
#ifdef UNCLIPPED_DEPTH_ORTHO_EMULATION
    out.unclipped_depth = out.position.z;
    out.position.z = min(out.position.z, 1.0);
#endif
#endif

#ifdef VERTEX_UVS_A
    out.uv = vertex.uv;
#endif
#ifdef VERTEX_UVS_B
    out.uv_b = vertex.uv_b;
#endif

#ifdef PREPASS_PIPELINE
#ifdef NORMAL_PREPASS_OR_DEFERRED_PREPASS
#ifdef VERTEX_NORMALS
    out.world_normal = mesh_functions::mesh_normal_local_to_world(normalize(mix(vertex.normal, vertex.morph_normal.xyz, a)), vertex.instance_index);
#endif
#ifdef VERTEX_TANGENTS
    out.world_tangent = mesh_functions::mesh_tangent_local_to_world(world_from_local, vertex.tangent, vertex.instance_index);
#endif
#endif
#else
#ifdef VERTEX_NORMALS
    out.world_normal = mesh_functions::mesh_normal_local_to_world(normalize(mix(vertex.normal, vertex.morph_normal.xyz, a)), vertex.instance_index);
#endif
#ifdef VERTEX_TANGENTS
    out.world_tangent = mesh_functions::mesh_tangent_local_to_world(world_from_local, vertex.tangent, vertex.instance_index);
#endif
#endif

#ifdef PREPASS_PIPELINE
#ifdef MOTION_VECTOR_PREPASS
    // Static mesh: last frame's position, morphed for last frame's camera is not known here;
    // the morph moves < 1 cm a frame at flight speed, so this frame's morph stands in.
    let prev_model = mesh_functions::get_previous_world_from_local(vertex.instance_index);
    out.previous_world_position = mesh_functions::mesh_position_local_to_world(prev_model, vec4<f32>(local, 1.0));
#endif
#endif

#ifdef VERTEX_OUTPUT_INSTANCE_INDEX
    out.instance_index = vertex.instance_index;
#endif

#ifdef VISIBILITY_RANGE_DITHER
    out.visibility_range_dither = mesh_functions::get_visibility_range_dither_level(vertex.instance_index, world_from_local[3]);
#endif
    return out;
}
