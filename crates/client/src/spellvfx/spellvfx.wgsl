// HL spell VFX (crates/client/src/spellvfx/render.rs): CPU-built particle geometry drawn
// with shader families that mirror HL's particle master materials, parameterised by each
// material instance's own retail values (the graphs were read from the Creator Kit to
// design these; nothing of HL's is embedded here):
//
//  0 VFX_MM_Main:   colour = particle.rgb * lerp(RemapMin, RemapMax, mask^RemapExp),
//                   mask = dot(texture, channel) (or a sphere mask), opacity = mask * particle.a
//                   (or HL's alpha erosion against particle.a).
//  1 ribbon/panner: tiled + panned texture(s) × particle colour, opacity = channel × particle.a
//                   × the ribbon's soft edge across V.
//  2 glow:          radial gradient^power × particle colour (VFX_M_BasicGlow / GlowSharp).
//  3 flash / flare: particle colour × alpha-mask texture (or sphere mask) × particle.a.
//  4 wispy ribbon:  texture.r × particle.a × particle colour, opacity × view-angle fade.
//  5 lit smoke:     main family, but as a lit surface (not emissive).
//  9 VFX_MM_Bubble, 10 VFX_M_ProtegoShield_WaveLines, 11 VFX_MM_AOE_Blast_01: Protego's
//                   shell, wave lines and intersection sphere, each as its own graph.
//
// Translucent: straight alpha. Additive: colour × opacity (UE's additive base pass).
// Emissive is HL's value × a constant display gain: HL's masters run emissive through
// MF_BloomAdaptation / MF_AutoExposureAdaptation, which cancel the eye adaptation so effects
// read the same by day and night. Masters with MF_Near_Camera_Fade fade out at the lens.

#import bevy_pbr::{
    mesh_functions,
    mesh_view_bindings::{view, globals, lights, view_transmission_texture, view_transmission_sampler},
    view_transformations,
}
#ifdef DEPTH_PREPASS
#import bevy_pbr::prepass_utils
#endif
#import openhl::spellvfx_nodes::{
    has, rotate_uv, hl_gain, hl_soften, ue_fresnel, radial, remap_range, ray_mask, tile_and_pan, ue_polar, ue_rotator,
    erosion_soft, color_power, ue_unlerp, sharp_hdr, sharp_hdr3, square_edge, ue_normal_xy, soften_fade, soften_fade3,
    ue_sphere_mask1, ue_sphere_mask2, radial_cheap, radial_unclamped, remap_value_range, bias_power2, bias_power4,
    box_mask_2d, fresnel_two_sided, cheap_contrast, alpha_erosion, ue_vector_to_radial, combine_normal,
}

struct Params {
    info: vec4<f32>,
    channel: vec4<f32>,
    remap_min: vec4<f32>,
    remap_max: vec4<f32>,
    s0: vec4<f32>,
    s1: vec4<f32>,
    uv0: vec4<f32>,
    uv1: vec4<f32>,
    uv2: vec4<f32>,
    exposure: vec4<f32>,
    fade: vec4<f32>,
    // Per-master graph parameters (render.rs `mat_info`, spellvfx/masters.rs, ports.rs): the graph
    // ports (families 14+) read their scalars, vectors and static switches from here.
    g: array<vec4<f32>, 16>,
};

