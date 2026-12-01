// OpenHL patch (forest-mood 2026-10-16): UE 4.27 film grain
// (kit Engine/Shaders/Private/PostProcessTonemap.usf, `GrainFromUV`, USE_GRAIN_INTENSITY,
// USE_GRAIN_JITTER). See `bevy_post_process::effect_stack::FilmGrain`.

#define_import_path bevy_post_process::effect_stack::film_grain

#import bevy_post_process::effect_stack::chromatic_aberration::source_texture

struct FilmGrainSettings {
    // GrainScaleBiasJitter.x: GrainIntensity.
    scale: f32,
    // GrainScaleBiasJitter.y: 1 - 0.5 * GrainIntensity.
    bias: f32,
    // GrainScaleBiasJitter.z: GrainJitter.
    jitter: f32,
    unused: u32,
    // GrainRandomFull.xy: this frame's random UV offset.
    random: vec2<f32>,
    unused_2: vec2<f32>,
}

const GRAIN_THRESHOLD: f32 = 1e-4;

@group(0) @binding(6) var<uniform> film_grain_settings: FilmGrainSettings;

// UE `GrainFromUV`: `frac(sin(GrainUV.x + GrainUV.y * 543.31) * 493013.0)`, GrainUV = uv + random.
fn film_grain_value(uv: vec2<f32>) -> f32 {
    let g = uv + film_grain_settings.random;
    return fract(sin(g.x + g.y * 543.31) * 493013.0);
}

// UE grain jitter: the scene sample moves toward a half-texel offset by (1 - Grain^2) * GrainJitter.
fn film_grain_uv(uv: vec2<f32>) -> vec2<f32> {
    if (film_grain_settings.jitter < GRAIN_THRESHOLD) {
        return uv;
    }
    let dims = vec2<f32>(textureDimensions(source_texture).xy);
    let grain = film_grain_value(uv);
    let offset_uv = uv + vec2(-0.5, 0.5) / dims;
    return mix(uv, offset_uv, (1.0 - grain * grain) * film_grain_settings.jitter);
}

// UE grain intensity: `LinearColor *= Grain * scale + bias` (after exposure and vignette, before
// the colour LUT).
fn film_grain(uv: vec2<f32>, color: vec3<f32>) -> vec3<f32> {
    if (film_grain_settings.scale < GRAIN_THRESHOLD) {
        return color;
    }
    let grain = film_grain_value(uv);
    return color * (grain * film_grain_settings.scale + film_grain_settings.bias);
}
