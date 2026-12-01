//! Dev probe (dungeon mouths, 2026-10-15): what HL places near a point. Gathers the given levels
//! (Bevy point, Overland origin) and lists (a) gathered instances whose world AABB comes within `r`
//! metres, with their collision flag, and (b) every component export with a world transform within
//! `r` metres whose class is not a plain static mesh component (blueprints, hidden / unhandled parts).
//! Not wired into any build.
//!
//! `cargo run -p hlassets --example near_probe -- <x> <y> <z> <r_m> <umap>...`
//! `... <x> <y> <z> <r_m> --vault <index.json> <region key>`: that vault region's levels, placed.
use hlassets::decode::level::{Gatherer, Options};
use hlassets::decode::math::{D3, world_aabb};
use hlassets::worldindex::DEFAULT_ORIGIN;
use hlassets::{locate, provider::Provider, zen::ObjRef};

fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let f = |i: usize| a[i].parse::<f64>().unwrap_or(0.0);
    let (bx, by, bz, r) = (f(0), f(1), f(2), f(3) * 100.0);
    let o = DEFAULT_ORIGIN;
    let p = D3::new(bx * 100.0 + o[0], bz * 100.0 + o[1], by * 100.0 + o[2]);
    let install = locate::find_install()?;
    let pr = Provider::for_install(&install)?;
    let mut levels: Vec<String> = a[4..].to_vec();
    let mut place = None;
    if a.get(4).is_some_and(|x| x == "--vault") {
        let (ix, _) = hlassets::worldindex::load_or_build(&pr, &install.build_id, std::path::Path::new(&a[5]), false)?;
        let r = ix.region(&a[6]).expect("vault region").clone();
        place = r.instance_placement();
        levels = r.detail.clone();
    }
    for umap in &levels {
        let mut g = Gatherer::new(&pr, Options { world_mode: true, radius_cm: None, origin: D3::ZERO, no_placement: false });
        if let Some(x) = place {
            g.set_placement(umap, x);
        }
        g.gather(umap);
        g.finish();
        println!("=== {umap}  (skipped: {:?})", g.out.skipped.iter().take(12).collect::<Vec<_>>());
        let insts = g.out.instances.clone();
        for i in &insts {
            let Some(m) = g.out.meshes.get(&i.mesh).cloned() else { continue };
            for w in &i.world {
                let (lo, hi) = world_aabb(m.origin, m.extent, w);
                let d = (lo.sub(p).max(p.sub(hi)).max(D3::ZERO)).len();
                if d <= r {
                    let hid = match i.comp {
                        ObjRef::Export { pkg, index } => pr.header(pkg).ok().and_then(|h| {
                            let a = pr.resolve(&h, h.exports[index as usize].outer);
                            g.prop_bool(a, "bHidden")
                        }),
                        _ => None,
                    };
                    println!("  inst {:<60} d {:5.1} m col {} actor_bHidden {:?} src {}", i.mesh.rsplit('/').next().unwrap_or(""), d / 100.0, i.collision, hid, i.source);
                }
            }
        }
        let Ok(h) = pr.header_by_path(umap) else { continue };
        let placement = g.resolve_placement(umap, 0);
        for k in 0..h.exports.len() {
            let e = &h.exports[k];
            if e.is_template() || e.data_offset == u64::MAX {
                continue;
            }
            let chain = pr.class_chain(&h, k);
            if !chain.iter().any(|c| c.ends_with("Component")) || chain.first().is_some_and(|c| c == "StaticMeshComponent" || c == "HierarchicalInstancedStaticMeshComponent" || c == "InstancedStaticMeshComponent") {
                continue;
            }
            let rf = ObjRef::Export { pkg: h.id, index: k as u32 };
            let w = hlassets::decode::math::Xf::compose(g.component_level_xf(rf, 0), placement);
            let d = w.t.sub(p).len();
            if d <= r {
                let outer = pr.obj_name(pr.resolve(&h, e.outer)).unwrap_or_default();
                println!("  comp {:<40} {:<36} in {:<40} d {:5.1} m", e.name, chain.first().cloned().unwrap_or_default(), outer, d / 100.0);
            }
        }
    }
    Ok(())
}
