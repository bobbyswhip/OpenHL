//! HL room reverb data (polish ledger "AkRoom reverb"): each `AkSpatialAudioVolume` names a Wwise
//! aux bus ([`crate::export::ak_rooms`]); the bus lives in `Init.bnk` (HIRC type 18: ShortID = FNV
//! of its name, bus level prop 5) and holds a Convolution Reverb FX share set (type 16, plugin
//! 0x7F: parameters then the impulse response's media id) whose IR sits embedded in
//! `reverb_<bus>_akb.bnk`. The IR is Audiokinetic's pre-processed float format (256-byte header,
//! `frames` at u32 index 8, then `channels` planar runs of `frames` f32 at the bank's sample
//! rate); we cannot convolve it, so the reverb time (RT60) is measured from its decay envelope
//! and drives a parametric reverb on the client. Nothing here ships HL data: it is derived from the
//! player's install and cached under the runtime cache.
//!
//! rc109: also the project's obstruction / occlusion curves (`Init.bnk` chunk `ENVS`, [`ObsOcc`]):
//! what Wwise Spatial Audio applies to a sound diffracted round a portal (obstruction) and to one
//! heard through a wall (occlusion = the rooms' transmission loss).

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::export::ak_rooms::{self, Portal, Room};
use crate::provider::Provider;
use crate::sfx::SfxCache;
use crate::wwise::names::fnv;

/// Bump when the derivation changes (2: rc109, the sweep's room / portal fields; 3: rc110, the
/// door in each portal).
pub const VERSION: u32 = 4;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct BusAcoustics {
    /// The bus's own level (Wwise prop 5), dB.
    pub level_db: f32,
    /// The convolution FX's first parameter, ms (pre-delay).
    pub predelay_ms: f32,
    /// Reverb time measured from the impulse response, seconds.
    pub rt60_s: f32,
}

#[derive(Serialize, Deserialize, Default)]
pub struct ReverbData {
    pub version: u32,
    pub rooms: Vec<Room>,
    pub buses: BTreeMap<String, BusAcoustics>,
    /// rc109: HL's acoustic portals ([`ak_rooms::Portal`]).
    #[serde(default)]
    pub portals: Vec<Portal>,
    /// rc109: the project's obstruction / occlusion curves (`None`: not found in `Init.bnk`).
    #[serde(default)]
    pub envs: Option<ObsOcc>,
}

/// One Wwise conversion curve of `ENVS`: x 0..100 (obstruction / occlusion %) -> y, per segment
/// interpolation (Wwise `AkCurveInterpolation`), with the curve's scaling (2 = dB).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
pub struct EnvCurve {
    pub enabled: bool,
    pub scaling: u8,
    /// (x, y, interpolation of the segment that starts here).
    pub points: Vec<(f32, f32, u32)>,
}

/// Wwise's curve shapes on t in 0..1. Linear (4) and the reciprocal sine (7) are what HL's own
/// curves use; the rest follow the shape names (approximations).
fn shape(interp: u32, t: f32) -> f32 {
    use std::f32::consts::FRAC_PI_2;
    match interp {
        0 => 1.0 - (1.0 - t).powi(3),
        1 => (t * FRAC_PI_2).sin(),
        2 => 1.0 - (1.0 - t).powf(1.41),
        3 => 0.5 + (2.0 * t - 1.0).clamp(-1.0, 1.0).asin() / std::f32::consts::PI,
        5 => 0.5 - 0.5 * (t * std::f32::consts::PI).cos(),
        6 => t.powf(1.41),
        7 => 1.0 - (t * FRAC_PI_2).cos(),
        8 => t.powi(3),
        9 => 0.0,
        _ => t,
    }
}

impl EnvCurve {
    /// The curve's raw value at `x`.
    pub fn at(&self, x: f32) -> f32 {
        let p = &self.points;
        let Some(first) = p.first() else { return 0.0 };
        if x <= first.0 {
            return first.1;
        }
        for w in p.windows(2) {
            let (a, b) = (w[0], w[1]);
            if x <= b.0 {
                let t = if b.0 > a.0 { (x - a.0) / (b.0 - a.0) } else { 1.0 };
                return a.1 + (b.1 - a.1) * shape(a.2, t.clamp(0.0, 1.0));
            }
        }
        p.last().map_or(0.0, |l| l.1)
    }

