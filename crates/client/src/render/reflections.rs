//! HL's baked reflection captures as Bevy reflection probes (docs/design/render-fidelity-plan.md
//! §2.1, docs/research/hl-render-pipeline.md §7).
//!
//! HL lights interior specular with UE box/sphere reflection captures, baked into each
//! level's `_BuiltData` registry as BC6H cubemaps (128², 8 mips). Without them every polished
//! floor, metal fitting and wet stone indoors reflected the daylight sky.
//!
//! - **Extraction** (background on the first run like `ppvolumes`, or `openhl assets
//!   reflections`): every level the world index streams is scanned for
//!   `Box/SphereReflectionCaptureComponent`s, placed with the level's streaming transform; the
//!   level's `_BuiltData` gives each capture's mips (matched by `MapBuildDataId`). Written to
//!   `<cache>\<build>\look\reflections.json` + `reflections.bin` (raw BC6H, [`DATA_VERSION`]).
//! - **Runtime**: the captures nearest the camera (influence box within [`NEAR_M`]) are resident,
//!   at most [`MAX_RESIDENT`] (Bevy uses the 8 nearest in view). Each cube is decoded on the IO pool,
//!   re-oriented from UE's world cube to the probe's local frame (UE samples the cube in world
//!   axes, Bevy in probe space, and castle levels are rotated −63°), and its mips are resampled so
//!   Bevy's `perceptual_roughness × (mips − 1)` lookup returns UE's mip for that roughness
//!   (`ComputeReflectionCaptureMipFromRoughness`: `mip = max_mip − 2 + 1.2·log2(roughness)`).
//! - **Brightness** (UE 4.27 `ComputeMixingWeight`, vendored `bevy_pbr` patch): captures are
//!   stored normalised by their `AverageBrightness`; the probe's intensity is negative to mark
//!   it, carrying `avg × EXPOSURE_GAIN`. The shader scales rough reflections to the fragment's
//!   irradiance-volume luminance (our GI) and keeps the raw capture brightness for mirror-like
//!   ones (roughness < 0.1), blending in between — HL's raw bake brightness spans 0.001–575.
//!
//! `OPENHL_REFLECTIONS=0` disables it; `OPENHL_REFLECTIONS_DEBUG=1` puts a mirror sphere at
//! every resident probe (orientation check).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use bevy::{
    asset::RenderAssetUsages,
    light::{EnvironmentMapLight, LightProbe},
    prelude::*,
    render::render_resource::{Extent3d, TextureDataOrder, TextureDimension, TextureFormat, TextureViewDescriptor, TextureViewDimension},
    tasks::{IoTaskPool, Task, block_on, futures_lite::future},
};
use serde::{Deserialize, Serialize};

pub const DATA_VERSION: u32 = 1;
const DATA_FILE: &str = "reflections.json";
const BIN_FILE: &str = "reflections.bin";
/// Captures whose influence box is this close (m) to the camera are made resident.
const NEAR_M: f32 = 30.0;
/// Resident captures at most (Bevy draws the 8 nearest in view).
const MAX_RESIDENT: usize = 12;
/// Resident captures are kept until this far (m), so a doorway doesn't churn them.
const KEEP_M: f32 = 45.0;

/// One capture (UE world space, cm).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Capture {
    pub level: String,
    pub name: String,
    /// `box` or `sphere`.
    pub shape: String,
    pub center: [f64; 3],
    /// UE quaternion (x, y, z, w) of the influence box.
    pub rotation: [f64; 4],
    /// Box half extents (cm, UE local axes); spheres: `[r, r, r]`.
    pub half: [f64; 3],
    /// `BoxTransitionDistance` (cm); spheres: a fifth of the radius.
    pub transition: f32,
    pub brightness: f32,
    pub average_brightness: f32,
    pub size: u32,
    /// Offset of the first mip in [`BIN_FILE`], then each mip's byte length (BC6H, 6 faces each).
    pub offset: u64,
    pub mips: Vec<u32>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ReflData {
    pub version: u32,
    pub build: String,
    pub captures: Vec<Capture>,
    pub notes: Vec<String>,
}

pub fn enabled() -> bool {
    !std::env::var("OPENHL_REFLECTIONS").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off"))
}

fn debug_spheres() -> bool {
    std::env::var("OPENHL_REFLECTIONS_DEBUG").is_ok_and(|v| v == "1")
}

/// `<cache>\<build>\look\reflections.json` of the newest build that has one.
pub fn find_cached() -> Option<PathBuf> {
    let root = crate::world::default_root()?.join("cache");
    std::fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|e| e.path().join("look").join(DATA_FILE))
        .filter_map(|f| Some((f.metadata().ok()?.modified().ok()?, f)))
        .max_by_key(|(t, _)| *t)
        .map(|(_, f)| f)
}

pub fn read_file(f: &std::path::Path) -> anyhow::Result<ReflData> {
    Ok(serde_json::from_slice(&std::fs::read(f)?)?)
}

fn load_cached() -> Option<(ReflData, PathBuf)> {
    let f = find_cached()?;
    let d = read_file(&f).ok()?;
    (d.version == DATA_VERSION).then(|| (d, f.with_file_name(BIN_FILE)))
}

#[cfg(not(target_arch = "wasm32"))]
pub use extract_impl::run;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use extract_impl::parse_registry_end_with;

#[cfg(not(target_arch = "wasm32"))]
mod extract_impl {
    use std::collections::{BTreeMap, BTreeSet, HashMap};
    use std::io::Write;

    use anyhow::{Context, Result, bail};
    use hlassets::{
        decode::{
            level::{Gatherer, Options},
            math::{D3, Xf},
        },
        locate,
        props::Value,
        provider::Provider,
        zen::{ObjRef, Object},
    };

    use super::{BIN_FILE, Capture, DATA_FILE, DATA_VERSION, ReflData};

    const CLASSES: &[&str] = &["BoxReflectionCaptureComponent", "SphereReflectionCaptureComponent"];

    /// One capture's build data: (cube size, average brightness, brightness, BC6H mips).
    pub(crate) type Built = (u32, f32, f32, Vec<Vec<u8>>);

    /// Parses a `MapBuildDataRegistry`'s native data (docs/research/hl-render-pipeline.md §7):
    /// strip flags, four (empty) maps, then the reflection-capture map with HL's BC6H mips.
    pub(crate) fn parse_registry(b: &[u8]) -> Result<HashMap<[u8; 16], Built>> {
        Ok(parse_registry_end(b)?.0)
    }

    /// [`parse_registry`] plus the byte offset just past the reflection-capture map (where HL's
    /// `WLightProbes` build data starts, `render/probes.rs`).
    pub(crate) fn parse_registry_end(b: &[u8]) -> Result<(HashMap<[u8; 16], Built>, usize)> {
        parse_registry_end_with(b, false)
    }

