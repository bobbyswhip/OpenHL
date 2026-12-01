//! Per-material composites hlconv bakes (`MaterialBake`): currently the
//! crosshatch **imposter** cards (MM_CombinedCrosshatch*: RGB from the albedo,
//! alpha = 1 − the separate Opacity mask, mips that preserve alpha coverage at
//! the client's cutoff). Output `<material>__imposter.ktx2` + sidecar, the
//! same bytes hlconv writes. Hair/eye/head bakes (characters) are not ported yet.

use anyhow::Result;
use serde_json::{Value, json};

use super::ktx2::{self, VkFormat};
use super::texture::decode_rgba;
use crate::decode::bcn::{self, Rgba};
use crate::decode::material::Material;
use crate::decode::texture::Texture;

/// Client/hlconv imposter alpha cutoff (hlmaterial `IMPOSTER_CUTOFF`).
pub const IMPOSTER_CUTOFF: f32 = 0.5;

const OVERLAY: [&str; 14] = ["feature", "complexion", "freckle", "cavity", "comp_", "makeup", "detail", "eyebrow", "haircap", "beardcap", "dirt", "wet", "snow", "blood"];

fn is_overlay(p: &str) -> bool {
    let l = p.to_lowercase();
    OVERLAY.iter().any(|o| l.contains(o))
}

/// Texture parameters as hlconv's `MatInfo` holds them: (param, texture object name), ordinal-sorted by param.
fn mat_textures(m: &Material) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = m
        .textures
        .iter()
        .filter_map(|(k, t, _)| {
            let t = t.as_ref()?;
            let leaf = t.rsplit('/').next().unwrap_or(t);
            Some((k.clone(), leaf.split('.').next().unwrap_or(leaf).to_owned()))
        })
        .collect();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v
}

fn tex_param<'a>(t: &'a [(String, String)], p: &str) -> Option<&'a str> {
    t.iter().find(|(k, _)| k.eq_ignore_ascii_case(p)).map(|(_, v)| v.as_str())
}

/// hlconv `Pick`: exact names, then substring (skipping overlays), then texture suffix.
fn pick<'a>(t: &'a [(String, String)], exact: &[&str], contains: &[&str], suffix: &str) -> Option<&'a str> {
    for e in exact {
        if let Some(x) = tex_param(t, e) {
            return Some(x);
        }
    }
    for (k, v) in t {
        if !is_overlay(k) && contains.iter().any(|c| k.to_lowercase().contains(c)) {
            return Some(v);
        }
    }
    for (k, v) in t {
        if !is_overlay(k) && v.to_uppercase().ends_with(suffix) {
            return Some(v);
        }
    }
    None
}

pub fn is_imposter(m: &Material) -> bool {
    let master = m.chain.last().map_or("", |c| c.name.as_str());
    master.to_lowercase().contains("crosshatch") && tex_param(&mat_textures(m), "Opacity").is_some()
}

/// Albedo RGB with alpha = 1 − Opacity.R (box-averaged when the mask is larger).
fn bake_imposter(d: &Rgba, mask: &Rgba) -> Rgba {
    let mut o = Rgba::new(d.w, d.h);
    let fx = (mask.w / d.w).max(1);
    let fy = (mask.h / d.h).max(1);
    let at = |img: &Rgba, x: u32, y: u32| {
        let (x, y) = (x.min(img.w - 1), y.min(img.h - 1));
        let i = ((y * img.w + x) * 4) as usize;
        [img.d[i], img.d[i + 1], img.d[i + 2], img.d[i + 3]]
    };
    for y in 0..d.h {
        for x in 0..d.w {
            let c = at(d, x, y);
            let mut sum = 0f32;
            let (mx0, my0) = ((x as u64 * mask.w as u64 / d.w as u64) as u32, (y as u64 * mask.h as u64 / d.h as u64) as u32);
            for j in 0..fy {
                for i in 0..fx {
                    sum += at(mask, mx0 + i, my0 + j)[0] as f32;
                }
            }
            let cover = 1.0 - sum / ((fx * fy) as f32 * 255.0);
            let a = (cover * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
            let k = ((y * d.w + x) * 4) as usize;
            o.d[k..k + 4].copy_from_slice(&[c[0], c[1], c[2], a]);
        }
    }
    o
}

fn coverage(img: &Rgba, cutoff: f32, scale: f32) -> f32 {
    let t = cutoff * 255.0;
    let n = img.d.iter().skip(3).step_by(4).filter(|&&a| a as f32 * scale >= t).count();
    n as f32 / (img.d.len() / 4) as f32
}

/// Mip chain whose alpha keeps level 0's coverage at `cutoff` (hlconv `CoverageMips`).
pub fn coverage_mips(top: Rgba, cutoff: f32) -> Vec<Rgba> {
    let target = coverage(&top, cutoff, 1.0);
    let mut chain = bcn::mips(top, true);
    for img in chain.iter_mut().skip(1) {
        let (mut lo, mut hi) = (0f32, 16f32);
        for _ in 0..24 {
            let mid = 0.5 * (lo + hi);
            if coverage(img, cutoff, mid) < target {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let s = 0.5 * (lo + hi);
        for a in img.d.iter_mut().skip(3).step_by(4) {
            *a = (*a as f32 * s + 0.5).clamp(0.0, 255.0) as u8;
        }
    }
    chain
}

fn write(m: &Material, kind: &str, sources: &[&str], img: Rgba, chain: Vec<Rgba>) -> Result<(super::Files, Value)> {
    let stem = format!("{}__{kind}", m.name);
    let alpha = img.d.iter().skip(3).step_by(4).any(|&a| a != 255);
    let (enc, fmt) = if alpha { (bcn::Kind::Bc3, VkFormat::Bc3Srgb) } else { (bcn::Kind::Bc1, VkFormat::Bc1RgbaSrgb) };
    let levels: Vec<Vec<u8>> = chain.iter().map(|l| bcn::encode(l, enc)).collect();
    let file = format!("{stem}.ktx2");
    let bytes = ktx2::write(fmt, img.w, img.h, &levels)?;
    let side = json!({
        "bake": kind, "material": m.path, "sources": sources, "file": file, "container": "ktx2",
        "gpu_format": fmt.name(), "srgb": true, "width": img.w, "height": img.h, "mips": chain.len(),
    });
    Ok((vec![(file, bytes), (format!("{stem}.json"), serde_json::to_vec_pretty(&side)?)], side))
}

/// Runs the bakes that apply to `m`. `texture(name)` returns a decoded texture of the material by object name.
pub fn run(m: &Material, texture: &dyn Fn(&str) -> Option<Texture>) -> Result<Vec<(String, Vec<u8>)>> {
    let tx = mat_textures(m);
    if !is_imposter(m) {
        return Ok(vec![]);
    }
    let base = pick(&tx, &["Base Color", "BaseColor", "Diffuse Map", "Diffuse", "Albedo", "Base Color Map"], &["diffuse", "basecolor", "base color", "albedo"], "_D");
    let opacity = tex_param(&tx, "Opacity");
    let (Some(base), Some(opacity)) = (base, opacity) else { return Ok(vec![]) };
    let (Some(d), Some(a)) = (texture(base), texture(opacity)) else { return Ok(vec![]) };
    let (d, a) = (decode_rgba(&d)?, decode_rgba(&a)?);
    let img = bake_imposter(&d, &a);
    let chain = coverage_mips(img.clone(), IMPOSTER_CUTOFF);
    Ok(write(m, "imposter", &[base, opacity], img, chain)?.0)
}
