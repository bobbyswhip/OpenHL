//! HL's foliage season tint, ported from `tools/hlconv/src/FoliageTint.cs` (the full model is
//! documented there and in docs/design/visuals.md) so the direct-world tier bakes the same
//! `<material>__foliage.json` sidecar (and, for mixed leaf/bark sheets, the same
//! `<material>__season.ktx2` per-texel bake) that `hlconv foliage` writes and the client already
//! consumes (crates/client/src/render/foliage.rs, hlmaterial.rs `season_bake`).
//!
//! HL's foliage masters (MM_Foliage_Master, the crosshatch imposter masters, ...) run
//! `MF_Folaige_Season_Swatches` when the static switch `Use_Foliage_Swatch_Painting` is on:
//! ```text
//!   hard = saturate((lerp(MROA.R, MROA.A, ceil(Season_HardMask_In_R_OR_A_Of_MROA)) + Season_HardMask_Offset) * Season_HardMask_Contrast)
//!   t    = saturate(Season_Swatch_Location + lerp(0, frac(Season/4 + 0.25), Use_Season_Changes)
//!                   + (N.z*0.5 + Season_VertexNormal_Offset) * Season_Uses_VertexNormal_Strength
//!                   + (T_Seasons_Mask_A.R(objectXY / Colour_Swatch_Noise_Scale) - Colour_Swatch_Noise_Offset) * Colour_Swatch_Noise_Strength
//!                   + (seasonMask - 0.5) * Season_Mask_Strength)
//!   S    = T_CA_Seasons_Swatch_01_D[row = Swatch, u = t]           (RGBA16F curve atlas, linear, one row per curve)
//!   G    = lerp(Base.mip(Swatch_Mip_Level), Foliage_General_Colour, Swatch_Use_Mip/GeneralizedColour)
//!   base = lerp(Base, S + (Base - G), hard)                       (Test_Switch 0; the albedo-luminosity branch is off)
//! ```
//! Season comes from `MP_EnvironmentalGlobals.Season` (default 3; 1 Fall, 2 Winter, 3 Spring, 4
//! Summer — matching hlconv's default when it isn't given `--season`; the client's own season
//! preview, `crates/client/src/world/seasons.rs`, is a separate runtime terrain/streaming concern
//! and doesn't re-bake this asset-time tint). A `StandardMaterial` can only multiply the albedo,
//! so the sidecar carries `factor` = (A + S − G) / A, with A = the mean linear albedo of the
//! hard-masked (leaf) texels: HL's mean leaf colour is reproduced exactly, detail is scaled
//! around it. Per-instance noise terms are taken at their mean (0); the normal term at an average
//! N.z of 0.5. Also resolved: `roughness_scale` from MROA.G + `Roughness Adjustment`.
//!
//! Sheets that mix leaves with bark/branches/lichen (birch: a white bark strip) can't take a
//! uniform factor: HL leaves those texels alone (hard mask 0). Below `MIXED_SHEET_THRESHOLD` leaf
//! coverage we bake per texel instead (`<material>__season.ktx2`); imposters keep the factor
//! (their alpha lives in the separate imposter bake, and the trunk is a sliver at distance).

use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{Context, Result};
use serde_json::{Value, json};

use super::Files;
use super::bake::{self, IMPOSTER_CUTOFF};
use super::texture::decode_rgba;
use crate::decode::bcn::{self, Rgba, srgb};
use crate::decode::material::Material;
use crate::decode::math::gl;
use crate::decode::staticmesh;
use crate::decode::texture::{self as dtex, Texture};
use crate::provider::Provider;

const ATLAS_PATH: &str = "/Game/Environment/Overland_Common/Textures/T_CA_Seasons_Swatch_01_D";
/// HL's default season (`MP_EnvironmentalGlobals.Season`) when nothing overrides it; matches
/// hlconv's `--season` default. Spring = 3 (`crates/client/src/world/seasons.rs`).
pub const DEFAULT_SEASON: f32 = 3.0;
/// Sidecar version. v2 (far-field): crosshatch imposters average their leaf colour over the
/// card's real coverage (`1 − Opacity.R`, a separate mask) instead of the albedo's alpha, which
/// is solid on imposter atlases (v1 averaged ~70 % background texels in). `world.rs` re-runs
/// crosshatch materials whose sidecar predates it.
pub const SIDECAR_VERSION: u64 = 2;