    /// [`parse_registry_end`]; with `skip_lights`, a registry holding light-component build data
    /// (stationary-light shadow depth maps: HL's dungeon `*_Light_BuiltData`, docs/research
    /// azkaban-dark) is read past those entries instead of refused. Each is UE 4.27's
    /// `FLightComponentMapBuildData`: GUID, `i32` shadow-map channel, then `FStaticShadowDepthMapData`
    /// (`FMatrix` WorldToLight, 16 `f32`; `i32` size x, y; `TArray<FFloat16>` depth samples).
    pub(crate) fn parse_registry_end_with(b: &[u8], skip_lights: bool) -> Result<(HashMap<[u8; 16], Built>, usize)> {
        let mut o = 2usize;
        let i32_at = |o: &mut usize| -> Result<i32> {
            let v = b.get(*o..*o + 4).context("truncated")?;
            *o += 4;
            Ok(i32::from_le_bytes(v.try_into().expect("4 bytes")))
        };
        for what in ["mesh", "light volume", "volumetric lightmap", "light"] {
            let n = i32_at(&mut o)?;
            if n != 0 && !(skip_lights && what == "light") {
                bail!("{what} build data present ({n}); layout not supported");
            }
            if what == "light" && n != 0 {
                if !(0..=100_000).contains(&n) {
                    bail!("bad light build data count {n}");
                }
                for k in 0..n {
                    o += 16 + 4 + 64;
                    let (sx, sy, len) = (i32_at(&mut o)?, i32_at(&mut o)?, i32_at(&mut o)?);
                    if !(0..=16384).contains(&sx) || !(0..=16384).contains(&sy) || len < 0 || (len != 0 && len as i64 != sx as i64 * sy as i64) {
                        bail!("light build data entry {k}: bad depth map {sx} x {sy} ({len} samples)");
                    }
                    o += 2 * len as usize;
                    if o > b.len() {
                        bail!("light build data entry {k}: truncated");
                    }
                }
            }
        }
        let n = i32_at(&mut o)?;
        if !(0..=100_000).contains(&n) {
            bail!("bad capture count {n}");
        }
        let mut out = HashMap::new();
        for _ in 0..n {
            let guid: [u8; 16] = b.get(o..o + 16).context("truncated")?.try_into().expect("16 bytes");
            o += 16;
            let size = i32_at(&mut o)?;
            let avg = f32::from_bits(i32_at(&mut o)? as u32);
            let bright = f32::from_bits(i32_at(&mut o)? as u32);
            let full = i32_at(&mut o)?;
            o += full.max(0) as usize;
            let mut arrays: Vec<Vec<Vec<u8>>> = vec![];
            for _ in 0..2 {
                let k = i32_at(&mut o)?;
                if !(0..=16).contains(&k) {
                    bail!("bad mip count {k}");
                }
                let mut mips = vec![];
                for _ in 0..k {
                    let s = i32_at(&mut o)?.max(0) as usize;
                    mips.push(b.get(o..o + s).context("truncated mip")?.to_vec());
                    o += s;
                }
                arrays.push(mips);
            }
            let _ = i32_at(&mut o)?;
            if size > 0 && !arrays[0].is_empty() {
                out.insert(guid, (size as u32, avg, bright, std::mem::take(&mut arrays[0])));
            }
        }
        Ok((out, o))
    }

    /// Reads every capture of the world's levels and writes [`DATA_FILE`] + [`BIN_FILE`] into `dir`.
    pub fn extract(p: &Provider, build_id: &str, dir: &std::path::Path) -> Result<ReflData> {
        let rt = hlassets::export::world::rt_dir(&locate::cache_dir(build_id)?)?;
        let (ix, _) = hlassets::worldindex::load_or_build(p, build_id, &rt.join("index.json"), false)?;
        let mut levels: BTreeSet<String> = BTreeSet::new();
        for r in &ix.regions {
            for l in r.detail.iter().chain(&r.proxy).chain(&r.objects_only).chain(r.seasonal.values().flatten()) {
                levels.insert(l.trim_end_matches(".umap").to_owned());
            }
        }
        let mut g = Gatherer::new(p, Options { world_mode: true, radius_cm: None, origin: D3::new(0.0, 0.0, 0.0), no_placement: false });
        g.streamer_hints = ix.hints().into_iter().map(|(k, v)| (k.to_ascii_lowercase(), v)).collect();
        std::fs::create_dir_all(dir)?;
        // A unique temp name (hlassets::cache::unique_tmp): concurrent extractors no longer clobber
        // one shared `.tmp`; it's removed again if the extraction fails (`TmpGuard`).
        let tmp = hlassets::cache::unique_tmp(&dir.join(BIN_FILE));
        struct TmpGuard(Option<std::path::PathBuf>);
        impl Drop for TmpGuard {
            fn drop(&mut self) {
                if let Some(p) = self.0.take() {
                    let _ = std::fs::remove_file(p);
                }
            }
        }
        let mut guard = TmpGuard(Some(tmp.clone()));
        let mut bin = std::io::BufWriter::new(std::fs::File::create(&tmp)?);
        let mut offset = 0u64;
        let mut data = ReflData { version: DATA_VERSION, build: build_id.to_owned(), ..Default::default() };
        let mut seen = BTreeSet::new();
        let mut placed: BTreeMap<String, usize> = BTreeMap::new();
        for level in &levels {
            if !seen.insert(level.to_ascii_lowercase()) {
                continue;
            }
            let Ok(h) = p.header_by_path(level) else { continue };
            let hits: Vec<(usize, String)> = (0..h.exports.len())
                .filter(|&i| !h.exports[i].is_template() && h.exports[i].data_offset != u64::MAX)
                .map(|i| (i, p.class_name(&h, i)))
                .filter(|(_, c)| CLASSES.contains(&c.as_str()))
                .collect();
            if hits.is_empty() {
                continue;
            }
            let built = match p.header_by_path(&format!("{}_BuiltData", h.path)) {
                Ok(bh) => match bh.main_export().map(|i| Object::load(p, bh.clone(), i)) {
                    Some(Ok(o)) => parse_registry(&o.bytes[o.native_pos..]).unwrap_or_else(|e| {
                        data.notes.push(format!("{}: build data: {e:#}", h.path));
                        HashMap::new()
                    }),
                    _ => HashMap::new(),
                },
                Err(_) => {
                    data.notes.push(format!("{}: {} captures, no _BuiltData", h.path, hits.len()));
                    continue;
                }
            };
            let placement = g.resolve_placement(&h.path, 0);
            for (i, class) in hits {
                let r = ObjRef::Export { pkg: h.id, index: i as u32 };
                let guid = g.prop(r, "MapBuildDataId", |_, v| if let Value::Guid(x) = v { Some(*x) } else { None });
                let Some((size, avg, bright, mips)) = guid.and_then(|k| built.get(&k)) else {
                    data.notes.push(format!("{}: {}: no build data", h.path, h.exports[i].name));
                    continue;
                };
                let w = Xf::compose(g.component_level_xf(r, 0), placement);
                let sphere = class.starts_with("Sphere");
                let (half, transition) = if sphere {
                    let rad = g.prop_f32(r, "InfluenceRadius").unwrap_or(3000.0) as f64 * w.s.x.abs().max(w.s.y.abs()).max(w.s.z.abs());
                    ([rad; 3], (rad * 0.2) as f32)
                } else {
                    // UE box captures: a unit box (±1) scaled by the component.
                    ([w.s.x.abs(), w.s.y.abs(), w.s.z.abs()], g.prop_f32(r, "BoxTransitionDistance").unwrap_or(8.0))
                };
                let brightness = g.prop_f32(r, "Brightness").unwrap_or(1.0) * *bright;
                for m in mips {
                    bin.write_all(m)?;
                }
                data.captures.push(Capture {
                    level: h.path.clone(),
                    name: h.exports[i].name.clone(),
                    shape: if sphere { "sphere" } else { "box" }.into(),
                    center: w.t.arr(),
                    rotation: [w.r.x, w.r.y, w.r.z, w.r.w],
                    half,
                    transition,
                    brightness,
                    average_brightness: *avg,
                    size: *size,
                    offset,
                    mips: mips.iter().map(|m| m.len() as u32).collect(),
                });
                offset += mips.iter().map(|m| m.len() as u64).sum::<u64>();
                *placed.entry(h.path.clone()).or_default() += 1;
            }
        }
        bin.flush()?;
        drop(bin);
        std::fs::rename(&tmp, dir.join(BIN_FILE))?;
        guard.0 = None;
        data.notes.push(format!("{} captures from {} levels, {:.1} MiB of BC6H", data.captures.len(), placed.len(), offset as f64 / 1048576.0));
        Ok(data)
    }

