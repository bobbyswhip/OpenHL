//! Dev-only: does every placed mesh's collision sit where its mesh draws? (rc89 owner report: "the
//! bridge collision box is not where the model mesh is ... an invisible barrier in the sky you can
//! walk on and the bridge makes you fall through to the river below".)
//!
//! ```text
//! cargo run --release -p shared --features worldcol --example col_audit -- <world dir> audit [out.tsv]
//! cargo run --release -p shared --features worldcol --example col_audit -- <world dir> probe x y z
//! ```
//! - `audit`: every detail tier's level.json; for each colliding instance (collision flag on, a
//!   sidecar collision block) the collider is built exactly as server and client build it
//!   (`worldcol::mesh_proxy` + `place_proxy`) and its world AABB compared with the drawn mesh's
//!   (the sidecar's local bounds under the full instance transform, as the renderer places it).
//!   Mismatches (collision reaching more than `tol` past the drawn mesh on any axis) are listed,
//!   grouped by cause, worst first, plus the generated bodies (blockers, vault seals) by tier.
//! - `probe`: casts a ray down at (x, z) from y + 6 and names every collision body it meets, as
//!   the server builds them (instances, blockers, vault seals, terrain), per tier.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use avian3d::prelude::*;
use bevy::prelude::*;
use serde_json::Value;
use shared::worldcol::{MeshProxy, WorldIndex, aabb_dist, colliders, gates, mesh_proxy, parse_tf, place_proxy, terrain_colliders};

/// One collision body with its name.
struct Body {
    col: Collider,
    tf: Transform,
    what: String,
}

fn level(dir: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(dir.join("level.json")).ok()?).ok()
}

fn f32s(v: &Value) -> Vec<f32> {
    v.as_array().into_iter().flatten().filter_map(|x| x.as_f64().map(|x| x as f32)).collect()
}

/// Local bounds of a sidecar (Bevy space, metres).
fn bounds(side: &Value) -> Option<(Vec3, Vec3)> {
    let b = side.get("bounds")?;
    let v = |k: &str| {
        let a = f32s(b.get(k)?);
        (a.len() == 3).then(|| Vec3::new(a[0], a[1], a[2]))
    };
    Some((v("min")?, v("max")?))
}

/// World AABB of a local box under a full (scaled) transform.
fn world_box(lo: Vec3, hi: Vec3, tf: &Transform) -> (Vec3, Vec3) {
    let m = tf.to_matrix();
    let (mut a, mut b) = (Vec3::MAX, Vec3::MIN);
    for i in 0..8 {
        let p = Vec3::new(if i & 1 == 0 { lo.x } else { hi.x }, if i & 2 == 0 { lo.y } else { hi.y }, if i & 4 == 0 { lo.z } else { hi.z });
        let w = m.transform_point3(p);
        a = a.min(w);
        b = b.max(w);
    }
    (a, b)
}

/// Every collision body of one tier, named (the order and rules of `build_tier_colliders`).
fn tier_bodies(dir: &Path, key: &str, near: Option<(Vec3, f32)>, proxies: &mut HashMap<PathBuf, Option<MeshProxy>>) -> Vec<Body> {
    let mut out = vec![];
    let Some(lj) = level(dir) else { return out };
    let asset = lj.get("asset_root").and_then(Value::as_str).map_or(dir.to_path_buf(), |r| dir.join(r));
    let meshes = lj.get("meshes").cloned().unwrap_or(Value::Null);
    let insts = lj.get("instances").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut locators = vec![];
    for inst in &insts {
        let key_m = inst.get("mesh").and_then(Value::as_str).unwrap_or("");
        let source = inst.get("source").and_then(Value::as_str).unwrap_or("");
        let m = meshes.get(key_m);
        let path = m.and_then(|m| m.get("path")).and_then(Value::as_str).unwrap_or("");
        let coll = inst.get("collision").and_then(Value::as_bool).unwrap_or(true) && !gates::record_never_collides(source, path);
        for t in inst.get("transforms").and_then(Value::as_array).into_iter().flatten() {
            let Some(tf) = parse_tf(&f32s(t)) else { continue };
            locators.push((source.to_owned(), tf.translation, tf.rotation));
            if !coll || near.is_some_and(|(p, r)| Vec2::new(tf.translation.x - p.x, tf.translation.z - p.z).length() > r) {
                continue;
            }
            let (Some(glb), Some(side)) = (m.and_then(|m| m.get("glb")).and_then(Value::as_str), m.and_then(|m| m.get("sidecar")).and_then(Value::as_str)) else { continue };
            let (glb, side) = (asset.join(glb), asset.join(side));
            let proxy = proxies.entry(side.clone()).or_insert_with(|| mesh_proxy(&side, &glb, None)).clone();
            if let Some((col, rigid)) = proxy.and_then(|p| place_proxy(&p, tf)) {
                out.push(Body { col, tf: rigid, what: format!("{key}: {key_m} [{source}] at {:.2?} scale {:.3?}", tf.translation, tf.scale) });
            }
        }
    }
    let region = dir.parent().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let seals = colliders::vault_seals(locators.iter().map(|(s, t, r)| (s.as_str(), *t, *r)), colliders::vault_built(&region));
    for b in lj.get("blockers").and_then(Value::as_array).into_iter().flatten().chain(seals.iter()) {
        let s = |k: &str| b.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
        if gates::blocker_record_gate(&s("source"), &s("class")).is_some() {
            continue;
        }
        if let Some((col, tf)) = colliders::blocker(b) {
            out.push(Body { col, tf, what: format!("{key}: BLOCKER {} [{}]", s("class"), s("source")) });
        }
    }
    if dir.join("terrain.json").is_file()
        && let Ok(t) = terrain_colliders(&dir.join("terrain.json"))
    {
        out.extend(t.into_iter().map(|(col, tf)| Body { col, tf, what: format!("{key}: terrain") }));
    }
    out
}

