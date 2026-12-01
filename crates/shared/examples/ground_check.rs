//! Dev-only: where does the visible ground sit above the collision ground? (The owner's "walking
//! half under the floor" report, gameplay agent v2, 2026-10-06.)
//!
//! ```text
//! cargo run --release -p shared --features worldcol --example ground_check -- <world dir> x y z [half=24] [step=2]
//! ```
//! On a grid around (x, z) it casts a ray down from y + 6 against:
//! - the server's collision, built exactly as the server builds it (`build_tier_colliders`: meshes
//!   + terrain);
//! - the render surface: the LOD0 triangles of every mesh instance near the point, collision or
//!   not, plus the same terrain.
//!
//! Cells where the render surface is more than 0.12 m above the collision top are listed, with the
//! mesh that draws it and why it has no collision there: the instance's collision flag, the
//! sidecar's shapes / trimesh / decorative status, or a lowest-LOD collision trimesh that sits lower.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use avian3d::prelude::*;
use bevy::prelude::*;
use serde_json::Value;
use shared::worldcol::{MeshCache, WorldIndex, aabb_dist, build_tier_colliders, is_season_variant, parse_tf, terrain_colliders};

fn lod_of(name: &str) -> Option<u32> {
    let i = name.to_ascii_uppercase().rfind("_LOD")?;
    name[i + 4..].parse().ok()
}

/// LOD0 triangles of a glb, mesh-local.
fn glb_lod0(path: &Path) -> Option<(Vec<Vec3>, Vec<[u32; 3]>)> {
    let bytes = std::fs::read(path).ok()?;
    let g = gltf::Gltf::from_slice(&bytes).ok()?;
    let blob = g.blob.as_deref();
    let doc = &g.document;
    let children: std::collections::HashSet<usize> = doc.nodes().flat_map(|n| n.children().map(|c| c.index())).collect();
    let mut stack: Vec<(gltf::Node, Mat4, Option<u32>)> = doc.nodes().filter(|n| !children.contains(&n.index())).map(|n| (n, Mat4::IDENTITY, None)).collect();
    let (mut verts, mut tris) = (Vec::<Vec3>::new(), Vec::<[u32; 3]>::new());
    while let Some((n, parent, lod)) = stack.pop() {
        let tf = parent * Mat4::from_cols_array_2d(&n.transform().matrix());
        let lod = lod.or_else(|| n.name().and_then(lod_of));
        if let Some(m) = n.mesh()
            && lod.or_else(|| m.name().and_then(lod_of)).unwrap_or(0) == 0
        {
            for p in m.primitives().filter(|p| p.mode() == gltf::mesh::Mode::Triangles) {
                let r = p.reader(|b| match b.source() {
                    gltf::buffer::Source::Bin => blob,
                    gltf::buffer::Source::Uri(_) => None,
                });
                let Some(pos) = r.read_positions() else { continue };
                let base = verts.len() as u32;
                let n0 = verts.len();
                verts.extend(pos.map(|p| tf.transform_point3(Vec3::from(p))));
                let cnt = (verts.len() - n0) as u32;
                let idx: Vec<u32> = match r.read_indices() {
                    Some(i) => i.into_u32().collect(),
                    None => (0..cnt).collect(),
                };
                tris.extend(idx.as_chunks::<3>().0.iter().filter(|t| t.iter().all(|x| *x < cnt)).map(|t| [base + t[0], base + t[1], base + t[2]]));
            }
        }
        for c in n.children() {
            stack.push((c, tf, lod));
        }
    }
    (!tris.is_empty()).then_some((verts, tris))
}

/// Why a mesh instance does or doesn't collide.
fn collision_note(inst_collision: bool, sidecar: Option<&Path>) -> String {
    if !inst_collision {
        return "instance collision OFF".into();
    }
    let Some(v) = sidecar.and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| serde_json::from_str::<Value>(&t).ok()) else {
        return "no sidecar".into();
    };
    match v.get("collision").filter(|c| c.is_object()) {
        None => "sidecar: no collision".into(),
        Some(c) => {
            let tri = c.get("use_trimesh").and_then(Value::as_bool).unwrap_or(false);
            let shapes = c.get("shapes").and_then(Value::as_array).map_or(0, Vec::len);
            let path = v.get("path").and_then(Value::as_str).unwrap_or("");
            format!("sidecar: use_trimesh {tri}, {shapes} shapes{}", if tri && shapes == 0 && path_decor(path) { " (DECORATIVE: dropped)" } else { "" })
        }
    }
}