    /// Opens the install, extracts and writes [`DATA_FILE`]; returns its path.
    pub fn run() -> Result<std::path::PathBuf> {
        let install = locate::find_install()?;
        let p = crate::world::direct::shared_provider()?; // one provider for every first-run extractor (one install index, one bounded header cache)
        let dir = locate::cache_dir(&install.build_id)?.join("look");
        let data = extract(&p, &install.build_id, &dir)?;
        let f = dir.join(DATA_FILE);
        std::fs::write(&f, serde_json::to_vec_pretty(&data)?)?;
        Ok(f)
    }
}

// ---------------------------------------------------------------------------
// Cube building
// ---------------------------------------------------------------------------

/// UE/D3D cube convention: direction → (face, s, t) with s, t in [0, 1].
fn dir_to_face(d: Vec3) -> (usize, f32, f32) {
    let a = d.abs();
    let (face, sc, tc, ma) = if a.x >= a.y && a.x >= a.z {
        if d.x > 0.0 { (0, -d.z, -d.y, a.x) } else { (1, d.z, -d.y, a.x) }
    } else if a.y >= a.z {
        if d.y > 0.0 { (2, d.x, d.z, a.y) } else { (3, d.x, -d.z, a.y) }
    } else if d.z > 0.0 {
        (4, d.x, -d.y, a.z)
    } else {
        (5, -d.x, -d.y, a.z)
    };
    (face, (sc / ma + 1.0) * 0.5, (tc / ma + 1.0) * 0.5)
}

/// Inverse of [`dir_to_face`]: (face, s, t) → direction (unnormalised).
fn face_to_dir(face: usize, s: f32, t: f32) -> Vec3 {
    let (u, v) = (2.0 * s - 1.0, 2.0 * t - 1.0);
    match face {
        0 => Vec3::new(1.0, -v, -u),
        1 => Vec3::new(-1.0, -v, u),
        2 => Vec3::new(u, 1.0, v),
        3 => Vec3::new(u, -1.0, -v),
        4 => Vec3::new(u, -v, 1.0),
        _ => Vec3::new(-u, -v, -1.0),
    }
}

/// A decoded cube mip: 6 faces of `n × n` linear RGB.
struct Mip {
    n: usize,
    faces: Vec<Vec<[f32; 3]>>,
}

impl Mip {
    fn decode(bc6h: &[u8], n: usize) -> Mip {
        let face_bytes = bc6h.len() / 6;
        let faces = (0..6).map(|f| hlassets::decode::bc6h::decode_image(&bc6h[f * face_bytes..(f + 1) * face_bytes], n, n)).collect();
        Mip { n, faces }
    }
    /// Bilinear sample inside the face the direction hits (edges clamp).
    fn sample(&self, d: Vec3) -> Vec3 {
        let (f, s, t) = dir_to_face(d);
        let n = self.n as f32;
        let (x, y) = ((s * n - 0.5).clamp(0.0, n - 1.0), (t * n - 0.5).clamp(0.0, n - 1.0));
        let (x0, y0) = (x.floor() as usize, y.floor() as usize);
        let (x1, y1) = ((x0 + 1).min(self.n - 1), (y0 + 1).min(self.n - 1));
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let px = |x: usize, y: usize| Vec3::from(self.faces[f][y * self.n + x]);
        px(x0, y0).lerp(px(x1, y0), fx).lerp(px(x0, y1).lerp(px(x1, y1), fx), fy)
    }
}

/// UE's capture mip for a Bevy mip level (`level = perceptual_roughness × (levels − 1)` in Bevy;
/// `mip = levels − 3 + 1.2·log2(roughness)` in UE 4.27 for a full chain).
pub fn ue_mip_for_level(level: usize, levels: usize) -> f32 {
    if level == 0 {
        return 0.0;
    }
    let max = (levels - 1) as f32;
    let roughness = level as f32 / max;
    (max - 2.0 + 1.2 * roughness.log2()).clamp(0.0, max)
}

