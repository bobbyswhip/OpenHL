//! Dev-only: hunt for HL's deterministic LineID -> dialogue media join (vo pairing research).
//! `vo_join_probe [truth.json]` — truth rows are `[line_id, _, _, _, media_id, _]`.
use std::collections::{BTreeMap, HashMap, HashSet};

use hlassets::{locate, provider::Provider, sfx::SfxCache, wwise::names::fnv, wwise::Obj, zen::Object};

/// (type, id, body range) of every HIRC object in `b`.
fn objects(b: &[u8]) -> Vec<(u8, u32, std::ops::Range<usize>)> {
    let Ok(ch) = hlassets::wwise::Chunks::read(b) else { return vec![] };
    let Some((hoff, _)) = ch.hirc else { return vec![] };
    let count = u32::from_le_bytes(b[hoff..hoff + 4].try_into().unwrap()) as usize;
    let mut o = hoff + 4;
    let mut v = vec![];
    for _ in 0..count {
        if o + 9 > b.len() {
            break;
        }
        let ty = b[o];
        let size = u32::from_le_bytes(b[o + 1..o + 5].try_into().unwrap()) as usize;
        let id = u32::from_le_bytes(b[o + 5..o + 9].try_into().unwrap());
        v.push((ty, id, o + 9..(o + 5 + size).min(b.len())));
        o += 5 + size;
    }
    v
}

