//! HL's Overland path ribbons on the ground (render lead v29w). In HL the
//! `BP_OL_[Coast_]VirtualTexturePaths` spline / merged meshes (`MM_OL_[Coast_]VirtualTexturingPaths*`,
//! translucent, `bHasRuntimeVirtualTextureOutput`) are never in the main pass: they paint the
//! landscape's runtime virtual texture, which the landscape and everything blending into it read
//! back. We have no RVT, so the tier loader hands their triangles here (`world/tier.rs`
//! `MatClass::VtPath`) instead of spawning them, and this module rasterises them, HL-style
//! top-down, into one world-space colour + coverage texture the terrain shader composites over
//! its paint layers:
//!
//! - [`PATHS`] `Rgba8UnormSrgb`, toroidal, [`N`]² texels of [`CELL_M`] (a 1 km window): rgb = the
//!   ribbon material's albedo (its 64² cache mip, world-aligned at [`ALBEDO_TILE_M`]), a = HL's
//!   opacity across the ribbon: the master's `Path_Shape_Mask` / `Path_Mask` profile when it has
//!   one, else the single-layer masters' edge fade `(1 - |2u - 1|)^Edge_Opacity_Power`, broken up
//!   by a little world-space noise. uv = world XZ / (N × CELL_M), repeat.
//! - Rebuilt off-thread when the camera has moved [`REBUILD_M`] from the last centre or the set of
//!   resident ribbons changed (rate-limited while tiers spawn). The shader only uses it within
//!   [`FADE_M`] of the camera (well inside the half window minus the rebuild distance), so the
//!   far side of the torus never aliases onto near ground.
//!
//! `OPENHL_VT_PATHS=0` keeps the texture empty (no paths at all); `OPENHL_VT_PATHS=1` draws the
//! ribbons as meshes, as before v29w, and skips this (the tier loader never records them).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bevy::{
    asset::{RenderAssetUsages, uuid_handle},
    image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor},
    math::Affine3A,
    prelude::*,
    render::render_resource::{Extent3d, TextureDimension, TextureFormat},
    tasks::{AsyncComputeTaskPool, Task, block_on, futures_lite::future},
};

use crate::world::tier::Tiers;

/// Path colour + coverage (sRGB).
pub const PATHS: Handle<Image> = uuid_handle!("c4b7e2a1-6d3f-4e58-9a0b-2f7c1d8e5a93");
/// Texel size (m). Must match `terrain.wgsl`'s `PATH_CELL_M`.
pub const CELL_M: f32 = 1.0;
/// Texture side (texels). Must match `terrain.wgsl`'s `PATH_N`.
pub const N: u32 = 1024;
/// Rebuild when the camera is this far (m) from the last build's centre.
const REBUILD_M: f32 = 128.0;
/// The shader fades the overlay out by this distance from the camera (`terrain.wgsl` `PATH_FADE_M`):
/// N × CELL_M / 2 − REBUILD_M = 384 m is where the torus starts to alias.
pub const FADE_M: f32 = 380.0;
/// World-aligned tiling of the ribbon albedo swatch (m).
const ALBEDO_TILE_M: f32 = 4.0;
/// Rebuilds while ribbons are still arriving (tiers spawning) are spaced by this (s).
const SETTLE_S: f32 = 2.0;

/// How the client treats the ribbons: `Overlay` (default), `Meshes` (`OPENHL_VT_PATHS=1`, drawn as
/// translucent meshes as before v29w) or `Off` (`OPENHL_VT_PATHS=0`: neither).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Overlay,
    Meshes,
    Off,
}

pub fn mode() -> Mode {
    static V: std::sync::OnceLock<Mode> = std::sync::OnceLock::new();
    *V.get_or_init(|| match std::env::var("OPENHL_VT_PATHS").as_deref() {
        Ok("1") => Mode::Meshes,
        Ok("0") => Mode::Off,
        _ => Mode::Overlay,
    })
}

/// `OPENHL_PATHS_SIG_ALL=1`: the overlay's rebuild signature counts every tier, ribbons or not (RC34).
fn sig_all_tiers() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_PATHS_SIG_ALL").is_ok_and(|v| v == "1"))
}

/// RC32 (owner, Forbidden Forest: "white snow-like artifacts on the ground"): the overlay followed
/// the highest-`order` active `Camera3d`, which is not the world camera, so it was built around
/// (0, -128) for a whole session and the torus wrapped the castle grounds' light stone paths onto
/// the forest floor 600 m away. Now it follows the world camera (the one with the depth prepass,
/// `ppv::mood::world_camera`) and, when that camera is further from the built centre than the
/// torus can cover, the overlay is blanked until the rebuild lands (a floo / teleport: paths pop
/// in, never alias). `OPENHL_VT_PATHS_FOLLOW=0` = the RC31 pick, no blanking.
pub fn follow_world_camera() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_VT_PATHS_FOLLOW").map_or(true, |v| v != "0"))
}

/// How far (m) the camera may stand from the built centre before the far side of the torus can
/// reach ground inside the shader's fade: N × CELL_M / 2 − FADE_M.
pub fn safe_offset_m() -> f32 {
    N as f32 * CELL_M * 0.5 - FADE_M
}