/// The probe's cubes: specular (Rgba16Float, layer-major mips) and a 4×4 diffuse stand-in from
/// UE's roughest mip. `to_world` / `local_scale` are the probe's rotation and box size: Bevy
/// samples a probe's cube with points of its *unit* box (parallax-corrected or not), so a texel's
/// real direction is that point scaled back to the box. `scale` multiplies every texel
/// (Brightness / AverageBrightness).
pub fn build_cubes(mips_bc6h: &[Vec<u8>], size: u32, to_world: Quat, local_scale: Vec3, scale: f32) -> (Image, Image) {
    let n0 = size as usize;
    let levels = mips_bc6h.len().min((n0.max(1).ilog2() + 1) as usize);
    let src: Vec<Mip> = (0..levels).map(|m| Mip::decode(&mips_bc6h[m], (n0 >> m).max(1))).collect();
    // Bevy's cube lookup of probe-local direction p is (p.x, p.y, -p.z) (left-handed cubes);
    // UE's capture is sampled with the UE world direction (Bevy world (x, y, z) = UE (x, z, y)).
    let ue_dir = |face: usize, s: f32, t: f32| {
        let l = face_to_dir(face, s, t);
        let w = to_world * (Vec3::new(l.x, l.y, -l.z) * local_scale);
        Vec3::new(w.x, w.z, w.y)
    };
    let sample_ue = |m: f32, d: Vec3| {
        let (a, b) = (m.floor() as usize, (m.ceil() as usize).min(levels - 1));
        let f = m - a as f32;
        let va = src[a.min(levels - 1)].sample(d);
        if f > 1e-3 && b != a { va.lerp(src[b].sample(d), f) } else { va }
    };
    let h = |v: f32| crate::render::tonemap::f16_bits((v * scale).clamp(0.0, 60000.0)).to_le_bytes();
    let one = crate::render::tonemap::f16_bits(1.0).to_le_bytes();
    let mut spec = Vec::new();
    for face in 0..6 {
        for level in 0..levels {
            let n = (n0 >> level).max(1);
            let m = ue_mip_for_level(level, levels);
            // Supersample when the source mip is finer than the target.
            let src_n = (n0 >> (m.floor() as usize)).max(1);
            let ss = (src_n / n).clamp(1, 4);
            for y in 0..n {
                for x in 0..n {
                    let mut c = Vec3::ZERO;
                    for sy in 0..ss {
                        for sx in 0..ss {
                            let s = (x as f32 + (sx as f32 + 0.5) / ss as f32) / n as f32;
                            let t = (y as f32 + (sy as f32 + 0.5) / ss as f32) / n as f32;
                            c += sample_ue(m, ue_dir(face, s, t));
                        }
                    }
                    c /= (ss * ss) as f32;
                    for v in [c.x, c.y, c.z] {
                        spec.extend_from_slice(&h(v));
                    }
                    spec.extend_from_slice(&one);
                }
            }
        }
    }
    let mut specular = Image::new_uninit(
        Extent3d { width: n0 as u32, height: n0 as u32, depth_or_array_layers: 6 },
        TextureDimension::D2,
        TextureFormat::Rgba16Float,
        RenderAssetUsages::RENDER_WORLD,
    );
    specular.texture_descriptor.mip_level_count = levels as u32;
    specular.data = Some(spec);
    specular.data_order = TextureDataOrder::LayerMajor;
    specular.texture_view_descriptor = Some(TextureViewDescriptor { dimension: Some(TextureViewDimension::Cube), ..default() });
    // Diffuse: UE's roughest used mip (roughness 1) at 4×4 per face.
    let rough = ue_mip_for_level(levels - 1, levels);
    let mut dif = Vec::new();
    for face in 0..6 {
        for y in 0..4 {
            for x in 0..4 {
                let c = sample_ue(rough, ue_dir(face, (x as f32 + 0.5) / 4.0, (y as f32 + 0.5) / 4.0));
                for v in [c.x, c.y, c.z] {
                    dif.extend_from_slice(&h(v));
                }
                dif.extend_from_slice(&one);
            }
        }
    }
    let mut diffuse = Image::new_uninit(Extent3d { width: 4, height: 4, depth_or_array_layers: 6 }, TextureDimension::D2, TextureFormat::Rgba16Float, RenderAssetUsages::RENDER_WORLD);
    diffuse.data = Some(dif);
    diffuse.texture_view_descriptor = Some(TextureViewDescriptor { dimension: Some(TextureViewDimension::Cube), ..default() });
    (specular, diffuse)
}

// ---------------------------------------------------------------------------
// Runtime
// ---------------------------------------------------------------------------

pub struct ReflectionPlugin;

impl Plugin for ReflectionPlugin {
    fn build(&self, app: &mut App) {
        if !enabled() {
            info!("render: OPENHL_REFLECTIONS=0, HL's reflection captures off");
            return;
        }
        let data = load_or_spawn_extract();
        if let Some((d, _)) = &data {
            info!("render: {} HL reflection captures", d.captures.len());
        }
        app.insert_resource(Reflections { data: data.map(|(d, b)| (Arc::new(d), b)), ..default() })
            .add_systems(Update, (swap_in_extracted, drop_outside_overland, update_probes, finish_loads, probe_intensity, log_camera_stack).chain().run_if(resource_exists::<crate::world::stream::WorldStream>))
            .add_systems(PostUpdate, budget_reflections.before(bevy::camera::visibility::VisibilitySystems::VisibilityPropagate));
    }
}

/// rc87 (owner: "the lighting changes several times based on my position ... appears to be
/// materials based"): up to [`MAX_RESIDENT`] + 4 captures are resident, and Bevy draws the 8 whose
/// *centres* are nearest the camera. Captures next to each other swapped in and out of those 8 as
/// the camera moved a few metres, and every polished surface in a dropped capture's box switched
/// to another capture (or the sky) in a frame. As the irradiance volumes already do
/// (`probes::budget_irradiance_volumes`), the captures drawn are the 8 nearest *boxes* with
/// [`probes::BUDGET_HYSTERESIS_M`] of hysteresis, so the set only changes when a box is clearly
/// nearer. `OPENHL_REFLECTION_BUDGET=0` = Bevy's centre pick, as before.
fn reflection_budget_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_REFLECTION_BUDGET").is_ok_and(|v| v.trim() == "0" || v.eq_ignore_ascii_case("off")))
}

fn budget_reflections(cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>, mut probes: Query<(&GlobalTransform, &mut Visibility), With<HlProbe>>, mut scratch: Local<Vec<(f32, u8, bool)>>) {
    if !reflection_budget_enabled() {
        return;
    }
    let Some(cam) = cams.iter().find(|(_, c)| c.is_active).map(|(g, _)| g.translation()) else { return };
    scratch.clear();
    let mut boxes: Vec<(f32, Vec3)> = Vec::new();
    for (gt, vis) in &probes {
        let (scale, rot, t) = gt.to_scale_rotation_translation();
        let d = ((rot.inverse() * (cam - t)).abs() - scale.abs() * 0.5).max(Vec3::ZERO).length();
        scratch.push((d, 0, *vis != Visibility::Hidden));
        boxes.push((d, scale.abs() * 0.5));
    }
    if !bevy::pbr::openhl_capture_stock_blend() {
        for (i, d) in filler_penalties(&boxes).into_iter().enumerate() {
            scratch[i].0 += d;
        }
    }
    let keep = super::probes::budget_pick(&scratch);
    for (i, (_, mut vis)) in probes.iter_mut().enumerate() {
        let want = if keep.contains(&i) { Visibility::Inherited } else { Visibility::Hidden };
        if *vis != want {
            *vis = want;
        }
    }
}

/// rc94: a capture whose box is at least this big on every axis (half extent, m) is an Overland
/// region / tile capture (116 of HL's 1656: `CO_Regional_Lighting`, `HN_BB_Lighting`, the 15 km
/// `SUB_HM_RiversEdge_Lighting` sphere). Under UE's smallest-first stack it only fills what the
/// room captures leave.
const FILLER_MIN_HALF_M: f32 = 75.0;
/// Fillers kept among the drawn / resident captures while enough room captures are near.
const MAX_FILLERS: usize = 2;
/// Room captures within [`NEAR_M`] from which the filler cap applies.
const FILLER_CAP_FROM_ROOMS: usize = 4;
/// Distance (m) added to a filler past [`MAX_FILLERS`]: ranks it after every room capture.
const FILLER_PENALTY_M: f32 = 1000.0;

