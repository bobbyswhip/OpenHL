//! HL's sky art direction on top of the physical atmosphere (gaps-world G3): the authored
//! horizon-to-zenith tint and the high-altitude (cirrocumulus) cloud layer. Overland only: both
//! draw on sky pixels (depth at the far plane), so interiors and dungeons never see them.
//!
//! **Horizon-to-zenith tint.** `DA_LightingDefaults_Overland` `SkyAtmosphereParameters.ArtDirection.
//! HorizonToZenithColorationTexture` = `/DayNight/LightRig/SkyAtmosphere/T_SkyStmosphere_HorizonToZenith_HDR`
//! (256x128 `PF_BC6H`, `TC_HDR_Compressed`, clamp). The day rig `DA_DayLightRig_Overland` drives it with
//! two sun-altitude curves: `SkyAtmosphere_HorizonToZenithColorationU` (`C_SunAltitude_HorizonToZenithU`:
//! -30° 0, -12° 0.5, 5° 1: the texture's U is the time of day) and `..._HorizonToZenithColorationIntensity`
//! (`C_SunAltitude_HorizonToZenith_Intensity`: -20° 0, -6° 13, 0° 50). The texture is decoded on the CPU
//! by the pure-Rust BC6H decoder (`hlassets::decode::bc6h`, via `hlassets::export::texture::decode_hdr`)
//! and uploaded as `Rgba16Float`. V runs horizon (top row, v = 0) to zenith (last row, v = 1) over the
//! view elevation 0..90°. It is applied as a multiplicative relative colour on the sky luminance the
//! atmosphere pass wrote ([`tint_of`]): a far dome with multiply blending, sorted before every other
//! transparent.
//!
//! **High-altitude layer.** The level's `VolumetricCloudsComponent` and every weather row of
//! `D_VolumetricCloudsPresets` carry `HighAltitude` = { Chance, Focus, Intensity, ChannelPackedTexture
//! `T_HA_Cirrocumulus_MSK` (2048² DXT1 mask), TextureScale 600000 cm (one tile = 6 km), ChannelMask }, and
//! the weather sequences scroll it with `HighAltitudeSpeed` (calm (-0.5, 0.25), windy/snow x2..3). The
//! per-weather values are [`high_altitude`] (read from the install, [V]). Drawn as a thin sheet at
//! [`CIRRUS_ALTITUDE`] [I: the plugin's altitude is native code], lit like our cumulus slab (sun x phase
//! + sky ambient, HL `OutputBlend`), faded toward the horizon.
//!
//! Escapes (docs/properties/env-escapes.md): `OPENHL_SKY_TINT=0` (no horizon-to-zenith tint),
//! `OPENHL_CIRRUS=0` (no high-altitude layer).

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use bevy::{
    asset::{RenderAssetUsages, uuid_handle},
    image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor},
    mesh::MeshVertexBufferLayoutRef,
    pbr::{MaterialPipeline, MaterialPipelineKey},
    prelude::*,
    reflect::TypePath,
    render::render_resource::{AsBindGroup, Extent3d, RenderPipelineDescriptor, ShaderType, SpecializedMeshPipelineError, TextureDimension, TextureFormat},
    shader::ShaderRef,
};
use shared::weather::WeatherKind;

use super::{RenderSettings, SceneSky};
use crate::daynight::curves::{Curve, Interp, Key};

const TINT_SHADER: Handle<Shader> = uuid_handle!("6b0e3a51-2f4c-4f0e-9d7b-1c3a8e5f7d21");
const CIRRUS_SHADER: Handle<Shader> = uuid_handle!("a4d2c9e7-5b18-4c3f-8e61-0f7b2d9c4a83");

pub const DATA_FILE: &str = "skyart.bin";
const MAGIC: &[u8; 8] = b"OHSKYAR1";

const H2Z_TEX: &str = "/DayNight/LightRig/SkyAtmosphere/T_SkyStmosphere_HorizonToZenith_HDR";
const H2Z_U_CURVE: &str = "/DayNight/LightRig/SkyAtmosphere/C_SunAltitude_HorizonToZenithU";
const H2Z_I_CURVE: &str = "/DayNight/LightRig/SkyAtmosphere/C_SunAltitude_HorizonToZenith_Intensity";
const CIRRUS_TEX: &str = "/AvaRenderTech/VolumetricClouds/HighAltitudeTextures/T_HA_Cirrocumulus_MSK";

/// Dome radii (m): beyond any terrain, inside the infinite reverse-Z far plane.
const TINT_RADIUS: f32 = 500_000.0;
const CIRRUS_RADIUS: f32 = 400_000.0;
/// The high-altitude sheet's height above the level origin (m) [I].
pub const CIRRUS_ALTITUDE: f32 = 6_000.0;
/// HL `HighAltitude.TextureScale` 600000 cm.
pub const CIRRUS_TILE: f32 = 6_000.0;
/// Largest cirrus mask kept (the top 2048² mip is optional in the install; 1024² is plenty at 6 km).
const CIRRUS_MAX: u32 = 1024;

