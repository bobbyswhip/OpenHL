//! `water.json` (docs/design/M2.5-water-format.md) → CPU-side data ready to
//! become assets: parsed JSON, per-body data textures, the detail normal maps
//! and the list of surface chunks that hold water. Runs on a background task.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::Instant,
};

use anyhow::{Context, bail};
use bevy::{
    asset::RenderAssetUsages,
    image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor},
    prelude::*,
    render::render_resource::{Extent3d, TextureDimension, TextureFormat},
};
use serde::Deserialize;

/// Side of one surface chunk (m). Every chunk shares one flat quad mesh.
pub const CHUNK_M: f32 = 64.0;
/// Chunks whose water mask reaches within this distance (m, outside the coast) are kept.
pub const CHUNK_MARGIN_M: f32 = 8.0;

// ---------------------------------------------------------------------------
// JSON
// ---------------------------------------------------------------------------

#[derive(Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct WaterJson {
    pub format: u32,
    pub sources: Vec<String>,
    pub origin_ue_cm: Option<[f64; 3]>,
    pub textures_dir: String,
    pub bodies: Vec<BodyJson>,
    pub swim_volumes: Vec<VolumeJson>,
}

#[derive(Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct BodyJson {
    pub name: String,
    pub kind: String,
    pub preset: Option<String>,
    pub surface_y: f32,
    pub center_xz: [f32; 2],
    pub half_extents_xz: [f32; 2],
    pub data: DataJson,
    pub shading: ShadingJson,
    pub waves: Option<WavesJson>,
    /// HL's raw material parameters (merged instance chain), when the exporter wrote them.
    pub hl_parameters: Option<HlParamsJson>,
}

#[derive(Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct HlParamsJson {
    pub scalars: HashMap<String, f32>,
    pub vectors: HashMap<String, [f32; 4]>,
    pub static_switches: HashMap<String, bool>,
}

#[derive(Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct DataJson {
    pub file: String,
    pub min_xz: [f32; 2],
    pub size_m: f32,
    pub depth_scale_m: f32,
    pub coast_range_m: f32,
    pub max_depth_m: f32,
}

#[derive(Deserialize, Clone, Debug)]
#[serde(default)]
pub struct ShadingJson {
    pub absorption_per_m: [f32; 3],
    pub scattering_per_m: [f32; 3],
    pub roughness: f32,
    pub f0: f32,
    pub foam_color: [f32; 3],
    pub shore_foam: bool,
    pub detail_normal: DetailNormalJson,
    pub large_normal: LargeNormalJson,
    pub wave_normal: WaveNormalJson,
    pub speed_scale: f32,
}

impl Default for ShadingJson {
    fn default() -> Self {
        ShadingJson {
            absorption_per_m: [1.5, 1.5, 1.36],
            scattering_per_m: [0.09, 0.12, 0.12],
            roughness: 0.02,
            f0: 0.02,
            foam_color: [0.77, 1.0, 1.0],
            shore_foam: false,
            detail_normal: default(),
            large_normal: default(),
            wave_normal: default(),
            speed_scale: 1.0,
        }
    }
}

#[derive(Deserialize, Clone, Debug)]
#[serde(default)]
pub struct DetailNormalJson {
    pub texture: Option<String>,
    pub tile_m: f32,
    pub intensity: f32,
    pub speed: f32,
    pub soften_start_m: f32,
    pub soften_width_m: f32,
    pub flatten_start_m: f32,
    pub flatten_width_m: f32,
    pub flatten_amount: f32,
}

impl Default for DetailNormalJson {
    fn default() -> Self {
        DetailNormalJson {
            texture: None,
            tile_m: 15.0,
            intensity: 0.32,
            speed: 0.12,
            soften_start_m: 80.0,
            soften_width_m: 35.0,
            flatten_start_m: 150.0,
            flatten_width_m: 50.0,
            flatten_amount: 0.6,
        }
    }
}

#[derive(Deserialize, Clone, Debug)]
#[serde(default)]
pub struct LargeNormalJson {
    pub enabled: bool,
    pub tile_m: f32,
    pub intensity: f32,
    pub speed: f32,
}

impl Default for LargeNormalJson {
    fn default() -> Self {
        LargeNormalJson { enabled: true, tile_m: 1500.0, intensity: 0.12, speed: 0.025 }
    }
}

