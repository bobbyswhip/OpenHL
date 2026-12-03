//! terrain.json (docs/design/M2.5-terrain-format.md) → CPU data ready to hand to
//! Bevy: per-component LOD meshes, weight texture arrays, layer texture arrays.
//! Everything here runs on a background task.

use std::{path::Path, sync::Arc, time::Instant};

use anyhow::{Context, bail};
use bevy::{
    asset::RenderAssetUsages,
    image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor},
    mesh::{Indices, MeshVertexAttribute, PrimitiveTopology},
    prelude::*,
    render::render_resource::{Extent3d, TextureDimension, TextureFormat, TextureViewDescriptor, TextureViewDimension, VertexFormat},
};
use serde::Deserialize;

use super::material::{F_BLEND_A, F_BLEND_B, F_DIRT_ADJUST, F_FAR, F_HEIGHT_BLEND, F_IGNORED, F_MASK_UV0, F_MID, F_MID_LOW, F_SHADED, F_WETNESS, MAX_ALLOCS, NO_TEX, TerrainParams};

// ---------------------------------------------------------------------------
// terrain.json
// ---------------------------------------------------------------------------

#[derive(Deserialize, Debug)]
pub struct TerrainJson {
    pub format: u32,
    /// The tile umap it came from.
    #[serde(default)]
    pub source: String,
    pub grid: Grid,
    pub heights_file: String,
    pub weights_file: String,
    pub layers_dir: String,
    pub layers: Vec<LayerJson>,
    pub components: Vec<CompJson>,
}

/// A paint layer's slots: its own (`a`) and, for an RC32 blend layer, its second function's with
/// the mask's array layer (`b`).
#[derive(Clone, Copy, Default)]
struct Slotting {
    a: LayerSlots,
    b: Option<(LayerSlots, u32)>,
}

/// Where a layer's textures and parameters come from (data.rs `load`).
#[derive(Clone, Copy, Default)]
struct LayerSlots {
    d: u32,
    n: u32,
    m: u32,
    fd: u32,
    fn_: u32,
    fm: u32,
}

#[derive(Deserialize, Debug, Clone, Copy)]
pub struct Grid {
    pub quads: usize,
    pub verts: usize,
}

#[derive(Deserialize, Debug, Clone)]
pub struct LayerJson {
    /// The layer info object (`terrain_shading.json` keys its layers by it).
    #[serde(default)]
    pub name: String,
    /// Its short key (`ML_OL_Wetness_LayerInfo` → `Wetness`).
    #[serde(default)]
    pub key: String,
    /// The layer info object's game path (its `PhysMaterial` picks footstep surfaces).
    #[serde(default)]
    pub path: String,
    /// `blend` | `noblend` | `visibility` (holes).
    pub kind: String,
    pub diffuse: Option<String>,
    pub normal: Option<String>,
    #[serde(default = "default_tile")]
    pub tile_per_m: f32,
    #[serde(default = "one")]
    pub normal_intensity: f32,
    #[serde(default = "default_rough")]
    pub roughness: f32,
    pub tint: Option<Vec<f32>>,
}

/// `terrain_shading.json` (hlassets `export::terrain::shading`, WP-C): HL's per-layer shading.
#[derive(Deserialize, Debug, Default)]
pub struct ShadingJson {
    #[serde(default)]
    pub layers_dir: String,
    #[serde(default)]
    pub global: ShadingGlobal,
    #[serde(default)]
    pub layers: std::collections::HashMap<String, ShadedLayer>,
    #[serde(default)]
    pub unknown_layers: Vec<String>,
}

#[derive(Deserialize, Debug)]
pub struct ShadingGlobal {
    pub blend_distance_cm: f32,
    pub blend_power: f32,
}

impl Default for ShadingGlobal {
    fn default() -> Self {
        ShadingGlobal { blend_distance_cm: 6144.0, blend_power: 5.0 }
    }
}

#[derive(Deserialize, Debug, Default, Clone)]
pub struct ShadedLayer {
    #[serde(default)]
    pub blend: String,
    pub tile: Option<f32>,
    pub tile_low: Option<f32>,
    pub tile_lowest: Option<f32>,
    pub mid_fade_cm: Option<f32>,
    pub far_fade_cm: Option<f32>,
    pub normal_intensity: Option<f32>,
    pub normal_intensity_low: Option<f32>,
    pub normal_intensity_lowest: Option<f32>,
    pub rough: Option<f32>,
    pub height_strength: Option<f32>,
    /// The `Tile Low` tier samples the far ("Low") diffuse / normal (else the near ones).
    #[serde(default)]
    pub mid_low: bool,
    /// The masks are sampled at UV0 (1 per metre), not at the tiers' tiling.
    #[serde(default)]
    pub mask_uv0: bool,
    pub tint: Option<Vec<f32>>,
    pub diffuse: Option<String>,
    pub normal: Option<String>,
    pub mask: Option<String>,
    pub far_diffuse: Option<String>,
    pub far_normal: Option<String>,
    pub far_mask: Option<String>,
    /// RC32 blend functions (sidecar v4, `MF_OL_MossLeavesBlend_A`: the Forbidden Forest floor):
    /// the second layer function the paint layer mixes in, by [`Self::blend_mask`]'s share.
    /// The kit layer function (`MF_OL_DirtRed_A1`, ...): [`dirt_adjust`] keys on it.
    #[serde(default)]
    pub function: Option<String>,
    #[serde(default)]
    pub blend_b: Option<Box<ShadedLayer>>,
    #[serde(default)]
    pub blend_mask: Option<BlendMask>,
}

/// A blend function's noise mask: `CheapContrast(noise + offset, contrast)` = the share of
/// `blend_b` (HL's `BlendMaterialAttributes` alpha).
#[derive(Deserialize, Debug, Clone)]
pub struct BlendMask {
    pub texture: Option<String>,
    /// Tiles per metre (`MossLeavesMask_Tile`).
    #[serde(default = "default_blend_tile")]
    pub tile: f32,
    #[serde(default)]
    pub contrast: f32,
    #[serde(default)]
    pub offset: f32,
}

fn default_blend_tile() -> f32 {
    0.1
}

/// `OPENHL_TERRAIN_SHADING=0`: the plain splat (one tiling, constant roughness, weight blend).
fn shading_enabled() -> bool {
    std::env::var("OPENHL_TERRAIN_SHADING").map_or(true, |v| v != "0")
}

/// `OPENHL_TERRAIN_BLEND_LAYERS=0`: a blend layer draws its first function alone (the moss
/// without the dead-leaf patches), one allocation as before RC32.
fn blend_layers_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_TERRAIN_BLEND_LAYERS").map_or(true, |v| v != "0"))
}

/// One allocation's role in a component's weight slices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    /// The paint layer as one allocation.
    Single,
    /// A blend layer's first function: weight × (1 − mask).
    BlendA,
    /// Its second function on a copy of the same weight channel: weight × mask.
    BlendB,
}

/// Expands a component's allocations (`(weight channel, layer index, weight sum)`) into the
/// slots the shader blends: a blend layer takes two consecutive slots when they fit under `max`,
/// else its first function alone; layers that don't fit at all are dropped (heaviest first order
/// is the caller's). Returns the slots and how many blend layers lost their second function.
pub fn expand_allocs(allocs: &[(usize, usize, u64)], has_blend: impl Fn(usize) -> bool, max: usize) -> (Vec<(usize, usize, Part)>, usize) {
    let mut out = Vec::with_capacity(allocs.len());
    let mut halved = 0;
    for &(k, l, _) in allocs {
        if out.len() >= max {
            break;
        }
        if has_blend(l) {
            if out.len() + 2 <= max {
                out.push((k, l, Part::BlendA));
                out.push((k, l, Part::BlendB));
            } else {
                out.push((k, l, Part::Single));
                halved += 1;
            }
        } else {
            out.push((k, l, Part::Single));
        }
    }
    (out, halved)
}

fn default_tile() -> f32 {
    0.25
}
fn one() -> f32 {
    1.0
}
fn default_rough() -> f32 {
    0.85
}

#[derive(Deserialize, Debug, Clone)]
pub struct Span {
    pub offset: u64,
    pub bytes: u64,
}