/// Below this fraction of hard-masked (leaf) texels a sheet is baked per texel instead of tinted.
const MIXED_SHEET_THRESHOLD: f32 = 0.85;

/// The season swatch curve atlas (RGBA16F, linear).
pub struct Atlas {
    w: u32,
    h: u32,
    px: Vec<[f32; 4]>,
}

fn cache() -> &'static Mutex<Option<Arc<Atlas>>> {
    static C: OnceLock<Mutex<Option<Arc<Atlas>>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// Loads (and caches per process, like `decode::skeleton::decode`) the season swatch atlas.
pub fn atlas(p: &Provider) -> Result<Arc<Atlas>> {
    if let Some(a) = cache().lock().unwrap().clone() {
        return Ok(a);
    }
    let a = Arc::new(load_atlas(p).context(ATLAS_PATH)?);
    *cache().lock().unwrap() = Some(a.clone());
    Ok(a)
}

fn load_atlas(p: &Provider) -> Result<Atlas> {
    let t = dtex::decode(p, ATLAS_PATH)?;
    anyhow::ensure!(t.pixel_format == "PF_FloatRGBA", "expected PF_FloatRGBA, got {}", t.pixel_format);
    let mip = t.mips.iter().find(|m| !m.data.is_empty()).context("no mip data")?;
    let (w, h) = (mip.width, mip.height);
    let want = (w as usize) * (h as usize) * 8;
    anyhow::ensure!(mip.data.len() >= want, "truncated mip data ({} < {want})", mip.data.len());
    let mut px = vec![[0f32; 4]; (w * h) as usize];
    for (i, o) in px.iter_mut().enumerate() {
        for (c, ch) in o.iter_mut().enumerate() {
            let b = i * 8 + c * 2;
            *ch = staticmesh::half(u16::from_le_bytes([mip.data[b], mip.data[b + 1]]));
        }
    }
    Ok(Atlas { w, h, px })
}

/// Bilinear along `t` within one row (the GPU's filtered sample at the row centre).
fn sample_atlas(a: &Atlas, row: i64, t: f32) -> [f32; 4] {
    let row = row.clamp(0, a.h as i64 - 1) as u32;
    let u = (t * a.w as f32 - 0.5).clamp(0.0, a.w as f32 - 1.0);
    let x0 = u.floor() as u32;
    let x1 = (x0 + 1).min(a.w - 1);
    let f = u - x0 as f32;
    let (c0, c1) = (a.px[(row * a.w + x0) as usize], a.px[(row * a.w + x1) as usize]);
    let mut o = [0f32; 4];
    for (o, (p0, p1)) in o.iter_mut().zip(c0.iter().zip(c1)) {
        *o = p0 * (1.0 - f) + p1 * f;
    }
    o
}

// ------------------------------------------------------------------ material params

fn tex<'a>(m: &'a Material, names: &[&str]) -> Option<&'a str> {
    names.iter().find_map(|n| m.textures.iter().find(|(k, _, _)| k.eq_ignore_ascii_case(n)).and_then(|(_, t, _)| t.as_deref()))
}
fn scalar(m: &Material, name: &str) -> Option<f32> {
    m.scalars.iter().find(|(k, _, _)| k.eq_ignore_ascii_case(name)).map(|(_, v, _)| *v)
}
fn vector3(m: &Material, name: &str) -> Option<[f32; 3]> {
    m.vectors.iter().find(|(k, _, _)| k.eq_ignore_ascii_case(name)).map(|(_, v, _)| [v[0], v[1], v[2]])
}
fn switch(m: &Material, name: &str) -> Option<bool> {
    m.switches.iter().find(|(k, _, _)| k.eq_ignore_ascii_case(name)).map(|(_, v, _)| *v)
}

/// hlconv's foliage gate: `Use_Foliage_Swatch_Painting` on with a `Swatch` row.
pub fn is_foliage(m: &Material) -> bool {
    switch(m, "Use_Foliage_Swatch_Painting") == Some(true) && scalar(m, "Swatch").is_some()
}

