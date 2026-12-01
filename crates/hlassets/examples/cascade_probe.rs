//! Cascade runtime probe (`hlassets::cascade`), headless, reads the HL install only.
//!
//! - `cascade_probe sys <pkg> [secs]`: decode one system, list emitters / modules, simulate and
//!   print per-emitter particle counts and bounds.
//! - `cascade_probe census <census.tsv> [secs]`: every Cascade system of a level-VFX census
//!   (`<placements>\t<kind>\t<path>` lines): loads, coverage by placements, sim cost per tick, and
//!   the material masters their renderers use.

use std::sync::Arc;

use anyhow::{Context, Result};
use hlassets::cascade::{asset, sim};
use hlassets::locate;
use hlassets::niagara::sim::{EmitterState, Owner};
use hlassets::provider::Provider;

fn states(n: usize) -> Vec<EmitterState> {
    (0..n)
        .map(|_| {
            let mut s = EmitterState::default();
            s.spawn_count_scale = 1.0;
            s
        })
        .collect()
}

/// Simulates `secs` at 30 Hz: (peak particles per emitter, mean µs per tick).
fn simulate(plan: &Arc<asset::Plan>, secs: f32) -> (Vec<usize>, f64) {
    let mut s = sim::Sim::new(plan.clone(), 0x5EED);
    let mut st = states(plan.emitters.len());
    let ctx = sim::Ctx { owner: Owner { position: [0.0, 0.0, 0.0], lod_distance: 1000.0, ..Default::default() }, ground: Some(hlassets::niagara::sim::Ground { point: [0.0, 0.0, -200.0], normal: [0.0, 0.0, 1.0] }) };
    let ticks = (secs * 30.0) as usize;
    let mut peak = vec![0; plan.emitters.len()];
    let t0 = std::time::Instant::now();
    for _ in 0..ticks {
        s.tick(1.0 / 30.0, &ctx, &mut st);
        for (p, e) in peak.iter_mut().zip(&st) {
            *p = (*p).max(e.particles.count);
        }
    }
    (peak, t0.elapsed().as_secs_f64() * 1e6 / ticks.max(1) as f64)
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let install = locate::find_install()?;
    let p = Provider::for_install(&install)?;
    match args.first().map(String::as_str) {
        Some("sys") => {
            let path = args.get(1).context("sys <pkg>")?;
            let secs: f32 = args.get(2).map(|s| s.parse()).transpose()?.unwrap_or(3.0);
            let plan = Arc::new(asset::load_plan(&p, path)?);
            println!("{} lod distances {:?} warmup {}", plan.path, plan.lod_distances, plan.warmup_time);
            for e in &plan.emitters {
                let l = &e.lods[0];
                println!(
                    "  emitter {} lods {} {} align {:?} local {} sub {:?} blend {} mat {:?} mesh {:?}",
                    e.name,
                    e.lods.len(),
                    if l.gpu.is_some() { "GPU" } else { "CPU" },
                    l.req.align,
                    l.req.local_space,
                    l.req.sub_images,
                    l.req.sub_blend,
                    l.req.material,
                    l.mesh.as_ref().and_then(|m| m.mesh.clone())
                );
                for m in &l.modules {
                    let s = format!("{m:?}");
                    println!("    {}", &s[..s.len().min(160)]);
                }
            }
            for u in &plan.unsupported {
                println!("  left out: {u}");
            }
            let (peak, us) = simulate(&plan, secs);
            println!("  peak particles {peak:?}, {us:.1} µs per tick");
        }
        Some("census") => {
            let file = args.get(1).context("census <tsv>")?;
            let secs: f32 = args.get(2).map(|s| s.parse()).transpose()?.unwrap_or(3.0);
            let text = std::fs::read_to_string(file)?;
            let mut seen = std::collections::BTreeSet::new();
            let (mut ok_sys, mut ok_n, mut all_sys, mut all_n) = (0, 0usize, 0, 0usize);
            let mut masters: std::collections::BTreeMap<String, usize> = Default::default();
            let mut mats = std::collections::BTreeSet::new();
            for line in text.lines() {
                let f: Vec<&str> = line.split('\t').collect();
                if f.len() < 3 || f[1] != "cascade" || !seen.insert(f[2].to_owned()) {
                    continue;
                }
                let n: usize = f[0].trim().parse().unwrap_or(0);
                all_sys += 1;
                all_n += n;
                match asset::load_plan(&p, f[2]) {
                    Ok(plan) => {
                        ok_sys += 1;
                        ok_n += n;
                        let plan = Arc::new(plan);
                        let (peak, us) = simulate(&plan, secs);
                        let kinds: Vec<String> = plan.emitters.iter().map(|e| format!("{}{}", if e.lods[0].gpu.is_some() { "G" } else { "C" }, if e.lods[0].mesh.is_some() { "m" } else { "s" })).collect();
                        println!("OK   {n:5} {} emitters {} [{}] peak {:?} {us:.1} µs/tick{}", f[2], plan.emitters.len(), kinds.join(" "), peak, if plan.unsupported.is_empty() { String::new() } else { format!(" | left out: {}", plan.unsupported.join("; ")) });
                        for e in &plan.emitters {
                            if let Some(m) = &e.lods[0].req.material {
                                mats.insert(m.clone());
                            }
                            for m in e.lods[0].mesh.iter().flat_map(|m| m.materials.iter().flatten()) {
                                mats.insert(m.clone());
                            }
                        }
                    }
                    Err(e) => println!("FAIL {n:5} {}: {e:#}", f[2]),
                }
            }
            println!("\n{ok_sys} of {all_sys} systems load ({ok_n} of {all_n} placements)");
            println!("\nmaterials:");
            for m in &mats {
                match hlassets::decode::material::decode_path(&p, m) {
                    Ok(d) => {
                        let master = d.chain.last().map(|c| c.name.clone()).unwrap_or_default();
                        *masters.entry(master.clone()).or_default() += 1;
                        println!("  {m} -> {master}");
                    }
                    Err(e) => println!("  {m}: ERR {e:#}"),
                }
            }
            println!("\nmasters:");
            for (k, v) in masters {
                println!("{v:4} {k}");
            }
        }
        Some("view") => {
            // view <pkg> <bevy x,y,z> <ue quat x,y,z,w> <cam x,y,z> <look x,y,z>: where the particles
            // of a placed system are after 3 s, seen from a camera (Bevy metres, Y up).
            let path = args.get(1).context("view <pkg> ...")?;
            let v3 = |s: &str| -> Result<Vec<f32>> { s.split(',').map(|x| x.trim().parse::<f32>().map_err(Into::into)).collect() };
            let at = v3(args.get(2).context("at")?)?;
            let q = v3(args.get(3).context("quat")?)?;
            let cam = v3(args.get(4).context("cam")?)?;
            let look = v3(args.get(5).context("look")?)?;
            let plan = Arc::new(asset::load_plan(&p, path)?);
            let mut s = sim::Sim::new(plan.clone(), 0x5EED);
            let mut st = states(plan.emitters.len());
            let ue = |b: &[f32]| [b[0] * 100.0, b[2] * 100.0, b[1] * 100.0];
            let owner = Owner { position: ue(&at), rotation: [q[0], q[1], q[2], q[3]], lod_distance: 1000.0, ..Default::default() };
            let ctx = sim::Ctx { owner, ground: None };
            for _ in 0..90 {
                s.tick(1.0 / 30.0, &ctx, &mut st);
            }
            let f = [look[0] - cam[0], look[1] - cam[1], look[2] - cam[2]];
            let fl = (f[0] * f[0] + f[1] * f[1] + f[2] * f[2]).sqrt();
            let f = f.map(|x| x / fl);
            use hlassets::cascade::layout as col;
            for (k, (e, st)) in plan.emitters.iter().zip(&st).enumerate() {
                let b = &st.particles;
                let local = e.lods[0].req.local_space;
                println!("emitter {k} {} n {} local {local}", e.name, b.count);
                for i in 0..b.count.min(6) {
                    let pu = [b.floats[col::POSITION][i], b.floats[col::POSITION + 1][i], b.floats[col::POSITION + 2][i]];
                    // Local space: rotate by the owner (scale 1 here) and add its position.
                    let pw = if local {
                        let (x, y, z, w) = (q[0], q[1], q[2], q[3]);
                        let t = [2.0 * (y * pu[2] - z * pu[1]), 2.0 * (z * pu[0] - x * pu[2]), 2.0 * (x * pu[1] - y * pu[0])];
                        let r = [pu[0] + w * t[0] + (y * t[2] - z * t[1]), pu[1] + w * t[1] + (z * t[0] - x * t[2]), pu[2] + w * t[2] + (x * t[1] - y * t[0])];
                        [r[0] + owner.position[0], r[1] + owner.position[1], r[2] + owner.position[2]]
                    } else {
                        pu
                    };
                    let pb = [pw[0] * 0.01, pw[2] * 0.01, pw[1] * 0.01];
                    let d = [pb[0] - cam[0], pb[1] - cam[1], pb[2] - cam[2]];
                    let dl = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
                    let ang = ((d[0] * f[0] + d[1] * f[1] + d[2] * f[2]) / dl).clamp(-1.0, 1.0).acos().to_degrees();
                    println!(
                        "  p {:?} (bevy m) dist {dl:.1} m, {ang:.0}° off the view axis, size {:.0}x{:.0} cm, colour {:.2},{:.2},{:.2} a {:.2}, sub {:.1}",
                        pb.map(|x| (x * 10.0).round() / 10.0),
                        b.floats[col::SPRITE_SIZE][i],
                        b.floats[col::SPRITE_SIZE + 1][i],
                        b.floats[col::COLOR][i],
                        b.floats[col::COLOR + 1][i],
                        b.floats[col::COLOR + 2][i],
                        b.floats[col::COLOR + 3][i],
                        b.floats[col::SUB_IMAGE][i]
                    );
                }
            }
        }
        Some("mat") => {
            // mat <material...>: the decoded chain and parameters (what the client's mat_info reads).
            for m in &args[1..] {
                match hlassets::decode::material::decode_path(&p, m) {
                    Ok(d) => {
                        println!("MAT {m}");
                        println!("  chain={:?}", d.chain.iter().map(|c| c.name.as_str()).collect::<Vec<_>>());
                        println!("  render={:?}", d.chain.last().map(|c| &c.render));
                        println!("  overrides={:?}", d.chain.iter().flat_map(|c| c.overrides.iter()).collect::<Vec<_>>());
                        println!("  switches={:?}", d.switches);
                        println!("  scalars={:?}", d.scalars);
                        println!("  vectors={:?}", d.vectors);
                        println!("  textures={:?}", d.textures);
                        println!("  referenced={:?}", d.chain.iter().flat_map(|c| c.referenced_textures.iter()).collect::<Vec<_>>());
                    }
                    Err(e) => println!("MAT {m}: ERR {e:#}"),
                }
            }
        }
        _ => println!("usage: cascade_probe sys <pkg> [secs] | census <census.tsv> [secs] | mat <material...>"),
    }
    Ok(())
}