/// The overlay's camera: the world camera, else the first active one (`(active, has depth
/// prepass, position)` as the mood system reads them). The RC31 rule took the highest order.
pub fn pick_camera(cams: impl IntoIterator<Item = (bool, i32, bool, Vec3)>) -> Option<Vec3> {
    if follow_world_camera() {
        crate::render::ppv::mood::world_camera(cams.into_iter().map(|(a, _, p, t)| (a, p, t)))
    } else {
        cams.into_iter().filter(|(a, ..)| *a).max_by_key(|(_, o, ..)| *o).map(|(.., t)| t)
    }
}

/// One ribbon part as the tier loader hands it over: world-space triangles (XZ) with HL's
/// across-the-path UV (u) per corner, and the material it was placed with.
#[derive(Clone, Debug)]
pub struct Ribbon {
    pub material: String,
    /// `<tier asset root>/materials`: where the material JSON and its texture mips live.
    pub mat_dir: PathBuf,
    /// Triangles: three (x, z, u) corners.
    pub tris: Vec<[Vec3; 3]>,
    pub lo: Vec2,
    pub hi: Vec2,
}

impl Ribbon {
    /// From a Bevy mesh's positions / UV0 / indices under `world` (None: no triangles).
    pub fn from_mesh(material: &str, mat_dir: PathBuf, mesh: &Mesh, world: &Affine3A) -> Option<Ribbon> {
        let pos = mesh.attribute(Mesh::ATTRIBUTE_POSITION)?.as_float3()?;
        // (UV0 may be packed exact halves, `vpack`.)
        let uv: Vec<[f32; 2]> = crate::vpack::read_f2(mesh, Mesh::ATTRIBUTE_UV_0).unwrap_or_else(|| vec![[0.5, 0.0]; pos.len()]);
        let idx: Vec<u32> = match mesh.indices() {
            Some(i) => i.iter().map(|x| x as u32).collect(),
            None => (0..pos.len() as u32).collect(),
        };
        let corner = |i: u32| {
            let p = world.transform_point3(Vec3::from(pos[i as usize]));
            Vec3::new(p.x, p.z, uv.get(i as usize).map_or(0.5, |t| t[0]))
        };
        let mut tris = Vec::with_capacity(idx.len() / 3);
        let (mut lo, mut hi) = (Vec2::MAX, Vec2::MIN);
        for t in idx.chunks_exact(3) {
            if t.iter().any(|&i| i as usize >= pos.len()) {
                continue;
            }
            let c = [corner(t[0]), corner(t[1]), corner(t[2])];
            for v in &c {
                lo = lo.min(v.xy());
                hi = hi.max(v.xy());
            }
            tris.push(c);
        }
        (!tris.is_empty()).then_some(Ribbon { material: material.to_owned(), mat_dir, tris, lo, hi })
    }
}

/// A ribbon material reduced to what the rasteriser needs.
#[derive(Debug)]
pub struct Swatch {
    /// Albedo, sRGB RGB per texel, `size`² (the material's albedo texture's 64² cache mip).
    albedo: Vec<[u8; 3]>,
    size: usize,
    /// Opacity across the path, u = 0..1 (from the mask texture's columns, else the edge fade).
    profile: Vec<f32>,
    /// HL's two-set path colour ([`TwoSet`], `MM_OL_VirtualTexturingPaths_01`); `None` = the
    /// albedo as it is.
    two: Option<TwoSet>,
}

/// `MM_OL_VirtualTexturingPaths_01`'s base colour (kit graph, terrainfog pass): set 1 =
/// `Base_Colour` × lerp(`Path_Tint` (edges), `Path_Tint_Middle`, the middle mask), set 2 =
/// `Base_Colour2` × `Path_Tint2`, blended by `HeightLerp(set 1, set 2, mask + Blend2_Offset,
/// HRO2 height, Blend2_Contrast)`. Before this the overlay took `Base_Colour` alone, untinted:
/// `T_OL_PackedDirtLight_A_D` (mean linear 0.18 / 0.16 / 0.11) where HL paints the path's edges
/// at about half that (`Path_Tint` 0.51 / 0.43 / 0.37) and its middle with the grey river-rock
/// set: the bright beige forest paths (owner, RC45b: "the terrain looks like bright dirt").
#[derive(Debug)]
pub struct TwoSet {
    /// `Base_Colour2`, sRGB per texel, `size2`² (the set-1 albedo's tiling).
    albedo2: Vec<[u8; 3]>,
    size2: usize,
    /// Linear multipliers.
    tint_edge: Vec3,
    tint_mid: Vec3,
    tint2: Vec3,
    /// Per u (the profile's columns): the middle tint's weight and the set-2 weight.
    mid: Vec<f32>,
    set2: Vec<f32>,
}

/// `OPENHL_VT_PATH_TINT=0`: the overlay paints `MM_OL_VirtualTexturingPaths_01` ribbons with
/// `Base_Colour` alone, untinted (RC31-RC45b).
pub fn path_tint_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_VT_PATH_TINT").is_ok_and(|v| v.trim() == "0" || v.trim().eq_ignore_ascii_case("off")))
}

fn srgb_to_lin(c: u8) -> f32 {
    let c = c as f32 / 255.0;
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

fn lin_to_srgb(c: f32) -> u8 {
    let c = c.clamp(0.0, 1.0);
    let s = if c <= 0.003_130_8 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 };
    (s * 255.0).round().clamp(0.0, 255.0) as u8
}