#[derive(Deserialize, Debug, Clone)]
pub struct WeightSpan {
    pub offset: u64,
    pub bytes: u64,
    pub layers: Vec<usize>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct CompJson {
    pub name: String,
    pub origin_m: [f64; 3],
    pub step_x_m: [f64; 3],
    pub step_y_m: [f64; 3],
    pub up_m: [f64; 3],
    pub heights: Span,
    pub normals: Span,
    pub weights: WeightSpan,
    #[serde(default)]
    pub holes: bool,
}

// ---------------------------------------------------------------------------
// CPU results
// ---------------------------------------------------------------------------

/// LOD strides tried (quads per LOD quad); those that divide the component size are used.
pub const STRIDES: [usize; 6] = [1, 2, 3, 6, 9, 18];

/// One component's geometry (positions relative to `origin`).
pub struct CompGeom {
    pub name: String,
    pub origin: Vec3,
    pub step_x: Vec3,
    pub step_y: Vec3,
    pub q: usize,
    pub v: usize,
    pub pos: Vec<Vec3>,
    pub nrm: Vec<Vec3>,
    /// Per LOD0 quad (q*q): removed by the visibility layer.
    pub hole: Option<Vec<bool>>,
    pub flip: bool,
    pub aabb_min: Vec3,
    pub aabb_max: Vec3,
    /// The terrain-blend stand-in's ground colour (terrain/vt.rs): every [`VT_STRIDE`]th vertex,
    /// row-major `vt_w` wide, linear rgb with a = 1 (0 = hole / no ground layer).
    pub vt: Vec<[f32; 4]>,
    pub vt_w: usize,
    /// Dominant ground layer per [`Self::vt`] sample, an index into [`Self::surf_layers`]
    /// (255 = none/hole): footstep surfaces.
    pub surf: Vec<u8>,
    /// The terrain's layer info paths (shared by its components).
    pub surf_layers: Arc<Vec<String>>,
}

/// Vertex stride of [`CompGeom::vt`] (2 m on HL's 1 m landscape grid).
pub const VT_STRIDE: usize = 2;

/// Mean linear colour of each diffuse layer file (its 4×4 mip's BC1 block), cached per file:
/// the terrain-blend stand-in's ground colour.
fn layer_means(dir: &Path, files: &[String]) -> Vec<[f32; 3]> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, [f32; 3]>>> = std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    files
        .iter()
        .map(|f| {
            let path = dir.join(f);
            if let Some(c) = cache.lock().ok().and_then(|m| m.get(&path).copied()) {
                return c;
            }
            let c = read_ktx2(&path).ok().and_then(|k| bc1_mean(&k)).unwrap_or([0.18, 0.2, 0.12]);
            if let Ok(mut m) = cache.lock() {
                m.insert(path, c);
            }
            c
        })
        .collect()
}

fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

/// The average of the 16 texels of a BC1 / BC2 / BC3 file's 4×4 level (sRGB → linear). BC2/BC3
/// blocks are 8 alpha bytes then a BC1 colour block that is always in 4-colour mode.
fn bc1_mean(k: &Ktx) -> Option<[f32; 3]> {
    let level = (0..k.levels.len()).find(|&i| (k.width >> i).max(1) <= 4)?;
    let b = k.levels.get(level)?;
    let (b, four_colour) = match k.vk_format {
        131..=134 => (b.as_slice(), false),
        135..=138 if b.len() >= 16 => (&b[8..16], true),
        _ => return None,
    };
    if b.len() < 8 {
        return None;
    }
    let c565 = |v: u16| [((v >> 11) & 31) as f32 / 31.0, ((v >> 5) & 63) as f32 / 63.0, (v & 31) as f32 / 31.0];
    let (v0, v1) = (u16::from_le_bytes([b[0], b[1]]), u16::from_le_bytes([b[2], b[3]]));
    let (c0, c1) = (c565(v0), c565(v1));
    let mix = |a: [f32; 3], b: [f32; 3], t: f32| [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t];
    let pal = if four_colour || v0 > v1 { [c0, c1, mix(c0, c1, 1.0 / 3.0), mix(c0, c1, 2.0 / 3.0)] } else { [c0, c1, mix(c0, c1, 0.5), [0.0; 3]] };
    let bits = u32::from_le_bytes([b[4], b[5], b[6], b[7]]);
    let mut sum = [0.0f32; 3];
    for t in 0..16 {
        let c = pal[((bits >> (t * 2)) & 3) as usize];
        for ch in 0..3 {
            sum[ch] += srgb_to_linear(c[ch]);
        }
    }
    Some(sum.map(|x| x / 16.0))
}

impl CompGeom {
    /// +X / +Z grid with +Y up: an avian heightfield fits (else a trimesh).
    pub fn axis_aligned(&self) -> bool {
        let a = self.step_x.normalize_or_zero();
        let b = self.step_y.normalize_or_zero();
        a.dot(Vec3::X) > 0.9999 && b.dot(Vec3::Z) > 0.9999
    }

    /// The dominant ground layer's info path under world point `p` (None off the component, in a
    /// hole, or with no ground layer): the footstep surface source.
    pub fn surface_layer_at(&self, p: Vec3) -> Option<&str> {
        let d = Vec2::new(p.x - self.origin.x, p.z - self.origin.z);
        let (ax, ay) = (Vec2::new(self.step_x.x, self.step_x.z), Vec2::new(self.step_y.x, self.step_y.z));
        let det = ax.x * ay.y - ax.y * ay.x;
        if det.abs() < 1e-6 || self.surf.is_empty() {
            return None;
        }
        let a = (d.x * ay.y - d.y * ay.x) / det;
        let b = (ax.x * d.y - ax.y * d.x) / det;
        let q = self.q as f32;
        if a < 0.0 || b < 0.0 || a > q || b > q {
            return None;
        }
        let (ix, iy) = ((a / VT_STRIDE as f32).round() as usize, (b / VT_STRIDE as f32).round() as usize);
        let l = *self.surf.get(iy.min(self.vt_w - 1) * self.vt_w + ix.min(self.vt_w - 1))?;
        if l == 255 { None } else { self.surf_layers.get(l as usize).map(String::as_str) }
    }

    /// Bilinear height (local y) at grid coords (fx, fy) in quads.
    pub fn height_at(&self, fx: f32, fy: f32) -> f32 {
        let q = self.q as f32;
        let (fx, fy) = (fx.clamp(0.0, q), fy.clamp(0.0, q));
        let (x0, y0) = ((fx as usize).min(self.q - 1), (fy as usize).min(self.q - 1));
        let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
        let h = |x: usize, y: usize| self.pos[y * self.v + x].y;
        (h(x0, y0) * (1.0 - tx) + h(x0 + 1, y0) * tx) * (1.0 - ty) + (h(x0, y0 + 1) * (1.0 - tx) + h(x0 + 1, y0 + 1) * tx) * ty
    }
}

pub struct CompCpu {
    pub geom: CompGeom,
    /// (stride, mesh, triangles), finest first.
    pub lods: Vec<(usize, Mesh, usize)>,
    pub weights: Image,
    pub params: TerrainParams,
    pub allocs_dropped: usize,
}

pub struct Loaded {
    pub json: TerrainJson,
    pub comps: Vec<CompCpu>,
    /// Cache key of the layer arrays (dir + file lists).
    pub layers_key: String,
    pub diffuse: Image,
    pub normals: Image,
    pub masks: Image,
    pub diffuse_layers: usize,
    pub normal_layers: usize,
    pub warnings: Vec<String>,
    pub bytes_read: u64,
    pub ms_parse: f32,
    pub ms_meshes: f32,
    pub ms_textures: f32,
}

// ---------------------------------------------------------------------------
// Loading
// ---------------------------------------------------------------------------

fn v3(a: [f64; 3]) -> Vec3 {
    Vec3::new(a[0] as f32, a[1] as f32, a[2] as f32)
}

/// `OPENHL_TERRAIN_COMPONENT_GRID=0`: every component must match the file's grid (the pre-RC40 rule;
/// one smaller component rejects the whole terrain).
fn per_component_grid() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_TERRAIN_COMPONENT_GRID").map_or(true, |v| v != "0"))
}

