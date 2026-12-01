//! Dev-only: where HL's acknowledgement barks (`AcknowledgementRules.VOEventID`, Wwise event names)
//! live — scans every retail Wwise bank for the events' ids (FNV-1 of the lowercased name), e.g.
//! `bark_probe DAS_NPC_AcneCreamBack` (docs/design/npc-schedules.md "Voices").
use hlassets::{locate, sfx::SfxCache, wwise::Obj};

fn fnv1(s: &str) -> u32 {
    s.to_ascii_lowercase().bytes().fold(2_166_136_261u32, |h, b| h.wrapping_mul(16_777_619) ^ b as u32)
}

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let sfx = SfxCache::open(&install)?;
    let names: Vec<String> = std::env::args().skip(1).collect();
    let ids: Vec<(u32, &String)> = names.iter().map(|n| (fnv1(n), n)).collect();
    // `PAK_GREP=<substring>`: legacy-pak files whose path contains it (non-uasset data).
    if let Ok(g) = std::env::var("PAK_GREP") {
        for f in sfx.find_files(&g).iter().filter(|f| !f.ends_with(".bnk") && !f.ends_with(".wem")).take(200) {
            println!("pak: {f}");
        }
        return Ok(());
    }
    let banks = sfx.all_banks();
    println!("{} banks; looking for {:?}", banks.len(), ids);
    let mut found = 0;
    for b in &banks {
        let Ok(l) = sfx.bank(b) else { continue };
        for (id, n) in &ids {
            if let Some(o) = l.bank.objects.get(id) {
                found += 1;
                let kind = match o {
                    Obj::Event(_) => "Event",
                    Obj::Sound(_) => "Sound",
                    _ => "other",
                };
                println!("{n} ({id}) in {b} as {kind}");
            }
        }
    }
    println!("{found} hit(s)");
    Ok(())
}