/// "/Game/A/B/T_X" → "T_X" (the leaf name bakes and the `decoded` texture cache key on).
fn leaf(path: &str) -> &str {
    let l = path.rsplit('/').next().unwrap_or(path);
    l.split('.').next().unwrap_or(l)
}

/// hlconv `TextureMaterialExport_IsImposter`: crosshatch imposters keep the factor (baked
/// separately by `export::bake`), never a per-texel season bake.
fn is_crosshatch(m: &Material) -> bool {
    m.chain.last().is_some_and(|c| c.name.to_ascii_lowercase().contains("crosshatch"))
}

fn frac(x: f32) -> f32 {
    x - x.floor()
}

/// Nearest texel at a clamped normalised UV, as 0..1 floats (hlconv `Rgba.Uv`).
fn uv(img: &Rgba, u: f32, v: f32) -> (f32, f32, f32, f32) {
    let x = ((u.clamp(0.0, 1.0)) * img.w as f32) as u32;
    let y = ((v.clamp(0.0, 1.0)) * img.h as f32) as u32;
    let (x, y) = (x.min(img.w - 1), y.min(img.h - 1));
    let i = ((y * img.w + x) * 4) as usize;
    (img.d[i] as f32 / 255.0, img.d[i + 1] as f32 / 255.0, img.d[i + 2] as f32 / 255.0, img.d[i + 3] as f32 / 255.0)
}

fn r5(v: f32) -> f64 {
    gl::r(v as f64, 5)
}
fn arr3(v: [f32; 3]) -> Value {
    json!(v.iter().map(|x| r5(*x)).collect::<Vec<_>>())
}

// ------------------------------------------------------------------ resolve + bake

