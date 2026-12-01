//! HL's rain-wet surfaces (audit gap #20, docs/research/missed-details.md §6 "wetness").
//!
//! HL wets the world with one deferred decal, `MI_WeatherDecalRain_Default` (DA_WeatherRain's
//! decal, placed on the actor tagged `Rain`). It multiplies albedo and roughness by the
//! MF_RainMultiplier outputs, with coverage from MF_WeatherSurfaceCommon and the MPC
//! `MP_EnvironmentalGlobals`, which the weather sequences drive. Ours is the same math as a shared
//! WGSL function (`openhl::wetness`, wetness.wgsl) applied to the resolved surface before lighting.
//! The values below are what that function reads:
//!
//! - **WeatherSurfaceDecalOpacity** = the sequence's `StormCoverage` curve [I: the native
//!   StormCoverage → MPC mapping isn't readable]. WEA_Stormy_01_SR ramps 0 → 1 over 35 s (cubic,
//!   flat tangents), holds, and falls over the last 56.4 s; WEA_LightRain_01_SR uses 10 s / 37.8 s
//!   (linear). WEA_FIG_07_Storm_SR's keys are normalised (0.02 → 0.2 of its length); it uses
//!   Stormy's times [I]. One sequence unit = one second [I], as in weather.rs.
//! - **Per-sequence MPC constants** (`SceneAction_WeatherSequenceEnvGlobalScalarConstantIn`): Far
//!   Coverage 0.4 (Stormy) / 0.25 (LightRain) / 1 (FIG_07); Macro Noise Scale 1 / 0.75 / 1 (MPC
//!   default); Macro Noise Bias 1 in all three.
//! - **DA_WeatherRain SurfaceParameters**: Weather Color Modifier 0.28, Edge Minimum −1.535 [I:
//!   taken as the coverage edge `Weather Edge Minimum`, as the DA field name says; the animation
//!   edge has its own `WeatherAnimation*` fields], Fade 45000/50000 cm, Macro Noise Tiling
//!   0.00075/0.00035 /cm. MPC defaults otherwise (Edge Strength 2.417, Weather Roughness 0.1857).
//! - **MI_WeatherDecalRain_Default**: Rain_Flat_Roughnes 0.75, Rain_Far_Flat_Roughnes 0.35,
//!   RoughSpec_Exp 3, Weather_Mask_Soft_Edge 50 cm; master defaults Base_Colour_Exp 0.4,
//!   Far_Base Colour_Min_Darken 0.6.
//! - **Rain mask**: HL's top-down world height (dry more than 220 cm under cover, soft 50 cm) is
//!   our [`super::RainOcclusion`] cover map, packed into [`WeatherSurface::cover`] (f16 pairs).
//! - **Slope** = 1 [I]: HL's baked `T_GlobalHeightEverything_SoftFoliage_A` slope mask is not bound.
//! - **Not ported**: the coverage particles' render target (term P, `VFX_NS_Rain_WeatherAnim`)
//!   and the ripple normals (the near ones come from that RT).
//! - **InsideMask**: zero opacity while the camera is in an interior region; the cover map also
//!   dries anything roofed.
//!
//! Cost: CPU only here (a ≤ 4096-cell f16 pack per frame while wet, logged on `wetness:` every
//! 10 s). In the shader, dry weather is one uniform branch (p0.x == 0).

use bevy::{asset::uuid_handle, pbr::OpenhlWeatherSurface, prelude::*};
use shared::weather::WeatherKind;

use super::{CELL_M, GRID, RainOcclusion};

/// `openhl::wetness` (wetness.wgsl): the binding-free math.
pub const SHADER: Handle<Shader> = uuid_handle!("5b8e2c71-9d4a-4f36-a1e0-7c3d92b6f418");
/// `openhl::wetness_view` (wetness_view.wgsl): the glue over mesh view bindings 40 / 41 (vendored
/// bevy_pbr `render::openhl_weather`); layers.wgsl and terrain.wgsl call `openhl_wetness`.
pub const VIEW_SHADER: Handle<Shader> = uuid_handle!("c41f7a39-2e6b-4d85-b9a7-0f52e8d36c90");

