//! Dev-only (rc109 room acoustics): how HL models sound between spaces.
//! 1. Census of every placed Wwise spatial-audio actor in every map (`AkSpatialAudioVolume` with its
//!    `Room` / `LateReverb` / `SurfaceReflectorSet` components, `AkAcousticPortal` and any actor
//!    carrying an `AkPortalComponent`): a histogram of every property HL sets on them (unset = the
//!    Wwise integration's default).
//! 2. `Init.bnk`: the bank version and the chunk list, plus the global-settings (STMG) chunk's
//!    size, so the project's obstruction / occlusion settings can be located.
//!
//! `cargo run -p hlassets --example acoustics_probe`
use std::collections::BTreeMap;

use hlassets::decode::level::{Gatherer, Options};
use hlassets::decode::math::D3;
use hlassets::props::Value;
use hlassets::zen::ObjRef;
use hlassets::{locate, provider::Provider, sfx::SfxCache};
use rayon::prelude::*;

fn scalar(v: &Value) -> Option<String> {
    Some(match v {
        Value::Bool(b) => b.to_string(),
        Value::Int(i) => i.to_string(),
        Value::UInt(i) => i.to_string(),
        Value::Float(f) => format!("{f}"),
        Value::Double(f) => format!("{f}"),
        Value::Byte(b) => b.to_string(),
        Value::Name(n) => n.clone(),
        Value::Str(s) => s.clone(),
        Value::Array(a) => format!("[array of {}]", a.len()),
        _ => return None,
    })
}