/// Resolves a material's foliage sidecar (and its `__season.ktx2` bake, if the sheet mixes
/// leaves with bark) — `texture(name)` decodes an already-picked texture by leaf name, as
/// `export::bake::run`'s caller provides it.
pub fn run(m: &Material, atlas: &Atlas, season: f32, texture: &dyn Fn(&str) -> Option<Texture>) -> Result<Files> {
    if !is_foliage(m) {
        return Ok(vec![]);
    }
    let Some(swatch_row_f) = scalar(m, "Swatch") else { return Ok(vec![]) };
    let Some(base_path) = tex(m, &["Base color", "BaseColor"]) else { return Ok(vec![]) };
    let mroa_path = tex(m, &["MROA"]);
    let Some(base_tex) = texture(leaf(base_path)) else { return Ok(vec![]) };
    let base_img = decode_rgba(&base_tex)?;
    let mroa_img = match mroa_path.map(leaf).and_then(texture) {
        Some(t) => Some(decode_rgba(&t)?),
        None => None,
    };
    // Crosshatch imposters: coverage is the separate inverted Opacity mask (the albedo's alpha
    // is solid), as the imposter bake and HL's OpacityMask read it.
    let opacity_img = match is_crosshatch(m).then(|| tex(m, &["Opacity"])).flatten().map(leaf).and_then(texture) {
        Some(t) => Some(decode_rgba(&t)?),
        None => None,
    };

    let hard_in_a = scalar(m, "Season_HardMask_In_R_OR_A_Of_MROA").unwrap_or(0.0) > 0.0;
    let hard_offset = scalar(m, "Season_HardMask_Offset").unwrap_or(0.0);
    let hard_contrast = scalar(m, "Season_HardMask_Contrast").unwrap_or(1000.0);
    let use_season = scalar(m, "Use_Season_Changes").unwrap_or(0.0);
    let location = scalar(m, "Season_Swatch_Location").unwrap_or(0.125);
    let n_strength = scalar(m, "Season_Uses_VertexNormal_Strength").unwrap_or(0.0);
    let n_offset = scalar(m, "Season_VertexNormal_Offset").unwrap_or(0.0);
    let general = vector3(m, "Foliage_General_Colour").unwrap_or([0.5, 0.5, 0.5]);
    let use_general = scalar(m, "Swatch_Use_Mip/GeneralizedColour").unwrap_or(1.0).clamp(0.0, 1.0);
    let rough_add = scalar(m, "Roughness Adjustment").unwrap_or(0.0);

    let season_term = use_season * frac(season / 4.0 + 0.25);
    let t = (location + season_term + (0.5f32 * 0.5 + n_offset) * n_strength).clamp(0.0, 1.0);
    let swatch_row = swatch_row_f.round_ties_even() as i64;
    let s = sample_atlas(atlas, swatch_row, t);

    // Mean linear albedo (and roughness) over the hard-masked, opaque (alpha >= 0.5) texels.
    let lut = srgb::to_linear();
    let (mut ar, mut ag, mut ab, mut rough, mut wsum, mut all) = (0f64, 0f64, 0f64, 0f64, 0f64, 0f64);
    let step = (base_img.w / 256).max(1);
    let mut y = 0u32;
    while y < base_img.h {
        let mut x = 0u32;
        while x < base_img.w {
            let i = ((y * base_img.w + x) * 4) as usize;
            let covered = match &opacity_img {
                Some(o) => uv(o, (x as f32 + 0.5) / base_img.w as f32, (y as f32 + 0.5) / base_img.h as f32).0 <= 1.0 - IMPOSTER_CUTOFF,
                None => base_img.d[i + 3] >= 128,
            };
            if covered {
                all += 1.0;
                let (mut hard, mut mg) = (1f32, 0.5f32);
                if let Some(mroa) = &mroa_img {
                    let q = uv(mroa, (x as f32 + 0.5) / base_img.w as f32, (y as f32 + 0.5) / base_img.h as f32);
                    hard = (((if hard_in_a { q.3 } else { q.0 }) + hard_offset) * hard_contrast).clamp(0.0, 1.0);
                    mg = q.1;
                }
                if hard > 0.0 {
                    let (r, g, b) = (base_img.d[i], base_img.d[i + 1], base_img.d[i + 2]);
                    ar += (lut[r as usize] * hard) as f64;
                    ag += (lut[g as usize] * hard) as f64;
                    ab += (lut[b as usize] * hard) as f64;
                    rough += (mg * hard) as f64;
                    wsum += hard as f64;
                }
            }
            x += step;
        }
        y += step;
    }
    if wsum <= 0.0 {
        return Ok(vec![]);
    }
    let mean = [(ar / wsum) as f32, (ag / wsum) as f32, (ab / wsum) as f32];
    let mut g0 = [0f32; 3];
    let mut factor = [0f32; 3];
    for c in 0..3 {
        g0[c] = mean[c] + (general[c] - mean[c]) * use_general; // mip-N(Base) ~ the leaf mean
        let target = (mean[c] + s[c] - g0[c]).max(0.0);
        factor[c] = (target / mean[c].max(1e-4)).clamp(0.0, 8.0);
    }
    let mean_rough = (rough / wsum) as f32;
    let rough_scale =
        if rough_add == 0.0 { 1.0 } else { ((mean_rough + rough_add).clamp(0.0, 1.0) / mean_rough.max(0.02)).clamp(0.0, 4.0) };
    let leaf_fraction = (wsum / all.max(1.0)) as f32;

    let mut mode = "factor";
    let mut bake_file: Option<String> = None;
    let mut extra: Files = vec![];
    if leaf_fraction < MIXED_SHEET_THRESHOLD
        && let Some(mroa_img) = &mroa_img
        && !is_crosshatch(m)
    {
        let shift = [s[0] - g0[0], s[1] - g0[1], s[2] - g0[2]];
        let (files, file) = write_season_bake(m, &base_img, mroa_img, shift, hard_in_a, hard_offset, hard_contrast, base_path, mroa_path.unwrap())?;
        extra = files;
        bake_file = Some(file);
        mode = "bake";
    }

    let side = json!({
        "model": "MF_Folaige_Season_Swatches (see hlconv FoliageTint.cs)",
        "version": SIDECAR_VERSION,
        "coverage": if opacity_img.is_some() { "1-Opacity.R" } else { "albedo alpha" },
        "mode": mode,
        "bake": bake_file,
        "season": season,
        "swatch_row": swatch_row,
        "t": r5(t),
        "swatch_linear": s.iter().map(|v| r5(*v)).collect::<Vec<_>>(),
        "general_linear": arr3(g0),
        "leaf_mean_linear": arr3(mean),
        "leaf_fraction": r5(leaf_fraction),
        "factor": arr3(factor),
        "roughness_scale": r5(rough_scale),
        "sources": [base_path, mroa_path],
    });

    let mut files: Files = vec![(format!("{}__foliage.json", m.name), serde_json::to_vec_pretty(&side)?)];
    files.extend(extra);
    Ok(files)
}

