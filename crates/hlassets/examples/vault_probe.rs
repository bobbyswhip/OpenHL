//! Dev probe (dungeon/vault streaming, 2026-10-15): what an Overland vault hallway level streams
//! and where. Dumps every `Ava*` / `*Vault*` actor or component in the given umaps (class, name,
//! level transform, properties), and every volume set in `*_STREAM` umaps (LevelToStream,
//! dependents, LODs, LevelPlacementActor transform). Not wired into any build.
//!
//! `cargo run -p hlassets --example vault_probe -- <umap path>...`
use hlassets::decode::{level, math::D3};
use hlassets::{locate, provider::Provider, zen::ObjRef};

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let p = Provider::for_install(&install)?;
    let opts = level::Options { world_mode: true, radius_cm: None, origin: D3::ZERO, no_placement: false };
    let mut g = level::Gatherer::new(&p, opts);
    for umap in std::env::args().skip(1) {
        println!("=== {umap}");
        let h = match p.header_by_path(&umap) {
            Ok(h) => h,
            Err(e) => {
                println!("  (no header: {e:#})");
                continue;
            }
        };
        for i in 0..h.exports.len() {
            let e = &h.exports[i];
            if e.is_template() || e.data_offset == u64::MAX {
                continue;
            }
            let cls = p.class_name(&h, i);
            let chain = p.class_chain(&h, i);
            if let Ok(ix) = std::env::var("PROBE_INDEX")
                && ix.parse::<usize>().ok() != Some(i)
            {
                continue;
            }
            let extra = std::env::var("PROBE_MATCH").ok().or_else(|| std::env::var("PROBE_INDEX").ok().map(|_| String::new()));
            if let Some(m) = &extra {
                if !(cls.contains(m.as_str()) || e.name.contains(m.as_str())) {
                    continue;
                }
            }
            let interesting = extra.is_some() || cls.contains("Volume") || cls.contains("Fog") || cls.contains("PostProcess") || cls.contains("Ava") || cls.contains("Vault") || e.name.contains("Vault") || cls.contains("VolumeSet") || cls.contains("Placement") || chain.iter().any(|c| c.contains("Ava"));
            if !interesting {
                continue;
            }
            let r = ObjRef::Export { pkg: h.id, index: i as u32 };
            let xf = g.component_level_xf(r, 0);
            println!("  [{i}] {} : {cls} (chain {:?})\n      level xf t {:?} yaw {:.2} s {:?}", e.name, chain.iter().take(4).collect::<Vec<_>>(), xf.t.arr().map(|v| v.round()), xf.r.yaw_deg(), xf.s.arr());
            if let Some(o) = g.obj(r) {
                let s = format!("{:?}", o.props);
                println!("      props {}", &s[..s.len().min(3000)]);
            }
            if cls.ends_with("VolumeSet") {
                for k in ["LevelToStream", "LevelLodToStream0", "LevelLodToStream1"] {
                    println!("      {k} = {:?}", g.prop_soft(r, k));
                }
                println!("      Dependent = {:?}", g.prop_soft_array(r, "DependentLevelsToStream"));
                if let Some(a) = g.prop_obj(r, "LevelPlacementActor")
                    && let Some(root) = g.prop_obj(a, "RootComponent")
                {
                    let x = g.component_level_xf(root, 0);
                    println!("      placement actor root t {:?} yaw {:.2}", x.t.arr().map(|v| v.round()), x.r.yaw_deg());
                }
            }
        }
    }
    Ok(())
}