/// UE's `CheapContrast`.
fn cheap_contrast(x: f32, c: f32) -> f32 {
    (-c + x * (1.0 + 2.0 * c)).clamp(0.0, 1.0)
}

/// The set-2 weight of the kit's `HeightLerp` at transition phase `phase` over a height `h`
/// (0..1; the HRO2 height channel's mean, 0.5): `CheapContrast(saturate(lerp(-1, 1, phase) + h), contrast)`.
pub fn height_lerp_alpha(phase: f32, h: f32, contrast: f32) -> f32 {
    cheap_contrast((2.0 * phase - 1.0 + h).clamp(0.0, 1.0), contrast)
}

/// The middle tint's weight for a mask value `p`: `saturate((saturate(p^Path_Focus) + Path_Offset_Middle) × Path_Sharpnes_Middle)`.
pub fn middle_weight(p: f32, focus: f32, offset: f32, sharpness: f32) -> f32 {
    ((p.max(0.0).powf(focus.max(1e-3)).clamp(0.0, 1.0) + offset) * sharpness).clamp(0.0, 1.0)
}

impl TwoSet {
    fn colour(&self, a1: [u8; 3], a2: [u8; 3], u: f32) -> [u8; 3] {
        let at = |v: &[f32]| {
            let n = v.len();
            if n == 0 {
                return 0.0;
            }
            v[((u.clamp(0.0, 1.0) * (n - 1) as f32).round() as usize).min(n - 1)]
        };
        let (m, b) = (at(&self.mid), at(&self.set2));
        let t1 = self.tint_edge.lerp(self.tint_mid, m);
        let mut out = [0u8; 3];
        for ch in 0..3 {
            let c1 = srgb_to_lin(a1[ch]) * t1[ch];
            let c2 = srgb_to_lin(a2[ch]) * self.tint2[ch];
            out[ch] = lin_to_srgb(c1 + (c2 - c1) * b);
        }
        out
    }
}

impl Swatch {
    /// Flat fallback: dirt brown, edge-faded.
    fn fallback(power: f32) -> Swatch {
        Swatch { albedo: vec![[118, 92, 64]], size: 1, profile: edge_profile(power, 64), two: None }
    }

    fn sample(&self, x: f32, z: f32) -> [u8; 3] {
        let n = self.size as f32;
        let fx = ((x / ALBEDO_TILE_M).rem_euclid(1.0) * n) as usize;
        let fz = ((z / ALBEDO_TILE_M).rem_euclid(1.0) * n) as usize;
        self.albedo[fz.min(self.size - 1) * self.size + fx.min(self.size - 1)]
    }

    /// The painted colour at world (x, z) and across-the-path u (sRGB).
    fn colour(&self, x: f32, z: f32, u: f32) -> [u8; 3] {
        let a1 = self.sample(x, z);
        match &self.two {
            None => a1,
            Some(t) if t.size2 == 0 => t.colour(a1, a1, u),
            Some(t) => {
                let n = t.size2 as f32;
                let fx = ((x / ALBEDO_TILE_M).rem_euclid(1.0) * n) as usize;
                let fz = ((z / ALBEDO_TILE_M).rem_euclid(1.0) * n) as usize;
                let a2 = t.albedo2.get(fz.min(t.size2 - 1) * t.size2 + fx.min(t.size2 - 1)).copied().unwrap_or(a1);
                t.colour(a1, a2, u)
            }
        }
    }

    fn opacity(&self, u: f32) -> f32 {
        let n = self.profile.len();
        if n == 0 {
            return 0.0;
        }
        let f = u.clamp(0.0, 1.0) * (n - 1) as f32;
        let (i, t) = (f.floor() as usize, f.fract());
        let a = self.profile[i.min(n - 1)];
        let b = self.profile[(i + 1).min(n - 1)];
        a + (b - a) * t
    }
}

/// `(1 - |2u - 1|)^power`, HL's single-layer masters' `Edge_Opacity_Power` fade.
fn edge_profile(power: f32, n: usize) -> Vec<f32> {
    (0..n).map(|i| (1.0 - (2.0 * i as f32 / (n - 1) as f32 - 1.0).abs()).max(0.0).powf(power)).collect()
}

/// Texture names in a ribbon material JSON, in the order they stand in for the painted albedo.
const ALBEDO_KEYS: [&str; 6] = ["Albedo", "Base_Colour", "Path D", "Mud D", "Diffuse", "Base Color"];
/// ... and for the across-the-path opacity mask.
const MASK_KEYS: [&str; 2] = ["Path_Shape_Mask", "Path_Mask"];

