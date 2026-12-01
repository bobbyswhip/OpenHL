//! Dev-only, temporary: scan the Black Lake's depth/coast texture (from a cached
//! water.json + its ktx2 sidecar) for a true shallow shore texel, print world x,z,
//! depth, surface_y. Deleted after use (M8 swim verification pass).
use std::{fs, path::PathBuf};

use hlassets::export::ktx2;

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let water_json = args.first().expect("usage: water_shore_probe <water.json> <textures_dir>");
    let tex_dir = PathBuf::from(args.get(1).expect("textures dir"));

    let v: serde_json::Value = serde_json::from_slice(&fs::read(water_json)?)?;
    let lake = v["bodies"].as_array().unwrap().iter().find(|b| b["kind"] == "lake").expect("no lake body");
    let surface_y = lake["surface_y"].as_f64().unwrap();
    let data = &lake["data"];
    let file = data["file"].as_str().unwrap();
    let min_x = data["min_xz"][0].as_f64().unwrap();
    let min_z = data["min_xz"][1].as_f64().unwrap();
    let size_m = data["size_m"].as_f64().unwrap();
    let texels = data["texels"].as_u64().unwrap() as u32;
    let depth_scale_m = data["depth_scale_m"].as_f64().unwrap();
    let coast_range_m = data["coast_range_m"].as_f64().unwrap();
    let center_x = lake["center_xz"][0].as_f64().unwrap();
    let center_z = lake["center_xz"][1].as_f64().unwrap();

    let bytes = fs::read(tex_dir.join(file))?;
    let info = ktx2::read_info(&bytes)?;
    assert_eq!((info.width, info.height), (texels, texels), "unexpected level0 size");
    // Levels are stored smallest-first in bytes but indexed largest-first; level 0 = full res.
    let (off, len) = info.levels[0];
    let px = &bytes[off..off + len];
    assert_eq!(len, (texels * texels * 4) as usize);

    // Want: inside the water (G > 0.5, i.e. signed_coast_m > 0) but close to shore
    // (small positive coast distance) and shallow (small positive depth_m). Search for
    // the texel minimizing coast distance among texels with 0.2 <= depth_m <= 1.2,
    // preferring the one nearest the lake's own centre->boathouse quadrant so the pick
    // is a real walkable shore, not a mid-lake shallow sandbar.
    let mut best: Option<(f64, u32, u32, f64, f64)> = None; // (coast_m, x, z-index, depth_m, score)
    for v in 0..texels {
        for u in 0..texels {
            let i = ((v * texels + u) * 4) as usize;
            let r = px[i] as f64 / 255.0;
            let g = px[i + 1] as f64 / 255.0;
            let depth_m = r * r * depth_scale_m;
            let coast_m = (g - 0.5) * 2.0 * coast_range_m;
            if coast_m > 0.0 && coast_m < 6.0 && (0.15..=1.3).contains(&depth_m) {
                let wx = min_x + (u as f64 + 0.5) / texels as f64 * size_m;
                let wz = min_z + (v as f64 + 0.5) / texels as f64 * size_m;
                // Prefer the boathouse quadrant (south-west of centre, matching the
                // existing perf screenshot spots around x=170..210, z=-240..-275).
                let dist_to_boathouse = ((wx - 190.0).powi(2) + (wz - -255.0).powi(2)).sqrt();
                let score = coast_m + dist_to_boathouse * 0.01;
                if best.is_none_or(|b| score < b.4) {
                    best = Some((coast_m, u, v, depth_m, score));
                }
            }
        }
    }
    let (coast_m, u, vv, depth_m, _) = best.expect("no shallow shore texel found");
    let wx = min_x + (u as f64 + 0.5) / texels as f64 * size_m;
    let wz = min_z + (vv as f64 + 0.5) / texels as f64 * size_m;
    println!(
        "shore point: x={wx:.2} z={wz:.2} surface_y={surface_y:.2} depth_m={depth_m:.2} coast_m={coast_m:.2} (lake centre {center_x:.1},{center_z:.1})"
    );
    // A point a bit further from shore (deeper) along the shore->centre vector, for the swim leg.
    let dx = center_x - wx;
    let dz = center_z - wz;
    let n = (dx * dx + dz * dz).sqrt();
    let (ux, uz) = (dx / n, dz / n);
    println!(
        "swim-out point (~6m toward centre): x={:.2} z={:.2}",
        wx + ux * 6.0,
        wz + uz * 6.0
    );

    // A genuinely-deep (swim, not wade) point near the shore point: smallest distance
    // from the shore texel among texels with depth_m in [2.5, 5.0] (well past any rock
    // ledge / collision-vs-depth-texture slop near the shore).
    let mut deep: Option<(f64, u32, u32, f64)> = None; // (dist, u, v, depth_m)
    for vv2 in 0..texels {
        for u2 in 0..texels {
            let i = ((vv2 * texels + u2) * 4) as usize;
            let r = px[i] as f64 / 255.0;
            let depth_m = r * r * depth_scale_m;
            if (2.5..=5.0).contains(&depth_m) {
                let dist = (((u2 as f64) - (u as f64)).powi(2) + ((vv2 as f64) - (vv as f64)).powi(2)).sqrt();
                if deep.is_none_or(|d| dist < d.0) {
                    deep = Some((dist, u2, vv2, depth_m));
                }
            }
        }
    }
    // Radial scan straight toward the lake centre: the first distance where depth stays
    // >= 3 m for several consecutive metres (avoids a one-texel noise spike / a rock ledge
    // right at the shore).
    let sample_depth = |wx: f64, wz: f64| -> f64 {
        let uu = ((wx - min_x) / size_m * texels as f64) as i64;
        let vv3 = ((wz - min_z) / size_m * texels as f64) as i64;
        if uu < 0 || vv3 < 0 || uu >= texels as i64 || vv3 >= texels as i64 {
            return -1.0;
        }
        let i = ((vv3 as u32 * texels + uu as u32) * 4) as usize;
        let r = px[i] as f64 / 255.0;
        r * r * depth_scale_m
    };
    let mut radial: Option<(f64, f64, f64)> = None; // (dist, wx, wz)
    let mut d = 2.0;
    while d <= 60.0 {
        let wx2 = wx + ux * d;
        let wz2 = wz + uz * d;
        let ok = (0..3).all(|k| sample_depth(wx2 + ux * k as f64 * 0.5, wz2 + uz * k as f64 * 0.5) >= 3.0);
        if ok {
            radial = Some((d, wx2, wz2));
            break;
        }
        d += 1.0;
    }
    match radial {
        Some((d, rwx, rwz)) => println!("radial deep point (toward centre, {d:.0} m out): x={rwx:.2} z={rwz:.2}"),
        None => println!("radial deep point: none found within 60 m toward centre"),
    }

    if let Some((_, du, dv, ddepth)) = deep {
        let dwx = min_x + (du as f64 + 0.5) / texels as f64 * size_m;
        let dwz = min_z + (dv as f64 + 0.5) / texels as f64 * size_m;
        println!("deep swim point: x={dwx:.2} z={dwz:.2} depth_m={ddepth:.2}");
    } else {
        println!("deep swim point: none found nearby");
    }

    // Nearest dry-land texel (G < 0.5, i.e. outside the water polygon) to the shore texel.
    let mut land: Option<(f64, u32, u32, f64)> = None; // (dist, u, v, coast_m)
    for vv2 in 0..texels {
        for u2 in 0..texels {
            let i = ((vv2 * texels + u2) * 4) as usize;
            let g = px[i + 1] as f64 / 255.0;
            let coast_m2 = (g - 0.5) * 2.0 * coast_range_m;
            if coast_m2 < -0.3 {
                let dist = (((u2 as f64) - (u as f64)).powi(2) + ((vv2 as f64) - (vv as f64)).powi(2)).sqrt();
                if land.is_none_or(|l| dist < l.0) {
                    land = Some((dist, u2, vv2, coast_m2));
                }
            }
        }
    }
    if let Some((_, lu, lv, lcoast)) = land {
        let lwx = min_x + (lu as f64 + 0.5) / texels as f64 * size_m;
        let lwz = min_z + (lv as f64 + 0.5) / texels as f64 * size_m;
        println!("dry land point: x={lwx:.2} z={lwz:.2} coast_m={lcoast:.2}");
    } else {
        println!("dry land point: none found nearby");
    }
    Ok(())
}
