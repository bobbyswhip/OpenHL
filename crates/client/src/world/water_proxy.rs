//! Far water proxies under a water layer body.
//!
//! HL's Overland LOD1 tiers carry flat "lake LOD" planes (`SM_LodMapLake_LOD1_*`
//! actors: `SM_<tile>_LakeLod`, `SM_HN_BB_LakeMerged`, ...) shaded with
//! `MSM_SingleLayerWater` materials (`MI_RiverProxy_Default`). They have no base
//! colour, so drawn as ordinary PBR they come out as a lighter rectangle on top of
//! the lake the `water.json` layer already draws (M2.5 water bodies). HL itself
//! hides them where the WaterBody renders.
//!
//! [`filter`] (called from the tier parse, background thread) drops the transforms
//! of instances whose every material is a SingleLayerWater one when they would draw
//! over a water body of the world's water layer, sampling a 7×7 grid over the footprint
//! in the body's data texture (coast channel, see docs/design/M2.5-water-format.md):
//! flat planes when any sample is water and the plane lies between 1 m below and 60 m
//! above the body's surface; sloped surfaces (river segments, merged proxies) only when
//! ≥ 25 % of the samples are water and they are within 10 m of the surface. Measured on the hlconv world (`openhl assets waterproxy`):
//! `SM_HN_BB_LakeMerged` (102 × 105 m, 40 m above the Black Lake, next to the castle)
//! and `SM_HN_BG_LakeLod` (at the lake's surface) are hidden; the other 14 lake-LOD
//! planes lie over no water body and are kept.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use bevy::math::{Quat, Vec3};
use serde_json::Value;

use super::tier::LevelJson;

/// A plane counts when it is at most this far below a body's surface…
const BELOW_TOLERANCE_M: f32 = 1.0;
/// …and at most this far above it (HN_BB's `LakeMerged` sits 40 m above the Black Lake).
const ABOVE_MAX_M: f32 = 60.0;
const GRID: usize = 7;
/// A world AABB at most this tall counts as a flat plane.
const FLAT_M: f32 = 0.5;
/// Sloped water surfaces: within this height of the body's surface…
const SLOPED_HEIGHT_M: f32 = 10.0;
/// …and at least this fraction of the footprint on its water.
const SLOPED_MIN_WATER: f32 = 0.25;

/// One water body: its surface height and the coast channel of its data texture (level 0).
struct Body {
    surface_y: f32,
    min_xz: (f32, f32),
    size_m: f32,
    texels: usize,
    /// G channel (0.5 + signed coast distance; ≥ 128 = inside water).
    coast: Vec<u8>,
}

impl Body {
    fn inside(&self, x: f32, z: f32) -> bool {
        let u = (x - self.min_xz.0) / self.size_m;
        let v = (z - self.min_xz.1) / self.size_m;
        if !(0.0..1.0).contains(&u) || !(0.0..1.0).contains(&v) {
            return false;
        }
        let (i, j) = ((u * self.texels as f32) as usize, (v * self.texels as f32) as usize);
        self.coast.get(j * self.texels + i).is_some_and(|g| *g >= 128)
    }
}

/// The water bodies of a world (asset root), loaded once per root.
///
/// An empty result is never cached: `global_water` (the always-loaded region that carries
/// `water.json`) can materialise *after* a castle-adjacent tier has already been parsed on the
/// background thread (its tier is requested first, e.g. a camera/spawn near the castle base), in
/// which case this sees no `regions/*/*/water.json` yet. Caching that empty `Vec` here would wrongly
/// and *permanently* stick for the rest of the session (this cache has no invalidation), leaving
/// every lake-LOD lake proxy near that tier (`SM_HN_BB_LakeMerged`, 40 m above the Black Lake, right
/// next to the castle — docs/design/M2.5-water-format.md) undetected as covering water and so never
/// hidden by [`filter`]: a stray flat plane sitting over the lake by the castle. Re-scanning disk
/// (a handful of small JSON files + one small KTX2, on this same background thread) until a body
/// actually shows up costs nothing once the real result is cached.
fn bodies(asset_dir: &Path) -> Arc<Vec<Body>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, Arc<Vec<Body>>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(b) = cache.lock().unwrap().get(asset_dir) {
        return b.clone();
    }
    let b = Arc::new(load_bodies(asset_dir));
    if !b.is_empty() {
        cache.lock().unwrap().insert(asset_dir.to_path_buf(), b.clone());
    }
    b
}

/// `regions/*/*/water.json` under the asset root (world streaming layout).
fn load_bodies(asset_dir: &Path) -> Vec<Body> {
    let mut out = vec![];
    let Ok(regions) = std::fs::read_dir(asset_dir.join("regions")) else { return out };
    for r in regions.flatten() {
        let Ok(tiers) = std::fs::read_dir(r.path()) else { continue };
        for t in tiers.flatten() {
            let f = t.path().join("water.json");
            if !f.is_file() {
                continue;
            }
            let Some(v) = std::fs::read_to_string(&f).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()) else { continue };
            let tex_dir = t.path().join(v.get("textures_dir").and_then(Value::as_str).unwrap_or("."));
            for b in v.get("bodies").and_then(Value::as_array).into_iter().flatten() {
                if let Some(body) = parse_body(b, &tex_dir) {
                    out.push(body);
                }
            }
        }
    }
    out
}