pub fn tint_enabled() -> bool {
    !std::env::var("OPENHL_SKY_TINT").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off"))
}

pub fn cirrus_enabled() -> bool {
    !std::env::var("OPENHL_CIRRUS").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off"))
}

// ---------------------------------------------------------------------------
// Data
// ---------------------------------------------------------------------------

/// What we read from the install (cached as [`DATA_FILE`] in `<cache>/look`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SkyArtData {
    /// Horizon-to-zenith texture, linear RGB, row-major (row 0 = top).
    pub h2z_w: u32,
    pub h2z_h: u32,
    pub h2z: Vec<[f32; 3]>,
    /// Sun altitude (deg) → U, and → intensity.
    pub u_curve: Curve,
    pub i_curve: Curve,
    /// Cirrus mask, `n`², R and G (HL's ChannelMask uses R, G and sometimes B), plus B.
    pub cirrus_n: u32,
    pub cirrus: Vec<[u8; 3]>,
}

impl SkyArtData {
    /// Bilinear sample of the H2Z texture at (u, v) in 0..1 (clamped).
    pub fn h2z_at(&self, u: f32, v: f32) -> [f32; 3] {
        let (w, h) = (self.h2z_w as usize, self.h2z_h as usize);
        if w == 0 || h == 0 || self.h2z.len() < w * h {
            return [1.0; 3];
        }
        let x = (u.clamp(0.0, 1.0) * w as f32 - 0.5).clamp(0.0, (w - 1) as f32);
        let y = (v.clamp(0.0, 1.0) * h as f32 - 0.5).clamp(0.0, (h - 1) as f32);
        let (x0, y0) = (x.floor() as usize, y.floor() as usize);
        let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let p = |xx: usize, yy: usize| self.h2z[yy * w + xx];
        let mut o = [0.0; 3];
        for (c, oc) in o.iter_mut().enumerate() {
            let a = p(x0, y0)[c] * (1.0 - fx) + p(x1, y0)[c] * fx;
            let b = p(x0, y1)[c] * (1.0 - fx) + p(x1, y1)[c] * fx;
            *oc = a * (1.0 - fy) + b * fy;
        }
        o
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(64 + self.h2z.len() * 12 + self.cirrus.len() * 3);
        b.extend_from_slice(MAGIC);
        let u32le = |b: &mut Vec<u8>, v: u32| b.extend_from_slice(&v.to_le_bytes());
        let f32le = |b: &mut Vec<u8>, v: f32| b.extend_from_slice(&v.to_le_bytes());
        u32le(&mut b, self.h2z_w);
        u32le(&mut b, self.h2z_h);
        for px in &self.h2z {
            for c in px {
                f32le(&mut b, *c);
            }
        }
        for curve in [&self.u_curve, &self.i_curve] {
            u32le(&mut b, curve.keys.len() as u32);
            for k in &curve.keys {
                for v in [k.0, k.1, k.2, k.3] {
                    f32le(&mut b, v);
                }
                b.push(match k.4 {
                    Interp::Cubic => 0,
                    Interp::Linear => 1,
                    Interp::Constant => 2,
                });
            }
        }
        u32le(&mut b, self.cirrus_n);
        for px in &self.cirrus {
            b.extend_from_slice(px);
        }
        b
    }

    pub fn from_bytes(b: &[u8]) -> Option<SkyArtData> {
        let mut at = 0usize;
        let mut take = |n: usize| -> Option<&[u8]> {
            let s = b.get(at..at + n)?;
            at += n;
            Some(s)
        };
        if take(8)? != MAGIC {
            return None;
        }
        let mut d = SkyArtData::default();
        let u = |s: &[u8]| u32::from_le_bytes([s[0], s[1], s[2], s[3]]);
        let f = |s: &[u8]| f32::from_le_bytes([s[0], s[1], s[2], s[3]]);
        d.h2z_w = u(take(4)?);
        d.h2z_h = u(take(4)?);
        let n = (d.h2z_w as usize).checked_mul(d.h2z_h as usize)?;
        if n > 4096 * 4096 {
            return None;
        }
        let px = take(n * 12)?;
        d.h2z = px.chunks_exact(12).map(|c| [f(&c[0..4]), f(&c[4..8]), f(&c[8..12])]).collect();
        for which in 0..2 {
            let k = u(take(4)?) as usize;
            if k > 256 {
                return None;
            }
            let mut keys = Vec::with_capacity(k);
            for _ in 0..k {
                let s = take(17)?;
                let interp = match s[16] {
                    1 => Interp::Linear,
                    2 => Interp::Constant,
                    _ => Interp::Cubic,
                };
                keys.push(Key(f(&s[0..4]), f(&s[4..8]), f(&s[8..12]), f(&s[12..16]), interp));
            }
            let c = Curve { asset: if which == 0 { H2Z_U_CURVE } else { H2Z_I_CURVE }.to_owned(), keys };
            if which == 0 {
                d.u_curve = c;
            } else {
                d.i_curve = c;
            }
        }
        d.cirrus_n = u(take(4)?);
        let m = (d.cirrus_n as usize).checked_mul(d.cirrus_n as usize)?;
        if d.cirrus_n > 4096 {
            return None;
        }
        d.cirrus = take(m * 3)?.chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect();
        Some(d)
    }

