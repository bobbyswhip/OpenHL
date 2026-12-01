//! Dev-only (enemy AI, docs/design/enemies.md §16): which HL dialogue events each enemy voice has
//! lines for, a voice's whole line list with its subtitles, and which bank holds a sound event.
//!
//! - `enemy_vo_probe events <voice,voice,...> <event,event,...>`: lines per (event, voice).
//! - `enemy_vo_probe lines <voice> [substring]`: every lip-sync line of `voice` with its length and
//!   subtitle (only those whose id or text contains `substring`).
//! - `enemy_vo_probe sound <event,event,...>`: the bank(s) holding each Wwise event (FNV id).
use hlassets::{locate, provider::Provider, sfx::SfxCache, vo, vo_events, wwise::names::fnv};

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let p = Provider::for_install(&install)?;
    let sfx = SfxCache::open(&install)?;
    let a: Vec<String> = std::env::args().skip(1).collect();
    match a.first().map(String::as_str) {
        Some("events") => {
            let voices: Vec<&str> = a[1].split(',').collect();
            let events: Vec<&str> = a[2].split(',').collect();
            let lines = vo_events::event_lines(&p, &sfx, "en-us", &voices, &events)?;
            let mut keys: Vec<_> = lines.keys().cloned().collect();
            keys.sort();
            for e in keys {
                let mut per: Vec<String> = lines[&e].iter().map(|(v, l)| format!("{v}:{}", l.len())).collect();
                per.sort();
                println!("{e}\t{}", per.join(" "));
            }
        }
        Some("lines") => {
            let voice = &a[1];
            let needle = a.get(2).map(|s| s.to_ascii_lowercase()).unwrap_or_default();
            let loc = hlassets::decode::loc::load(&p, "enus").ok();
            let lines = vo::speaker_lines(&p, Some(&sfx), voice, "en-us")?;
            println!("{voice}: {} lines", lines.len());
            for l in &lines {
                let text = loc.as_ref().and_then(|d| d.get(&l.id)).unwrap_or("");
                if needle.is_empty() || l.id.to_ascii_lowercase().contains(&needle) || text.to_ascii_lowercase().contains(&needle) {
                    println!("{}\t{:.2}\t{}", l.id, l.duration, text);
                }
            }
        }
        Some("sound") => {
            let names: Vec<&str> = a[1].split(',').collect();
            for bank in sfx.all_banks() {
                let Ok(l) = sfx.bank(&bank) else { continue };
                for n in &names {
                    if l.bank.objects.contains_key(&fnv(n)) {
                        println!("{n}\t{bank}");
                    }
                }
            }
        }
        // `clips <skeleton path> <out dir> <file.glb,...>`: each anim-set clip file's package, its
        // skeleton, and a native decode into `out dir` (what `skel_native::prepare_clip_dir` does
        // for a whole set, all or nothing).
        Some("clips") => {
            use hlassets::export::skelcache;
            let (skel, out) = (&a[1], std::path::Path::new(&a[2]));
            let prefer = skel.rsplit_once('/').map(|(d, _)| d.to_owned());
            let mut rig = vec![];
            for f in a[3].split(',') {
                match skelcache::package_for(&p, std::path::Path::new(f), prefer.as_deref()) {
                    Some(pk) => {
                        println!("{f}\t{pk}\t{}", skelcache::skeleton_of(&p, &pk).unwrap_or_else(|| "(none)".into()));
                        rig.push(skelcache::RigFile { package: pk, glb: out.join(f), skeleton: Some(skel.clone()) });
                    }
                    None => println!("{f}\t(no package)"),
                }
            }
            match skelcache::export_rig(&p, &rig) {
                Ok(bytes) => println!("decoded {} clip(s), {bytes} bytes", rig.len()),
                Err(e) => println!("decode FAILED: {e:#}"),
            }
        }
        _ => println!("usage: enemy_vo_probe events <voices> <events> | lines <voice> [substr] | sound <events> | clips <skeleton> <out> <files>"),
    }
    Ok(())
}
