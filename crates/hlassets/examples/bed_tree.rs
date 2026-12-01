//! Dev-only (rc84 audio): an SFX event's whole tree: actions, containers, switch packages, RTPC
//! curves (with points) and media, names recovered by FNV against the args' candidate names.
//! `cargo run -p hlassets --example bed_tree -- <bank> <event name> [candidate name ...]`.
use std::collections::HashMap;

use hlassets::{
    locate,
    sfx::SfxCache,
    wwise::{Bank, Obj, names::fnv},
};

const NAMES: &[&str] = &[
    "Indoor", "TimeOfDay", "Day", "Night", "WindSpeed", "RainIntensity", "Season", "Fall", "Winter", "Spring", "Summer", "Location", "Location_General", "None", "Hogwarts",
    "Hogwarts_Exterior", "Hogsmeade", "AvatarActionState", "Music_HogsmeadeDistance_State", "InTown", "OuterRing", "FarAway", "Amb_2D_Hogsmeade_TownAll",
];

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let cache = SfxCache::open(&install)?;
    let a: Vec<String> = std::env::args().skip(1).collect();
    let l = cache.bank(&a[0])?;
    let mut names: HashMap<u32, String> = NAMES.iter().map(|n| (fnv(n), n.to_string())).collect();
    for n in &a[2..] {
        names.insert(fnv(n), n.clone());
    }
    let nm = |id: u32| names.get(&id).cloned().unwrap_or_else(|| format!("#{id}"));
    let ev = fnv(&a[1]);
    println!("event {} = {ev}", a[1]);
    let Some(Obj::Event(e)) = l.bank.objects.get(&ev) else { anyhow::bail!("no event {} in {}", a[1], a[0]) };
    for act in &e.actions {
        if let Some(Obj::EventAction(x)) = l.bank.objects.get(act) {
            println!("  action {:#06x} target {}", x.action_type, x.target);
            walk(&l.bank, x.target, 2, &nm);
        }
    }
    Ok(())
}

fn walk(b: &Bank, id: u32, depth: usize, nm: &dyn Fn(u32) -> String) {
    let pad = "  ".repeat(depth);
    if depth > 12 {
        return;
    }
    let Some(o) = b.objects.get(&id) else {
        println!("{pad}{id}: not in bank");
        return;
    };
    let base = b.node_base(id);
    let extra = base
        .map(|bb| {
            let mut s = String::new();
            for c in &bb.rtpc_curves {
                let pts: Vec<String> = c.points.iter().map(|p| format!("({}, {:.2})", p.x, p.y)).collect();
                s.push_str(&format!(" rtpc[{} -> param {} scale {}: {}]", nm(c.rtpc), c.param, c.scaling, pts.join(" ")));
            }
            for (g, v) in &bb.state_groups {
                s.push_str(&format!(" state[{} {:?}]", nm(*g), v.iter().map(|x| nm(*x)).collect::<Vec<_>>()));
            }
            let mix = b.mix_of(&[id]);
            if mix.volume_db != 0.0 {
                s.push_str(&format!(" vol {:+.1}", mix.volume_db));
            }
            s
        })
        .unwrap_or_default();
    match o {
        Obj::Sound(s) => println!("{pad}Sound {id} media {} loop {:?}{extra}", s.source_id, b.sound_loop(id)),
        Obj::ActorMixer(m) => {
            println!("{pad}Mixer {id}{extra}");
            for c in &m.children {
                walk(b, *c, depth + 1, nm);
            }
        }
        Obj::LayerContainer(m) => {
            println!("{pad}Layer {id}{extra}");
            for c in &m.children {
                walk(b, *c, depth + 1, nm);
            }
        }
        Obj::RandomSequenceContainer(r) => {
            println!("{pad}RanSeq {id} mode {} loop {} flags {:#x}{extra}", r.mode, r.loop_count, r.flags);
            for p in &r.playlist {
                walk(b, p.play_id, depth + 1, nm);
            }
        }
        Obj::SwitchContainer(s) => {
            println!("{pad}Switch {id} on {} ({}) default {}{extra}", nm(s.group_id), if s.group_type == 1 { "state" } else { "switch" }, nm(s.default_switch));
            for p in &s.packages {
                println!("{pad}  = {}", nm(p.switch_id));
                for n in &p.node_ids {
                    walk(b, *n, depth + 2, nm);
                }
            }
        }
        _ => println!("{pad}{id}: other"),
    }
}