    /// Summary for logs: the tint at the horizon and the zenith at noon (U 1, intensity 50).
    pub fn describe(&self) -> String {
        let (hz, zn) = (self.h2z_at(1.0, 1.0), self.h2z_at(1.0, 0.0));
        format!(
            "H2Z {}x{} (noon horizon {:.4},{:.4},{:.4} zenith {:.4},{:.4},{:.4}), U/intensity curves {}/{} keys, cirrus {}²",
            self.h2z_w,
            self.h2z_h,
            hz[0],
            hz[1],
            hz[2],
            zn[0],
            zn[1],
            zn[2],
            self.u_curve.keys.len(),
            self.i_curve.keys.len(),
            self.cirrus_n
        )
    }
}

/// The newest `<cache>/<build>/look/skyart.bin`.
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

pub fn load_cached() -> Option<SkyArtData> {
    SkyArtData::from_bytes(&std::fs::read(find_cached()?).ok()?)
}

#[cfg(not(target_arch = "wasm32"))]
pub mod extract {
    use anyhow::{Context, Result};
    use hlassets::{locate, provider::Provider};

    use super::*;

    /// Reads the textures and curves from the install (pure Rust: BC6H / DXT1 block decoders).
    pub fn extract(p: &Provider) -> Result<SkyArtData> {
        let t = hlassets::decode::texture::decode(p, H2Z_TEX).context(H2Z_TEX)?;
        let (h2z_w, h2z_h, h2z) = hlassets::export::texture::decode_hdr(&t).context(H2Z_TEX)?;
        let curve = |pkg: &str| -> Result<Curve> {
            let o = crate::daynight::extract::main_object(p, pkg)?;
            Ok(Curve { asset: pkg.to_owned(), keys: crate::daynight::extract::curve_keys(&o.props) })
        };
        let u_curve = curve(H2Z_U_CURVE)?;
        let i_curve = curve(H2Z_I_CURVE)?;
        let c = hlassets::decode::texture::decode(p, CIRRUS_TEX).context(CIRRUS_TEX)?;
        let (cw, ch, px) = hlassets::export::texture::decode_hdr(&c).context(CIRRUS_TEX)?;
        anyhow::ensure!(cw == ch && cw > 0, "{CIRRUS_TEX}: {cw}x{ch} is not square");
        let mut n = cw;
        let mut img: Vec<[f32; 3]> = px;
        while n > CIRRUS_MAX {
            img = downsample(&img, n);
            n /= 2;
        }
        let cirrus = img.iter().map(|p| [q8(p[0]), q8(p[1]), q8(p[2])]).collect();
        Ok(SkyArtData { h2z_w, h2z_h, h2z, u_curve, i_curve, cirrus_n: n, cirrus })
    }

    fn q8(v: f32) -> u8 {
        (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
    }

    /// Opens the install, extracts and writes [`DATA_FILE`]; returns its path and the data.
    pub fn run() -> Result<(PathBuf, SkyArtData)> {
        let install = locate::find_install()?;
        let p = crate::world::direct::shared_provider()?; // one provider for every first-run extractor (one install index, one bounded header cache)
        let d = extract(&p)?;
        let dir = locate::cache_dir(&install.build_id)?.join("look");
        std::fs::create_dir_all(&dir)?;
        let f = dir.join(DATA_FILE);
        std::fs::write(&f, d.to_bytes())?;
        Ok((f, d))
    }
}

/// 2x2 box filter of an `n`² image.
fn downsample(img: &[[f32; 3]], n: u32) -> Vec<[f32; 3]> {
    let (n, h) = (n as usize, (n / 2).max(1) as usize);
    let mut out = vec![[0.0; 3]; h * h];
    for y in 0..h {
        for x in 0..h {
            let mut s = [0.0; 3];
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let p = img[((2 * y + dy).min(n - 1)) * n + (2 * x + dx).min(n - 1)];
                for c in 0..3 {
                    s[c] += p[c] * 0.25;
                }
            }
            out[y * h + x] = s;
        }
    }
    out
}

// ---------------------------------------------------------------------------
// HL parameters
// ---------------------------------------------------------------------------

/// The tint factor for a view elevation (deg) at a sun altitude (deg). HL's texel at
/// (U(sun), V(elevation)) (`ArtDirection` coloration; row 0 = horizon: brightest and warm at dusk,
/// the last row = zenith: darkest, deepest blue [V from the texels]) weighted by the intensity
/// curve (0 below -20°, full at 0° and above). Used as a *relative colour* ([`relative_tint`]): each
/// texel's chromaticity against its column's mean, so the physical sky keeps its luminance, its
/// exposure and its average hue, and takes HL's authored horizon-to-zenith colour shift (warmer,
/// whiter horizon; deeper zenith; the dusk column's warm horizon band) [I: HL's native shader may
/// apply it differently]. Below -20° it is 1.
pub fn tint_of(d: &SkyArtData, sun_alt: f32, elev_deg: f32) -> [f32; 3] {
    let u = d.u_curve.eval(sun_alt);
    let k = tint_weight(d, sun_alt);
    let c = relative_at(d, u, elev_v(elev_deg));
    let mut o = [1.0; 3];
    for ch in 0..3 {
        o[ch] = 1.0 + (c[ch] - 1.0) * k;
    }
    o
}