@group(#{MATERIAL_BIND_GROUP}) @binding(0) var<uniform> p: Params;
@group(#{MATERIAL_BIND_GROUP}) @binding(1) var tex0: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(2) var smp0: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(3) var tex1: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(4) var smp1: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(5) var tex2: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(6) var smp2: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(7) var tex3: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(8) var smp3: sampler;

const F_TEX0: u32 = 1u;
const F_TEX1: u32 = 2u;
const F_SPHERE: u32 = 4u;
const F_EROSION: u32 = 8u;
const F_TEX_COLOR: u32 = 16u;
const F_MUL_TEX1: u32 = 32u;
const F_USE_ALPHA: u32 = 64u;
const F_TWO_COLOR: u32 = 256u;
const F_GLOW_SHARP: u32 = 512u;
const F_ULTRA: u32 = 1024u;
const F_SHOCK: u32 = 2048u;
const F_TEX2: u32 = 4096u;
const F_TEX3: u32 = 8192u;
const F_INVERT: u32 = 16384u;
const F_RAY: u32 = 32768u;
const F_HALO: u32 = 65536u;
// VFX_MM_LensFlare_Master "Use Dirt Mask": tex1 is the lens-dirt map, sampled in screen space.
const F_DIRT: u32 = 131072u;
// VFX_MM_LitRain (snowflakes): BaseColor parameter, sun-angle opacity (render.rs `flag::LITRAIN`).
const F_LITRAIN: u32 = 262144u;
// VFX_MM_Main `UseFlipbookAtlas` (render.rs flag::ATLAS): g[0] = (FlipbookSpeed, Rows, Columns,
// ParticleRelativeTime switch).
const F_ATLAS: u32 = 1048576u;
// `OPENHL_SPELLMAT_RADIAL_LEGACY=1` (render.rs flag::RADIAL_LEGACY): Warp / PanningMesh keep the
// pre-2026-10-28 unclamped radial gradient (0 centre, 1 edge) instead of the graph's Cheap Gradient.
const F_RADIAL_LEGACY: u32 = 2097152u;

#ifdef VFX_INSTANCED
// Instanced mesh particles (render/vfx_instances.rs): vertices are template copies tagged with a
// slot; colour / dynamic parameters / age come from the slot's storage-buffer entry.
#import openhl::vfx_instance::{VfxInstance, vfx_instance_position, vfx_instance_normal}
@group(#{MATERIAL_BIND_GROUP}) @binding(9) var<storage, read> vfx_instances: array<VfxInstance>;
#endif

#ifdef VFX_PULL
// Sprite / ribbon / CPU mesh-particle batches in a persistent storage buffer written in place
// (render.rs `PullUpload`, `OPENHL_SPELLVFX_SPRITE_BUFFERS`): words [0] index count, [1] vertex
// count, [4..4+ni] the batch's indices, then the vertex attributes as planes (positions xyz,
// uv0 xy, uv1 xy, colour rgba, dynamic params, normal xyz, sub-UV). The template mesh is one
// vertex per index slot (`OpenhlVfxSlot`); slots past the index count collapse to nothing.
@group(#{MATERIAL_BIND_GROUP}) @binding(9) var<storage, read> vfx_pull: array<u32>;

fn pull_f(k: u32) -> f32 {
    return bitcast<f32>(vfx_pull[k]);
}
#endif

struct Vertex {
    @builtin(instance_index) instance_index: u32,
#ifdef VFX_PULL
    @location(6) slot: u32,
#else
    @location(0) position: vec3<f32>,
    @location(1) uv: vec2<f32>,
#endif
#ifdef VFX_PULL
#else ifdef VFX_INSTANCED
    // The mesh's own vertex colour (white when the mesh has none): UE's VertexColor on a mesh particle.
#ifndef VFX_NO_MESH_COLOR
    @location(3) mesh_color: vec4<f32>,
#endif
#ifdef VFX_MESH_UV1
    @location(2) mesh_uv1: vec2<f32>,
#endif
#ifdef VFX_MESH_UV2
    // TexCoord[2] (render.rs `ATTRIBUTE_MESH_UV2`).
    @location(4) mesh_uv2: vec2<f32>,
#endif
    @location(5) normal: vec3<f32>,
    @location(6) slot: u32,
#else
    @location(2) uv1: vec2<f32>,
    @location(3) color: vec4<f32>,
    @location(4) dynp: vec4<f32>,
    @location(5) normal: vec3<f32>,
    // Sprite sub-image blend (renderer `bSubImageBlend`): frame B's UV, A → B lerp.
    @location(7) sub: vec4<f32>,
    // The master's picks from DynamicMaterialParameter slots 1-3 (render.rs `dyn_pick`); absent
    // from the mesh: `VFX_NO_DYNB`, read as 1.
#ifndef VFX_NO_DYNB
    @location(8) dynb: vec4<f32>,
#endif
    // UE's VertexColor (render.rs `ATTRIBUTE_VCOL`): the mesh's colour on CPU mesh particles.
#ifndef VFX_NO_VCOL
    @location(9) vcol: vec4<f32>,
#endif
#endif
};

struct VOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) uv1: vec2<f32>,
    @location(2) color: vec4<f32>,
    @location(3) dynp: vec4<f32>,
    @location(4) normal: vec3<f32>,
    @location(5) world: vec3<f32>,
    @location(6) sub: vec4<f32>,
    @location(7) dynb: vec4<f32>,
    // UE's VertexColor: the particle colour on sprites / ribbons, the mesh's vertex colour on
    // instanced mesh particles.
    @location(8) vcol: vec4<f32>,
};

@vertex
fn vertex(v: Vertex) -> VOut {
    var o: VOut;
#ifdef VFX_PULL
    let ni = vfx_pull[0];
    let nv = vfx_pull[1];
    if v.slot >= ni {
        // Unused slot: every one lands on the same point (zero-area triangles).
        o.clip = vec4<f32>(0.0, 0.0, 0.0, 1.0);
        o.uv = vec2<f32>(0.0);
        o.uv1 = vec2<f32>(0.0);
        o.color = vec4<f32>(0.0);
        o.dynp = vec4<f32>(0.0);
        o.normal = vec3<f32>(0.0, 1.0, 0.0);
        o.world = vec3<f32>(0.0);
        o.sub = vec4<f32>(0.0);
        o.dynb = vec4<f32>(1.0);
        o.vcol = vec4<f32>(1.0);
        return o;
    }
    let i = vfx_pull[4u + v.slot];
    let o_pos = 4u + ni;
    let o_uv0 = o_pos + 3u * nv;
    let o_uv1 = o_uv0 + 2u * nv;
    let o_col = o_uv1 + 2u * nv;
    let o_dyn = o_col + 4u * nv;
    let o_nrm = o_dyn + 4u * nv;
    let o_sub = o_nrm + 3u * nv;
    let o_dynb = o_sub + 4u * nv;
    let o_vcol = o_dynb + 4u * nv;
    let position = vec3<f32>(pull_f(o_pos + 3u * i), pull_f(o_pos + 3u * i + 1u), pull_f(o_pos + 3u * i + 2u));
    let world_from_local = mesh_functions::get_world_from_local(v.instance_index);
    let wp = mesh_functions::mesh_position_local_to_world(world_from_local, vec4<f32>(position, 1.0));
    o.clip = view.clip_from_world * wp;
    o.uv = vec2<f32>(pull_f(o_uv0 + 2u * i), pull_f(o_uv0 + 2u * i + 1u));
    o.uv1 = vec2<f32>(pull_f(o_uv1 + 2u * i), pull_f(o_uv1 + 2u * i + 1u));
    o.color = vec4<f32>(pull_f(o_col + 4u * i), pull_f(o_col + 4u * i + 1u), pull_f(o_col + 4u * i + 2u), pull_f(o_col + 4u * i + 3u));
    o.dynp = vec4<f32>(pull_f(o_dyn + 4u * i), pull_f(o_dyn + 4u * i + 1u), pull_f(o_dyn + 4u * i + 2u), pull_f(o_dyn + 4u * i + 3u));
    o.normal = vec3<f32>(pull_f(o_nrm + 3u * i), pull_f(o_nrm + 3u * i + 1u), pull_f(o_nrm + 3u * i + 2u));
    o.world = wp.xyz;
    o.sub = vec4<f32>(pull_f(o_sub + 4u * i), pull_f(o_sub + 4u * i + 1u), pull_f(o_sub + 4u * i + 2u), pull_f(o_sub + 4u * i + 3u));
    o.dynb = vec4<f32>(pull_f(o_dynb + 4u * i), pull_f(o_dynb + 4u * i + 1u), pull_f(o_dynb + 4u * i + 2u), pull_f(o_dynb + 4u * i + 3u));
    o.vcol = vec4<f32>(pull_f(o_vcol + 4u * i), pull_f(o_vcol + 4u * i + 1u), pull_f(o_vcol + 4u * i + 2u), pull_f(o_vcol + 4u * i + 3u));
    return vfx_wpo_out(o);
#else ifdef VFX_INSTANCED
    // The instance's model matrix is already in world space (the batch entity is the identity).
    let inst = vfx_instances[v.slot];
    let wp = vec4<f32>(vfx_instance_position(inst, v.position), 1.0);
    o.clip = view.clip_from_world * wp;
    o.uv = v.uv;
    o.uv1 = inst.age_rand;
    o.color = inst.color;
    o.dynp = inst.dynp;
    o.normal = vfx_instance_normal(inst, v.normal);
    o.world = wp.xyz;
    // w: the CPU per-vertex opacity (lens flares), 1 for mesh particles.
    o.sub = vec4<f32>(v.uv, 0.0, 1.0);
#ifdef VFX_MESH_UV1
    // TexCoord[1]: the mesh's second UV set.
    o.sub = vec4<f32>(v.mesh_uv1, 0.0, 1.0);
#endif
#ifdef VFX_MESH_UV2
    // TexCoord[2] in sub.zw (sub.w is only the lens flares' CPU opacity, on sprites).
    o.sub = vec4<f32>(o.sub.xy, v.mesh_uv2);
#endif
    o.dynb = vec4<f32>(inst.dynq, 1.0, 1.0);
#ifdef VFX_NO_MESH_COLOR
    o.vcol = vec4<f32>(1.0);
#else
    o.vcol = v.mesh_color;
#endif
    // The ports' ParticleWorld-space offsets (GooSwirl's swirl, IceChunks' icicles).
    return vfx_wpo_out(particle_wpo(o, inst));
#else
    let world_from_local = mesh_functions::get_world_from_local(v.instance_index);
    let wp = mesh_functions::mesh_position_local_to_world(world_from_local, vec4<f32>(v.position, 1.0));
    o.clip = view.clip_from_world * wp;
    o.uv = v.uv;
    o.uv1 = v.uv1;
    o.color = v.color;
    o.dynp = v.dynp;
    o.normal = v.normal;
    o.world = wp.xyz;
    o.sub = v.sub;
#ifdef VFX_NO_DYNB
    o.dynb = vec4<f32>(1.0);
#else
    o.dynb = v.dynb;
#endif
#ifdef VFX_NO_VCOL
    o.vcol = v.color;
#else
    o.vcol = v.vcol;
#endif
    return vfx_wpo_out(o);
#endif
}

#ifdef VFX_INSTANCED
// World-position offsets in the mesh particle's own frame (UE `TRANSFORMSOURCE_ParticleWorld`; the
// instance matrix maps mesh-local UE cm to Bevy metres): `ports3.wgsl` `goo_wpo`, `ice_icicle_wpo`.
fn particle_wpo(o_in: VOut, inst: VfxInstance) -> VOut {
    var o = o_in;
    let fam = u32(p.info.x + 0.5);
    if fam != 38u && fam != 36u {
        return o;
    }
    let pp = vfx_instance_position(inst, vec3<f32>(0.0));
    var off = vec3<f32>(0.0);
    if fam == 38u {
        let l = goo_wpo_local(o);
        off = vfx_instance_position(inst, l) - pp;
    } else {
        let d = normalize(vfx_instance_position(inst, vec3<f32>(o.dynp.y, o.dynp.z, o.dynp.w)) - pp);
        off = ice_icicle_wpo(o, pp, d);
    }
    if all(off == off) && any(off != vec3<f32>(0.0)) {
        o.world = o.world + off;
        o.clip = view.clip_from_world * vec4<f32>(o.world, 1.0);
    }
    return o;
}
#endif

// The graph ports' world-position offsets (vertex stage; textures are vertex-visible):
// VFX_MM_PanningMesh "UseWorldPositionOffset": lerp(-1, 1, WPOTexture.g) x WPO x VertexNormalWS,
// the texture tiled / panned from (random + dyn.r) x (1, 5.232); VFX_MM_Ribbon_Unlit "Use World
// Position Offset": the WPO Texture's tangent normal x WPO Strength x DynamicParameter1.g, its
// z (along the vertex normal) only: our ribbons carry no tangent frame. cm -> m.
fn vfx_wpo_out(o_in: VOut) -> VOut {
    var o = o_in;
    let fam = u32(p.info.x + 0.5);
    var off = vec3<f32>(0.0);
    if fam == 16u && has(u32(p.g[5].z + 0.5), P_WPO) {
        let slot = u32(p.g[9].y + 0.5);
        let r = o.uv1.y + o.dynp.x;
        let tuv = tile_and_pan(o.uv, ue_time1000(), p.g[8].xy, p.g[8].zw, vec2<f32>(r, r * 5.232));
        var t = 0.5;
        if slot == 1u && has(p_flags(), F_TEX1) {
            t = textureSampleLevel(tex1, smp1, tuv, 0.0).g;
        } else if slot == 2u && has(p_flags(), F_TEX2) {
            t = textureSampleLevel(tex2, smp2, tuv, 0.0).g;
        }
        off = normalize(o.normal) * mix(-1.0, 1.0, t) * p.g[9].x * 0.01;
    } else if fam == 15u && has(u32(p.g[11].x + 0.5), R_WPO) && has(p_flags(), F_TEX3) {
        let tuv = tile_and_pan(o.uv, ue_time1000(), p.g[12].xy, p.g[12].zw, vec2<f32>(0.0));
        let n = ue_normal3(textureSampleLevel(tex3, smp3, tuv, 0.0));
        off = normalize(o.normal) * n.z * p.g[13].x * o.dynb.w * 0.01;
    }
    if fam == 25u {
        off = wispy_wpo(o);
    } else if fam == 26u {
        off = flame_wpo(o);
    } else if fam >= 37u {
        off = ports3_wpo(o, fam);
    }
    if any(off != vec3<f32>(0.0)) && all(off == off) {
        o.world = o.world + off;
        o.clip = view.clip_from_world * vec4<f32>(o.world, 1.0);
    }
    return o;
}

// UE's DepthFade (cm): saturate((scene depth - pixel depth) / distance); 1 without a depth
// prepass (nothing behind to fade against).
fn ue_depth_fade(in: VOut, dist_cm: f32) -> f32 {
#ifdef DEPTH_PREPASS
    let scene_z = view_transformations::depth_ndc_to_view_z(prepass_utils::prepass_depth(in.clip, 0u));
    let part_z = view_transformations::position_world_to_view(in.world).z;
    return clamp((part_z - scene_z) * 100.0 / max(dist_cm, 0.01), 0.0, 1.0);
#else
    return 1.0;
#endif
}

// ---------------------------------------------------------------------------------------------
// Master-graph ports (families 14-17; spellvfx/masters.rs has the census). Each is the Creator
// Kit graph of one HL master, node for node on the switch paths HL's spell instances use. The
// shared nodes are HL's material functions; UE's expression defaults (Add / Multiply ConstB 1,
// Lerp alpha 0.5) are spelled out where the graph leaves an input unconnected.
// ---------------------------------------------------------------------------------------------

// Graph switch bits (render.rs `masters::sw`), per family.
const U_TWO_COLORS: u32 = 1u;
const U_USE_MASK: u32 = 2u;
const U_USE_TEXTURE: u32 = 4u;
const U_TEX_POLAR: u32 = 8u;
const U_MASK_POLAR: u32 = 16u;
const U_WARP_MASK: u32 = 32u;
const U_WIPE: u32 = 64u;
const U_TEX_INSTEAD_SQUARE: u32 = 128u;
const U_SQUARE_FALLBACK: u32 = 256u;
const U_EROSION: u32 = 512u;
const U_ANGLE_FADE: u32 = 1024u;

const R_UV2: u32 = 1u;
const R_CUSTOM_TILING: u32 = 2u;
const R_ROTATE: u32 = 4u;
const R_MOD_UV: u32 = 8u;
const R_SECOND: u32 = 16u;
const R_MUL_SECOND: u32 = 32u;
const R_DYN_COLOR: u32 = 64u;
const R_MIDDLE_BAND: u32 = 128u;
const R_ADV_MASK: u32 = 256u;
const R_TEX_COLOR: u32 = 512u;
const R_EMISSIVE: u32 = 1024u;
const R_FRESNEL_OPACITY: u32 = 2048u;
const R_U_MASK: u32 = 4096u;
const R_FRESNEL_INVERT: u32 = 8192u;
const R_FRESNEL_CHEAP: u32 = 16384u;
const R_WPO: u32 = 32768u;

const P_PANNING: u32 = 1u;
const P_UV_DISTORT: u32 = 2u;
const P_DUAL: u32 = 4u;
const P_USE_MASK: u32 = 8u;
const P_FRESNEL: u32 = 16u;
const P_TWO_SIDED_FRESNEL: u32 = 32u;
const P_COLOR_REMAP: u32 = 64u;
const P_EROSION: u32 = 128u;
const P_EMISSIVE: u32 = 256u;
const P_WPO: u32 = 512u;

fn p_flags() -> u32 {
    return u32(p.info.y + 0.5);
}

// UE's Time node with Period 1000 (MF_TextureCoord_TileAndPan's default time).
fn ue_time1000() -> f32 {
    return globals.time % 1000.0;
}

// MF_Near_Camera_Fade (cm): saturate((PixelDepth - Start) / Distance), when the master has it.
// PixelDepth is the view depth (before the ports it was the distance; `OPENHL_SPELLMAT=legacy`).
fn near_cam(in: VOut) -> f32 {
    if p.fade.z < 0.5 {
        return 1.0;
    }
    var d = length(in.world - view.world_position) * 100.0;
    if p.exposure.w < 0.5 {
        d = pixel_depth_cm(in);
    }
    return clamp((d - p.fade.x) / max(p.fade.y, 0.01), 0.0, 1.0);
}

// UE's PixelDepth (cm): the view-space depth of the pixel.
fn pixel_depth_cm(in: VOut) -> f32 {
    return -view_transformations::position_world_to_view(in.world).z * 100.0;
}

// The vertex normal facing the side the triangle is seen from (TwoSidedSign).
fn facing_normal(in: VOut, front: bool) -> vec3<f32> {
    var n = normalize(in.normal);
    if !front {
        n = -n;
    }
    return n;
}

// VFX_MM_UltraFlare (Stupefy / Flipendo / Petrificus / Protego-fail flashes, Incendio's AOE
// rings), its Creator Kit graph. tex0 Texture, tex1 Mask Texture (or the Erosion Texture when
// the mask is off), tex2 Edge Mask, tex3 Wipe Texture. dynp = DynamicParameter 0 (Random,
// Lifetime, PanSpeed, Alpha Bias), dynb = slot 1's (Wipe Amount, Wipe Sharpen, Alpha Erosion
// Sharpen).
fn ultra_flare(in: VOut, front: bool) -> vec4<f32> {
    let sw = u32(p.g[9].z + 0.5);
    let vc = in.color;
    let pa = vc.a;
    let prand = in.uv1.y;
    let suv = (in.uv - vec2<f32>(0.5)) * p.g[0].x + vec2<f32>(0.5);
    var tc = suv;
    if has(sw, U_TEX_POLAR) {
        tc = ue_polar(suv);
    }
    let ang = tc.x;
    let g_raw = tc.y;
    // TextureUVBias: lerp(G, G^2, bias), twice.
    let gb1 = mix(g_raw, g_raw * g_raw, p.g[7].w);
    let gb = mix(gb1, gb1 * gb1, p.g[7].w);
    // Randomize Texture: (Random + ParticleRandom) x (8, -13); SpiralU, SpiralV / Tile V.
    let rr = (in.dynp.x + prand) * p.g[1].w;
    var tile_v = p.g[0].z;
    if tile_v == 0.0 {
        tile_v = 0.001;
    }
    let off = vec2<f32>(gb * p.g[1].y + rr * 8.0, ang * p.g[1].z / tile_v - rr * 13.0);
    let time = ue_time1000() * in.dynp.z + in.dynp.y;
    let tuv = tile_and_pan(vec2<f32>(ang, gb), time, p.g[0].yz, vec2<f32>(p.g[0].w, p.g[1].x), off);
    var tex = vec4<f32>(0.5);
    if has(sw, U_USE_TEXTURE) && has(p_flags(), F_TEX0) {
        // MipValueMode MipLevel (0): no mip seam along the polar wrap.
        tex = textureSampleLevel(tex0, smp0, tuv, 0.0);
    }
    let texb = mix(tex, tex * tex, p.g[2].w);
    var muv = suv;
    if has(sw, U_MASK_POLAR) {
        muv = ue_polar(suv);
    }
    if has(sw, U_USE_TEXTURE) && has(sw, U_WARP_MASK) {
        muv = muv + texb.rg * p.g[9].w * (muv - vec2<f32>(0.5)) * g_raw;
    }
    var mask = vec4<f32>(0.5);
    if has(sw, U_USE_MASK) && has(p_flags(), F_TEX1) {
        mask = textureSample(tex1, smp1, muv);
    }
    var texterm = vec3<f32>(0.5);
    if has(sw, U_USE_TEXTURE) {
        texterm = mix(vec3<f32>(0.5), tex.rgb, p.g[2].x);
    }
    let maskterm = mix(vec3<f32>(0.5), mask.rgb, p.g[2].y);
    var sel = clamp(g_raw, 0.0, 1.0);
    sel = sel * sel;
    if has(sw, U_USE_MASK) {
        sel = dot(mask, p.g[4]);
    }
    let s11 = clamp(mix(sel, sel * sel, p.g[5].x), 0.0, 1.0);
    let s5 = clamp(s11 * s11 * s11 * s11, 0.0, 1.0);
    var sw2 = texterm + vec3<f32>(s5);
    if has(sw, U_USE_MASK) {
        sw2 = texterm + maskterm;
    }
    let s9 = clamp(sw2, vec3<f32>(0.0), vec3<f32>(1.0));
    var tsc = 1.0;
    if has(sw, U_USE_TEXTURE) {
        tsc = mix(0.5, dot(p.g[3], texb), p.g[2].z);
    }
    let s3 = clamp(mix(tsc * s11, p.g[5].y, s5), 0.0, 1.0);
    let m14 = s9 * s3;
    let s8 = clamp(mix(m14, m14 * m14, p.g[5].z), vec3<f32>(0.0), vec3<f32>(1.0));
    let ec = mix(p.remap_min.rgb, p.remap_max.rgb, s8);
    // Alpha shape: the edge mask (x the wipe), else the square / circle fallback.
    var shape = 1.0 - clamp(4.0 * dot(in.uv - vec2<f32>(0.5), in.uv - vec2<f32>(0.5)), 0.0, 1.0);
    if has(sw, U_SQUARE_FALLBACK) {
        shape = square_edge(in.uv);
    }
    if has(sw, U_TEX_INSTEAD_SQUARE) {
        var edge = 1.0;
        if has(p_flags(), F_TEX2) {
            edge = textureSample(tex2, smp2, in.uv).r;
        }
        if has(sw, U_WIPE) && has(p_flags(), F_TEX3) {
            let w = textureSample(tex3, smp3, ue_rotator(in.uv, vec2<f32>(0.5), p.g[8].x)).r;
            edge = edge * erosion_soft(w, in.dynb.x, in.dynb.y);
        }
        shape = edge * p.g[6].z;
    }
    let m20 = ue_unlerp(pa * s3, p.g[5].w, p.g[5].w + p.g[6].x) * shape;
    let m20_2 = m20 * m20;
    let li9 = mix(m20, m20_2 * m20_2, p.g[6].y);
    var col = color_power(sw2 * vc.rgb, li9);
    if has(sw, U_TWO_COLORS) {
        col = ec * col;
    }
    // Opacity x DepthFade (between the edge / centre distances) x the camera-distance fade.
    let fd = mix(p.g[7].y, p.g[7].z, 0.5 * (li9 + s11));
    let cd = (view.world_position - in.world) * 100.0 / max(p.g[7].x, 0.01);
    let s4 = clamp(dot(cd * cd, vec3<f32>(1.0)), 0.0, 1.0);
    var alpha = li9 * ue_depth_fade(in, fd) * (s4 + (1.0 - s4) * s4);
    if has(sw, U_EROSION) && !has(sw, U_USE_MASK) && has(p_flags(), F_TEX1) {
        let euv = tile_and_pan(in.uv, ue_time1000(), p.g[8].zw, p.g[9].xy, vec2<f32>(0.0));
        alpha = alpha * erosion_soft(textureSample(tex1, smp1, euv).r, pa, in.dynb.z);
    }
    if has(sw, U_ANGLE_FADE) {
        let v = normalize(view.world_position - in.world);
        alpha = alpha * clamp(pow(abs(dot(v, facing_normal(in, front))), p.g[6].w), 0.0, 1.0);
    }
    return vec4<f32>(col, alpha);
}

// VFX_MF_ModUV fed by MF_ModUV_Macro: the ModUV texture (tex2, a normal map) tiled / panned from
// a per-particle random offset, swizzled, biased (x - 0.5) x 2 and scaled into the UVs.
fn ribbon_mod_uv(in: VOut, c: vec2<f32>, strength_mult: f32) -> vec2<f32> {
    if !has(p_flags(), F_TEX2) {
        return c;
    }
    let muv = tile_and_pan(c, ue_time1000(), p.g[4].xy, p.g[4].zw, vec2<f32>(in.uv1.y));
    let n = ue_normal_xy(textureSample(tex2, smp2, muv));
    let l = mix(n, n.yx, p.g[5].y);
    return c + (l - vec2<f32>(0.5)) * 2.0 * (p.g[5].x * strength_mult) * p.g[5].zw;
}

// VFX_MM_Ribbon_Unlit (every bolt / beam / wand-trail ribbon), its Creator Kit graph. tex0
// RibbonTexture 1, tex1 RibbonTexture 2, tex2 ModUV Texture. dynp = slot 0 (Offset U, Offset V,
// CustomTiling, ModUV Strength), dynb = (slot 1 r, slot 2 r, slot 2 g, slot 1 g).
fn ribbon_unlit(in: VOut, front: bool) -> vec4<f32> {
    let sw = u32(p.g[11].x + 0.5);
    let vc = in.color;
    let t = ue_time1000();
    let uv = in.uv;
    var c1 = uv;
    if has(sw, R_UV2) && p.exposure.w < 0.5 {
        // TexCoord[1]: the ribbon's UV1 (render.rs `ribbons`, the `sub` plane), a sprite's sub-image B.
        c1 = in.sub.xy;
    }
    if !has(sw, R_UV2) && has(sw, R_CUSTOM_TILING) {
        c1 = vec2<f32>(in.dynp.z / max(p.g[2].x, 0.0001), uv.y);
    }
    var c2 = c1;
    if has(sw, R_MOD_UV) {
        c2 = ribbon_mod_uv(in, c1, in.dynp.w);
    }
    var ca = c2;
    var cb = c2;
    if has(sw, R_ROTATE) {
        ca = ue_rotator(uv, p.g[3].xy, p.g[2].y);
        cb = ue_rotator(uv, vec2<f32>(0.5), p.g[2].z);
    }
    let uva = tile_and_pan(ca, t, p.g[0].xy, p.g[0].zw * in.dynb.yz, in.dynp.xy);
    let uvb = tile_and_pan(cb, t, p.g[1].xy, p.g[1].zw, in.dynp.xy);
    var t0 = vec4<f32>(1.0);
    if has(p_flags(), F_TEX0) {
        t0 = textureSample(tex0, smp0, uva);
    }
    var s11 = t0;
    if has(sw, R_SECOND) && has(p_flags(), F_TEX1) {
        let t1 = textureSample(tex1, smp1, uvb);
        let k = in.dynb.x;
        if has(sw, R_MUL_SECOND) {
            s11 = t0 * mix(vec4<f32>(1.0), t1, k);
        } else {
            s11 = mix(t0, vec4<f32>(1.0), t1 * k);
        }
    }
    var s15 = s11;
    if has(sw, R_DYN_COLOR) {
        // (Red, Green, Blue) weights from slot 1; Blue isn't carried (no spell instance sets it).
        s15 = (in.dynb.x * t0.r + in.dynb.w * t0.g) * s11;
    }
    var rmask = 0.0;
    if has(sw, R_ADV_MASK) {
        rmask = ray_mask(uv, p.g[6], p.g[7].x);
    } else {
        let e = 4.0 * (1.0 - uv.y) * uv.y;
        rmask = pow(max(e * e, 0.0), p.g[3].z);
    }
    var mb = rmask * s15;
    if has(sw, R_MIDDLE_BAND) {
        mb = mb + vec4<f32>(ray_mask(uv, p.g[8], p.g[7].y) * p.g[7].z);
    }
    let ch = dot(mb, p.g[10]);
    var col = vc.rgb;
    if has(sw, R_TEX_COLOR) {
        col = vc.rgb * mb.rgb;
    }
    if has(sw, R_EMISSIVE) {
        col = col * p.g[2].w;
    } else {
        col = vec3<f32>(0.0);
    }
    // Opacity: particle alpha x channel x near-camera fade x DepthFade (x the two-sided fresnel).
    var o = vc.a * ch * near_cam(in) * ue_depth_fade(in, p.g[11].y);
    let n = facing_normal(in, front);
    let v = normalize(view.world_position - in.world);
    let d = clamp(abs(dot(n, v)), 0.0, 1.0);
    if has(sw, R_FRESNEL_OPACITY) {
        var x = 1.0 - d;
        if has(sw, R_FRESNEL_INVERT) {
            x = d;
        }
        var f = pow(x, p.g[9].x);
        if has(sw, R_FRESNEL_CHEAP) {
            f = mix(p.g[9].y, p.g[9].z, x);
        }
        o = o * f;
    }
    if has(sw, R_U_MASK) {
        o = pow(max((1.0 - uv.x) * uv.x, 0.0), p.g[3].w) * o;
    } else {
        // VFX_MF_FadeBasedOnViewAngle (sensitivity 0 = off: |N.V|^0 = 1).
        o = o * clamp(pow(d, p.g[7].w), 0.0, 1.0);
    }
    return vec4<f32>(col, o);
}

// The UV distortion shared by VFX_MM_PanningMesh and VFX_MM_Warp: the DistortionTexture (tex3,
// a normal map) tiled / panned from (ParticleRandom + DynamicParameter.r) x (1, 5.232), swizzled,
// x (1, -1) x lerp(Min, Max, ParticleRelativeTime) x lerp(1, square edge mask, Mask Distortion Edge).
fn pan_distort(in: VOut, uv: vec2<f32>) -> vec2<f32> {
    if !has(p_flags(), F_TEX3) {
        return uv;
    }
    let r = in.uv1.y + in.dynp.x;
    let duv = tile_and_pan(uv, ue_time1000(), p.g[2].xy, p.g[2].zw, vec2<f32>(r, r * 5.232));
    let n = ue_normal_xy(textureSample(tex3, smp3, duv));
    let k = mix(p.g[3].x, p.g[3].y, in.uv1.x) * mix(1.0, square_edge(uv), p.g[3].z);
    return uv + vec2<f32>(1.0, -1.0) * n.yx * k;
}

// VFX_MM_PanningMesh (the muzzle swirls / cones of Levioso, Accio, Depulso, Diffindo...), its
// Creator Kit graph. tex0 Texture, tex1 Texture2, tex2 Mask, tex3 DistortionTexture.
fn panning_mesh(in: VOut, front: bool) -> vec4<f32> {
    let sw = u32(p.g[5].z + 0.5);
    let vc = in.color;
    let t = ue_time1000();
    var uvd = in.uv;
    if has(sw, P_UV_DISTORT) {
        uvd = pan_distort(in, in.uv);
    }
    let r = in.uv1.y + in.dynp.x;
    var uva = uvd;
    var uvb = uvd;
    if has(sw, P_PANNING) {
        uva = tile_and_pan(uvd, t, p.g[0].xy, p.g[0].zw, vec2<f32>(r, r * 5.232));
        uvb = tile_and_pan(uvd, t, p.g[1].xy, p.g[1].zw, vec2<f32>(r, r * 5.232));
    }
    var t1 = vec4<f32>(1.0);
    if has(p_flags(), F_TEX0) {
        t1 = textureSample(tex0, smp0, uva);
    }
    var a = dot(t1, p.g[6]);
    var cm = t1.rgb;
    if has(sw, P_DUAL) && has(p_flags(), F_TEX1) {
        let t2 = textureSample(tex1, smp1, uvb);
        a = dot(t2, p.g[6]) * a;
        cm = t2.rgb * t1.rgb;
    }
    // VFX_MF_RadialGradient output 2, "Cheap Gradient" (1 centre, 0 edge), as the kit graph wires it.
    var mask = pow(radial_cheap(in.uv), p.g[3].w);
    if has(p_flags(), F_RADIAL_LEGACY) {
        mask = pow(max(4.0 * dot(in.uv - vec2<f32>(0.5), in.uv - vec2<f32>(0.5)), 0.0), p.g[3].w);
    }
    if has(sw, P_USE_MASK) && has(p_flags(), F_TEX2) {
        mask = dot(textureSample(tex2, smp2, in.uv), p.g[7]);
    }
    let l0 = mix(a, a * mask, p.g[4].x);
    var o = vc.a * l0 * near_cam(in) * ue_depth_fade(in, p.g[5].y);
    if has(sw, P_FRESNEL) {
        let n = facing_normal(in, front);
        let v = normalize(view.world_position - in.world);
        let d = clamp(abs(dot(n, v)), 0.0, 1.0);
        if has(sw, P_TWO_SIDED_FRESNEL) {
            o = o * clamp(p.g[4].z * (1.0 - pow(1.0 - d, p.g[4].y)), 0.0, 1.0);
        } else {
            o = o * clamp((1.0 - ue_fresnel(n, v, p.g[4].y, 0.04)) * p.g[4].z, 0.0, 1.0);
        }
    }
    // x VertexColor (the mesh's own colour), the sharp contrast curve, x Alpha.
    let alpha = sharp_hdr(o * in.vcol.r, p.g[4].w, 0.0) * p.g[5].x;
    var col = vc.rgb;
    if has(sw, P_COLOR_REMAP) {
        col = vc.rgb * mix(p.remap_min.rgb, p.remap_max.rgb, cm);
    }
    return vec4<f32>(col, alpha);
}

// VFX_MM_Warp (Stupefy's lightning, Expulso's caustic flash, dust / turbulence smoke), its
// Creator Kit graph: a colour sprite whose UVs a distortion map warps (not a scene refraction).
// tex0 Texture, tex1 Mask, tex3 DistortionTexture.
fn warp_sprite(in: VOut) -> vec4<f32> {
    let sw = u32(p.g[5].z + 0.5);
    let vc = in.color;
    let uvd = pan_distort(in, in.uv);
    let r = in.uv1.y + in.dynp.x;
    var uva = uvd;
    if has(sw, P_PANNING) {
        uva = tile_and_pan(uvd, ue_time1000(), p.g[0].xy, p.g[0].zw, vec2<f32>(r, r * 5.232));
    }
    var tx = vec4<f32>(1.0);
    if has(p_flags(), F_TEX0) {
        tx = textureSample(tex0, smp0, uva);
    }
    let ch = dot(tx, p.g[6]);
    // VFX_MF_RadialGradient output 2, "Cheap Gradient" (1 centre, 0 edge): the unclamped
    // gradient drew Bombarda's caustic flash as a hollow ring bright at the rim.
    var mask = radial_cheap(in.uv);
    if has(p_flags(), F_RADIAL_LEGACY) {
        mask = 4.0 * dot(in.uv - vec2<f32>(0.5), in.uv - vec2<f32>(0.5));
    }
    if has(sw, P_USE_MASK) && has(p_flags(), F_TEX1) {
        mask = dot(textureSample(tex1, smp1, in.uv), p.g[7]);
    }
    let l3 = mix(ch, ch * mask, p.g[3].w);
    let df = l3 * vc.a * near_cam(in) * ue_depth_fade(in, p.g[4].w);
    var a = df;
    if has(sw, P_EROSION) {
        // MF_Alpha_Erosion(mask, alpha, Alpha Min, Alpha Softness).
        let lo = p.g[4].y;
        a = clamp((clamp(l3, 0.0, 1.0) * mix(lo, 1.0, df * df) - lo) / max(p.g[4].z, 0.0001), 0.0, 1.0);
    }
    let alpha = sharp_hdr(a, p.g[4].x, 0.0);
    var col = vc.rgb;
    if has(sw, P_COLOR_REMAP) {
        col = vc.rgb * mix(p.remap_min.rgb, p.remap_max.rgb, tx.rgb);
    }
    if !has(sw, P_EMISSIVE) {
        col = vec3<f32>(0.0);
    }
    return vec4<f32>(col, alpha);
}

@fragment
fn fragment(in: VOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let fam = u32(p.info.x + 0.5);
    let flags = u32(p.info.y + 0.5);
    let blend = u32(p.info.z + 0.5);
    let vc = in.color;
    let t = globals.time;
    var col = vec3<f32>(0.0);
    var alpha = 0.0;

    if fam == 23u {
        // Refraction ports: the refracted scene itself (transmissive phase), no emissive gain.
        return refraction_port(in);
    }
    if fam == 31u {
        return rb_shockwave(in, front);
    }
    if fam == 27u {
        // VFX_MM_Shockwave: the refracted scene + its additive emission (transmissive phase).
        return shockwave(in, front);
    }
    if fam == 47u || fam == 48u || fam == 49u || fam == 50u || fam == 56u {
        // The third pass' refraction ports (ports3.wgsl): the refracted scene + their emission.
        return ports3_distort(fam, in, front);
    }
    if fam == 32u && has(u32(p.g[0].x + 0.5), L_REFRACT) {
        // VFX_MM_lit "Use Refraction": the lit colour over the refracted scene (transmissive phase).
        let r = lit_port(in);
        let lit = finish(r.rgb, r.a, fam, blend, in, front);
        let ior = lit_refraction_ior(in, r.a);
        let sc = refract_view(in, facing_normal(in, front), ior, p.g[5].z);
        return vec4<f32>(mix(sc, lit.rgb, clamp(lit.a, 0.0, 1.0)), 1.0);
    }
    if fam >= 14u {
        // Master-graph ports (spellvfx/masters.rs, ports.rs): their depth and near-camera fades are
        // part of the graph, so `finish` skips its generic ones for these families.
        var r = vec4<f32>(0.0);
        if fam == 14u {
            r = ultra_flare(in, front);
        } else if fam == 15u {
            r = ribbon_unlit(in, front);
        } else if fam == 16u {
            r = panning_mesh(in, front);
        } else if fam == 17u {
            r = warp_sprite(in);
        } else {
            r = port_fragment(fam, in, front);
        }
        return finish(r.rgb, r.a, fam, blend, in, front);
    } else if fam == 1u {
        // Ribbon / panner master.
        let uva = in.uv * p.uv0.xy + p.uv0.zw * t;
        var tx = vec4<f32>(1.0);
        if has(flags, F_TEX0) {
            tx = textureSample(tex0, smp0, rotate_uv(uva, p.uv2.x));
        }
        if has(flags, F_TEX1) {
            let tb = textureSample(tex1, smp1, in.uv * p.uv1.xy + p.uv1.zw * t);
            tx = tx * tb;
        }
        let m = clamp(dot(tx, p.channel), 0.0, 1.0);
        var c = vc.rgb;
        if has(flags, F_TEX_COLOR) {
            c = c * tx.rgb;
        }
        let edge = 4.0 * in.uv.y * (1.0 - in.uv.y);
        let edge_mask = pow(clamp(edge * edge, 0.0, 1.0), max(p.s0.y, 0.01));
        col = c * p.s1.z;
        alpha = m * vc.a * edge_mask * p.s1.y;
    } else if fam == 2u {
        // Glow (VFX_M_BasicGlow / VFX_MM_GlowSharp): radial^power, through HL's soften curve
        // when the instance sets one (emissive carries the mask, × Emissive Boost).
        var g = pow(radial(in.uv), max(p.s0.y, 0.01));
        if has(flags, F_GLOW_SHARP) {
            // VFX_MM_GlowSharp: min(0.01 / r, 1)^1.6 × saturate(1 − r).
            let r = clamp(length(in.uv * 2.0 - vec2<f32>(1.0)), 0.0, 1.0);
            g = pow(min(0.01 / max(r, 0.01), 1.0), 1.6) * (1.0 - r);
            col = vc.rgb * g;
            alpha = 1.0;
        } else if p.uv1.x > 0.0 {
            let s = hl_soften(g * vc.a, p.uv1.x, p.uv1.y);
            col = vc.rgb * s * p.uv1.z;
            alpha = select(clamp(s, 0.0, 1.0), 1.0, blend == 0u);
        } else {
            col = vc.rgb;
            alpha = g * vc.a;
        }
    } else if fam == 6u {
        // Distortion: the opaque scene behind (Bevy's transmissive-phase copy; render.rs draws
        // these materials in that phase so the copy is always taken), offset by the normal map
        // (× strength, particle alpha and a soft radial mask), blended in. Until 2026-10-15 this
        // arm sat inside `fam == 3u` and never ran: distortion drew nothing at all.
        // Without a normal map there is nothing to bend: draw nothing (never a flat scene copy
        // over the translucent effects behind).
        if !has(flags, F_TEX0) {
            discard;
        }
        var mask = radial(in.uv) * vc.a;
        if p.fade.z > 0.5 {
            // MF_Near_Camera_Fade (UE cm), as `finish`.
            mask = mask * clamp((length(in.world - view.world_position) * 100.0 - p.fade.x) / max(p.fade.y, 0.01), 0.0, 1.0);
        }
        // Most of a distortion sprite / sphere is its soft fringe: no fetch, no blend there.
        if mask < 0.02 {
            discard;
        }
        let nrm = textureSampleLevel(tex0, smp0, in.uv * p.uv0.xy + p.uv0.zw * globals.time, 0.0).xy * 2.0 - vec2<f32>(1.0);
        let suv = (in.clip.xy - view.viewport.xy) / view.viewport.zw;
        let uv = clamp(suv + nrm * p.s1.z * 0.05 * mask, vec2<f32>(0.0), vec2<f32>(1.0));
        let scene = textureSampleLevel(view_transmission_texture, view_transmission_sampler, uv, 0.0).rgb;
        return vec4<f32>(scene, clamp(mask * 2.0, 0.0, 1.0));
    } else if fam == 3u {
        if has(flags, F_ULTRA) {
            // VFX_MM_UltraFlare: edge mask (V across the ring) × shape texture; colour runs from
            // FlareColorEdge to FlareColorCenter with the edge mask.
            var e = radial(in.uv);
            if has(flags, F_TEX0) {
                e = textureSample(tex0, smp0, in.uv).r;
            }
            var t = 1.0;
            if has(flags, F_TEX1) {
                t = textureSample(tex1, smp1, in.uv * p.uv0.xy + p.uv0.zw * globals.time).r;
            }
            let m = clamp(e * t, 0.0, 1.0);
            col = vc.rgb * mix(p.remap_max.rgb, p.remap_min.rgb, e) * m;
            alpha = m * vc.a * p.s1.y;
            return finish(col, alpha, fam, blend, in, front);
        }
        if has(flags, F_SHOCK) {
            // VFX_MM_Shockwave: a band of Width around the wipe position (dynamic param x) across
            // V, masked by panned noise, with a tightened edge glow.
            var wipe = in.dynp.x;
            if wipe <= 0.0 || wipe >= 1.0 {
                wipe = 0.5;
            }
            let band = clamp(1.0 - abs(in.uv.y - wipe) / max(p.uv2.x * 0.5, 0.01), 0.0, 1.0);
            var n = 1.0;
            if has(flags, F_TEX0) {
                n = textureSample(tex0, smp0, in.uv * p.uv0.xy + p.uv0.zw * globals.time).r;
            }
            let edge = pow(band, 1.0 / max(p.uv2.y, 0.05));
            col = vc.rgb * (p.remap_max.rgb * p.uv2.w * band * n + p.remap_min.rgb * edge * p.uv2.z * 0.02);
            alpha = clamp(band * n, 0.0, 1.0) * vc.a;
            return finish(col, alpha, fam, blend, in, front);
        }
        if has(flags, F_HALO) && has(flags, F_TEX0) {
            // VFX_MM_CandleFlame: (Emissive Scale × tex.rgb + tex.a × HaloColor) × particle colour,
            // opacity = particle alpha (clamped sampler).
            let s = textureSample(tex0, smp0, clamp(in.uv, vec2<f32>(0.0), vec2<f32>(1.0)));
            col = vc.rgb * (s.rgb * p.s1.z + s.a * p.remap_min.rgb);
            alpha = vc.a;
            return finish(col, alpha, fam, blend, in, front);
        }
        if has(flags, F_RAY) {
            // VFX_PM_Ray_2Sided: emissive = particle colour, opacity = particle alpha × ray mask
            // (its two-sided fresnel with cheap contrast 0..1 is ~1 on a camera-facing sprite).
            col = vc.rgb * p.s1.z;
            alpha = vc.a * ray_mask(in.uv, p.uv2, p.s0.y);
            return finish(col, alpha, fam, blend, in, front);
        }
        // Flash / flare: lens-flare masters multiply their colour-and-alpha map (rgb × a);
        // Flash_Soften masks with a texture's red; texture-less ones use a sphere mask.
        var m = vec3<f32>(radial(in.uv));
        if has(flags, F_TEX0) {
            let s = textureSample(tex0, smp0, in.uv);
            if has(flags, F_TEX_COLOR) {
                m = s.rgb * s.a;
            } else {
                m = vec3<f32>(s.r);
            }
        }
        if has(flags, F_SPHERE) {
            m = m * radial(in.uv);
        }
        if p.uv1.x > 0.0 {
            // VFX_MF_SoftenAndFade on the mask (Flash_Soften, LensFlare masters).
            m = vec3<f32>(hl_soften(m.r * vc.a, p.uv1.x, p.uv1.y), hl_soften(m.g * vc.a, p.uv1.x, p.uv1.y), hl_soften(m.b * vc.a, p.uv1.x, p.uv1.y));
        }
        if has(flags, F_DIRT) && has(flags, F_TEX1) {
            // Lens dirt (the master's "Use Dirt Mask" branch): the dirt map in screen space,
            // rgb × a, lerped in by Dirt Mask Intensity (s0.z); Dirt Mask Tiling in s0.w.
            let suv = (in.clip.xy - view.viewport.xy) / view.viewport.zw;
            let d = textureSample(tex1, smp1, suv * p.s0.w);
            m = m * mix(vec3<f32>(1.0), d.rgb * d.a, p.s0.z);
        }
        col = vc.rgb * m * p.s1.z;
        if has(flags, F_TWO_COLOR) {
            // VFX_MM_UltraFlare: edge → centre colour across the radial falloff.
            col = col * mix(p.remap_min.rgb, p.remap_max.rgb, radial(in.uv));
        }
        alpha = vc.a;
        if p.uv1.x > 0.0 {
            alpha = select(clamp(max(m.r, max(m.g, m.b)), 0.0, 1.0), 1.0, blend == 0u);
        }
    } else if fam == 7u {
        // Fresnel shell: thin in the middle, bright at the silhouette.
        let v = normalize(view.world_position - in.world);
        var n = normalize(in.normal);
        if !front {
            n = -n;
        }
        let f = pow(clamp(1.0 - abs(dot(n, v)), 0.0, 1.0), max(p.s0.y, 0.01));
        var tint = p.remap_max.rgb;
        if has(flags, F_TEX0) {
            // Iridescence: the texture looked up by the view direction (VFX_MM_Bubble).
            tint = tint * textureSample(tex0, smp0, v.xz * 0.5 + vec2<f32>(0.5)).rgb;
        }
        col = vc.rgb * tint;
        alpha = vc.a * f * p.s1.y;
    } else if fam == 9u {
        // VFX_MM_Bubble (Protego's shell), as HL's graph.
        let v = normalize(view.world_position - in.world);
        var n = normalize(in.normal);
        if !front {
            n = -n;
        }
        // UE's CameraVectorWS (UE axes: x, z-forward-is-y, y-up-is-z).
        let cv = vec3<f32>(v.x, v.z, v.y);
        // Iridescence normal map (UE unpacks to -1..1), tiled and panned.
        var nm = vec2<f32>(0.0);
        if has(flags, F_TEX2) {
            nm = textureSample(tex2, smp2, in.uv * p.uv0.xy + p.uv0.zw * t).rg * 2.0 - vec2<f32>(1.0);
        }
        var ta = vec3<f32>(1.0);
        var tb = vec3<f32>(1.0);
        if has(flags, F_TEX0) {
            ta = textureSample(tex0, smp0, cv.xy + vec2<f32>(nm.x)).rgb;
        }
        if has(flags, F_TEX1) {
            tb = textureSample(tex1, smp1, cv.yz + vec2<f32>(nm.y)).rgb;
        }
        var diffuse = vec3<f32>(1.0);
        if has(flags, F_TEX3) {
            diffuse = textureSample(tex3, smp3, in.uv).rgb;
        }
        let f_lerp = ue_fresnel(n, v, p.s0.x, p.s1.x);
        let f_col = ue_fresnel(n, v, p.s0.y, p.s1.y);
        let f_mask = ue_fresnel(n, v, p.s0.z, p.s1.z);
        col = p.remap_max.rgb * vc.rgb * (ta + tb);
        var o = vc.a * diffuse * (mix(ta, tb, f_lerp) * f_col);
        if p.s1.w > 0.5 {
            o = o * f_mask;
        }
        // A vec3 into the scalar Opacity input: its first component.
        alpha = o.r * p.s0.w;
    } else if fam == 10u {
        // VFX_M_ProtegoShield_WaveLines, as HL's graph.
        let v = normalize(view.world_position - in.world);
        var n = normalize(in.normal);
        if !front {
            n = -n;
        }
        let un = in.uv * p.s0.x;
        var noise = vec2<f32>(0.0);
        if has(flags, F_TEX1) {
            let n1 = textureSample(tex1, smp1, vec2<f32>(un.x + t * p.uv0.x, in.uv.y + t * p.uv0.y)).rg;
            let n2 = textureSample(tex1, smp1, vec2<f32>(un.x + t * p.uv0.z, in.uv.y + 2.0 * t * p.uv0.w)).rg;
            noise = (n1 + n2) * p.s0.y;
        }
        var ring = vec3<f32>(1.0);
        if has(flags, F_TEX0) {
            ring = textureSample(tex0, smp0, noise + vec2<f32>(in.uv.x + p.s0.z, in.uv.y + 0.5 * t - 0.1)).rgb;
        }
        col = vc.rgb * ring;
        // DepthFade(200 cm) runs in finish(); the rim: Fresnel(exponent, base 0.001).
        alpha = vc.a * ring.r * ue_fresnel(n, v, p.s0.w, 0.001);
    } else if fam == 11u {
        // VFX_MM_AOE_Blast_01 (Protego's intersection sphere), as HL's graph.
        let v = normalize(view.world_position - in.world);
        var n = normalize(in.normal);
        if !front {
            n = -n;
        }
        let d = clamp(abs(dot(n, v)), 0.0, 1.0);
        var wisps = 0.0;
        if has(flags, F_TEX0) {
            wisps = textureSample(tex0, smp0, in.uv * p.uv0.xy + p.uv0.zw * t).r;
        }
        // MF_Fresnel_TwoSided with cheap contrast: lerp(dark, bright, 1 - |N.V|) (or |N.V|
        // inverted).
        let rim = mix(p.s1.x, p.s1.y + wisps * p.s1.z, 1.0 - d);
        let rim_p = pow(max(rim, 0.0), p.s0.x);
        let meet = pow(1.0 - ue_depth_fade(in, p.uv1.w + wisps * p.s1.w), p.s0.y);
        var fx = 1.0 - d;
        if has(flags, F_INVERT) {
            fx = d;
        }
        let inner = pow(max(mix(p.uv1.x, p.uv1.y, fx), 0.0), p.s0.z) * pow(ue_depth_fade(in, p.uv2.x), p.s0.w);
        var noise = 0.0;
        if has(flags, F_TEX1) {
            noise = pow(textureSample(tex1, smp1, in.uv).r, p.uv1.z);
        }
        col = p.remap_max.rgb * vc.rgb;
        alpha = max(rim_p, meet) * inner * (1.0 - noise) * vc.a;
    } else if fam == 12u {
        // VFX_MM_Radial_Blur_Refract_Glow (Protego's glow sphere), its emissive as HL's graph.
        let v = normalize(view.world_position - in.world);
        var n = normalize(in.normal);
        if !front {
            n = -n;
        }
        let x = 1.0 - clamp(abs(dot(n, v)), 0.0, 1.0);
        let b = clamp(p.s0.x, 0.01, 0.99);
        var f = 0.0;
        if x < b {
            f = mix(p.s0.w, 1.0, pow(x / b, max(p.s0.y, 0.01)));
        } else {
            f = pow(max((1.0 - x) / (1.0 - b), 0.0), max(p.s0.z, 0.01));
        }
        var noise = 1.0;
        if has(flags, F_TEX0) && p.s1.z > 0.5 {
            // HL's fake 3D noise: the tiling noise looked up by world position / Noise Size.
            let w = in.world * 100.0 / max(p.s1.y, 1.0);
            noise = textureSample(tex0, smp0, w.xz + vec2<f32>(w.y * 0.37, -w.y * 0.21)).r * p.s1.x;
        }
        col = vc.rgb * noise * in.dynp.w * vc.a;
        alpha = f;
    } else if fam == 8u {
        // Solid debris: textured albedo, lit below.
        var c = vec3<f32>(1.0);
        if has(flags, F_TEX0) {
            c = textureSample(tex0, smp0, in.uv).rgb;
        }
        col = c * vc.rgb * p.remap_max.rgb;
        alpha = vc.a;
    } else if fam == 13u {
        // VFX_MM_LightShaft_AngleFade (beacon light pillars), as its Creator Kit graph.
        var sm = vec3<f32>(1.0);
        if has(flags, F_TEX0) {
            sm = textureSample(tex0, smp0, in.uv * p.uv0.xy + p.uv0.zw * t).rgb;
        }
        if has(flags, F_TEX1) {
            var nz = textureSample(tex1, smp1, in.uv * p.uv1.xy + p.uv1.zw * t).rgb * p.s1.x;
            if has(flags, F_TEX2) {
                nz = nz + textureSample(tex2, smp2, in.uv * p.uv2.xy + p.uv2.zw * t).rgb * p.s1.y;
            }
            sm = sm * nz;
        }
        col = p.remap_max.rgb * sm * vc.rgb;
        // Angle-biased fade: the normal (flipped on back faces, TwoSidedSign) against the camera
        // vector, so the shaft's edge-on sides fade out.
        let v = normalize(view.world_position - in.world);
        var n = normalize(in.normal);
        if !front {
            n = -n;
        }
        alpha = sm.r * p.s1.z * vc.a * clamp(dot(n, v), 0.0, 1.0);
    } else if fam == 4u {
        // Wispy vapor ribbons (tubes): texture.r × particle alpha, colour × that, opacity also
        // fades where the tube turns away from the camera.
        let uva = rotate_uv(in.uv, p.uv2.x) * p.uv0.xy + p.uv0.zw * t;
        var r = 1.0;
        if has(flags, F_TEX0) {
            r = textureSample(tex0, smp0, uva).r;
        }
        let a = r * vc.a;
        col = vc.rgb * a;
        var fade = 1.0;
        if p.uv2.w > 0.5 {
            let v = normalize(view.world_position - in.world);
            var n = normalize(in.normal);
            if !front {
                n = -n;
            }
            fade = clamp(pow(clamp(abs(dot(n, v)), 0.0, 1.0), max(p.uv2.z, 0.01)), 0.0, 1.0);
        }
        // HL feeds this master's emissive (a vec3) into the scalar opacity input: its red.
        alpha = clamp(col.r, 0.0, 1.0) * fade;
    } else {
        // VFX_MM_Main (and lit smoke), as HL's graph: colour = particle.rgb ×
        // lerp(RemapMin, RemapMax, texture.rgb ^ RemapExp) (or the sphere mask), opacity =
        // MF_Gain(mask × particle.a × near-camera fade [→ MF_Alpha_Erosion]) where mask is
        // the AlphaChannel of the texture (default its alpha).
        var m = 1.0;
        var cm = vec3<f32>(1.0);
        if has(flags, F_TEX0) {
            var s = textureSample(tex0, smp0, in.uv);
            // ParticleSubUV with the renderer's sub-image blend: frame A → B by the index's
            // fraction (0 when the renderer doesn't blend).
            let sb = textureSample(tex0, smp0, in.sub.xy);
            s = mix(s, sb, clamp(in.sub.z, 0.0, 1.0));
            if has(flags, F_ATLAS) {
                // VFX_MF_FlipbookAtlas(clock x FlipbookSpeed + DynamicParameter.r + ParticleRandom,
                // Rows, Columns); the clock is RelativeTime with ParticleRelativeTime on.
                let clock = select(ue_time1000(), in.uv1.x, p.g[0].w > 0.5);
                s = textureSample(tex0, smp0, flipbook_atlas(clock * p.g[0].x + in.dynp.x + in.uv1.y, p.g[0].y, p.g[0].z, in.uv));
            }
            m = clamp(dot(s, p.channel), 0.0, 1.0);
            cm = s.rgb;
        }
        if has(flags, F_SPHERE) {
            m = pow(radial(in.uv), max(p.s0.y, 0.01));
            cm = vec3<f32>(m);
        }
        if has(flags, F_TEX_COLOR) {
            let r = pow(max(cm, vec3<f32>(0.0)), vec3<f32>(max(p.s0.x, 0.01)));
            col = vc.rgb * mix(p.remap_min.rgb, p.remap_max.rgb, r);
        } else {
            col = vc.rgb;
        }
        var a = m * vc.a;
        if has(flags, F_EROSION) {
            // MF_Alpha_Erosion, as its Creator Kit graph: MF_Unlerp(saturate(mask) ×
            // lerp(Alpha Min, 1, A²), Alpha Min, Alpha Min + Softness), where VFX_MM_Main feeds
            // A = mask × particle.a × Alpha Erosion Multiplier. A zero mask always clips to 0.
            // Our old stand-in, (mask − (1 − particle.a)) / softness + Alpha Min, lifted a faint
            // texture background to near-opaque while particle.a × multiplier ≥ 1 (the first
            // frames of a burst): Stupefy's blocked-impact flairs (VFX_MI_StupifyImpactFlairs,
            // multiplier 2) flashed as hard-edged red squares (trailer dv2).
            let am = m * vc.a * p.s1.w;
            let lo = p.s0.z;
            let soft = max(p.s0.w, 0.0001);
            a = clamp((m * mix(lo, 1.0, am * am) - lo) / soft, 0.0, 1.0);
        }
        if has(flags, F_USE_ALPHA) {
            alpha = hl_gain(clamp(a, 0.0, 1.0), max(p.s1.x, 0.01));
        } else {
            alpha = 0.0;
        }
        alpha = alpha * p.s1.y;
        if has(flags, F_LITRAIN) {
            // VFX_MM_LitRain (HL's snowflakes, VFX_MI_LitSnow), as its Creator Kit graph: BaseColor
            // is the parameter alone (the particle's colour only feeds opacity through its alpha);
            // opacity × max(dot(camera → pixel, light direction)^falloff, Minimum opacity), so
            // flakes against the sun / moon glint. SkyAtmosphereLightDirection: the brightest
            // non-pseudo directional light's direction stands in.
            col = p.remap_max.rgb;
            let vdir = normalize(in.world - view.world_position);
            var sun = 0.0;
            for (var i = 0u; i < lights.n_directional_lights; i = i + 1u) {
                let l = lights.directional_lights[i];
                if (l.flags & 16u) != 0u { continue; }
                sun = max(sun, pow(clamp(dot(vdir, l.direction_to_light), 0.0, 1.0), max(p.s0.x, 0.01)));
            }
            alpha = alpha * max(sun, p.s0.y);
        }
    }

    return finish(col, alpha, fam, blend, in, front);
}

// Common tail: soft-particle and near-camera fades, lighting / emissive gain, blend output.
fn finish(col_in: vec3<f32>, alpha_in: f32, fam: u32, blend: u32, in: VOut, front: bool) -> vec4<f32> {
    // Negative colours (curves overshooting below zero) would subtract in additive blending.
    let col = max(col_in, vec3<f32>(0.0));
    var alpha = alpha_in;
#ifdef DEPTH_PREPASS
    if p.fade.w > 0.0 && fam < 14u {
        // HL's DepthFade (soft particles): fade where the particle meets the scene behind it.
        // Only with a depth prepass on the camera (render settings decide; none = no fade).
        let scene_z = view_transformations::depth_ndc_to_view_z(prepass_utils::prepass_depth(in.clip, 0u));
        let part_z = view_transformations::position_world_to_view(in.world).z;
        alpha = alpha * clamp((part_z - scene_z) * 100.0 / p.fade.w, 0.0, 1.0);
    }
#endif
    if p.fade.z > 0.5 && fam < 14u {
        // MF_Near_Camera_Fade (UE cm).
        let d = length(in.world - view.world_position) * 100.0;
        alpha = alpha * clamp((d - p.fade.x) / p.fade.y, 0.0, 1.0);
    }
    alpha = clamp(alpha, 0.0, 1.0);
    var e = col;
    if fam == 5u || fam == 8u || p.info.w > 0.5 {
        // Lit smoke / debris / lit ribbons: HL's BaseColor under the scene's own lights — every directional
        // light (sun, moon; Lambert, wrapped so back-lit smoke still catches light) plus the
        // ambient — at the view's exposure, like Bevy's own PBR diffuse.
        var n = normalize(in.normal);
        if dot(port_n, port_n) > 0.0 {
            // A lit port's normal-mapped normal (already facing the viewer).
            n = port_n;
        } else if p.exposure.z > 0.5 {
            // UE's TwoSidedSign for lit translucency: the normal faces the viewer. Sprite quads
            // are wound clockwise on screen (every sprite is a back face), so the `front` flip
            // turned camera-facing sprites away from the camera and lit them from behind: HL's
            // lit waterfall spray (PMI_lit_*, Cascade day check) drew as dark haze against the
            // sunlit water. Set for Cascade emitters only (`view_face_for`: Niagara spell smoke
            // went near-black with it). `OPENHL_SPELLVFX_LIT_VIEWFACE=0` keeps the `front` flip.
            if dot(n, view.world_position - in.world) < 0.0 {
                n = -n;
            }
        } else if !front {
            n = -n;
        }
        // A port's UE GBuffer terms (ports3.wgsl `port_*`): metallic / specular / roughness (GGX
        // direct specular), AO on the ambient, and MSM_Subsurface / MSM_TwoSidedFoliage transmission.
        let vdir = normalize(view.world_position - in.world);
        let pbr = port_rough >= 0.0;
        var dcol = col;
        var scol = vec3<f32>(0.0);
        if pbr {
            dcol = col * (1.0 - port_metal);
            scol = mix(vec3<f32>(0.08 * port_spec), col, port_metal);
        }
        var irr = lights.ambient_color.rgb * port_ao;
        var direct = vec3<f32>(0.0);
        for (var i = 0u; i < lights.n_directional_lights; i = i + 1u) {
            let l = lights.directional_lights[i];
            // OpenHL: HL pseudo lights (directional flag bit 4) light no surface.
            if (l.flags & 16u) != 0u { continue; }
            let ld = l.direction_to_light;
            let wrap = clamp((dot(n, ld) + 0.5) / 1.5, 0.0, 1.0);
            irr = irr + l.color.rgb * wrap * 0.31830988 * port_dir;
            if pbr {
                direct = direct + l.color.rgb * port_ggx(n, vdir, ld, scol, port_rough);
            }
            if port_sss_mode != 0u {
                direct = direct + l.color.rgb * port_transmission(n, vdir, ld) * port_sss;
            }
        }
        e = (dcol * irr + direct) * view.exposure * p.exposure.y + port_em * p.exposure.x;
    } else {
        e = col * p.exposure.x;
    }
    // Kept finite and inside the Rgba16Float range (dungeon-render 2026-10-16: an Inf / NaN texel is
    // carried over the whole frame by TAA's history and bloom's mips).
    e = clamp(select(vec3<f32>(0.0), e, e == e), vec3<f32>(0.0), vec3<f32>(65504.0));
    if blend == 0u {
        return vec4<f32>(e * alpha, 0.0);
    }
    if blend == 3u {
        return vec4<f32>(mix(vec3<f32>(1.0), col, alpha), 1.0);
    }
    if blend == 2u && alpha < 0.33 {
        discard;
    }
    return vec4<f32>(e, alpha);
}
