//! Dev-only: banks whose DIDX holds a media id, and legacy-pak files containing the args.
use hlassets::{locate, sfx::SfxCache};
fn main() -> anyhow::Result<()> {
    let cache = SfxCache::open(&locate::find_install()?)?;
    let ids: Vec<u32> = std::env::args().skip(1).filter_map(|a| a.parse().ok()).collect();
    for b in cache.all_banks() {
        let Ok(l) = cache.bank(&b) else { continue };
        for id in &ids {
            if l.bank.didx.contains_key(id) {
                println!("{id} embedded in {b}");
            }
        }
    }
    for a in std::env::args().skip(1) {
        println!("{a}: {:?}", cache.find_files(&a));
    }
    Ok(())
}