/// View elevation (deg) → V (0 horizon .. 1 zenith).
pub fn elev_v(elev_deg: f32) -> f32 {
    elev_deg.clamp(0.0, 90.0) / 90.0
}

/// The intensity curve as a 0..1 weight × [`tint_strength`].
pub fn tint_weight(d: &SkyArtData, sun_alt: f32) -> f32 {
    (d.i_curve.eval(sun_alt).max(0.0) / H2Z_FULL_INTENSITY).clamp(0.0, 1.0) * tint_strength()
}

/// HL's intensity curve's day value (`C_SunAltitude_HorizonToZenith_Intensity` at 0° and above).
pub const H2Z_FULL_INTENSITY: f32 = 50.0;

fn lum(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

/// The whole texture as relative tints: per texel `chroma(c) / chroma(column mean)` (chroma = colour
/// over its luminance), so a column averages to white; black texels / columns give 1.
pub fn relative_tint(d: &SkyArtData) -> Vec<[f32; 3]> {
    let (w, h) = (d.h2z_w as usize, d.h2z_h as usize);
    let mut out = vec![[1.0f32; 3]; w * h];
    if d.h2z.len() < w * h {
        return out;
    }
    for x in 0..w {
        let mut m = [0.0f32; 3];
        for y in 0..h {
            for (c, mc) in m.iter_mut().enumerate() {
                *mc += d.h2z[y * w + x][c] / h as f32;
            }
        }
        let ml = lum(m);
        if ml <= 1e-6 {
            continue;
        }
        for y in 0..h {
            let c = d.h2z[y * w + x];
            let l = lum(c);
            if l <= 1e-6 {
                continue;
            }
            for ch in 0..3 {
                let mean_chroma = (m[ch] / ml).max(1e-4);
                out[y * w + x][ch] = (c[ch] / l) / mean_chroma;
            }
        }
    }
    out
}

/// [`relative_tint`] sampled bilinearly at (u, v).
fn relative_at(d: &SkyArtData, u: f32, v: f32) -> [f32; 3] {
    let r = SkyArtData { h2z: relative_tint(d), ..d.clone() };
    r.h2z_at(u, v)
}

/// `OPENHL_SKY_TINT_STRENGTH` (0..2, default 1 = HL's tint) for A/B.
pub fn tint_strength() -> f32 {
    super::sky::dev_f("OPENHL_SKY_TINT_STRENGTH").unwrap_or(1.0).clamp(0.0, 2.0)
}

/// HL `D_VolumetricCloudsPresets` `HighAltitude` for a weather (the row its sequence selects):
/// (Chance, Intensity, ChannelMask). Read from the install [V]: `CLO_Cumulus_MidOvercast` 0.5 (1,1,0);
/// `HeavyOvercast` 1.009925 (1,1,0); `LightRain` 0.513955 (1,1,0); `Misty` 1.0 (3,1,1); `Stormy`
/// 0.999942 (6,1,1) (also winter's `WEA_SnowLight_01_SR`); Clear (no cloud action) keeps the level's
/// component, 1.009925 (1,1,0). `StormyLarge` (Intensity 4) is unused by the rotation.
pub fn high_altitude(kind: WeatherKind, season: u8) -> (f32, f32, [f32; 3]) {
    let mid = (0.5, 1.0, [1.0, 1.0, 0.0]);
    let heavy = (1.009925, 1.0, [1.0, 1.0, 0.0]);
    let stormy = (0.999942, 1.0, [6.0, 1.0, 1.0]);
    match kind {
        WeatherKind::Overcast | WeatherKind::OvercastWindy => mid,
        WeatherKind::OvercastHeavy | WeatherKind::Clear | WeatherKind::StoryStorm | WeatherKind::Snow => heavy,
        WeatherKind::LightRain if season == 2 => stormy,
        WeatherKind::LightRain => (0.513955, 1.0, [1.0, 1.0, 0.0]),
        WeatherKind::Misty => (1.0, 1.0, [3.0, 1.0, 1.0]),
        WeatherKind::Storm => stormy,
    }
}

/// HL `HighAltitudeSpeed` per sequence (m/s at our scale: the cloud wind's ratio to the calm
/// sequence's (-0.5, 0.25), times [`CIRRUS_DRIFT`]).
pub fn high_altitude_wind(kind: WeatherKind) -> Vec2 {
    let calm = Vec2::new(-0.5, 0.25);
    let k = match kind {
        WeatherKind::OvercastWindy | WeatherKind::Storm => 2.0,
        WeatherKind::Snow => 3.0,
        _ => 1.0,
    };
    calm * k * CIRRUS_DRIFT
}

/// Metres per second per unit of HL's `HighAltitudeSpeed` [I]: a slow drift, as HL's.
pub const CIRRUS_DRIFT: f32 = 8.0;

/// Opacity of the sheet at full mask (thin ice cloud) [I].
pub const CIRRUS_OPACITY: f32 = 0.55;

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, ShaderType)]
pub struct TintParams {
    /// x = U, y = intensity weight (0..1 × strength), z = gain (1), w unused.
    pub p: Vec4,
}

