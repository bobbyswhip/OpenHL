// A postprocessing shader that implements volumetric fog via raymarching and
// sampling directional light shadow maps.
//
// The overall approach is a combination of the volumetric rendering in [1] and
// the shadow map raymarching in [2]. First, we raytrace the AABB of the fog
// volume in order to determine how long our ray is. Then we do a raymarch, with
// physically-based calculations at each step to determine how much light was
// absorbed, scattered out, and scattered in. To determine in-scattering, we
// sample the shadow map for the light to determine whether the point was in
// shadow or not.
//
// [1]: https://www.scratchapixel.com/lessons/3d-basic-rendering/volume-rendering-for-developers/intro-volume-rendering.html
//
// [2]: http://www.alexandre-pestana.com/volumetric-lights/

#import bevy_core_pipeline::fullscreen_vertex_shader::FullscreenVertexOutput
#import bevy_pbr::atmosphere::{
    functions::{calculate_visible_sun_ratio, clamp_to_surface},
    bruneton_functions::transmittance_lut_r_mu_to_uv,
}
#import bevy_pbr::mesh_functions::{get_world_from_local, mesh_position_local_to_clip}
#import bevy_pbr::mesh_view_bindings::{
    globals, lights, view, clustered_lights,
    atmosphere, atmosphere_transmittance_texture, atmosphere_transmittance_sampler
}
#import bevy_pbr::mesh_view_types::{
    DIRECTIONAL_LIGHT_FLAGS_VOLUMETRIC_BIT,
    POINT_LIGHT_FLAGS_SHADOWS_ENABLED_BIT,
    POINT_LIGHT_FLAGS_VOLUMETRIC_BIT,
    POINT_LIGHT_FLAGS_SPOT_LIGHT_Y_NEGATIVE,
    POINT_LIGHT_FLAGS_SPOT_LIGHT_BIT,
}
#import bevy_pbr::shadow_sampling::{
    sample_shadow_map_hardware,
    sample_shadow_cubemap,
    sample_shadow_map,
    SPOT_SHADOW_TEXEL_SIZE
}
#import bevy_pbr::shadows::{get_cascade_index, world_to_directional_light_local}
#import bevy_pbr::utils::interleaved_gradient_noise
#import bevy_pbr::view_transformations::{
    depth_ndc_to_view_z,
    frag_coord_to_ndc,
    position_ndc_to_view,
    position_ndc_to_world,
    position_view_to_world
}
#import bevy_render::maths::orthonormalize
#import bevy_pbr::clustered_forward as clustering
#import bevy_pbr::lighting::getDistanceAttenuation;
// OpenHL patch (RC32): the light textures (view binding arrays, clustered decal bindings 5..7).
#import bevy_pbr::mesh_view_bindings as openhl_vb
#import bevy_pbr::lighting as openhl_lighting

// The GPU version of [`VolumetricFog`]. See the comments in
// `volumetric_fog/mod.rs` for descriptions of the fields here.
struct VolumetricFog {
    clip_from_local: mat4x4<f32>,
    uvw_from_world: mat4x4<f32>,
    far_planes: array<vec4<f32>, 6>,
    fog_color: vec3<f32>,
    light_tint: vec3<f32>,
    ambient_color: vec3<f32>,
    ambient_intensity: f32,
    step_count: u32,
    bounding_radius: f32,
    absorption: f32,
    scattering: f32,
    density_factor: f32,
    density_texture_offset: vec3<f32>,
    scattering_asymmetry: f32,
    light_intensity: f32,
    jitter_strength: f32,
    // OpenHL patch: HL's fog source terms and near fade.
    openhl_ambient: vec3<f32>,
    openhl_near_start: f32,
    openhl_emissive: vec3<f32>,
    openhl_near_full: f32,
    // OpenHL patch (forest-mood 2026-10-16): UE's froxel-grid terms (render.rs / bevy_light
    // OpenhlFogVolumeTerms): x depth distribution scale (0 = uniform steps), y extinction share
    // on the background, z sun lit outside its cascades, w no light self-shadowing.
    openhl_march: vec4<f32>,
    // HL DirectionalInscatteringColor (xyz, Bevy units).
    openhl_dir_inscatter: vec4<f32>,
    // HL density noise (NoiseMinFactor, NoiseMaxFactor, NoiseTilingSize cm, on > 0).
    openhl_noise: vec4<f32>,
    // Noise offset (UE cm xyz), StepMin (w).
    openhl_noise_offset: vec4<f32>,
    // StepMax (x).
    openhl_noise_step: vec4<f32>,
    // OpenHL patch (render lead v22): volumetric local light indices (x = count; 0xFFFFFFFF =
    // loop the cluster, stock).
    openhl_vol_count: vec4<u32>,
    openhl_vol_lights: array<vec4<u32>, 4>,
#ifdef OPENHL_GROUND_FOG
    // OpenHL patch: HL ground fog (`bevy_light::OpenhlGroundFog`, see its params layout).
    openhl_gf_local_from_world: mat4x4<f32>,
    openhl_gf: array<vec4<f32>, 14>,
#endif
}

