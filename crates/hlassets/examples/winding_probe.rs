//! Dev probe (RC41 dungeon sky cards): `winding_probe <static mesh path>` — which way a mesh's
//! triangles face by their UE winding (area-weighted face normal sum) and by the stored tangent-
//! space normals, so a one-sided card's visible side is known. Not wired into any build.
use hlassets::{decode::staticmesh, locate, provider::Provider};

fn main() -> anyhow::Result<()> {
    let path = std::env::args().nth(1).expect("mesh path");
    let p = Provider::for_install(&locate::find_install()?)?;
    let m = staticmesh::decode(&p, &path)?;
    let l = &m.lods[0];
    let (mut s, mut up, mut down) = ([0f64; 3], 0usize, 0usize);
    for t in l.indices.chunks_exact(3) {
        let [a, b, c] = [t[0], t[1], t[2]].map(|i| l.positions[i as usize].map(|x| x as f64));
        let (u, v) = ([b[0] - a[0], b[1] - a[1], b[2] - a[2]], [c[0] - a[0], c[1] - a[1], c[2] - a[2]]);
        let n = [u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0]];
        for k in 0..3 {
            s[k] += n[k];
        }
        if n[2] > 0.0 { up += 1 } else { down += 1 }
    }
    println!("{path}: {} tris; winding (a,b,c) cross-product sum {:?}; +z {up} / -z {down}", l.indices.len() / 3, s.map(|x| (x * 100.0).round() / 100.0));
    let nz: f64 = l.tangent_z.iter().map(|t| t[2] as f64).sum::<f64>() / l.tangent_z.len().max(1) as f64;
    println!("mean stored normal z {nz:.3} (+ = faces up / +Z)");
    println!("z range {:?}", l.positions.iter().fold((f32::MAX, f32::MIN), |a, p| (a.0.min(p[2]), a.1.max(p[2]))));
    Ok(())
}