fn probe(world: &WorldIndex, at: Vec3) {
    let mut proxies = HashMap::new();
    let o = at + Vec3::Y * 6.0;
    for r in world.regions.iter().filter(|r| !r.is_backdrop()) {
        let (Some(dir), Some(b)) = (&r.detail, r.bounds) else { continue };
        if aabb_dist(at, b) > 80.0 || !dir.join("level.json").is_file() {
            continue;
        }
        // Every instance of the tier: a mesh's pivot can sit far from its triangles (the VT path ribbons'
        // pivots are ~80 m from the spots they cover).
        for body in tier_bodies(dir, &r.key, None, &mut proxies) {
            if let Some((toi, n)) = body.col.cast_ray(body.tf.translation, body.tf.rotation, o, Vec3::NEG_Y, 40.0, false) {
                println!("hit y {:7.2} normal.y {:5.2} | {}", o.y - toi, n.y, body.what);
            }
        }
    }
}

/// One mismatch: collision reaching `out_m` past the drawn mesh.
struct Miss {
    out_m: f32,
    cause: String,
    line: String,
}

fn audit(world: &WorldIndex, out_path: Option<&str>) {
    let tol = std::env::var("OPENHL_COLAUDIT_TOL_M").ok().and_then(|v| v.parse::<f32>().ok()).unwrap_or(0.5);
    let mut proxies: HashMap<PathBuf, Option<MeshProxy>> = HashMap::new();
    let mut sides: HashMap<PathBuf, Option<Value>> = HashMap::new();
    let (mut checked, mut regions, mut vt_paths) = (0usize, 0usize, 0usize);
    let mut misses: Vec<Miss> = vec![];
    let mut blockers: Vec<String> = vec![];
    for r in &world.regions {
        let Some(dir) = &r.detail else { continue };
        let Some(lj) = level(dir) else { continue };
        regions += 1;
        let asset = lj.get("asset_root").and_then(Value::as_str).map_or(dir.to_path_buf(), |x| dir.join(x));
        let meshes = lj.get("meshes").cloned().unwrap_or(Value::Null);
        for inst in lj.get("instances").and_then(Value::as_array).into_iter().flatten() {
            if !inst.get("collision").and_then(Value::as_bool).unwrap_or(true) {
                continue;
            }
            let key_m = inst.get("mesh").and_then(Value::as_str).unwrap_or("");
            let source = inst.get("source").and_then(Value::as_str).unwrap_or("");
            let Some(m) = meshes.get(key_m) else { continue };
            let path = m.get("path").and_then(Value::as_str).unwrap_or("");
            if gates::record_never_collides(source, path) {
                if gates::record_is_vt_path(source, path) {
                    vt_paths += inst.get("transforms").and_then(Value::as_array).map_or(0, Vec::len);
                }
                continue;
            }
            let (Some(glb), Some(side)) = (m.get("glb").and_then(Value::as_str), m.get("sidecar").and_then(Value::as_str)) else { continue };
            let (glb, side) = (asset.join(glb), asset.join(side));
            let sv = sides.entry(side.clone()).or_insert_with(|| std::fs::read_to_string(&side).ok().and_then(|t| serde_json::from_str(&t).ok())).clone();
            let Some(sv) = sv else { continue };
            let Some((lo, hi)) = bounds(&sv) else { continue };
            let proxy = proxies.entry(side.clone()).or_insert_with(|| mesh_proxy(&side, &glb, None)).clone();
            let Some(proxy) = proxy else { continue };
            let render_only = inst.get("render").and_then(Value::as_bool) == Some(false);
            let kind = match &proxy {
                MeshProxy::Shapes(_) => "shapes",
                MeshProxy::Trimesh(_) => "trimesh",
            };
            // Authored or ours? The mesh's own collision against its own bounds, unplaced: shapes
            // HL authored past the mesh stick out here too (and do in HL); a mismatch that only
            // appears once placed is the placement's (scale / rotation composition).
            let local_over = place_proxy(&proxy, Transform::IDENTITY).map_or(0.0, |(c, _)| {
                let a = c.aabb(Vec3::ZERO, Quat::IDENTITY);
                (a.max - hi).max(lo - a.min).max_element().max(0.0)
            });
            for t in inst.get("transforms").and_then(Value::as_array).into_iter().flatten() {
                let Some(tf) = parse_tf(&f32s(t)) else { continue };
                let Some((col, rigid)) = place_proxy(&proxy, tf) else { continue };
                checked += 1;
                let a = col.aabb(rigid.translation, rigid.rotation);
                let (cmin, cmax) = (a.min, a.max);
                let (rmin, rmax) = world_box(lo, hi, &tf);
                let over = (cmax - rmax).max(rmin - cmin);
                let out_m = over.max_element();
                if out_m <= tol || render_only {
                    continue;
                }
                let s = tf.scale;
                // The authored overhang grows with the instance scale.
                let authored = local_over * s.abs().max_element() > tol * 0.5;
                let cause = if s.min_element() < 0.0 {
                    "negative scale".to_owned()
                } else if (s.x - s.y).abs() > 1e-3 || (s.y - s.z).abs() > 1e-3 {
                    format!("{kind}, non-uniform scale")
                } else if (s.x - 1.0).abs() > 1e-3 {
                    format!("{kind}, uniform scale")
                } else {
                    format!("{kind}, unit scale")
                };
                let axis = if over.y >= over.x && over.y >= over.z { if cmax.y - rmax.y >= rmin.y - cmin.y { "above" } else { "below" } } else { "side" };
                let cause = format!("{}: {cause}, {axis}", if authored { "authored (mesh-local shapes past the mesh, as in HL)" } else { "placement" });
                misses.push(Miss {
                    out_m,
                    cause: cause.clone(),
                    line: format!(
                        "{out_m:.2}\t{cause}\t{}\t{key_m}\t{source}\t{:.2}\t{:.2}\t{:.2}\t{:.3}\t{:.3}\t{:.3}\tcol {:.2?}..{:.2?}\trender {:.2?}..{:.2?}",
                        r.key, tf.translation.x, tf.translation.y, tf.translation.z, s.x, s.y, s.z, cmin, cmax, rmin, rmax
                    ),
                });
            }
        }
        for b in lj.get("blockers").and_then(Value::as_array).into_iter().flatten() {
            let s = |k: &str| b.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
            if gates::blocker_record_gate(&s("source"), &s("class")).is_none() {
                blockers.push(format!("{}\t{}\t{}", r.key, s("class"), s("source")));
            }
        }
    }
    misses.sort_by(|a, b| b.out_m.total_cmp(&a.out_m));
    let mut by_cause: HashMap<String, (usize, f32)> = HashMap::new();
    for m in &misses {
        let e = by_cause.entry(m.cause.clone()).or_default();
        e.0 += 1;
        e.1 = e.1.max(m.out_m);
    }
    println!("col_audit: {regions} tiers, {checked} colliding instances, {} with collision > {tol} m past the drawn mesh, {} blockers", misses.len(), blockers.len());
    println!("  {vt_paths} runtime-virtual-texture path ribbons flagged colliding in the cache, never drawn: dropped by gates::record_never_collides");
    let mut v: Vec<_> = by_cause.into_iter().collect();
    v.sort_by_key(|e| std::cmp::Reverse(e.1.0));
    for (c, (n, w)) in &v {
        println!("  {n:6}  worst {w:7.2} m  {c}");
    }
    for m in misses.iter().take(40) {
        println!("  {}", m.line);
    }
    if let Some(p) = out_path {
        let mut s = String::from("out_m\tcause\ttier\tmesh\tsource\tx\ty\tz\tsx\tsy\tsz\tcollision\trender\n");
        for m in &misses {
            s.push_str(&m.line);
            s.push('\n');
        }
        let _ = std::fs::write(p, s);
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 3 {
        eprintln!("usage: col_audit <world dir> audit [out.tsv] | probe x y z");
        std::process::exit(2);
    }
    let world = WorldIndex::load(Path::new(&a[1])).unwrap_or_else(|e| panic!("{e}"));
    let f = |i: usize| a.get(i).and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.0);
    match a[2].as_str() {
        "probe" => probe(&world, Vec3::new(f(3), f(4), f(5))),
        _ => audit(&world, a.get(3).map(String::as_str)),
    }
}
