//! Dev-only: resolve HL `CustomizableCharacterDefinition`s (`hlassets::export::cc`), e.g.
//! `cc_probe /Game/Data/CC/Ghost/DA_FatFriar` (docs/design/npc-schedules.md "Ghosts").
use hlassets::{export::cc, locate, provider::Provider};

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let p = Provider::for_install(&install)?;
    for path in std::env::args().skip(1) {
        match cc::customizable_character(&p, &path) {
            Ok(l) => println!("{path}: {:?}\n  wire {}\n  skipped {:?}", l.pieces, cc::to_wire(&l), l.skipped),
            Err(e) => println!("{path}: ERROR {e:#}"),
        }
    }
    Ok(())
}