/// A component's vertices per side from its heights / normals byte sizes (2 bytes per vertex, a
/// square grid of at least 2x2), `None` when they disagree or are not square.
fn component_verts(height_bytes: usize, normal_bytes: usize) -> Option<usize> {
    if height_bytes != normal_bytes || height_bytes % 2 != 0 {
        return None;
    }
    let n = height_bytes / 2;
    let side = (n as f64).sqrt().round() as usize;
    (side >= 2 && side * side == n).then_some(side)
}

fn slice(data: &[u8], s: &Span, what: &str) -> anyhow::Result<std::ops::Range<usize>> {
    let (a, b) = (s.offset as usize, (s.offset + s.bytes) as usize);
    if b > data.len() {
        bail!("{what}: bytes {a}..{b} beyond the file ({})", data.len());
    }
    Ok(a..b)
}

/// Reads and builds everything for one terrain.json (background task). Layer
/// texture arrays whose key is in `resident` are not read again (placeholders).
pub fn load(file: &Path, resident: &[String]) -> anyhow::Result<Loaded> {
    let t0 = Instant::now();
    let dir = file.parent().context("terrain.json has no parent dir")?;
    let json: TerrainJson =
        serde_json::from_slice(&std::fs::read(file).with_context(|| format!("reading {}", file.display()))?)
            .with_context(|| format!("parsing {}", file.display()))?;
    if json.format != 1 {
        bail!("terrain.json format {} (expected 1)", json.format);
    }
    let heights = std::fs::read(dir.join(&json.heights_file)).with_context(|| format!("reading {}", json.heights_file))?;
    let weights = std::fs::read(dir.join(&json.weights_file)).with_context(|| format!("reading {}", json.weights_file))?;
    let mut bytes_read = (heights.len() + weights.len()) as u64;
    let ms_parse = t0.elapsed().as_secs_f32() * 1000.0;

    // Layer → texture array slots.
    let mut warnings = vec![];
    let layers_dir = dir.join(&json.layers_dir);
    let (mut dfiles, mut nfiles) = (Vec::<String>::new(), Vec::<String>::new());
    let slot = |files: &mut Vec<String>, f: &Option<String>| -> u32 {
        match f {
            Some(f) => match files.iter().position(|x| x == f) {
                Some(i) => i as u32,
                None => {
                    files.push(f.clone());
                    (files.len() - 1) as u32
                }
            },
            None => NO_TEX,
        }
    };
    // HL's layer shading (sidecar; absent = the plain splat). Its texture files live in the same
    // pool (`layers_dir` relative to the tier dir, like terrain.json's).
    let shading: Option<ShadingJson> = shading_enabled()
        .then(|| std::fs::read(dir.join("terrain_shading.json")).ok())
        .flatten()
        .and_then(|b| match serde_json::from_slice::<ShadingJson>(&b) {
            Ok(j) => Some(j),
            Err(e) => {
                warnings.push(format!("terrain_shading.json: {e}"));
                None
            }
        });
    let shaded_any = shading.as_ref().is_some_and(|s| s.layers.values().any(|l| l.diffuse.is_some()));
    if let Some(sh) = &shading
        && shaded_any
        && dir.join(&sh.layers_dir) != layers_dir
    {
        warnings.push(format!("terrain_shading.json layers_dir {} differs from terrain.json's; shading off", sh.layers_dir));
    }
    let shading = shading.filter(|sh| shaded_any && dir.join(&sh.layers_dir) == layers_dir);
    let mut mfiles = Vec::<String>::new();
    let none = LayerSlots { d: NO_TEX, n: NO_TEX, m: NO_TEX, fd: NO_TEX, fn_: NO_TEX, fm: NO_TEX };
    let layer_slots: Vec<Slotting> = json
        .layers
        .iter()
        .map(|l| {
            if l.kind == "visibility" {
                return Slotting { a: none, b: None };
            }
            let mut shaded = |s: &ShadedLayer| LayerSlots {
                d: slot(&mut dfiles, &s.diffuse),
                n: slot(&mut nfiles, &s.normal),
                m: slot(&mut mfiles, &s.mask),
                fd: slot(&mut dfiles, &s.far_diffuse),
                fn_: slot(&mut nfiles, &s.far_normal),
                fm: slot(&mut mfiles, &s.far_mask),
            };
            match shading.as_ref().and_then(|sh| sh.layers.get(&l.name)).filter(|s| s.diffuse.is_some()) {
                Some(s) => {
                    let a = shaded(s);
                    // RC32: the blend's second function and its mask (both must resolve).
                    let b = match (&s.blend_b, &s.blend_mask) {
                        (Some(bb), Some(m)) if blend_layers_enabled() && bb.diffuse.is_some() && m.texture.is_some() => {
                            let bs = shaded(bb);
                            Some((bs, slot(&mut mfiles, &m.texture)))
                        }
                        _ => None,
                    };
                    Slotting { a, b }
                }
                None => Slotting { a: LayerSlots { d: slot(&mut dfiles, &l.diffuse), n: slot(&mut nfiles, &l.normal), m: NO_TEX, fd: NO_TEX, fn_: NO_TEX, fm: NO_TEX }, b: None },
            }
        })
        .collect();
    let layers_key = format!("{}|{}|{}|{}", layers_dir.display(), dfiles.join(","), nfiles.join(","), mfiles.join(","));

    // Components.
    let t1 = Instant::now();
    let g = json.grid;
    if g.verts != g.quads + 1 || g.quads == 0 {
        bail!("bad grid {:?}", g);
    }
    let v = g.verts;
    let vis_layer = json.layers.iter().position(|l| l.kind == "visibility");
    let means = layer_means(&layers_dir, &dfiles);
    let mut comps = Vec::with_capacity(json.components.len());
    let surf_layers: Arc<Vec<String>> = Arc::new(json.layers.iter().map(|l| l.path.clone()).collect());
    for c in &json.components {
        let hr = slice(&heights, &c.heights, "heights")?;
        let nr = slice(&heights, &c.normals, "normals")?;
        // A world can hold Landscapes of different component sizes (RC39 render-151: Cairn_Dungeon_8's
        // 31-quad landscape plus a 7-quad one): each component's grid comes from its own data size,
        // so one small component no longer rejects the whole terrain (the dungeon floor went
        // missing: "invisible, like I was going to fall out of the map").
        let v = match component_verts(hr.len(), nr.len()) {
            Some(cv) if cv == v || per_component_grid() => cv,
            _ => bail!("component {}: heights/normals size mismatch", c.name),
        };
        let q = v - 1;
        let wr = slice(&weights, &Span { offset: c.weights.offset, bytes: c.weights.bytes }, "weights")?;
        if wr.len() != c.weights.layers.len() * v * v {
            bail!("component {}: weights size mismatch", c.name);
        }
        let hb = &heights[hr];
        let nb = &heights[nr];
        let wb = &weights[wr];
        let (sx, sy, up) = (v3(c.step_x_m), v3(c.step_y_m), v3(c.up_m));
        let (ux, uy, uz) = (sx.normalize_or_zero(), sy.normalize_or_zero(), up.normalize_or_zero());
        let mut pos = Vec::with_capacity(v * v);
        let mut nrm = Vec::with_capacity(v * v);
        let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
        for y in 0..v {
            for x in 0..v {
                let i = y * v + x;
                let h = u16::from_le_bytes([hb[i * 2], hb[i * 2 + 1]]) as f32;
                let p = sx * x as f32 + sy * y as f32 + up * ((h - 32768.0) / 128.0);
                lo = lo.min(p);
                hi = hi.max(p);
                pos.push(p);
                // UE's stored normal (x, y in B/A, z reconstructed), in the component's axes.
                let nx = nb[i * 2] as f32 / 127.5 - 1.0;
                let ny = nb[i * 2 + 1] as f32 / 127.5 - 1.0;
                let nz = (1.0 - nx * nx - ny * ny).max(0.0).sqrt();
                nrm.push((ux * nx + uy * ny + uz * nz).normalize_or(Vec3::Y));
            }
        }
        // Holes from the visibility layer: like UE's hole index buffers, a quad goes when any
        // corner is a hole vertex (weight >= 0.5). Heights inside holes are junk (pushed far
        // down under the castle), so keeping edge quads would draw long spikes.
        let hole = match vis_layer.and_then(|vl| c.weights.layers.iter().position(|l| *l == vl)) {
            Some(k) if c.holes => {
                let w = &wb[k * v * v..(k + 1) * v * v];
                let mut hq = vec![false; q * q];
                for y in 0..q {
                    for x in 0..q {
                        hq[y * q + x] = [w[y * v + x], w[y * v + x + 1], w[(y + 1) * v + x], w[(y + 1) * v + x + 1]].iter().any(|w| *w >= 128);
                    }
                }
                Some(hq)
            }
            _ => None,
        };
        let flip = sx.cross(sy).dot(up) < 0.0;
        let mut geom = CompGeom {
            name: c.name.clone(),
            origin: v3(c.origin_m),
            step_x: sx,
            step_y: sy,
            q,
            v,
            pos,
            nrm,
            hole,
            flip,
            aabb_min: lo,
            aabb_max: hi,
            vt: vec![],
            vt_w: v.div_ceil(VT_STRIDE),
            surf: vec![],
            surf_layers: surf_layers.clone(),
        };

        // Weights: the non-visibility allocations, packed 4 per RGBA slice (heaviest first if too many).
        let mut allocs: Vec<(usize, usize, u64)> = c
            .weights
            .layers
            .iter()
            .enumerate()
            .filter(|(_, l)| Some(**l) != vis_layer && **l < json.layers.len())
            .map(|(k, l)| (k, *l, wb[k * v * v..(k + 1) * v * v].iter().map(|b| *b as u64).sum()))
            .collect();
        // Blend layers take two slots (RC32): order by weight so the heaviest layers keep theirs.
        let blends = allocs.iter().filter(|a| layer_slots[a.1].b.is_some()).count();
        let dropped = allocs.len().saturating_sub(MAX_ALLOCS);
        if dropped > 0 || allocs.len() + blends > MAX_ALLOCS {
            allocs.sort_by_key(|a| std::cmp::Reverse(a.2));
            allocs.truncate(MAX_ALLOCS);
        }
        let (allocs, halved) = expand_allocs(&allocs, |l| layer_slots[l].b.is_some(), MAX_ALLOCS);
        if halved > 0 {
            warnings.push(format!("{}: {halved} blend layer(s) draw their first function alone (over {MAX_ALLOCS} slots)", c.name));
        }
        let slices = allocs.len().div_ceil(4).max(1);
        let mut data = vec![0u8; slices * v * v * 4];
        let mut params = TerrainParams { count: allocs.len() as u32, verts: v as f32, ..default() };
        if let Some(sh) = &shading {
            params.global = Vec4::new(sh.global.blend_distance_cm * 0.01, sh.global.blend_power, 0.0, 0.0);
        }
        for (i, (k, l, part)) in allocs.iter().enumerate() {
            let src = &wb[k * v * v..(k + 1) * v * v];
            let (s, ch) = (i / 4, i % 4);
            for (p, w) in src.iter().enumerate() {
                data[(s * v * v + p) * 4 + ch] = *w;
            }
            let lay = &json.layers[*l];
            let st = layer_slots[*l];
            let sl = match (part, st.b) {
                (Part::BlendB, Some((bs, _))) => bs,
                _ => st.a,
            };
            params.layer[i] = UVec4::new(sl.d, sl.n, *l as u32, sl.m);
            params.params[i] = Vec4::new(lay.tile_per_m, lay.normal_intensity, lay.roughness, 0.0);
            if let Some(t) = &lay.tint
                && t.len() >= 3
            {
                params.tint[i] = Vec4::new(t[0], t[1], t[2], 1.0);
            }
            if let Some(sh) = &shading {
                match sh.layers.get(&lay.name).filter(|s| s.diffuse.is_some()) {
                    Some(s) => match (part, st.b, &s.blend_mask) {
                        // RC32 blend pair: each half is its own function; the mask splits the
                        // paint weight in the shader (material.rs `F_BLEND_*` packing).
                        (Part::BlendA | Part::BlendB, Some((_, mask_slot)), Some(m)) => {
                            let func = if *part == Part::BlendB { s.blend_b.as_deref().unwrap_or(s) } else { s };
                            shade_layer(&mut params, i, func, sl);
                            // fades.z carries the blend mask's tiling here, not a dirt grade.
                            params.layer2[i].w &= !F_DIRT_ADJUST;
                            params.layer2[i].w |= if *part == Part::BlendB { F_BLEND_B } else { F_BLEND_A };
                            params.layer[i].z = (*l as u32 & 0xffff) | (mask_slot << 16);
                            params.fades[i].z = m.tile;
                            params.fades[i].w = m.contrast;
                            params.tint[i].w = m.offset;
                        }
                        _ => shade_layer(&mut params, i, s, sl),
                    },
                    // Paint layers outside the master's attribute blend (foliage scatter, wetness)
                    // add no surface in HL: they're not normalised with the ground layers.
                    None if sh.unknown_layers.iter().any(|u| u == &lay.name) => {
                        params.layer2[i].w = if lay.key.eq_ignore_ascii_case("Wetness") { F_IGNORED | F_WETNESS } else { F_IGNORED };
                    }
                    None => {}
                }
            }
        }
        let mut weights_img = Image::new(
            Extent3d { width: v as u32, height: v as u32, depth_or_array_layers: slices as u32 },
            TextureDimension::D2,
            data,
            TextureFormat::Rgba8Unorm,
            RenderAssetUsages::RENDER_WORLD,
        );
        weights_img.texture_view_descriptor =
            Some(TextureViewDescriptor { dimension: Some(TextureViewDimension::D2Array), ..default() });
        weights_img.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
            address_mode_u: ImageAddressMode::ClampToEdge,
            address_mode_v: ImageAddressMode::ClampToEdge,
            mag_filter: ImageFilterMode::Linear,
            min_filter: ImageFilterMode::Linear,
            ..default()
        });

        // Geomorphing (HL/UE landscape LOD morph): each LOD carries, per vertex, where it lies on
        // the next coarser LOD's surface and the distance that LOD takes over (see `build_lod`).
        let strides: Vec<usize> = STRIDES.iter().copied().filter(|s| q.is_multiple_of(*s)).collect();
        let ts = super::TerrainSettings::default();
        let lods = strides
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let next = strides.get(i + 1).map(|c| (*c, ts.lod_distances.get(i + 1).copied().unwrap_or(f32::MAX) * ts.lod_scale));
                let (mesh, tris) = build_lod_morph(&geom, *s, next);
                (*s, mesh, tris)
            })
            .collect();
        // Terrain-blend samples: the shaded layers' mean colours by weight (ignored layers add none).
        for y in (0..v).step_by(VT_STRIDE) {
            for x in (0..v).step_by(VT_STRIDE) {
                let i = y * v + x;
                let (mut c, mut tw) = ([0.0f32; 3], 0.0f32);
                for (a, (k, _, part)) in allocs.iter().enumerate() {
                    if params.layer2[a].w & F_IGNORED != 0 || params.layer[a].x == NO_TEX {
                        continue;
                    }
                    // A blend pair shares its paint weight: half each for the mean colour.
                    let w = wb[k * v * v + i] as f32 / 255.0 * if *part == Part::Single { 1.0 } else { 0.5 };
                    if w <= 0.0 {
                        continue;
                    }
                    let m = means.get(params.layer[a].x as usize).copied().unwrap_or([0.18, 0.2, 0.12]);
                    let t = params.tint[a];
                    c[0] += m[0] * t.x * w;
                    c[1] += m[1] * t.y * w;
                    c[2] += m[2] * t.z * w;
                    tw += w;
                }
                let in_hole = geom.hole.as_ref().is_some_and(|h| h[y.min(q - 1) * q + x.min(q - 1)]);
                let (mut best, mut best_w) = (255u8, 0u8);
                for (a, (k, l, _part)) in allocs.iter().enumerate() {
                    if params.layer2[a].w & F_IGNORED != 0 || json.layers[*l].key.eq_ignore_ascii_case("Wetness") || json.layers[*l].path.is_empty() {
                        continue;
                    }
                    let w = wb[k * v * v + i];
                    if w > best_w {
                        best_w = w;
                        best = (*l).min(254) as u8;
                    }
                }
                geom.surf.push(if in_hole { 255 } else { best });
                geom.vt.push(if tw > 0.0 && !in_hole { [(c[0] / tw).min(1.0), (c[1] / tw).min(1.0), (c[2] / tw).min(1.0), 1.0] } else { [0.0; 4] });
            }
        }
        comps.push(CompCpu { geom, lods, weights: weights_img, params, allocs_dropped: dropped });
    }
    let ms_meshes = t1.elapsed().as_secs_f32() * 1000.0;

    // Layer texture arrays.
    let t2 = Instant::now();
    let skip = resident.contains(&layers_key);
    let (diffuse, dn, db) =
        if skip { (placeholder_array(false), 0, 0) } else { texture_array(&layers_dir, &dfiles, false, &mut warnings) };
    let (normals, nn, nbytes) =
        if skip { (placeholder_array(true), 0, 0) } else { texture_array(&layers_dir, &nfiles, true, &mut warnings) };
    let (masks, _, mbytes) =
        if skip || mfiles.is_empty() { (placeholder_array(true), 0, 0) } else { texture_array(&layers_dir, &mfiles, true, &mut warnings) };
    bytes_read += db + nbytes + mbytes;
    let ms_textures = t2.elapsed().as_secs_f32() * 1000.0;
    for c in &comps {
        if c.allocs_dropped > 0 {
            warnings.push(format!("{}: {} weight layers beyond {MAX_ALLOCS} dropped", c.geom.name, c.allocs_dropped));
        }
    }
    Ok(Loaded {
        json,
        comps,
        layers_key,
        diffuse,
        normals,
        masks,
        diffuse_layers: dn,
        normal_layers: nn,
        warnings,
        bytes_read,
        ms_parse,
        ms_meshes,
        ms_textures,
    })
}

