//! Dev-only: sweeps rooms + buses (cached under rt/reverb.json) and prints them.
use hlassets::{locate, provider::Provider, reverb, sfx::SfxCache};
fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let p = Provider::for_install(&install)?;
    let sfx = SfxCache::open(&install)?;
    let path = hlassets::export::world::rt_dir(&locate::cache_dir(&install.build_id)?)?.join("reverb.json");
    let t = std::time::Instant::now();
    let (d, cached) = reverb::load_or_scan(&p, &sfx, &path)?;
    println!("{} rooms, {} buses, cached {cached}, {:?}", d.rooms.len(), d.buses.len(), t.elapsed());
    for (b, a) in &d.buses {
        println!("{b:28} level {:+5.1} dB predelay {:5.1} ms rt60 {:.2} s rooms {}", a.level_db, a.predelay_ms, a.rt60_s, d.rooms.iter().filter(|r| &r.bus == b).count());
    }
    let mut missing: Vec<&str> = d.rooms.iter().map(|r| r.bus.as_str()).filter(|b| !d.buses.contains_key(*b)).collect();
    missing.sort();
    missing.dedup();
    println!("rooms with unresolved buses: {missing:?}");
    Ok(())
}
