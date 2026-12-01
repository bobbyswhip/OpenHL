enable dual_source_blending;

#import bevy_pbr::atmosphere::{
    bindings::{view, settings},
    functions::{
        sample_transmittance_lut, sample_transmittance_lut_segment,
        sample_sky_view_lut, direction_world_to_atmosphere,
        uv_to_ray_direction, uv_to_ndc, sample_aerial_view_lut,
        sample_sun_radiance, ndc_to_camera_dist, raymarch_atmosphere, 
        get_view_position, max_atmosphere_distance
    },
};

#import bevy_core_pipeline::fullscreen_vertex_shader::FullscreenVertexOutput

#ifdef MULTISAMPLED
@group(0) @binding(13) var depth_texture: texture_depth_multisampled_2d;
#else
@group(0) @binding(13) var depth_texture: texture_depth_2d;
#endif

struct RenderSkyOutput {
#ifdef DUAL_SOURCE_BLENDING
    @location(0) @blend_src(0) inscattering: vec4<f32>,
    @location(0) @blend_src(1) transmittance: vec4<f32>,
#else
    @location(0) inscattering: vec4<f32>,
#endif
}

@fragment
fn main(in: FullscreenVertexOutput) -> RenderSkyOutput {
    let depth = textureLoad(depth_texture, vec2<i32>(in.position.xy), 0);

    let ray_dir_ws = uv_to_ray_direction(in.uv);
    let world_pos = get_view_position();
    let r = length(world_pos);
    let up = normalize(world_pos);
    let mu = dot(ray_dir_ws, up);
    let max_samples = settings.sky_max_samples;
    let should_raymarch = settings.rendering_method == 1u;

    var transmittance: vec3<f32>;
    var inscattering: vec3<f32>;

    let sun_radiance = sample_sun_radiance(ray_dir_ws);

    if depth == 0.0 {
        let ray_dir_as = direction_world_to_atmosphere(ray_dir_ws);
        transmittance = sample_transmittance_lut(r, mu);
        inscattering = sample_sky_view_lut(r, ray_dir_as);
        if should_raymarch {
            let t_max = max_atmosphere_distance(r, mu);
            let result = raymarch_atmosphere(world_pos, ray_dir_ws, t_max, max_samples, in.uv, true);
            inscattering = result.inscattering;
            transmittance = result.transmittance;
        }
        inscattering += sun_radiance * transmittance;
    } else {
        let t = ndc_to_camera_dist(vec3(uv_to_ndc(in.uv), depth));
        // OpenHL patch: UE AerialPerspectiveStartDepth (HL 0.3 km): nothing nearer is fogged and
        // the rest is fogged over the distance past it. render-57/59: in HL's dungeons, whose
        // lighting volumes keep the sun (as a pseudo light), the unshadowed aerial in-scatter over
        // 20-30 m became a white veil at the rooms' +11 stops of exposure.
        let t_ap = max(t - settings.openhl_aerial_start, 0.0);
        inscattering = sample_aerial_view_lut(in.uv, t_ap);
        transmittance = sample_transmittance_lut_segment(r, mu, t_ap);
        if should_raymarch {
            let result = raymarch_atmosphere(world_pos, ray_dir_ws, t_ap, max_samples, in.uv, false);
            inscattering = result.inscattering;
            transmittance = result.transmittance;
        }
        // OpenHL patch: HL's MountViewDistanceLimiter (`Overland_Global_Tech`, the post material
        // `MI_PP_DistanceFogSky` with SkyBlendPercent 100): above 85 m on a broom the ground blends
        // toward the sky up to MaxFogOnOffValue (0.3) by FullDistance (500 m). The sky colour is the
        // sky-view LUT in the pixel's direction, elevation clamped to the horizon (the ground below
        // reads as the horizon haze, not the planet's dark lower hemisphere).
        if settings.altitude_fog > 0.0 {
            let f = settings.altitude_fog * clamp(t / max(settings.altitude_fog_distance, 1e-3), 0.0, 1.0);
            var dir_as = direction_world_to_atmosphere(ray_dir_ws);
            dir_as = normalize(vec3(dir_as.x, max(dir_as.y, 0.02), dir_as.z));
            let sky = sample_sky_view_lut(r, dir_as);
            inscattering = mix(inscattering, sky, f);
            transmittance = transmittance * (1.0 - f);
        }
    }

    // exposure compensation
    inscattering *= view.exposure;
    
#ifdef DUAL_SOURCE_BLENDING
    return RenderSkyOutput(vec4(inscattering, 0.0), vec4(transmittance, 1.0));
#else
    let mean_transmittance = (transmittance.r + transmittance.g + transmittance.b) / 3.0;
    return RenderSkyOutput(vec4(inscattering, mean_transmittance));
#endif
    
}
