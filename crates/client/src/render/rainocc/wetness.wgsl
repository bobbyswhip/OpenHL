#define_import_path openhl::wetness

// HL's rain-wet surfaces (render/rainocc/wetness.rs): the math of the world rain decal
// `MI_WeatherDecalRain_Default` (M_WeatherDecalRain → MF_RainAnimationCoverageShared →
// MF_WeatherSurfaceCommon, MF_RainMultiplier; kit Weather plugin graphs), applied as multipliers on
// the resolved surface before lighting (a forward renderer has no GBuffer decal).
//
// Binding-free: callers pass the global parameters, the rain mask and the two macro-noise samples.
//
// Parameter layout (wetness.rs `params`, uploaded as bevy_pbr `OpenhlWeatherSurface::params[0..6]`):
//   cov = (WeatherSurfaceDecalOpacity, Weather Far Coverage, Macro Noise Scale × 2,
//         MF_Fit(Macro Noise Bias, 0..1 → −2..0.4))
//   color = (Weather Color Modifier, Base_Colour_Exp, Far_Base Colour_Min_Darken, Slope)
//   rough = (Rain_Flat_Roughnes, Weather Roughness, RoughSpec_Exp, Rain_Far_Flat_Roughnes)
//   edge = (Weather Edge Strength, Weather Edge Minimum, Fade Start (m), Fade End (m))
//   noise = (Noise 1 tiling (/m), Noise 2 tiling (/m), rain-mask depth (m), soft edge (m))
//   map = (cover map origin x, origin z (m), cell (m), cells per side)
// Dry weather: cov.x == 0 and the caller returns before any of this.

struct WetParams {
    cov: vec4<f32>,
    color: vec4<f32>,
    rough: vec4<f32>,
    edge: vec4<f32>,
    noise: vec4<f32>,
    map: vec4<f32>,
}

// UE MF_Fit without the clamp (its defaults).
fn wet_fit(v: f32, lo: f32, hi: f32) -> f32 {
    return (v - lo) / max(hi - lo, 1e-4);
}

// MF_RainMultiplier's top-down height mask: wet within `depth` below the highest cover above the
// point, soft over `edge` (UE: Z − (H − 220 cm), / 50 cm). `cover_top` = rainocc's first hit from
// above; open sky / unknown = a very low value (mask 1).
fn wet_rain_mask(w: WetParams, y: f32, cover_top: f32) -> f32 {
    return saturate((y - (cover_top - w.noise.z)) / max(w.noise.w, 1e-4));
}

// Macro noise UVs: UE world XY (cm) × tiling; ours (m, Y up) → UE XY = (x, z) × 100.
fn wet_noise_uv1(w: WetParams, wp: vec3<f32>) -> vec2<f32> {
    return wp.xz * w.noise.x;
}
fn wet_noise_uv2(w: WetParams, wp: vec3<f32>) -> vec2<f32> {
    return wp.xz * w.noise.y;
}

// (albedo multiplier, roughness multiplier). `n1`, `n2` = VFX_T_NoiseTiled_1_D.r at the two UVs.
fn wet_multipliers(w: WetParams, wp: vec3<f32>, n_world: vec3<f32>, cam: vec3<f32>, rm: f32, n1: f32, n2: f32) -> vec2<f32> {
    // Horizontal camera distance (UE: |cam − P| × (1, 1, 0)).
    let d = distance(wp.xz, cam.xz);
    // MF_WeatherSurfaceCommon.Coverage, without the particle-animation term P (HL's coverage RT).
    let m = saturate(max(n1, n2) * w.cov.z * rm + w.cov.w * rm);
    let near_w = 1.0 - saturate(wet_fit(d, w.edge.z, w.edge.w));
    let edge = saturate(n_world.y * w.edge.x + w.edge.y);
    let coverage = mix(w.cov.y, m, near_w) * edge;
    // MF_RainAnimationCoverageShared.Opacity = Coverage × Slope; the decal's alpha × the MPC opacity.
    let slope = w.color.w;
    let a = max(coverage * slope * w.cov.x, 1e-6);
    // MF_RainMultiplier: its far fade starts |Start − End| before each end.
    let span = abs(w.edge.z - w.edge.w);
    let far = saturate(wet_fit(d, w.edge.z - span, w.edge.w - span));
    let bc_near = mix(1.0, mix(1.0, w.color.x, saturate(pow(a, w.color.y))), rm);
    let bc_far = mix(w.color.z, w.color.x, slope);
    let r_near = mix(1.0, mix(w.rough.x, w.rough.y, pow(a, w.rough.z)), rm);
    let r_far = mix(1.0, w.rough.w, slope);
    let wet = vec2<f32>(mix(bc_near, bc_far, far), mix(r_near, r_far, far));
    // The decal's own opacity (WeatherSurfaceDecalOpacity) blends it over the surface.
    return mix(vec2<f32>(1.0), wet, saturate(w.cov.x));
}