#[derive(Deserialize, Clone, Debug)]
#[serde(default)]
pub struct WaveNormalJson {
    pub strength: f32,
    pub soften_start_m: f32,
    pub soften_width_m: f32,
    pub flatten_start_m: f32,
    pub flatten_width_m: f32,
    pub flatten_amount: f32,
}

impl Default for WaveNormalJson {
    fn default() -> Self {
        WaveNormalJson {
            strength: 1.0,
            soften_start_m: 60.0,
            soften_width_m: 80.0,
            flatten_start_m: 250.0,
            flatten_width_m: 150.0,
            flatten_amount: 0.1,
        }
    }
}

#[derive(Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct WavesJson {
    pub choppiness: Option<f32>,
    pub wave_gravity: Option<f32>,
    pub coast_falloff_m: f32,
    pub gerstner: Vec<WaveJson>,
}

#[derive(Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct WaveJson {
    pub amplitude_m: f32,
    pub wavelength_m: f32,
    pub dir_xz: [f32; 2],
    pub phase: f32,
    pub gravity_multiplier: Option<f32>,
}

#[derive(Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct VolumeJson {
    pub name: String,
    pub kind: String,
    pub center: [f32; 3],
    pub half_extents: [f32; 3],
    pub rotation: [f32; 4],
}

// ---------------------------------------------------------------------------
// Loaded (background task result)
// ---------------------------------------------------------------------------

pub struct LoadedBody {
    pub json: BodyJson,
    /// HL's absorption / scattering (per m) over the water-depth mask, see [`hl_coefficients`].
    pub coefficients: Coefficients,
    pub data: Image,
    /// Key into [`Loaded::normals`] (file name), if the body has a detail normal map.
    pub normal: Option<String>,
    /// Chunk centres (world XZ) that hold water.
    pub chunks: Vec<Vec2>,
}

pub struct Loaded {
    pub json: WaterJson,
    pub bodies: Vec<LoadedBody>,
    pub normals: HashMap<String, Image>,
    pub bytes_read: u64,
    pub ms: f32,
    pub warnings: Vec<String>,
}

/// Reads water.json and everything it references. Normal maps whose file name is
/// in `resident` are not read again.
pub fn load(file: &Path, resident: &[String]) -> anyhow::Result<Loaded> {
    let t0 = Instant::now();
    let dir = file.parent().context("water.json has no parent dir")?;
    let text = std::fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?;
    let json: WaterJson = serde_json::from_str(&text).with_context(|| format!("parsing {}", file.display()))?;
    if json.format != 1 {
        bail!("{}: format {} (expected 1)", file.display(), json.format);
    }
    let tex_dir: PathBuf = dir.join(&json.textures_dir);
    let mut bytes_read = text.len() as u64;
    let mut warnings = vec![];
    let mut normals = HashMap::new();
    let mut bodies = vec![];
    // HL's depth curves (`VFX_CA_water` rows), read from the install once per atlas row.
    let mut curves: HashMap<usize, Option<CurveSamples>> = HashMap::new();
    for b in &json.bodies {
        let ktx = match read_ktx2(&tex_dir.join(&b.data.file)) {
            Ok(k) => k,
            Err(e) => {
                warnings.push(format!("body {}: {e:#}", b.name));
                continue;
            }
        };
        bytes_read += ktx.levels.iter().map(|l| l.len() as u64).sum::<u64>();
        if ktx.vk_format != 37 {
            warnings.push(format!("body {}: data texture vkFormat {} (expected 37, RGBA8)", b.name, ktx.vk_format));
            continue;
        }
        let chunks = water_chunks(b, &ktx);
        let data = image_from_ktx(&ktx, TextureFormat::Rgba8Unorm, ImageAddressMode::ClampToEdge);
        let normal = b.shading.detail_normal.texture.clone();
        if let Some(n) = &normal
            && !normals.contains_key(n)
            && !resident.contains(n)
        {
            match read_ktx2(&tex_dir.join(n)) {
                Ok(k) if k.vk_format == 141 => {
                    bytes_read += k.levels.iter().map(|l| l.len() as u64).sum::<u64>();
                    normals.insert(n.clone(), image_from_ktx(&k, TextureFormat::Bc5RgUnorm, ImageAddressMode::Repeat));
                }
                Ok(k) => warnings.push(format!("normal map {n}: vkFormat {} (expected 141, BC5)", k.vk_format)),
                Err(e) => warnings.push(format!("normal map {n}: {e:#}")),
            }
        }
        let mut curve = |row: usize| -> Option<CurveSamples> {
            *curves.entry(row).or_insert_with(|| match read_atlas_curve(row) {
                Ok(c) => Some(c),
                Err(e) => {
                    warnings.push(format!("water depth curve row {row}: {e:#}"));
                    None
                }
            })
        };
        let coefficients = hl_coefficients(b, &mut curve);
        let mut json_b = b.clone();
        // The deepest sample stands for the body (underwater fog, logs).
        json_b.shading.absorption_per_m = coefficients.absorption[CURVE_SAMPLES - 1];
        json_b.shading.scattering_per_m = coefficients.scattering[CURVE_SAMPLES - 1];
        bodies.push(LoadedBody { json: json_b, coefficients, data, normal, chunks });
    }
    Ok(Loaded { json, bodies, normals, bytes_read, ms: t0.elapsed().as_secs_f32() * 1000.0, warnings })
}