/// Allocation `i`'s HL shading (terrain.wgsl's shaded path) from its sidecar entry.
fn shade_layer(params: &mut TerrainParams, i: usize, s: &ShadedLayer, sl: LayerSlots) {
    let ni = s.normal_intensity.unwrap_or(1.0);
    let mut flags = F_SHADED;
    if s.blend == "height" {
        flags |= F_HEIGHT_BLEND;
    }
    if s.tile_low.is_some_and(|t| t > 0.0) {
        flags |= F_MID;
    }
    if s.tile_lowest.is_some_and(|t| t > 0.0) && sl.fd != NO_TEX {
        flags |= F_FAR;
    }
    if s.mid_low && sl.fd != NO_TEX {
        flags |= F_MID_LOW;
    }
    if s.mask_uv0 {
        flags |= F_MASK_UV0;
    }
    params.layer2[i] = UVec4::new(sl.fd, sl.fn_, sl.fm, flags);
    params.params[i] = Vec4::new(s.tile.unwrap_or(params.params[i].x), ni, s.rough.unwrap_or(1.0), s.height_strength.unwrap_or(0.0));
    params.params2[i] = Vec4::new(
        s.tile_low.unwrap_or(0.0),
        s.normal_intensity_low.unwrap_or(ni),
        s.tile_lowest.unwrap_or(0.0),
        s.normal_intensity_lowest.unwrap_or(ni),
    );
    // Fades in m; a layer with a far tier but no own "Lowest ... Blend" gets the kit's 5000 cm.
    params.fades[i] = Vec4::new(s.mid_fade_cm.unwrap_or(0.0) * 0.01, s.far_fade_cm.unwrap_or(5000.0) * 0.01, 0.0, 0.0);
    params.tint[i] = match &s.tint {
        Some(t) if t.len() >= 3 => Vec4::new(t[0], t[1], t[2], 1.0),
        _ => Vec4::ONE,
    };
    if dirt_adjust_enabled()
        && let Some((desat, tint)) = s.function.as_deref().and_then(dirt_adjust)
    {
        params.layer2[i].w |= F_DIRT_ADJUST;
        params.fades[i].z = desat;
        params.tint[i] = (params.tint[i].truncate() * tint).extend(1.0);
    }
}

