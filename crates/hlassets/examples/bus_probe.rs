//! Dev-only (rc86 audio): HL's Wwise mixer buses from `Init.bnk` (audio buses type 8, aux type 18):
//! id, parent, volume properties, the summed level down to the master, names recovered by FNV
//! against candidate names; then which bus the given banks' top nodes output to.
//! `cargo run -p hlassets --example bus_probe -- [bank ...]`
use std::collections::HashMap;

use hlassets::{locate, sfx::SfxCache, wwise::names::fnv};

const NAMES: &[&str] = &[
    "Master Audio Bus", "Master Secondary Bus", "Music", "MUS", "Music_Bus", "SFX", "Sfx", "SFX_Bus", "Ambience", "AMB", "Amb", "Ambience_Bus", "Amb_2D", "Amb_3D", "Ambient",
    "Dialogue", "VO", "Voice", "DX", "UI", "Footsteps", "Foley", "Spells", "Combat", "Cinematics", "Cine", "Weather", "World", "Environment", "Creatures", "Player",
    "NonPlayer", "NPC", "Vehicles", "Mounts", "Master", "Mix", "Game", "Menu", "Frontend", "HDR", "Ambience_2D", "Ambience_3D", "AMB_2D", "AMB_3D", "MX", "SX",
];

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let cache = SfxCache::open(&install)?;
    let init = cache.bank_bytes("init")?;
    let names: HashMap<u32, &str> = NAMES.iter().map(|n| (fnv(n), *n)).collect();
    // HIRC walk.
    let mut pos = 0usize;
    let mut h = None;
    while pos + 8 <= init.len() {
        let len = u32::from_le_bytes(init[pos + 4..pos + 8].try_into()?) as usize;
        if &init[pos..pos + 4] == b"HIRC" {
            h = Some(pos + 8);
            break;
        }
        pos += 8 + len;
    }
    let h = h.ok_or_else(|| anyhow::anyhow!("no HIRC"))?;
    let count = u32::from_le_bytes(init[h..h + 4].try_into()?) as usize;
    let mut p = h + 4;
    type Bus = (u8, u32, Vec<(u8, f32)>);
    let mut buses: HashMap<u32, Bus> = HashMap::new();
    for _ in 0..count {
        let ty = init[p];
        let size = u32::from_le_bytes(init[p + 1..p + 5].try_into()?) as usize;
        let id = u32::from_le_bytes(init[p + 5..p + 9].try_into()?);
        let body = &init[p + 9..p + 5 + size];
        if ty == 8 || ty == 18 {
            let parent = u32::from_le_bytes(body[0..4].try_into()?);
            let n = body[4] as usize;
            if 5 + n * 5 <= body.len() {
                let props = (0..n).map(|k| (body[5 + k], f32::from_le_bytes(body[5 + n + 4 * k..9 + n + 4 * k].try_into().unwrap()))).collect();
                buses.insert(id, (ty, parent, props));
            } else {
                buses.insert(id, (ty, parent, vec![]));
            }
        }
        p += 5 + size;
    }
    let nm = |id: u32| names.get(&id).map(|s| s.to_string()).unwrap_or_else(|| format!("#{id}"));
    let level = |mut id: u32| -> (f32, Vec<String>) {
        let mut db = 0.0;
        let mut chain = vec![];
        for _ in 0..16 {
            let Some((_, parent, props)) = buses.get(&id) else { break };
            let v: f32 = props.iter().filter(|(k, _)| matches!(k, 0 | 5 | 6)).map(|(_, v)| *v).sum();
            db += v;
            chain.push(format!("{}({v:+.1})", nm(id)));
            if *parent == 0 {
                break;
            }
            id = *parent;
        }
        (db, chain)
    };
    let mut ids: Vec<_> = buses.keys().copied().collect();
    ids.sort_by_key(|i| level(*i).1.len());
    for id in &ids {
        let (ty, parent, props) = &buses[id];
        let (db, chain) = level(*id);
        println!("bus {} type {ty} parent {} props {:?} -> total {db:+.1} dB via {}", nm(*id), nm(*parent), props, chain.join(" < "));
    }
    for b in std::env::args().skip(1) {
        let l = cache.bank(&b)?;
        let mut outs: HashMap<u32, usize> = HashMap::new();
        for id in l.bank.objects.keys() {
            if let Some(base) = l.bank.node_base(*id)
                && base.bus != 0
            {
                *outs.entry(base.bus).or_default() += 1;
            }
        }
        for (bus, n) in outs {
            let (db, chain) = level(bus);
            println!("bank {b}: {n} node(s) -> bus {} total {db:+.1} dB via {}", nm(bus), chain.join(" < "));
        }
    }
    Ok(())
}