pub const NOISE: &str = "/Game/VFX/Textures/Noises/VFX_T_NoiseTiled_1_D";
pub const PARAMS: usize = 6;
/// Cover map as f16 pairs in `vec4<u32>`s: GRID² / 8 of them.
pub const COVER_VEC4S: usize = GRID * GRID / 8;
/// f16 for "open sky / not cast yet": the rain mask is then 1.
const OPEN_F16: f32 = -60000.0;

/// HL's per-sequence weather-surface values (module doc).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RainSurfaceSeq {
    /// StormCoverage ramp in / out (s).
    pub ramp_in: f32,
    pub ramp_out: f32,
    /// Cubic (flat tangents) keys, else linear.
    pub cubic: bool,
    pub far_coverage: f32,
    pub macro_noise_scale: f32,
    pub macro_noise_bias: f32,
}

pub const STORMY: RainSurfaceSeq = RainSurfaceSeq { ramp_in: 35.0, ramp_out: 180.0 - 123.63025, cubic: true, far_coverage: 0.4, macro_noise_scale: 1.0, macro_noise_bias: 1.0 };
pub const LIGHT_RAIN: RainSurfaceSeq = RainSurfaceSeq { ramp_in: 10.0, ramp_out: 180.0 - 142.22215, cubic: false, far_coverage: 0.25, macro_noise_scale: 0.75, macro_noise_bias: 1.0 };
pub const FIG_07: RainSurfaceSeq = RainSurfaceSeq { far_coverage: 1.0, ..STORMY };

pub fn seq_of(kind: WeatherKind) -> Option<RainSurfaceSeq> {
    match kind {
        WeatherKind::Storm => Some(STORMY),
        WeatherKind::LightRain => Some(LIGHT_RAIN),
        WeatherKind::StoryStorm => Some(FIG_07),
        _ => None,
    }
}

// DA_WeatherRain / MPC / MI constants (module doc).
const WEATHER_COLOR_MODIFIER: f32 = 0.28;
const BASE_COLOUR_EXP: f32 = 0.4;
const FAR_MIN_DARKEN: f32 = 0.6;
const RAIN_FLAT_ROUGHNESS: f32 = 0.75;
const WEATHER_ROUGHNESS: f32 = 0.1857;
const ROUGH_SPEC_EXP: f32 = 3.0;
const RAIN_FAR_FLAT_ROUGHNESS: f32 = 0.35;
const EDGE_STRENGTH: f32 = 2.417;
const EDGE_MINIMUM: f32 = -1.535;
const FADE_START_M: f32 = 450.0;
const FADE_END_M: f32 = 500.0;
/// UE /cm tilings → /m.
const NOISE_TILING_1: f32 = 0.00075 * 100.0;
const NOISE_TILING_2: f32 = 0.00035 * 100.0;
const MASK_DEPTH_M: f32 = 2.2;
const MASK_SOFT_EDGE_M: f32 = 0.5;

pub fn enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_WETNESS").map_or(true, |v| v != "0"))
}

/// StormCoverage progress along the current (or last) rain sequence's ramp.
#[derive(Resource, Default)]
pub struct WetProgress {
    pub t: f32,
    pub seq: Option<RainSurfaceSeq>,
}

/// The StormCoverage value at ramp position `t` (0..1).
pub fn coverage_curve(seq: &RainSurfaceSeq, t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if seq.cubic { t * t * (3.0 - 2.0 * t) } else { t }
}

/// Advances the ramp: up while `raining` (the sequence's ramp-in), down otherwise (its fade-out).
pub fn advance(p: &mut WetProgress, kind: WeatherKind, raining: bool, dt: f32) {
    if raining && let Some(s) = seq_of(kind) {
        p.seq = Some(s);
    }
    let Some(s) = p.seq else {
        p.t = 0.0;
        return;
    };
    p.t = if raining { p.t + dt / s.ramp_in } else { p.t - dt / s.ramp_out }.clamp(0.0, 1.0);
}