// OpenHL patch (RC32): the fog's group is 2 when the view's binding arrays (light textures) sit at
// 1 (render.rs `openhl_light_textures`, OPENHL_VOLFOG_LIGHT_TEXTURES=0 = 1, stock).
@group(#{OPENHL_FOG_GROUP}) @binding(0) var<uniform> volumetric_fog: VolumetricFog;

#ifdef MULTISAMPLED
@group(#{OPENHL_FOG_GROUP}) @binding(1) var depth_texture: texture_depth_multisampled_2d;
#else
@group(#{OPENHL_FOG_GROUP}) @binding(1) var depth_texture: texture_depth_2d;
#endif

#ifdef DENSITY_TEXTURE
@group(#{OPENHL_FOG_GROUP}) @binding(2) var density_texture: texture_3d<f32>;
@group(#{OPENHL_FOG_GROUP}) @binding(3) var density_sampler: sampler;
#endif  // DENSITY_TEXTURE

// 1 / (4π)
const FRAC_4_PI: f32 = 0.07957747154594767;

struct Vertex {
    @builtin(instance_index) instance_index: u32,
    @location(0) position: vec3<f32>,
}

@vertex
fn vertex(vertex: Vertex) -> @builtin(position) vec4<f32> {
    return volumetric_fog.clip_from_local * vec4<f32>(vertex.position, 1.0);
}

// The common Henyey-Greenstein asymmetric phase function [1] [2].
//
// This determines how much light goes toward the viewer as opposed to away from
// the viewer. From a visual point of view, it controls how the light shafts
// appear and disappear as the camera looks at the light source.
//
// [1]: https://www.scratchapixel.com/lessons/3d-basic-rendering/volume-rendering-for-developers/ray-marching-get-it-right.html
//
// [2]: https://www.pbr-book.org/4ed/Volume_Scattering/Phase_Functions#TheHenyeyndashGreensteinPhaseFunction
fn henyey_greenstein(neg_LdotV: f32) -> f32 {
    let g = volumetric_fog.scattering_asymmetry;
    let denom = 1.0 + g * g - 2.0 * g * neg_LdotV;
    return FRAC_4_PI * (1.0 - g * g) / (denom * sqrt(denom));
}

// OpenHL patch: HL `WLightScatteringCS` fades the fog's in-scattering (not its extinction) in
// by camera distance: smoothstep(NearDistance.x, NearDistance.y, |P - camera|).
fn openhl_near_fade(P_world: vec3<f32>) -> f32 {
    let s = volumetric_fog.openhl_near_start;
    let f = volumetric_fog.openhl_near_full;
    if (f <= 0.0) {
        return 1.0;
    }
    let t = saturate((length(P_world - view.world_position) - s) / max(f - s, 1e-3));
    return t * t * (3.0 - 2.0 * t);
}

// OpenHL patch (forest-mood 2026-10-16): UE 4.27's froxel slice distribution
// (`GetVolumetricFogGridZParams`, VolumetricFog.cpp: `slice = log2(z·B + O) · S`, S =
// `r.VolumetricFog.DepthDistributionScale` 32, 128 slices, a 9.5 cm near offset; the shader's
// `ComputeDepthFromZSlice` = `(exp2(slice / S) − O) / B`). Our `n` steps are spread over the 128
// slices, so the first steps are metres apart and the last tens of metres, as UE's grid is.
// `u` = step / n in 0..1, `far` = the ray's length to the hull (m); depth 0 at the ray start.
fn openhl_ue_depth(u: f32, far: f32, scale: f32) -> f32 {
    let n = 0.095;
    let f = max(far, n + 1e-3);
    let e = exp2(127.0 / scale);
    let o = (f - n * e) / (f - n);
    let b = (1.0 - o) / n;
    return clamp((exp2(u * 127.0 / scale) - o) / b, 0.0, f) - n;
}

// The march segment of `step`: (start distance along the ray, length), both metres; length 0 when
// the segment starts past the scene depth. Stock: uniform steps of `step_size`. UE path
// (`openhl_march.x` > 0): the slice distribution over the hull length, clipped to the scene.
fn openhl_segment(step: u32, step_count: u32, step_size: f32, ray_len: f32, hull_len: f32) -> vec2<f32> {
    let scale = volumetric_fog.openhl_march.x;
    if (scale <= 0.0) {
        return vec2(f32(step) * step_size, step_size);
    }
    let n = f32(step_count);
    // The slices are spread over the pixel's own ray (to the scene), floored at
    // `openhl_noise_step.y` metres (the client's 60 m: the RC43 box), capped at the hull: a room's
    // wall at 20 m keeps every step inside the room (UE's 128 slices resolve that; 32 over 500 m
    // would not), the sky still gets the full distance.
    let far = min(max(ray_len, volumetric_fog.openhl_noise_step.y), hull_len);
    let t0 = openhl_ue_depth(f32(step) / n, far, scale);
    let t1 = openhl_ue_depth(f32(step + 1u) / n, far, scale);
    if (t0 >= ray_len) {
        return vec2(t0, 0.0);
    }
    return vec2(t0, min(t1, ray_len) - t0);
}

// HL `Fog.VolumetricNoise` (kit VolumetricFog.usf MaterialSetupCS line 132):
// `GlobalDensity *= lerp(NoiseMin, NoiseMax, smoothstep(StepMin, StepMax,
//   GradientNoise3D_TEX((WorldPosition − NoiseOffset) / NoiseTilingSize) · 0.5 + 0.5))`.
// UE's GradientNoise3D_TEX is a texture-based Perlin noise; this is a hash-based Perlin of the same
// class (gradient noise, −1..1, features one tiling size apart). World position in UE cm.
fn openhl_grad3(p: vec3<f32>) -> vec3<f32> {
    let q = vec3(
        dot(p, vec3(127.1, 311.7, 74.7)),
        dot(p, vec3(269.5, 183.3, 246.1)),
        dot(p, vec3(113.5, 271.9, 124.6)));
    return -1.0 + 2.0 * fract(sin(q) * 43758.5453123);
}

fn openhl_gradient_noise(p: vec3<f32>) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    let c000 = dot(openhl_grad3(i + vec3(0.0, 0.0, 0.0)), f - vec3(0.0, 0.0, 0.0));
    let c100 = dot(openhl_grad3(i + vec3(1.0, 0.0, 0.0)), f - vec3(1.0, 0.0, 0.0));
    let c010 = dot(openhl_grad3(i + vec3(0.0, 1.0, 0.0)), f - vec3(0.0, 1.0, 0.0));
    let c110 = dot(openhl_grad3(i + vec3(1.0, 1.0, 0.0)), f - vec3(1.0, 1.0, 0.0));
    let c001 = dot(openhl_grad3(i + vec3(0.0, 0.0, 1.0)), f - vec3(0.0, 0.0, 1.0));
    let c101 = dot(openhl_grad3(i + vec3(1.0, 0.0, 1.0)), f - vec3(1.0, 0.0, 1.0));
    let c011 = dot(openhl_grad3(i + vec3(0.0, 1.0, 1.0)), f - vec3(0.0, 1.0, 1.0));
    let c111 = dot(openhl_grad3(i + vec3(1.0, 1.0, 1.0)), f - vec3(1.0, 1.0, 1.0));
    let x00 = mix(c000, c100, u.x);
    let x10 = mix(c010, c110, u.x);
    let x01 = mix(c001, c101, u.x);
    let x11 = mix(c011, c111, u.x);
    let y0 = mix(x00, x10, u.y);
    let y1 = mix(x01, x11, u.y);
    return mix(y0, y1, u.z);
}

fn openhl_noise_factor(P_world: vec3<f32>) -> f32 {
    let s = volumetric_fog.openhl_noise;
    if (s.w <= 0.0 || s.z <= 0.0) {
        return 1.0;
    }
    // Bevy (x, y, z) m → UE (x, z, y) cm.
    let p_ue = vec3(P_world.x, P_world.z, P_world.y) * 100.0 - volumetric_fog.openhl_noise_offset.xyz;
    let n01 = openhl_gradient_noise(p_ue / s.z) * 0.5 + 0.5;
    let t = smoothstep(volumetric_fog.openhl_noise_offset.w, max(volumetric_fog.openhl_noise_step.x, volumetric_fog.openhl_noise_offset.w + 1e-3), n01);
    return mix(s.x, s.y, t);
}

#ifdef OPENHL_GROUND_FOG
// OpenHL patch: HL's ground fog, a node-for-node port of `MM_VolFog_3D` (an MD_Volume material,
// kit /Game/VFX/MasterMaterials/Volume) as UE voxelizes it into the volumetric fog
// (kit Engine/Shaders/Private/VolumetricFogVoxelization.usf `VoxelizePS`):
// - extinction = SubsurfaceColor.r clamped to 0..65000, × UnitScale 1/100 per cm (= per metre),
//   × the slice fade (1 - saturate((depth / MaxDistance - 0.6) / 0.4))³;
// - scattering = saturate(BaseColor) × extinction, absorption = extinction - luminance(scattering);
// - `Is Weather` and `Player Interaction` off (the ripple RT term is not ported).
// Graph units are UE cm; `Power` is UE's ClampedPow; MF_Fit / MF_LinearRamp as in the kit.

fn openhl_gf_ue(p: vec3<f32>) -> vec3<f32> {
    return volumetric_fog.openhl_gf[0].xyz + vec3(p.x, p.z, p.y) * 100.0;
}

fn openhl_gf_pow(x: f32, y: f32) -> f32 {
    return pow(max(abs(x), 0.000001), y);
}

fn openhl_gf_noise(uvw: vec3<f32>) -> vec4<f32> {
    return textureSampleLevel(density_texture, density_sampler, uvw, 0.0);
}

// (albedo, extinction per metre) at a world point `view_depth` metres in front of the camera.
fn openhl_ground_fog(P_world: vec3<f32>, view_depth: f32) -> vec4<f32> {
    let g = &volumetric_fog.openhl_gf;
    let flags = u32((*g)[2].w);
    let sphere = (flags & 1u) != 0u;
    let map_x = (flags & 2u) != 0u;
    // OPENHL_GROUNDFOG_DEBUG=3 (flag bit 4): constant magenta 0.08/m everywhere inside the hull,
    // before the sphere cut / mask / ramp / fade (does the raymarch + blend reach the screen?).
    if ((flags & 16u) != 0u) {
        return vec4(1.0, 0.0, 1.0, 0.08);
    }
    let wp = openhl_gf_ue(P_world);
    let obj = (*g)[1].xyz;
    // Sphere-mode voxelization covers the primitive's bounding sphere only.
    if (sphere && (*g)[1].w > 0.0 && distance(wp, obj) > (*g)[1].w) {
        return vec4(0.0);
    }
    let cam = openhl_gf_ue(view.world_position);
    let lp = (volumetric_fog.openhl_gf_local_from_world * vec4(P_world, 1.0)).xyz;
    let bounds = (*g)[2].xyz;
    let scale = (*g)[3].xyz;
    let player = (*g)[4].xyz;
    let wo = (*g)[5];
    let tiling = (*g)[6].x;
    let distort_uvs = (*g)[6].y;
    let distortion_scale = (*g)[6].z;
    let secondary_scale = (*g)[6].w;
    let distortion_scale2 = (*g)[7].x;
    let noise_density = (*g)[7].y;
    let noise_offset = (*g)[7].z;
    let opacity = (*g)[7].w;
    let secondary_amount = (*g)[8].x;
    let close_noise_density = (*g)[8].y;
    let haze_power = (*g)[8].z;
    let haze_amount = (*g)[8].w;
    let z_falloff = (*g)[9].x;
    let near_cam = (*g)[9].y;
    let far_start = (*g)[9].z;
    let far_range = (*g)[9].w;
    let close_density = (*g)[10].x;
    let falloff_density = (*g)[10].y;
    let power_falloff = (*g)[10].z;
    let mask_density = (*g)[10].w;
    let vertical = (*g)[11].x;
    let global_wind = (*g)[11].y;
    let wind_1 = (*g)[11].z;
    let wind_distort = (*g)[11].w;
    let wind_secondary = (*g)[12].x;
    let shadow_strength = (*g)[12].y;
    let close_shadow = (*g)[12].z;
    let remap_min = (*g)[12].w;
    let fog_color = (*g)[13].xyz;
    let remap_max = (*g)[13].w;

    // Noise: VFX_T_WorleyNoiseVolume01_VT at four world-projected scales, wind-offset.
    let m1 = wp * tiling;
    let wind = vec3(wo.x + wo.z * 1000.0, wo.y + wo.w * 1000.0, globals.time * vertical);
    let m14 = wind * tiling * global_wind;
    let s_distort = m1 - m14 * wind_distort;
    let tex1 = openhl_gf_noise(s_distort * 0.0005 * distortion_scale).rgb;
    let n0 = openhl_gf_noise((m1 - m14 * wind_1) * 0.0005 + (tex1 * 2.0 - 1.0) * distort_uvs).r;
    let tex2 = openhl_gf_noise(s_distort * 0.0005 * secondary_scale * distortion_scale2).rgb;
    let n3 = openhl_gf_noise((m1 - m14 * wind_secondary) * 0.0005 * secondary_scale + (tex2 * 2.0 - 1.0) * distort_uvs).b;

    // Object-local masks (Transform World → Local, / 50: SM_Volume_Cube's half size).
    let d2 = lp / 50.0;
    let om0 = 1.0 - abs(d2);
    let om4 = 1.0 - (d2 + 1.0) * 0.5;
    let zr = om4.z;
    let fit4 = 1.0 - length((wp - obj) / scale) / 60.0;
    let ssp4 = select(zr, fit4, sphere);
    let ssp5 = select(n0 * openhl_gf_pow(zr, z_falloff), n0, sphere);
    let ssp9 = select(abs(player.z - (obj.z - bounds.z * 0.7)), distance(player, obj), sphere);
    let ssp10 = select(bounds.z * 0.7, max(bounds.x, max(bounds.y, bounds.z)), sphere);
    let fit11 = saturate((ssp9 - 500.0) / (ssp10 - 500.0));

    // Density.
    let cam_d = length(wp - cam);
    let fit10 = 1.0 - saturate((cam_d - 5000.0) / 4000.0);
    let lerp2 = mix(1.0, n3 * close_noise_density, secondary_amount);
    let lerp0 = mix(ssp5 * 0.85, ssp5 * lerp2, fit10);
    let m2 = max(openhl_gf_pow(lerp0, noise_density) + noise_offset, 0.0) * opacity;
    let m36 = openhl_gf_pow(ssp4, haze_power) * haze_amount * 0.1;
    let m16 = (m2 + m36) * mix(close_density, 1.0, fit11) * (*g)[3].w;
    let fit13 = mix(3.0, 1.0, saturate((max(scale.x, scale.y) - 100.0) / 900.0));
    let x_mask = select(om0.x, om4.x, map_x);
    let mask = select(saturate(x_mask * om0.y * fit13 * falloff_density), openhl_gf_pow(fit4, power_falloff) * mask_density, sphere);
    let ramp = min(saturate(cam_d / near_cam), saturate(1.0 - (cam_d - far_start) / far_range));
    let fade = 1.0 - saturate((view_depth / max((*g)[0].w, 1.0) - 0.6) / 0.4);
    // OPENHL_GROUNDFOG_DEBUG=1 (flag bit 2): solid magenta, 0.08/m inside the mask (diagnostic view).
    if ((flags & 4u) != 0u) {
        return vec4(1.0, 0.0, 1.0, 0.08 * mask * fade * fade * fade);
    }
    let extinction = clamp(m16 * mask * ramp, 0.0, 65000.0) * fade * fade * fade;

    // Albedo (the graph's fake shadowing).
    let fit7 = (ssp4 - remap_min) / (remap_max - remap_min);
    let albedo = saturate(mix(fog_color, fog_color * (1.0 - shadow_strength * mix(close_shadow, 1.0, fit11)), fit7));
    return vec4(albedo, extinction);
}

#endif  // OPENHL_GROUND_FOG

#ifdef OPENHL_FOG_HALF
// OpenHL patch (vendor review 2026-10-31, fix H1, `OPENHL_VOLFOG_HALF=1`): the nearest scene depth
// (reversed Z: the largest) of the 2x2 full-resolution block of half texel `h`, clamped on odd-sized
// views. A thin object (lamp post, banner, branch) covering any pixel of the block is then marched to
// its own depth instead of to the background behind it; the pixels it does not cover find their fog
// in the neighbouring texels. `openhl_fog_composite.wgsl` computes the same value for its depth match:
// keep the two in step.
fn openhl_block_depth(h: vec2<i32>) -> f32 {
    let last = vec2<i32>(textureDimensions(depth_texture)) - 1;
    let p0 = min(h * 2, last);
    let p1 = min(h * 2 + 1, last);
    return max(
        max(textureLoad(depth_texture, p0, 0), textureLoad(depth_texture, vec2(p1.x, p0.y), 0)),
        max(textureLoad(depth_texture, vec2(p0.x, p1.y), 0), textureLoad(depth_texture, p1, 0)));
}
#endif  // OPENHL_FOG_HALF

@fragment
fn fragment(@builtin(position) openhl_raster_position: vec4<f32>) -> @location(0) vec4<f32> {
    // OpenHL patch (scenecost 2026-10-31, `OPENHL_VOLFOG_HALF=1`): marched at half resolution, a half
    // pixel centre (i + 0.5) stands for full-resolution coordinate 2i + 1 (the centre of its 2x2 block); every
    // view transform below works in full-resolution coordinates. Stock: the raster position as is.
#ifdef OPENHL_FOG_HALF
    let position = vec4(openhl_raster_position.xy * 2.0, openhl_raster_position.zw);
#else
    let position = openhl_raster_position;
#endif
    // Unpack the `volumetric_fog` settings.
    let uvw_from_world = volumetric_fog.uvw_from_world;
    let fog_color = volumetric_fog.fog_color;
    let ambient_color = volumetric_fog.ambient_color;
    let ambient_intensity = volumetric_fog.ambient_intensity;
    let step_count = volumetric_fog.step_count;
    let bounding_radius = volumetric_fog.bounding_radius;
    let absorption = volumetric_fog.absorption;
    let scattering = volumetric_fog.scattering;
    let density_factor = volumetric_fog.density_factor;
    let density_texture_offset = volumetric_fog.density_texture_offset;
    let light_tint = volumetric_fog.light_tint;
    let light_intensity = volumetric_fog.light_intensity;
    let jitter_strength = volumetric_fog.jitter_strength;

    // Unpack the view.
    let exposure = view.exposure;

#ifdef OPENHL_GROUND_FOG
    // OPENHL_GROUNDFOG_DEBUG=2 (flag bit 3): every rasterized hull fragment is solid magenta, before
    // any depth test / raymarch / mask (does the hull reach the screen at all?).
    if ((u32(volumetric_fog.openhl_gf[2].w) & 8u) != 0u) {
        return vec4(1.0, 0.0, 1.0, 0.5);
    }
#endif

    // Sample the depth to put an upper bound on the length of the ray (as we
    // shouldn't trace through solid objects). If this is multisample, just use
    // sample 0; this is approximate but good enough.
    let frag_coord = position;
#ifdef OPENHL_FOG_HALF
    // OpenHL patch (scenecost; vendor review fix H1): the nearest depth of this texel's 2x2 block
    // (`openhl_block_depth`; the composite pass matches against this same value).
    let ndc_end_depth_from_buffer = openhl_block_depth(vec2<i32>(openhl_raster_position.xy));
#else
    let ndc_end_depth_from_buffer = textureLoad(depth_texture, vec2<i32>(frag_coord.xy), 0);
#endif
    let view_end_depth_from_buffer = -position_ndc_to_view(
        frag_coord_to_ndc(vec4(position.xy, ndc_end_depth_from_buffer, 1.0))).z;

    // Calculate the start position of the ray. Since we're only rendering front
    // faces of the AABB, this is the current fragment's depth.
    let view_start_pos = position_ndc_to_view(frag_coord_to_ndc(frag_coord));

    // Calculate the end position of the ray. This requires us to raytrace the
    // back faces of the AABB to find the one that our ray intersects.
    var end_depth_view = 0.0;
    for (var plane_index = 0; plane_index < 6; plane_index += 1) {
        let plane = volumetric_fog.far_planes[plane_index];
        let other_plane_a = volumetric_fog.far_planes[(plane_index + 1) % 6];
        let other_plane_b = volumetric_fog.far_planes[(plane_index + 2) % 6];
        let other_plane_c = volumetric_fog.far_planes[(plane_index + 3) % 6];
        let other_plane_d = volumetric_fog.far_planes[(plane_index + 4) % 6];
        let other_plane_e = volumetric_fog.far_planes[(plane_index + 5) % 6];

        // Calculate the intersection of the ray and the plane. The ray must
        // intersect in front of us (t > 0).
        let t = -plane.w / dot(plane.xyz, view_start_pos.xyz);
        if (t < 0.0) {
            continue;
        }
        let hit_pos = view_start_pos.xyz * t;

        // The intersection point must be in front of the other backfaces.
        // If those tests pass, we found our backface.
        if (dot(vec4(hit_pos, 1.0), other_plane_a) >= 0.0 &&
            dot(vec4(hit_pos, 1.0), other_plane_b) >= 0.0 &&
            dot(vec4(hit_pos, 1.0), other_plane_c) >= 0.0 &&
            dot(vec4(hit_pos, 1.0), other_plane_d) >= 0.0 &&
            dot(vec4(hit_pos, 1.0), other_plane_e) >= 0.0)
        {
            end_depth_view = -hit_pos.z;
            break;
        }
    }

    // Starting at the end depth, which we got above, figure out how long the
    // ray we want to trace is and the length of each increment.
    let end_depth_hull = end_depth_view;
    end_depth_view = min(end_depth_view, view_end_depth_from_buffer);

    // We assume world and view have the same scale here.
    let start_depth_view = -depth_ndc_to_view_z(frag_coord.z);

    let ray_length_view = max(0.0, end_depth_view - start_depth_view);
#ifdef OPENHL_GROUND_FOG
    // OPENHL_GROUNDFOG_DEBUG=4 (flag bit 5): the ray bounds (render-93: a constant march drew
    // nothing although the hulls rasterize). R = a back face was found, G = ray length / 20 m,
    // B = the scene depth lies in front of the hull face.
    if ((u32(volumetric_fog.openhl_gf[2].w) & 32u) != 0u) {
        return vec4(
            select(0.0, 1.0, end_depth_hull > 0.0),
            saturate(ray_length_view / 20.0),
            select(0.0, 1.0, view_end_depth_from_buffer < start_depth_view),
            0.6);
    }
#endif
    // If the end is behind the start of the first opaque pixel, then we know it
    // is occluded, and we don't need to render it
    if (ray_length_view == 0.0) {
        return vec4(0.0, 0.0, 0.0, 0.0);
    }
    let inv_step_count = 1.0 / f32(step_count);
    let step_size_world = ray_length_view * inv_step_count;

    let directional_light_count = lights.n_directional_lights;

    // Calculate the ray origin (`Ro`) and the ray direction (`Rd`) in NDC,
    // view, and world coordinates.
    let Rd_ndc = vec3(frag_coord_to_ndc(position).xy, 1.0);
    let Rd_view = normalize(position_ndc_to_view(Rd_ndc));
    var Ro_world = position_view_to_world(view_start_pos.xyz);
    let Rd_world = normalize(position_ndc_to_world(Rd_ndc) - view.world_position);

    // Offset by jitter.
    let openhl_j01 = interleaved_gradient_noise(position.xy, globals.frame_count);
    let jitter = openhl_j01 * jitter_strength;
    // OpenHL patch (forest-mood): on the UE slice distribution the jitter is a fraction of each
    // step (UE jitters per froxel cell), not a fixed world offset of the ray origin.
    let openhl_ue_steps = volumetric_fog.openhl_march.x > 0.0;
    if (!openhl_ue_steps) {
        Ro_world += Rd_world * jitter;
    }
    let openhl_jfrac = select(0.0, openhl_j01 * saturate(jitter_strength), openhl_ue_steps);
    let openhl_hull_len = max(0.0, end_depth_hull - start_depth_view);
    // UE's froxel fog has no `exp(−σ · bounding radius)` self-shadowing of the light reaching a voxel.
    let openhl_self_shadow = volumetric_fog.openhl_march.w <= 0.0;
    let openhl_sun_outside_lit = volumetric_fog.openhl_march.z > 0.0;

    // Use Beer's law [1] [2] to calculate the maximum amount of light that each
    // directional light could contribute, and modulate that value by the light
    // tint and fog color. (The actual value will in turn be modulated by the
    // phase according to the Henyey-Greenstein formula.)
    //
    // [1]: https://www.scratchapixel.com/lessons/3d-basic-rendering/volume-rendering-for-developers/intro-volume-rendering.html
    //
    // [2]: https://en.wikipedia.org/wiki/Beer%E2%80%93Lambert_law

    // Use Beer's law again to accumulate the ambient light all along the path.
    var accumulated_color = exp(-ray_length_view * (absorption + scattering)) * ambient_color *
        ambient_intensity;

    // This is the amount of the background that shows through. We're actually
    // going to recompute this over and over again for each directional light,
    // coming up with the same values each time.
    var background_alpha = 1.0;

    // If we have a density texture, transform to its local space.
#ifdef DENSITY_TEXTURE
    let Ro_uvw = (uvw_from_world * vec4(Ro_world, 1.0)).xyz;
    let Rd_step_uvw = mat3x3(uvw_from_world[0].xyz, uvw_from_world[1].xyz, uvw_from_world[2].xyz) *
        (Rd_world * step_size_world);
#endif  // DENSITY_TEXTURE

#ifdef OPENHL_FOG_FAST
    // OpenHL patch (scenecost 2026-10-31, `OPENHL_VOLFOG_FAST=1`): one march instead of one per
    // volumetric directional light plus one for the local lights (each re-evaluated the step's
    // density, its noise or the HL ground-fog graph, and its extinction), and the listed local lights
    // culled per pixel: a light whose range sphere this ray never enters adds exactly 0 at every
    // step (the stock loop's own `distance² / range² >= 1` skip), so it leaves the march before it
    // starts. Same terms and attenuation per step; only the floating-point summation order differs.
    // The stock cluster loop (no light list) keeps the stock path below.
    if (volumetric_fog.openhl_vol_count.x != 0xFFFFFFFFu) {
        let openhl_n = min(volumetric_fog.openhl_vol_count.x, 16u);
        var openhl_mask = 0u;
        for (var i = 0u; i < openhl_n; i += 1u) {
            let light = &clustered_lights.data[volumetric_fog.openhl_vol_lights[i >> 2u][i & 3u]];
            if (((*light).flags & POINT_LIGHT_FLAGS_VOLUMETRIC_BIT) == 0u) {
                continue;
            }
            let inv_r2 = (*light).color_inverse_square_range.w;
            if (inv_r2 > 0.0) {
                // The ray's samples lie on Ro_world + Rd_world t, t in [0, ray_length_view]; the
                // sphere is padded so rounding never drops a sample the per-step test would keep.
                let r = inverseSqrt(inv_r2) * 1.001 + 0.01;
                let oc = Ro_world - (*light).position_radius.xyz;
                let b = dot(oc, Rd_world);
                let disc = b * b - (dot(oc, oc) - r * r);
                if (disc < 0.0) {
                    continue;
                }
                let s = sqrt(disc);
                if (s - b < 0.0 || -b - s > ray_length_view) {
                    continue;
                }
            }
            openhl_mask |= 1u << i;
        }

        background_alpha = 1.0;
        for (var step = 0u; step < step_count; step += 1u) {
            if (background_alpha < 0.001) {
                break;
            }
            let openhl_seg = openhl_segment(step, step_count, step_size_world, ray_length_view, openhl_hull_len);
            if (openhl_seg.y <= 0.0) {
                break;
            }
            let openhl_t = openhl_seg.x + openhl_jfrac * openhl_seg.y;
            let openhl_dt = openhl_seg.y;
            let P_world = Ro_world + Rd_world * openhl_t;
            let P_view = view_start_pos + Rd_view * openhl_t;

            var density = density_factor;
#ifdef OPENHL_GROUND_FOG
            let openhl_gf = openhl_ground_fog(P_world, -P_view.z);
            density = openhl_gf.w;
#else
#ifdef DENSITY_TEXTURE
            let P_uvw = Ro_uvw + Rd_step_uvw * (openhl_t / max(step_size_world, 1e-6));
            if (all(P_uvw >= vec3(0.0)) && all(P_uvw <= vec3(1.0))) {
                density *= textureSampleLevel(density_texture, density_sampler, P_uvw + density_texture_offset, 0.0).r;
            } else {
                density = 0.0;
            }
#endif  // DENSITY_TEXTURE
            density *= openhl_noise_factor(P_world);
#endif  // OPENHL_GROUND_FOG

            let sample_attenuation = exp(-openhl_dt * density * (absorption + scattering));
            background_alpha *= sample_attenuation;

            // The stock loops' `light_factors_per_step` without the per-light terms.
#ifdef OPENHL_GROUND_FOG
            let openhl_f = openhl_gf.rgb * light_tint * density * openhl_dt * light_intensity * exposure;
#else
            let openhl_la = select(1.0, exp(-density * bounding_radius * (absorption + scattering)), openhl_self_shadow);
            let openhl_f = fog_color * light_tint * openhl_la * scattering * density * openhl_dt * light_intensity * exposure;
#endif  // OPENHL_GROUND_FOG

            var openhl_lit = vec3(0.0);
            for (var light_index = 0u; light_index < directional_light_count; light_index += 1u) {
                let light = &lights.directional_lights[light_index];
                if (((*light).flags & DIRECTIONAL_LIGHT_FLAGS_VOLUMETRIC_BIT) == 0) {
                    break;
                }
                // HL pseudo light (bit 4) and scale 0 (bit 5): no in-scatter, as the stock loop.
                if (((*light).flags & 48u) != 0u) {
                    continue;
                }
                openhl_lit += openhl_fast_directional(light_index, P_world, P_view.z, Rd_world, openhl_sun_outside_lit);
            }
            var openhl_m = openhl_mask;
            while (openhl_m != 0u) {
                let i = firstTrailingBit(openhl_m);
                openhl_m &= openhl_m - 1u;
                openhl_lit += openhl_fast_local(volumetric_fog.openhl_vol_lights[i >> 2u][i & 3u], P_world, position.xy);
            }
            var sample_color = openhl_f * openhl_lit;

            let openhl_inside = select(0.0, 1.0, density > 0.0);
#ifdef OPENHL_GROUND_FOG
            sample_color += (volumetric_fog.openhl_ambient * openhl_gf.rgb * density +
                volumetric_fog.openhl_emissive * openhl_inside) * openhl_dt * exposure;
            if ((u32(volumetric_fog.openhl_gf[2].w) & 16u) != 0u) {
                sample_color += vec3(1.0, 0.0, 1.0) * density * step_size_world;
            }
#else
            sample_color += (volumetric_fog.openhl_ambient * fog_color * scattering * density +
                volumetric_fog.openhl_emissive * openhl_inside) * openhl_dt * exposure;
            if (any(volumetric_fog.openhl_dir_inscatter.xyz > vec3(0.0)) && directional_light_count > 0u) {
                let openhl_L0 = lights.directional_lights[0].direction_to_light.xyz;
                let openhl_phase = henyey_greenstein(dot(normalize(openhl_L0), Rd_world));
                sample_color += volumetric_fog.openhl_dir_inscatter.xyz * openhl_phase * fog_color * scattering *
                    density * openhl_dt * exposure;
            }
#endif  // OPENHL_GROUND_FOG
            sample_color *= openhl_near_fade(P_world);
            accumulated_color += sample_color * background_alpha;
        }
        let openhl_frgb = clamp(select(vec3(0.0), accumulated_color, accumulated_color == accumulated_color), vec3(0.0), vec3(65504.0));
        let openhl_fa = clamp(select(0.0, 1.0 - background_alpha, background_alpha == background_alpha), 0.0, 1.0) * clamp(volumetric_fog.openhl_march.y, 0.0, 1.0);
        return vec4(openhl_frgb, openhl_fa);
    }
#endif  // OPENHL_FOG_FAST

    for (var light_index = 0u; light_index < directional_light_count; light_index += 1u) {
        // Volumetric lights are all sorted first, so the first time we come to
        // a non-volumetric light, we know we've seen them all.
        let light = &lights.directional_lights[light_index];
        if (((*light).flags & DIRECTIONAL_LIGHT_FLAGS_VOLUMETRIC_BIT) == 0) {
            break;
        }

        // OpenHL patch (render lead v11, render-59): HL `bPseudoLight` "turns off actual lighting
        // and casting of shadows" (bevy_light::OpenhlPseudoLight, flag bit 4). Its shadow maps are
        // off, so scattering it here lit the fog unshadowed: the white veils in HL's dark dungeons
        // (School Dungeon, Slytherin, Library Storage, DADA: pre-clamp EV100 6.5-6.9 with every
        // surface term off), whose lighting volumes keep the sun on as a pseudo light.
        if (((*light).flags & 16u) != 0u) {
            continue;
        }

        let L = (*light).direction_to_light.xyz;

        // OpenHL patch: the light's volumetric scale (flag bits 24..31, 1/8 steps; 0 = 1.0; bit 5 =
        // scale 0, HL `VolumetricScatteringIntensity` 0).
        if (((*light).flags >> 5u) & 1u) != 0u {
            continue;
        }
        let openhl_dq = (*light).flags >> 24u;
        let openhl_dscale = select(1.0, f32(openhl_dq) / 8.0, openhl_dq != 0u);

        // Offset the depth value by the bias.
        let depth_offset = (*light).shadow_depth_bias * L;

        // Compute phase, which determines the fraction of light that's
        // scattered toward the camera instead of away from it.
        let neg_LdotV = dot(normalize(L), Rd_world);
        let phase = henyey_greenstein(neg_LdotV);

        // Reset `background_alpha` for a new raymarch.
        background_alpha = 1.0;

        // Start raymarching.
        for (var step = 0u; step < step_count; step += 1u) {
            // As an optimization, break if we've gotten too dark.
            if (background_alpha < 0.001) {
                break;
            }

            // Calculate where we are in the ray.
            // OpenHL patch (forest-mood): the step's segment (UE slice distribution or stock).
            let openhl_seg = openhl_segment(step, step_count, step_size_world, ray_length_view, openhl_hull_len);
            if (openhl_seg.y <= 0.0) {
                break;
            }
            let openhl_t = openhl_seg.x + openhl_jfrac * openhl_seg.y;
            let openhl_dt = openhl_seg.y;
            let P_world = Ro_world + Rd_world * openhl_t;
            let P_view = view_start_pos + Rd_view * openhl_t;

            var density = density_factor;
#ifdef OPENHL_GROUND_FOG
            // OpenHL patch: HL ground fog's per-step extinction and albedo.
            let openhl_gf = openhl_ground_fog(P_world, -P_view.z);
            density = openhl_gf.w;
#else
#ifdef DENSITY_TEXTURE
            // Take the density texture into account, if there is one.
            //
            // The uvs should never go outside the (0, 0, 0) to (1, 1, 1) box,
            // but sometimes due to floating point error they can. Handle this
            // case.
            let P_uvw = Ro_uvw + Rd_step_uvw * (openhl_t / max(step_size_world, 1e-6));
            if (all(P_uvw >= vec3(0.0)) && all(P_uvw <= vec3(1.0))) {
                density *= textureSampleLevel(density_texture, density_sampler, P_uvw + density_texture_offset, 0.0).r;
            } else {
                density = 0.0;
            }
#endif  // DENSITY_TEXTURE
            // OpenHL patch (forest-mood): HL's GradientNoise3D density modulation.
            density *= openhl_noise_factor(P_world);
#endif  // OPENHL_GROUND_FOG

            // Calculate absorption (amount of light absorbed by the fog) and
            // out-scattering (amount of light the fog scattered away).
            let sample_attenuation = exp(-openhl_dt * density * (absorption + scattering));

            // Process absorption and out-scattering.
            background_alpha *= sample_attenuation;

            // Compute in-scattering (amount of light other fog particles
            // scattered into this ray). This is where any directional light is
            // scattered in.

            // Prepare to sample the shadow map.
            let cascade_index = get_cascade_index(light_index, P_view.z);
            // OpenHL patch (forest-mood): past the last cascade `get_cascade_index` returns
            // `num_cascades`; UE treats a voxel outside every shadow map as unshadowed
            // (ForwardShadowingCommon.ush: "Treat as unshadowed if the voxel is outside of the
            // shadow map"), stock Bevy as dark. Never index `cascades[num_cascades]`.
            var light_local = vec4(0.0);
            if (cascade_index < (*light).num_cascades) {
                light_local = world_to_directional_light_local(
                    light_index,
                    cascade_index,
                    vec4(P_world + depth_offset, 1.0)
                );
            }

            // If we're outside the shadow map entirely, local light attenuation
            // is zero (stock) or one (UE, `openhl_sun_outside_lit`).
            var local_light_attenuation = f32(light_local.w != 0.0);

            // Otherwise, sample the shadow map to determine whether, and by how
            // much, this sample is in the light.
            if (local_light_attenuation != 0.0) {
                let cascade = &(*light).cascades[cascade_index];
                let array_index = i32((*light).depth_texture_base_index + cascade_index);
                local_light_attenuation =
                    sample_shadow_map_hardware(light_local.xy, light_local.z, array_index);
            } else if (openhl_sun_outside_lit) {
                local_light_attenuation = 1.0;
            }

#ifdef LIGHT_TEXTURES
            // OpenHL patch (RC32): the sun's light texture (render::clouds cloud-shade cookie) in the
            // shafts, as `pbr_lighting::directional_light` samples it on surfaces.
            if (local_light_attenuation != 0.0 && (*light).decal_index != 0xFFFFFFFFu) {
                let openhl_lp = (openhl_vb::clustered_decals.decals[(*light).decal_index].local_from_world *
                    vec4(P_world, 1.0)).xyz;
                let openhl_uv = openhl_lp.xy * vec2(-0.5, 0.5) + 0.5;
                if (openhl_vb::clustered_decals.decals[(*light).decal_index].tag != 0u)
                        || all(clamp(openhl_uv, vec2(0.0), vec2(1.0)) == openhl_uv) {
                    let openhl_img = openhl_vb::clustered_decals.decals[(*light).decal_index].base_color_texture_index;
                    local_light_attenuation *= textureSampleLevel(
                        openhl_vb::clustered_decal_textures[openhl_img],
                        openhl_vb::clustered_decal_sampler,
                        openhl_uv - floor(openhl_uv),
                        0.0
                    ).r;
                } else {
                    local_light_attenuation = 0.0;
                }
            }
#endif  // LIGHT_TEXTURES

            if (local_light_attenuation != 0.0) {
#ifdef OPENHL_GROUND_FOG
                // OpenHL patch: UE's froxel fog has no self-shadowing term; scattering = albedo ×
                // extinction.
                var light_factors_per_step = openhl_gf.rgb * light_tint *
                    density * openhl_dt * light_intensity * exposure *
                    openhl_near_fade(P_world) * openhl_dscale;
#else
                // OpenHL patch (forest-mood): UE's froxel fog has no self-shadowing term.
                let light_attenuation = select(1.0, exp(-density * bounding_radius * (absorption + scattering)), openhl_self_shadow);
                var light_factors_per_step = fog_color * light_tint * light_attenuation *
                    scattering * density * openhl_dt * light_intensity * exposure *
                    openhl_near_fade(P_world) * openhl_dscale;
#endif  // OPENHL_GROUND_FOG

#ifdef ATMOSPHERE
                // attenuate by atmospheric scattering
                let P = P_world + depth_offset;
                let P_as = (atmosphere.world_to_atmosphere * vec4(P, 1.0)).xyz;
                let P_clamped = clamp_to_surface(atmosphere, P_as);
                let r = length(P_clamped);
                let local_up = normalize(P_clamped);
                let mu_light = dot(L, local_up);

                let transmittance = sample_transmittance_lut(r, mu_light);
                let sun_visibility = calculate_visible_sun_ratio(atmosphere, r, mu_light, (*light).sun_disk_angular_size);
                light_factors_per_step *= transmittance * sun_visibility;
#endif

                // Modulate the factor we calculated above by the phase, fog color,
                // light color, light tint.
                let light_color_per_step = (*light).color.rgb * phase * light_factors_per_step;

                // Accumulate the light.
                accumulated_color += light_color_per_step * local_light_attenuation *
                    background_alpha;
            }
        }
    }

    // Point lights and Spot lights
    let is_orthographic = view.clip_from_view[3].w == 1.0;

    // Reset `background_alpha` for a new raymarch.
    background_alpha = 1.0;

    // Start raymarching.
    for (var step = 0u; step < step_count; step += 1u) {
        // As an optimization, break if we've gotten too dark.
        if (background_alpha < 0.001) {
            break;
        }

        // Calculate where we are in the ray.
        // OpenHL patch (forest-mood): the step's segment (UE slice distribution or stock).
        let openhl_seg = openhl_segment(step, step_count, step_size_world, ray_length_view, openhl_hull_len);
        if (openhl_seg.y <= 0.0) {
            break;
        }
        let openhl_t = openhl_seg.x + openhl_jfrac * openhl_seg.y;
        let openhl_dt = openhl_seg.y;
        let P_world = Ro_world + Rd_world * openhl_t;
        let P_view = view_start_pos + Rd_view * openhl_t;

        var density = density_factor;
#ifdef OPENHL_GROUND_FOG
        // OpenHL patch: HL ground fog's per-step extinction and albedo.
        let openhl_gf = openhl_ground_fog(P_world, -P_view.z);
        density = openhl_gf.w;
#else
#ifdef DENSITY_TEXTURE
            // Take the density texture into account, if there is one.
            //
            // The uvs should never go outside the (0, 0, 0) to (1, 1, 1) box,
            // but sometimes due to floating point error they can. Handle this
            // case.
            let P_uvw = Ro_uvw + Rd_step_uvw * (openhl_t / max(step_size_world, 1e-6));
            if (all(P_uvw >= vec3(0.0)) && all(P_uvw <= vec3(1.0))) {
                density *= textureSampleLevel(density_texture, density_sampler, P_uvw + density_texture_offset, 0.0).r;
            } else {
                density = 0.0;
            }
#endif  // DENSITY_TEXTURE
        // OpenHL patch (forest-mood): HL's GradientNoise3D density modulation.
        density *= openhl_noise_factor(P_world);
#endif  // OPENHL_GROUND_FOG

        var sample_color = vec3(0.0);

        // OpenHL patch (render lead v22, RC5): loop only the volumetric lights (a list of at most
        // 16, built by prepare_lights) instead of every clustered light at every step; lights out
        // of range are skipped (the distance attenuation is 0 there, so the sum is unchanged).
        let openhl_vol_n = volumetric_fog.openhl_vol_count.x;
        let openhl_use_list = openhl_vol_n != 0xFFFFFFFFu;
        var openhl_i0 = 0u;
        var openhl_i1 = openhl_vol_n;
        var clusterable_object_index_ranges: clustering::ClusterableObjectIndexRanges;
        if (!openhl_use_list) {
            let cluster_index = clustering::view_fragment_cluster_index(frag_coord.xy, P_view.z, is_orthographic);
            clusterable_object_index_ranges = clustering::unpack_clusterable_object_index_ranges(cluster_index);
            openhl_i0 = clusterable_object_index_ranges.first_point_light_index_offset;
            openhl_i1 = clusterable_object_index_ranges.first_reflection_probe_index_offset;
        }
        for (var i: u32 = openhl_i0; i < openhl_i1; i = i + 1u)
        {
            var light_id: u32;
            if (openhl_use_list) {
                light_id = volumetric_fog.openhl_vol_lights[i >> 2u][i & 3u];
            } else {
                light_id = clustering::get_clusterable_object_id(i);
            }
            let light = &clustered_lights.data[light_id];
            if (((*light).flags & POINT_LIGHT_FLAGS_VOLUMETRIC_BIT) == 0) {
                continue;
            }

            let light_to_frag = (*light).position_radius.xyz - P_world;
            let distance_square = dot(light_to_frag, light_to_frag);
            if (openhl_use_list && distance_square * (*light).color_inverse_square_range.w >= 1.0) {
                continue;
            }
            let V = Rd_world;
            let L = normalize(light_to_frag);
            let distance_atten = getDistanceAttenuation(distance_square, (*light).color_inverse_square_range.w);
            // OpenHL patch: HL light clipping (a lamp's glow stays in its room).
            var local_light_attenuation = distance_atten * clustering::openhl_light_clip((*light).flags, P_world);
            var openhl_is_point: bool;
            if (openhl_use_list) {
                openhl_is_point = ((*light).flags & POINT_LIGHT_FLAGS_SPOT_LIGHT_BIT) == 0u;
            } else {
                openhl_is_point = i < clusterable_object_index_ranges.first_spot_light_index_offset;
            }
            if (openhl_is_point) {
                var shadow: f32 = 1.0;
                if (((*light).flags & POINT_LIGHT_FLAGS_SHADOWS_ENABLED_BIT) != 0u) {
                    shadow = fetch_point_shadow_without_normal(light_id, vec4(P_world, 1.0), position.xy);
                }
#ifdef LIGHT_TEXTURES
                // OpenHL patch (RC32): the point light's cubemap texture (`pbr_lighting::point_light`).
                if (*light).decal_index != 0xFFFFFFFFu {
                    let openhl_rel = (openhl_vb::clustered_decals.decals[(*light).decal_index].local_from_world *
                        vec4(P_world, 1.0)).xyz;
                    let openhl_uv = openhl_lighting::cubemap_uv(openhl_rel, openhl_vb::clustered_decals.decals[(*light).decal_index].tag);
                    let openhl_img = openhl_vb::clustered_decals.decals[(*light).decal_index].base_color_texture_index;
                    shadow *= textureSampleLevel(
                        openhl_vb::clustered_decal_textures[openhl_img],
                        openhl_vb::clustered_decal_sampler,
                        openhl_uv,
                        0.0
                    ).r;
                }
#endif  // LIGHT_TEXTURES
                local_light_attenuation *= shadow;
            } else {
                // spot light attenuation
                // reconstruct spot dir from x/z and y-direction flag
                var spot_dir = vec3<f32>((*light).light_custom_data.x, 0.0, (*light).light_custom_data.y);
                spot_dir.y = sqrt(max(0.0, 1.0 - spot_dir.x * spot_dir.x - spot_dir.z * spot_dir.z));
                if ((*light).flags & POINT_LIGHT_FLAGS_SPOT_LIGHT_Y_NEGATIVE) != 0u {
                    spot_dir.y = -spot_dir.y;
                }

                // calculate attenuation based on filament formula https://google.github.io/filament/Filament.md.html#listing_glslpunctuallight
                // spot_scale and spot_offset have been precomputed
                // note we normalize here to get "l" from the filament listing. spot_dir is already normalized
                let cd = dot(-spot_dir, normalize(light_to_frag));
                let attenuation = saturate(cd * (*light).light_custom_data.z + (*light).light_custom_data.w);
                let spot_attenuation = attenuation * attenuation;

                var shadow: f32 = 1.0;
                if (((*light).flags & POINT_LIGHT_FLAGS_SHADOWS_ENABLED_BIT) != 0u) {
                    shadow = fetch_spot_shadow_without_normal(light_id, vec4(P_world, 1.0), position.xy);
                }
#ifdef LIGHT_TEXTURES
                // OpenHL patch (RC32): the spot's light texture (HL light-function gobo) in the shafts
                // (`pbr_lighting::spot_light`).
                if (*light).decal_index != 0xFFFFFFFFu {
                    let openhl_lp = (openhl_vb::clustered_decals.decals[(*light).decal_index].local_from_world *
                        vec4(P_world, 1.0)).xyz;
                    if openhl_lp.z < 0.0 {
                        let openhl_uv = (openhl_lp.xy / (openhl_lp.z * (*light).spot_light_tan_angle)) * vec2(-0.5, 0.5) + 0.5;
                        let openhl_img = openhl_vb::clustered_decals.decals[(*light).decal_index].base_color_texture_index;
                        shadow *= textureSampleLevel(
                            openhl_vb::clustered_decal_textures[openhl_img],
                            openhl_vb::clustered_decal_sampler,
                            openhl_uv,
                            0.0
                        ).r;
                    }
                }
#endif  // LIGHT_TEXTURES
                local_light_attenuation *= spot_attenuation * shadow;
            }

#ifdef OPENHL_GROUND_FOG
            let light_factors_per_step = openhl_gf.rgb * light_tint *
                density * openhl_dt * light_intensity * exposure;
#else
            // OpenHL patch (forest-mood): UE's froxel fog has no self-shadowing term.
            let light_attenuation = select(1.0, exp(-density * bounding_radius * (absorption + scattering)), openhl_self_shadow);
            let light_factors_per_step = fog_color * light_tint * light_attenuation *
                scattering * density * openhl_dt * light_intensity * exposure;
#endif  // OPENHL_GROUND_FOG

            // Modulate the factor we calculated above by the phase, fog color,
            // light color, light tint.
            let light_color_per_step = (*light).color_inverse_square_range.rgb * light_factors_per_step;

            // OpenHL patch: the light's volumetric scale (flag bits 24..31, 1/8 steps; 0 = 1.0).
            let openhl_q = (*light).flags >> 24u;
            let openhl_scale = select(1.0, f32(openhl_q) / 8.0, openhl_q != 0u);

            // Accumulate the light.
            sample_color += light_color_per_step * local_light_attenuation * openhl_scale;
        }

        // OpenHL patch: HL's ambient (inscattering colour, lights the fog) and emissive (per metre)
        // terms, then the near fade over everything scattered in at this step.
        let openhl_inside = select(0.0, 1.0, density > 0.0);
#ifdef OPENHL_GROUND_FOG
        sample_color += (volumetric_fog.openhl_ambient * openhl_gf.rgb * density +
            volumetric_fog.openhl_emissive * openhl_inside) * openhl_dt * exposure;
#else
        sample_color += (volumetric_fog.openhl_ambient * fog_color * scattering * density +
            volumetric_fog.openhl_emissive * openhl_inside) * openhl_dt * exposure;
        // OpenHL patch (forest-mood): HL's shadowless directional in-scatter
        // (WVolumetricLighting.usf WLightScatteringCS: `LightScattering += HeightFogDirectionalInscattering
        // × HenyeyGreensteinPhase(g, dot(−CameraVector, LightDir))`, then × the material scattering),
        // toward the first volumetric directional light (the sun; the moon at night).
        if (any(volumetric_fog.openhl_dir_inscatter.xyz > vec3(0.0)) && directional_light_count > 0u) {
            let openhl_L0 = lights.directional_lights[0].direction_to_light.xyz;
            let openhl_phase = henyey_greenstein(dot(normalize(openhl_L0), Rd_world));
            sample_color += volumetric_fog.openhl_dir_inscatter.xyz * openhl_phase * fog_color * scattering *
                density * openhl_dt * exposure;
        }
#endif  // OPENHL_GROUND_FOG
        sample_color *= openhl_near_fade(P_world);
        // OPENHL_GROUNDFOG_DEBUG=3 (flag bit 4): magenta in-scatter of its own (render-94: with the
        // ambient ~0 at dawn the constant march only absorbed, so it could never show magenta).
#ifdef OPENHL_GROUND_FOG
        if ((u32(volumetric_fog.openhl_gf[2].w) & 16u) != 0u) {
            sample_color += vec3(1.0, 0.0, 1.0) * density * step_size_world;
        }
#endif

        // Calculate absorption (amount of light absorbed by the fog) and
        // out-scattering (amount of light the fog scattered away).
        let sample_attenuation = exp(-openhl_dt * density * (absorption + scattering));

        // Process absorption and out-scattering.
        background_alpha *= sample_attenuation;
        accumulated_color += sample_color * background_alpha;
    }

    // We're done! Return the color with alpha so it can be blended onto the
    // render target.
    // OpenHL patch (dungeon-render 2026-10-16): the pass blends over every opaque pixel between the
    // opaque and transparent passes; a non-finite colour or alpha here paints the whole covered frame
    // (the white / black dungeons). Kept finite and in the half range (`OPENHL_HDR_CLAMP=0` does not
    // reach this pass; it has no escape of its own).
    // OpenHL patch (forest-mood): `openhl_march.y` = the share of the fog's extinction this pass
    // applies to the background (0 where another medium already carries it: in-scatter only).
    let openhl_rgb = clamp(select(vec3(0.0), accumulated_color, accumulated_color == accumulated_color), vec3(0.0), vec3(65504.0));
    let openhl_a = clamp(select(0.0, 1.0 - background_alpha, background_alpha == background_alpha), 0.0, 1.0) * clamp(volumetric_fog.openhl_march.y, 0.0, 1.0);
    return vec4(openhl_rgb, openhl_a);
}

fn fetch_point_shadow_without_normal(light_id: u32, frag_position: vec4<f32>, frag_coord_xy: vec2<f32>) -> f32 {
    let light = &clustered_lights.data[light_id];

    // because the shadow maps align with the axes and the frustum planes are at 45 degrees
    // we can get the worldspace depth by taking the largest absolute axis
    let surface_to_light = (*light).position_radius.xyz - frag_position.xyz;
    let surface_to_light_abs = abs(surface_to_light);
    let distance_to_light = max(surface_to_light_abs.x, max(surface_to_light_abs.y, surface_to_light_abs.z));

    // The normal bias here is already scaled by the texel size at 1 world unit from the light.
    // The texel size increases proportionally with distance from the light so multiplying by
    // distance to light scales the normal bias to the texel size at the fragment distance.
    let depth_offset = (*light).shadow_depth_bias * normalize(surface_to_light.xyz);
    let offset_position = frag_position.xyz + depth_offset;

    // similar largest-absolute-axis trick as above, but now with the offset fragment position
    let frag_ls = offset_position.xyz - (*light).position_radius.xyz;
    let abs_position_ls = abs(frag_ls);
    let major_axis_magnitude = max(abs_position_ls.x, max(abs_position_ls.y, abs_position_ls.z));

    // NOTE: These simplifications come from multiplying:
    // projection * vec4(0, 0, -major_axis_magnitude, 1.0)
    // and keeping only the terms that have any impact on the depth.
    // Projection-agnostic approach:
    let zw = -major_axis_magnitude * (*light).light_custom_data.xy + (*light).light_custom_data.zw;
    let depth = zw.x / zw.y;

    // Do the lookup, using HW PCF and comparison. Cubemaps assume a left-handed coordinate space,
    // so we have to flip the z-axis when sampling.
    let flip_z = vec3(1.0, 1.0, -1.0);
    return sample_shadow_cubemap(frag_ls * flip_z, distance_to_light, depth, light_id, frag_coord_xy);
}

fn fetch_spot_shadow_without_normal(light_id: u32, frag_position: vec4<f32>, frag_coord_xy: vec2<f32>) -> f32 {
    let light = &clustered_lights.data[light_id];

    let surface_to_light = (*light).position_radius.xyz - frag_position.xyz;

    // construct the light view matrix
    var spot_dir = vec3<f32>((*light).light_custom_data.x, 0.0, (*light).light_custom_data.y);
    // reconstruct spot dir from x/z and y-direction flag
    spot_dir.y = sqrt(max(0.0, 1.0 - spot_dir.x * spot_dir.x - spot_dir.z * spot_dir.z));
    if (((*light).flags & POINT_LIGHT_FLAGS_SPOT_LIGHT_Y_NEGATIVE) != 0u) {
        spot_dir.y = -spot_dir.y;
    }

    // view matrix z_axis is the reverse of transform.forward()
    let fwd = -spot_dir;
    let offset_position =
        -surface_to_light
        + ((*light).shadow_depth_bias * normalize(surface_to_light));

    let light_inv_rot = orthonormalize(fwd);

    // because the matrix is a pure rotation matrix, the inverse is just the transpose, and to calculate
    // the product of the transpose with a vector we can just post-multiply instead of pre-multiplying.
    // this allows us to keep the matrix construction code identical between CPU and GPU.
    let projected_position = offset_position * light_inv_rot;

    // divide xy by perspective matrix "f" and by -projected.z (projected.z is -projection matrix's w)
    // to get ndc coordinates
    let f_div_minus_z = 1.0 / ((*light).spot_light_tan_angle * -projected_position.z);
    let shadow_xy_ndc = projected_position.xy * f_div_minus_z;
    // convert to uv coordinates
    let shadow_uv = shadow_xy_ndc * vec2<f32>(0.5, -0.5) + vec2<f32>(0.5, 0.5);

    // 0.1 must match POINT_LIGHT_NEAR_Z
    let depth = 0.1 / -projected_position.z;

    return sample_shadow_map(
        shadow_uv,
        depth,
        i32(light_id) + lights.spot_light_shadowmap_offset,
        frag_coord_xy,
        SPOT_SHADOW_TEXEL_SIZE
    );
}

#ifdef ATMOSPHERE
fn sample_transmittance_lut(r: f32, mu: f32) -> vec3<f32> {
    let uv = transmittance_lut_r_mu_to_uv(atmosphere, r, mu);
    return textureSampleLevel(
        atmosphere_transmittance_texture,
        atmosphere_transmittance_sampler, uv, 0.0).rgb;
}
#endif  // ATMOSPHERE

#ifdef OPENHL_FOG_FAST
// OpenHL patch (scenecost, `OPENHL_VOLFOG_FAST=1`): one volumetric directional light's in-scatter
// at a march sample, as the stock directional loop computes it, without the factors common to every
// light of the step (fog colour, tint, density, step length, intensity, exposure): colour × phase ×
// the light's volumetric scale × its shadow / cookie × the atmosphere's transmittance.
fn openhl_fast_directional(light_index: u32, P_world: vec3<f32>, P_view_z: f32, Rd_world: vec3<f32>, sun_outside_lit: bool) -> vec3<f32> {
    let light = &lights.directional_lights[light_index];
    let L = (*light).direction_to_light.xyz;
    let openhl_dq = (*light).flags >> 24u;
    let openhl_dscale = select(1.0, f32(openhl_dq) / 8.0, openhl_dq != 0u);
    let depth_offset = (*light).shadow_depth_bias * L;
    let cascade_index = get_cascade_index(light_index, P_view_z);
    var light_local = vec4(0.0);
    if (cascade_index < (*light).num_cascades) {
        light_local = world_to_directional_light_local(light_index, cascade_index, vec4(P_world + depth_offset, 1.0));
    }
    var local_light_attenuation = f32(light_local.w != 0.0);
    if (local_light_attenuation != 0.0) {
        let array_index = i32((*light).depth_texture_base_index + cascade_index);
        local_light_attenuation = sample_shadow_map_hardware(light_local.xy, light_local.z, array_index);
    } else if (sun_outside_lit) {
        local_light_attenuation = 1.0;
    }
#ifdef LIGHT_TEXTURES
    if (local_light_attenuation != 0.0 && (*light).decal_index != 0xFFFFFFFFu) {
        let openhl_lp = (openhl_vb::clustered_decals.decals[(*light).decal_index].local_from_world *
            vec4(P_world, 1.0)).xyz;
        let openhl_uv = openhl_lp.xy * vec2(-0.5, 0.5) + 0.5;
        if (openhl_vb::clustered_decals.decals[(*light).decal_index].tag != 0u)
                || all(clamp(openhl_uv, vec2(0.0), vec2(1.0)) == openhl_uv) {
            let openhl_img = openhl_vb::clustered_decals.decals[(*light).decal_index].base_color_texture_index;
            local_light_attenuation *= textureSampleLevel(
                openhl_vb::clustered_decal_textures[openhl_img],
                openhl_vb::clustered_decal_sampler,
                openhl_uv - floor(openhl_uv),
                0.0
            ).r;
        } else {
            local_light_attenuation = 0.0;
        }
    }
#endif  // LIGHT_TEXTURES
    if (local_light_attenuation == 0.0) {
        return vec3(0.0);
    }
    var k = (*light).color.rgb * henyey_greenstein(dot(normalize(L), Rd_world)) * openhl_dscale * local_light_attenuation;
#ifdef ATMOSPHERE
    let P = P_world + depth_offset;
    let P_as = (atmosphere.world_to_atmosphere * vec4(P, 1.0)).xyz;
    let P_clamped = clamp_to_surface(atmosphere, P_as);
    let r = length(P_clamped);
    let mu_light = dot(L, normalize(P_clamped));
    k *= sample_transmittance_lut(r, mu_light) * calculate_visible_sun_ratio(atmosphere, r, mu_light, (*light).sun_disk_angular_size);
#endif
    return k;
}

// OpenHL patch (scenecost, `OPENHL_VOLFOG_FAST=1`): one listed volumetric point / spot light's
// in-scatter at a march sample, as the stock local loop computes it, without the step's common
// factors: colour × distance falloff × HL light clip × spot cone × shadow / light texture × the
// light's volumetric scale. 0 outside its range (the stock skip).
fn openhl_fast_local(light_id: u32, P_world: vec3<f32>, frag_coord_xy: vec2<f32>) -> vec3<f32> {
    let light = &clustered_lights.data[light_id];
    let light_to_frag = (*light).position_radius.xyz - P_world;
    let distance_square = dot(light_to_frag, light_to_frag);
    if (distance_square * (*light).color_inverse_square_range.w >= 1.0) {
        return vec3(0.0);
    }
    var a = getDistanceAttenuation(distance_square, (*light).color_inverse_square_range.w) *
        clustering::openhl_light_clip((*light).flags, P_world);
    if (a <= 0.0) {
        return vec3(0.0);
    }
    if (((*light).flags & POINT_LIGHT_FLAGS_SPOT_LIGHT_BIT) == 0u) {
        var shadow: f32 = 1.0;
        if (((*light).flags & POINT_LIGHT_FLAGS_SHADOWS_ENABLED_BIT) != 0u) {
            shadow = fetch_point_shadow_without_normal(light_id, vec4(P_world, 1.0), frag_coord_xy);
        }
#ifdef LIGHT_TEXTURES
        if (*light).decal_index != 0xFFFFFFFFu {
            let openhl_rel = (openhl_vb::clustered_decals.decals[(*light).decal_index].local_from_world *
                vec4(P_world, 1.0)).xyz;
            let openhl_uv = openhl_lighting::cubemap_uv(openhl_rel, openhl_vb::clustered_decals.decals[(*light).decal_index].tag);
            let openhl_img = openhl_vb::clustered_decals.decals[(*light).decal_index].base_color_texture_index;
            shadow *= textureSampleLevel(
                openhl_vb::clustered_decal_textures[openhl_img],
                openhl_vb::clustered_decal_sampler,
                openhl_uv,
                0.0
            ).r;
        }
#endif  // LIGHT_TEXTURES
        a *= shadow;
    } else {
        var spot_dir = vec3<f32>((*light).light_custom_data.x, 0.0, (*light).light_custom_data.y);
        spot_dir.y = sqrt(max(0.0, 1.0 - spot_dir.x * spot_dir.x - spot_dir.z * spot_dir.z));
        if ((*light).flags & POINT_LIGHT_FLAGS_SPOT_LIGHT_Y_NEGATIVE) != 0u {
            spot_dir.y = -spot_dir.y;
        }
        let cd = dot(-spot_dir, normalize(light_to_frag));
        let attenuation = saturate(cd * (*light).light_custom_data.z + (*light).light_custom_data.w);
        let spot_attenuation = attenuation * attenuation;
        var shadow: f32 = 1.0;
        if (((*light).flags & POINT_LIGHT_FLAGS_SHADOWS_ENABLED_BIT) != 0u) {
            shadow = fetch_spot_shadow_without_normal(light_id, vec4(P_world, 1.0), frag_coord_xy);
        }
#ifdef LIGHT_TEXTURES
        if (*light).decal_index != 0xFFFFFFFFu {
            let openhl_lp = (openhl_vb::clustered_decals.decals[(*light).decal_index].local_from_world *
                vec4(P_world, 1.0)).xyz;
            if openhl_lp.z < 0.0 {
                let openhl_uv = (openhl_lp.xy / (openhl_lp.z * (*light).spot_light_tan_angle)) * vec2(-0.5, 0.5) + 0.5;
                let openhl_img = openhl_vb::clustered_decals.decals[(*light).decal_index].base_color_texture_index;
                shadow *= textureSampleLevel(
                    openhl_vb::clustered_decal_textures[openhl_img],
                    openhl_vb::clustered_decal_sampler,
                    openhl_uv,
                    0.0
                ).r;
            }
        }
#endif  // LIGHT_TEXTURES
        a *= spot_attenuation * shadow;
    }
    let openhl_q = (*light).flags >> 24u;
    let openhl_scale = select(1.0, f32(openhl_q) / 8.0, openhl_q != 0u);
    return (*light).color_inverse_square_range.rgb * a * openhl_scale;
}
#endif  // OPENHL_FOG_FAST
