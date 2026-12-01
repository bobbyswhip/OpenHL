//! Dev probe for asset gaps (docs/design/asset-gaps.md; the summary tool is `openhl assets audit`):
//! `maps [filter]` unstreamed maps by folder · `unref <out.tsv> [filter]` their content ·
//! `meshes <map...>` placed meshes by count · `comp <map> <class>` components of a class ·
//! `refs <s>` maps whose name map mentions `s` (who streams a level) · `grep <map> <s>` exports
//! whose properties mention `s` · `at <x,y,z> <r m> <map...>` instances covering a Bevy-space point.
use std::collections::{BTreeMap, HashSet};

use hlassets::provider::Provider;
use hlassets::zen::{ObjRef, Object};

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let install = hlassets::locate::find_install()?;
    let p = Provider::for_install(&install)?;
    let cache = hlassets::locate::cache_dir(&install.build_id)?;
    let rt = hlassets::export::world::rt_dir(&cache)?;
    let (ix, _) = hlassets::worldindex::load_or_build(&p, &install.build_id, &rt.join("index.json"), false)?;
    let mode = args.first().map(String::as_str).unwrap_or("maps");
    match mode {
        "maps" => {
            let mut refd: HashSet<String> = HashSet::new();
            for r in &ix.regions {
                for l in r.detail.iter().chain(&r.proxy).chain(&r.proxy_lod2).chain(r.seasonal.values().flatten()).chain(r.seasonal_proxy.values().flatten()).chain(&r.objects_only) {
                    refd.insert(l.to_ascii_lowercase());
                }
                for s in &r.streaming {
                    refd.insert(s.stream_umap.to_ascii_lowercase());
                }
            }
            let mut by: BTreeMap<String, Vec<String>> = BTreeMap::new();
            let mut total = 0;
            for (_, path, is_map) in p.packages() {
                if !is_map {
                    continue;
                }
                total += 1;
                if refd.contains(&path.to_ascii_lowercase()) {
                    continue;
                }
                let parts: Vec<&str> = path.split('/').collect();
                let top = parts.iter().take(4).cloned().collect::<Vec<_>>().join("/");
                by.entry(top).or_default().push(path.to_owned());
            }
            println!("{total} maps, {} referenced", refd.len());
            for (k, v) in &by {
                println!("{:6} {k}", v.len());
                if args.get(1).is_some_and(|f| k.to_ascii_lowercase().contains(&f.to_ascii_lowercase())) {
                    for m in v {
                        println!("        {m}");
                    }
                }
            }
        }
        // `comp <map> <class substring>`: components of a class in a map with owner + template + key props.
        "comp" => {
            let h = p.header_by_path(&args[1])?;
            let want = args[2].to_ascii_lowercase();
            let mut n = 0;
            for i in 0..h.exports.len() {
                let e = &h.exports[i];
                if e.is_template() || e.data_offset == u64::MAX {
                    continue;
                }
                let chain = p.class_chain(&h, i);
                if !chain.iter().any(|c| c.to_ascii_lowercase().contains(&want)) {
                    continue;
                }
                n += 1;
                if n > 12 {
                    continue;
                }
                let owner = p.resolve(&h, e.outer);
                let owner_cls = match owner {
                    ObjRef::Export { index, .. } => p.class_chain(&h, index as usize).join("<"),
                    _ => "?".into(),
                };
                let o = Object::load(&p, h.clone(), i)?;
                let tmpl = o.template(&p);
                let tname = p.obj_package_path(tmpl).map(|pp| format!("{pp}.{}", p.obj_name(tmpl).unwrap_or_default())).unwrap_or_default();
                let names: Vec<String> = o.props.0.iter().map(|x| x.name.clone()).collect();
                println!("{} [{}] owner {} ({owner_cls}) tmpl {tname} native {} props {names:?}", e.name, chain.join("<"), p.obj_name(owner).unwrap_or_default(), o.bytes.len() - o.native_pos);
                for k in ["StaticMesh", "ChildActorClass", "ChildActor", "DecalMaterial", "SkeletalMesh", "Elements", "Material", "WorldAsset", "TilesToForceLoad", "LevelToStream", "DecalSize", "SortOrder"] {
                    if let Some(v) = o.props.get(k) {
                        println!("    {k} = {}", short(&format!("{v:?}")));
                    }
                }
            }
            println!("{n} components");
        }
        // `unref <out.tsv> [filter]`: gathers every unreferenced world map (instances, meshes, skips).
        "unref" => {
            let mut refd: HashSet<String> = HashSet::new();
            for r in &ix.regions {
                for l in r.detail.iter().chain(&r.proxy).chain(&r.proxy_lod2).chain(r.seasonal.values().flatten()).chain(r.seasonal_proxy.values().flatten()).chain(&r.objects_only) {
                    refd.insert(l.to_ascii_lowercase());
                }
            }
            let mut skipped_by_region: BTreeMap<String, String> = BTreeMap::new();
            for r in &ix.regions {
                for s in &r.skipped {
                    skipped_by_region.insert(s.split(' ').next().unwrap_or(s).to_ascii_lowercase(), format!("{} [{}]", s, r.key));
                }
            }
            let filter = args.get(2).map(|s| s.to_ascii_lowercase());
            let maps: Vec<String> = p
                .packages()
                .filter(|(_, path, m)| *m && !refd.contains(&path.to_ascii_lowercase()))
                .map(|(_, path, _)| path.to_owned())
                .filter(|path| ["/Game/Environment/Hogwarts/", "/Game/Environment/Hogsmeade/", "/Game/Levels/Overland/"].iter().any(|f| path.starts_with(f)))
                .filter(|path| filter.as_ref().is_none_or(|f| path.to_ascii_lowercase().contains(f)))
                .collect();
            use rayon::prelude::*;
            let hints = ix.hints();
            let origin = hlassets::decode::math::D3::new(ix.origin_ue_cm[0], ix.origin_ue_cm[1], ix.origin_ue_cm[2]);
            let rows: Vec<String> = maps
                .par_iter()
                .map(|m| {
                    let opts = hlassets::decode::level::Options { world_mode: true, radius_cm: None, origin, no_placement: false };
                    let mut g = hlassets::decode::level::Gatherer::new(&p, opts);
                    g.streamer_hints = hints.clone();
                    g.gather(m);
                    let n: usize = g.out.instances.iter().map(|i| i.world.len()).sum();
                    let meshes = g.out.meshes.len();
                    let place = g.out.placement.get(&m.to_ascii_lowercase()).map(|c| c.len()).unwrap_or(0);
                    let mut top: Vec<(&String, &usize)> = g.out.skipped.iter().collect();
                    top.sort_by_key(|x| std::cmp::Reverse(*x.1));
                    let top: Vec<String> = top.iter().take(4).map(|(k, v)| format!("{k}={v}")).collect();
                    let why = skipped_by_region.get(&m.to_ascii_lowercase()).cloned().unwrap_or_default();
                    format!("{n}\t{meshes}\t{}\t{place}\t{m}\t{why}\t{}", g.out.lights.len(), top.join(" "))
                })
                .collect();
            let mut s = String::from("instances\tmeshes\tlights\tplacement_chain\tmap\tindex_skip\ttop_skips\n");
            for r in rows {
                s.push_str(&r);
                s.push('\n');
            }
            std::fs::write(&args[1], s)?;
            println!("{} maps", maps.len());
        }
        // `meshes <map...>`: placed meshes by instance count (kind, owner actor class, hidden reasons).
        "meshes" => {
            let origin = hlassets::decode::math::D3::new(ix.origin_ue_cm[0], ix.origin_ue_cm[1], ix.origin_ue_cm[2]);
            let opts = hlassets::decode::level::Options { world_mode: true, radius_cm: None, origin, no_placement: false };
            let mut g = hlassets::decode::level::Gatherer::new(&p, opts);
            g.streamer_hints = ix.hints();
            for m in &args[1..] {
                g.gather(m);
            }
            let mut by: BTreeMap<String, (usize, String, String)> = BTreeMap::new();
            for i in &g.out.instances {
                let owner = match p.outer_of(i.comp) {
                    r @ ObjRef::Export { pkg, index } => p.header(pkg).map(|h| p.class_name(&h, index as usize)).unwrap_or_default() + &format!("/{}", p.obj_name(r).unwrap_or_default()),
                    _ => String::new(),
                };
                let e = by.entry(i.mesh.rsplit('/').next().unwrap_or(&i.mesh).to_owned()).or_insert((0, i.kind.to_owned(), owner));
                e.0 += i.world.len();
            }
            let mut v: Vec<_> = by.into_iter().collect();
            v.sort_by_key(|x| std::cmp::Reverse(x.1.0));
            for (m, (n, k, o)) in v.iter().take(60) {
                println!("{n:6} {k:7} {m:50} {o}");
            }
            println!("skipped {:?}", g.out.skipped);
        }
        // `refs <substring>`: map packages whose name map mentions the substring (soft references).
        "refs" => {
            let needle = args[1].to_ascii_lowercase();
            use rayon::prelude::*;
            let maps: Vec<(u64, String)> = p.packages().filter(|(_, _, m)| *m).map(|(id, path, _)| (id, path.to_owned())).collect();
            let mut hits: Vec<String> = maps
                .par_iter()
                .filter_map(|(id, path)| {
                    let h = p.header_uncached(*id).ok()?;
                    let n: Vec<&String> = h.names.iter().filter(|s| s.to_ascii_lowercase().contains(&needle)).collect();
                    (!n.is_empty()).then(|| format!("{path}: {:?}", n.iter().take(6).collect::<Vec<_>>()))
                })
                .collect();
            hits.sort();
            for h in hits {
                println!("{h}");
            }
        }
        // `grep <map> <substring>`: exports whose properties mention the substring.
        "grep" => {
            let h = p.header_by_path(&args[1])?;
            let needle = args[2].to_ascii_lowercase();
            for i in 0..h.exports.len() {
                let Ok(o) = Object::load(&p, h.clone(), i) else { continue };
                for pr in &o.props.0 {
                    let s = format!("{:?}", pr.value);
                    if s.to_ascii_lowercase().contains(&needle) {
                        let idx = s.to_ascii_lowercase().find(&needle).unwrap_or(0);
                        let lo = idx.saturating_sub(200);
                        let hi = (idx + 200).min(s.len());
                        println!("{} [{}] .{} = ...{}...", h.exports[i].name, p.class_name(&h, i), pr.name, s.get(lo..hi).unwrap_or(""));
                    }
                }
            }
        }
        // `at <bevy x,y,z> <radius m> <map...>`: instances whose world AABB is within radius (xz) of the point.
        "at" => {
            let v: Vec<f64> = args[1].split(',').map(|x| x.trim().parse().unwrap()).collect();
            let rad: f64 = args[2].parse()?;
            let o = ix.origin_ue_cm;
            let ue = hlassets::decode::math::D3::new(v[0] * 100.0 + o[0], v[2] * 100.0 + o[1], v[1] * 100.0 + o[2]);
            let origin = hlassets::decode::math::D3::new(o[0], o[1], o[2]);
            let opts = hlassets::decode::level::Options { world_mode: true, radius_cm: None, origin, no_placement: false };
            let mut g = hlassets::decode::level::Gatherer::new(&p, opts);
            g.streamer_hints = ix.hints();
            for m in &args[3..] {
                g.gather(m);
                println!("placement {m}: {:?}", g.out.placement.get(&m.to_ascii_lowercase()));
            }
            g.finish();
            for i in &g.out.instances {
                let Some(m) = g.out.meshes.get(&i.mesh) else { continue };
                for w in &i.world {
                    let (lo, hi) = hlassets::decode::math::world_aabb(m.origin, m.extent, w);
                    let dx = (ue.x - ue.x.clamp(lo.x, hi.x)).abs();
                    let dy = (ue.y - ue.y.clamp(lo.y, hi.y)).abs();
                    if dx.max(dy) <= rad * 100.0 {
                        println!(
                            "{:8} {:50} {} zrange bevy y {:.2}..{:.2} coll {} mats {:?} err {:?}",
                            i.kind,
                            i.mesh.rsplit('/').next().unwrap_or(""),
                            i.source,
                            (lo.z - o[2]) / 100.0,
                            (hi.z - o[2]) / 100.0,
                            i.collision,
                            i.materials,
                            m.error
                        );
                    }
                }
            }
            println!("skipped {:?}", g.out.skipped);
        }
        // `tier <region>[/<tier>]...`: materialise tiers through the real exporter; print the instance centroid / bounds (Bevy).
        "tier" => {
            drop(ix);
            let w = hlassets::export::world::RtWorld::open(std::sync::Arc::new(p), &install.build_id, &cache)?;
            println!("index format {} regions {}", w.index.format, w.index.regions.len());
            for a in &args[1..] {
                let (region, tier) = a.split_once('/').unwrap_or((a.as_str(), "detail"));
                let rep = w.ensure_tier(region, tier)?;
                let lj: serde_json::Value = serde_json::from_slice(&std::fs::read(w.tier_dir(region, tier).join("level.json"))?)?;
                let (mut lo, mut hi, mut n) = ([f64::MAX; 3], [f64::MIN; 3], 0usize);
                for i in lj["instances"].as_array().into_iter().flatten() {
                    for t in i["transforms"].as_array().into_iter().flatten() {
                        for k in 0..3 {
                            let v = t[k].as_f64().unwrap_or(0.0);
                            lo[k] = lo[k].min(v);
                            hi[k] = hi[k].max(v);
                        }
                        n += 1;
                    }
                }
                let r = w.index.region(region);
                println!("{region}/{tier}: {} instances (report {}), pivots x {:.1}..{:.1} y {:.1}..{:.1} z {:.1}..{:.1}; kind {:?} failures {:?}", n, rep.instances, lo[0], hi[0], lo[1], hi[1], lo[2], hi[2], r.map(|r| &r.kind), rep.failures);
            }
        }
        // `mealxf <host map> <meal map>`: candidate placements of a meal level (host / host×manager / identity).
        "mealxf" => {
            use hlassets::decode::level::{Gatherer, Options};
            use hlassets::decode::math::{D3, Xf};
            let o = ix.origin_ue_cm;
            let origin = D3::new(o[0], o[1], o[2]);
            let mut g = Gatherer::new(&p, Options { world_mode: true, radius_cm: None, origin, no_placement: false });
            g.streamer_hints = ix.hints();
            let h = p.header_by_path(&args[1])?;
            let host = g.resolve_placement(&h.path, 0);
            let mi = (0..h.exports.len()).find(|&i| !h.exports[i].is_template() && p.class_name(&h, i) == "BP_MealManager_C").ok_or_else(|| anyhow::anyhow!("no manager"))?;
            let actor = ObjRef::Export { pkg: h.id, index: mi as u32 };
            let root = g.prop_obj(actor, "RootComponent").filter(|r| matches!(r, ObjRef::Export { .. }));
            let local = root.map(|r| g.component_level_xf(r, 0)).unwrap_or(Xf::IDENTITY);
            let bevy = |v: D3| [(v.x - o[0]) / 100.0, (v.z - o[2]) / 100.0, (v.y - o[1]) / 100.0];
            println!("host placement t {:?} yaw {:.2}; manager local t ({:.0},{:.0},{:.0}) yaw {:.2}", bevy(host.t), host.r.yaw_deg(), local.t.x, local.t.y, local.t.z, local.r.yaw_deg());
            for (name, x) in [("host", host), ("host*manager", Xf::compose(local, host)), ("identity", Xf::IDENTITY), ("manager", local)] {
                let mut g2 = Gatherer::new(&p, Options { world_mode: true, radius_cm: None, origin, no_placement: false });
                g2.set_placement(&args[2], x);
                g2.gather(&args[2]);
                let pts: Vec<[f64; 3]> = g2.out.instances.iter().flat_map(|i| i.world.iter().map(|w| bevy(w.t))).collect();
                let (mut lo, mut hi) = ([f64::MAX; 3], [f64::MIN; 3]);
                for q in &pts {
                    for k in 0..3 {
                        lo[k] = lo[k].min(q[k]);
                        hi[k] = hi[k].max(q[k]);
                    }
                }
                println!("{name:13} {} pivots x {:.1}..{:.1} y {:.1}..{:.1} z {:.1}..{:.1}", pts.len(), lo[0], hi[0], lo[1], hi[1], lo[2], hi[2]);
            }
        }
        _ => anyhow::bail!("modes: mealxf <host> <meal> | tier <region...> | maps [filter] | comp <map> <class> | unref <out> [filter] | meshes <map...> | refs <s> | grep <map> <s> | at <x,y,z> <r> <map...>"),
    }
    Ok(())
}

fn short(s: &str) -> String {
    if s.len() > 300 { format!("{}...", &s[..300]) } else { s.to_owned() }
}
