//! Dev-only: which footstep surface switch containers resolve to media (`footsteps_akb`).
use hlassets::{locate, sfx::SfxCache, wwise::Obj};

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let cache = SfxCache::open(&install)?;
    let loaded = cache.bank("footsteps_akb")?;
    let b = &loaded.bank;
    let group = 3381515358u32;
    let mut ok = 0;
    let mut rows = vec![];
    for (id, o) in b.objects.iter() {
        if let Obj::SwitchContainer(sw) = o {
            let mut n = 0usize;
            let media = loaded.resolve_media(*id, &Default::default(), &mut |len| {
                let i = n % len.max(1);
                n += 1;
                i
            });
            let kinds: Vec<String> = sw.packages.iter().take(3).map(|p| format!("{}:{:?}", p.switch_id, p.node_ids.iter().take(2).map(|n| match b.objects.get(n) { Some(Obj::Sound(_)) => "Sound", Some(Obj::RandomSequenceContainer(_)) => "RSC", Some(Obj::SwitchContainer(_)) => "SW", Some(Obj::ActorMixer(_)) => "AM", Some(_) => "other", None => "missing" }).collect::<Vec<_>>())).collect();
            if sw.group_id == group && !media.is_empty() {
                ok += 1;
            }
            rows.push((sw.group_id == group, *id, sw.group_id, sw.default_switch, sw.packages.len(), media.len(), kinds));
        }
    }
    rows.sort();
    println!("{} switch containers, {} on the surface group resolve to media", rows.len(), ok);
    for r in rows.iter().take(70) {
        println!("{:?}", r);
    }
    // The children the surface switches point at: which bank holds them?
    let mut want = std::collections::HashSet::new();
    for o in b.objects.values() {
        if let Obj::SwitchContainer(sw) = o {
            if sw.group_id == group {
                for p in &sw.packages {
                    for n in &p.node_ids {
                        if !b.objects.contains_key(n) {
                            want.insert(*n);
                        }
                    }
                }
            }
        }
    }
    println!("{} distinct missing child ids", want.len());
    let failed: std::collections::HashSet<u32> = b.errors.iter().filter_map(|e| e.strip_prefix("object ")?.split(' ').next()?.parse().ok()).collect();
    println!("{} of them are among the {} objects that failed to decode", want.iter().filter(|n| failed.contains(n)).count(), failed.len());
    let mut ty = std::collections::HashMap::new();
    for e in &b.errors {
        let k = e.split("type ").nth(1).and_then(|s| s.split(':').next()).unwrap_or("?").to_owned();
        *ty.entry(k).or_insert(0) += 1;
    }
    println!("failure types: {ty:?}");
    for name in cache.all_banks() {
        let l = name.to_ascii_lowercase();
        let _ = &l;
        let Ok(lb) = cache.bank(&name) else { continue };
        let hit = want.iter().filter(|n| lb.bank.objects.contains_key(n)).count();
        if hit == 0 {
            continue;
        }
        println!("bank {name}: {} objects, holds {hit}/{} of the missing children", lb.bank.objects.len(), want.len());
    }
    let events: Vec<_> = b.objects.iter().filter(|(_, o)| matches!(o, Obj::Event(_))).map(|(i, _)| *i).collect();
    println!("{} events", events.len());
    Ok(())
}
