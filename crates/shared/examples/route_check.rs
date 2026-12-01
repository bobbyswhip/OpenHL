//! Headless flight-route check against the server's world collision (render-7's broom route).
//!
//! ```text
//! cargo run --release -p shared --features worldcol --example route_check -- <world dir> <route file>
//! ```
//!
//! The route file has one waypoint per line, `x y z` (Bevy metres; `#` comments). For every
//! segment, the colliders of every region whose bounds come within the corridor are built
//! exactly as the server builds them (`build_tier_colliders`: meshes + terrain). The checks are:
//! - the segment itself, and four parallel segments offset by the corridor half-width
//!   (left / right / up / down), plus 20 % overshoot (the bot flies by time, not to a point);
//! - a downward ray every 25 m for the clearance above the ground.
//!
//! Regions whose detail tier has no `level.json` yet (`--direct` caches materialise tiers
//! lazily) can't be ray-cast. Their bounds are checked instead (conservative: a segment below
//! such a region's top is reported as UNKNOWN). Exit code 1 if any segment hits or is unknown.

use std::path::{Path, PathBuf};

use avian3d::prelude::*;
use bevy::prelude::*;
use shared::worldcol::{MeshCache, WorldIndex, build_tier_colliders};

const HALF_WIDTH: f32 = 12.0;
const OVERSHOOT: f32 = 0.2;
const CLEAR_STEP: f32 = 25.0;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!("usage: route_check <world dir> <route file>");
        std::process::exit(2);
    }
    let world = WorldIndex::load(Path::new(&args[1])).unwrap_or_else(|e| panic!("{e}"));
    let pts: Vec<Vec3> = std::fs::read_to_string(&args[2])
        .expect("route file")
        .lines()
        .map(|l| l.split('#').next().unwrap_or("").trim())
        .filter(|l| !l.is_empty())
        .map(|l| {
            let v: Vec<f32> = l.split_whitespace().map(|x| x.parse().expect("number")).collect();
            Vec3::new(v[0], v[1], v[2])
        })
        .collect();
    let mut cache = MeshCache::default();
    let mut built: std::collections::HashMap<PathBuf, Vec<(Collider, Transform)>> = Default::default();
    let mut bad = false;
    for (i, w) in pts.windows(2).enumerate() {
        let (a, b0) = (w[0], w[1]);
        let b = b0 + (b0 - a) * OVERSHOOT;
        let lo = a.min(b) - Vec3::splat(HALF_WIDTH + 5.0);
        let hi = a.max(b) + Vec3::splat(HALF_WIDTH + 5.0);
        // Ground under the corridor too (clearance rays go 400 m down).
        let lo_ground = Vec3::new(lo.x, lo.y - 400.0, lo.z);
        let mut cols: Vec<&(Collider, Transform)> = vec![];
        let mut unknown: Vec<String> = vec![];
        let keys: Vec<(String, Option<PathBuf>, (Vec3, Vec3))> = world
            .regions
            .iter()
            .filter(|r| !r.is_backdrop() && !shared::worldcol::is_season_variant(&r.kind))
            .filter_map(|r| Some((r.key.clone(), r.detail.clone(), r.bounds?)))
            .filter(|(_, _, bb)| bb.0.cmple(hi).all() && bb.1.cmpge(lo_ground).all())
            .collect();
        for (key, dir, bb) in &keys {
            let Some(dir) = dir else { continue };
            if !dir.join("level.json").is_file() {
                // Not materialised: conservative bounds test against the corridor itself.
                if bb.0.cmple(hi).all() && bb.1.cmpge(lo).all() {
                    unknown.push(format!("{key} (top {:.0} m)", bb.1.y));
                }
                continue;
            }
            if !built.contains_key(dir) {
                let c = build_tier_colliders(dir, &mut cache).map(|x| x.0).unwrap_or_default();
                built.insert(dir.clone(), c);
            }
        }
        for (_, dir, _) in &keys {
            if let Some(v) = dir.as_ref().and_then(|d| built.get(d)) {
                cols.extend(v.iter());
            }
        }
        let cast = |o: Vec3, d: Vec3, max: f32| -> Option<f32> {
            cols.iter().filter_map(|(c, t)| c.cast_ray(t.translation, t.rotation, o, d, max, true).map(|h| h.0)).reduce(f32::min)
        };
        let dir = (b - a).normalize();
        let len = (b - a).length();
        let side = dir.cross(Vec3::Y).normalize_or(Vec3::X) * HALF_WIDTH;
        let up = Vec3::Y * HALF_WIDTH;
        let mut hits = vec![];
        for (name, off) in [("centre", Vec3::ZERO), ("left", -side), ("right", side), ("up", up), ("down", -up)] {
            if let Some(t) = cast(a + off, dir, len) {
                hits.push(format!("{name} at {:.0} m ({:.0}, {:.0}, {:.0})", t, (a + off + dir * t).x, (a + off + dir * t).y, (a + off + dir * t).z));
            }
        }
        let mut min_clear = f32::MAX;
        let n = (len / CLEAR_STEP).ceil().max(1.0) as usize;
        for k in 0..=n {
            let p = a + (b - a) * (k as f32 / n as f32);
            if let Some(t) = cast(p, Vec3::NEG_Y, 400.0) {
                min_clear = min_clear.min(t);
            }
        }
        let status = if !hits.is_empty() {
            bad = true;
            "HIT"
        } else if !unknown.is_empty() {
            bad = true;
            "UNKNOWN"
        } else {
            "clear"
        };
        println!(
            "segment {i}: ({:.0},{:.0},{:.0}) -> ({:.0},{:.0},{:.0}), {:.0} m (+{:.0}% overshoot): {status}; {} colliders; min ground clearance {}",
            a.x,
            a.y,
            a.z,
            b0.x,
            b0.y,
            b0.z,
            (b0 - a).length(),
            OVERSHOOT * 100.0,
            cols.len(),
            if min_clear < f32::MAX { format!("{min_clear:.0} m") } else { "none below (> 400 m or not loaded)".into() }
        );
        for h in &hits {
            println!("    hit: {h}");
        }
        for u in &unknown {
            println!("    not materialised, corridor inside its bounds: {u}");
        }
    }
    std::process::exit(i32::from(bad));
}
