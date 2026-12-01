#define_import_path bevy_pbr::mesh_functions

#import bevy_pbr::{
    mesh_view_bindings::{
        view,
        visibility_ranges,
        VISIBILITY_RANGE_UNIFORM_BUFFER_SIZE
    },
    mesh_bindings::mesh,
    mesh_types::MESH_FLAGS_SIGN_DETERMINANT_MODEL_3X3_BIT,
    view_transformations::position_world_to_clip,
}
#import bevy_render::maths::{affine3_to_square, mat2x4_f32_to_mat3x3_unpack}
// OpenHL patch (rc176 fade): the shader time for `openhl_fade_level`; the prepass view layout binds
// the globals at 1, the main one at 11.
#ifdef PREPASS_PIPELINE
#import bevy_pbr::openhl_prepass_globals::prepass_globals
#else
#import bevy_pbr::mesh_view_bindings::globals
#endif

#ifndef MESHLET_MESH_MATERIAL_PASS

fn get_world_from_local(instance_index: u32) -> mat4x4<f32> {
    return affine3_to_square(mesh[instance_index].world_from_local);
}

fn get_previous_world_from_local(instance_index: u32) -> mat4x4<f32> {
    return affine3_to_square(mesh[instance_index].previous_world_from_local);
}

fn get_local_from_world(instance_index: u32) -> mat4x4<f32> {
    // the model matrix is translation * rotation * scale
    // the inverse is then scale^-1 * rotation ^-1 * translation^-1        
    // the 3x3 matrix only contains the information for the rotation and scale
    let inverse_model_3x3 = transpose(mat2x4_f32_to_mat3x3_unpack(
        mesh[instance_index].local_from_world_transpose_a,
        mesh[instance_index].local_from_world_transpose_b,
    ));
    // construct scale^-1 * rotation^-1 from the 3x3
    let inverse_model_4x4_no_trans = mat4x4<f32>(
        vec4(inverse_model_3x3[0], 0.0),
        vec4(inverse_model_3x3[1], 0.0),
        vec4(inverse_model_3x3[2], 0.0),
        vec4(0.0,0.0,0.0,1.0)
    );
    // we can get translation^-1 by negating the translation of the model
    let model = get_world_from_local(instance_index);
    let inverse_model_4x4_only_trans = mat4x4<f32>(
        vec4(1.0,0.0,0.0,0.0),
        vec4(0.0,1.0,0.0,0.0),
        vec4(0.0,0.0,1.0,0.0),
        vec4(-model[3].xyz, 1.0)
    );

    return inverse_model_4x4_no_trans * inverse_model_4x4_only_trans;
}

#endif  // MESHLET_MESH_MATERIAL_PASS

fn mesh_position_local_to_world(world_from_local: mat4x4<f32>, vertex_position: vec4<f32>) -> vec4<f32> {
    return world_from_local * vertex_position;
}

// NOTE: The intermediate world_position assignment is important
// for precision purposes when using the 'equals' depth comparison
// function.
fn mesh_position_local_to_clip(world_from_local: mat4x4<f32>, vertex_position: vec4<f32>) -> vec4<f32> {
    let world_position = mesh_position_local_to_world(world_from_local, vertex_position);
    return position_world_to_clip(world_position.xyz);
}

#ifndef MESHLET_MESH_MATERIAL_PASS

fn mesh_normal_local_to_world(vertex_normal: vec3<f32>, instance_index: u32) -> vec3<f32> {
    // NOTE: The mikktspace method of normal mapping requires that the world normal is
    // re-normalized in the vertex shader to match the way mikktspace bakes vertex tangents
    // and normal maps so that the exact inverse process is applied when shading. Blender, Unity,
    // Unreal Engine, Godot, and more all use the mikktspace method.
    // We only skip normalization for invalid normals so that they don't become NaN.
    // Do not change this code unless you really know what you are doing.
    // http://www.mikktspace.com/
    if any(vertex_normal != vec3<f32>(0.0)) {
        return normalize(
            mat2x4_f32_to_mat3x3_unpack(
                mesh[instance_index].local_from_world_transpose_a,
                mesh[instance_index].local_from_world_transpose_b,
            ) * vertex_normal
        );
    } else {
        return vertex_normal;
    }
}

