//! Dev-only audit of the spells' Wwise events (docs/design/spell-vfx.md): for every stage event
//! of every spell tool in `hlassets::niagara::spells::TOOLS`, the event's actions (Play / Stop /
//! ...), the Sound nodes a Play reaches with every `AkPropBundle` property they (or their
//! ancestors) set, the media length, and every other event in the bank that Stops one of those
//! nodes. `cargo run -p hlassets --example spell_audio_probe -- [spell substr]`.
//! Not part of the test suite (needs the player's own retail paks).
use std::collections::{HashMap, HashSet};

use hlassets::{locate, niagara::spells, provider::Provider, sfx::SfxCache, wwise::Obj};

/// (channels, sample rate, samples) from a `.wem`'s RIFF `fmt ` (+ embedded or separate `vorb`).
fn wem_len(w: &[u8]) -> Option<f32> {
    if w.len() < 12 || &w[0..4] != b"RIFF" {
        return None;
    }
    let mut p = 12usize;
    let (mut rate, mut samples, mut fmt_size, mut block, mut data_len) = (0u32, 0u32, 0usize, 0u16, 0u32);
    let u32_at = |o: usize| w.get(o..o + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
    while p + 8 <= w.len() {
        let tag = &w[p..p + 4];
        let len = u32_at(p + 4)? as usize;
        let body = p + 8;
        match tag {
            b"fmt " => {
                rate = u32_at(body + 4)?;
                block = u16::from_le_bytes(w.get(body + 12..body + 14)?.try_into().ok()?);
                fmt_size = len;
                if len >= 0x42 {
                    samples = u32_at(body + 0x18)?;
                }
            }
            b"vorb" if samples == 0 => samples = u32_at(body)?,
            b"data" => data_len = len as u32,
            _ => {}
        }
        p = body + len + (len & 1);
    }
    let _ = fmt_size;
    if samples == 0 && block > 0 {
        samples = data_len / block as u32;
    }
    (rate > 0).then(|| samples as f32 / rate as f32)
}

fn main() -> anyhow::Result<()> {
    let filter = std::env::args().nth(1).map(|s| s.to_ascii_lowercase());
    let install = locate::find_install()?;
    let p = Provider::for_install(&install)?;
    let cache = SfxCache::open(&install)?;
    for (ours, tool) in spells::TOOLS {
        if filter.as_ref().is_some_and(|f| !ours.to_ascii_lowercase().contains(f)) {
            continue;
        }
        let Ok(chain) = spells::read_spell(&p, tool) else { continue };
        println!("== {ours}");
        for st in &chain.stages {
            for ev in &st.events {
                let Ok(loaded) = cache.bank(&ev.bank) else {
                    println!("  {:<20} {}: bank {} missing", st.name, ev.path.rsplit('/').next().unwrap_or(""), ev.bank);
                    continue;
                };
                let b = &loaded.bank;
                let name = ev.path.rsplit('/').next().unwrap_or("");
                let Some(Obj::Event(e)) = b.objects.get(&ev.id) else {
                    println!("  {:<20} {name}: event {} not in {}", st.name, ev.id, ev.bank);
                    continue;
                };
                let mut acts = vec![];
                let mut nodes: Vec<u32> = vec![];
                for a in &e.actions {
                    if let Some(Obj::EventAction(ea)) = b.objects.get(a) {
                        acts.push(format!("{:04x}->{}{:?}", ea.action_type, ea.target, ea.props.iter().map(|(k, v)| format!("{k:#04x}={v}/{:.3}", f32::from_bits(*v))).collect::<Vec<_>>()));
                        if ea.action_type & 0xFF00 == 0x0400 {
                            nodes.push(ea.target);
                        }
                    }
                }
                println!("  {:<20} {name} [{}:{}] actions {:?}", st.name, ev.bank, ev.id, acts);
                // Every Sound under the played nodes (all branches), with props up the chain.
                let mut stack: Vec<(u32, u32)> = nodes.iter().map(|n| (*n, 0)).collect();
                let mut seen = HashSet::new();
                let mut under: HashSet<u32> = HashSet::new();
                while let Some((id, d)) = stack.pop() {
                    if d > 12 || !seen.insert(id) {
                        continue;
                    }
                    under.insert(id);
                    match b.objects.get(&id) {
                        Some(Obj::Sound(s)) => {
                            let len = b.embedded_media(s.source_id).and_then(wem_len).or_else(|| cache.media_bytes(&loaded, s.source_id).ok().as_deref().and_then(wem_len));
                            // Props of this node and every ancestor.
                            let mut chain_props = vec![];
                            let mut cur = id;
                            for _ in 0..8 {
                                let Some(base) = b.node_base(cur) else { break };
                                if !base.props.is_empty() {
                                    chain_props.push(format!("{cur}:{:?}", base.props.iter().map(|(k, v)| format!("{k:#04x}={}", if *v > 0x3000_0000 && *v < 0x5000_0000 { format!("{:.2}", f32::from_bits(*v)) } else { v.to_string() })).collect::<Vec<_>>()));
                                }
                                if base.parent == 0 || base.parent == cur {
                                    break;
                                }
                                cur = base.parent;
                            }
                            println!("      sound {id} media {} stream {} len {} props {}", s.source_id, s.stream_type, len.map_or("?".into(), |l| format!("{l:.2}s")), chain_props.join(" < "));
                        }
                        Some(Obj::RandomSequenceContainer(r)) => {
                            println!("      ranseq {id} mode {} children {} loops {} flags {:#04x}", r.mode, r.children.len(), r.loop_count, r.flags);
                            stack.extend(r.children.iter().map(|c| (*c, d + 1)));
                        }
                        Some(Obj::SwitchContainer(s)) => stack.extend(s.children.iter().map(|c| (*c, d + 1))),
                        Some(Obj::ActorMixer(a) | Obj::LayerContainer(a)) => stack.extend(a.children.iter().map(|c| (*c, d + 1))),
                        _ => {}
                    }
                }
                // Ancestors of the played nodes too (a Stop may target a parent).
                let mut anc: HashSet<u32> = HashSet::new();
                for n in &nodes {
                    let mut cur = *n;
                    for _ in 0..16 {
                        anc.insert(cur);
                        let Some(base) = b.node_base(cur) else { break };
                        if base.parent == 0 || base.parent == cur {
                            break;
                        }
                        cur = base.parent;
                    }
                }
                // Other events that stop any of them.
                let mut stops: HashMap<u32, Vec<String>> = HashMap::new();
                for (eid, o) in &b.objects {
                    let Obj::Event(oe) = o else { continue };
                    for a in &oe.actions {
                        if let Some(Obj::EventAction(ea)) = b.objects.get(a)
                            && ea.action_type & 0xFF00 == 0x0100
                            && (under.contains(&ea.target) || anc.contains(&ea.target))
                        {
                            stops.entry(*eid).or_default().push(format!("{:04x}->{}", ea.action_type, ea.target));
                        }
                    }
                }
                for (eid, s) in stops {
                    println!("      STOPPED BY event {eid} {:?}", s);
                }
            }
        }
    }
    Ok(())
}