fn path_decor(p: &str) -> bool {
    let l = p.to_ascii_lowercase();
    ["ivy", "vine", "leaf", "leaves", "grass", "moss", "fern", "flower", "plant", "bush", "shrub", "weed", "reed", "cobweb", "web", "decal", "banner", "cloth", "rope", "cable", "foliage", "groundcover", "petals", "heather", "thistle", "nettle", "clover", "bracken"]
        .iter()
        .any(|k| l.contains(k))
}

struct Render {
    col: Collider,
    tf: Transform,
    mesh: String,
    note: String,
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 5 {
        eprintln!("usage: ground_check <world dir> x y z [half] [step]");
        std::process::exit(2);
    }
    let world = WorldIndex::load(Path::new(&a[1])).unwrap_or_else(|e| panic!("{e}"));
    let f = |i: usize, d: f32| a.get(i).and_then(|s| s.parse::<f32>().ok()).unwrap_or(d);
    let at = Vec3::new(f(2, 0.0), f(3, 0.0), f(4, 0.0));
    let (half, step) = (f(5, 24.0), f(6, 2.0));
    let mut cache = MeshCache::default();
    let mut cols: Vec<(Collider, Transform)> = vec![];
    let mut render: Vec<Render> = vec![];
    let mut lod0: HashMap<PathBuf, Option<Collider>> = HashMap::new();
    let reach = half + 60.0;
    for r in world.regions.iter().filter(|r| !r.is_backdrop() && !is_season_variant(&r.kind) && !r.is_scheduled_food()) {
        let (Some(dir), Some(b)) = (&r.detail, r.bounds) else { continue };
        if aabb_dist(at, b) > half + 40.0 || !dir.join("level.json").is_file() {
            continue;
        }
        let (v, _) = build_tier_colliders(dir, &mut cache).unwrap_or_default();
        cols.extend(v);
        if dir.join("terrain.json").is_file()
            && let Ok(t) = terrain_colliders(&dir.join("terrain.json"))
        {
            render.extend(t.into_iter().map(|(col, tf)| Render { col, tf, mesh: format!("terrain {}", r.key), note: "landscape".into() }));
        }
        let Ok(lj) = std::fs::read_to_string(dir.join("level.json")).map(|t| serde_json::from_str::<Value>(&t).unwrap_or(Value::Null)) else { continue };
        let asset = lj.get("asset_root").and_then(Value::as_str).map_or(dir.clone(), |r| dir.join(r));
        let meshes = lj.get("meshes").cloned().unwrap_or(Value::Null);
        for inst in lj.get("instances").and_then(Value::as_array).into_iter().flatten() {
            let key = inst.get("mesh").and_then(Value::as_str).unwrap_or("");
            let Some(m) = meshes.get(key) else { continue };
            let Some(glb) = m.get("glb").and_then(Value::as_str).map(|g| asset.join(g)) else { continue };
            let sidecar = m.get("sidecar").and_then(Value::as_str).map(|s| asset.join(s));
            let coll = inst.get("collision").and_then(Value::as_bool).unwrap_or(true);
            for t in inst.get("transforms").and_then(Value::as_array).into_iter().flatten() {
                let v: Vec<f32> = t.as_array().into_iter().flatten().filter_map(|x| x.as_f64().map(|x| x as f32)).collect();
                let Some(tf) = parse_tf(&v) else { continue };
                if Vec2::new(tf.translation.x - at.x, tf.translation.z - at.z).length() > reach {
                    continue;
                }
                let base = lod0.entry(glb.clone()).or_insert_with(|| glb_lod0(&glb).and_then(|(v, i)| Collider::try_trimesh(v, i).ok())).clone();
                let Some(mut c) = base else { continue };
                if (tf.scale - Vec3::ONE).abs().max_element() > 1e-3 {
                    c.set_scale(tf.scale, 10);
                    c = Collider::from(c.shape_scaled().clone());
                }
                render.push(Render { col: c, tf: Transform { scale: Vec3::ONE, ..tf }, mesh: key.to_string(), note: collision_note(coll, sidecar.as_deref()) });
            }
        }
    }
    println!("ground_check at ({:.1}, {:.1}, {:.1}) ±{half} m step {step}: {} collision bodies, {} render pieces", at.x, at.y, at.z, cols.len(), render.len());
    // Only floor-like hits count (normal within ~35° of up): canopies and spheres are not ground.
    let top = |list: &mut dyn Iterator<Item = (&Collider, &Transform)>, o: Vec3| -> Option<(f32, usize)> {
        list.enumerate()
            .filter_map(|(i, (c, t))| c.cast_ray(t.translation, t.rotation, o, Vec3::NEG_Y, 40.0, false).filter(|h| h.1.y > 0.8).map(|h| (o.y - h.0, i)))
            .max_by(|a, b| a.0.total_cmp(&b.0))
    };
    let n = (half / step).round() as i32;
    // `OPENHL_GROUND_DUMP=1`: the collision floor height of every cell as a grid (rows = z, columns
    // = x; `-` = no floor), to read steps, plinths and ledges off a spot.
    if std::env::var("OPENHL_GROUND_DUMP").is_ok_and(|v| v == "1") {
        println!("collision floor heights, x from {:.2} by {step}:", at.x - n as f32 * step);
        for iz in -n..=n {
            let row: Vec<String> = (-n..=n)
                .map(|ix| {
                    let o = at + Vec3::new(ix as f32 * step, 6.0, iz as f32 * step);
                    top(&mut cols.iter().map(|(c, t)| (c, t)), o).map_or("   -  ".into(), |x| format!("{:6.2}", x.0))
                })
                .collect();
            println!("z {:8.2} |{}", at.z + iz as f32 * step, row.join(""));
        }
    }
    let mut bad: Vec<(f32, Vec3, f32, String, String)> = vec![];
    let (mut cells, mut no_col) = (0, 0);
    for iz in -n..=n {
        for ix in -n..=n {
            let o = at + Vec3::new(ix as f32 * step, 6.0, iz as f32 * step);
            let Some((ry, ri)) = top(&mut render.iter().map(|r| (&r.col, &r.tf)), o) else { continue };
            cells += 1;
            let cy = top(&mut cols.iter().map(|(c, t)| (c, t)), o).map(|x| x.0);
            let gap = cy.map_or(f32::INFINITY, |c| ry - c);
            if cy.is_none() {
                no_col += 1;
            }
            // (> 1.5 m: a roof, table or canopy over the ground, not a sunk floor.)
            if gap > 0.12 && gap < 1.5 {
                bad.push((gap, Vec3::new(o.x, ry, o.z), cy.unwrap_or(f32::NAN), render[ri].mesh.clone(), render[ri].note.clone()));
            }
        }
    }
    bad.sort_by(|a, b| b.0.total_cmp(&a.0));
    println!("{cells} cells with a render surface; {} have the visible ground > 0.12 m above collision ({no_col} with no collision below at all)", bad.len());
    let mut by_mesh: HashMap<String, (usize, f32, String)> = HashMap::new();
    for b in &bad {
        let e = by_mesh.entry(b.3.clone()).or_insert((0, 0.0, b.4.clone()));
        e.0 += 1;
        e.1 = e.1.max(if b.0.is_finite() { b.0 } else { 99.0 });
    }
    let mut v: Vec<_> = by_mesh.into_iter().collect();
    v.sort_by(|a, b| b.1.0.cmp(&a.1.0));
    for (mesh, (cnt, worst, note)) in v.iter().take(15) {
        println!("  {cnt:4} cells, worst {worst:5.2} m: {mesh} [{note}]");
    }
    for b in bad.iter().filter(|b| b.0.is_finite()).take(12) {
        println!("  at ({:.1}, {:.2}, {:.1}): render {:.2} vs collision {:.2} (gap {:.2}) {}", b.1.x, b.1.y, b.1.z, b.1.y, b.2, b.0, b.3);
    }
}