/// The colour grade a kit dirt layer function applies to its `MF_OL_Dirt_A1_Base` colour on
/// High / Epic (the `QualitySwitch`'s High/Epic input, kit graphs read 2026-10-20):
/// `lerp(Desaturation(base, d) × tint, base, MF_Dirt_Foliage_Mask(base))`, where the foliage mask
/// keeps the texture's green (moss) texels and greys + darkens the dirt. `(d, tint)`:
/// - `MF_OL_DirtRed_A1`: 0.5, (0.597202, 0.533276, 0.47932) (Constant3Vector_1);
/// - `F_Landscape_DirtPath_Layer1`: 0.2, (1, 1, 1) (Constant3Vector_0).
///
/// Before this the survey took the shared `T_OL_Dirt_D` (mean linear 0.13 / 0.08 / 0.04, an orange
/// brown) as is: every path and red-dirt layer read bright tan in the sun where HL's are a dark,
/// greyer mud (DirtRed ~0.07 / 0.05 / 0.03).
pub fn dirt_adjust(function: &str) -> Option<(f32, Vec3)> {
    match function {
        "MF_OL_DirtRed_A1" => Some((0.5, Vec3::new(0.597_202, 0.533_276, 0.479_32))),
        "F_Landscape_DirtPath_Layer1" => Some((0.2, Vec3::ONE)),
        _ => None,
    }
}

/// `OPENHL_TERRAIN_DIRT_GRADE=0`: dirt layer functions use their texture as is (RC47).
pub fn dirt_adjust_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_TERRAIN_DIRT_GRADE").map_or(true, |v| v.trim() != "0"))
}

// ---------------------------------------------------------------------------
// Meshes
// ---------------------------------------------------------------------------

/// Skirt depth (m) hiding cracks between neighbours at different LODs.
pub fn skirt_depth(stride: usize) -> f32 {
    1.0 + 1.5 * stride as f32
}

/// Per-vertex geomorph target (vertex shader location 14, `terrain_vs.wgsl`): xyz = the offset
/// (local m) from this LOD's vertex to the next coarser LOD's surface under it, w = the camera
/// distance (m) at which that coarser LOD takes over (0 = last LOD, no morph).
pub const ATTRIBUTE_MORPH: MeshVertexAttribute = MeshVertexAttribute::new("HlTerrainMorph", 3_640_027_214, VertexFormat::Float32x4);
/// The coarser LOD's normal at the vertex (location 15; w unused).
pub const ATTRIBUTE_MORPH_NORMAL: MeshVertexAttribute = MeshVertexAttribute::new("HlTerrainMorphNormal", 3_640_027_215, VertexFormat::Float32x4);
pub const MORPH_LOCATION: u32 = 14;
pub const MORPH_NORMAL_LOCATION: u32 = 15;

/// The coarser LOD's surface (position, normal) at LOD0 grid point (x, y): the coarse quad's
/// triangle under it (diagonal (i+1, j)-(i, j+1), as [`build_lod`] cuts every LOD), interpolated.
fn coarse_at(g: &CompGeom, c: usize, x: usize, y: usize) -> (Vec3, Vec3) {
    let nq = g.q / c;
    let (ci, cj) = ((x / c).min(nq - 1), (y / c).min(nq - 1));
    let (u, v) = ((x - ci * c) as f32 / c as f32, (y - cj * c) as f32 / c as f32);
    let at = |i: usize, j: usize| j * c * g.v + i * c;
    let (a, b, cc, d) = (at(ci, cj), at(ci + 1, cj), at(ci, cj + 1), at(ci + 1, cj + 1));
    let tri = |p: &[Vec3]| {
        if u + v <= 1.0 {
            p[a] + (p[b] - p[a]) * u + (p[cc] - p[a]) * v
        } else {
            p[d] + (p[cc] - p[d]) * (1.0 - u) + (p[b] - p[d]) * (1.0 - v)
        }
    };
    (tri(&g.pos), tri(&g.nrm).normalize_or(Vec3::Y))
}

/// Grid of (q / stride + 1)² vertices + a double-sided skirt along the border (no geomorph).
pub fn build_lod(g: &CompGeom, s: usize) -> (Mesh, usize) {
    build_lod_morph(g, s, None)
}