/// Centres of the [`CHUNK_M`] chunks (a grid over the surface rect) that have
/// texels within [`CHUNK_MARGIN_M`] of water.
fn water_chunks(b: &BodyJson, ktx: &Ktx) -> Vec<Vec2> {
    let (w, h) = (ktx.width as usize, ktx.height as usize);
    let px = &ktx.levels[0];
    let d = &b.data;
    // G = 0.5 + signed_coast / (2 * range): keep texels above the margin.
    let range = d.coast_range_m.max(1.0);
    let thresh = ((0.5 - CHUNK_MARGIN_M / (2.0 * range)) * 255.0).floor() as u8;
    let c = Vec2::from(b.center_xz);
    let he = Vec2::from(b.half_extents_xz);
    let lo = c - he;
    let n = ((he * 2.0) / CHUNK_M).ceil().max(Vec2::ONE);
    let mut out = vec![];
    for j in 0..n.y as usize {
        for i in 0..n.x as usize {
            let a = lo + Vec2::new(i as f32, j as f32) * CHUNK_M;
            let bmax = a + Vec2::splat(CHUNK_M);
            // Texel range of the chunk (+1 texel border).
            let to_t = |v: Vec2| ((v - Vec2::from(d.min_xz)) / d.size_m * Vec2::new(w as f32, h as f32)).floor();
            let (t0, t1) = (to_t(a) - 1.0, to_t(bmax) + 1.0);
            let (x0, x1) = (t0.x.max(0.0) as usize, (t1.x.max(0.0) as usize).min(w - 1));
            let (y0, y1) = (t0.y.max(0.0) as usize, (t1.y.max(0.0) as usize).min(h - 1));
            if t1.x < 0.0 || t1.y < 0.0 || x0 > x1 || y0 > y1 {
                continue;
            }
            let wet = (y0..=y1).any(|y| (x0..=x1).any(|x| px[(y * w + x) * 4 + 1] > thresh));
            if wet {
                out.push(a + Vec2::splat(CHUNK_M * 0.5));
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// KTX2 (the subset hlconv writes: one 2D image, N levels, no supercompression)
// ---------------------------------------------------------------------------

struct Ktx {
    vk_format: u32,
    width: u32,
    height: u32,
    levels: Vec<Vec<u8>>,
}

fn read_ktx2(path: &Path) -> anyhow::Result<Ktx> {
    let b = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    const MAGIC: [u8; 12] = [0xAB, 0x4B, 0x54, 0x58, 0x20, 0x32, 0x30, 0xBB, 0x0D, 0x0A, 0x1A, 0x0A];
    if b.len() < 80 || b[..12] != MAGIC {
        bail!("{}: not a KTX2 file", path.display());
    }
    let u32_at = |o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
    let u64_at = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap_or([0; 8]));
    let (vk_format, width, height) = (u32_at(12), u32_at(20), u32_at(24));
    let (layers, faces, count, scheme) = (u32_at(32), u32_at(36), u32_at(40).max(1), u32_at(44));
    if layers > 1 || faces != 1 || scheme != 0 || width == 0 || height == 0 {
        bail!("{}: unsupported KTX2 layout", path.display());
    }
    let mut levels = Vec::with_capacity(count as usize);
    for i in 0..count as usize {
        let o = 80 + 24 * i;
        if o + 16 > b.len() {
            bail!("{}: truncated level index", path.display());
        }
        let (off, len) = (u64_at(o) as usize, u64_at(o + 8) as usize);
        if off + len > b.len() {
            bail!("{}: level {i} out of range", path.display());
        }
        levels.push(b[off..off + len].to_vec());
    }
    Ok(Ktx { vk_format, width, height, levels })
}

fn image_from_ktx(k: &Ktx, format: TextureFormat, address: ImageAddressMode) -> Image {
    let mut img = Image::new_uninit(
        Extent3d { width: k.width, height: k.height, depth_or_array_layers: 1 },
        TextureDimension::D2,
        format,
        RenderAssetUsages::RENDER_WORLD,
    );
    img.texture_descriptor.mip_level_count = k.levels.len() as u32;
    img.data = Some(k.levels.concat());
    img.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        address_mode_u: address,
        address_mode_v: address,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        mipmap_filter: ImageFilterMode::Linear,
        anisotropy_clamp: 8,
        ..default()
    });
    img
}

// ---------------------------------------------------------------------------
// HL's absorption / scattering (docs/design/water.md "Colour and absorption")
// ---------------------------------------------------------------------------

/// Samples of a coefficient over HL's water-depth mask (the data texture's R), 0..1.
pub const CURVE_SAMPLES: usize = 8;
/// Per sample: rgb (and a, for raw curves).
pub type CurveSamples = [[f32; 4]; CURVE_SAMPLES];

/// Absorption / scattering per metre at [`CURVE_SAMPLES`] points of the depth mask.
#[derive(Clone, Debug)]
pub struct Coefficients {
    pub absorption: [[f32; 3]; CURVE_SAMPLES],
    pub scattering: [[f32; 3]; CURVE_SAMPLES],
    /// How they were derived (logs).
    pub source: String,
}

/// HL's lake coefficients the way `MM_DefaultWaterBody` computes them (Creator Kit:
/// `MF_LakeAbsorptionData` / `MF_LakeScatteringData`; UE Single Layer Water coefficients are
/// per centimetre):
/// - absorption `1 / rgb / a` per cm from the `Absorption` vector, or — `Absorption depth
///   variation - curve mapped` — from the `VFX_CA_water` atlas row `Absorption depth curve`
///   over the depth mask, or a `simple colour blend` from `Absorption shallow` to `Absorption`;
/// - scattering `rgb * a / 1000` per cm from `Scattering`, or (`Scattering depth variation -
///   colour blend` + `curve mapped`) the atlas row `Scattering depth curve`, or the blend from
///   `Scattering Shallow`.
///
/// Wave / macro-mask breakup variations are left out. Without raw parameters (older caches)
/// the exporter's `shading` numbers are kept as they are.
pub fn hl_coefficients(b: &BodyJson, curve: &mut dyn FnMut(usize) -> Option<CurveSamples>) -> Coefficients {
    // `OPENHL_WATER_HL=0`: the exporter's numbers as they are (A/B).
    let raw = b.hl_parameters.as_ref().filter(|_| !std::env::var("OPENHL_WATER_HL").is_ok_and(|v| v == "0"));
    let Some(hp) = raw else {
        return Coefficients {
            absorption: [b.shading.absorption_per_m; CURVE_SAMPLES],
            scattering: [b.shading.scattering_per_m; CURVE_SAMPLES],
            source: "exporter shading (no raw parameters)".into(),
        };
    };
    let sw = |k: &str| hp.static_switches.get(k).copied().unwrap_or(false);
    let vec = |k: &str, d: [f32; 4]| hp.vectors.get(k).copied().unwrap_or(d);
    let abs_of = |c: [f32; 4]| -> [f32; 3] { std::array::from_fn(|i| 100.0 / (c[i].max(1e-3) * c[3].max(1e-3))) };
    let sca_of = |c: [f32; 4]| -> [f32; 3] { std::array::from_fn(|i| c[i] * c[3] * 0.1) };
    let lerp3 = |a: [f32; 3], b: [f32; 3], t: f32| -> [f32; 3] { std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t) };
    let t_at = |i: usize| i as f32 / (CURVE_SAMPLES - 1) as f32;
    let deep_a = vec("Absorption", [40.0, 90.0, 130.0, 3.0]);
    let deep_s = vec("Scattering", [1.0, 1.0, 1.0, 0.3]);
    let mut src = vec![];
    let row = |k: &str, d: f32| hp.scalars.get(k).copied().unwrap_or(d).round().max(0.0) as usize;
    let absorption: [[f32; 3]; CURVE_SAMPLES] = if sw("Absorption depth variation - curve mapped")
        && let Some(c) = curve(row("Absorption depth curve", 2.0))
    {
        src.push("absorption: depth curve");
        std::array::from_fn(|i| abs_of(c[i]))
    } else if sw("Absorption depth variation - simple colour blend") {
        src.push("absorption: shallow→deep blend");
        let s = abs_of(vec("Absorption shallow", deep_a));
        let d = abs_of(deep_a);
        std::array::from_fn(|i| lerp3(s, d, t_at(i)))
    } else {
        src.push("absorption: Absorption");
        [abs_of(deep_a); CURVE_SAMPLES]
    };
    let scattering: [[f32; 3]; CURVE_SAMPLES] = if sw("Scattering depth variation - colour blend") {
        if sw("Scattering depth variation - curve mapped")
            && let Some(c) = curve(row("Scattering depth curve", 1.0))
        {
            src.push("scattering: depth curve");
            std::array::from_fn(|i| sca_of(c[i]))
        } else {
            src.push("scattering: shallow→deep blend");
            let s = sca_of(vec("Scattering Shallow", deep_s));
            let d = sca_of(deep_s);
            std::array::from_fn(|i| lerp3(s, d, t_at(i)))
        }
    } else {
        src.push("scattering: Scattering");
        [sca_of(deep_s); CURVE_SAMPLES]
    };
    Coefficients { absorption, scattering, source: src.join(", ") }
}