#[derive(Asset, TypePath, AsBindGroup, Clone)]
pub struct SkyTintMaterial {
    #[uniform(0)]
    pub params: TintParams,
    #[texture(1)]
    #[sampler(2)]
    pub h2z: Handle<Image>,
}

impl Material for SkyTintMaterial {
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Handle(TINT_SHADER)
    }
    fn alpha_mode(&self) -> AlphaMode {
        AlphaMode::Multiply
    }
    fn depth_bias(&self) -> f32 {
        // Sorted before every other transparent (view z + bias, ascending): the multiply applies
        // to the atmosphere's sky only, not to the clouds or effects drawn over it.
        -1.0e9
    }
    fn enable_prepass() -> bool {
        false
    }
    fn enable_shadows() -> bool {
        false
    }
    fn specialize(_pipeline: &MaterialPipeline, descriptor: &mut RenderPipelineDescriptor, _layout: &MeshVertexBufferLayoutRef, _key: MaterialPipelineKey<Self>) -> Result<(), SpecializedMeshPipelineError> {
        descriptor.primitive.cull_mode = None;
        if let Some(ds) = descriptor.depth_stencil.as_mut() {
            ds.depth_write_enabled = Some(false);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, ShaderType)]
pub struct CirrusParams {
    /// x = altitude, y = tile (m), z = chance, w = intensity.
    pub layer: Vec4,
    /// HL ChannelMask (xyz), w = opacity.
    pub mask: Vec4,
    /// Wind offset (m, xy), z = fade start, w = fade end (horizontal distance, m).
    pub wind: Vec4,
    pub light_dir: Vec4,
    pub light: Vec4,
    pub ambient: Vec4,
    /// x = HL OutputBlend.
    pub misc: Vec4,
}

#[derive(Asset, TypePath, AsBindGroup, Clone)]
pub struct CirrusMaterial {
    #[uniform(0)]
    pub params: CirrusParams,
    #[texture(1)]
    #[sampler(2)]
    pub mask: Handle<Image>,
}

impl Material for CirrusMaterial {
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Handle(CIRRUS_SHADER)
    }
    fn alpha_mode(&self) -> AlphaMode {
        AlphaMode::Premultiplied
    }
    fn depth_bias(&self) -> f32 {
        // After the tint dome, before the cumulus slab and everything else.
        -1.0e8
    }
    fn enable_prepass() -> bool {
        false
    }
    fn enable_shadows() -> bool {
        false
    }
    fn specialize(_pipeline: &MaterialPipeline, descriptor: &mut RenderPipelineDescriptor, _layout: &MeshVertexBufferLayoutRef, _key: MaterialPipelineKey<Self>) -> Result<(), SpecializedMeshPipelineError> {
        descriptor.primitive.cull_mode = None;
        if let Some(ds) = descriptor.depth_stencil.as_mut() {
            ds.depth_write_enabled = Some(false);
        }
        Ok(())
    }
}

/// The loaded data, or the background extraction that will provide it.
#[derive(Resource, Default)]
pub struct SkyArt {
    pub data: Option<Arc<SkyArtData>>,
    pending: Option<Arc<Mutex<Option<SkyArtData>>>>,
    started: bool,
}

#[derive(Component)]
struct TintDome;

#[derive(Component)]
struct CirrusDome;

/// The eased high-altitude parameters (chance, intensity, mask) and the integrated drift.
#[derive(Resource, Default)]
struct CirrusState {
    chance: f32,
    intensity: f32,
    mask: Vec3,
    drift: Vec2,
    init: bool,
}

pub struct SkyArtPlugin;

impl Plugin for SkyArtPlugin {
    fn build(&self, app: &mut App) {
        {
            let mut shaders = app.world_mut().resource_mut::<Assets<Shader>>();
            let _ = shaders.insert(TINT_SHADER.id(), Shader::from_wgsl(include_str!("skyart_tint.wgsl"), "openhl/render/skyart_tint.wgsl"));
            let _ = shaders.insert(CIRRUS_SHADER.id(), Shader::from_wgsl(include_str!("skyart_cirrus.wgsl"), "openhl/render/skyart_cirrus.wgsl"));
        }
        app.add_plugins((MaterialPlugin::<SkyTintMaterial>::default(), MaterialPlugin::<CirrusMaterial>::default()))
            .init_resource::<SkyArt>()
            .init_resource::<CirrusState>()
            .add_systems(Update, (load_data, manage_domes, update_domes).chain());
    }
}