#endif  // MESHLET_MESH_MATERIAL_PASS

// Calculates the sign of the determinant of the 3x3 model matrix based on a
// mesh flag
fn sign_determinant_model_3x3m(mesh_flags: u32) -> f32 {
    // bool(u32) is false if 0u else true
    // f32(bool) is 1.0 if true else 0.0
    // * 2.0 - 1.0 remaps 0.0 or 1.0 to -1.0 or 1.0 respectively
    return f32(bool(mesh_flags & MESH_FLAGS_SIGN_DETERMINANT_MODEL_3X3_BIT)) * 2.0 - 1.0;
}

#ifndef MESHLET_MESH_MATERIAL_PASS

fn mesh_tangent_local_to_world(world_from_local: mat4x4<f32>, vertex_tangent: vec4<f32>, instance_index: u32) -> vec4<f32> {
    // NOTE: The mikktspace method of normal mapping requires that the world tangent is
    // re-normalized in the vertex shader to match the way mikktspace bakes vertex tangents
    // and normal maps so that the exact inverse process is applied when shading. Blender, Unity,
    // Unreal Engine, Godot, and more all use the mikktspace method.
    // We only skip normalization for invalid tangents so that they don't become NaN.
    // Do not change this code unless you really know what you are doing.
    // http://www.mikktspace.com/
    // OpenHL patch (render lead v29, test-only until reviewed; `OPENHL_SAFE_TANGENTS=0` = stock):
    // HL meshes carry tangents with a zero xyz but w = ±1 (degenerate UV triangles; e.g. 2820 of
    // SM_HW_GR_FrameI's 6068). Stock only skipped an all-zero vec4, so normalize(0) gave NaN, the
    // normal-mapped N went NaN, the irradiance-volume term (rgb · N²) went NaN and TAA spread each
    // into a black block: the greenhouse roofs' black specks. Zero xyz now stays zero, which
    // calculate_tbn_mikktspace turns into the unmapped vertex normal.
#ifdef OPENHL_STOCK_TANGENTS
    if any(vertex_tangent != vec4<f32>(0.0)) {
#else
    if any(vertex_tangent.xyz != vec3<f32>(0.0)) {
#endif
        return vec4<f32>(
            normalize(
                mat3x3<f32>(
                    world_from_local[0].xyz,
                    world_from_local[1].xyz,
                    world_from_local[2].xyz,
                ) * vertex_tangent.xyz
            ),
            // NOTE: Multiplying by the sign of the determinant of the 3x3 model matrix accounts for
            // situations such as negative scaling.
            vertex_tangent.w * sign_determinant_model_3x3m(mesh[instance_index].flags)
        );
    } else {
        return vertex_tangent;
    }
}

#endif  // MESHLET_MESH_MATERIAL_PASS

#ifndef MESHLET_MESH_MATERIAL_PASS
// OpenHL patch (rc176 fade, bevy_pbr render/mesh.rs `OpenhlMeshFade`): HL's level dither
// (`LevelStreaming.DitherTransitionTime`), driven by time. Returns 0 for no fade (or a finished
// fade-in / an unstarted fade-out), else a dither level in the visibility-range convention:
// fading in -16..0 (hold = -16), fading out 0..16. An incoming and an outgoing mesh at the same
// progress get complementary patterns.
// Fade length (s) and out bias (1/16 s units) from bevy_pbr's mesh plugin; HL's 0.3 s / 0.9 x 0.3 s
// (rounded to the start grid) when a composer does not pass them.
#ifdef OPENHL_LOD_FADE_MS
const OPENHL_FADE_S: f32 = f32(#{OPENHL_LOD_FADE_MS}u) / 1000.0;
#else
const OPENHL_FADE_S: f32 = 0.3;
#endif
#ifdef OPENHL_LOD_FADE_BIAS_UNITS
const OPENHL_FADE_BIAS_S: f32 = f32(#{OPENHL_LOD_FADE_BIAS_UNITS}u) / 16.0;
#else
const OPENHL_FADE_BIAS_S: f32 = 0.25;
#endif

fn openhl_fade_time() -> f32 {
#ifdef PREPASS_PIPELINE
    return prepass_globals.time;
#else
    return globals.time;
#endif
}

// Seconds since the fade's start, or a negative value before it.
fn openhl_fade_elapsed(bits: u32) -> f32 {
    let e = openhl_fade_time() * 16.0 - f32(bits & 0xFFu);
    let s = (e - 256.0 * floor(e / 256.0)) / 16.0;
    // Starts lie at most a few seconds ahead; fades are cleared well within 12 s.
    return select(s, s - 16.0, s > 12.0);
}

fn openhl_fade_level(instance_index: u32) -> i32 {
    let bits = (mesh[instance_index].flags >> 16u) & 0x7FFu;
    if ((bits & 0x400u) == 0u) {
        return 0;
    }
    if ((bits & 0x100u) != 0u) {
        return -16;
    }
    let p = clamp(openhl_fade_elapsed(bits) / OPENHL_FADE_S, 0.0, 1.0);
    let k = i32(round(p * 16.0));
    if ((bits & 0x200u) != 0u) {
        return k;
    }
    return k - 16;
}

// Shadows are not dithered: a fading mesh's shadow switches once, at the moment HL's
// `DitherOutBias` lets the outgoing level start fading (the incoming one casts from then on, the
// outgoing one stops), so the two never both cast and the shadow never has a gap.
fn openhl_fade_casts_shadow(instance_index: u32) -> bool {
    let bits = (mesh[instance_index].flags >> 16u) & 0x7FFu;
    if ((bits & 0x400u) == 0u) {
        return true;
    }
    if ((bits & 0x100u) != 0u) {
        return false;
    }
    let e = openhl_fade_elapsed(bits);
    if ((bits & 0x200u) != 0u) {
        return e < 0.0;
    }
    return e >= OPENHL_FADE_BIAS_S;
}
#endif

// Returns an appropriate dither level for the current mesh instance.
//
// This looks up the LOD range in the `visibility_ranges` table and compares the
// camera distance to determine the dithering level.
#ifdef VISIBILITY_RANGE_DITHER
fn get_visibility_range_dither_level(instance_index: u32, world_position: vec4<f32>) -> i32 {
#if AVAILABLE_STORAGE_BUFFER_BINDINGS >= 6
    // If we're using a storage buffer, then the length is variable.
    let visibility_buffer_array_len = arrayLength(&visibility_ranges);
#else   // AVAILABLE_STORAGE_BUFFER_BINDINGS >= 6
    // If we're using a uniform buffer, then the length is constant
    let visibility_buffer_array_len = VISIBILITY_RANGE_UNIFORM_BUFFER_SIZE;
#endif  // AVAILABLE_STORAGE_BUFFER_BINDINGS >= 6

    let visibility_buffer_index = mesh[instance_index].flags & 0xffffu;
    if (visibility_buffer_index > visibility_buffer_array_len) {
        return -16;
    }

    let lod_range = visibility_ranges[visibility_buffer_index];
    let camera_distance = length(view.lod_view_world_position.xyz - world_position.xyz);

    // This encodes the following mapping:
    //
    //     `lod_range.`          x        y        z        w           camera distance
    //                   ←───────┼────────┼────────┼────────┼────────→
    //     Dither Level  -16    -16       0        0        16      16  Dither Level
    let offset = select(-16, 0, camera_distance >= lod_range.z);
    let bounds = select(lod_range.xy, lod_range.zw, camera_distance >= lod_range.z);
    let level = i32(round((camera_distance - bounds.x) / (bounds.y - bounds.x) * 16.0));
    let distance_level = offset + clamp(level, 0, 16);
#ifdef MESHLET_MESH_MATERIAL_PASS
    return distance_level;
#else
    // OpenHL patch (rc176 fade): the time fade wins unless the distance crossfade hides more in
    // the same direction.
    let fade_level = openhl_fade_level(instance_index);
    if (fade_level == 0 || abs(fade_level) >= 16) {
        return select(fade_level, distance_level, fade_level == 0);
    }
    if (distance_level != 0 && (distance_level > 0) == (fade_level > 0) && abs(distance_level) > abs(fade_level)) {
        return distance_level;
    }
    return fade_level;
#endif
}
#endif


#ifndef MESHLET_MESH_MATERIAL_PASS
fn get_tag(instance_index: u32) -> u32 {
    return mesh[instance_index].tag;
}
#endif