/// Every (key path, leaf audio node) of a type-15 body, plus its groups.
fn dialogue_tree(d: &[u8]) -> Option<(Vec<u32>, Vec<(Vec<u32>, u32)>)> {
    let depth = u32::from_le_bytes(d.get(1..5)?.try_into().ok()?) as usize;
    if depth > 16 {
        return None;
    }
    let groups: Vec<u32> = (0..depth).map(|i| u32::from_le_bytes(d[5 + 4 * i..9 + 4 * i].try_into().unwrap())).collect();
    let at = 5 + 4 * depth + depth;
    let tsize = u32::from_le_bytes(d.get(at..at + 4)?.try_into().ok()?) as usize;
    let tree = d.get(at + 5..at + 5 + tsize)?;
    let n = tsize / 12;
    let node = |i: usize| -> (u32, u32, u16, u16) {
        let x = &tree[i * 12..i * 12 + 12];
        (u32::from_le_bytes(x[0..4].try_into().unwrap()), u32::from_le_bytes(x[4..8].try_into().unwrap()), u16::from_le_bytes(x[4..6].try_into().unwrap()), u16::from_le_bytes(x[6..8].try_into().unwrap()))
    };
    let mut leaves = vec![];
    if n == 0 {
        return Some((groups, leaves));
    }
    let mut stack = vec![(0usize, 0usize, Vec::<u32>::new())];
    while let Some((i, lvl, path)) = stack.pop() {
        let (key, audio, cidx, ccount) = node(i);
        let mut p = path.clone();
        if lvl > 0 {
            p.push(key);
        }
        if lvl == depth {
            leaves.push((p, audio));
            continue;
        }
        for c in 0..ccount as usize {
            let ci = cidx as usize + c;
            if ci < n {
                stack.push((ci, lvl + 1, p.clone()));
            }
        }
    }
    Some((groups, leaves))
}

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let truth_path = std::env::args().nth(1).unwrap_or_else(|| {
        format!("{}/OpenHL/scratch/testqueue/vo-truth.json", std::env::var("LOCALAPPDATA").unwrap_or_default())
    });
    let truth: Vec<serde_json::Value> = serde_json::from_str(&std::fs::read_to_string(&truth_path)?)?;
    let truth: Vec<(String, u32)> = truth.iter().filter_map(|r| Some((r[0].as_str()?.to_ascii_lowercase(), r[4].as_u64()? as u32))).collect();
    println!("truth rows: {}", truth.len());
    let mut speakers: Vec<String> = truth.iter().map(|(l, _)| l.rsplit_once('_').map(|x| x.0.to_owned()).unwrap_or_default()).collect();
    speakers.sort();
    speakers.dedup();
    println!("speakers: {speakers:?}");

    let cache = SfxCache::open(&install)?;

    // ---- 1. dialogue_events.bnk trees, keeping keys.
    let banks = cache.all_banks();
    let ev_bank = banks.iter().find(|b| b.ends_with("/dialogue_events.bnk")).cloned().unwrap_or_default();
    let eb = cache.bank_bytes(&ev_bank)?;
    let evs = objects(&eb);
    let mut census: BTreeMap<u8, usize> = BTreeMap::new();
    for (ty, _, _) in &evs {
        *census.entry(*ty).or_default() += 1;
    }
    println!("{ev_bank}: census {census:?}");
    let mut key_to: HashMap<u32, Vec<(u32, u32)>> = HashMap::new(); // last key -> (event, leaf)
    let mut anykey_to: HashMap<u32, Vec<(u32, u32)>> = HashMap::new(); // any key in path -> (event, leaf)
    let mut leaf_set: HashSet<u32> = HashSet::new();
    let mut depth_hist: BTreeMap<usize, usize> = BTreeMap::new();
    let mut group_hist: BTreeMap<u32, usize> = BTreeMap::new();
    let mut n_leaves = 0usize;
    let mut event_ids: HashSet<u32> = HashSet::new();
    for (ty, id, r) in &evs {
        if *ty != 15 {
            continue;
        }
        event_ids.insert(*id);
        let Some((groups, leaves)) = dialogue_tree(&eb[r.clone()]) else { continue };
        *depth_hist.entry(groups.len()).or_default() += 1;
        for g in &groups {
            *group_hist.entry(*g).or_default() += 1;
        }
        for (path, leaf) in leaves {
            n_leaves += 1;
            leaf_set.insert(leaf);
            if let Some(k) = path.last() {
                key_to.entry(*k).or_default().push((*id, leaf));
            }
            for k in &path {
                anykey_to.entry(*k).or_default().push((*id, leaf));
            }
        }
    }
    println!("dialogue events: {} ; leaves {n_leaves} (distinct {}) ; depth hist {depth_hist:?}", event_ids.len(), leaf_set.len());
    println!("argument groups ({}): {:?}", group_hist.len(), group_hist.iter().map(|(g, n)| format!("{g:08x}x{n}")).collect::<Vec<_>>());

    // All HIRC ids in every bank matching our speakers (for id == fnv(name) tests).
    let mut all_ids: HashMap<u32, String> = HashMap::new();
    for (ty, id, _) in &evs {
        all_ids.insert(*id, format!("events:t{ty}"));
    }

    // ---- 2. per speaker.
    let mut tot_hits = 0usize;
    let mut tot_right = 0usize;
    for sp in &speakers {
        let Ok(bank) = cache.dialogue_bank("en-us", sp) else {
            println!("{sp}: no bank");
            continue;
        };
        let mut sound_src: HashMap<u32, (u32, u32)> = HashMap::new(); // sound id -> (source, parent)
        for (id, o) in &bank.bank.objects {
            all_ids.insert(*id, format!("{sp}:{}", match o {
                Obj::Sound(_) => "sound",
                Obj::ActorMixer(_) => "mixer",
                Obj::Event(_) => "event",
                Obj::EventAction(_) => "action",
                Obj::RandomSequenceContainer(_) => "ranseq",
                Obj::SwitchContainer(_) => "switch",
                _ => "other",
            }));
            if let Obj::Sound(s) = o {
                sound_src.insert(*id, (s.source_id, s.base.parent));
            }
        }
        let mut cens: BTreeMap<u8, usize> = bank.bank.census.iter().map(|(k, v)| (*k, *v)).collect();
        cens.entry(0).or_default();
        let in_leaves = sound_src.keys().filter(|k| leaf_set.contains(k)).count();
        let parents: HashSet<u32> = sound_src.values().map(|v| v.1).collect();
        let parents_in_leaves = parents.iter().filter(|k| leaf_set.contains(k)).count();
        println!("\n== {sp}: bank {} census {cens:?} sounds {} ; sounds that are dialogue-event leaves {in_leaves} ; parents {} (in leaves {parents_in_leaves}) ; errors {}", bank.path, sound_src.len(), parents.len(), bank.bank.errors.len());
        // Bank-level: other chunks?
        let raw = cache.bank_bytes(&bank.path)?;
        let mut o = 0usize;
        let mut chunks = vec![];
        while o + 8 <= raw.len() {
            let n = u32::from_le_bytes(raw[o + 4..o + 8].try_into().unwrap()) as usize;
            chunks.push(format!("{}:{n}", String::from_utf8_lossy(&raw[o..o + 4])));
            o += 8 + n;
        }
        println!("   chunks {chunks:?}");
        // Try the id == fnv(name) family on every id we know.
        let mut id_hits = 0usize;
        let mut key_hits = 0usize;
        let mut key_right = 0usize;
        for (lid, media) in truth.iter().filter(|(l, _)| l.starts_with(&format!("{sp}_"))) {
            let num = lid.rsplit('_').next().unwrap_or("");
            let cands = [lid.clone(), num.to_owned(), format!("play_{lid}"), format!("vo_{lid}"), format!("anim_{lid}"), format!("{sp}/{lid}"), format!("dialogue_{lid}"), format!("{lid}_01"), format!("{lid}_1"), format!("line_{lid}"), format!("{sp}_{num}_en-us"), format!("en-us/{lid}"), format!("{lid}.wem"), format!("{lid}.wav")];
            for c in &cands {
                let h = fnv(c);
                if let Some(w) = all_ids.get(&h) {
                    id_hits += 1;
                    println!("   ID HIT {lid}: fnv({c})={h} is {w}");
                }
                for (tag, map) in [("last", &key_to), ("any", &anykey_to)] {
                    if let Some(v) = map.get(&h) {
                        key_hits += 1;
                        for (ev, leaf) in v.iter().take(3) {
                            let src = sound_src.get(leaf).map(|x| x.0);
                            let ok = src == Some(*media);
                            if ok {
                                key_right += 1;
                            }
                            println!("   KEY HIT({tag}) {lid}: fnv({c}) in event {ev:08x} -> leaf {leaf} src {src:?} truth {media} {}", if ok { "RIGHT" } else { "wrong" });
                        }
                        if tag == "last" {
                            break;
                        }
                    }
                }
            }
        }
        println!("   id hits {id_hits}, key hits {key_hits}, right {key_right}");
        tot_hits += key_hits;
        tot_right += key_right;
        // wem chunks of one truth media.
        if let Some((lid, media)) = truth.iter().find(|(l, _)| l.starts_with(&format!("{sp}_"))) {
            if let Ok(w) = cache.media_bytes(&bank, *media) {
                let mut o = 12usize;
                let mut ch = vec![];
                while o + 8 <= w.len() {
                    let n = u32::from_le_bytes(w[o + 4..o + 8].try_into().unwrap()) as usize;
                    ch.push(format!("{}:{n}", String::from_utf8_lossy(&w[o..o + 4]).replace('\0', ".")));
                    o += 8 + n + (n & 1);
                }
                println!("   wem {media} ({lid}) {} B chunks {ch:?}", w.len());
                // Any ASCII run that looks like a name?
                let mut runs = vec![];
                let mut cur = String::new();
                for &b in &w[..w.len().min(4096)] {
                    if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.' {
                        cur.push(b as char);
                    } else {
                        if cur.len() >= 6 {
                            runs.push(cur.clone());
                        }
                        cur.clear();
                    }
                }
                println!("   wem ascii runs (first 4 KiB): {:?}", runs.iter().take(10).collect::<Vec<_>>());
            }
        }
    }
    println!("\nTOTAL key hits {tot_hits}, right {tot_right} of {}", truth.len());

    // ---- 3. UE side.
    let p = Provider::for_install(&install)?;
    let mut by_speaker: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut dialog_pkgs: Vec<&str> = vec![];
    let mut wwise_dialog: Vec<&str> = vec![];
    for (_, path, _) in p.packages() {
        let l = path.to_ascii_lowercase();
        if l.contains("/lipsync/") {
            continue;
        }
        for sp in &speakers {
            if l.contains(sp.as_str()) {
                by_speaker.entry(sp.as_str()).or_default().push(path);
            }
        }
        if l.contains("dialog") || l.contains("/vo/") || l.contains("voiceline") || l.contains("/lines/") {
            dialog_pkgs.push(path);
        }
        if l.contains("/wwise/") && (l.contains("dialog") || l.contains("voice") || l.contains("vo_")) {
            wwise_dialog.push(path);
        }
    }
    for sp in &speakers {
        let v = by_speaker.get(sp.as_str()).cloned().unwrap_or_default();
        println!("\npackages naming {sp} outside LipSync: {}", v.len());
        for x in v.iter().take(25) {
            println!("   {x}");
        }
    }
    dialog_pkgs.sort_unstable();
    println!("\npackages with dialog/vo/lines in path: {}", dialog_pkgs.len());
    for x in dialog_pkgs.iter().take(40) {
        println!("   {x}");
    }
    wwise_dialog.sort_unstable();
    println!("\n/WWise/ packages with dialog/voice: {}", wwise_dialog.len());
    for x in wwise_dialog.iter().take(40) {
        println!("   {x}");
    }

    // Lip-sync AnimSequence of the first truth lines: names, exports, props keys.
    for (lid, media) in truth.iter().take(2) {
        let sp = lid.rsplit_once('_').map(|x| x.0).unwrap_or("");
        let found = hlassets::vo::lipsync_lines(&p, sp, "en-us");
        let Some((_, pkg)) = found.iter().find(|(id, _)| id == lid) else {
            println!("\n{lid}: no lipsync package");
            continue;
        };
        let h = p.header_by_path(pkg)?;
        println!("\n{lid} -> {pkg}: {} names, {} exports, {} imported pkgs", h.names.len(), h.exports.len(), h.imported_packages.len());
        let media_s = media.to_string();
        let interesting: Vec<&String> = h.names.iter().filter(|n| {
            let l = n.to_ascii_lowercase();
            l.contains(&media_s) || l.contains("ak") || l.contains("wwise") || l.contains("audio") || l.contains("sound") || l.contains("wem") || l.contains("notify") || l.contains("dialog") || l.contains(sp)
        }).collect();
        println!("   interesting names: {interesting:?}");
        for (i, e) in h.exports.iter().enumerate() {
            println!("   export #{i} {} class {}", e.name, p.class_name(&h, i));
        }
        for ipkg in &h.imported_packages {
            println!("   imports pkg {:?}", p.package_path(*ipkg));
        }
        if let Some(i) = h.main_export() {
            let o = Object::load(&p, h.clone(), i)?;
            for pr in &o.props.0 {
                let short = format!("{:?}", pr.value);
                let short: String = short.chars().take(160).collect();
                println!("   prop {} = {short}", pr.name);
            }
            // Any u32 in the native payload equal to the media id?
            let bytes = &o.bytes[o.native_pos.min(o.bytes.len())..];
            let hit = bytes.windows(4).position(|w| u32::from_le_bytes(w.try_into().unwrap()) == *media);
            println!("   native payload {} B; media id {media} at {hit:?}", bytes.len());
            let all = &o.bytes[..];
            let hit2 = all.windows(4).position(|w| u32::from_le_bytes(w.try_into().unwrap()) == *media);
            println!("   whole export {} B; media id at {hit2:?}", all.len());
        }
    }
    Ok(())
}
