//! Dev-only: whether a static mesh's LODs carry a vertex colour buffer, and its per-channel
//! range / mean per section, e.g. `mesh_vc_probe /Game/VFX/Meshes/Static/VFX_SM_GH_Skydome`
//! (the Great Hall dome masters read VertexColor as their masks).
use hlassets::{decode::staticmesh, locate, provider::Provider};

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let p = Provider::for_install(&install)?;
    for path in std::env::args().skip(1) {
        let m = staticmesh::decode(&p, &path)?;
        for lod in &m.lods {
            let Some(c) = &lod.colors else {
                println!("{path} LOD{}: no vertex colours", lod.index);
                continue;
            };
            println!("{path} LOD{}: {} colours", lod.index, c.len());
            for (si, s) in lod.sections.iter().enumerate() {
                let (lo, hi) = (s.min_vertex as usize, (s.max_vertex as usize).min(c.len().saturating_sub(1)));
                let mut mn = [255u8; 4];
                let mut mx = [0u8; 4];
                let mut sum = [0f64; 4];
                for v in &c[lo..=hi] {
                    for k in 0..4 {
                        mn[k] = mn[k].min(v[k]);
                        mx[k] = mx[k].max(v[k]);
                        sum[k] += v[k] as f64;
                    }
                }
                let n = (hi - lo + 1) as f64;
                println!("  section {si}: rgba min {mn:?} max {mx:?} mean [{:.0}, {:.0}, {:.0}, {:.0}]", sum[0] / n, sum[1] / n, sum[2] / n, sum[3] / n);
            }
        }
    }
    Ok(())
}
