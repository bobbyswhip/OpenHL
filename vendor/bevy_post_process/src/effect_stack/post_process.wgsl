// Miscellaneous postprocessing effects: lens distortion, chromatic aberration, vignette and
// (OpenHL patch) UE 4.27 film grain, in UE's tonemapper order: the grain's sub-texel jitter moves
// the scene sample, the grain multiply follows the vignette and precedes the colour LUT.

#import bevy_core_pipeline::fullscreen_vertex_shader::FullscreenVertexOutput
#import bevy_post_process::effect_stack::chromatic_aberration::chromatic_aberration
#import bevy_post_process::effect_stack::film_grain::{film_grain, film_grain_uv}
#import bevy_post_process::effect_stack::lens_distortion::lens_distortion
#import bevy_post_process::effect_stack::vignette::vignette

@fragment
fn fragment_main(in: FullscreenVertexOutput) -> @location(0) vec4<f32> {
    let distorted_uv = lens_distortion(film_grain_uv(in.uv));
    let color = chromatic_aberration(distorted_uv);
    return vec4(film_grain(in.uv, vignette(in.uv, color)), 1.0);
}