pub fn params(seq: &RainSurfaceSeq, opacity: f32, cover_origin: Vec2) -> [Vec4; PARAMS] {
    let bias_fit = -2.0 + (0.4 + 2.0) * seq.macro_noise_bias;
    [
        Vec4::new(opacity, seq.far_coverage, seq.macro_noise_scale * 2.0, bias_fit),
        Vec4::new(WEATHER_COLOR_MODIFIER, BASE_COLOUR_EXP, FAR_MIN_DARKEN, 1.0),
        Vec4::new(RAIN_FLAT_ROUGHNESS, WEATHER_ROUGHNESS, ROUGH_SPEC_EXP, RAIN_FAR_FLAT_ROUGHNESS),
        Vec4::new(EDGE_STRENGTH, EDGE_MINIMUM, FADE_START_M, FADE_END_M),
        Vec4::new(NOISE_TILING_1, NOISE_TILING_2, MASK_DEPTH_M, MASK_SOFT_EDGE_M),
        Vec4::new(cover_origin.x, cover_origin.y, CELL_M, GRID as f32),
    ]
}

/// IEEE binary16 bits of `x` (round to nearest, saturating to ±max; NaN never passed in).
pub fn f16_bits(x: f32) -> u16 {
    let b = x.to_bits();
    let sign = ((b >> 16) & 0x8000) as u16;
    let e = ((b >> 23) & 0xff) as i32 - 127 + 15;
    let m = b & 0x7f_ffff;
    if e >= 31 {
        return sign | 0x7bff;
    }
    if e <= 0 {
        if e < -10 {
            return sign;
        }
        let m = (m | 0x80_0000) >> (1 - e);
        return sign | ((m + 0x1000) >> 13) as u16;
    }
    let v = ((e as u32) << 10) | (m >> 13);
    let v = v + ((m >> 12) & 1);
    if v >= 0x7c00 { sign | 0x7bff } else { sign | v as u16 }
}

/// Packs the cover heights (∞ / NaN = open) as WGSL `unpack2x16float` pairs: cell i is half
/// (i & 1) of u32 (i / 2), which is component (i / 2) % 4 of vec4 i / 8.
pub fn pack_cover(cells: &[f32], out: &mut [UVec4]) {
    for (q, v) in out.iter_mut().enumerate() {
        let mut w = [0u32; 4];
        for (c, wc) in w.iter_mut().enumerate() {
            let i = (q * 4 + c) * 2;
            let h = |k: usize| {
                let y = cells.get(k).copied().unwrap_or(f32::NAN);
                f16_bits(if y.is_finite() { y } else { OPEN_F16 }) as u32
            };
            *wc = h(i) | (h(i + 1) << 16);
        }
        *v = UVec4::from_array(w);
    }
}

/// Loads HL's macro noise from the cache's `materials` dir (exported in the background on first use).
fn load_noise(dir: &std::path::Path, images: &mut Assets<Image>, asked: &mut bool) -> Option<Handle<Image>> {
    let leaf = NOISE.rsplit('/').next().unwrap_or(NOISE);
    let file = dir.join(format!("{leaf}.ktx2"));
    if !file.exists() {
        #[cfg(not(target_arch = "wasm32"))]
        if !*asked {
            *asked = true;
            let d = dir.to_path_buf();
            std::thread::spawn(move || {
                if let Err(e) = crate::render::fogcards::export_texture(NOISE, leaf, &d) {
                    warn!("wetness: texture {NOISE}: {e:#}");
                }
            });
        }
        return None;
    }
    let mut img = crate::texstream::load_capped(&file, false, u32::MAX).map_err(|e| warn!("wetness: {}: {e}", file.display())).ok()?;
    // UE's TextureSampleParameter2D on a tiled noise: wrap, linear.
    img.sampler = bevy::image::ImageSampler::Descriptor(bevy::image::ImageSamplerDescriptor {
        address_mode_u: bevy::image::ImageAddressMode::Repeat,
        address_mode_v: bevy::image::ImageAddressMode::Repeat,
        mag_filter: bevy::image::ImageFilterMode::Linear,
        min_filter: bevy::image::ImageFilterMode::Linear,
        mipmap_filter: bevy::image::ImageFilterMode::Linear,
        ..default()
    });
    Some(images.add(img))
}

