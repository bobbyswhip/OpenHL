//! Dev-only (rc179): what HL's BodySetups say about pawn collision (`export::mesh::BodyKind`).
//!
//! ```text
//! body_setup_probe ini                          the project's physics shape-complexity setting
//! body_setup_probe mesh <package path>...       one mesh's BodySetup: trace flag, AggGeom counts
//! body_setup_probe census <world dir> <out.tsv> every pooled sidecar's mesh: body kind vs sidecar
//! ```
use std::path::Path;

use hlassets::{decode::staticmesh, export::mesh, locate, provider::Provider, zen::{ObjRef, Object}};
use rayon::prelude::*;
use serde_json::Value;

fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let install = locate::find_install()?;
    let p = Provider::for_install(&install)?;
    match a.first().map(String::as_str) {
        Some("ini") => {
            let inis: Vec<String> = p.legacy_files()?.filter(|f| f.ends_with(".ini") && f.contains("engine")).map(str::to_owned).collect();
            for f in inis {
                let Ok(b) = p.read_pak_file(&f) else { continue };
                let t = String::from_utf8_lossy(&b);
                let mut section = String::new();
                let hits: Vec<String> = t
                    .lines()
                    .filter_map(|l| {
                        let l = l.trim();
                        if l.starts_with('[') {
                            section = l.to_owned();
                        }
                        let key = l.split('=').next().unwrap_or("").trim_start_matches(['+', '-', '.', '!']);
                        key.eq_ignore_ascii_case("DefaultShapeComplexity").then(|| format!("{section} {l}"))
                    })
                    .collect();
                println!("{f}: {} bytes, {} PhysicsSettings section(s), {}", b.len(), t.matches("Engine.PhysicsSettings]").count(), if hits.is_empty() { "no DefaultShapeComplexity".to_owned() } else { hits.join("; ") });
            }
        }
        Some("mesh") => {
            for path in &a[1..] {
                let m = staticmesh::decode_summary(&p, path)?;
                let ObjRef::Export { .. } = m.body_setup else {
                    println!("{path}: no BodySetup -> {:?}", mesh::BodyKind::of(None));
                    continue;
                };
                let bs = Object::load_ref(&p, m.body_setup)?;
                // The native tail (cooked physics: bCooked + FFormatContainer): its size says whether UE cooked a
                // triangle mesh for it; the first bytes name the formats.
                let tail = &bs.bytes[bs.native_pos.min(bs.bytes.len())..];
                let fmt: String = tail.iter().take(64).map(|&b| if b.is_ascii_graphic() { b as char } else { '.' }).collect();
                println!("{path}: BodySetup native tail {} bytes: {fmt}", tail.len());
                let agg = bs.props.strukt("AggGeom");
                let n = |k: &str| agg.and_then(|a| a.array(k)).map_or(0, <[_]>::len);
                let names: Vec<&str> = bs.props.0.iter().map(|x| x.name.as_str()).collect();
                println!(
                    "{path}: CollisionTraceFlag={:?} box={} sphere={} sphyl={} convex={} tapered={} -> {:?}; props {names:?}",
                    bs.props.name("CollisionTraceFlag"),
                    n("BoxElems"),
                    n("SphereElems"),
                    n("SphylElems"),
                    n("ConvexElems"),
                    n("TaperedCapsuleElems"),
                    mesh::BodyKind::of(Some(&bs.props))
                );
            }
        }
        Some("exports") => {
            // `exports <package> [name filter]...`: every export (index, name, class); the properties of those
            // whose name contains a filter.
            let h = p.header_by_path(&a[1])?;
            for (i, e) in h.exports.iter().enumerate() {
                println!("#{i} {} ({})", e.name, p.class_name(&h, i));
                if a[2..].iter().any(|f| e.name.contains(f.as_str())) {
                    let o = Object::load_ref(&p, ObjRef::Export { pkg: h.id, index: i as u32 })?;
                    println!("{:#?}", o.props);
                }
            }
        }
        Some("census") => {
            let (world, out) = (Path::new(&a[1]), Path::new(&a[2]));
            let mut sides: Vec<_> = std::fs::read_dir(world.join("meshes"))?
                .flatten()
                .map(|e| e.path())
                .filter(|f| f.extension().is_some_and(|x| x == "json") && !f.file_name().unwrap().to_string_lossy().starts_with('_'))
                .collect();
            sides.sort();
            let rows: Vec<String> = sides
                .par_iter()
                .map(|f| {
                    let key = f.file_stem().unwrap().to_string_lossy().into_owned();
                    let v: Value = std::fs::read(f).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
                    let path = v["path"].as_str().unwrap_or("").to_owned();
                    let tri = v.pointer("/collision/use_trimesh").and_then(Value::as_bool);
                    let shapes = v.pointer("/collision/shapes").and_then(Value::as_array).map_or(0, Vec::len);
                    let kind = match mesh::body_kind_of(&p, &path) {
                        Ok(k) => k.as_str().to_owned(),
                        Err(e) => format!("ERR {}", format!("{e:#}").replace('\t', " ")),
                    };
                    // Cooked physics bytes after the BodySetup's properties (-1: no BodySetup / unreadable).
                    let pkg = hlassets::decode::splinemesh::SplineParams::split(&path).0;
                    let cooked = staticmesh::decode_summary(&p, pkg)
                        .ok()
                        .filter(|m| matches!(m.body_setup, ObjRef::Export { .. }))
                        .and_then(|m| Object::load_ref(&p, m.body_setup).ok())
                        .map_or(-1, |o| o.bytes.len().saturating_sub(o.native_pos) as i64);
                    let kind = format!("{kind}\t{cooked}");
                    let b = |k: &str, i: usize| v.pointer(&format!("/bounds/{k}/{i}")).and_then(Value::as_f64).unwrap_or(0.0);
                    let size = [b("max", 0) - b("min", 0), b("max", 1) - b("min", 1), b("max", 2) - b("min", 2)];
                    format!("{key}\t{kind}\t{tri:?}\t{shapes}\t{:.2}\t{:.2}\t{:.2}\t{path}\n", size[0], size[1], size[2])
                })
                .collect();
            let mut s = String::from("key\tkind\tuse_trimesh\tshapes\tsx\tsy\tsz\tpath\n");
            rows.iter().for_each(|r| s.push_str(r));
            std::fs::write(out, s)?;
            println!("census: {} sidecars -> {}", rows.len(), out.display());
        }
        _ => eprintln!("usage: body_setup_probe ini | mesh <path>... | census <world dir> <out.tsv>"),
    }
    Ok(())
}
