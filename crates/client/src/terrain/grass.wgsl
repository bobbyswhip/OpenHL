// Landscape grass vertex stage (crates/client/src/terrain/grass.rs, WP-B): Bevy's mesh /
// prepass vertex (bevy_pbr 0.19.1) for merged grass meshes, where every vertex carries its
// instance's pivot (ATTRIBUTE_HL_PIVOT, location 13, half-float bits: xyz = pivot in mesh space,
// w = cull end + start / end, metres). Per instance:
//  - distance cull/fade like UE's per-instance `PerInstanceFadeAmount` between the variety's
//    StartCullDistance..EndCullDistance: the blade sinks/shrinks toward its pivot and is
//    collapsed to a point (no raster cost) past the end;
//  - HL's grass wind (`openhl::wind::wind_offset`, kind 0) keyed on the instance pivot;
//  - `MF_Grass_Upward_Normals`: the normal blends toward +Y with distance so far grass shades
//    like the ground under it;
//  - LOD crossfade (ATTRIBUTE_HL_LODFADE, location 14, half floats: x = switch distance D, + on
//    the nearer LOD's copy / - on the farther one, y = ramp width W): under the pipeline's
//    VISIBILITY_RANGE_DITHER (a never-culling range on the cell turns it on) the instance's
//    dither level comes from the live camera distance across D ± W/2, complementary between
//    the two copies (UE's dithered LOD transition), instead of from the cell's range.
// One file for both pipelines: PREPASS_PIPELINE selects the prepass IO (depth, normals,
// motion vectors).
#import bevy_pbr::{
    mesh_functions,
    view_transformations::position_world_to_clip,
    mesh_view_bindings::view,
}
#import openhl::wind::{wind_offset, wind_load, wind}

#ifdef PREPASS_PIPELINE
#import bevy_pbr::prepass_io::VertexOutput
// The prepass view layout's globals (binding 1), shared with bevy_pbr's mesh_functions (rc176).
#import bevy_pbr::openhl_prepass_globals::prepass_globals
#else
#import bevy_pbr::{forward_io::VertexOutput, mesh_view_bindings::globals}
#endif

// Mirrors forward_io::Vertex / prepass_io::Vertex (their locations differ) + the pivot.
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
    @location(13) pivot_bits: vec4<u32>,
    @location(14) lodfade_bits: vec2<u32>,
};

// Distance (m) over which the normal turns fully upward (HL `Grass_Normal_Upward_Blend_Distance_Range` order).
const UPWARD_NORMAL_RANGE: f32 = 40.0;
// Main-pass normal length marking a grass-wind material for grass_frag.wgsl (gate: length > 2).
const GRASS_MARK: f32 = 4.0;

// Half-float bits (Uint16x4 attribute) → vec4.
fn decode_pivot(b: vec4<u32>) -> vec4<f32> {
    return vec4<f32>(unpack2x16float(b.x | (b.y << 16u)), unpack2x16float(b.z | (b.w << 16u)));
}

struct Placed {
    world: vec3<f32>,
    pivot: vec3<f32>,
    fade: f32,
}

// World position of a vertex after the per-instance fade (pivot in world space).
fn place(world_from_local: mat4x4<f32>, position: vec3<f32>, pivot_in: vec4<f32>) -> Placed {
    var o: Placed;
    let w = mesh_functions::mesh_position_local_to_world(world_from_local, vec4<f32>(position, 1.0)).xyz;
    let p = mesh_functions::mesh_position_local_to_world(world_from_local, vec4<f32>(pivot_in.xyz, 1.0)).xyz;
    // w = end (m) + start / end.
    let end = floor(pivot_in.w);
    let start = fract(pivot_in.w) * end;
    let d = distance(view.world_position, p);
    let f = 1.0 - saturate((d - start) / max(end - start, 0.5));
    o.fade = f;
    o.pivot = p;
    // Shrink toward the pivot (smoothly), collapse past the end.
    let s = select(0.0, f * f * (3.0 - 2.0 * f), f > 0.0);
    o.world = p + (w - p) * s;
    return o;
}

