//! Dev-only: the level-placed VFX layer's census (`export::levelfx`, research missing-content #1):
//! gathers every detail-like tier's VFX components (exactly as `RtWorld::ensure_level_vfx` does,
//! without writing anything) and prints totals by kind, the distinct systems with their counts,
//! skip reasons and the time it took (= the layer's whole-world re-export cost, CPU).
//! `levelfx_census [out.tsv]` (needs `OPENHL_HOME` with the world index).
use std::collections::BTreeMap;

use hlassets::decode::level::{Gatherer, Options};
use hlassets::provider::Provider;

fn main() -> anyhow::Result<()> {
    let out = std::env::args().nth(1);
    let install = hlassets::locate::find_install()?;
    let p = Provider::for_install(&install)?;
    let cache = hlassets::locate::cache_dir(&install.build_id)?;
    let rt = hlassets::export::world::rt_dir(&cache)?;
    let (ix, _) = hlassets::worldindex::load_or_build(&p, &install.build_id, &rt.join("index.json"), false)?;
    let t0 = std::time::Instant::now();
    // `CENSUS_NEAR=x,y,z,r` (Bevy metres): list the records within r of that point.
    let near: Option<Vec<f64>> = std::env::var("CENSUS_NEAR").ok().map(|v| v.split(',').filter_map(|x| x.trim().parse().ok()).collect());
    let origin = hlassets::decode::math::D3::new(ix.origin_ue_cm[0], ix.origin_ue_cm[1], ix.origin_ue_cm[2]);
    let mut systems: BTreeMap<(String, String), usize> = BTreeMap::new();
    let mut skipped: BTreeMap<String, usize> = BTreeMap::new();
    let mut presets: BTreeMap<String, usize> = BTreeMap::new();
    let mut by_actor: BTreeMap<String, (usize, BTreeMap<String, usize>)> = BTreeMap::new();
    // The client's actor policy (`world::levelfx::plays_actor`, objects-layer families aside).
    let plain = |c: &str| matches!(c, "WorldFXPresetActor" | "WorldFXActor" | "NiagaraActor" | "Emitter" | "") || c.starts_with("VFX_BP_");
    let mut playable: BTreeMap<(String, String), usize> = BTreeMap::new();
    let (mut tiers, mut with) = (0, 0);
    let mut slowest = (0.0f64, String::new());
    for r in &ix.regions {
        let mut names: Vec<String> = vec!["detail".into()];
        names.extend(r.seasonal.keys().map(|s| format!("season_{s}")));
        for tier in names {
            let Some(sources) = hlassets::export::world::tier_sources(r, &tier) else { continue };
            let t1 = std::time::Instant::now();
            let mut g = Gatherer::new(&p, Options { world_mode: true, radius_cm: None, origin: hlassets::decode::math::D3::ZERO, no_placement: false });
            g.streamer_hints = ix.hints();
            g.audit = true;
            for s in sources.iter().filter(|s| !s.starts_with(hlassets::worldindex::FAR_FOLIAGE_SOURCE)) {
                g.gather_vfx(s);
            }
            tiers += 1;
            let ms = t1.elapsed().as_secs_f64() * 1000.0;
            if ms > slowest.0 {
                slowest = (ms, format!("{}/{tier}", r.key));
            }
            if !g.out.vfx.is_empty() {
                with += 1;
            }
            for v in &g.out.vfx {
                if let Some(n) = near.as_ref().filter(|n| n.len() == 4) {
                    let t = hlassets::export::to_gl(&v.world, origin);
                    let d = ((t[0] - n[0]).powi(2) + (t[1] - n[1]).powi(2) + (t[2] - n[2]).powi(2)).sqrt();
                    if d < n[3] {
                        let vol = v.volume.as_ref().map(|b| format!(" box half {:.0}x{:.0}x{:.0} cm scale {:.2},{:.2},{:.2} yaw {:.0} off {}", b.extent.x, b.extent.y, b.extent.z, v.world.s.x, v.world.s.y, v.world.s.z, hlassets::decode::level::yaw_of(&v.world), b.offset_s)).unwrap_or_default();
                        println!("NEAR {d:6.1} m  {:.1},{:.1},{:.1}  {} {} rule {:?} cull {} [{}] {}/{tier}{vol}", t[0], t[1], t[2], v.kind, v.system.rsplit('/').next().unwrap_or(""), v.rule, v.cull_m, v.actor_class, r.key);
                    }
                }
                *systems.entry((v.kind.to_owned(), v.system.clone())).or_default() += 1;
                if plain(&v.actor_class) {
                    *playable.entry((v.kind.to_owned(), v.system.clone())).or_default() += 1;
                }
                let cls = if v.actor_class.ends_with("_C") { format!("BP:{}", v.actor_class) } else { v.actor_class.clone() };
                let a = by_actor.entry(cls).or_default();
                a.0 += 1;
                *a.1.entry(format!("{}:{}", v.kind, v.system.rsplit('/').next().unwrap_or(""))).or_default() += 1;
                if let Some(pr) = &v.preset {
                    *presets.entry(pr.clone()).or_default() += 1;
                }
            }
            for (why, names) in &g.out.skipped_names {
                for (n, c) in names {
                    *skipped.entry(format!("{why}<{n}>")).or_default() += c;
                }
            }
            for (k, n) in g.out.skipped.iter().filter(|(k, _)| k.starts_with("vfx_")) {
                *skipped.entry(k.clone()).or_default() += n;
            }
        }
    }
    let total = |k: &str| systems.iter().filter(|((kk, _), _)| kk == k).map(|(_, n)| n).sum::<usize>();
    let distinct = |k: &str| systems.keys().filter(|(kk, _)| kk == k).count();
    println!("{tiers} tiers ({with} with VFX) in {:.1} s (slowest {} {:.0} ms)", t0.elapsed().as_secs_f64(), slowest.1, slowest.0);
    println!("niagara {} components / {} systems; cascade {} / {}", total("niagara"), distinct("niagara"), total("cascade"), distinct("cascade"));
    let pt = |k: &str| playable.iter().filter(|((kk, _), _)| kk == k).map(|(_, n)| n).sum::<usize>();
    let pd = |k: &str| playable.keys().filter(|(kk, _)| kk == k).count();
    println!("level's to play (plain FX actors + VFX_BP_*): niagara {} / {} systems, cascade {} / {} systems", pt("niagara"), pd("niagara"), pt("cascade"), pd("cascade"));
    println!("presets {} components / {} rows; skipped {skipped:?}", presets.values().sum::<usize>(), presets.len());
    let mut a: Vec<_> = by_actor.iter().collect();
    a.sort_by(|x, y| y.1.0.cmp(&x.1.0));
    for (cls, (n, sys)) in a.iter().take(45) {
        let mut s: Vec<_> = sys.iter().collect();
        s.sort_by(|x, y| y.1.cmp(x.1));
        println!("ACTOR {n:5} {cls}: {}", s.iter().take(4).map(|(k, n)| format!("{k} x{n}")).collect::<Vec<_>>().join(", "));
    }
    let mut v: Vec<_> = systems.iter().collect();
    v.sort_by(|a, b| b.1.cmp(a.1));
    for ((k, s), n) in v.iter().take(40) {
        println!("{n:6} {k:8} {s}");
    }
    if let Some(o) = out {
        let mut t = String::new();
        for ((k, s), n) in &v {
            t.push_str(&format!("{n}\t{k}\t{s}\n"));
        }
        std::fs::write(o, t)?;
    }
    Ok(())
}