    /// A volume curve's level at `x` (dB, `f32::NEG_INFINITY` = silent). dB-scaled curves store
    /// linear gain minus one (HL's obstruction end point -0.7488 = -12.0 dB), others dB.
    pub fn db(&self, x: f32) -> f32 {
        if !self.enabled {
            return 0.0;
        }
        let y = self.at(x);
        if self.scaling == 2 {
            let g = 1.0 + y;
            if g <= 1e-6 { f32::NEG_INFINITY } else { 20.0 * g.log10() }
        } else {
            y
        }
    }

    /// A low-pass curve's Wwise LPF value (0..100) at `x`.
    pub fn lpf(&self, x: f32) -> f32 {
        if self.enabled { self.at(x).clamp(0.0, 100.0) } else { 0.0 }
    }
}

/// Wwise's obstruction and occlusion curves: volume, low-pass, high-pass each.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
pub struct ObsOcc {
    pub obstruction: [EnvCurve; 3],
    pub occlusion: [EnvCurve; 3],
}

/// The `ENVS` chunk of `Init.bnk`: for obstruction then occlusion, volume / LPF / HPF curves of
/// (u8 enabled, u8 scaling, u16 count, count x (f32 x, f32 y, u32 interpolation)).
pub fn parse_envs(bank: &[u8]) -> Option<ObsOcc> {
    let mut pos = 0usize;
    while pos + 8 <= bank.len() {
        let len = u32::from_le_bytes(bank[pos + 4..pos + 8].try_into().ok()?) as usize;
        if &bank[pos..pos + 4] == b"ENVS" {
            let b = bank.get(pos + 8..pos + 8 + len)?;
            let mut o = 0usize;
            let mut curves: Vec<EnvCurve> = vec![];
            for _ in 0..6 {
                let h = b.get(o..o + 4)?;
                let n = u16::from_le_bytes([h[2], h[3]]) as usize;
                o += 4;
                let mut points = vec![];
                for _ in 0..n {
                    let q = b.get(o..o + 12)?;
                    points.push((f32::from_le_bytes(q[0..4].try_into().ok()?), f32::from_le_bytes(q[4..8].try_into().ok()?), u32::from_le_bytes(q[8..12].try_into().ok()?)));
                    o += 12;
                }
                curves.push(EnvCurve { enabled: h[0] != 0, scaling: h[1], points });
            }
            let mut it = curves.into_iter();
            let mut three = || -> Option<[EnvCurve; 3]> { Some([it.next()?, it.next()?, it.next()?]) };
            return Some(ObsOcc { obstruction: three()?, occlusion: three()? });
        }
        pos += 8 + len;
    }
    None
}

struct Hirc<'a> {
    objs: Vec<(u8, u32, &'a [u8])>,
}

fn hirc(b: &[u8]) -> Result<Hirc<'_>> {
    let mut pos = 0usize;
    let mut start = None;
    while pos + 8 <= b.len() {
        let len = u32::from_le_bytes(b[pos + 4..pos + 8].try_into().unwrap()) as usize;
        if &b[pos..pos + 4] == b"HIRC" {
            start = Some(pos + 8);
            break;
        }
        pos += 8 + len;
    }
    let h = start.context("no HIRC chunk")?;
    let count = u32::from_le_bytes(b[h..h + 4].try_into().unwrap()) as usize;
    let mut p = h + 4;
    let mut objs = Vec::with_capacity(count);
    for _ in 0..count {
        if p + 9 > b.len() {
            bail!("HIRC truncated");
        }
        let ty = b[p];
        let size = u32::from_le_bytes(b[p + 1..p + 5].try_into().unwrap()) as usize;
        if size < 4 || p + 5 + size > b.len() {
            bail!("HIRC object runs past end");
        }
        let id = u32::from_le_bytes(b[p + 5..p + 9].try_into().unwrap());
        objs.push((ty, id, &b[p + 9..p + 5 + size]));
        p += 5 + size;
    }
    Ok(Hirc { objs })
}

fn f32_at(b: &[u8], i: usize) -> Option<f32> {
    Some(f32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?))
}

fn u32_at(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?))
}