/// rc94 corridor: extra rank distance per capture `(box distance m, half extents m)`. Every filler
/// contains the camera (distance 0), so with Bevy's 8 slots ranked by box distance (rc87) the
/// Slytherin corridor drew 4-5 outdoor captures and dropped its own rooms' (`SUB_SlytherinDungeon`
/// #590, `SUB_GrandStaircase` #289 at 2.6-4.2 m): there the stack fell through to the sunlit tile
/// capture. With at least [`FILLER_CAP_FROM_ROOMS`] room captures within [`NEAR_M`], only the
/// [`MAX_FILLERS`] nearest / smallest fillers keep their rank; outdoors (fewer rooms) nothing changes.
pub fn filler_penalties(boxes: &[(f32, Vec3)]) -> Vec<f32> {
    let filler = |h: Vec3| h.min_element() >= FILLER_MIN_HALF_M;
    let rooms = boxes.iter().filter(|(d, h)| !filler(*h) && *d <= NEAR_M).count();
    let mut out = vec![0.0; boxes.len()];
    if rooms < FILLER_CAP_FROM_ROOMS {
        return out;
    }
    let mut fill: Vec<usize> = (0..boxes.len()).filter(|&i| filler(boxes[i].1)).collect();
    fill.sort_by(|&a, &b| boxes[a].0.total_cmp(&boxes[b].0).then(boxes[a].1.element_product().total_cmp(&boxes[b].1.element_product())).then(a.cmp(&b)));
    for &i in fill.iter().skip(MAX_FILLERS) {
        out[i] = FILLER_PENALTY_M;
    }
    out
}

/// rc94 corridor (owner: a Slytherin dungeon corridor almost black with a ring of white sparkles on
/// the floor): each capture's share of a fragment under UE's smallest-first compositing, as the
/// vendored environment_map.wgsl `openhl_capture_stack` draws it (`OPENHL_CAPTURE_STACK`, on).
/// In: `(falloff weight, box volume)` per capture containing the point; out: the weight times
/// `1 - weight` of every smaller capture (equal sizes: the earlier one in front).
pub fn stack_weights(caps: &[(f32, f32)]) -> Vec<f32> {
    caps.iter()
        .enumerate()
        .map(|(i, &(w, v))| caps.iter().enumerate().filter(|&(j, &(_, vj))| j != i && (vj < v || (vj == v && j < i))).fold(w, |c, (_, &(wj, _))| c * (1.0 - wj)))
        .collect()
}

/// Bevy's light-probe falloff weight (light_probe.wgsl) of `p` in a probe box.
fn probe_weight(t: &GlobalTransform, falloff: Vec3, p: Vec3) -> f32 {
    let l = t.affine().inverse().transform_point3(p);
    ((Vec3::ONE - 2.0 * l.abs()) / (2.0 * falloff.max(Vec3::splat(1e-4)))).clamp(Vec3::ZERO, Vec3::ONE).min_element()
}

/// rc94: which captures light polished surfaces at the camera, and their shares (stacked as drawn, and
/// Bevy's average for comparison), logged when the leading set changes.
fn log_camera_stack(
    time: Res<Time<Real>>,
    st: Res<Reflections>,
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
    probes: Query<(&HlProbe, &GlobalTransform, &LightProbe, &Visibility)>,
    mut last: Local<(f32, String)>,
) {
    let now = time.elapsed_secs();
    if now - last.0 < 2.0 {
        return;
    }
    last.0 = now;
    let (Some((data, _)), Some(cam)) = (st.data.as_ref(), cams.iter().find(|(_, c)| c.is_active).map(|(g, _)| g.translation())) else { return };
    let mut caps: Vec<(usize, f32, f32)> = probes
        .iter()
        .filter(|(_, _, _, v)| **v != Visibility::Hidden)
        .filter_map(|(p, g, lp, _)| {
            let w = probe_weight(g, lp.falloff, cam);
            (w > 0.0).then(|| (p.idx, w, g.scale().abs().element_product()))
        })
        .collect();
    caps.sort_by_key(|c| c.0);
    let stacked = stack_weights(&caps.iter().map(|c| (c.1, c.2)).collect::<Vec<_>>());
    let total: f32 = caps.iter().map(|c| c.1).sum();
    let mut parts: Vec<(f32, String)> = caps
        .iter()
        .zip(&stacked)
        .filter_map(|(c, s)| {
            let cap = data.captures.get(c.0)?;
            Some((*s, format!("{}/{} avg {:.3} {:.2} (averaged {:.2})", level_leaf(&cap.level), c.0, cap.average_brightness, s, c.1 / total.max(1.0))))
        })
        .collect();
    parts.sort_by(|a, b| b.0.total_cmp(&a.0));
    let key = parts.iter().filter(|p| p.0 >= 0.05).map(|p| p.1.split(' ').next().unwrap_or_default()).collect::<Vec<_>>().join(",");
    if key == last.1 {
        return;
    }
    last.1 = key;
    let mode = if bevy::pbr::openhl_capture_stock_blend() { "averaged (OPENHL_CAPTURE_STACK=0)" } else { "stacked smallest first" };
    info!("reflections at the camera ({mode}): {}", parts.iter().map(|p| p.1.as_str()).collect::<Vec<_>>().join("; "));
}

fn level_leaf(l: &str) -> &str {
    l.rsplit('/').next().unwrap_or(l)
}

fn load_or_spawn_extract() -> Option<(ReflData, PathBuf)> {
    if let Some(d) = load_cached() {
        return Some(d);
    }
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::Builder::new()
        .name("reflections-extract".into())
        .spawn(|| match run() {
            // rc165: a fresh home's first session used to run without captures (every surface
            // reflected the daylight sky) and every later session with them, so the first session
            // never looked like the rest. They are swapped in as soon as they are written.
            Ok(f) => match hotswap_enabled().then(|| read_file(&f).ok()).flatten().filter(|d| d.version == DATA_VERSION) {
                Some(d) => {
                    info!("render: extracted HL's reflection captures to {} (swapping them in now)", f.display());
                    if let Ok(mut s) = EXTRACTED.get_or_init(Default::default).lock() {
                        *s = Some((d, f.with_file_name(BIN_FILE)));
                    }
                }
                None => info!("render: extracted HL's reflection captures to {} (used from the next launch)", f.display()),
            },
            Err(e) => info!("render: no reflection captures ({e:#})"),
        })
        .ok();
    None
}

/// `OPENHL_REFLECTIONS_HOTSWAP=0`: captures extracted during a fresh home's first session are used
/// from the next launch only (pre-rc165).
fn hotswap_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_REFLECTIONS_HOTSWAP").is_ok_and(|v| v.trim() == "0" || v.trim().eq_ignore_ascii_case("off")))
}

/// Captures extracted during this run, waiting for [`swap_in_extracted`].
static EXTRACTED: std::sync::OnceLock<std::sync::Mutex<Option<(ReflData, PathBuf)>>> = std::sync::OnceLock::new();

fn swap_in_extracted(mut commands: Commands, mut st: ResMut<Reflections>) {
    let Some(slot) = EXTRACTED.get() else { return };
    let Some((d, bin)) = slot.try_lock().ok().and_then(|mut s| s.take()) else { return };
    info!("render: swapped in {} HL reflection captures", d.captures.len());
    for (_, e) in st.resident.drain() {
        commands.entity(e).try_despawn();
    }
    st.loading.clear();
    st.data = Some((Arc::new(d), bin));
    st.last = f32::NEG_INFINITY;
}