#[derive(Default)]
struct Diag {
    pack_ms: f32,
    frames: u32,
    log_at: f32,
    noise_asked: bool,
    noise_retry_at: f32,
    uploads: u32,
    cover: Vec<UVec4>,
}

#[allow(clippy::too_many_arguments)]
fn update_weather_surface(
    time: Res<Time<Real>>,
    weather: Option<Res<crate::weather::Weather>>,
    occ: Option<Res<RainOcclusion>>,
    stream: Option<Res<crate::world::stream::WorldStream>>,
    shelter: Option<Res<super::CameraShelter>>,
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
    mut progress: ResMut<WetProgress>,
    mut surf: ResMut<OpenhlWeatherSurface>,
    mut images: ResMut<Assets<Image>>,
    mut diag: Local<Diag>,
) {
    let Some(weather) = weather else { return };
    let w = &weather.0;
    // Snow is not rain: no wet coverage under HL's snowfall (`weather::liquid_rain`).
    let raining = seq_of(w.kind).is_some() && crate::weather::liquid_rain(w) > 0.05;
    advance(&mut progress, w.kind, raining, time.delta_secs());
    let cam = cams.iter().find(|(_, c)| c.is_active).map(|(t, _)| t.translation());
    let indoors = crate::weather::camera_indoors(stream.as_deref(), cam, shelter.as_deref());
    let opacity = match progress.seq {
        Some(s) if !indoors && enabled() => coverage_curve(&s, progress.t),
        _ => 0.0,
    };
    if opacity <= 0.0 {
        // Dry: one upload of the zero opacity, then nothing.
        if surf.params[0].x != 0.0 {
            surf.params[0].x = 0.0;
            surf.generation += 1;
        }
        return;
    }
    let now = time.elapsed_secs();
    if surf.noise.is_none()
        && now >= diag.noise_retry_at
        && let Some(ws) = stream.as_deref()
    {
        diag.noise_retry_at = now + 2.0;
        surf.noise = load_noise(&ws.dir.join("materials"), &mut images, &mut diag.noise_asked);
    }
    let started = std::time::Instant::now();
    let origin = occ.as_deref().map_or(Vec2::ZERO, |o| o.origin);
    let seq = progress.seq.unwrap_or(STORMY);
    let new_params = params(&seq, opacity, origin);
    let mut cover = std::mem::take(&mut diag.cover);
    cover.resize(COVER_VEC4S, UVec4::ZERO);
    match occ.as_deref().filter(|o| o.enabled) {
        Some(o) => pack_cover(o.cells(), &mut cover),
        None => pack_cover(&[], &mut cover),
    }
    // Upload only on change (the render side writes the uniform when `generation` moves).
    if surf.params != new_params || surf.cover != cover {
        let s = surf.as_mut();
        s.params = new_params;
        s.cover.clone_from(&cover);
        s.generation += 1;
        diag.uploads += 1;
    }
    diag.cover = cover;
    diag.pack_ms += started.elapsed().as_secs_f32() * 1000.0;
    diag.frames += 1;
    if now >= diag.log_at {
        info!(
            "wetness: {:?} opacity {opacity:.2} (ramp {:.2}), far coverage {:.2}, noise {}, pack {:.4} ms/frame over {} frames",
            w.kind,
            progress.t,
            seq.far_coverage,
            if surf.noise.is_some() { "ready" } else { "pending" },
            diag.pack_ms / diag.frames.max(1) as f32,
            diag.frames
        );
        info!("wetness: {} uniform upload(s) in the last {} frames", diag.uploads, diag.frames);
        diag.log_at = now + 10.0;
        diag.pack_ms = 0.0;
        diag.frames = 0;
        diag.uploads = 0;
    }
}