/// Reverb time (s, -60 dB) of a planar float IR: the first channel's RMS envelope (1024-sample
/// windows), a least-squares line through the windows between 5 and 35 dB under the peak.
pub fn measure_rt60(ir: &[f32], rate: f32) -> Option<f32> {
    const W: usize = 1024;
    if ir.len() < W * 8 {
        return None;
    }
    let env: Vec<f32> = ir.chunks_exact(W).map(|c| 10.0 * (c.iter().map(|x| x * x).sum::<f32>() / W as f32 + 1e-14).log10()).collect();
    let (pk, peak) = env.iter().copied().enumerate().fold((0, f32::MIN), |a, (i, v)| if v > a.1 { (i, v) } else { a });
    let pts: Vec<(f32, f32)> = env.iter().enumerate().skip(pk).take_while(|(_, v)| **v > peak - 35.0).filter(|(_, v)| **v <= peak - 5.0).map(|(i, v)| (i as f32 * W as f32 / rate, *v)).collect();
    if pts.len() < 4 {
        return None;
    }
    let n = pts.len() as f32;
    let (sx, sy) = pts.iter().fold((0.0, 0.0), |a, p| (a.0 + p.0, a.1 + p.1));
    let (mx, my) = (sx / n, sy / n);
    let (num, den) = pts.iter().fold((0.0, 0.0), |a, p| (a.0 + (p.0 - mx) * (p.1 - my), a.1 + (p.0 - mx) * (p.0 - mx)));
    let slope = num / den.max(1e-9); // dB per second (negative)
    (slope < -1.0).then(|| (-60.0 / slope).clamp(0.15, 10.0))
}

/// Derives one bus's acoustics from `Init.bnk` and its `reverb_<bus>_akb` bank.
pub fn bus_acoustics(cache: &SfxCache, init: &[u8], bus: &str) -> Result<BusAcoustics> {
    let h = hirc(init)?;
    let id = fnv(bus);
    let (_, _, body) = h.objs.iter().find(|(t, i, _)| *t == 18 && *i == id).with_context(|| format!("aux bus {bus} not in Init.bnk"))?;
    // Properties: u8 count at 4 (after the parent id), ids, then f32 values (observed layout, all 42 buses).
    let n = *body.get(4).context("short bus")? as usize;
    let mut level_db = 0.0;
    for k in 0..n.min(8) {
        if body.get(5 + k) == Some(&5) {
            level_db = f32_at(body, 5 + n + k * 4).unwrap_or(0.0);
        }
    }
    // The FX share set: the first 4-byte window naming a type-16 object.
    let sets: std::collections::HashMap<u32, &[u8]> = h.objs.iter().filter(|(t, _, _)| *t == 16).map(|(_, i, b)| (*i, *b)).collect();
    let fx = (0..body.len().saturating_sub(3)).find_map(|i| sets.get(&u32_at(body, i)?).copied()).with_context(|| format!("aux bus {bus} has no FX share set"))?;
    // Share set body (id already stripped): plugin id(4), param size(4), params, then the media list.
    let plugin = u32_at(fx, 0).unwrap_or(0);
    if plugin & 0xFFFF != 3 || (plugin >> 16) != 0x7F {
        bail!("aux bus {bus}: FX plugin {plugin:#x} is not a convolution reverb");
    }
    let size = u32_at(fx, 4).unwrap_or(0) as usize;
    let predelay_ms = f32_at(fx, 8).unwrap_or(0.0).clamp(0.0, 250.0);
    // After the params: u8 media count, then (u8 index, u32 media id) entries.
    let m = 8 + size;
    let media = (fx.get(m) == Some(&1)).then(|| u32_at(fx, m + 2)).flatten().with_context(|| format!("aux bus {bus}: no IR media"))?;
    let bank = cache.bank(&format!("reverb_{}_akb", bus.to_ascii_lowercase()))?;
    let wem = cache.media_bytes(&bank, media)?;
    let frames = u32_at(&wem, 32).unwrap_or(0) as usize;
    let rate = u32_at(&wem, 8).unwrap_or(48000) as f32;
    let floats: Vec<f32> = wem.get(256..).unwrap_or(&[]).chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
    if frames == 0 || floats.len() < frames {
        bail!("aux bus {bus}: IR header {frames} frames vs {} floats", floats.len());
    }
    let rt60_s = measure_rt60(&floats[..frames], rate).with_context(|| format!("aux bus {bus}: IR has no measurable decay"))?;
    Ok(BusAcoustics { level_db, predelay_ms, rt60_s })
}