/// Builds a material's swatch from the cache (`<mat_dir>/<name>.json`, the textures' `.ktx2` mips).
pub fn load_swatch(mat_dir: &Path, material: &str) -> Swatch {
    let json: Option<serde_json::Value> = std::fs::read_to_string(mat_dir.join(format!("{material}.json"))).ok().and_then(|t| serde_json::from_str(&t).ok());
    let Some(json) = json else { return Swatch::fallback(1.5) };
    let tex = |keys: &[&str]| -> Option<String> {
        let t = json.get("textures")?.as_object()?;
        keys.iter().find_map(|k| t.get(*k)).and_then(|v| v.get("texture")).and_then(|v| v.as_str()).and_then(|p| p.rsplit('/').next()).map(str::to_owned)
    };
    let power = json.pointer("/scalars/Edge_Opacity_Power/value").and_then(|v| v.as_f64()).map_or(1.5, |v| v.max(0.1) as f32);
    let decode = |name: &str| super::data::read_ktx2(&mat_dir.join(format!("{name}.ktx2"))).ok().and_then(|k| super::data::decode_mip(&k, 0));
    let mut s = Swatch::fallback(power);
    if let Some(img) = tex(&ALBEDO_KEYS).and_then(|n| decode(&n))
        && img.w == img.h
        && img.w > 0
    {
        s.size = img.w as usize;
        s.albedo = img.d.chunks_exact(4).map(|p| [p[0], p[1], p[2]]).collect();
    }
    // The mask's columns (u across the path) averaged along it; a mask that reads nothing (all
    // zero) keeps the edge fade.
    if let Some(img) = tex(&MASK_KEYS).and_then(|n| decode(&n))
        && img.w > 1
        && img.h > 0
    {
        let (w, h) = (img.w as usize, img.h as usize);
        let prof: Vec<f32> = (0..w).map(|x| (0..h).map(|y| img.d[(y * w + x) * 4] as f32 / 255.0).sum::<f32>() / h as f32).collect();
        if prof.iter().any(|&v| v > 0.05) {
            s.profile = prof;
        }
    }
    if path_tint_enabled() {
        s.two = two_set(&json, &s.profile, |n| tex(&[n]).and_then(|t| decode(&t)).filter(|i| i.w == i.h && i.w > 0).map(|i| (i.d.chunks_exact(4).map(|p| [p[0], p[1], p[2]]).collect(), i.w as usize)));
    }
    s
}

/// The master a ribbon material JSON instances (its chain's last entry).
fn master_of(json: &serde_json::Value) -> Option<&str> {
    json.get("chain")?.as_array()?.last()?.get("name")?.as_str()
}

/// [`TwoSet`] for an `MM_OL_VirtualTexturingPaths_01` instance (else `None`): the instance's tints
/// and blend scalars over the master's kit defaults, the weights per u of `profile` (HL's
/// `Path_Shape_Mask` red channel across the path; noise and vertex colour taken at their means).
/// `decode2` loads `Base_Colour2` (sRGB texels, side); without it set 2 is set 1's albedo.
pub fn two_set(json: &serde_json::Value, profile: &[f32], decode2: impl Fn(&str) -> Option<(Vec<[u8; 3]>, usize)>) -> Option<TwoSet> {
    if master_of(json) != Some("MM_OL_VirtualTexturingPaths_01") {
        return None;
    }
    let scalar = |k: &str, d: f32| json.pointer(&format!("/scalars/{k}/value")).and_then(|v| v.as_f64()).map_or(d, |v| v as f32);
    let vector = |k: &str, d: Vec3| {
        json.pointer(&format!("/vectors/{k}/value"))
            .and_then(|v| v.as_array())
            .filter(|a| a.len() >= 3)
            .map_or(d, |a| Vec3::new(a[0].as_f64().unwrap_or(1.0) as f32, a[1].as_f64().unwrap_or(1.0) as f32, a[2].as_f64().unwrap_or(1.0) as f32))
    };
    // Kit defaults (MM_OL_VirtualTexturingPaths_01 parameter expressions).
    let warm = Vec3::new(1.0, 0.843_137_4, 0.717_647_1);
    let (focus, off_mid, sharp) = (scalar("Path_Focus", 1.0), scalar("Path_Offset_Middle", -0.5086), scalar("Path_Sharpnes_Middle", 10.0));
    let (off2, con2) = (scalar("Blend2_Offset", -0.3543), scalar("Blend2_Contrast", 5.0));
    let mid = profile.iter().map(|&p| middle_weight(p, focus, off_mid, sharp)).collect();
    let set2 = profile.iter().map(|&p| height_lerp_alpha(p + off2, 0.5, con2)).collect();
    // No Base_Colour2: empty, set 2 then reads set 1's texel (`Swatch::colour`).
    let (albedo2, size2) = decode2("Base_Colour2").unwrap_or_default();
    Some(TwoSet {
        albedo2,
        size2,
        tint_edge: vector("Path_Tint", Vec3::ONE),
        tint_mid: vector("Path_Tint_Middle", warm),
        tint2: vector("Path_Tint2", warm),
        mid,
        set2,
    })
}

#[derive(Resource, Default)]
pub struct PathState {
    centre: Option<Vec2>,
    signature: u64,
    /// The overlay, its filled texels and (rc90) the swatches the task loaded for the cache.
    task: Option<Task<(Image, usize, Vec<SwatchEntry>)>>,
    built: Option<Vec2>,
    /// The texture holds the empty placeholder (a far jump) until the pending rebuild lands.
    blank: bool,
    last_build: Option<std::time::Instant>,
    /// Per (materials dir, material): the decoded swatch.
    swatches: HashMap<(PathBuf, String), Arc<Swatch>>,
}