fn parse_body(b: &Value, tex_dir: &Path) -> Option<Body> {
    let f = |v: Option<&Value>| v.and_then(Value::as_f64).map(|x| x as f32);
    let data = b.get("data")?;
    let min = data.get("min_xz")?.as_array()?;
    let texels = data.get("texels")?.as_u64()? as usize;
    let coast = read_coast(&tex_dir.join(data.get("file")?.as_str()?), texels)?;
    Some(Body {
        surface_y: f(b.get("surface_y"))?,
        min_xz: (f(min.first())?, f(min.get(1))?),
        size_m: f(data.get("size_m"))?,
        texels,
        coast,
    })
}

/// G channel of level 0 of an uncompressed RGBA8 KTX2 (`VK_FORMAT_R8G8B8A8_UNORM`, no supercompression).
fn read_coast(path: &Path, texels: usize) -> Option<Vec<u8>> {
    let b = std::fs::read(path).ok()?;
    let u32_at = |o: usize| b.get(o..o + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap()));
    let u64_at = |o: usize| b.get(o..o + 8).map(|s| u64::from_le_bytes(s.try_into().unwrap()));
    if b.get(..12)? != b"\xABKTX 20\xBB\r\n\x1A\n" || u32_at(12)? != 37 || u32_at(44)? != 0 {
        return None;
    }
    if u32_at(20)? as usize != texels || u32_at(24)? as usize != texels {
        return None;
    }
    let off = u64_at(80)? as usize;
    let px = b.get(off..off + texels * texels * 4)?;
    Some(px.as_chunks::<4>().0.iter().map(|p| p[1]).collect())
}

fn is_water_material(mat_dir: &Path, name: &str, memo: &mut HashMap<String, bool>) -> bool {
    *memo.entry(name.to_lowercase()).or_insert_with(|| {
        let Some(v) = std::fs::read_to_string(mat_dir.join(format!("{name}.json"))).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()) else {
            return false;
        };
        v.get("chain").and_then(Value::as_array).into_iter().flatten().any(|c| {
            c.get("ShadingModel").or_else(|| c.get("overrides").and_then(|o| o.get("ShadingModel"))).and_then(Value::as_str) == Some("MSM_SingleLayerWater")
        })
    })
}

/// A mesh's local glTF bounds and material slots.
pub(crate) type MeshInfo = (Option<(Vec3, Vec3)>, Vec<String>);

/// Drops water-proxy transforms covered by a water body. `mesh` gives a mesh key's
/// (local glTF bounds, material slots). Returns the number of transforms dropped.
pub(crate) fn filter(json: &mut LevelJson, asset_dir: &Path, mesh: impl Fn(&str) -> Option<MeshInfo>) -> usize {
    let mat_dir = asset_dir.join("materials");
    let mut memo = HashMap::new();
    let mut water_body_list: Option<Arc<Vec<Body>>> = None;
    let mut dropped = 0;
    for inst in &mut json.instances {
        let Some((Some((lo, hi)), slots)) = mesh(&inst.mesh) else { continue };
        if slots.is_empty() {
            continue;
        }
        let all_water = slots.iter().enumerate().all(|(i, s)| {
            let name = inst.materials.get(i).cloned().flatten().unwrap_or_else(|| s.clone());
            is_water_material(&mat_dir, &name, &mut memo)
        });
        if !all_water {
            continue;
        }
        let list = water_body_list.get_or_insert_with(|| bodies(asset_dir)).clone();
        if list.is_empty() {
            return 0;
        }
        let before = inst.transforms.len();
        inst.transforms.retain(|t| !covered(&list, t, lo, hi));
        dropped += before - inst.transforms.len();
    }
    json.instances.retain(|i| !i.transforms.is_empty());
    dropped
}