/// Row `row` of HL's `VFX_CA_water` curve atlas (a `CurveLinearColor`, linear keys), sampled
/// at [`CURVE_SAMPLES`] points, read from the install.
fn read_atlas_curve(row: usize) -> anyhow::Result<CurveSamples> {
    use hlassets::{props::Value, zen::Object};
    let p = crate::world::direct::shared_provider()?;
    let load = |pkg: &str| -> anyhow::Result<Object> {
        let h = p.header_by_path(pkg).with_context(|| pkg.to_owned())?;
        let leaf = pkg.rsplit('/').next().unwrap_or(pkg);
        let i = (0..h.exports.len()).find(|&i| h.exports[i].name.eq_ignore_ascii_case(leaf)).unwrap_or(0);
        Object::load(&p, h.clone(), i).with_context(|| pkg.to_owned())
    };
    let atlas = load("/Game/VFX/CurveAtlas/VFX_CA_water")?;
    let idx = atlas.props.array("GradientCurves").and_then(|a| a.get(row)).and_then(Value::as_object).context("no such atlas row")?;
    let path = p.obj_package_path(atlas.resolve(&p, idx)).context("unresolvable curve")?;
    let c = load(&path)?;
    let mut out = [[0.0f32; 4]; CURVE_SAMPLES];
    for ch in 0..4 {
        let keys: Vec<(f32, f32)> = c
            .props
            .get_indexed("FloatCurves", ch as i32)
            .and_then(Value::as_struct)
            .and_then(|s| s.array("Keys"))
            .unwrap_or(&[])
            .iter()
            .filter_map(Value::as_struct)
            .map(|k| (k.f32("Time").unwrap_or(0.0), k.f32("Value").unwrap_or(0.0)))
            .collect();
        if keys.is_empty() {
            bail!("{path}: channel {ch} has no keys");
        }
        for (i, o) in out.iter_mut().enumerate() {
            let t = i as f32 / (CURVE_SAMPLES - 1) as f32;
            o[ch] = eval_linear(&keys, t);
        }
    }
    Ok(out)
}

fn eval_linear(keys: &[(f32, f32)], t: f32) -> f32 {
    if t <= keys[0].0 {
        return keys[0].1;
    }
    for w in keys.windows(2) {
        let ((t0, v0), (t1, v1)) = (w[0], w[1]);
        if t <= t1 {
            let f = if t1 > t0 { (t - t0) / (t1 - t0) } else { 1.0 };
            return v0 + (v1 - v0) * f;
        }
    }
    keys[keys.len() - 1].1
}

/// 1×1 flat normal (BC5 needs 4×4 blocks, so RGBA8) for bodies without a normal map.
pub fn flat_normal() -> Image {
    Image::new(
        Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
        TextureDimension::D2,
        vec![128, 128, 255, 255],
        TextureFormat::Rgba8Unorm,
        RenderAssetUsages::RENDER_WORLD,
    )
}