pub struct WetnessPlugin;

impl Plugin for WetnessPlugin {
    fn build(&self, app: &mut App) {
        {
            let mut shaders = app.world_mut().resource_mut::<Assets<Shader>>();
            for (h, src, path) in [(&SHADER, include_str!("wetness.wgsl"), "openhl/render/rainocc/wetness.wgsl"), (&VIEW_SHADER, include_str!("wetness_view.wgsl"), "openhl/render/rainocc/wetness_view.wgsl")] {
                if let Err(e) = shaders.insert(h, Shader::from_wgsl(src, path)) {
                    error!("wetness: could not register {path}: {e}");
                }
            }
        }
        app.init_resource::<OpenhlWeatherSurface>().init_resource::<WetProgress>().add_systems(Update, update_weather_surface.after(super::update_rain_occlusion));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coverage_follows_hl_sequences() {
        let mut p = WetProgress::default();
        advance(&mut p, WeatherKind::Clear, false, 1.0);
        assert_eq!(p.t, 0.0);
        // Stormy: 35 s to full, cubic (flat start).
        for _ in 0..35 {
            advance(&mut p, WeatherKind::Storm, true, 1.0);
        }
        assert!((p.t - 1.0).abs() < 1e-4);
        assert!(coverage_curve(&STORMY, 0.1) < 0.1);
        // Clearing keeps Stormy's fade-out (56.4 s), not an instant dry.
        advance(&mut p, WeatherKind::Clear, false, 28.0);
        assert!((p.t - (1.0 - 28.0 / STORMY.ramp_out)).abs() < 1e-4);
        assert_eq!(p.seq, Some(STORMY));
        // Light rain: linear 10 s.
        let mut q = WetProgress::default();
        advance(&mut q, WeatherKind::LightRain, true, 5.0);
        assert!((coverage_curve(&LIGHT_RAIN, q.t) - 0.5).abs() < 1e-4);
        assert_eq!(seq_of(WeatherKind::StoryStorm).map(|s| s.far_coverage), Some(1.0));
    }

    #[test]
    fn params_match_hl_values() {
        let p = params(&STORMY, 1.0, Vec2::new(3.0, 4.0));
        // MF_Fit(1, 0..1 → −2..0.4) = 0.4.
        assert!((p[0].w - 0.4).abs() < 1e-6);
        assert_eq!(p[0].z, 2.0);
        assert_eq!(p[1].x, 0.28);
        assert!((p[4].x - 0.075).abs() < 1e-6);
        assert_eq!(p[5], Vec4::new(3.0, 4.0, CELL_M, GRID as f32));
    }

    #[test]
    fn f16_packing_round_trips() {
        for x in [0.0f32, 1.0, -1.0, 12.5, -67.25, 300.75, -1000.0, 0.0001] {
            let h = f16_bits(x);
            // Decode (normal numbers only).
            let s = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
            let e = ((h >> 10) & 0x1f) as i32;
            let m = (h & 0x3ff) as f32;
            let v = if e == 0 { s * m * 2f32.powi(-24) } else { s * (1.0 + m / 1024.0) * 2f32.powi(e - 15) };
            assert!((v - x).abs() <= x.abs() / 1024.0 + 1e-4, "{x} → {v}");
        }
        let mut out = vec![UVec4::ZERO; COVER_VEC4S];
        let mut cells = vec![f32::INFINITY; GRID * GRID];
        cells[0] = 1.0;
        cells[1] = f32::NAN;
        cells[10] = 2.0;
        pack_cover(&cells, &mut out);
        assert_eq!(out[0].x & 0xffff, f16_bits(1.0) as u32);
        assert_eq!(out[0].x >> 16, f16_bits(OPEN_F16) as u32);
        // Cell 10 → u32 5 → vec4 1, component 1, low half.
        assert_eq!(out[1].y & 0xffff, f16_bits(2.0) as u32);
    }

    #[test]
    fn system_initialises_in_a_world() {
        let mut world = World::new();
        let mut s = IntoSystem::into_system(update_weather_surface);
        s.initialize(&mut world);
    }

    /// Every importable WGSL module (client + vendored + registry Bevy), like render::shadercheck.
    fn composer() -> naga_oil::compose::Composer {
        use naga_oil::compose::{ComposableModuleDescriptor, Composer, ShaderLanguage};
        use std::path::{Path, PathBuf};
        fn under(dir: &Path, out: &mut Vec<PathBuf>) {
            for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    under(&p, out);
                } else if p.extension().is_some_and(|x| x == "wgsl") {
                    out.push(p);
                }
            }
        }
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut roots = vec![repo.join("crates/client/src")];
        let vendored: Vec<String> = std::fs::read_dir(repo.join("vendor")).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        roots.extend(vendored.iter().map(|v| repo.join("vendor").join(v).join("src")));
        let home = std::env::var("CARGO_HOME").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from(std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).unwrap_or_default()).join(".cargo"));
        for reg in std::fs::read_dir(home.join("registry/src")).into_iter().flatten().flatten() {
            for c in std::fs::read_dir(reg.path()).into_iter().flatten().flatten() {
                let n = c.file_name().to_string_lossy().into_owned();
                if n.starts_with("bevy_") && n.ends_with("-0.19.1") && !vendored.iter().any(|v| n.starts_with(&format!("{v}-"))) {
                    roots.push(c.path().join("src"));
                }
            }
        }
        let mut seen = std::collections::HashSet::new();
        let mut pending = vec![];
        for r in roots {
            let mut files = vec![];
            under(&r, &mut files);
            for f in files {
                let Ok(src) = std::fs::read_to_string(&f) else { continue };
                let Some(path) = src.lines().find_map(|l| l.trim().strip_prefix("#define_import_path").map(|p| p.trim().to_owned())) else { continue };
                if seen.insert(path) {
                    pending.push((f.to_string_lossy().into_owned(), src));
                }
            }
        }
        let mut c = Composer::non_validating().with_capabilities(naga::valid::Capabilities::all());
        loop {
            let before = pending.len();
            pending.retain(|(file, src)| {
                c.add_composable_module(ComposableModuleDescriptor { source: src, file_path: file, language: ShaderLanguage::Wgsl, as_name: None, additional_imports: &[], shader_defs: std::collections::HashMap::new() }).is_err()
            });
            if pending.is_empty() || pending.len() == before {
                break;
            }
        }
        c
    }

    /// Whether any entry point of `src` (composed under `list`) statically uses group 0 binding 40
    /// or 41 (the wet-surface view bindings), after naga validation.
    fn uses_wet_bindings(c: &mut naga_oil::compose::Composer, src: &str, file: &str, list: &[&str]) -> bool {
        use naga_oil::compose::{NagaModuleDescriptor, ShaderDefValue};
        let mut d: std::collections::HashMap<String, ShaderDefValue> = list.iter().map(|k| (k.to_string(), ShaderDefValue::Bool(true))).collect();
        for (k, v) in [("MATERIAL_BIND_GROUP", 3), ("MAX_DIRECTIONAL_LIGHTS", 10), ("MAX_CASCADES_PER_LIGHT", 4), ("AVAILABLE_STORAGE_BUFFER_BINDINGS", 16), ("MAX_RECT_LIGHTS", 8), ("SCREEN_SPACE_SPECULAR_TRANSMISSION_BLUR_TAPS", 8), ("SORTED_FRAGMENT_MAX_COUNT", 8)] {
            d.insert(k.into(), ShaderDefValue::UInt(v));
        }
        let module = match c.make_naga_module(NagaModuleDescriptor { source: src, file_path: file, shader_defs: d, ..Default::default() }) {
            Ok(m) => m,
            Err(e) => panic!("{file}: {}", e.emit_to_string(c)),
        };
        let info = naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all()).validate(&module).unwrap_or_else(|e| panic!("{file}: validation: {}", e.emit_to_string(src)));
        let wet: Vec<_> = module.global_variables.iter().filter(|(_, g)| g.binding.as_ref().is_some_and(|b| b.group == 0 && (b.binding == 40 || b.binding == 41))).map(|(h, _)| h).collect();
        (0..module.entry_points.len()).any(|i| wet.iter().any(|h| !info.get_entry_point(i)[*h].is_empty()))
    }

    /// The lead's prepass condition: the prepass view layouts don't bind 40 / 41, so no prepass
    /// variant may use them; the main passes do. Foliage stays dry.
    #[test]
    fn wet_bindings_main_pass_only() {
        let mut c = composer();
        let terrain = include_str!("../../terrain/terrain.wgsl");
        let main = ["VERTEX_POSITIONS", "VERTEX_NORMALS", "VERTEX_UVS", "VERTEX_UVS_A", "VERTEX_OUTPUT_INSTANCE_INDEX", "DEPTH_PREPASS", "TONEMAP_IN_SHADER"];
        assert!(uses_wet_bindings(&mut c, terrain, "terrain.wgsl", &main), "terrain main pass applies wetness");
        let pre = ["VERTEX_POSITIONS", "VERTEX_NORMALS", "VERTEX_UVS", "VERTEX_UVS_A", "VERTEX_OUTPUT_INSTANCE_INDEX", "PREPASS_PIPELINE", "PREPASS_FRAGMENT", "DEFERRED_PREPASS", "NORMAL_PREPASS_OR_DEFERRED_PREPASS"];
        assert!(!uses_wet_bindings(&mut c, terrain, "terrain.wgsl", &pre), "terrain prepass must not use bindings 40/41");
        let layers = include_str!("../../hlmaterial/layers.wgsl");
        let lm = ["VERTEX_POSITIONS", "VERTEX_NORMALS", "VERTEX_UVS", "VERTEX_UVS_A", "VERTEX_OUTPUT_INSTANCE_INDEX", "DEPTH_PREPASS", "TONEMAP_IN_SHADER", "BINDLESS", "VERTEX_TANGENTS", "VERTEX_COLORS", "STANDARD_MATERIAL_NORMAL_MAP"];
        assert!(uses_wet_bindings(&mut c, layers, "layers.wgsl", &lm), "layers main pass applies wetness");
        let mut lf = lm.to_vec();
        lf.push("LAYERS_FOLIAGE");
        assert!(!uses_wet_bindings(&mut c, layers, "layers.wgsl", &lf), "foliage stays dry (HL's foliage has no coverage fn)");
    }

    /// The shared shader module composes and validates (naga_oil, as Bevy builds it).
    #[test]
    fn wetness_wgsl_composes() {
        use naga_oil::compose::{ComposableModuleDescriptor, Composer, NagaModuleDescriptor, ShaderLanguage};
        let mut c = Composer::default();
        c.add_composable_module(ComposableModuleDescriptor {
            source: include_str!("wetness.wgsl"),
            file_path: "wetness.wgsl",
            language: ShaderLanguage::Wgsl,
            as_name: None,
            additional_imports: &[],
            shader_defs: std::collections::HashMap::new(),
        })
        .expect("module");
        let src = "#import openhl::wetness::{WetParams, wet_multipliers, wet_rain_mask, wet_noise_uv1, wet_noise_uv2}
@group(0) @binding(0) var<uniform> w: WetParams;
@fragment fn f(@location(0) wp: vec3<f32>) -> @location(0) vec4<f32> {
    let rm = wet_rain_mask(w, wp.y, 5.0);
    let m = wet_multipliers(w, wp, vec3<f32>(0.0, 1.0, 0.0), vec3<f32>(0.0), rm, wet_noise_uv1(w, wp).x, wet_noise_uv2(w, wp).y);
    return vec4<f32>(m, 0.0, 1.0);
}";
        let module = c.make_naga_module(NagaModuleDescriptor { source: src, file_path: "t.wgsl", ..Default::default() }).expect("compose");
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all()).validate(&module).expect("valid");
    }
}