/// `<material>__season.ktx2`: albedo + hard·(S − G) per texel (linear), alpha kept,
/// coverage-preserving mips at the client's cutoff, BC3 sRGB; sidecar lists the sources (leaf
/// names, as the client's other bakes do).
#[allow(clippy::too_many_arguments)]
fn write_season_bake(
    m: &Material,
    base: &Rgba,
    mroa: &Rgba,
    shift: [f32; 3],
    hard_in_a: bool,
    hard_offset: f32,
    hard_contrast: f32,
    base_path: &str,
    mroa_path: &str,
) -> Result<(Files, String)> {
    let lut = srgb::to_linear();
    let mut o = Rgba::new(base.w, base.h);
    for y in 0..base.h {
        for x in 0..base.w {
            let i = ((y * base.w + x) * 4) as usize;
            let (r, g, b, a) = (base.d[i], base.d[i + 1], base.d[i + 2], base.d[i + 3]);
            let q = uv(mroa, (x as f32 + 0.5) / base.w as f32, (y as f32 + 0.5) / base.h as f32);
            let hard = (((if hard_in_a { q.3 } else { q.0 }) + hard_offset) * hard_contrast).clamp(0.0, 1.0);
            o.d[i] = srgb::byte(lut[r as usize] + hard * shift[0]);
            o.d[i + 1] = srgb::byte(lut[g as usize] + hard * shift[1]);
            o.d[i + 2] = srgb::byte(lut[b as usize] + hard * shift[2]);
            o.d[i + 3] = a;
        }
    }
    let chain = bake::coverage_mips(o.clone(), IMPOSTER_CUTOFF);
    let stem = format!("{}__season", m.name);
    let file = format!("{stem}.ktx2");
    let levels: Vec<Vec<u8>> = chain.iter().map(|l| bcn::encode(l, bcn::Kind::Bc3)).collect();
    let bytes = super::ktx2::write(super::ktx2::VkFormat::Bc3Srgb, o.w, o.h, &levels)?;
    let side = json!({
        "bake": "season", "material": m.path, "sources": [leaf(base_path), leaf(mroa_path)], "file": file,
        "container": "ktx2", "gpu_format": "BC3_SRGB", "srgb": true, "width": o.w, "height": o.h, "mips": chain.len(),
    });
    Ok((vec![(file.clone(), bytes), (format!("{stem}.json"), serde_json::to_vec_pretty(&side)?)], file))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mat(switches: &[(&str, bool)], scalars: &[(&str, f32)], vectors: &[(&str, [f32; 4])], textures: &[(&str, &str)]) -> Material {
        Material {
            name: "M_Test".into(),
            path: "/Game/M_Test".into(),
            chain: vec![crate::decode::material::ChainEntry { name: "MM_Foliage_Master".into(), ..Default::default() }],
            switches: switches.iter().map(|(k, v)| (k.to_string(), *v, "M".into())).collect(),
            scalars: scalars.iter().map(|(k, v)| (k.to_string(), *v, "M".into())).collect(),
            vectors: vectors.iter().map(|(k, v)| (k.to_string(), *v, "M".into())).collect(),
            textures: textures.iter().map(|(k, v)| (k.to_string(), Some(v.to_string()), "M".into())).collect(),
            ..Default::default()
        }
    }

    fn flat(w: u32, h: u32, rgba: [u8; 4]) -> Rgba {
        let mut img = Rgba::new(w, h);
        for i in 0..(w * h) as usize {
            img.d[i * 4..i * 4 + 4].copy_from_slice(&rgba);
        }
        img
    }

    fn flat_atlas(rgba: [f32; 4], rows: u32) -> Atlas {
        Atlas { w: 4, h: rows, px: vec![rgba; (4 * rows) as usize] }
    }

    #[test]
    fn is_foliage_requires_switch_and_swatch() {
        let m = mat(&[("Use_Foliage_Swatch_Painting", true)], &[("Swatch", 5.0)], &[], &[]);
        assert!(is_foliage(&m));
        let no_swatch = mat(&[("Use_Foliage_Swatch_Painting", true)], &[], &[], &[]);
        assert!(!is_foliage(&no_swatch));
        let off = mat(&[("Use_Foliage_Swatch_Painting", false)], &[("Swatch", 5.0)], &[], &[]);
        assert!(!is_foliage(&off));
    }

    #[test]
    fn uv_matches_nearest_clamped() {
        let img = flat(2, 2, [10, 20, 30, 255]);
        assert_eq!(uv(&img, 0.0, 0.0), (10.0 / 255.0, 20.0 / 255.0, 30.0 / 255.0, 1.0));
        assert_eq!(uv(&img, 1.0, 1.0), (10.0 / 255.0, 20.0 / 255.0, 30.0 / 255.0, 1.0));
    }

    /// Uniform leaf sheet (opaque, no MROA): factor should reproduce the atlas swatch exactly
    /// relative to the base colour, since mean == base and hard == 1 everywhere.
    #[test]
    fn uniform_leaf_sheet_produces_factor_mode() {
        let m = mat(
            &[("Use_Foliage_Swatch_Painting", true)],
            &[("Swatch", 2.0), ("Season_Swatch_Location", 0.5), ("Swatch_Use_Mip/GeneralizedColour", 0.0)],
            &[],
            &[("Base color", "/Game/T_Leaf_D")],
        );
        let base = flat(8, 8, [128, 64, 32, 255]);
        let atlas = flat_atlas([0.6, 0.3, 0.1, 1.0], 4);
        let texture = |n: &str| (n == "T_Leaf_D").then(|| Texture {
            path: "/Game/T_Leaf_D".into(),
            name: "T_Leaf_D".into(),
            class: "Texture2D".into(),
            pixel_format: "PF_R8G8B8A8".into(),
            width: 8,
            height: 8,
            srgb: true,
            compression_settings: String::new(),
            lod_group: String::new(),
            is_virtual: false,
            is_cube: false,
            slices: 1,
            mips: vec![crate::decode::texture::Mip { width: 8, height: 8, depth: 1, data: base.d.clone(), source: "test" }],
            vt_raw: vec![],
            vt_pos: 0,
        });
        let files = run(&m, &atlas, 3.0, &texture).unwrap();
        assert_eq!(files.len(), 1);
        assert!(files[0].0.ends_with("__foliage.json"));
        let v: Value = serde_json::from_slice(&files[0].1).unwrap();
        assert_eq!(v["mode"], "factor");
        assert_eq!(v["bake"], Value::Null);
        // mean == base (no MROA => hard=1 everywhere, alpha opaque); leaf_fraction == 1 (>=0.85 => factor mode).
        assert_eq!(v["leaf_fraction"].as_f64().unwrap(), 1.0);
        let lut = srgb::to_linear();
        let mean = [lut[128], lut[64], lut[32]];
        for c in 0..3 {
            let s = atlas.px[0][c]; // any row, uniform atlas
            let expect = ((mean[c] + s - mean[c]).max(0.0) / mean[c].max(1e-4)).clamp(0.0, 8.0);
            assert!((v["factor"][c].as_f64().unwrap() - expect as f64).abs() < 1e-4, "{v}");
        }
    }

    /// Crosshatch imposter (far-field, v2): the leaf mean is taken over `1 − Opacity.R` coverage,
    /// not the (solid) albedo alpha, so background texels don't dilute it.
    #[test]
    fn crosshatch_mean_uses_opacity_coverage() {
        let mut m = mat(
            &[("Use_Foliage_Swatch_Painting", true)],
            &[("Swatch", 0.0), ("Swatch_Use_Mip/GeneralizedColour", 0.0)],
            &[],
            &[("Base color", "/Game/T_Imp_D"), ("Opacity", "/Game/T_Imp_A")],
        );
        m.chain = vec![crate::decode::material::ChainEntry { name: "MM_CombinedCrosshatch_Fixed_Normals".into(), ..Default::default() }];
        let w = 8u32;
        let (mut base, mut opa) = (Rgba::new(w, w), Rgba::new(w, w));
        for i in 0..(w * w) as usize {
            let card = (i / w as usize) < 2; // top quarter is the tree, the rest background
            base.d[i * 4..i * 4 + 4].copy_from_slice(&if card { [200, 200, 200, 255] } else { [10, 10, 10, 255] });
            opa.d[i * 4..i * 4 + 4].copy_from_slice(&if card { [0, 0, 0, 255] } else { [255, 255, 255, 255] });
        }
        let tex = |name: &str, img: &Rgba| Texture {
            path: format!("/Game/{name}"),
            name: name.into(),
            class: "Texture2D".into(),
            pixel_format: "PF_R8G8B8A8".into(),
            width: img.w,
            height: img.h,
            srgb: true,
            compression_settings: String::new(),
            lod_group: String::new(),
            is_virtual: false,
            is_cube: false,
            slices: 1,
            mips: vec![crate::decode::texture::Mip { width: img.w, height: img.h, depth: 1, data: img.d.clone(), source: "test" }],
            vt_raw: vec![],
            vt_pos: 0,
        };
        let texture = |n: &str| match n {
            "T_Imp_D" => Some(tex("T_Imp_D", &base)),
            "T_Imp_A" => Some(tex("T_Imp_A", &opa)),
            _ => None,
        };
        let files = run(&m, &flat_atlas([0.5, 0.5, 0.5, 1.0], 1), 3.0, &texture).unwrap();
        let v: Value = serde_json::from_slice(&files[0].1).unwrap();
        assert_eq!(v["version"].as_u64(), Some(SIDECAR_VERSION));
        assert_eq!(v["coverage"], "1-Opacity.R");
        let lut = srgb::to_linear();
        assert!((v["leaf_mean_linear"][0].as_f64().unwrap() - lut[200] as f64).abs() < 1e-4, "{v}");
    }

    /// A sheet mixing leaves (hard mask on) with bark (hard mask off, via MROA.R) below the
    /// mixed-sheet threshold bakes a `__season.ktx2` instead of a uniform factor.
    #[test]
    fn mixed_sheet_bakes_per_texel() {
        let m = mat(
            &[("Use_Foliage_Swatch_Painting", true)],
            &[("Swatch", 0.0)],
            &[],
            &[("Base color", "/Game/T_Leaf_D"), ("MROA", "/Game/T_Leaf_MROA")],
        );
        let w = 8;
        let mut base = Rgba::new(w, w);
        let mut mroa = Rgba::new(w, w);
        for i in 0..(w * w) as usize {
            base.d[i * 4..i * 4 + 4].copy_from_slice(&[100, 100, 100, 255]);
            // Bottom half is bark (hard mask 0 via MROA.R = 0); top half is leaf (MROA.R = 255).
            let leaf_row = (i / w as usize) < 2;
            mroa.d[i * 4] = if leaf_row { 255 } else { 0 };
            mroa.d[i * 4 + 1] = 128;
            mroa.d[i * 4 + 2] = 0;
            mroa.d[i * 4 + 3] = 255;
        }
        let atlas = flat_atlas([0.5, 0.5, 0.5, 1.0], 1);
        let tex = |name: &'static str, img: &Rgba| Texture {
            path: format!("/Game/{name}"),
            name: name.into(),
            class: "Texture2D".into(),
            pixel_format: "PF_R8G8B8A8".into(),
            width: img.w,
            height: img.h,
            srgb: true,
            compression_settings: String::new(),
            lod_group: String::new(),
            is_virtual: false,
            is_cube: false,
            slices: 1,
            mips: vec![crate::decode::texture::Mip { width: img.w, height: img.h, depth: 1, data: img.d.clone(), source: "test" }],
            vt_raw: vec![],
            vt_pos: 0,
        };
        let base2 = base.clone();
        let mroa2 = mroa.clone();
        let texture = move |n: &str| match n {
            "T_Leaf_D" => Some(tex("T_Leaf_D", &base2)),
            "T_Leaf_MROA" => Some(tex("T_Leaf_MROA", &mroa2)),
            _ => None,
        };
        let files = run(&m, &atlas, 3.0, &texture).unwrap();
        let sidecar = files.iter().find(|(f, _)| f.ends_with("__foliage.json")).unwrap();
        let v: Value = serde_json::from_slice(&sidecar.1).unwrap();
        assert_eq!(v["mode"], "bake");
        assert!(v["leaf_fraction"].as_f64().unwrap() < 0.85);
        assert!(files.iter().any(|(f, _)| f.ends_with("__season.ktx2")));
        assert!(files.iter().any(|(f, _)| f.ends_with("__season.json")));
    }

    fn nums_close(a: &Value, b: &Value, tol: f64) -> bool {
        match (a, b) {
            (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| nums_close(p, q, tol)),
            (Value::Number(x), Value::Number(y)) => (x.as_f64().unwrap_or(0.0) - y.as_f64().unwrap_or(0.0)).abs() <= tol,
            _ => a == b,
        }
    }

    /// Manual validation against a real install's `hlconv foliage` cache. Not run by default
    /// (needs a local OpenHL install / cache): `cargo test -p hlassets -- --ignored foliage::tests::validate_against_hlconv --nocapture`.
    #[test]
    #[ignore]
    fn validate_against_hlconv() {
        use crate::{locate, provider::Provider};
        let install = locate::find_install().expect("no OpenHL install found");
        let p = Provider::for_install(&install).expect("provider");
        let mat_dir = locate::cache_dir(&install.build_id).expect("cache dir").join("world").join("materials");
        // One crosshatch imposter (factor mode), one real-mesh leaf sheet mixed with bark (bake mode, ash), one more (birch).
        let cases = [
            "/Game/Environment/Overland_Common/CrosshatchImposters/MI_AshTree_ClusterA_Master_IMP",
            "/Game/Environment/Overland_Common/Objects/Trees/Materials/MI_AshTree_Leaves02_LOD1_Wind",
            "/Game/Environment/Overland_Common/Objects/Trees/Materials/MI_BirchLeaves02_LOD1_Wind",
        ];
        let atlas = atlas(&p).expect("atlas");
        for path in cases {
            let m = crate::decode::material::decode_path(&p, path).unwrap_or_else(|e| panic!("{path}: {e:#}"));
            assert!(is_foliage(&m), "{path}: not detected as foliage");
            let base_path = tex(&m, &["Base color", "BaseColor"]).expect("base texture");
            let mroa_path = tex(&m, &["MROA"]);
            let mut decoded: std::collections::HashMap<String, Texture> = std::collections::HashMap::new();
            for tp in [Some(base_path), mroa_path].into_iter().flatten() {
                let t = dtex::decode(&p, tp).unwrap_or_else(|e| panic!("{tp}: {e:#}"));
                decoded.insert(leaf(tp).to_string(), t);
            }
            let texture = |n: &str| decoded.get(n).cloned();
            let files = run(&m, &atlas, DEFAULT_SEASON, &texture).unwrap_or_else(|e| panic!("{path}: {e:#}"));
            let ours: Value = serde_json::from_slice(&files.iter().find(|(f, _)| f.ends_with("__foliage.json")).unwrap().1).unwrap();
            let name = m.name.clone();
            let theirs_path = mat_dir.join(format!("{name}__foliage.json"));
            let theirs: Value =
                serde_json::from_str(&std::fs::read_to_string(&theirs_path).unwrap_or_else(|e| panic!("{}: {e}", theirs_path.display()))).unwrap();
            println!("{name}: ours     {ours}");
            println!("{name}: hlconv   {theirs}");
            assert_eq!(ours["mode"], theirs["mode"], "{name}: mode");
            for key in ["factor", "roughness_scale", "t", "leaf_fraction", "general_linear", "leaf_mean_linear"] {
                assert!(nums_close(&ours[key], &theirs[key], 1e-3), "{name}: {key} theirs {} ours {}", theirs[key], ours[key]);
            }
            for (f, bytes) in files.iter().filter(|(f, _)| f.ends_with(".ktx2")) {
                let theirs_bytes = std::fs::read(mat_dir.join(f)).unwrap_or_else(|e| panic!("{f}: {e}"));
                assert_eq!(&theirs_bytes, bytes, "{f}: bytes differ from hlconv's bake");
            }
            println!("{name}: OK ({} file(s))", files.len());
        }
    }
}
