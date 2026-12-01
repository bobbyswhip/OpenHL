//! Dev-only (robe cloth): `cloth_rest_check [mesh package]` maps every cloth render vertex onto its
//! clothing asset's sim mesh at rest (UE `FMeshToMeshVertData`: barycentric position + distance along
//! the interpolated sim normal) and compares it with the render vertex's own bind-pose position.
//! Done three ways: the authored sim normals, and normals from the triangles in either winding.
//! Rest identity holds when one of them is ~0 cm everywhere.
use std::sync::Arc;

use hlassets::{decode::cloth, decode::skeletalmesh, locate, provider::Provider};

type V = [f32; 3];
fn sub(a: V, b: V) -> V {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn cross(a: V, b: V) -> V {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
fn norm(a: V) -> V {
    let l = (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt().max(1e-12);
    [a[0] / l, a[1] / l, a[2] / l]
}
fn len(a: V) -> f32 {
    (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt()
}

fn tri_normals(x: &[V], idx: &[u32], sign: f32) -> Vec<V> {
    let mut n = vec![[0.0f32; 3]; x.len()];
    for t in idx.chunks_exact(3) {
        let (a, b, c) = (x[t[0] as usize], x[t[1] as usize], x[t[2] as usize]);
        let f = cross(sub(b, a), sub(c, a));
        for &i in t {
            for k in 0..3 {
                n[i as usize][k] += f[k] * sign;
            }
        }
    }
    n.into_iter().map(norm).collect()
}

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let p = Arc::new(Provider::for_install(&install)?);
    let arg = std::env::args().nth(1).unwrap_or_else(|| "/Game/RiggedObjects/Characters/Human/Clothing/Robe_M/Robe01/SK_HUM_M_Robe_StuRobe01_Master_ClothJoint".into());
    // A bare mesh name is looked up by name.
    let pkg = if arg.starts_with('/') { arg } else { hlassets::export::skelcache::find_package(&p, &arg, &["/Game/RiggedObjects/Characters/", "/Game/"]).ok_or_else(|| anyhow::anyhow!("no package {arg}"))? };
    println!("{pkg}");
    let assets = cloth::for_mesh(&p, &pkg)?;
    let mesh = skeletalmesh::decode(&p, &pkg, skeletalmesh::Options { lod0_only: true, morphs: false })?;
    let lod = &mesh.lods[0];
    for a in &assets {
        let m = &a.lod0;
        let fixed = m.max_distance.iter().filter(|d| **d <= 0.0).count();
        let (lo, hi) = m.max_distance.iter().fold((f32::MAX, f32::MIN), |(l, h), d| (l.min(*d), h.max(*d)));
        println!("asset {}: {} particles ({} kinematic) maxdist {lo}..{hi} cm, normals {}, bones {:?}", a.name, m.positions.len(), fixed, m.normals.len(), a.bones);
    }
    for (si, s) in lod.sections.iter().enumerate() {
        if s.cloth_mapping.is_empty() || s.cloth_asset < 0 {
            continue;
        }
        let a = &assets[s.cloth_asset as usize];
        let x = &a.lod0.positions;
        let modes: [(&str, Vec<V>); 3] = [("authored", a.lod0.normals.iter().map(|n| norm(*n)).collect()), ("tris+", tri_normals(x, &a.lod0.indices, 1.0)), ("tris-", tri_normals(x, &a.lod0.indices, -1.0))];
        let agree: f32 = modes[1].1.iter().zip(&modes[0].1).map(|(a, b)| a[0] * b[0] + a[1] * b[1] + a[2] * b[2]).sum::<f32>() / x.len() as f32;
        let mut used: Vec<u16> = s.cloth_mapping.iter().flat_map(|m| m.source[..3].to_vec()).collect();
        used.sort_unstable();
        used.dedup();
        let dynamic = used.iter().filter(|&&i| a.lod0.max_distance.get(i as usize).is_some_and(|d| *d > 0.0)).count();
        println!("section {si}: {} sim particles referenced ({dynamic} dynamic)", used.len());
        println!("section {si} ({} v) -> {} ({} p); mean dot(tris+, authored) {agree:.3}; dist range {:?}", s.num_vertices, a.name, x.len(), s.cloth_mapping.iter().fold((f32::MAX, f32::MIN), |(l, h), m| (l.min(m.position[3]), h.max(m.position[3]))));
        for (name, n) in &modes {
            let mut errs = vec![];
            for (vi, mv) in s.cloth_mapping.iter().enumerate() {
                let [ia, ib, ic] = [mv.source[0] as usize, mv.source[1] as usize, mv.source[2] as usize];
                let w = [mv.position[0], mv.position[1], mv.position[2]];
                let d = mv.position[3];
                let mut q = [0.0f32; 3];
                for k in 0..3 {
                    q[k] = (x[ia][k] + n[ia][k] * d) * w[0] + (x[ib][k] + n[ib][k] * d) * w[1] + (x[ic][k] + n[ic][k] * d) * w[2];
                }
                let r = lod.mesh.positions[s.base_vertex as usize + vi];
                errs.push(len(sub(q, r)));
            }
            errs.sort_by(|a, b| a.total_cmp(b));
            let pct = |f: f32| errs[((errs.len() - 1) as f32 * f) as usize];
            println!("  {name:9}: err cm p50 {:.3} p90 {:.3} p99 {:.3} max {:.3}", pct(0.5), pct(0.9), pct(0.99), errs.last().unwrap());
        }
    }
    Ok(())
}
