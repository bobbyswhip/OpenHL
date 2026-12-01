//! HL's 3D papercraft map levels (`/Game/Levels/UI/Map/Levels/UI_Map*`, docs/research/hl-ui-catalog.md):
//! per mesh, its instance count, world bounds (UE cm, level space) and the material slots with their
//! texture parameters. Dev probe for the map screen (`client::hlui::map3d`).
//!
//! `cargo run -p hlassets --example map_probe [UI_MapOverland|UI_MapHogwarts|UI_MapHogsmeade|<umap path>] [--mats]`
use std::collections::BTreeMap;

use hlassets::decode::{level, material, math::D3};
use hlassets::{locate, provider::Provider};

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mats = args.iter().any(|a| a == "--mats");
    let name = args.iter().find(|a| !a.starts_with("--")).cloned().unwrap_or_else(|| "UI_MapOverland".into());
    let umap = if name.starts_with('/') { name } else { format!("/Game/Levels/UI/Map/Levels/{name}") };
    let install = locate::find_install()?;
    let p = Provider::for_install(&install)?;
    let opts = level::Options { world_mode: true, radius_cm: None, origin: D3::ZERO, no_placement: false };
    let g = level::gather_tier(&p, std::slice::from_ref(&umap), opts, Default::default())?;
    println!("{umap}: sources {:?}", g.sources);
    let mut per: BTreeMap<String, (usize, D3, D3, Vec<Option<String>>)> = BTreeMap::new();
    let (mut lo, mut hi) = (D3::new(1e12, 1e12, 1e12), D3::new(-1e12, -1e12, -1e12));
    for i in &g.instances {
        for x in &i.world {
            let e = per.entry(i.mesh.clone()).or_insert((0, D3::new(1e12, 1e12, 1e12), D3::new(-1e12, -1e12, -1e12), i.materials.clone()));
            e.0 += 1;
            e.1 = e.1.min(x.t);
            e.2 = e.2.max(x.t);
            lo = lo.min(x.t);
            hi = hi.max(x.t);
        }
    }
    println!("all instance origins: lo {:?} hi {:?}", lo.arr(), hi.arr());
    for (mesh, (n, a, b, m)) in &per {
        let info = g.meshes.get(mesh);
        let ext = info.map(|i| (i.origin.arr(), i.extent.arr()));
        println!("{n:5} {mesh}\n      t lo {:?} hi {:?} bounds {:?}\n      mats {:?} slots {:?}", a.arr().map(|v| v.round()), b.arr().map(|v| v.round()), ext, m, info.map(|i| &i.slot_names));
        if n == &1 {
            let x = g.instances.iter().find(|i| &i.mesh == mesh).and_then(|i| i.world.first());
            if let Some(x) = x {
                println!("      xf r {:?} s {:?}", [x.r.x, x.r.y, x.r.z, x.r.w], x.s.arr());
            }
        }
    }
    for l in &g.lights {
        println!("light {} {:?} int {} col {:?} at {:?}", l.ty, l.source, l.intensity, l.color, l.world.t.arr());
    }
    for d in &g.decals {
        println!("decal {} at {:?} size {:?}", p.obj_package_path(d.material).unwrap_or_default(), d.world.t.arr(), d.size.arr());
    }
    println!("skipped {:?}", g.skipped);
    println!("skipped names {:?}", g.skipped_names);
    if args.iter().any(|a| a == "--fit") {
        fit(&install, &g)?;
    }
    if mats {
        let mut seen = std::collections::BTreeSet::new();
        for i in &g.instances {
            for (k, o) in i.overrides.iter().enumerate() {
                let r = o.or_else(|| g.meshes.get(&i.mesh).and_then(|m| m.slot_refs.get(k).copied()));
                let Some(r) = r else { continue };
                let Some(path) = p.obj_package_path(r) else { continue };
                if !seen.insert(path.clone()) {
                    continue;
                }
                match material::decode(&p, r) {
                    Ok(m) => {
                        println!("MAT {path} ({}) parent chain {:?}", m.class, m.chain.iter().map(|c| c.name.as_str()).collect::<Vec<_>>());
                        println!("    render {:?}", m.chain.last().map(|c| &c.render));
                        for (pn, tex, _) in &m.textures {
                            println!("    tex {pn} = {tex:?}");
                        }
                        for (pn, v, _) in &m.scalars {
                            println!("    scalar {pn} = {v}");
                        }
                        for (pn, v, _) in &m.vectors {
                            println!("    vec {pn} = {v:?}");
                        }
                        for (pn, v, _) in &m.switches {
                            println!("    switch {pn} = {v}");
                        }
                    }
                    Err(e) => println!("MAT {path}: {e:#}"),
                }
            }
        }
    }
    Ok(())
}