fn load_data(mut art: ResMut<SkyArt>, settings: Res<RenderSettings>) {
    if art.data.is_some() || !(tint_enabled() || cirrus_enabled()) || !settings.sky {
        return;
    }
    if !art.started {
        art.started = true;
        if let Some(d) = load_cached() {
            info!("skyart: {} (cached)", d.describe());
            art.data = Some(Arc::new(d));
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let slot = Arc::new(Mutex::new(None));
            let out = slot.clone();
            let spawned = std::thread::Builder::new()
                .name("skyart-extract".into())
                .spawn(move || match extract::run() {
                    Ok((f, d)) => {
                        info!("skyart: extracted {} -> {}", d.describe(), f.display());
                        if let Ok(mut s) = out.lock() {
                            *s = Some(d);
                        }
                    }
                    Err(e) => info!("skyart: no sky art ({e:#}); the physical sky only"),
                })
                .is_ok();
            if spawned {
                art.pending = Some(slot);
            }
        }
        return;
    }
    let ready = art.pending.as_ref().and_then(|s| s.lock().ok().and_then(|mut g| g.take()));
    if let Some(d) = ready {
        art.pending = None;
        art.data = Some(Arc::new(d));
    }
}

fn f32_to_f16(v: f32) -> u16 {
    let b = v.to_bits();
    let sign = ((b >> 16) & 0x8000) as u16;
    let e = ((b >> 23) & 0xFF) as i32;
    let m = b & 0x7F_FFFF;
    if e == 0xFF {
        return sign | 0x7C00 | if m != 0 { 0x200 } else { 0 };
    }
    let e2 = e - 127 + 15;
    if e2 >= 0x1F {
        return sign | 0x7C00;
    }
    if e2 <= 0 {
        if e2 < -10 {
            return sign;
        }
        let m = (m | 0x80_0000) >> (1 - e2);
        return sign | ((m + 0x1000) >> 13) as u16;
    }
    sign | ((e2 as u16) << 10) | (((m + 0x1000) >> 13) as u16)
}

fn h2z_image(d: &SkyArtData) -> Image {
    let rel = relative_tint(d);
    let mut bytes = Vec::with_capacity(rel.len() * 8);
    for p in &rel {
        for c in [p[0], p[1], p[2], 1.0] {
            bytes.extend_from_slice(&f32_to_f16(c.max(0.0)).to_le_bytes());
        }
    }
    let mut img = Image::new(
        Extent3d { width: d.h2z_w, height: d.h2z_h, depth_or_array_layers: 1 },
        TextureDimension::D2,
        bytes,
        TextureFormat::Rgba16Float,
        RenderAssetUsages::RENDER_WORLD,
    );
    img.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        address_mode_u: ImageAddressMode::ClampToEdge,
        address_mode_v: ImageAddressMode::ClampToEdge,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        ..default()
    });
    img
}

/// The cirrus mask with a full box-filtered mip chain (the sheet is seen at grazing angles).
fn cirrus_image(d: &SkyArtData) -> Image {
    let mut n = d.cirrus_n.max(1);
    let mut level: Vec<[f32; 3]> = d.cirrus.iter().map(|p| [p[0] as f32 / 255.0, p[1] as f32 / 255.0, p[2] as f32 / 255.0]).collect();
    let mut bytes = Vec::new();
    let mut mips = 0u32;
    loop {
        for p in &level {
            bytes.extend_from_slice(&[(p[0] * 255.0 + 0.5) as u8, (p[1] * 255.0 + 0.5) as u8, (p[2] * 255.0 + 0.5) as u8, 255]);
        }
        mips += 1;
        if n == 1 {
            break;
        }
        level = downsample(&level, n);
        n /= 2;
    }
    // (`new_uninit`: `Image::new` debug-asserts that the data is exactly one mip level.)
    let mut img = Image::new_uninit(
        Extent3d { width: d.cirrus_n.max(1), height: d.cirrus_n.max(1), depth_or_array_layers: 1 },
        TextureDimension::D2,
        TextureFormat::Rgba8Unorm,
        RenderAssetUsages::RENDER_WORLD,
    );
    img.data = Some(bytes);
    img.texture_descriptor.mip_level_count = mips;
    img.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        address_mode_u: ImageAddressMode::Repeat,
        address_mode_v: ImageAddressMode::Repeat,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        mipmap_filter: ImageFilterMode::Linear,
        anisotropy_clamp: 8,
        ..default()
    });
    img
}