/// `OPENHL_REFLECTIONS_IN_DUNGEONS=1`: Overland captures stay in use inside dungeon worlds (pre-rc165).
fn captures_in_dungeons() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_REFLECTIONS_IN_DUNGEONS").is_ok_and(|v| v.trim() == "1"))
}

/// rc165: the extracted captures are the Overland's (every level of its world index). A dungeon is
/// a separate world drawn in the same coordinate frame (probes.rs drops the Overland's volumes on a
/// world swap for the same reason), so the Overland's captures must not light it: in
/// Castle_Dungeon_1 the camera sat inside a sunlit Hogsmeade capture (avg 2248) and every glossy
/// texel (wet rock, eyes) reflected daylight under the dungeon's +10-stop exposure (white speckles,
/// white eyes). Inside a dungeon the view's own environment map is used, as with captures off.
pub fn captures_apply(world: Option<&crate::dungeons::travel::CurrentWorld>, in_dungeons: bool) -> bool {
    in_dungeons || !matches!(world, Some(crate::dungeons::travel::CurrentWorld::Dungeon(_)))
}

/// Drops every resident capture and pending load while the current world is not the Overland
/// (runs every frame, so none lingers into the first frame of the dungeon).
fn drop_outside_overland(mut commands: Commands, mut st: ResMut<Reflections>, world: Option<Res<crate::dungeons::travel::CurrentWorld>>) {
    if captures_apply(world.as_deref(), captures_in_dungeons()) || (st.resident.is_empty() && st.loading.is_empty()) {
        return;
    }
    info!("render: {} HL reflection captures dropped (not the Overland)", st.resident.len());
    for (_, e) in st.resident.drain() {
        commands.entity(e).try_despawn();
    }
    st.loading.clear();
}

#[derive(Resource, Default)]
struct Reflections {
    data: Option<(Arc<ReflData>, PathBuf)>,
    /// Capture index → probe entity.
    resident: HashMap<usize, Entity>,
    loading: HashMap<usize, Task<Option<(Image, Image)>>>,
    last: f32,
}

/// A spawned probe: the capture's `avg × EXPOSURE_GAIN` (the shader's raw-capture scale) and its
/// index in [`ReflData::captures`].
#[derive(Component)]
struct HlProbe {
    k: f32,
    idx: usize,
}

/// Bevy world transform of a capture's influence box (probe space = the box's local frame,
/// unit cube) and the box's half extents in metres.
fn probe_transform(c: &Capture, origin: [f32; 3]) -> (Transform, Vec3) {
    use hlassets::decode::math::{D3, DQ, gl};
    let p = gl::pos(D3::new(c.center[0] - origin[0] as f64, c.center[1] - origin[1] as f64, c.center[2] - origin[2] as f64));
    let q = gl::rot(DQ::new(c.rotation[0], c.rotation[1], c.rotation[2], c.rotation[3]));
    // UE local (x, y, z) → Bevy local (x, z, y).
    let half = Vec3::new(c.half[0] as f32, c.half[2] as f32, c.half[1] as f32) * 0.01;
    let t = Transform { translation: Vec3::new(p.x as f32, p.y as f32, p.z as f32), rotation: Quat::from_xyzw(q.x as f32, q.y as f32, q.z as f32, q.w as f32), scale: half * 2.0 };
    (t, half)
}

/// Distance (m) from `p` to a box (0 inside).
fn box_distance(t: &Transform, half: Vec3, p: Vec3) -> f32 {
    let l = t.rotation.inverse() * (p - t.translation);
    (l.abs() - half).max(Vec3::ZERO).length()
}

fn origin(ws: &crate::world::stream::WorldStream) -> [f32; 3] {
    ws.world.origin_ue_cm.as_deref().and_then(|o| <[f32; 3]>::try_from(o).ok()).unwrap_or([354430.0, -443246.0, -83000.0])
}

fn update_probes(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut st: ResMut<Reflections>,
    ws: Res<crate::world::stream::WorldStream>,
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
    world: Option<Res<crate::dungeons::travel::CurrentWorld>>,
) {
    if !captures_apply(world.as_deref(), captures_in_dungeons()) {
        return;
    }
    let now = time.elapsed_secs();
    if now - st.last < 0.25 {
        return;
    }
    st.last = now;
    let Some((data, bin)) = st.data.clone() else { return };
    let Some(cam) = cams.iter().find(|(_, c)| c.is_active).map(|(g, _)| g.translation()) else { return };
    let o = origin(&ws);
    let mut near: Vec<(f32, usize)> = data
        .captures
        .iter()
        .enumerate()
        .filter_map(|(i, c)| {
            // Cheap reject on the centre before the box test.
            let (t, half) = probe_transform(c, o);
            if t.translation.distance(cam) > half.length() + KEEP_M {
                return None;
            }
            Some((box_distance(&t, half, cam), i))
        })
        .collect();
    // rc94: fillers past the first two rank after the room captures here too (`filler_penalties`),
    // so they don't take the room captures' resident slots.
    if !bevy::pbr::openhl_capture_stock_blend() {
        let boxes: Vec<(f32, Vec3)> = near.iter().map(|&(d, i)| (d, probe_transform(&data.captures[i], o).1)).collect();
        for (n, p) in near.iter_mut().zip(filler_penalties(&boxes)) {
            n.0 += p;
        }
    }
    near.sort_by(|a, b| a.0.total_cmp(&b.0));
    let want: HashSet<usize> = near.iter().filter(|(d, _)| *d <= NEAR_M).take(MAX_RESIDENT).map(|(_, i)| *i).collect();
    let keep: HashSet<usize> = near.iter().filter(|(d, _)| *d <= KEEP_M).take(MAX_RESIDENT + 4).map(|(_, i)| *i).collect();
    let drop: Vec<usize> = st.resident.keys().copied().filter(|i| !keep.contains(i)).collect();
    for i in drop {
        if let Some(e) = st.resident.remove(&i) {
            commands.entity(e).try_despawn();
        }
    }
    st.loading.retain(|i, _| keep.contains(i));
    for i in want {
        if st.resident.contains_key(&i) || st.loading.contains_key(&i) {
            continue;
        }
        let c = data.captures[i].clone();
        let (t, _) = probe_transform(&c, o);
        let bin = bin.clone();
        let task = IoTaskPool::get().spawn(async move {
            use std::io::{Read, Seek, SeekFrom};
            let total: u64 = c.mips.iter().map(|m| *m as u64).sum();
            let mut f = std::fs::File::open(&bin).ok()?;
            f.seek(SeekFrom::Start(c.offset)).ok()?;
            let mut buf = vec![0u8; total as usize];
            f.read_exact(&mut buf).ok()?;
            let mut mips = vec![];
            let mut at = 0usize;
            for m in &c.mips {
                mips.push(buf[at..at + *m as usize].to_vec());
                at += *m as usize;
            }
            let scale = c.brightness / c.average_brightness.max(1e-4);
            Some(build_cubes(&mips, c.size, t.rotation, t.scale, scale))
        });
        st.loading.insert(i, task);
    }
}

