//! Dev probe for missing forest trees (RC35, Forbidden Forest): every instanced mesh component
//! (ISM / HISM / foliage) of the given maps with its mesh, owner, flags, native-data size and what
//! `per_instance_data` makes of it (count or error), plus the first native bytes of empty ones.
//! `tree_probe <map...>` (package paths, e.g. /Game/Levels/Overland/HOG/HN_AU). Read-only.
use hlassets::decode::level::{Gatherer, Options, per_instance_data};
use hlassets::decode::math::D3;
use hlassets::provider::Provider;
use hlassets::zen::ObjRef;

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let install = hlassets::locate::find_install()?;
    let p = Provider::for_install(&install)?;
    let opts = Options { world_mode: true, radius_cm: None, origin: D3::ZERO, no_placement: true };
    let mut g = Gatherer::new(&p, opts);
    for m in &args {
        let h = p.header_by_path(m)?;
        println!("== {m} ({} exports)", h.exports.len());
        for i in 0..h.exports.len() {
            let e = &h.exports[i];
            if e.is_template() || e.data_offset == u64::MAX {
                continue;
            }
            let chain = p.class_chain(&h, i);
            if !chain.iter().any(|c| c.ends_with("InstancedStaticMeshComponent")) {
                continue;
            }
            let r = ObjRef::Export { pkg: h.id, index: i as u32 };
            let Some(o) = g.obj(r) else {
                println!("  {} [{}]: unreadable", e.name, chain[0]);
                continue;
            };
            let owner = p.obj_name(p.resolve(&h, e.outer)).unwrap_or_default();
            let mesh = g.prop_obj(r, "StaticMesh").and_then(|m| p.obj_name(m)).unwrap_or_default();
            let hidden = g.prop_bool(r, "bHiddenInGame").unwrap_or(false);
            let vis = g.prop_bool(r, "bVisible").unwrap_or(true);
            let native = o.bytes.len().saturating_sub(o.native_pos);
            let parsed = match per_instance_data(&o) {
                Ok(v) => format!("{} instances", v.len()),
                Err(err) => format!("ERR {err:#}"),
            };
            let names: Vec<String> = o.props.0.iter().take(40).map(|x| x.name.to_string()).collect();
            println!("  {owner}.{} [{}] mesh={mesh} hidden={hidden} visible={vis} native={native}B -> {parsed}", e.name, chain[0]);
            if parsed.starts_with("0 ") || parsed.starts_with("ERR") {
                let end = (o.native_pos + 64).min(o.bytes.len());
                println!("      props: {names:?}");
                println!("      native[..64]: {:02x?}", &o.bytes[o.native_pos..end]);
            }
        }
    }
    Ok(())
}