/// A terrain LOD mesh lives on the GPU only: nothing reads its vertices back (collision, grass and
/// the path overlay read [`CompGeom`]; culling uses the chunk's own `Aabb`), and every LOD of every
/// loaded component kept a second copy in main memory (~120 MiB at the castle).
/// `OPENHL_TERRAIN_MESH_MAIN=1` keeps that copy (A/B).
fn lod_mesh_usage() -> RenderAssetUsages {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *V.get_or_init(|| std::env::var("OPENHL_TERRAIN_MESH_MAIN").is_ok_and(|v| v.trim() == "1")) { RenderAssetUsages::default() } else { RenderAssetUsages::RENDER_WORLD }
}

/// [`build_lod`] with the geomorph attributes toward `next` = (coarser stride, the distance it
/// takes over at); `None` = the last LOD (zero offsets).
pub fn build_lod_morph(g: &CompGeom, s: usize, next: Option<(usize, f32)>) -> (Mesh, usize) {
    let n = g.q / s + 1;
    let mut pos: Vec<[f32; 3]> = Vec::with_capacity(n * n + 4 * n);
    let mut nrm: Vec<[f32; 3]> = Vec::with_capacity(n * n + 4 * n);
    let mut uv: Vec<[f32; 2]> = Vec::with_capacity(n * n + 4 * n);
    let mut morph: Vec<[f32; 4]> = Vec::with_capacity(n * n + 4 * n);
    let mut morph_n: Vec<[f32; 4]> = Vec::with_capacity(n * n + 4 * n);
    for j in 0..n {
        for i in 0..n {
            let k = j * s * g.v + i * s;
            pos.push(g.pos[k].to_array());
            nrm.push(g.nrm[k].to_array());
            uv.push([(i * s) as f32 / g.q as f32, (j * s) as f32 / g.q as f32]);
            match next {
                Some((c, t)) if c > s && g.q.is_multiple_of(c) => {
                    let (p, nn) = coarse_at(g, c, i * s, j * s);
                    let dp = p - g.pos[k];
                    morph.push([dp.x, dp.y, dp.z, t]);
                    morph_n.push([nn.x, nn.y, nn.z, 0.0]);
                }
                _ => {
                    morph.push([0.0; 4]);
                    morph_n.push([g.nrm[k].x, g.nrm[k].y, g.nrm[k].z, 0.0]);
                }
            }
        }
    }
    // A coarse quad is a hole when any LOD0 quad under it is (its corners may be junk heights).
    let is_hole = |i: usize, j: usize| -> bool {
        let Some(h) = &g.hole else { return false };
        (j * s..(j + 1) * s).any(|y| (i * s..(i + 1) * s).any(|x| h[y * g.q + x]))
    };
    let mut idx: Vec<u32> = Vec::with_capacity((n - 1) * (n - 1) * 6 + 4 * n * 12);
    for j in 0..n - 1 {
        for i in 0..n - 1 {
            if is_hole(i, j) {
                continue;
            }
            let a = (j * n + i) as u32;
            let (b, c) = (a + 1, a + n as u32);
            let d = c + 1;
            if g.flip {
                idx.extend([a, c, b, b, c, d]);
            } else {
                idx.extend([a, b, c, b, d, c]);
            }
        }
    }
    // Skirts: each border edge gets a copy of its vertices dropped straight down.
    let depth = skirt_depth(s);
    let edges: [Vec<(usize, usize)>; 4] = [
        (0..n).map(|i| (i, 0)).collect(),
        (0..n).map(|i| (i, n - 1)).collect(),
        (0..n).map(|j| (0, j)).collect(),
        (0..n).map(|j| (n - 1, j)).collect(),
    ];
    for edge in &edges {
        let base = pos.len() as u32;
        for &(i, j) in edge {
            let k = j * n + i;
            let p = pos[k];
            pos.push([p[0], p[1] - depth, p[2]]);
            nrm.push(nrm[k]);
            uv.push(uv[k]);
            morph.push(morph[k]);
            morph_n.push(morph_n[k]);
        }
        for w in 0..edge.len() - 1 {
            let (i0, j0) = edge[w];
            let (i1, j1) = edge[w + 1];
            // Skip the segment if the quad inside it is a hole.
            let (qi, qj) = (i0.min(i1).min(n - 2), j0.min(j1).min(n - 2));
            if is_hole(qi, qj) {
                continue;
            }
            let e0 = (j0 * n + i0) as u32;
            let e1 = (j1 * n + i1) as u32;
            let (d0, d1) = (base + w as u32, base + w as u32 + 1);
            idx.extend([e0, e1, d1, e0, d1, d0, e0, d1, e1, e0, d0, d1]);
        }
    }
    let tris = idx.len() / 3;
    let indices = if pos.len() <= u16::MAX as usize {
        Indices::U16(idx.into_iter().map(|i| i as u16).collect())
    } else {
        Indices::U32(idx)
    };
    let mesh = Mesh::new(PrimitiveTopology::TriangleList, lod_mesh_usage())
        .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, pos)
        .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, nrm)
        .with_inserted_attribute(Mesh::ATTRIBUTE_UV_0, uv)
        .with_inserted_attribute(ATTRIBUTE_MORPH, morph)
        .with_inserted_attribute(ATTRIBUTE_MORPH_NORMAL, morph_n)
        .with_inserted_indices(indices);
    (mesh, tris)
}

/// LOD0 triangles (no skirt) for a trimesh collider.
pub fn collision_trimesh(g: &CompGeom) -> (Vec<Vec3>, Vec<[u32; 3]>) {
    let mut tris = Vec::with_capacity(g.q * g.q * 2);
    for y in 0..g.q {
        for x in 0..g.q {
            if g.hole.as_ref().is_some_and(|h| h[y * g.q + x]) {
                continue;
            }
            let a = (y * g.v + x) as u32;
            let (b, c) = (a + 1, a + g.v as u32);
            let d = c + 1;
            if g.flip {
                tris.extend([[a, c, b], [b, c, d]]);
            } else {
                tris.extend([[a, b, c], [b, d, c]]);
            }
        }
    }
    (g.pos.clone(), tris)
}

// ---------------------------------------------------------------------------
// Layer texture arrays (KTX2 files written by `hlconv landscape`)
// ---------------------------------------------------------------------------

pub(super) struct Ktx {
    pub(super) vk_format: u32,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) levels: Vec<Vec<u8>>,
}

/// One mip of a BC1 / BC3 / BC4 / BC5 or raw RGBA8 cache texture decoded to RGBA8 (the path
/// overlay's swatches, `paths.rs`); `None` for other formats or a missing level.
pub(super) fn decode_mip(k: &Ktx, level: usize) -> Option<hlassets::decode::bcn::Rgba> {
    let data = k.levels.get(level)?;
    let (w, h) = ((k.width >> level).max(1), (k.height >> level).max(1));
    let pf = match k.vk_format {
        131..=134 => "PF_DXT1",
        135..=138 => "PF_DXT5",
        139 | 140 => "PF_BC4",
        141 | 142 => "PF_BC5",
        37 | 43 => "PF_R8G8B8A8",
        _ => return None,
    };
    hlassets::decode::bcn::decode_level(pf, w, h, data)
}

/// The subset of KTX2 hlconv writes: one 2D image, N levels, no supercompression.
pub(super) fn read_ktx2(path: &Path) -> anyhow::Result<Ktx> {
    let b = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    const MAGIC: [u8; 12] = [0xAB, 0x4B, 0x54, 0x58, 0x20, 0x32, 0x30, 0xBB, 0x0D, 0x0A, 0x1A, 0x0A];
    if b.len() < 80 || b[..12] != MAGIC {
        bail!("{}: not a KTX2 file", path.display());
    }
    let u32_at = |o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
    let u64_at = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap_or([0; 8]));
    let (vk_format, width, height) = (u32_at(12), u32_at(20), u32_at(24));
    let (layers, faces, count, scheme) = (u32_at(32), u32_at(36), u32_at(40).max(1), u32_at(44));
    if layers > 1 || faces != 1 || scheme != 0 {
        bail!("{}: unsupported KTX2 layout (layers {layers}, faces {faces}, supercompression {scheme})", path.display());
    }
    let mut levels = Vec::with_capacity(count as usize);
    for i in 0..count as usize {
        let o = 80 + 24 * i;
        let (off, len) = (u64_at(o) as usize, u64_at(o + 8) as usize);
        if off + len > b.len() {
            bail!("{}: level {i} out of range", path.display());
        }
        levels.push(b[off..off + len].to_vec());
    }
    Ok(Ktx { vk_format, width, height, levels })
}