fn finish_loads(
    mut commands: Commands,
    mut st: ResMut<Reflections>,
    ws: Res<crate::world::stream::WorldStream>,
    mut images: ResMut<Assets<Image>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut mats: ResMut<Assets<StandardMaterial>>,
) {
    let Some((data, _)) = st.data.clone() else { return };
    let o = origin(&ws);
    let finished: Vec<(usize, Option<(Image, Image)>)> = st.loading.iter_mut().filter_map(|(i, t)| block_on(future::poll_once(t)).map(|r| (*i, r))).collect();
    for (i, r) in finished {
        st.loading.remove(&i);
        if let Some((spec, dif)) = r {
            let c = &data.captures[i];
            let (t, half) = probe_transform(c, o);
            let falloff = (Vec3::splat(c.transition * 0.01) / half.max(Vec3::splat(0.01))).clamp(Vec3::ZERO, Vec3::ONE);
            let k = c.average_brightness * crate::world::light_units::EXPOSURE_GAIN;
            let mut e = commands.spawn((
                Name::new(format!("hl reflection {}", c.name)),
                LightProbe { falloff },
                EnvironmentMapLight { diffuse_map: images.add(dif), specular_map: images.add(spec), intensity: -k, ..default() },
                t,
                HlProbe { k, idx: i },
            ));
            if debug_spheres() {
                let s = meshes.add(Sphere::new(0.4));
                let m = mats.add(StandardMaterial { base_color: Color::WHITE, metallic: 1.0, perceptual_roughness: 0.05, ..default() });
                let inv = Vec3::ONE / t.scale.max(Vec3::splat(1e-3));
                e.with_children(|p| {
                    p.spawn((Mesh3d(s), MeshMaterial3d(m), Transform::from_scale(inv)));
                });
            }
            let id = e.id();
            st.resident.insert(i, id);
        }
    }
}

/// Day/night: the raw-capture part follows the GI's scaling (`SkyState.ambient`), as the
/// relit part does through the irradiance volumes.
fn probe_intensity(sky: Option<Res<crate::render::SkyState>>, mut probes: Query<(&HlProbe, &mut EnvironmentMapLight)>) {
    let a = sky.map_or(1.0, |s| s.ambient);
    for (p, mut env) in &mut probes {
        let want = -p.k * a;
        if needs_update(env.intensity, want) {
            env.intensity = want;
        }
    }
}

/// A relative threshold: `ambient` spans ~1 (day) to ~2e-5 (night). The old absolute one (k × 1e-3)
/// stopped following a gradual dusk below ambient 1e-3, so in a natural progression the captures
/// froze up to ~50× too bright (render-117/118 H: the Great Hall's floor and the view through its
/// arch blew out, the meter adapted to them and the hall went black; a /time jump updated at once).
fn needs_update(have: f32, want: f32) -> bool {
    (have - want).abs() > want.abs() * 1e-3 + f32::MIN_POSITIVE
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A gradual dusk (ambient 1 -> 2e-5 in small steps) ends at the night value (v26).
    #[test]
    fn capture_intensity_follows_a_gradual_dusk() {
        let k = 575.0;
        let mut have = -k;
        let mut a = 1.0f32;
        while a > 2e-5 {
            a = (a * 0.99).max(2e-5);
            let want = -k * a;
            if needs_update(have, want) {
                have = want;
            }
        }
        assert!((have / (-k * 2e-5) - 1.0).abs() < 0.01, "ended at {have}, want {}", -k * 2e-5);
        assert!(!needs_update(-k * 2e-5, -k * 2e-5));
    }

    #[test]
    fn face_mapping_round_trips() {
        for face in 0..6 {
            for &(s, t) in &[(0.1, 0.2), (0.5, 0.5), (0.9, 0.7)] {
                let d = face_to_dir(face, s, t);
                let (f2, s2, t2) = dir_to_face(d);
                assert_eq!(f2, face);
                assert!((s - s2).abs() < 1e-5 && (t - t2).abs() < 1e-5, "face {face} {s} {t} -> {s2} {t2}");
            }
        }
    }

    #[test]
    fn ue_mip_mapping() {
        // 128² cube, 8 mips: roughness 1 → mip 5, roughness 0.5 → 3.8, mirror → 0.
        assert_eq!(ue_mip_for_level(0, 8), 0.0);
        assert!((ue_mip_for_level(7, 8) - 5.0).abs() < 1e-4);
        let half = ue_mip_for_level(7, 8) - 1.2;
        assert!((ue_mip_for_level(7, 8) - half - 1.2).abs() < 1e-5);
        assert!(ue_mip_for_level(1, 8) > 0.0 && ue_mip_for_level(1, 8) < ue_mip_for_level(2, 8));
    }

    #[test]
    fn probe_box_in_bevy_frame() {
        // An unrotated 10 × 20 × 30 m UE box (half extents 500/1000/1500 cm) at the origin.
        let c = Capture {
            level: String::new(),
            name: String::new(),
            shape: "box".into(),
            center: [100.0, 200.0, 300.0],
            rotation: [0.0, 0.0, 0.0, 1.0],
            half: [500.0, 1000.0, 1500.0],
            transition: 50.0,
            brightness: 1.0,
            average_brightness: 1.0,
            size: 128,
            offset: 0,
            mips: vec![],
        };
        let (t, half) = probe_transform(&c, [0.0, 0.0, 0.0]);
        assert_eq!(t.translation, Vec3::new(1.0, 3.0, 2.0));
        assert_eq!(half, Vec3::new(5.0, 15.0, 10.0));
        assert!(box_distance(&t, half, Vec3::new(1.0, 3.0, 2.0)) == 0.0);
        assert!((box_distance(&t, half, Vec3::new(1.0 + 7.0, 3.0, 2.0)) - 2.0).abs() < 1e-4);
    }

    /// The re-orientation: a probe with identity rotation must show UE's +Z (up) face
    /// where Bevy looks up (+Y).
    #[test]
    fn up_is_up() {
        // Bevy cube face +Y (index 2) centre → local direction (0, 1, 0) → UE (0, 0, 1) = UE +Z face (4).
        let l = face_to_dir(2, 0.5, 0.5);
        let w = Quat::IDENTITY * (Vec3::new(l.x, l.y, -l.z) * Vec3::ONE);
        let ue = Vec3::new(w.x, w.z, w.y);
        assert_eq!(dir_to_face(ue).0, 4);
    }
}

#[cfg(test)]
mod budget_tests {
    use super::*;

