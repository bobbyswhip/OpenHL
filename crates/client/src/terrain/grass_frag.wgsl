// Landscape grass main-pass fragment (crates/client/src/terrain/grass.rs): Bevy's standard PBR
// fragment (bevy_pbr 0.19.1 pbr.wgsl, forward path) plus HL's `MF_Grass_Upward_Normals` applied
// after the two-sided flip.
//
// HL (kit graph, MI_GrassMain_Wind et al.: PointNormalsUpOverDistance on, Near 0, Far 0.85, range
// 3000 cm): Normal = lerp(N, lerp(N, Up, Far) × TwoSidedSign, saturate(|WorldPos - Camera| / Range)).
// UE multiplies a two-sided material's final normal by TwoSidedSign again, so the upward target
// survives on back faces. Bevy flips the whole interpolated normal on back faces: the upward blend
// done in the vertex stage pointed every back-facing blade *down*, into the probes' black lower
// hemisphere (and away from the sun / moon), so half of every lawn received almost no light. By
// day the sun's transmission hid it; at night, lit by the sky alone, grass went near-black over
// a visibly lit ground.
//
// grass.wgsl marks grass-wind materials by writing the main-pass normal at length GRASS_MARK (a
// gate that survives interpolation; the direction is renormalised here). Prepass normals keep
// the vertex-stage blend.

#import bevy_pbr::{
    pbr_types,
    pbr_functions::alpha_discard,
    pbr_fragment::pbr_input_from_standard_material,
    decal::clustered::apply_decals,
    forward_io::{VertexOutput, FragmentOutput},
    pbr_functions::{apply_pbr_lighting, main_pass_post_lighting_processing},
    pbr_types::STANDARD_MATERIAL_FLAGS_UNLIT_BIT,
    mesh_view_bindings::view,
}

#ifdef VISIBILITY_RANGE_DITHER
#import bevy_pbr::pbr_functions::visibility_range_dither;
#endif

#ifdef OIT_ENABLED
#import bevy_core_pipeline::oit::oit_draw
#endif

#ifdef OPENHL_GRASS_VT
#import openhl::wind::{wind_load, wind, grass_vt_sample}

// rc90 light: HL's MF_Virtual_Texturing_Terrain_Blend for grass-placed meshes whose instance turns it
// on (terrain/grass.rs `GrassParams`; the Forbidden Forest's MI_MossMounds_01_A), the same maths as
// layers.wgsl `terrain_blend`: colour / roughness / normal blend toward the ground's by
// m = (1 - saturate(|h - y| / D)) x CheapContrast(N_vertex.y + offset, Z_Contrast), D = lerp(Distance_Near,
// Distance_Far, saturate((d - Value_Blend_Offset) / Value_Blend_Range)), offset = lerp(Z_Offset_Near,
// Z_Offset_Far, saturate((d - 30 m) / 250 m)); the normal by the height match alone.
const GRASS_VT_RADIUS_M: f32 = 700.0;
const GRASS_VT_CELL_M: f32 = 2.0;
fn grass_terrain_blend(p: ptr<function, pbr_types::PbrInput>, instance_index: u32, n_vertex: vec3<f32>) {
    wind_load(instance_index);
    if (wind.d.w < 0.5) {
        return;
    }
    let wp = (*p).world_position.xyz;
    let d = length(view.world_position.xyz - wp);
    if (d > GRASS_VT_RADIUS_M) {
        return;
    }
    let g = grass_vt_sample(instance_index, wp.xz);
    if (g.x < -9000.0) {
        return;
    }
    let dist_d = mix(wind.c.x, wind.c.y, clamp((d - wind.d.y) / max(wind.d.z, 0.01), 0.0, 1.0));
    let near = 1.0 - clamp(abs(g.x - wp.y) / max(dist_d, 0.001), 0.0, 1.0);
    if (near <= 0.0) {
        return;
    }
    let off = mix(wind.c.z, wind.c.w, clamp((d - 30.0) / 250.0, 0.0, 1.0));
    let c = wind.d.x;
    let up = clamp(mix(-c, 1.0 + c, n_vertex.y + off), 0.0, 1.0);
    let m = clamp(near * up, 0.0, 1.0);
    let e = GRASS_VT_CELL_M;
    let hx = grass_vt_sample(instance_index, wp.xz + vec2<f32>(e, 0.0)).x - grass_vt_sample(instance_index, wp.xz - vec2<f32>(e, 0.0)).x;
    let hz = grass_vt_sample(instance_index, wp.xz + vec2<f32>(0.0, e)).x - grass_vt_sample(instance_index, wp.xz - vec2<f32>(0.0, e)).x;
    let base = (*p).material.base_color;
    (*p).material.base_color = vec4<f32>(mix(base.rgb, g.yzw, m), base.a);
    (*p).material.perceptual_roughness = mix((*p).material.perceptual_roughness, 0.85, m);
    (*p).diffuse_occlusion = mix((*p).diffuse_occlusion, vec3<f32>(1.0), m);
    if (abs(hx) < 50.0 && abs(hz) < 50.0) {
        let gn = normalize(vec3<f32>(-hx, 2.0 * e, -hz));
        (*p).N = normalize(mix((*p).N, gn, near));
    }
}
#endif

// HL MI_GrassMain_Wind: Far_Grass_Normal_Upward_Blend_Intensity, Grass_Normal_Upward_Blend_Distance_Range (m).
const UP_FAR: f32 = 0.85;
const UP_RANGE_M: f32 = 30.0;

@fragment
fn fragment(vertex_output: VertexOutput, @builtin(front_facing) is_front: bool) -> FragmentOutput {
    var in = vertex_output;
#ifdef VISIBILITY_RANGE_DITHER
    visibility_range_dither(in.position, in.visibility_range_dither);
#endif
    let len = length(in.world_normal);
    let marked = len > 2.0;
    in.world_normal = in.world_normal / max(len, 1e-6);

    var pbr_input = pbr_input_from_standard_material(in, is_front);
    pbr_input.material.base_color = alpha_discard(pbr_input.material, pbr_input.material.base_color);
    if marked {
        let a = UP_FAR * saturate(distance(in.world_position.xyz, view.world_position) / UP_RANGE_M);
        pbr_input.N = normalize(mix(pbr_input.N, vec3<f32>(0.0, 1.0, 0.0), a));
    }
#ifdef OPENHL_GRASS_VT
#ifdef VERTEX_OUTPUT_INSTANCE_INDEX
    grass_terrain_blend(&pbr_input, in.instance_index, in.world_normal);
#else
    grass_terrain_blend(&pbr_input, 0u, in.world_normal);
#endif
#endif
    apply_decals(&pbr_input);

    var out: FragmentOutput;
    if (pbr_input.material.flags & STANDARD_MATERIAL_FLAGS_UNLIT_BIT) == 0u {
        out.color = apply_pbr_lighting(pbr_input);
    } else {
        out.color = pbr_input.material.base_color;
    }
    out.color = main_pass_post_lighting_processing(pbr_input, out.color);

#ifdef OIT_ENABLED
    let alpha_mode = pbr_input.material.flags & pbr_types::STANDARD_MATERIAL_FLAGS_ALPHA_MODE_RESERVED_BITS;
    if alpha_mode != pbr_types::STANDARD_MATERIAL_FLAGS_ALPHA_MODE_OPAQUE {
        oit_draw(in.position, out.color);
        discard;
    }
#endif
    return out;
}