/// World ↔ map fit: the papercraft landmarks (hamlets, named villages/ruins) against HL's Floo
/// points (`FastTravelLocations`, `ShowOnMap`): uniform scale + offset by nearest-neighbour ICP,
/// started from the two sets' bounding boxes.
fn fit(install: &locate::Install, g: &level::Gathered) -> anyhow::Result<()> {
    let rows = hlassets::gamedb::GameDb::open(install)?.fast_travel_rows()?;
    let world: Vec<(String, [f64; 2])> = rows.iter().filter(|r| r.show_on_map && r.world_name == "Overland").map(|r| (r.name.clone(), [r.x, r.y])).collect();
    let keys = ["hamlet", "bakarstower", "clagmire", "drochmire", "faltbartan", "fearglas", "manorglen", "poidsear", "rookwcastle", "trainstation", "sm_map_hogwarts"];
    let mut marks: Vec<(String, [f64; 2])> = vec![];
    for i in &g.instances {
        let short = i.mesh.rsplit('/').next().unwrap_or(&i.mesh).to_owned();
        if keys.iter().any(|k| short.contains(k)) {
            for x in &i.world {
                marks.push((short.clone(), [x.t.x, x.t.y]));
            }
        }
    }
    println!("fit: {} map landmarks, {} overland floo points", marks.len(), world.len());
    for (n, p) in &world {
        println!("  floo {n} {:.0} {:.0}", p[0], p[1]);
    }
    let bb = |v: &[[f64; 2]]| v.iter().fold(([f64::MAX; 2], [f64::MIN; 2]), |(a, b), p| ([a[0].min(p[0]), a[1].min(p[1])], [b[0].max(p[0]), b[1].max(p[1])]));
    let wp: Vec<[f64; 2]> = world.iter().map(|w| w.1).collect();
    let mp: Vec<[f64; 2]> = marks.iter().map(|m| m.1).collect();
    let (wa, wb) = bb(&wp);
    let (ma, mb) = bb(&mp);
    // map = world * s + o
    let mut s = ((mb[0] - ma[0]) / (wb[0] - wa[0]) + (mb[1] - ma[1]) / (wb[1] - wa[1])) / 2.0;
    let mut o = [(ma[0] + mb[0]) / 2.0 - s * (wa[0] + wb[0]) / 2.0, (ma[1] + mb[1]) / 2.0 - s * (wa[1] + wb[1]) / 2.0];
    println!("fit: bbox init s {s:.6} o {o:?}");
    for it in 0..40 {
        // Each landmark's nearest world point (in map space).
        let pairs: Vec<([f64; 2], [f64; 2], f64)> = mp
            .iter()
            .map(|m| {
                let (w, d) = wp.iter().map(|w| (*w, ((w[0] * s + o[0] - m[0]).powi(2) + (w[1] * s + o[1] - m[1]).powi(2)).sqrt())).min_by(|a, b| a.1.total_cmp(&b.1)).unwrap();
                (*m, w, d)
            })
            .collect();
        let mut ds: Vec<f64> = pairs.iter().map(|p| p.2).collect();
        ds.sort_by(f64::total_cmp);
        let cut = ds[ds.len() * 3 / 4];
        let good: Vec<&([f64; 2], [f64; 2], f64)> = pairs.iter().filter(|p| p.2 <= cut).collect();
        let n = good.len() as f64;
        let (mx, my) = (good.iter().map(|p| p.0[0]).sum::<f64>() / n, good.iter().map(|p| p.0[1]).sum::<f64>() / n);
        let (wx, wy) = (good.iter().map(|p| p.1[0]).sum::<f64>() / n, good.iter().map(|p| p.1[1]).sum::<f64>() / n);
        let num: f64 = good.iter().map(|p| (p.1[0] - wx) * (p.0[0] - mx) + (p.1[1] - wy) * (p.0[1] - my)).sum();
        let den: f64 = good.iter().map(|p| (p.1[0] - wx).powi(2) + (p.1[1] - wy).powi(2)).sum();
        s = num / den;
        o = [mx - s * wx, my - s * wy];
        if it % 10 == 9 || it == 39 {
            println!("fit it {it}: s {s:.6} o [{:.1}, {:.1}] median residual {:.1} cm (map), p75 {:.1}", o[0], o[1], ds[ds.len() / 2], cut);
        }
    }
    for (name, m) in &marks {
        let (w, d) = world.iter().map(|w| (w, ((w.1[0] * s + o[0] - m[0]).powi(2) + (w.1[1] * s + o[1] - m[1]).powi(2)).sqrt())).min_by(|a, b| a.1.total_cmp(&b.1)).unwrap();
        println!("  {name} at [{:.0}, {:.0}] -> {} ({d:.0} cm)", m[0], m[1], w.0);
    }
    // RANSAC similarity (scale + rotation + offset): map hamlet clusters vs Floo `Hamlet*` points.
    let mut clusters: Vec<([f64; 2], usize)> = vec![];
    for (n, m) in &marks {
        if !n.contains("hamlet") {
            continue;
        }
        match clusters.iter_mut().find(|c| ((c.0[0] / c.1 as f64 - m[0]).powi(2) + (c.0[1] / c.1 as f64 - m[1]).powi(2)).sqrt() < 800.0) {
            Some(c) => {
                c.0[0] += m[0];
                c.0[1] += m[1];
                c.1 += 1;
            }
            None => clusters.push((*m, 1)),
        }
    }
    let cl: Vec<[f64; 2]> = clusters.iter().map(|c| [c.0[0] / c.1 as f64, c.0[1] / c.1 as f64]).collect();
    let ham: Vec<(String, [f64; 2])> = world.iter().filter(|w| w.0.contains("Hamlet")).cloned().collect();
    println!("ransac: {} map hamlet clusters, {} hamlet floo points", cl.len(), ham.len());
    // Similarity as complex numbers: m = a * w + b (a = s * e^{i theta}).
    let sim = |w1: [f64; 2], w2: [f64; 2], m1: [f64; 2], m2: [f64; 2]| -> Option<([f64; 2], [f64; 2])> {
        let dw = [w2[0] - w1[0], w2[1] - w1[1]];
        let dm = [m2[0] - m1[0], m2[1] - m1[1]];
        let den = dw[0] * dw[0] + dw[1] * dw[1];
        if den < 1.0 {
            return None;
        }
        let a = [(dm[0] * dw[0] + dm[1] * dw[1]) / den, (dm[1] * dw[0] - dm[0] * dw[1]) / den];
        let b = [m1[0] - (a[0] * w1[0] - a[1] * w1[1]), m1[1] - (a[0] * w1[1] + a[1] * w1[0])];
        Some((a, b))
    };
    let apply = |a: [f64; 2], b: [f64; 2], w: [f64; 2]| [a[0] * w[0] - a[1] * w[1] + b[0], a[0] * w[1] + a[1] * w[0] + b[1]];
    let mut best: (usize, f64, [f64; 2], [f64; 2]) = (0, f64::MAX, [0.0; 2], [0.0; 2]);
    for i in 0..cl.len() {
        for j in 0..cl.len() {
            if i == j {
                continue;
            }
            for p in 0..ham.len() {
                for q in 0..ham.len() {
                    if p == q {
                        continue;
                    }
                    let Some((a, b)) = sim(ham[p].1, ham[q].1, cl[i], cl[j]) else { continue };
                    let s = (a[0] * a[0] + a[1] * a[1]).sqrt();
                    let rot = a[1].atan2(a[0]).to_degrees();
                    if !(0.02..0.12).contains(&s) || rot.abs() > 30.0 {
                        continue;
                    }
                    let mut inl = 0;
                    let mut err = 0.0;
                    for w in &ham {
                        let t = apply(a, b, w.1);
                        let d = cl.iter().map(|c| ((c[0] - t[0]).powi(2) + (c[1] - t[1]).powi(2)).sqrt()).fold(f64::MAX, f64::min);
                        if d < 500.0 {
                            inl += 1;
                            err += d;
                        }
                    }
                    if inl > best.0 || (inl == best.0 && err < best.1) {
                        best = (inl, err, a, b);
                    }
                }
            }
        }
    }
    let (inl, err, a, b) = best;
    println!("ransac best: {inl} inliers, mean err {:.0} cm, scale {:.6}, rot {:.2} deg, a {a:?} b {b:?}", err / inl.max(1) as f64, (a[0] * a[0] + a[1] * a[1]).sqrt(), a[1].atan2(a[0]).to_degrees());
    for w in &world {
        let t = apply(a, b, w.1);
        let (nm, d) = marks.iter().map(|m| (&m.0, ((m.1[0] - t[0]).powi(2) + (m.1[1] - t[1]).powi(2)).sqrt())).min_by(|x, y| x.1.total_cmp(&y.1)).unwrap();
        println!("  {} -> map [{:.0}, {:.0}] nearest {nm} {d:.0} cm", w.0, t[0], t[1]);
    }
    Ok(())
}
