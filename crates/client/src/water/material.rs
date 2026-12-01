//! Water material: `StandardMaterial` (premultiplied alpha; Bevy's lights,
//! shadows and environment map) extended with HL's lake shading inputs — see
//! `water.wgsl` for what the shader does with them.

use bevy::{
    asset::uuid_handle,
    pbr::{ExtendedMaterial, MaterialExtension},
    prelude::*,
    render::render_resource::{AsBindGroup, ShaderType},
    shader::ShaderRef,
};

use super::data::{BodyJson, CURVE_SAMPLES, Coefficients, WaveJson};

/// Gerstner waves the shader sums (the strongest by slope).
pub const MAX_WAVES: usize = 16;

pub type WaterMaterial = ExtendedMaterial<StandardMaterial, WaterExt>;

const SHADER: Handle<Shader> = uuid_handle!("3b8e41a0-5d7c-4f5e-9c1b-7a2d9e6f0c43");

#[derive(Clone, Copy, Debug, ShaderType)]
pub struct WaterParams {
    /// x, y = data texture min (world x, z), z = its size (m), w = surface y.
    pub data: Vec4,
    /// rgb = absorption (1/m), w = depth scale (m) of the data texture.
    pub absorption: Vec4,
    /// rgb = scattering (1/m), w = coast range (m) of the data texture.
    pub scattering: Vec4,
    /// rgb = foam colour, w = shore foam strength (0 = off).
    pub foam: Vec4,
    /// x = tile (m), y = intensity, z = speed (m/s), w = flatten amount.
    pub detail: Vec4,
    /// soften start, soften width, flatten start, flatten width (m).
    pub detail_dist: Vec4,
    /// x = tile (m), y = intensity, z = speed (m/s), w = enabled.
    pub large: Vec4,
    /// soften start, soften width, flatten start, flatten width (m).
    pub wave_dist: Vec4,
    /// x = wave normal strength, y = wave flatten amount, z = coast falloff (m), w = LOD (0, 1, 2).
    pub misc: Vec4,
    /// x = height fog extinction at its base (1/m), y = fog base y, z = fog scale height (m), w = extra constant extinction (1/m).
    pub fog: Vec4,
    /// x = reflectance (Bevy's, f0 = 0.16 r²), y = shore fade depth (m), z = coast discard margin (m), w = debug view.
    pub surface: Vec4,
    /// x = distance (m) by which the LOD 0-only shading (Gerstner normals, shore foam) has faded
    /// out, y = by which the detail normals (LOD 2 drops them) have; each fade starts at 0.7×
    /// ([`super::WaterSettings::lod_fade`]).
    pub lod_fade: Vec4,
    /// Waves: x, y = direction (world x, z), z = wavenumber k (rad/m), w = amplitude (m).
    pub waves: [Vec4; MAX_WAVES],
    /// x = angular frequency (rad/s), y = phase.
    pub waves2: [Vec4; MAX_WAVES],
    /// HL's absorption / scattering (1/m, rgb) at `data::CURVE_SAMPLES` points of the depth
    /// mask (the data texture's R), docs/design/water.md "Colour and absorption".
    pub abs_curve: [Vec4; CURVE_SAMPLES],
    pub sca_curve: [Vec4; CURVE_SAMPLES],
    pub wave_count: u32,
}

#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
pub struct WaterExt {
    #[uniform(100)]
    pub params: WaterParams,
    #[texture(101)]
    #[sampler(102)]
    pub data: Handle<Image>,
    #[texture(103)]
    #[sampler(104)]
    pub normal: Handle<Image>,
}

impl MaterialExtension for WaterExt {
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Handle(SHADER)
    }
}

pub(super) fn build(app: &mut App) {
    // `OPENHL_WATER_PROBES=1`: the water reflects HL's reflection captures again (A/B; water.wgsl).
    // `OPENHL_WATER_PROBE_DIFFUSE=1`: its ambient comes from the captures again (lighter rectangles
    // on the Black Lake where their boxes cross it; water.wgsl).
    let mut defs = vec![];
    for (var, def) in [("OPENHL_WATER_PROBES", "OPENHL_WATER_PROBES"), ("OPENHL_WATER_PROBE_DIFFUSE", "OPENHL_WATER_PROBE_DIFFUSE")] {
        if std::env::var(var).is_ok_and(|v| v == "1") {
            defs.push(bevy::shader::ShaderDefVal::Bool(def.into(), true));
        }
    }
    let shader = Shader::from_wgsl_with_defs(include_str!("water.wgsl"), "openhl/water/water.wgsl", defs);
    if let Err(e) = app.world_mut().resource_mut::<Assets<Shader>>().insert(&SHADER, shader) {
        error!("water: could not register the shader: {e}");
    }
    app.add_plugins(MaterialPlugin::<WaterMaterial>::default());
}

/// HL's height fog + sky extinction for the water's own aerial perspective
/// (Bevy composites the atmosphere over opaque pixels only, before transparents).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Fog {
    pub sigma0: f32,
    pub base_y: f32,
    pub scale_height: f32,
    pub extra: f32,
}