#[allow(clippy::too_many_arguments)]
fn manage_domes(
    mut commands: Commands,
    art: Res<SkyArt>,
    settings: Res<RenderSettings>,
    skies: Query<(), With<SceneSky>>,
    tints: Query<Entity, With<TintDome>>,
    cirri: Query<Entity, With<CirrusDome>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut images: ResMut<Assets<Image>>,
    mut tint_mats: ResMut<Assets<SkyTintMaterial>>,
    mut cirrus_mats: ResMut<Assets<CirrusMaterial>>,
) {
    let sky = settings.sky && !skies.is_empty();
    let Some(d) = art.data.as_ref() else { return };
    let want_tint = sky && tint_enabled() && d.h2z_w > 0;
    let want_cirrus = sky && cirrus_enabled() && super::clouds::enabled() && d.cirrus_n > 0;
    if !want_tint {
        for e in &tints {
            commands.entity(e).despawn();
        }
    } else if tints.is_empty() {
        info!("skyart: horizon-to-zenith tint on (OPENHL_SKY_TINT=0 = off; noon zenith x{:?} horizon x{:?})", tint_of(d, 45.0, 90.0), tint_of(d, 45.0, 0.0));
        commands.spawn((
            Name::new("sky H2Z tint"),
            TintDome,
            Mesh3d(meshes.add(Sphere::new(TINT_RADIUS).mesh().uv(48, 24))),
            MeshMaterial3d(tint_mats.add(SkyTintMaterial { params: TintParams { p: Vec4::new(1.0, 0.0, 1.0, 0.0) }, h2z: images.add(h2z_image(d)) })),
            Transform::IDENTITY,
            bevy::camera::visibility::NoFrustumCulling,
            bevy::light::NotShadowCaster,
            bevy::light::NotShadowReceiver,
        ));
    }
    if !want_cirrus {
        for e in &cirri {
            commands.entity(e).despawn();
        }
    } else if cirri.is_empty() {
        info!("skyart: high-altitude layer T_HA_Cirrocumulus_MSK at {CIRRUS_ALTITUDE} m, tile {CIRRUS_TILE} m (OPENHL_CIRRUS=0 = off)");
        commands.spawn((
            Name::new("sky cirrus layer"),
            CirrusDome,
            Mesh3d(meshes.add(Sphere::new(CIRRUS_RADIUS).mesh().uv(48, 24))),
            MeshMaterial3d(cirrus_mats.add(CirrusMaterial {
                params: CirrusParams {
                    layer: Vec4::new(CIRRUS_ALTITUDE, CIRRUS_TILE, 0.0, 1.0),
                    mask: Vec4::new(1.0, 1.0, 0.0, CIRRUS_OPACITY),
                    wind: Vec4::new(0.0, 0.0, 40_000.0, 120_000.0),
                    light_dir: Vec4::Y,
                    light: Vec4::ZERO,
                    ambient: Vec4::ZERO,
                    misc: Vec4::new(super::clouds::output_gain(super::clouds::hl_light_enabled()), 0.0, 0.0, 0.0),
                },
                mask: images.add(cirrus_image(d)),
            })),
            Transform::IDENTITY,
            bevy::camera::visibility::NoFrustumCulling,
            bevy::light::NotShadowCaster,
            bevy::light::NotShadowReceiver,
        ));
    }
}

