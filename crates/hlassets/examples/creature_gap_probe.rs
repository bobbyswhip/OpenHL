//! Dev-only (2026-10-16 creature gap follow-ups): `creature_gap_probe mesh <pkg>...` prints each skeletal
//! mesh's first reference bones (local bind pose, UE cm / quat) and bounds; `creature_gap_probe anim
//! <pkg>...` prints each clip's `SequenceLength` and frame count (the emerge timing); `creature_gap_probe
//! diff <mesh a> <mesh b>` lists the bones whose local bind pose differs between two meshes.
use hlassets::{
    decode::{anim, skeletalmesh},
    locate,
    provider::Provider,
};

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let p = Provider::for_install(&install)?;
    let mut a = std::env::args().skip(1);
    let mode = a.next().unwrap_or_default();
    if mode == "diff" {
        let (x, y) = (a.next().unwrap_or_default(), a.next().unwrap_or_default());
        let o = skeletalmesh::Options { lod0_only: true, morphs: false };
        let (mx, my) = (skeletalmesh::decode(&p, &x, o)?, skeletalmesh::decode(&p, &y, o)?);
        for (i, b) in mx.refs.bones.iter().enumerate() {
            let Some(j) = my.refs.index_of(&b.name) else {
                println!("  only in a: {}", b.name);
                continue;
            };
            let (px, py) = (&mx.refs.pose[i], &my.refs.pose[j]);
            let dq = (0..4).map(|k| (px.rot[k].abs() - py.rot[k].abs()).abs()).fold(0.0f32, f32::max);
            let dt = (0..3).map(|k| (px.trans[k] - py.trans[k]).abs()).fold(0.0f32, f32::max);
            if dq > 0.05 || dt > 5.0 {
                println!("  {} (a {i} / b {j}): a {:?} | b {:?}", b.name, px, py);
            }
        }
        for b in &my.refs.bones {
            if mx.refs.index_of(&b.name).is_none() {
                println!("  only in b: {}", b.name);
            }
        }
        return Ok(());
    }
    for pkg in a {
        match mode.as_str() {
            "mesh" => {
                let m = skeletalmesh::decode(&p, &pkg, skeletalmesh::Options { lod0_only: true, morphs: false })?;
                println!("{} skeleton {:?} bones {} origin {:?} extent {:?}", m.name, m.skeleton_path, m.refs.len(), m.origin, m.extent);
                for (i, b) in m.refs.bones.iter().enumerate().take(6) {
                    println!("  {i} {} parent {} pose {:?}", b.name, b.parent, m.refs.pose[i]);
                }
            }
            "anim" => {
                let s = anim::decode(&p, &pkg)?;
                println!("{pkg}: {:.3} s, {} frames", s.sequence_length, s.num_frames);
            }
            "diff" => {}
            _ => anyhow::bail!("creature_gap_probe mesh|anim <package>..."),
        }
    }
    Ok(())
}
