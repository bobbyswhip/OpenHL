//! Dev-only verification against the real install: `cargo run -p hlassets --example sfx_probe
//! -- <bank substring>`. Not part of the test suite (needs the player's own retail paks).
use hlassets::{locate, sfx::SfxCache, wwise::Obj};

fn main() -> anyhow::Result<()> {
    let needle = std::env::args().nth(1).unwrap_or_else(|| "footsteps_akb".into());
    let install = locate::find_install()?;
    println!("install: {}", install.root.display());
    let cache = SfxCache::open(&install)?;
    let loaded = cache.bank(&needle)?;
    let b = &loaded.bank;
    println!("bank: {} (id {}, v{})", loaded.path, b.id, b.version);
    println!("errors: {}", b.errors.len());
    for e in b.errors.iter().take(10) {
        println!("  {e}");
    }
    let mut census: Vec<_> = b.census.iter().collect();
    census.sort();
    println!("census: {census:?}");
    let sounds = b.objects.values().filter(|o| matches!(o, Obj::Sound(_))).count();
    let ranseq = b.objects.values().filter(|o| matches!(o, Obj::RandomSequenceContainer(_))).count();
    let switches = b.objects.values().filter(|o| matches!(o, Obj::SwitchContainer(_))).count();
    let actormixers = b.objects.values().filter(|o| matches!(o, Obj::ActorMixer(_))).count();
    let attens = b.objects.values().filter(|o| matches!(o, Obj::Attenuation(_))).count();
    let events = b.objects.values().filter(|o| matches!(o, Obj::Event(_))).count();
    println!("decoded: sounds={sounds} ranseq={ranseq} switches={switches} actormixers={actormixers} attenuations={attens} events={events}");

    for (id, o) in b.objects.iter() {
        if let Obj::SwitchContainer(sw) = o {
            println!("switch {id}: group={} type={} default={} packages={}", sw.group_id, sw.group_type, sw.default_switch, sw.packages.len());
            for p in sw.packages.iter().take(6) {
                println!("  value {} -> {} node(s)", p.switch_id, p.node_ids.len());
            }
            break;
        }
    }

    // Resolve + convert one random-sequence container end to end, if any exist.
    if let Some((&id, Obj::RandomSequenceContainer(r))) = b.objects.iter().find(|(_, o)| matches!(o, Obj::RandomSequenceContainer(_))) {
        println!("sample ranseq {id}: {} playlist entries, mode={}", r.playlist.len(), r.mode);
        let mut n = 0usize;
        let media = loaded.resolve_media(id, &Default::default(), &mut |len| {
            let i = n % len.max(1);
            n += 1;
            i
        });
        println!("resolved media: {media:?}");
        if let Some(&m) = media.first() {
            match cache.ogg_path(&loaded, m) {
                Ok(p) => println!("converted -> {}", p.display()),
                Err(e) => println!("convert FAILED: {e:#}"),
            }
        }
    }
    if let Some(idstr) = std::env::args().nth(2) {
        let id: u32 = idstr.parse().unwrap();
        let suffix = if needle.ends_with(".bnk") { needle.clone() } else { format!("{needle}.bnk") };
        let (pak_path, entry) = hlassets::pak::find_entry(&install, &suffix)?.expect("bank not found");
        let mut r = std::io::BufReader::new(std::fs::File::open(&pak_path)?);
        let pak = repak::PakBuilder::new().reader(&mut r)?;
        let bytes = pak.get(&entry, &mut r)?;
        hexdump_object(&bytes, id);
    }
    Ok(())
}

#[allow(dead_code)]
fn hexdump_object(bytes: &[u8], want_id: u32) {
    let hirc_off = {
        let mut o = 0usize;
        let mut hirc = None;
        while o + 8 <= bytes.len() {
            let tag = &bytes[o..o + 4];
            let n = u32::from_le_bytes(bytes[o + 4..o + 8].try_into().unwrap()) as usize;
            if tag == b"HIRC" {
                hirc = Some(o + 8);
            }
            o += 8 + n;
        }
        hirc.unwrap()
    };
    let count = u32::from_le_bytes(bytes[hirc_off..hirc_off + 4].try_into().unwrap());
    let mut o = hirc_off + 4;
    for _ in 0..count {
        let ty = bytes[o];
        let size = u32::from_le_bytes(bytes[o + 1..o + 5].try_into().unwrap()) as usize;
        let id = u32::from_le_bytes(bytes[o + 5..o + 9].try_into().unwrap());
        let data = &bytes[o + 9..o + 5 + size];
        if id == want_id {
            println!("object {id} type {ty} size {} bytes:", data.len());
            for chunk in data.chunks(16) {
                let hex: Vec<String> = chunk.iter().map(|b| format!("{b:02x}")).collect();
                println!("  {}", hex.join(" "));
            }
            return;
        }
        o += 5 + size;
    }
    println!("object {want_id} not found");
}
