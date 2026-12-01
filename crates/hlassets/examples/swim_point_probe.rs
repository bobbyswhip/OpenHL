//! Dev-only, temporary (worldfeat swim verification pass, 2026-10-02): scan the Black Lake's
//! depth/coast texture for a point that is genuinely swimmable (depth comfortably over head
//! height) but still near shore (small coast distance), plus the nearest dry-land point right
//! next to it, so a bot can walk in, swim, and walk back out over a short, known distance.
//! Deleted after use, same posture as `water_shore_probe.rs`.
use std::{fs, path::PathBuf};

use hlassets::export::ktx2;

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let water_json = args.first().expect("usage: swim_point_probe <water.json> <textures_dir> [kind=lake]");
    let tex_dir = PathBuf::from(args.get(1).expect("textures dir"));
    let kind = args.get(2).map(String::as_str).unwrap_or("lake");

    let v: serde_json::Value = serde_json::from_slice(&fs::read(water_json)?)?;
    let body = v["bodies"].as_array().unwrap().iter().find(|b| b["kind"] == kind).unwrap_or_else(|| panic!("no {kind} body"));
    let name = body["name"].as_str().unwrap();
    let surface_y = body["surface_y"].as_f64().unwrap();
    let data = &body["data"];
    let file = data["file"].as_str().unwrap();
    let min_x = data["min_xz"][0].as_f64().unwrap();
    let min_z = data["min_xz"][1].as_f64().unwrap();
    let size_m = data["size_m"].as_f64().unwrap();
    let texels = data["texels"].as_u64().unwrap() as u32;
    let depth_scale_m = data["depth_scale_m"].as_f64().unwrap();
    let coast_range_m = data["coast_range_m"].as_f64().unwrap();

    let bytes = fs::read(tex_dir.join(file))?;
    let info = ktx2::read_info(&bytes)?;
    assert_eq!((info.width, info.height), (texels, texels), "unexpected level0 size");
    let (off, len) = info.levels[0];
    let px = &bytes[off..off + len];
    assert_eq!(len, (texels * texels * 4) as usize);

    let decode = |u: u32, v: u32| -> (f64, f64, f64, f64) {
        let i = ((v * texels + u) * 4) as usize;
        let r = px[i] as f64 / 255.0;
        let g = px[i + 1] as f64 / 255.0;
        let depth_m = r * r * depth_scale_m;
        let coast_m = (g - 0.5) * 2.0 * coast_range_m;
        let wx = min_x + (u as f64 + 0.5) / texels as f64 * size_m;
        let wz = min_z + (v as f64 + 0.5) / texels as f64 * size_m;
        (wx, wz, depth_m, coast_m)
    };

    // Swim point: genuinely over head (>= 1.8 m), but as close to shore as such a point gets
    // (smallest coast_m among the deep-enough texels) — "near shore", not open water.
    let mut swim: Option<(f64, f64, f64, f64)> = None;
    for vv in 0..texels {
        for uu in 0..texels {
            let (wx, wz, depth_m, coast_m) = decode(uu, vv);
            if coast_m > 0.0 && depth_m >= 1.8 && swim.is_none_or(|s| coast_m < s.3) {
                swim = Some((wx, wz, depth_m, coast_m));
            }
        }
    }
    // Dry land nearest the swim point just found (for an exit-to-shore target), not just any
    // land anywhere in the body.
    let mut land: Option<(f64, f64, f64, f64)> = None; // (wx, wz, coast_m, dist_to_swim)
    if let Some((swx, swz, ..)) = swim {
        for vv in 0..texels {
            for uu in 0..texels {
                let (wx, wz, _depth_m, coast_m) = decode(uu, vv);
                if coast_m < -0.3 {
                    let d = ((wx - swx).powi(2) + (wz - swz).powi(2)).sqrt();
                    if land.is_none_or(|l| d < l.3) {
                        land = Some((wx, wz, coast_m, d));
                    }
                }
            }
        }
    }

    println!("body: {name} (surface_y {surface_y:.2})");
    match swim {
        Some((wx, wz, depth_m, coast_m)) => println!("swim point: x={wx:.2} z={wz:.2} depth={depth_m:.2}m coast={coast_m:.2}m surface_y={surface_y:.2}"),
        None => println!("no texel found with depth >= 1.8m"),
    }
    match land {
        Some((wx, wz, coast_m, d)) => println!("nearest shore/exit point ({d:.1} m from the swim point): x={wx:.2} z={wz:.2} coast={coast_m:.2}m"),
        None => println!("no dry-land texel found"),
    }
    // A handful of shallower waypoints between the two, for a believable "wade in" path:
    // reuse the swim point's (x,z) direction from the lake centre isn't needed — print three
    // depth bands near the swim point's coast distance band for a short in/out walk.
    let mut bands: Vec<(f64, (f64, f64, f64, f64))> = vec![];
    for vv in 0..texels {
        for uu in 0..texels {
            let (wx, wz, depth_m, coast_m) = decode(uu, vv);
            if coast_m > 0.0 && (0.2..=1.2).contains(&depth_m) {
                if let Some((swx, swz, ..)) = swim {
                    let d = ((wx - swx).powi(2) + (wz - swz).powi(2)).sqrt();
                    if bands.is_empty() || d < bands[0].0 {
                        bands = vec![(d, (wx, wz, depth_m, coast_m))];
                    }
                }
            }
        }
    }
    if let Some((d, (wx, wz, depth_m, coast_m))) = bands.first() {
        println!("nearest shallow wade point to the swim point ({d:.1} m away): x={wx:.2} z={wz:.2} depth={depth_m:.2}m coast={coast_m:.2}m");
    }
    Ok(())
}
