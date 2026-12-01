//! Dev-only: switch groups/values per footstep bank. Args: bank names.
use hlassets::{locate, sfx::SfxCache, wwise::Obj};
use std::collections::BTreeMap;

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let cache = SfxCache::open(&install)?;
    for name in std::env::args().skip(1) {
        let Ok(loaded) = cache.bank(&name) else { println!("{name}: missing"); continue };
        let mut groups: BTreeMap<u32, (usize, BTreeMap<u32, usize>, BTreeMap<u32, usize>)> = BTreeMap::new();
        let mut events = 0;
        for o in loaded.bank.objects.values() {
            match o {
                Obj::SwitchContainer(sw) => {
                    let e = groups.entry(sw.group_id).or_default();
                    e.0 += 1;
                    *e.2.entry(sw.default_switch).or_default() += 1;
                    for p in &sw.packages { *e.1.entry(p.switch_id).or_default() += 1; }
                }
                Obj::Event(_) => events += 1,
                _ => {}
            }
        }
        println!("{name}: {} objects, {events} events", loaded.bank.objects.len());
        for (g, (n, vals, defs)) in groups { println!("  group {g}: {n} containers, values {vals:?}, defaults {defs:?}"); }
    }
    Ok(())
}
