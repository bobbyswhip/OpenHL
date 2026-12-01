//! Dev probe for HL's invisible player blockers (docs/design/asset-gaps.md, Viaduct terrace rail):
//! `census <path prefix> [class substr...]` maps under a prefix with exports whose class chain
//! names a blocker (default: BlockingVolume / InvisibleWall / Blocker), per class and per map ·
//! `near <x,y,z bevy m> <r m> <map...>` brush / box / hidden mesh components whose world AABB
//! comes within `r` (horizontal) of a Bevy-space point, with owner class and pawn blocking ·
//! `gather <x,y,z> <r m> <map...>` the gatherer's own `blockers` near the point (what the export
//! writes). Read-only: the HL install plus the cached world index.
use std::collections::BTreeMap;

use hlassets::decode::level::{Gatherer, Options};
use hlassets::decode::math::{D3, Xf};
use hlassets::provider::Provider;
use hlassets::zen::ObjRef;

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let install = hlassets::locate::find_install()?;
    let p = Provider::for_install(&install)?;
    let mode = args.first().map(String::as_str).unwrap_or("census");
    match mode {
        "census" => {
            let prefix = args.get(1).cloned().unwrap_or_else(|| "/Game/Environment/Hogwarts".into());
            let wants: Vec<String> = if args.len() > 2 { args[2..].iter().map(|s| s.to_ascii_lowercase()).collect() } else { vec!["blockingvolume".into(), "invisiblewall".into(), "blocker".into()] };
            let maps: Vec<String> = p.packages().filter(|(_, path, m)| *m && path.starts_with(&prefix)).map(|(_, path, _)| path.to_owned()).collect();
            let mut by_class: BTreeMap<String, usize> = BTreeMap::new();
            let mut by_map: BTreeMap<String, usize> = BTreeMap::new();
            for m in &maps {
                let Ok(h) = p.header_by_path(m) else { continue };
                for i in 0..h.exports.len() {
                    let e = &h.exports[i];
                    if e.is_template() || e.data_offset == u64::MAX {
                        continue;
                    }
                    let chain = p.class_chain(&h, i);
                    let joined = chain.join("<");
                    if wants.iter().any(|w| joined.to_ascii_lowercase().contains(w)) {
                        *by_class.entry(joined).or_default() += 1;
                        *by_map.entry(m.clone()).or_default() += 1;
                    }
                }
            }
            println!("{} maps under {prefix}", maps.len());
            for (k, v) in &by_class {
                println!("{v:6} {k}");
            }
            for (k, v) in &by_map {
                println!("{v:6} {k}");
            }
        }
        // `profiles <prefix>`: collision profiles of every box / brush / capsule / sphere component
        // (owner class) under a path prefix, with one example each.
        "profiles" => {
            let prefix = args.get(1).cloned().unwrap_or_else(|| "/Game/Environment/Hogwarts".into());
            let maps: Vec<String> = p.packages().filter(|(_, path, m)| *m && path.starts_with(&prefix)).map(|(_, path, _)| path.to_owned()).collect();
            let opts = Options { world_mode: true, radius_cm: None, origin: D3::ZERO, no_placement: true };
            let mut g = Gatherer::new(&p, opts);
            let mut by: BTreeMap<String, (usize, String)> = BTreeMap::new();
            for m in &maps {
                let Ok(h) = p.header_by_path(m) else { continue };
                for i in 0..h.exports.len() {
                    let e = &h.exports[i];
                    if e.is_template() || e.data_offset == u64::MAX {
                        continue;
                    }
                    let chain = p.class_chain(&h, i);
                    let Some(ty) = chain.iter().find(|c| matches!(c.as_str(), "BoxComponent" | "BrushComponent" | "CapsuleComponent" | "SphereComponent")).cloned() else { continue };
                    let r = ObjRef::Export { pkg: h.id, index: i as u32 };
                    if g.obj(r).is_none() {
                        continue;
                    }
                    let body = g.prop_struct(r, "BodyInstance");
                    let profile = body.as_ref().and_then(|b| b.name("CollisionProfileName").map(str::to_owned)).unwrap_or_default();
                    let pawn = body
                        .as_ref()
                        .and_then(|b| b.strukt("CollisionResponses").and_then(|c| c.array("ResponseArray")).map(|a| a.to_vec()))
                        .unwrap_or_default()
                        .iter()
                        .filter_map(|x| x.as_struct())
                        .find(|x| x.name("Channel") == Some("Pawn"))
                        .and_then(|x| x.name("Response").map(str::to_owned))
                        .unwrap_or_default();
                    let owner = p.resolve(&h, e.outer);
                    let owner_cls = match owner {
                        ObjRef::Export { index, .. } => p.class_chain(&h, index as usize).first().cloned().unwrap_or_default(),
                        _ => "?".into(),
                    };
                    let owner_cls = if owner_cls.contains("Volume") || owner_cls.starts_with("BP_") { owner_cls } else { "*".into() };
                    let k = format!("{ty} profile={profile:?} pawn={pawn:?} owner={owner_cls}");
                    let ex = format!("{}:{}", m.rsplit('/').next().unwrap_or(m), p.obj_name(owner).unwrap_or_default());
                    by.entry(k).or_insert((0, ex)).0 += 1;
                }
            }
            for (k, (n, ex)) in &by {
                println!("{n:6} {k}   e.g. {ex}");
            }
        }
        "near" | "gather" => {
            let ix_path = hlassets::export::world::rt_dir(&hlassets::locate::cache_dir(&install.build_id)?)?.join("index.json");
            let ix: hlassets::worldindex::WorldIndex = serde_json::from_slice(&std::fs::read(ix_path)?)?;
            let v: Vec<f64> = args[1].split(',').map(|x| x.trim().parse().unwrap()).collect();
            let rad: f64 = args[2].parse::<f64>()? * 100.0;
            let o = ix.origin_ue_cm;
            let ue = D3::new(v[0] * 100.0 + o[0], v[2] * 100.0 + o[1], v[1] * 100.0 + o[2]);
            let origin = D3::new(o[0], o[1], o[2]);
            let opts = Options { world_mode: true, radius_cm: None, origin, no_placement: false };
            let mut g = Gatherer::new(&p, opts);
            g.streamer_hints = ix.hints();
            let near = |lo: D3, hi: D3| {
                let dx = (ue.x - ue.x.clamp(lo.x, hi.x)).abs();
                let dy = (ue.y - ue.y.clamp(lo.y, hi.y)).abs();
                dx.max(dy) <= rad
            };
            if mode == "gather" {
                // `ALL:<prefix>` expands to every map under the prefix.
                let mut maps = vec![];
                for m in &args[3..] {
                    match m.strip_prefix("ALL:") {
                        Some(pre) => maps.extend(p.packages().filter(|(_, path, is)| *is && path.starts_with(pre)).map(|(_, path, _)| path.to_owned())),
                        None => maps.push(m.clone()),
                    }
                }
                for m in &maps {
                    g.gather(m);
                }
                let mut by_class: BTreeMap<String, usize> = BTreeMap::new();
                for b in &g.out.blockers {
                    *by_class.entry(b.class.clone()).or_default() += 1;
                    let (lo, hi) = b.world_aabb();
                    if near(lo, hi) {
                        println!("{} [{}] {} hulls, bevy y {:.2}..{:.2} x {:.1}..{:.1} z {:.1}..{:.1}", b.source, b.class, b.hulls.len(), (lo.z - o[2]) / 100.0, (hi.z - o[2]) / 100.0, (lo.x - o[0]) / 100.0, (hi.x - o[0]) / 100.0, (lo.y - o[1]) / 100.0, (hi.y - o[1]) / 100.0);
                    }
                }
                println!("{} blockers {by_class:?}; skipped {:?}", g.out.blockers.len(), g.out.skipped.iter().filter(|(k, _)| k.contains("block")).collect::<Vec<_>>());
                return Ok(());
            }
            for m in &args[3..] {
                let Ok(h) = p.header_by_path(m) else {
                    println!("missing {m}");
                    continue;
                };
                let placement = g.resolve_placement(&h.path, 0);
                for i in 0..h.exports.len() {
                    let e = &h.exports[i];
                    if e.is_template() || e.data_offset == u64::MAX {
                        continue;
                    }
                    let chain = p.class_chain(&h, i);
                    let ty = chain.first().cloned().unwrap_or_default();
                    let r = ObjRef::Export { pkg: h.id, index: i as u32 };
                    let is_brush = chain.iter().any(|c| c == "BrushComponent");
                    let is_box = chain.iter().any(|c| c == "BoxComponent");
                    let is_hidden_mesh = chain.iter().any(|c| c == "StaticMeshComponent") && g.obj(r).is_some() && (g.prop_bool(r, "bHiddenInGame").unwrap_or(false) || !g.prop_bool(r, "bVisible").unwrap_or(true));
                    if !(is_brush || is_box || is_hidden_mesh) || g.obj(r).is_none() {
                        continue;
                    }
                    let world = Xf::compose(g.component_level_xf(r, 0), placement);
                    let local: Vec<D3> = if is_brush {
                        hlassets::decode::level::brush_points(&mut g, r)
                    } else if is_box {
                        let e = g.prop(r, "BoxExtent", |_, v| v.as_vector()).map_or(D3::new(32.0, 32.0, 32.0), D3::from_f32);
                        corners(e)
                    } else {
                        let ext = g.prop_obj(r, "StaticMesh").and_then(|m| p.obj_package_path(m)).and_then(|mp| hlassets::decode::staticmesh::decode_summary(&p, &mp).ok()).map(|sm| (D3::from_f32(sm.origin), D3::from_f32(sm.extent)));
                        match ext {
                            Some((c, e)) => corners(e).into_iter().map(|x| x.add(c)).collect(),
                            None => vec![],
                        }
                    };
                    if local.is_empty() {
                        continue;
                    }
                    let (mut lo, mut hi) = (D3::new(f64::MAX, f64::MAX, f64::MAX), D3::new(f64::MIN, f64::MIN, f64::MIN));
                    for q in &local {
                        let w = world.apply(*q);
                        lo = D3::new(lo.x.min(w.x), lo.y.min(w.y), lo.z.min(w.z));
                        hi = D3::new(hi.x.max(w.x), hi.y.max(w.y), hi.z.max(w.z));
                    }
                    if !near(lo, hi) {
                        continue;
                    }
                    let owner = p.resolve(&h, e.outer);
                    let owner_cls = match owner {
                        ObjRef::Export { index, .. } => p.class_chain(&h, index as usize).join("<"),
                        _ => "?".into(),
                    };
                    let body = g.prop_struct(r, "BodyInstance");
                    let profile = body.as_ref().and_then(|b| b.name("CollisionProfileName").map(str::to_owned)).unwrap_or_default();
                    let mesh = if is_hidden_mesh { g.prop_obj(r, "StaticMesh").and_then(|m| p.obj_name(m)).unwrap_or_default() } else { String::new() };
                    let blocks = g.component_blocks_pawn(r);
                    println!(
                        "{:28} {:36} owner {} ({owner_cls}) profile {profile:?} blocks_pawn {blocks} {mesh} bevy y {:.2}..{:.2} x {:.1}..{:.1} z {:.1}..{:.1} [{}]",
                        ty,
                        e.name,
                        p.obj_name(owner).unwrap_or_default(),
                        (lo.z - o[2]) / 100.0,
                        (hi.z - o[2]) / 100.0,
                        (lo.x - o[0]) / 100.0,
                        (hi.x - o[0]) / 100.0,
                        (lo.y - o[1]) / 100.0,
                        (hi.y - o[1]) / 100.0,
                        m.rsplit('/').next().unwrap_or(m),
                    );
                }
            }
        }
        _ => anyhow::bail!("modes: census | near | gather"),
    }
    Ok(())
}

fn corners(e: D3) -> Vec<D3> {
    let mut v = vec![];
    for sx in [-1.0, 1.0] {
        for sy in [-1.0, 1.0] {
            for sz in [-1.0, 1.0] {
                v.push(D3::new(e.x * sx, e.y * sy, e.z * sz));
            }
        }
    }
    v
}