fn upward(n: vec3<f32>, pivot: vec3<f32>) -> vec3<f32> {
    // Only grass-wind materials (MM_Foliage_Master grass: `MF_Grass_Upward_Normals`), not rocks/shrubs.
    if wind.a.x > 0.5 {
        return n;
    }
    let d = distance(view.world_position, pivot);
    return normalize(mix(n, vec3<f32>(0.0, 1.0, 0.0), saturate(d / UPWARD_NORMAL_RANGE) * 0.85));
}

@vertex
fn vertex(vertex: Vertex) -> VertexOutput {
    var out: VertexOutput;
    let world_from_local = mesh_functions::get_world_from_local(vertex.instance_index);
    wind_load(vertex.instance_index);
#ifdef VERTEX_UVS_A
    let uv = vertex.uv;
#else
    let uv = vec2<f32>(0.5);
#endif
#ifdef PREPASS_PIPELINE
    let t = prepass_globals.time;
#else
    let t = globals.time;
#endif

    let pivot = decode_pivot(vertex.pivot_bits);
    let pl = place(world_from_local, vertex.position, pivot);
    var world = pl.world;
    if pl.fade > 0.0 {
        world += wind_offset(world, pl.pivot, uv, t);
    }
    out.world_position = vec4<f32>(world, 1.0);
    out.position = position_world_to_clip(world);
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
    out.world_normal = upward(mesh_functions::mesh_normal_local_to_world(vertex.normal, vertex.instance_index), pl.pivot);
#endif
#ifdef VERTEX_TANGENTS
    out.world_tangent = mesh_functions::mesh_tangent_local_to_world(world_from_local, vertex.tangent, vertex.instance_index);
#endif
#endif
#else
#ifdef VERTEX_NORMALS
#ifdef OPENHL_GRASS_LEGACY_NORMALS
    out.world_normal = upward(mesh_functions::mesh_normal_local_to_world(vertex.normal, vertex.instance_index), pl.pivot);
#else
    // grass_frag.wgsl applies HL's upward blend after the two-sided flip; grass-wind materials are
    // marked by the normal's length (GRASS_MARK).
    out.world_normal = normalize(mesh_functions::mesh_normal_local_to_world(vertex.normal, vertex.instance_index)) * select(1.0, GRASS_MARK, wind.a.x <= 0.5);
#endif
#endif
#ifdef VERTEX_TANGENTS
    out.world_tangent = mesh_functions::mesh_tangent_local_to_world(world_from_local, vertex.tangent, vertex.instance_index);
#endif
#endif

#ifdef PREPASS_PIPELINE
#ifdef MOTION_VECTOR_PREPASS
    // Static meshes: last frame's position = this frame's minus the wind's change.
    let prev_model = mesh_functions::get_previous_world_from_local(vertex.instance_index);
    let pp = place(prev_model, vertex.position, pivot);
    var prev = pp.world;
    if pp.fade > 0.0 {
        prev += wind_offset(prev, pp.pivot, uv, t - prepass_globals.delta_time);
    }
    out.previous_world_position = vec4<f32>(prev, 1.0);
#endif
#endif

#ifdef VERTEX_OUTPUT_INSTANCE_INDEX
    out.instance_index = vertex.instance_index;
#endif

#ifdef VISIBILITY_RANGE_DITHER
    let lf = unpack2x16float(vertex.lodfade_bits.x | (vertex.lodfade_bits.y << 16u));
    if lf.y > 0.0 {
        // The main camera's distance (also in shadow / prepass views, so all passes agree).
        let dl = distance(view.lod_view_world_position.xyz, pl.pivot);
        let level = i32(round(saturate((dl - (abs(lf.x) - 0.5 * lf.y)) / lf.y) * 16.0));
        out.visibility_range_dither = select(level - 16, level, lf.x > 0.0);
    } else {
        out.visibility_range_dither = mesh_functions::get_visibility_range_dither_level(vertex.instance_index, world_from_local[3]);
    }
#endif
    return out;
}