/// The rooms plus every referenced bus's acoustics, cached at `cache` (one background sweep).
pub fn load_or_scan(p: &Provider, sfx: &SfxCache, cache: &Path) -> Result<(ReverbData, bool)> {
    if let Some(d) = load_cached(cache) {
        return Ok((d, true));
    }
    let ((rooms, portals), _) = ak_rooms::load_or_scan(p, &cache.with_file_name("ak_rooms.json"))?;
    let init = sfx.bank_bytes("init")?;
    let mut buses = BTreeMap::new();
    let mut failed = std::collections::HashSet::new();
    for r in rooms.iter().filter(|r| !r.bus.is_empty()) {
        if buses.contains_key(&r.bus) || failed.contains(&r.bus) {
            continue;
        }
        match bus_acoustics(sfx, &init, &r.bus) {
            Ok(a) => {
                buses.insert(r.bus.clone(), a);
            }
            Err(e) => {
                eprintln!("reverb: {e:#}");
                failed.insert(r.bus.clone());
            }
        }
    }
    let envs = parse_envs(&init);
    let data = ReverbData { version: VERSION, rooms, buses, portals, envs };
    if let Some(d) = cache.parent() {
        std::fs::create_dir_all(d).ok();
    }
    crate::cache::write_file_atomic(cache, &serde_json::to_vec(&data)?).with_context(|| format!("writing {}", cache.display()))?;
    Ok((data, false))
}

pub fn load_cached(cache: &Path) -> Option<ReverbData> {
    let d = serde_json::from_slice::<ReverbData>(&std::fs::read(cache).ok()?).ok()?;
    (d.version == VERSION && ak_rooms::load_cached(&cache.with_file_name("ak_rooms.json")).is_some()).then_some(d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rt60_of_an_exponential_decay() {
        // 30 dB per second of energy decay -> RT60 2 s.
        let rate = 48000.0f32;
        let k = 30.0 / 20.0 * std::f32::consts::LN_10;
        let ir: Vec<f32> = (0..96000).map(|i| (-(i as f32) / rate * k).exp() * if i % 2 == 0 { 1.0 } else { -1.0 }).collect();
        let rt = measure_rt60(&ir, rate).unwrap();
        assert!((rt - 2.0).abs() < 0.15, "{rt}");
    }

    #[test]
    fn envs_chunk_parses_and_scales_db() {
        // Synthetic bank: a BKHD chunk, then ENVS with six two-point curves.
        let mut envs = vec![];
        for (on, scaling, y1, interp) in [(1u8, 2u8, -0.5f32, 4u32), (1, 0, 50.0, 4), (0, 0, 0.0, 4), (1, 2, -1.0, 7), (1, 0, 60.0, 4), (0, 0, 100.0, 4)] {
            envs.extend_from_slice(&[on, scaling]);
            envs.extend_from_slice(&2u16.to_le_bytes());
            for (x, y, i) in [(0.0f32, 0.0f32, interp), (100.0, y1, 4)] {
                envs.extend_from_slice(&x.to_le_bytes());
                envs.extend_from_slice(&y.to_le_bytes());
                envs.extend_from_slice(&i.to_le_bytes());
            }
        }
        let mut bank = b"BKHD".to_vec();
        bank.extend_from_slice(&4u32.to_le_bytes());
        bank.extend_from_slice(&140u32.to_le_bytes());
        bank.extend_from_slice(b"ENVS");
        bank.extend_from_slice(&(envs.len() as u32).to_le_bytes());
        bank.extend_from_slice(&envs);
        let e = parse_envs(&bank).unwrap();
        assert!((e.obstruction[0].db(100.0) - (-6.02)).abs() < 0.05);
        assert!((e.obstruction[1].lpf(50.0) - 25.0).abs() < 1e-4);
        assert_eq!(e.obstruction[2].lpf(100.0), 0.0, "disabled curve");
        assert_eq!(e.occlusion[0].db(100.0), f32::NEG_INFINITY);
        // Reciprocal sine: slow start (half way is only 29% of the way down).
        assert!((e.occlusion[0].at(50.0) - (-0.2929)).abs() < 1e-3);
        assert_eq!(e.obstruction[0].db(0.0), 0.0);
    }
}