fn texture_format(vk: u32) -> Option<TextureFormat> {
    Some(match vk {
        37 => TextureFormat::Rgba8Unorm,
        43 => TextureFormat::Rgba8UnormSrgb,
        // Every BCn hlconv can pass through (texstream's `vk_format` set). render-26 A: the Hogsmeade
        // terrains' diffuse arrays are BC3 (HL's DXT5) and were rejected, so every component drew
        // the grey placeholder (the "white water-like" ground in sunlight).
        131 | 133 => TextureFormat::Bc1RgbaUnorm,
        132 | 134 => TextureFormat::Bc1RgbaUnormSrgb,
        135 => TextureFormat::Bc2RgbaUnorm,
        136 => TextureFormat::Bc2RgbaUnormSrgb,
        137 => TextureFormat::Bc3RgbaUnorm,
        138 => TextureFormat::Bc3RgbaUnormSrgb,
        139 => TextureFormat::Bc4RUnorm,
        140 => TextureFormat::Bc4RSnorm,
        141 => TextureFormat::Bc5RgUnorm,
        142 => TextureFormat::Bc5RgSnorm,
        143 => TextureFormat::Bc6hRgbUfloat,
        144 => TextureFormat::Bc6hRgbFloat,
        145 => TextureFormat::Bc7RgbaUnorm,
        146 => TextureFormat::Bc7RgbaUnormSrgb,
        _ => return None,
    })
}

fn layer_sampler() -> ImageSampler {
    ImageSampler::Descriptor(ImageSamplerDescriptor {
        address_mode_u: ImageAddressMode::Repeat,
        address_mode_v: ImageAddressMode::Repeat,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        mipmap_filter: ImageFilterMode::Linear,
        anisotropy_clamp: 8,
        ..default()
    })
}

/// 1-layer stand-in (no textures): grey albedo / flat normal.
pub fn placeholder_array(normal: bool) -> Image {
    let px = if normal { [128u8, 128, 255, 255] } else { [110u8, 110, 100, 255] };
    let mut img = Image::new(
        Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
        TextureDimension::D2,
        px.to_vec(),
        if normal { TextureFormat::Rgba8Unorm } else { TextureFormat::Rgba8UnormSrgb },
        RenderAssetUsages::RENDER_WORLD,
    );
    img.texture_view_descriptor = Some(TextureViewDescriptor { dimension: Some(TextureViewDimension::D2Array), ..default() });
    img.sampler = layer_sampler();
    img
}

