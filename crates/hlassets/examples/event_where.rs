//! Dev-only: which bank holds the event named by each arg (FNV id), and its action targets.
use hlassets::{locate, sfx::SfxCache, wwise::{Obj, names::fnv}};
fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let cache = SfxCache::open(&install)?;
    let names: Vec<String> = std::env::args().skip(1).collect();
    for bank in cache.all_banks() {
        let Ok(l) = cache.bank(&bank) else { continue };
        for n in &names {
            let id = fnv(n);
            if let Some(o) = l.bank.objects.get(&id) {
                let media = if matches!(o, Obj::Event(_)) { let mut k = 0usize; l.event_media(id, &Default::default(), &mut |len| { k += 1; k % len.max(1) }) } else { vec![] };
                println!("{n} ({id}) in {bank}: {} media {media:?} errors {}", match o { Obj::Event(_) => "Event", _ => "other" }, l.bank.errors.len());
            }
        }
    }
    Ok(())
}
