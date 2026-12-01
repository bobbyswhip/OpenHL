//! Dev-only: find Wwise DialogueEvents (HIRC type 15) by name, decode their decision tree and
//! say which en-us speaker bank holds each leaf's audio node.
//! `dialogue_event_probe <name>...`  (`HEX=1` also dumps the raw body)
use std::collections::HashMap;

use hlassets::{locate, sfx::SfxCache, wwise::names::fnv};

/// (bank path, type, id, body) of every HIRC object in `b`.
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

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let cache = SfxCache::open(&install)?;
    let names: Vec<String> = std::env::args().skip(1).collect();
    let hex = std::env::var("HEX").is_ok();
    let banks = cache.all_banks();
    let ev_bank = banks.iter().find(|b| b.ends_with("/dialogue_events.bnk")).cloned().unwrap_or_default();
    let eb = cache.bank_bytes(&ev_bank)?;
    let evs = objects(&eb);
    println!("{ev_bank}: {} type-15 objects", evs.iter().filter(|o| o.0 == 15).count());
    // Leaf audio node -> (event name, switch key).
    let mut wanted: HashMap<u32, Vec<(String, u32)>> = HashMap::new();
    for n in &names {
        let id = fnv(n);
        let Some((_, _, r)) = evs.iter().find(|o| o.0 == 15 && o.1 == id) else {
            println!("{n}: not found");
            continue;
        };
        let d = &eb[r.clone()];
        if hex {
            for row in d.chunks(32) {
                println!("  {}", row.iter().map(|x| format!("{x:02x}")).collect::<Vec<_>>().join(" "));
            }
        }
        let depth = u32::from_le_bytes(d[1..5].try_into()?) as usize;
        let groups: Vec<u32> = (0..depth).map(|i| u32::from_le_bytes(d[5 + 4 * i..9 + 4 * i].try_into().unwrap())).collect();
        let at = 5 + 4 * depth + depth; // + group types (u8 each)
        let tsize = u32::from_le_bytes(d[at..at + 4].try_into()?) as usize;
        let tree = &d[at + 5..at + 5 + tsize];
        let node = |i: usize| -> (u32, u32, u16, u16) {
            let x = &tree[i * 12..i * 12 + 12];
            (u32::from_le_bytes(x[0..4].try_into().unwrap()), u32::from_le_bytes(x[4..8].try_into().unwrap()), u16::from_le_bytes(x[4..6].try_into().unwrap()), u16::from_le_bytes(x[6..8].try_into().unwrap()))
        };
        // Depth-first: nodes at `depth` are leaves (key, audio node).
        let mut leaves = vec![];
        let mut stack = vec![(0usize, 0usize, vec![])];
        while let Some((i, lvl, path)) = stack.pop() {
            let (key, audio, cidx, ccount) = node(i);
            if lvl == depth {
                leaves.push((path, audio));
                continue;
            }
            let mut p = path.clone();
            if lvl > 0 {
                p.push(key);
            }
            for c in 0..ccount as usize {
                let mut q = p.clone();
                let ck = node(cidx as usize + c).0;
                if lvl + 1 == depth {
                    q.push(ck);
                }
                stack.push((cidx as usize + c, lvl + 1, if lvl + 1 == depth { q } else { p.clone() }));
            }
        }
        println!("{n} ({id}): depth {depth} groups {groups:x?} tree {tsize} B, {} leaves, trailing {} B", leaves.len(), d.len() - (at + 5 + tsize));
        for (path, audio) in leaves {
            wanted.entry(audio).or_default().push((n.clone(), path.last().copied().unwrap_or(0)));
        }
    }
    // Which en-us dialogue bank holds each leaf node.
    let mut per_bank: HashMap<String, Vec<String>> = HashMap::new();
    let filter = std::env::var("BANKS").unwrap_or_else(|_| "/dialogue_".into());
    let scan: Vec<&String> = banks.iter().filter(|b| b.contains(&filter)).collect();
    println!("scanning {} bank(s) matching {filter:?}, e.g. {:?}; leaf nodes e.g. {:?}", scan.len(), scan.iter().take(3).collect::<Vec<_>>(), wanted.keys().take(3).collect::<Vec<_>>());
    for bank in scan {
        let Ok(b) = cache.bank_bytes(bank) else { continue };
        for (ty, id, _) in objects(&b) {
            if let Some(v) = wanted.get(&id) {
                for (ev, key) in v {
                    per_bank.entry(bank.rsplit('/').next().unwrap_or(bank).to_string()).or_default().push(format!("{ev}[{key:08x}] node {id} type {ty}"));
                }
            }
        }
    }
    let mut keys: Vec<_> = per_bank.keys().cloned().collect();
    keys.sort();
    for k in keys {
        let v = &per_bank[&k];
        println!("{k}: {} leaf node(s): {}", v.len(), v.iter().take(4).cloned().collect::<Vec<_>>().join(", "));
    }
    Ok(())
}