const SKIP: [&str; 6] = ["AttachParent", "RelativeLocation", "RelativeRotation", "RelativeScale3D", "BodyInstance", "PrimaryComponentTick"];

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let p = Provider::for_install(&install)?;

    // --- Init.bnk ---
    let sfx = SfxCache::open(&install)?;
    let init = sfx.bank_bytes("init")?;
    let mut pos = 0usize;
    println!("Init.bnk {} bytes", init.len());
    while pos + 8 <= init.len() {
        let tag = String::from_utf8_lossy(&init[pos..pos + 4]).to_string();
        let len = u32::from_le_bytes(init[pos + 4..pos + 8].try_into()?) as usize;
        if tag == "BKHD" {
            println!("  BKHD version {}", u32::from_le_bytes(init[pos + 8..pos + 12].try_into()?));
        }
        println!("  chunk {tag} {len} bytes");
        if tag == "ENVS" {
            // The project's obstruction / occlusion curves: for obstruction then occlusion, for
            // volume, low-pass and high-pass: u8 enabled, u8 scaling, u16 point count, then
            // (f32 x, f32 y, u32 interpolation) per point.
            let b = &init[pos + 8..pos + 8 + len];
            let mut o = 0usize;
            for kind in ["obstruction", "occlusion"] {
                for curve in ["volume", "lowpass", "highpass"] {
                    if o + 4 > b.len() {
                        break;
                    }
                    let (on, scaling, n) = (b[o], b[o + 1], u16::from_le_bytes([b[o + 2], b[o + 3]]) as usize);
                    o += 4;
                    let pts: Vec<String> = (0..n)
                        .filter_map(|k| {
                            let q = o + k * 12;
                            let x = f32::from_le_bytes(b.get(q..q + 4)?.try_into().ok()?);
                            let y = f32::from_le_bytes(b.get(q + 4..q + 8)?.try_into().ok()?);
                            let i = u32::from_le_bytes(b.get(q + 8..q + 12)?.try_into().ok()?);
                            Some(format!("({x}, {y}, interp {i})"))
                        })
                        .collect();
                    o += n * 12;
                    println!("  ENVS {kind} {curve}: enabled {on} scaling {scaling} points {}", pts.join(" "));
                }
            }
            println!("  ENVS parsed {o} of {} bytes", b.len());
        }
        pos += 8 + len;
    }

    // --- placed actors ---
    let maps: Vec<(u64, String)> = p.packages().filter(|(_, _, m)| *m).map(|(id, path, _)| (id, path.to_owned())).collect();
    let hits: Vec<(u64, String, Vec<(u32, String)>)> = maps
        .par_iter()
        .filter_map(|(id, path)| {
            let h = p.header_uncached(*id).ok()?;
            let idx: Vec<(u32, String)> = (0..h.exports.len())
                .filter(|&i| !h.exports[i].is_template() && h.exports[i].data_offset != u64::MAX)
                .filter_map(|i| {
                    let c = p.class_name(&h, i);
                    matches!(c.as_str(), "AkSpatialAudioVolume" | "AkAcousticPortal" | "AkPortalComponent" | "AkRoomComponent" | "AkLateReverbComponent" | "AkSurfaceReflectorSetComponent").then(|| (i as u32, c))
                })
                .collect();
            (!idx.is_empty()).then(|| (*id, path.clone(), idx))
        })
        .collect();
    let mut g = Gatherer::new(&p, Options { world_mode: true, radius_cm: None, origin: D3::ZERO, no_placement: false });
    // class -> prop -> value -> count
    let mut hist: BTreeMap<String, BTreeMap<String, BTreeMap<String, usize>>> = BTreeMap::new();
    let mut count: BTreeMap<String, usize> = BTreeMap::new();
    let mut occl: BTreeMap<String, usize> = BTreeMap::new();
    let mut portal_owner: BTreeMap<String, usize> = BTreeMap::new();
    let mut closed_maps: BTreeMap<String, usize> = BTreeMap::new();
    for (pkg, level, idx) in &hits {
        let h = p.header_uncached(*pkg)?;
        for (i, cls) in idx {
            let r = ObjRef::Export { pkg: *pkg, index: *i };
            let Some(o) = g.obj(r) else { continue };
            *count.entry(cls.clone()).or_default() += 1;
            let e = hist.entry(cls.clone()).or_default();
            for prop in &o.props.0 {
                if SKIP.contains(&prop.name.as_str()) {
                    continue;
                }
                let val = scalar(&prop.value).unwrap_or_else(|| "<obj/struct>".into());
                *e.entry(prop.name.clone()).or_default().entry(val).or_default() += 1;
            }
            if cls == "AkSurfaceReflectorSetComponent" {
                for poly in o.props.array("AcousticPolys").unwrap_or(&[]).iter().filter_map(Value::as_struct) {
                    let v = poly.f32("Occlusion").map(|x| format!("{x}")).unwrap_or("unset".into());
                    *occl.entry(v).or_default() += 1;
                }
            }
            if cls == "AkPortalComponent" {
                // Which actor carries it (the outer export's class).
                let oc = match p.outer_of(r) {
                    ObjRef::Export { index, .. } => p.class_name(&h, index as usize),
                    _ => "?".into(),
                };
                *portal_owner.entry(oc).or_default() += 1;
                if o.props.name("InitialState").is_some_and(|s| s.ends_with("Closed")) {
                    let short = level.rsplit('/').next().unwrap_or(level).to_owned();
                    *closed_maps.entry(short).or_default() += 1;
                }
            }
        }
    }
    println!("\nmaps with spatial audio actors: {}", hits.len());
    for (c, n) in &count {
        println!("\n== {c}: {n} placed");
        for (prop, vals) in &hist[c] {
            let mut v: Vec<(&String, &usize)> = vals.iter().collect();
            v.sort_by(|a, b| b.1.cmp(a.1));
            let s: Vec<String> = v.iter().take(12).map(|(k, n)| format!("{k} x{n}")).collect();
            println!("  {prop:36} {}", s.join(", "));
        }
    }
    println!("\nsurface poly Occlusion values: {occl:?}");
    println!("AkPortalComponent owners: {portal_owner:?}");
    println!("closed-at-start portals per map: {closed_maps:?}");
    Ok(())
}
