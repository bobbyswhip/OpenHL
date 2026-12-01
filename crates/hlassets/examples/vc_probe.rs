//! Dev-only (WP-A, docs/research/render-gap-analysis.md §2.1): how many placed static mesh
//! components in the given umaps carry *painted* (per-instance override) vertex colours in their
//! `LODData`, and on which meshes, e.g. `vc_probe /Game/Levels/Hogwarts/...`. A bare name (no `/`)
//! is matched as a package-path substring (`VC_LIMIT` caps the umaps, default 20).
use hlassets::{locate, provider::Provider, reader::Reader, zen::Object};

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let p = Provider::for_install(&install)?;
    let limit: usize = std::env::var("VC_LIMIT").ok().and_then(|v| v.parse().ok()).unwrap_or(20);
    let mut umaps = vec![];
    for arg in std::env::args().skip(1) {
        if arg.starts_with('/') {
            umaps.push(arg);
        } else {
            let a = arg.to_ascii_lowercase();
            let mut hits: Vec<String> = p.packages().map(|(_, path, _)| path.to_owned()).filter(|x| x.to_ascii_lowercase().contains(&a)).collect();
            hits.sort();
            umaps.extend(hits.into_iter().take(limit));
        }
    }
    let (mut comps, mut painted, mut verts) = (0usize, 0usize, 0usize);
    let mut by_mesh: std::collections::BTreeMap<String, usize> = Default::default();
    for u in &umaps {
        let Ok(h) = p.header_by_path(u) else {
            println!("{u}: not found");
            continue;
        };
        let (mut c, mut pc) = (0, 0);
        for i in 0..h.exports.len() {
            let class = p.class_name(&h, i);
            if !class.ends_with("StaticMeshComponent") || class.contains("Instanced") {
                continue;
            }
            let Ok(o) = Object::load(&p, h.clone(), i) else { continue };
            c += 1;
            let mut r = Reader::at(&o.bytes, o.native_pos);
            if r.remaining() == 0 {
                continue;
            }
            let Ok(n) = r.count(2) else { continue };
            let mut nv_max = 0usize;
            for _ in 0..n {
                let (Ok(g), Ok(cf)) = (r.u8(), r.u8()) else { break };
                if g & 2 == 0 && r.skip(16).is_err() {
                    break;
                }
                if cf & 1 == 0 && r.u8().is_ok_and(|b| b == 1) {
                    let (Ok(cg), Ok(_)) = (r.u8(), r.u8()) else { break };
                    let _ = r.i32();
                    let nv = r.i32().unwrap_or(0);
                    if cg & 2 == 0 && nv > 0 {
                        if r.bulk_array().is_err() {
                            break;
                        }
                        nv_max = nv_max.max(nv as usize);
                    }
                }
            }
            if nv_max > 0 {
                pc += 1;
                verts += nv_max;
                let mesh = o.props.object("StaticMesh").map(|ix| p.obj_name(o.resolve(&p, ix)).unwrap_or_default()).unwrap_or_default();
                *by_mesh.entry(mesh).or_default() += 1;
            }
        }
        println!("{u}: {c} static mesh components, {pc} with painted vertex colours");
        comps += c;
        painted += pc;
    }
    println!("total: {comps} components, {painted} painted ({verts} LOD0 colour vertices)");
    let mut top: Vec<_> = by_mesh.into_iter().collect();
    top.sort_by_key(|t| std::cmp::Reverse(t.1));
    for (m, n) in top.iter().take(40) {
        println!("  {n:5}  {m}");
    }
    Ok(())
}