    /// rc87: with more captures than Bevy's 8 slots, the 8 nearest boxes are drawn, and the system
    /// initialises in a World (overlapping queries).
    #[test]
    fn reflection_budget_keeps_the_nearest_boxes() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.add_systems(Update, budget_reflections);
        app.world_mut().spawn((Camera3d::default(), Camera::default(), GlobalTransform::default()));
        let ids: Vec<Entity> = (0..10)
            .map(|i| app.world_mut().spawn((HlProbe { k: 1.0, idx: i }, GlobalTransform::from(Transform::from_xyz(10.0 * i as f32 + 5.0, 0.0, 0.0)), Visibility::Inherited)).id())
            .collect();
        app.update();
        let hidden: Vec<usize> = ids.iter().enumerate().filter(|(_, e)| app.world().get::<Visibility>(**e) == Some(&Visibility::Hidden)).map(|(i, _)| i).collect();
        assert_eq!(hidden, vec![8, 9]);
    }

    /// rc94 corridor: a room capture at full weight hides the Overland tile box and the km sphere
    /// that also contain the fragment (UE front-to-back, smallest first), whatever their order in the
    /// cluster list; in its transition band the bigger ones fill the rest; nothing exceeds 1.
    #[test]
    fn smaller_captures_cover_bigger_ones() {
        // (falloff weight, box volume m^3): HN_BB tile box, Slytherin corridor box, km sphere.
        let tile = (1.0, 287.0 * 350.0 * 258.0);
        let room = (1.0, 16.0 * 60.0 * 9.0);
        let sphere = (0.5, 300.0f32.powi(3));
        assert_eq!(stack_weights(&[tile, room, sphere]), vec![0.0, 1.0, 0.0]);
        assert_eq!(stack_weights(&[sphere, tile, room]), vec![0.0, 0.0, 1.0]);
        let edge = (0.25, room.1);
        let w = stack_weights(&[tile, edge, sphere]);
        assert!((w[1] - 0.25).abs() < 1e-6 && (w[0] - 0.75).abs() < 1e-6 && w[2] == 0.0, "{w:?}");
        // Two partial captures: the bigger one fills what the smaller leaves; the rest is the sky's.
        let w = stack_weights(&[(0.5, 10.0), (0.5, 20.0)]);
        assert_eq!(w, vec![0.5, 0.25]);
        // Equal boxes: the earlier one is in front (no double count).
        let w = stack_weights(&[(0.6, 8.0), (0.6, 8.0)]);
        assert!((w[0] - 0.6).abs() < 1e-6 && (w[1] - 0.24).abs() < 1e-6);
        assert!(stack_weights(&[tile, room, sphere, edge]).iter().sum::<f32>() <= 1.0 + 1e-6);
    }

    /// rc94: in the Slytherin corridor (5 fillers containing the camera, 6 room captures within
    /// 5 m) only the two nearest / smallest fillers keep their rank, so the 8 slots hold 6 rooms;
    /// with few room captures (outdoors) the fillers are left alone.
    #[test]
    fn extra_fillers_rank_after_room_captures() {
        let room = |d: f32| (d, Vec3::new(8.0, 4.5, 30.0));
        let fill = |h: f32| (0.0, Vec3::splat(h));
        let boxes = vec![fill(15000.0), room(0.0), fill(143.0), room(2.6), fill(200.0), room(4.2), fill(160.0), room(4.5), room(4.8), fill(250.0), room(8.0)];
        let p = filler_penalties(&boxes);
        let penalised: Vec<usize> = (0..boxes.len()).filter(|&i| p[i] > 0.0).collect();
        assert_eq!(penalised, vec![0, 4, 9], "keep the 143 m and 160 m boxes");
        let ranked: Vec<(f32, u8, bool)> = boxes.iter().zip(&p).map(|(b, x)| (b.0 + x, 0, false)).collect();
        assert!(super::super::probes::budget_pick(&ranked).iter().all(|i| p[*i] == 0.0), "the 8 drawn are the 6 rooms + 2 fillers");
        let outdoors = vec![fill(15000.0), fill(143.0), fill(200.0), room(3.0), room(40.0)];
        assert!(filler_penalties(&outdoors).iter().all(|x| *x == 0.0));
    }

    /// rc94: the camera stack log initialises in a World with the budget system (overlapping
    /// `HlProbe` / `Visibility` queries) and reads Bevy's falloff weight as light_probe.wgsl does.
    #[test]
    fn camera_stack_log_initialises() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.insert_resource(Reflections::default());
        app.add_systems(Update, (budget_reflections, log_camera_stack).chain());
        app.world_mut().spawn((Camera3d::default(), Camera::default(), GlobalTransform::default()));
        app.world_mut().spawn((HlProbe { k: 1.0, idx: 0 }, LightProbe { falloff: Vec3::splat(0.1) }, GlobalTransform::from(Transform::from_scale(Vec3::splat(4.0))), Visibility::Inherited));
        app.update();
        let g = GlobalTransform::from(Transform::from_scale(Vec3::splat(4.0)));
        assert_eq!(probe_weight(&g, Vec3::splat(0.1), Vec3::ZERO), 1.0);
        assert!((probe_weight(&g, Vec3::splat(0.1), Vec3::new(1.8, 0.0, 0.0)) - 0.5).abs() < 1e-5);
        assert_eq!(probe_weight(&g, Vec3::splat(0.1), Vec3::new(2.1, 0.0, 0.0)), 0.0);
    }

    /// rc165: the Overland's captures light the Overland only (dungeon worlds share its frame).
    #[test]
    fn captures_light_the_overland_only() {
        use crate::dungeons::travel::CurrentWorld;
        assert!(captures_apply(None, false));
        assert!(captures_apply(Some(&CurrentWorld::Overland), false));
        assert!(!captures_apply(Some(&CurrentWorld::Dungeon("Castle_Dungeon_1".into())), false));
        assert!(captures_apply(Some(&CurrentWorld::Dungeon("Castle_Dungeon_1".into())), true), "OPENHL_REFLECTIONS_IN_DUNGEONS=1");
    }

    /// rc165: entering a dungeon despawns the resident captures at once; the Overland keeps them.
    #[test]
    fn dungeon_swap_drops_resident_captures() {
        use crate::dungeons::travel::CurrentWorld;
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.insert_resource(Reflections::default());
        app.insert_resource(CurrentWorld::Overland);
        app.add_systems(Update, drop_outside_overland);
        let e = app.world_mut().spawn(HlProbe { k: 1.0, idx: 0 }).id();
        app.world_mut().resource_mut::<Reflections>().resident.insert(0, e);
        app.update();
        assert!(app.world().get_entity(e).is_ok(), "kept in the Overland");
        *app.world_mut().resource_mut::<CurrentWorld>() = CurrentWorld::Dungeon("Castle_Dungeon_1".into());
        app.update();
        assert!(app.world().get_entity(e).is_err(), "despawned in the dungeon");
        assert!(app.world().resource::<Reflections>().resident.is_empty());
    }

    /// rc165: captures extracted during the first session are taken over in place.
    #[test]
    fn first_session_extraction_swaps_in() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.insert_resource(Reflections::default());
        app.add_systems(Update, swap_in_extracted);
        app.update();
        assert!(app.world().resource::<Reflections>().data.is_none());
        let d = ReflData { version: DATA_VERSION, build: "t".into(), captures: vec![], notes: vec![] };
        *EXTRACTED.get_or_init(Default::default).lock().unwrap() = Some((d, PathBuf::from("reflections.bin")));
        app.update();
        let st = app.world().resource::<Reflections>();
        assert!(st.data.as_ref().is_some_and(|(d, b)| d.build == "t" && b.ends_with("reflections.bin")));
        assert!(EXTRACTED.get().unwrap().lock().unwrap().is_none(), "taken once");
    }
}