/// rc90: a swatch cache entry ((materials dir, material), swatch).
type SwatchEntry = ((PathBuf, String), Arc<Swatch>);
/// rc90: a ribbon to rasterise, its swatch key and the cached swatch (None = the task loads it).
type SwatchWork = ((PathBuf, String), Option<Arc<Swatch>>, Arc<Ribbon>);
/// rc90: the ribbons with their swatches, and the swatches loaded for them.
type Resolved = (Vec<(Arc<Swatch>, Arc<Ribbon>)>, Vec<SwatchEntry>);

/// rc90 perf: `OPENHL_PATHS_SWATCH_ASYNC=0`: new path materials' swatches load on the main thread
/// when a rebuild starts (as before). Default: the rebuild task loads them (`load_swatch` reads and
/// CPU-decodes up to three textures per material: a ~170 ms main-thread frame flying onto the
/// forest-edge paths, rc90 a1).
fn swatch_async() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_PATHS_SWATCH_ASYNC").map_or(true, |v| v.trim() != "0"))
}

/// rc90: the swatch of every ribbon, from `known` or loaded once per key (on whichever thread
/// runs this); returns the work list and the swatches it loaded.
fn resolve_swatches(work: Vec<SwatchWork>, load: impl Fn(&Path, &str) -> Swatch) -> Resolved {
    let mut loaded: HashMap<(PathBuf, String), Arc<Swatch>> = HashMap::new();
    let out = work
        .into_iter()
        .map(|(key, known, r)| {
            let s = known.unwrap_or_else(|| loaded.entry(key.clone()).or_insert_with(|| Arc::new(load(&key.0, &key.1))).clone());
            (s, r)
        })
        .collect();
    (out, loaded.into_iter().collect())
}

fn image(data: Vec<u8>, n: u32) -> Image {
    let mut img = Image::new(Extent3d { width: n, height: n, depth_or_array_layers: 1 }, TextureDimension::D2, data, TextureFormat::Rgba8UnormSrgb, RenderAssetUsages::RENDER_WORLD);
    img.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        address_mode_u: ImageAddressMode::Repeat,
        address_mode_v: ImageAddressMode::Repeat,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        ..default()
    });
    img
}

/// The empty overlay. Full size when the overlay is on (a re-insert under the fixed handle with
/// another size would create a texture the terrain materials never rebind, see vt.rs), 1×1 otherwise.
pub fn placeholder() -> Image {
    let n = if mode() == Mode::Overlay { N } else { 1 };
    image(vec![0; (n * n * 4) as usize], n)
}

pub(super) fn build(app: &mut App) {
    let _ = app.world_mut().resource_mut::<Assets<Image>>().insert(&PATHS, placeholder());
    app.init_resource::<PathState>().add_systems(Update, update.after(super::poll_loads));
}