/// Stacks same-size, same-format KTX2 files into one 2D array (layer-major data).
/// A file that doesn't match the first is replaced by a copy of layer 0 (warned).
fn texture_array(dir: &Path, files: &[String], normal: bool, warnings: &mut Vec<String>) -> (Image, usize, u64) {
    let read: Vec<Option<Ktx>> = files
        .iter()
        .map(|f| match read_ktx2(&dir.join(f)) {
            Ok(k) => Some(k),
            Err(e) => {
                warnings.push(format!("layer texture {f}: {e:#}"));
                None
            }
        })
        .collect();
    // The reference layer: the first readable one; every slot must match it (else it gets its pixels).
    let Some(f0) = read.iter().flatten().next() else {
        return (placeholder_array(normal), 0, 0);
    };
    let mut data = vec![];
    let mut bytes = 0u64;
    for (f, k) in files.iter().zip(&read) {
        let src = match k {
            Some(k) if k.vk_format == f0.vk_format && k.width == f0.width && k.height == f0.height && k.levels.len() == f0.levels.len() => k,
            Some(_) => {
                warnings.push(format!("layer texture {f}: format/size differs from the array's first layer; using that layer instead"));
                f0
            }
            None => f0,
        };
        for l in &src.levels {
            data.extend_from_slice(l);
            bytes += l.len() as u64;
        }
    }
    let layers = files.len();
    let Some(format) = texture_format(f0.vk_format) else {
        warnings.push(format!("layer textures: unsupported vkFormat {}", f0.vk_format));
        return (placeholder_array(normal), 0, 0);
    };
    let mut img = Image::new_uninit(
        Extent3d { width: f0.width, height: f0.height, depth_or_array_layers: layers as u32 },
        TextureDimension::D2,
        format,
        RenderAssetUsages::RENDER_WORLD,
    );
    img.texture_descriptor.mip_level_count = f0.levels.len() as u32;
    img.data = Some(data);
    img.texture_view_descriptor = Some(TextureViewDescriptor { dimension: Some(TextureViewDimension::D2Array), ..default() });
    img.sampler = layer_sampler();
    (img, layers, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RC39 render-151 (Cairn_Dungeon_8): a 32x32 and an 8x8 component in one terrain file both load.
    #[test]
    fn component_grids_come_from_their_own_data() {
        assert_eq!(component_verts(32 * 32 * 2, 32 * 32 * 2), Some(32));
        assert_eq!(component_verts(8 * 8 * 2, 8 * 8 * 2), Some(8));
        assert_eq!(component_verts(8 * 8 * 2, 32 * 32 * 2), None, "heights and normals disagree");
        assert_eq!(component_verts(10, 10), None, "not square");
        assert_eq!(component_verts(2, 2), None, "a single vertex is no grid");
    }

    /// RC32: a blend layer takes two slots (A then B on the same weight channel) while they fit,
    /// its first function alone when only one slot is left, and nothing past the cap.
    #[test]
    fn blend_layers_expand_to_pairs_under_the_cap() {
        let allocs: Vec<(usize, usize, u64)> = (0..5).map(|i| (i, 10 + i, 100 - i as u64)).collect();
        let blend = |l: usize| l == 11 || l == 13;
        let (out, halved) = expand_allocs(&allocs, blend, 24);
        assert_eq!(halved, 0);
        assert_eq!(out.len(), 7);
        assert_eq!(out[1], (1, 11, Part::BlendA));
        assert_eq!(out[2], (1, 11, Part::BlendB));
        assert_eq!(out[3], (2, 12, Part::Single));
        assert_eq!((out[4].2, out[5].2), (Part::BlendA, Part::BlendB));
        // Cap of 4: layer 11 fits as a pair, layer 12 single, layer 13 would need two → one.
        let (out, halved) = expand_allocs(&allocs, blend, 4);
        assert_eq!(out.len(), 4);
        assert_eq!(out[3], (2, 12, Part::Single));
        assert_eq!(halved, 0);
        let (out, halved) = expand_allocs(&allocs, blend, 5);
        assert_eq!(out.len(), 5);
        assert_eq!(out[4], (3, 13, Part::Single));
        assert_eq!(halved, 1);
        // The sidecar's blend fields parse (v4) and are absent from older entries.
        let s: ShadedLayer = serde_json::from_str(r#"{"diffuse":"a.ktx2","blend_b":{"diffuse":"b.ktx2"},"blend_mask":{"texture":"n.ktx2","offset":-0.05}}"#).unwrap();
        let m = s.blend_mask.as_ref().unwrap();
        assert!((m.tile - 0.1).abs() < 1e-6 && m.contrast == 0.0 && (m.offset + 0.05).abs() < 1e-6);
        assert_eq!(s.blend_b.as_ref().unwrap().diffuse.as_deref(), Some("b.ktx2"));
        let old: ShadedLayer = serde_json::from_str(r#"{"diffuse":"a.ktx2"}"#).unwrap();
        assert!(old.blend_b.is_none() && old.blend_mask.is_none());
        // The F_BLEND_* bits are free of the other flags and the wgsl mirrors them.
        assert_eq!(F_BLEND_A & (F_SHADED | F_HEIGHT_BLEND | F_MID | F_FAR | F_IGNORED | F_MID_LOW | F_MASK_UV0 | F_WETNESS), 0);
        assert_eq!(F_BLEND_B, F_BLEND_A << 1);
        let wgsl = include_str!("terrain.wgsl");
        assert!(wgsl.contains(&format!("const LF_BLEND_A: u32 = {F_BLEND_A}u;")) && wgsl.contains(&format!("const LF_BLEND_B: u32 = {F_BLEND_B}u;")));
    }

    /// The kit dirt functions' High/Epic grade reaches the allocation (flag, fraction, tint); other
    /// functions keep their tint; the flag is free and mirrored in the shader.
    #[test]
    fn dirt_functions_take_the_kit_grade() {
        let (d, t) = dirt_adjust("MF_OL_DirtRed_A1").expect("red dirt is graded");
        assert_eq!(d, 0.5);
        assert!(t.x < 0.6 && t.y < t.x && t.z < t.y);
        assert_eq!(dirt_adjust("F_Landscape_DirtPath_Layer1"), Some((0.2, Vec3::ONE)));
        assert!(dirt_adjust("MF_OL_Dirt_A1").is_none() && dirt_adjust("MF_OL_Top_A").is_none());
        let s: ShadedLayer = serde_json::from_str(r#"{"diffuse":"a.ktx2","function":"MF_OL_DirtRed_A1","tint":[1.0,1.0,1.0]}"#).unwrap();
        let mut p = TerrainParams::default();
        let sl = LayerSlots { d: 0, n: NO_TEX, m: NO_TEX, fd: NO_TEX, fn_: NO_TEX, fm: NO_TEX };
        shade_layer(&mut p, 0, &s, sl);
        if dirt_adjust_enabled() {
            assert!(p.layer2[0].w & F_DIRT_ADJUST != 0);
            assert_eq!(p.fades[0].z, 0.5);
            assert!((p.tint[0].x - 0.597_202).abs() < 1e-6 && p.tint[0].w == 1.0);
        }
        let g: ShadedLayer = serde_json::from_str(r#"{"diffuse":"a.ktx2","function":"MF_OL_Top_A"}"#).unwrap();
        shade_layer(&mut p, 1, &g, sl);
        assert_eq!(p.layer2[1].w & F_DIRT_ADJUST, 0);
        assert_eq!(p.tint[1], Vec4::ONE);
        assert_eq!(F_DIRT_ADJUST & (F_SHADED | F_HEIGHT_BLEND | F_MID | F_FAR | F_IGNORED | F_MID_LOW | F_MASK_UV0 | F_WETNESS | F_BLEND_A | F_BLEND_B), 0);
        assert!(include_str!("terrain.wgsl").contains(&format!("const LF_DIRT_ADJUST: u32 = {F_DIRT_ADJUST}u;")));
    }

    /// A q × q component with heights from `h(x, y)` (LOD0 grid, 1 m quads).
    fn geom(q: usize, h: impl Fn(usize, usize) -> f32) -> CompGeom {
        let v = q + 1;
        let mut pos = vec![];
        for y in 0..v {
            for x in 0..v {
                pos.push(Vec3::new(x as f32, h(x, y), y as f32));
            }
        }
        CompGeom {
            name: "t".into(),
            origin: Vec3::ZERO,
            step_x: Vec3::X,
            step_y: Vec3::Z,
            q,
            v,
            nrm: vec![Vec3::Y; v * v],
            pos,
            hole: None,
            flip: false,
            aabb_min: Vec3::ZERO,
            aabb_max: Vec3::ONE,
            vt: vec![],
            vt_w: 1,
            surf: vec![],
            surf_layers: Arc::new(vec![]),
        }
    }

    fn morphs(m: &Mesh) -> Vec<[f32; 4]> {
        match m.attribute(ATTRIBUTE_MORPH) {
            Some(bevy::mesh::VertexAttributeValues::Float32x4(v)) => v.clone(),
            _ => panic!("no morph attribute"),
        }
    }

    /// Geomorph targets: a vertex shared with the coarser LOD doesn't move, a fine-only vertex
    /// moves onto the coarse triangle under it, a plane needs no morph, the last LOD none at all,
    /// and skirt vertices follow their edge vertex.
    #[test]
    fn geomorph_targets_lie_on_the_coarser_lod() {
        // A bump at (1, 1): the stride-2 LOD doesn't have that vertex.
        let g = geom(6, |x, y| if (x, y) == (1, 1) { 3.0 } else { 0.0 });
        let (m, _) = build_lod_morph(&g, 1, Some((2, 90.0)));
        let mo = morphs(&m);
        let n = 7;
        assert_eq!(mo[n + 1], [0.0, -3.0, 0.0, 90.0], "the bump flattens onto the coarse surface");
        assert_eq!(mo[2 * n + 2], [0.0, 0.0, 0.0, 90.0], "a vertex the coarse LOD shares stays");
        // Skirt vertices (after the n×n grid) carry their edge vertex's target.
        assert_eq!(mo.len(), n * n + 4 * n);
        assert!(mo[n * n..].iter().all(|v| v[3] == 90.0));
        // A tilted plane is the same surface at every LOD.
        let g = geom(6, |x, y| 0.5 * x as f32 - 0.25 * y as f32);
        let (m, _) = build_lod_morph(&g, 1, Some((3, 90.0)));
        assert!(morphs(&m).iter().all(|v| v[0].abs() < 1e-5 && v[1].abs() < 1e-5 && v[2].abs() < 1e-5));
        // (2, 1) lies on the stride-2 edge (2, 0)-(2, 2): halfway up to the bump.
        let g = geom(6, |x, y| if (x, y) == (2, 2) { 4.0 } else { 0.0 });
        let (p, _) = coarse_at(&g, 2, 2, 1);
        assert!((p.y - 2.0).abs() < 1e-5, "{p}");
        // The last LOD: no morph.
        let (m, _) = build_lod(&g, 6);
        assert!(morphs(&m).iter().all(|v| *v == [0.0; 4]));
    }

    /// render-26 A: BC3 layer arrays (vkFormat 137) must load, not fall back to the placeholder.
    #[test]
    fn every_bc_format_hlconv_writes_is_accepted() {
        for vk in [131, 132, 133, 134, 135, 136, 137, 138, 139, 140, 141, 142, 143, 144, 145, 146] {
            assert!(texture_format(vk).is_some(), "vkFormat {vk}");
        }
        assert_eq!(texture_format(137), Some(TextureFormat::Bc3RgbaUnorm));
        assert_eq!(texture_format(138), Some(TextureFormat::Bc3RgbaUnormSrgb));
    }

    #[test]
    fn bc1_mean_of_a_flat_block() {
        // colour0 = colour1 = pure red (565: 0xF800), every index 0 → linear (1, 0, 0).
        let block = vec![0x00, 0xF8, 0x00, 0xF8, 0, 0, 0, 0];
        let k = Ktx { vk_format: 134, width: 4, height: 4, levels: vec![block] };
        let m = bc1_mean(&k).expect("mean");
        assert!((m[0] - 1.0).abs() < 1e-4 && m[1].abs() < 1e-4 && m[2].abs() < 1e-4, "{m:?}");
        // The same colour block behind BC3's 8 alpha bytes.
        let mut bc3 = vec![0xFF, 0xFF, 0, 0, 0, 0, 0, 0];
        bc3.extend_from_slice(&[0x00, 0xF8, 0x00, 0xF8, 0, 0, 0, 0]);
        let k = Ktx { vk_format: 138, width: 4, height: 4, levels: vec![bc3] };
        let m = bc1_mean(&k).expect("bc3 mean");
        assert!((m[0] - 1.0).abs() < 1e-4 && m[1].abs() < 1e-4, "{m:?}");
    }

    #[test]
    fn shaded_layer_flags() {
        let mut p = TerrainParams::default();
        let s: ShadedLayer = serde_json::from_value(serde_json::json!({
            "blend": "height", "tile": 0.5, "tile_low": 0.2, "tile_lowest": 0.025, "mid_fade_cm": 2000.0,
            "normal_intensity": 1.0, "height_strength": 1.0, "mid_low": false, "mask_uv0": true,
            "diffuse": "d.ktx2", "far_diffuse": "fd.ktx2"
        }))
        .unwrap();
        shade_layer(&mut p, 0, &s, LayerSlots { d: 0, n: 1, m: 2, fd: 3, fn_: NO_TEX, fm: NO_TEX });
        let f = p.layer2[0].w;
        assert_eq!(f, F_SHADED | F_HEIGHT_BLEND | F_MID | F_FAR | F_MASK_UV0);
        assert!((p.fades[0].x - 20.0).abs() < 1e-4 && (p.fades[0].y - 50.0).abs() < 1e-4);
        assert_eq!(p.layer2[0].x, 3);
    }
}
