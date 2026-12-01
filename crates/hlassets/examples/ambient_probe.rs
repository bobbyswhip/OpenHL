//! Dev-only: which placed-ambience events resolve to a bank + media (`<rt>/ambient_audio.json`).
use hlassets::{export::ambient_audio, locate, sfx::SfxCache, wwise::{Obj, names::fnv}};
use std::collections::BTreeMap;

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let cache = SfxCache::open(&install)?;
    let rt = hlassets::export::world::rt_dir(&locate::cache_dir(&install.build_id)?)?;
    let j: serde_json::Value = serde_json::from_slice(&std::fs::read(rt.join("ambient_audio.json"))?)?;
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for e in j["emitters"].as_array().unwrap() {
        *counts.entry(e["event"].as_str().unwrap().to_owned()).or_default() += 1;
    }
    let (mut ok, mut nobank, mut nomedia) = (0, 0, 0);
    for (ev, n) in &counts {
        let (cands, name) = ambient_audio::bank_candidates(ev);
        let id = fnv(&name);
        let mut found = None;
        for c in &cands {
            if let Ok(b) = cache.bank(c) {
                if b.bank.objects.contains_key(&id) {
                    found = Some((c.clone(), b));
                    break;
                }
            }
        }
        match found {
            None => {
                nobank += 1;
                println!("NO BANK  {n:>5}  {name}   tried {:?}", cands);
            }
            Some((c, b)) => {
                let mut k = 0;
                let media = if matches!(b.bank.objects.get(&id), Some(Obj::Event(_))) { b.event_media(id, &Default::default(), &mut |l| { k += 1; k % l.max(1) }) } else { vec![] };
                if media.is_empty() {
                    nomedia += 1;
                    println!("NO MEDIA {n:>5}  {name}   in {c}");
                    if let Some(Obj::Event(ev)) = b.bank.objects.get(&id) {
                        for a in &ev.actions {
                            if let Some(Obj::EventAction(ea)) = b.bank.objects.get(a) {
                                let tk = match b.bank.objects.get(&ea.target) { Some(Obj::Sound(_)) => "Sound".to_string(), Some(Obj::RandomSequenceContainer(r)) => format!("RSC({} play)", r.playlist.len()), Some(Obj::SwitchContainer(s)) => format!("SW(group {} default {} pkgs {})", s.group_id, s.default_switch, s.packages.len()), Some(Obj::ActorMixer(m)) => format!("AM({})", m.children.len()), Some(Obj::LayerContainer(m)) => format!("LAYER({})", m.children.len()), Some(_) => "other".into(), None => "MISSING".into() };
                                println!("    action type {:#06x} target {} -> {tk}", ea.action_type, ea.target);
                            } else { println!("    action {a} undecoded"); }
                        }
                    }
                } else {
                    ok += 1;
                    let ogg = cache.ogg_path(&b, media[0]);
                    if ogg.is_err() {
                        println!("NO FILE  {n:>5}  {name}   in {c} media {} (files named so: {:?})", media[0], cache.find_files(&media[0].to_string()));
                    }
                }
            }
        }
    }
    println!("{} events: {ok} resolve, {nobank} no bank, {nomedia} no media", counts.len());
    Ok(())
}