/// A little world-space breakup of the coverage (0.8..1), HL's `Opacity_Noise` stand-in.
fn noise(tx: i64, tz: i64) -> f32 {
    let mut h = (tx as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (tz as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
    h ^= h >> 29;
    h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h ^= h >> 32;
    0.8 + 0.2 * ((h & 0xffff) as f32 / 65535.0)
}

/// Rasterises every ribbon inside the window around `centre` (texel centres against each
/// triangle, u interpolated for the opacity, albedo from the swatch, "over" composite).
fn rasterise(centre: Vec2, ribbons: Vec<(Arc<Swatch>, Arc<Ribbon>)>) -> (Image, usize) {
    let n = N as usize;
    let mut px = vec![0u8; n * n * 4];
    let half = n as f32 * CELL_M * 0.5;
    let (lo, hi) = (centre - Vec2::splat(half), centre + Vec2::splat(half));
    let mut filled = 0usize;
    for (sw, r) in &ribbons {
        if r.hi.x < lo.x || r.lo.x > hi.x || r.hi.y < lo.y || r.lo.y > hi.y {
            continue;
        }
        for t in &r.tris {
            let (a, b, c) = (t[0], t[1], t[2]);
            let area = (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x);
            if area.abs() < 1e-6 {
                continue;
            }
            let (x0, x1) = (a.x.min(b.x).min(c.x).max(lo.x), a.x.max(b.x).max(c.x).min(hi.x));
            let (z0, z1) = (a.y.min(b.y).min(c.y).max(lo.y), a.y.max(b.y).max(c.y).min(hi.y));
            if x0 > x1 || z0 > z1 {
                continue;
            }
            for tz in (z0 / CELL_M).floor() as i64..=(z1 / CELL_M).floor() as i64 {
                for tx in (x0 / CELL_M).floor() as i64..=(x1 / CELL_M).floor() as i64 {
                    let (cx, cz) = ((tx as f32 + 0.5) * CELL_M, (tz as f32 + 0.5) * CELL_M);
                    // Barycentrics via edge functions (sign-normalised by the area).
                    let w0 = ((b.x - cx) * (c.y - cz) - (b.y - cz) * (c.x - cx)) / area;
                    let w1 = ((c.x - cx) * (a.y - cz) - (c.y - cz) * (a.x - cx)) / area;
                    let w2 = 1.0 - w0 - w1;
                    if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                        continue;
                    }
                    let u = w0 * a.z + w1 * b.z + w2 * c.z;
                    let alpha = (sw.opacity(u) * noise(tx, tz)).clamp(0.0, 1.0);
                    if alpha < 0.01 {
                        continue;
                    }
                    let col = sw.colour(cx, cz, u);
                    let ti = ((tz.rem_euclid(n as i64) as usize) * n + tx.rem_euclid(n as i64) as usize) * 4;
                    let old_a = px[ti + 3] as f32 / 255.0;
                    let out_a = alpha + old_a * (1.0 - alpha);
                    for ch in 0..3 {
                        let old = px[ti + ch] as f32;
                        px[ti + ch] = ((col[ch] as f32 * alpha + old * old_a * (1.0 - alpha)) / out_a).round().clamp(0.0, 255.0) as u8;
                    }
                    if old_a == 0.0 {
                        filled += 1;
                    }
                    px[ti + 3] = (out_a * 255.0).round() as u8;
                }
            }
        }
    }
    (image(px, N), filled)
}

fn update(
    mut st: ResMut<PathState>,
    tiers: Option<Res<Tiers>>,
    cameras: Query<(&Camera, &GlobalTransform, Has<bevy::core_pipeline::prepass::DepthPrepass>), With<Camera3d>>,
    over: Option<Res<crate::world::stream::StreamOverride>>,
    mut images: ResMut<Assets<Image>>,
    time: Res<Time<Real>>,
) {
    if mode() != Mode::Overlay {
        return;
    }
    if let Some(task) = st.task.as_mut() {
        let Some((img, filled, loaded)) = block_on(future::poll_once(task)) else { return };
        st.task = None;
        st.swatches.extend(loaded);
        info!("terrain: path overlay rebuilt around {:?} ({filled} texels)", st.centre.map(|c| (c.x.round(), c.y.round())));
        let _ = images.insert(&PATHS, img);
        st.built = st.centre;
        st.blank = false;
    }
    let Some(tiers) = tiers else { return };
    let active = pick_camera(cameras.iter().map(|(c, t, p)| (c.is_active, c.order as i32, p, t.translation())));
    let focus = over.as_ref().filter(|o| o.covered).and_then(|o| o.focus);
    let Some(cam) = active.or(focus) else { return };
    let here = Vec2::new(cam.x, cam.z);
    // A jump beyond the torus' safe window while the rebuild is pending: blank rather than alias.
    if follow_world_camera()
        && !st.blank
        && st.built.is_some_and(|b| b.distance(here) > safe_offset_m())
    {
        let _ = images.insert(&PATHS, placeholder());
        st.blank = true;
        info!("terrain: path overlay blanked ({:.0} m from its centre) until the rebuild lands", st.built.map_or(0.0, |b| b.distance(here)));
    }
    // RC35 (rc34-frames.md): only tiers that carry ribbons count; any tier load / unload used
    // to re-signature, so the overlay rebuilt (and re-uploaded 4 MiB) about every 2 s in flight.
    // `OPENHL_PATHS_SIG_ALL=1`: every tier counts (RC34, A/B).
    let all = sig_all_tiers();
    let signature = tiers.iter().filter(|t| all || !t.ribbons.is_empty()).fold(0u64, |s, t| s.wrapping_mul(1_000_003).wrapping_add(t.id.0 as u64 * 65_537 + t.ribbons.len() as u64 + 1));
    let moved = st.centre.is_none_or(|c| c.distance(here) > REBUILD_M);
    if !moved && signature == st.signature {
        return;
    }
    // Ribbons arrive part by part while tiers spawn: coalesce those rebuilds.
    if !moved && st.last_build.is_some_and(|t| t.elapsed().as_secs_f32() < SETTLE_S) {
        return;
    }
    let centre = if moved { (here / REBUILD_M).round() * REBUILD_M } else { st.centre.unwrap_or(here) };
    st.centre = Some(centre);
    st.signature = signature;
    st.last_build = Some(std::time::Instant::now());
    let _ = time;
    let half = N as f32 * CELL_M * 0.5 + 1.0;
    let mut work: Vec<SwatchWork> = vec![];
    for t in tiers.iter() {
        for r in &t.ribbons {
            if r.hi.x < centre.x - half || r.lo.x > centre.x + half || r.hi.y < centre.y - half || r.lo.y > centre.y + half {
                continue;
            }
            let key = (r.mat_dir.clone(), r.material.clone());
            let sw = if swatch_async() { st.swatches.get(&key).cloned() } else { Some(st.swatches.entry(key.clone()).or_insert_with(|| Arc::new(load_swatch(&r.mat_dir, &r.material))).clone()) };
            work.push((key, sw, r.clone()));
        }
    }
    st.task = Some(AsyncComputeTaskPool::get().spawn(async move {
        let (work, loaded) = resolve_swatches(work, load_swatch);
        let (img, filled) = rasterise(centre, work);
        (img, filled, loaded)
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ribbon(material: &str, tris: Vec<[Vec3; 3]>) -> Arc<Ribbon> {
        let (mut lo, mut hi) = (Vec2::MAX, Vec2::MIN);
        for t in &tris {
            for v in t {
                lo = lo.min(v.xy());
                hi = hi.max(v.xy());
            }
        }
        Arc::new(Ribbon { material: material.into(), mat_dir: PathBuf::new(), tris, lo, hi })
    }

    /// rc90: the rebuild task loads each missing swatch once, keeps cached ones, and hands back
    /// what it loaded for the cache.
    #[test]
    fn task_loads_missing_swatches_once() {
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let load = |_: &Path, m: &str| {
            calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Swatch::fallback(if m == "a" { 1.0 } else { 2.0 })
        };
        let k = |m: &str| (PathBuf::new(), m.to_string());
        let cached = Arc::new(Swatch::fallback(9.0));
        let work = vec![(k("a"), None, ribbon("a", vec![])), (k("a"), None, ribbon("a", vec![])), (k("b"), Some(cached.clone()), ribbon("b", vec![]))];
        let (out, loaded) = resolve_swatches(work, load);
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert_eq!(out.len(), 3);
        assert!(Arc::ptr_eq(&out[0].0, &out[1].0) && Arc::ptr_eq(&out[2].0, &cached));
        assert_eq!(loaded.iter().map(|(k, _)| k.1.as_str()).collect::<Vec<_>>(), vec!["a"]);
    }

    /// A 4 m wide strip (u across) covers its texels with the edge fade: opaque in the middle,
    /// faded at the edges, nothing outside.
    #[test]
    fn strip_rasterises_with_an_edge_fade() {
        let sw = Arc::new(Swatch::fallback(1.5));
        // x 10..30, z 100..104; u = 0 at z 100, 1 at z 104.
        let quad = vec![
            [Vec3::new(10.0, 100.0, 0.0), Vec3::new(30.0, 100.0, 0.0), Vec3::new(30.0, 104.0, 1.0)],
            [Vec3::new(10.0, 100.0, 0.0), Vec3::new(30.0, 104.0, 1.0), Vec3::new(10.0, 104.0, 1.0)],
        ];
        let (img, filled) = rasterise(Vec2::ZERO, vec![(sw, ribbon("MI_OL_Coast_VirtualTexturingPaths_Mud_02", quad))]);
        assert!(filled >= 70 && filled <= 90, "{filled}");
        let n = N as usize;
        let at = |x: i64, z: i64| {
            let ti = ((z.rem_euclid(n as i64) as usize) * n + x.rem_euclid(n as i64) as usize) * 4;
            img.data.as_ref().expect("cpu data")[ti + 3]
        };
        // Texel centres at u 0.375 / 0.625: (0.75)^1.5 = 0.65 × the 0.8..1 noise = 133..166.
        assert!(at(20, 101) > 120 && at(20, 102) > 120, "middle {} {}", at(20, 101), at(20, 102));
        assert!(at(20, 100) < at(20, 101) && at(20, 103) < at(20, 102), "edges fade");
        assert_eq!(at(20, 99), 0);
        assert_eq!(at(20, 105), 0);
        assert_eq!(at(5, 102), 0);
    }

    /// A Bevy mesh (positions, UV0, indices) under a transform becomes world-space XZ triangles
    /// carrying the across-the-path u; degenerate index triples are dropped.
    #[test]
    fn ribbon_from_mesh_carries_world_xz_and_u() {
        use bevy::asset::RenderAssetUsages;
        use bevy::mesh::{Indices, PrimitiveTopology};
        let mut m = Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::default());
        m.insert_attribute(Mesh::ATTRIBUTE_POSITION, vec![[0.0, 0.0, 0.0], [5.0, 0.0, 0.0], [5.0, 0.0, 2.0], [0.0, 0.0, 2.0]]);
        m.insert_attribute(Mesh::ATTRIBUTE_UV_0, vec![[1.0, 0.0], [1.0, 1.0], [0.0, 1.0], [0.0, 0.0]]);
        m.insert_indices(Indices::U32(vec![0, 1, 2, 0, 2, 3, 0, 1, 9]));
        let world = Affine3A::from_translation(Vec3::new(100.0, 7.0, -50.0));
        let r = Ribbon::from_mesh("MI_Path", PathBuf::from("mats"), &m, &world).expect("ribbon");
        assert_eq!(r.tris.len(), 2);
        assert_eq!(r.tris[0][0], Vec3::new(100.0, -50.0, 1.0));
        assert_eq!(r.tris[0][2], Vec3::new(105.0, -48.0, 0.0));
        assert_eq!((r.lo, r.hi), (Vec2::new(100.0, -50.0), Vec2::new(105.0, -48.0)));
        assert_eq!(r.material, "MI_Path");
    }

    /// The shader's fade distance stays inside the half window minus the rebuild distance (the
    /// torus aliases beyond it), and matches terrain.wgsl's constants.
    #[test]
    fn fade_stays_inside_the_window() {
        assert!(FADE_M <= N as f32 * CELL_M * 0.5 - REBUILD_M);
        let wgsl = include_str!("terrain.wgsl");
        assert!(wgsl.contains(&format!("const PATH_FADE_M: f32 = {FADE_M:.1};")) && wgsl.contains(&format!("const PATH_N: f32 = {N}.0;")) && wgsl.contains(&format!("const PATH_CELL_M: f32 = {CELL_M:.1};")));
    }

    #[test]
    fn edge_profile_is_symmetric_and_peaks_in_the_middle() {
        let p = edge_profile(1.5, 65);
        assert_eq!(p[0], 0.0);
        assert!((p[32] - 1.0).abs() < 1e-6);
        assert!((p[10] - p[54]).abs() < 1e-6);
        let sw = Swatch::fallback(1.5);
        assert!(sw.opacity(0.5) > sw.opacity(0.25) && sw.opacity(0.25) > sw.opacity(0.0));
    }

    /// terrainfog pass: `MM_OL_VirtualTexturingPaths_01` ribbons (the forest's Wide / Narrow paths)
    /// take HL's tints and grey second set: the edges at `Path_Tint` (about half the light packed
    /// dirt), the middle the river-rock set, and other masters keep their albedo untouched.
    #[test]
    fn two_set_paths_take_hl_tints() {
        let json = serde_json::json!({
            "chain": [{"name": "MI_OL_VirtualTexturingPath_Wide_01"}, {"name": "MM_OL_VirtualTexturingPaths_01"}],
            "scalars": {"Blend2_Offset": {"value": -0.156}, "Blend2_Contrast": {"value": 5.0}, "Path_Focus": {"value": 0.835}, "Path_Offset_Middle": {"value": -0.477}},
            "vectors": {"Path_Tint": {"value": [0.5098, 0.4314, 0.3686, 1.0]}, "Path_Tint2": {"value": [1.0, 0.8431, 0.7176, 1.0]}, "Path_Tint_Middle": {"value": [1.0, 0.8431, 0.7176, 1.0]}}
        });
        // Mask: 0 at the edges, 1 in the middle.
        let profile: Vec<f32> = (0..65).map(|i| 1.0 - (2.0 * i as f32 / 64.0 - 1.0).abs()).collect();
        let grey = [110u8, 112, 100];
        let t = two_set(&json, &profile, |n| (n == "Base_Colour2").then(|| (vec![grey], 1))).expect("two-set master");
        let dirt = [118u8, 112, 94];
        let edge = t.colour(dirt, grey, 0.0);
        let middle = t.colour(dirt, grey, 0.5);
        // Edge: set 1 × Path_Tint (darker than the raw albedo in every channel).
        for ch in 0..3 {
            assert!(edge[ch] < dirt[ch], "edge {edge:?} vs {dirt:?}");
        }
        assert!((srgb_to_lin(edge[0]) - srgb_to_lin(dirt[0]) * 0.5098).abs() < 0.01, "{edge:?}");
        // Middle: the second (grey) set × Path_Tint2.
        assert!((srgb_to_lin(middle[2]) - srgb_to_lin(grey[2]) * 0.7176).abs() < 0.01, "{middle:?}");
        assert!(t.set2[32] > 0.99 && t.set2[0] < 0.01 && t.mid[32] > 0.99 && t.mid[0] < 0.01);
        // Another master: no two-set colour.
        let simple = serde_json::json!({"chain": [{"name": "MI_OL_Forest_VirtualTexturing_Path_01"}, {"name": "MM_OL_Coast_VirtualTexturingPathsSimple_01"}]});
        assert!(two_set(&simple, &profile, |_| None).is_none());
        // Kit pieces.
        assert!((height_lerp_alpha(0.5, 0.5, 0.0) - 0.5).abs() < 1e-6);
        assert_eq!(height_lerp_alpha(0.0, 0.5, 5.0), 0.0);
        assert!((middle_weight(1.0, 1.0, -0.5, 10.0) - 1.0).abs() < 1e-6 && middle_weight(0.3, 1.0, -0.5, 10.0) == 0.0);
        for c in [0u8, 1, 54, 128, 200, 255] {
            assert_eq!(lin_to_srgb(srgb_to_lin(c)), c);
        }
    }

    /// RC32: the overlay follows the world camera (depth prepass), not the highest-order active
    /// camera (the RC31 pick: the HL map camera at a fixed spot, so the torus aliased castle paths
    /// onto the forest floor).
    #[test]
    fn overlay_follows_the_world_camera() {
        let world = Vec3::new(-92.0, -44.0, -737.0);
        let fixed = Vec3::new(0.0, 300.0, -128.0);
        // (active, order, prepass, position): a fixed active camera first, the world camera after.
        let cams = [(true, 5, false, fixed), (true, 0, true, world), (false, 9, true, Vec3::ZERO)];
        if follow_world_camera() {
            assert_eq!(pick_camera(cams), Some(world));
            // No prepass camera at all: the first active one.
            assert_eq!(pick_camera([(true, 5, false, fixed), (true, 0, false, world)]), Some(fixed));
        } else {
            assert_eq!(pick_camera(cams), Some(fixed));
        }
        assert_eq!(pick_camera([(false, 0, true, world)]), None);
        // The blanking threshold sits inside the half window and past the rebuild distance.
        assert!(safe_offset_m() >= REBUILD_M && safe_offset_m() < N as f32 * CELL_M * 0.5, "{}", safe_offset_m());
    }

    /// Startup-conflict rule: `update` initialises in a bare World.
    #[test]
    fn update_runs_in_a_world() {
        use bevy::ecs::system::RunSystemOnce;
        let mut world = World::new();
        world.init_resource::<PathState>();
        world.init_resource::<Assets<Image>>();
        world.init_resource::<Time<Real>>();
        world.run_system_once(update).expect("paths update params valid");
    }
}