/// Headless check (`openhl assets waterproxy [world dir]`): runs [`filter`] over every tier of
/// a world and prints what it would hide. Returns (tiers with drops, transforms dropped).
pub(crate) fn check_world(world: &Path) -> anyhow::Result<(usize, usize)> {
    let (mut tiers, mut total) = (0, 0);
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(world.join("regions"))?.flatten().flat_map(|r| std::fs::read_dir(r.path()).into_iter().flatten().flatten().map(|t| t.path())).collect();
    dirs.sort();
    for dir in dirs {
        let Ok(text) = std::fs::read_to_string(dir.join("level.json")) else { continue };
        let mut json: LevelJson = serde_json::from_str(&text)?;
        let asset_dir = super::tier::normalize(&json.asset_root.as_ref().map_or(dir.clone(), |r| dir.join(r)));
        let sidecars: HashMap<String, MeshInfo> = json
            .meshes
            .iter()
            .filter_map(|(k, m)| {
                let v: Value = serde_json::from_str(&std::fs::read_to_string(asset_dir.join(m.sidecar.as_ref()?)).ok()?).ok()?;
                let v3 = |x: Option<&Value>| -> Option<Vec3> {
                    let a = x?.as_array()?;
                    Some(Vec3::new(a.first()?.as_f64()? as f32, a.get(1)?.as_f64()? as f32, a.get(2)?.as_f64()? as f32))
                };
                let b = v.get("bounds").and_then(|b| Some((v3(b.get("min"))?, v3(b.get("max"))?)));
                let slots = v.get("material_slots")?.as_array()?.iter().map(|x| x.as_str().unwrap_or("").to_owned()).collect();
                Some((k.clone(), (b, slots)))
            })
            .collect();
        // Report every lake-LOD plane (hidden or kept) with its height and coverage per body.
        let list = bodies(&asset_dir);
        for inst in json.instances.iter().filter(|i| i.mesh.to_lowercase().contains("lake")) {
            let Some((Some((lo, hi)), _)) = sidecars.get(&inst.mesh) else { continue };
            for t in &inst.transforms {
                let (wlo, whi) = world_box(t, *lo, *hi);
                let per: Vec<String> = list.iter().map(|b| format!("surface {:.1} m: {:.0}% water", b.surface_y, 100.0 * water_fraction(b, wlo, whi))).collect();
                println!("  {} {}: y {:.1} m, xz ({:.0}, {:.0})..({:.0}, {:.0}); {}", dir.strip_prefix(world).unwrap_or(&dir).display(), inst.mesh, (wlo.y + whi.y) * 0.5, wlo.x, wlo.z, whi.x, whi.z, per.join("; "));
            }
        }
        let before: usize = json.instances.iter().map(|i| i.transforms.len()).sum();
        let hidden: Vec<String> = json.instances.iter().map(|i| i.mesh.clone()).collect();
        let n = filter(&mut json, &asset_dir, |k| sidecars.get(k).cloned());
        if n > 0 {
            tiers += 1;
            total += n;
            let left: std::collections::HashSet<&str> = json.instances.iter().map(|i| i.mesh.as_str()).collect();
            let gone: Vec<&String> = hidden.iter().filter(|m| !left.contains(m.as_str())).collect();
            println!("{}: {n} of {before} transforms hidden (meshes fully hidden: {gone:?})", dir.strip_prefix(world).unwrap_or(&dir).display());
        }
    }
    Ok((tiers, total))
}

/// World AABB of the local box under `t` ([tx,ty,tz, qx,qy,qz,qw, sx,sy,sz]) on a body's water.
fn covered(bodies: &[Body], t: &[f32], lo: Vec3, hi: Vec3) -> bool {
    if t.len() < 10 {
        return false;
    }
    let (wlo, whi) = world_box(t, lo, hi);
    let y = (wlo.y + whi.y) * 0.5;
    if whi.y - wlo.y <= FLAT_M {
        // Flat lake-LOD planes: any water under them, at or above its surface.
        bodies
            .iter()
            .filter(|b| y >= b.surface_y - BELOW_TOLERANCE_M && y <= b.surface_y + ABOVE_MAX_M)
            .any(|b| water_fraction(b, wlo, whi) > 0.0)
    } else {
        // Sloped surfaces (river segments, merged proxies): only when mostly on the lake.
        bodies.iter().filter(|b| (y - b.surface_y).abs() <= SLOPED_HEIGHT_M).any(|b| water_fraction(b, wlo, whi) >= SLOPED_MIN_WATER)
    }
}

/// World AABB of the local box `lo..hi` under `t` ([tx,ty,tz, qx,qy,qz,qw, sx,sy,sz]).
fn world_box(t: &[f32], lo: Vec3, hi: Vec3) -> (Vec3, Vec3) {
    if t.len() < 10 {
        return (lo, hi);
    }
    let (tr, q, s) = (Vec3::new(t[0], t[1], t[2]), Quat::from_xyzw(t[3], t[4], t[5], t[6]).normalize(), Vec3::new(t[7], t[8], t[9]));
    let (mut wlo, mut whi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
    for i in 0..8 {
        let c = Vec3::new(if i & 1 == 0 { lo.x } else { hi.x }, if i & 2 == 0 { lo.y } else { hi.y }, if i & 4 == 0 { lo.z } else { hi.z });
        let w = tr + q * (c * s);
        wlo = wlo.min(w);
        whi = whi.max(w);
    }
    (wlo, whi)
}

/// Fraction of a GRID×GRID sample of the box's x/z footprint that lies inside the body's water.
fn water_fraction(b: &Body, wlo: Vec3, whi: Vec3) -> f32 {
    let mut inside = 0;
    for gy in 0..GRID {
        for gx in 0..GRID {
            let fx = (gx as f32 + 0.5) / GRID as f32;
            let fz = (gy as f32 + 0.5) / GRID as f32;
            inside += b.inside(wlo.x + (whi.x - wlo.x) * fx, wlo.z + (whi.z - wlo.z) * fz) as usize;
        }
    }
    inside as f32 / (GRID * GRID) as f32
}