#[allow(clippy::too_many_arguments)]
fn update_domes(
    time: Res<Time>,
    art: Res<SkyArt>,
    dn: Option<Res<crate::daynight::DayNight>>,
    sky: Option<Res<super::SkyState>>,
    weather: Option<Res<crate::weather::Weather>>,
    season: Option<Res<crate::world::seasons::SeasonState>>,
    mut st: ResMut<CirrusState>,
    tints: Query<&MeshMaterial3d<SkyTintMaterial>, With<TintDome>>,
    cirri: Query<&MeshMaterial3d<CirrusMaterial>, With<CirrusDome>>,
    mut tint_mats: ResMut<Assets<SkyTintMaterial>>,
    mut cirrus_mats: ResMut<Assets<CirrusMaterial>>,
    clock: Option<Res<crate::daynight::GameTime>>,
) {
    let Some(d) = art.data.as_ref() else { return };
    // No day/night cycle: HL's noon (the level's cook-time sun).
    let sun_alt = dn.as_ref().map_or(45.0, |dn| dn.sun_alt);
    for m in &tints {
        if let Some(mut mat) = tint_mats.get_mut(&m.0) {
            let u = d.u_curve.eval(sun_alt).clamp(0.0, 1.0);
            let want = Vec4::new(u, tint_weight(d, sun_alt), 1.0, 0.0);
            if (mat.params.p - want).abs().max_element() > 1e-4 {
                mat.params.p = want;
            }
        }
    }
    if cirri.is_empty() {
        return;
    }
    let (kind, wind_ratio) = weather.as_ref().map_or((WeatherKind::OvercastHeavy, 1.0), |w| (w.0.kind, w.0.wind.max(0.0)));
    let season_ix = season.as_ref().map_or(3, |s| s.season.hl_index() as u8);
    let (chance, intensity, mask) = high_altitude(kind, season_ix);
    let dt = time.delta_secs();
    if !st.init {
        st.init = true;
        st.chance = chance;
        st.intensity = intensity;
        st.mask = Vec3::from(mask);
    }
    // Ease like the cumulus presets (the server weather's 25 s half-life).
    let k = 1.0 - 0.5f32.powf(dt / crate::weather::cloud_presets::HALF_LIFE);
    st.chance += (chance - st.chance) * k;
    st.intensity += (intensity - st.intensity) * k;
    let mv = Vec3::from(mask);
    let cur = st.mask;
    st.mask = cur + (mv - cur) * k;
    // Day pass 2: no drift while the game clock is frozen (`clouds::drift_frozen`, `OPENHL_CLOUD_DRIFT_FROZEN=0`).
    let drift_dt = if super::clouds::drift_frozen(clock.as_deref().map(|c| c.scale)) { 0.0 } else { dt };
    st.drift = (st.drift + high_altitude_wind(kind) * drift_dt * wind_ratio.clamp(0.0, 3.0)).rem_euclid(Vec2::splat(CIRRUS_TILE));
    let (dir, light, ambient) = match sky.as_deref() {
        Some(s) => (s.light_dir, s.light, s.cloud_ambient),
        None => (Vec3::Y, Vec3::ZERO, Vec3::ZERO),
    };
    for m in &cirri {
        if let Some(mut mat) = cirrus_mats.get_mut(&m.0) {
            mat.params.layer.z = st.chance;
            mat.params.layer.w = st.intensity;
            mat.params.mask = st.mask.extend(CIRRUS_OPACITY);
            mat.params.wind.x = st.drift.x;
            mat.params.wind.y = st.drift.y;
            mat.params.light_dir = dir.normalize_or(Vec3::Y).extend(0.0);
            mat.params.light = light.extend(0.0);
            mat.params.ambient = ambient.extend(0.0);
            mat.params.misc.x = super::clouds::output_gain(super::clouds::hl_light_enabled());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data() -> SkyArtData {
        // 2x2: top row (horizon) warm, bottom row (zenith) blue; U 0 = night column, U 1 = day.
        SkyArtData {
            h2z_w: 2,
            h2z_h: 2,
            h2z: vec![[0.02, 0.02, 0.02], [0.04, 0.03, 0.02], [0.01, 0.01, 0.02], [0.01, 0.02, 0.04]],
            u_curve: Curve { asset: H2Z_U_CURVE.to_owned(), keys: vec![Key(-30.0, 0.0, 0.0, 0.0, Interp::Cubic), Key(-12.0, 0.5, 0.0, 0.0, Interp::Cubic), Key(5.0, 1.0, 0.0, 0.0, Interp::Cubic)] },
            i_curve: Curve { asset: H2Z_I_CURVE.to_owned(), keys: vec![Key(-20.0, 0.0, 0.0, 0.0, Interp::Cubic), Key(-6.0, 13.0, 0.0, 0.0, Interp::Cubic), Key(0.0, 50.0, 0.0, 0.0, Interp::Cubic)] },
            cirrus_n: 2,
            cirrus: vec![[0, 0, 0], [255, 128, 0], [10, 20, 30], [1, 2, 3]],
        }
    }

    #[test]
    fn data_round_trips() {
        let d = data();
        assert_eq!(SkyArtData::from_bytes(&d.to_bytes()), Some(d.clone()));
        assert_eq!(SkyArtData::from_bytes(b"nope"), None);
        let mut b = d.to_bytes();
        b.truncate(b.len() - 1);
        assert_eq!(SkyArtData::from_bytes(&b), None);
    }

    /// Night (intensity 0) leaves the sky alone; by day the zenith (last row) is bluer and the
    /// horizon (first row) warmer than the column mean, which stays white.
    #[test]
    fn tint_follows_hls_curves() {
        let d = data();
        assert_eq!(tint_of(&d, -40.0, 30.0), [1.0; 3]);
        let zen = tint_of(&d, 30.0, 90.0);
        let hor = tint_of(&d, 30.0, 0.0);
        assert!(zen[2] > zen[0], "zenith bluer {zen:?}");
        assert!(hor[0] > hor[2], "horizon warmer {hor:?}");
        for c in 0..3 {
            let mean = (zen[c] + hor[c]) * 0.5;
            assert!((mean - 1.0).abs() < 0.25, "channel {c} mean {mean}");
        }
    }

    #[test]
    fn high_altitude_rows_are_hls() {
        assert_eq!(high_altitude(WeatherKind::Overcast, 3).0, 0.5);
        assert_eq!(high_altitude(WeatherKind::OvercastHeavy, 3).0, 1.009925);
        assert_eq!(high_altitude(WeatherKind::LightRain, 2), (0.999942, 1.0, [6.0, 1.0, 1.0]));
        assert_eq!(high_altitude(WeatherKind::Misty, 1).2, [3.0, 1.0, 1.0]);
    }

    #[test]
    fn half_floats_convert() {
        assert_eq!(f32_to_f16(0.0), 0);
        assert_eq!(f32_to_f16(1.0), 0x3C00);
        assert_eq!(f32_to_f16(-2.0), 0xC000);
        assert_eq!(f32_to_f16(65504.0), 0x7BFF);
        assert!((hlassets::decode::bc6h::half_to_f32(f32_to_f16(0.0123)) - 0.0123).abs() < 1e-4);
    }

    #[test]
    fn sky_art_systems_initialise() {
        let mut world = World::new();
        let mut schedule = Schedule::default();
        schedule.add_systems((load_data, manage_domes, update_domes).chain());
        schedule.initialize(&mut world).expect("sky art systems initialise");
    }
}