impl Fog {
    pub fn from_look(look: &crate::render::HlLook, origin_z_cm: f32) -> Self {
        let f = &look.height_fog;
        let a = &look.atmosphere;
        let fog_mul = std::env::var("OPENHL_FOG").ok().and_then(|v| v.trim().parse::<f32>().ok()).unwrap_or(crate::render::sky::FOG_DENSITY_SCALE).max(0.0);
        // Same numbers as render::sky::HlLook::medium, per world metre.
        let sigma0 = f.density * fog_mul * 0.1 * f.volumetric_extinction_scale;
        let scale_height = if f.height_falloff > 0.0 { 1.0 / (f.height_falloff * 0.1 * std::f32::consts::LN_2) } else { 1e6 };
        let base_cm = f.height_ue_cm.or(a.world_base_height_ue_cm).unwrap_or(origin_z_cm - 10_000.0);
        let luma = |c: [f32; 3]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
        // Rayleigh + Mie near the ground (per km in atmosphere units → per world m with the aerial scale).
        let extra = (luma(a.rayleigh_scattering) * a.rayleigh_scattering_scale
            + luma(a.mie_scattering) * a.mie_scattering_scale
            + luma(a.mie_absorption) * a.mie_absorption_scale)
            * 1e-3
            * look.aerial_scale();
        Fog { sigma0, base_y: (base_cm - origin_z_cm) * 0.01, scale_height, extra }
    }
}

/// The per-body uniform for one LOD (`lod_fade`: [`super::WaterSettings::lod_fade`]).
pub fn params(b: &BodyJson, c: &Coefficients, lod: u32, fog: Fog, lod_fade: [f32; 2]) -> WaterParams {
    let s = &b.shading;
    let dn = &s.detail_normal;
    let ln = &s.large_normal;
    let wn = &s.wave_normal;
    let v3 = |a: [f32; 3], w: f32| Vec4::new(a[0], a[1], a[2], w);
    let mut p = WaterParams {
        data: Vec4::new(b.data.min_xz[0], b.data.min_xz[1], b.data.size_m.max(1.0), b.surface_y),
        absorption: v3(s.absorption_per_m, b.data.depth_scale_m.max(0.1)),
        scattering: v3(s.scattering_per_m, b.data.coast_range_m.max(0.1)),
        foam: v3(s.foam_color, if s.shore_foam { 0.6 } else { 0.0 }),
        detail: Vec4::new(dn.tile_m.max(0.1), if lod >= 2 { 0.0 } else { dn.intensity }, dn.speed * s.speed_scale, dn.flatten_amount),
        detail_dist: Vec4::new(dn.soften_start_m, dn.soften_width_m.max(1.0), dn.flatten_start_m, dn.flatten_width_m.max(1.0)),
        large: Vec4::new(ln.tile_m.max(1.0), ln.intensity, ln.speed * s.speed_scale, if ln.enabled { 1.0 } else { 0.0 }),
        wave_dist: Vec4::new(wn.soften_start_m, wn.soften_width_m.max(1.0), wn.flatten_start_m, wn.flatten_width_m.max(1.0)),
        misc: Vec4::new(wn.strength, wn.flatten_amount, b.waves.as_ref().map_or(1.5, |w| w.coast_falloff_m.max(0.1)), lod as f32),
        fog: Vec4::new(fog.sigma0, fog.base_y, fog.scale_height, fog.extra),
        surface: Vec4::new((s.f0.max(0.0) / 0.16).sqrt(), 0.25, super::data::CHUNK_MARGIN_M, debug_view()),
        lod_fade: Vec4::new(lod_fade[0], lod_fade[1], 0.0, 0.0),
        waves: [Vec4::ZERO; MAX_WAVES],
        waves2: [Vec4::ZERO; MAX_WAVES],
        abs_curve: std::array::from_fn(|i| Vec3::from(c.absorption[i]).extend(0.0)),
        sca_curve: std::array::from_fn(|i| Vec3::from(c.scattering[i]).extend(0.0)),
        wave_count: 0,
    };
    if lod == 0
        && let Some(w) = &b.waves
    {
        let g = w.wave_gravity.filter(|g| *g > 0.0).unwrap_or(9.81);
        for (i, wave) in strongest(&w.gerstner).into_iter().enumerate() {
            let k = std::f32::consts::TAU / wave.wavelength_m;
            let d = Vec2::from(wave.dir_xz).normalize_or(Vec2::X);
            let omega = (g * wave.gravity_multiplier.unwrap_or(1.0) * k).sqrt();
            p.waves[i] = Vec4::new(d.x, d.y, k, wave.amplitude_m);
            p.waves2[i] = Vec4::new(omega, wave.phase, 0.0, 0.0);
            p.wave_count = i as u32 + 1;
        }
    }
    p
}

/// The [`MAX_WAVES`] waves with the largest slope (amplitude × wavenumber).
fn strongest(waves: &[WaveJson]) -> Vec<&WaveJson> {
    let mut v: Vec<&WaveJson> = waves.iter().filter(|w| w.wavelength_m > 0.01 && w.amplitude_m > 0.0).collect();
    v.sort_by(|a, b| (b.amplitude_m / b.wavelength_m).total_cmp(&(a.amplitude_m / a.wavelength_m)));
    v.truncate(MAX_WAVES);
    v
}

/// `OPENHL_WATER_DEBUG`: 1 = water column depth, 2 = shading normal, 3 = coast distance, 4 = LOD.
fn debug_view() -> f32 {
    std::env::var("OPENHL_WATER_DEBUG").ok().and_then(|v| v.trim().parse::<f32>().ok()).unwrap_or(0.0)
}

/// The base material under the water shader.
pub fn base(roughness: f32) -> StandardMaterial {
    StandardMaterial {
        base_color: Color::WHITE,
        perceptual_roughness: roughness.clamp(0.089, 1.0),
        reflectance: 0.35,
        alpha_mode: AlphaMode::Premultiplied,
        // Fogged in the shader (see Fog).
        fog_enabled: false,
        ..default()
    }
}
