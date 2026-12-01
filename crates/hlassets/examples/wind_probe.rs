//! Dev-only (rc92 ambience): what HL's banks say about a placed ambience event. `cargo run -p
//! hlassets --example wind_probe -- <bank>:<event name> ...`: the Play targets' hierarchy (node
//! volume, container mode / continuous / loop count), the sounds (media, loop) and their distance
//! attenuation (volume curve, max distance) plus the RTPCs bound along the way.
use hlassets::{locate, sfx::SfxCache, wwise::Obj, wwise::names::fnv};

const RTPCS: [&str; 14] =
    ["Indoor", "WindSpeed", "Wind_Intensity", "WindIntensity", "RainIntensity", "TimeOfDay", "Occlusion", "Obstruction", "Distance", "Height", "Altitude", "Weather", "Interior", "Exterior"];

fn rtpc_name(id: u32) -> String {
    RTPCS.iter().find(|n| fnv(n) == id).map_or_else(|| id.to_string(), |n| (*n).to_owned())
}

fn walk(b: &hlassets::wwise::Bank, id: u32, depth: usize) {
    let pad = "  ".repeat(depth + 2);
    let mix = b.mix_of(&[id]);
    let rtpcs = b.node_base(id).map(|n| n.rtpcs.iter().map(|(r, p)| format!("{}->p{p}", rtpc_name(*r))).collect::<Vec<_>>()).unwrap_or_default();
    match b.objects.get(&id) {
        Some(Obj::Sound(s)) => {
            let att = b.attenuation_of(id);
            let curve = att.and_then(|a| a.volume_curve()).map(|c| c.iter().map(|p| format!("{:.0}m:{:.1}", p.x / 100.0, p.y)).collect::<Vec<_>>().join(" "));
            let pr = b.priority_of(id);
            println!(
                "{pad}sound {id} media {} loop {:?} vol {:+.1} prio {}{} max_inst {:?} rtpc {rtpcs:?} att max {:?} m [{}]",
                s.source_id,
                b.sound_loop(id),
                mix.volume_db,
                pr.base,
                pr.distance_offset.map(|o| format!(" ({o:+} at max)")).unwrap_or_default(),
                b.max_instances_of(id),
                att.and_then(|a| a.max_distance_cm()).map(|d| d / 100.0),
                curve.unwrap_or_default()
            );
        }
        Some(Obj::RandomSequenceContainer(r)) => {
            println!("{pad}rand/seq {id} mode {} continuous {} loop_count {} vol {:+.1} rtpc {rtpcs:?} children {}", r.mode, r.flags & 8 != 0, r.loop_count, mix.volume_db, r.children.len());
            for c in r.children.iter().take(4) {
                walk(b, *c, depth + 1);
            }
        }
        Some(Obj::SwitchContainer(s)) => {
            println!("{pad}switch {id} group {} vol {:+.1} rtpc {rtpcs:?} children {}", s.group_id, mix.volume_db, s.children.len());
            for c in s.children.iter().take(4) {
                walk(b, *c, depth + 1);
            }
        }
        Some(Obj::ActorMixer(a)) | Some(Obj::LayerContainer(a)) => {
            println!("{pad}mixer/layer {id} vol {:+.1} rtpc {rtpcs:?} children {}", mix.volume_db, a.children.len());
            for c in a.children.iter().take(4) {
                walk(b, *c, depth + 1);
            }
        }
        _ => println!("{pad}{id}: not a hierarchy node here"),
    }
}

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let cache = SfxCache::open(&install)?;
    for arg in std::env::args().skip(1) {
        let Some((bank, event)) = arg.split_once(':') else { continue };
        let loaded = cache.bank(bank)?;
        let b = &loaded.bank;
        // `<bank>:#<media id>`: that media's sound chain with every RTPC curve on it.
        if let Some(media) = event.strip_prefix('#').and_then(|m| m.parse::<u32>().ok()) {
            let Some(sound) = b.sound_for_media(media) else {
                println!("media {media}: no sound in {bank}");
                continue;
            };
            println!("media {media} -> sound {sound} in {bank}");
            for n in b.ancestry(sound) {
                let Some(base) = b.node_base(n) else { continue };
                println!("  node {n} vol {:+.1} states {:?}", b.mix_of(&[n]).volume_db, base.state_groups.iter().map(|(g, v)| (*g, v.len())).collect::<Vec<_>>());
                for c in &base.rtpc_curves {
                    let pts: Vec<String> = c.points.iter().map(|p| format!("({:.0},{:.2})", p.x, p.y)).collect();
                    println!("    rtpc {} param {} scaling {} {}", rtpc_name(c.rtpc), c.param, c.scaling, pts.join(" "));
                }
            }
            continue;
        }
        let id = fnv(event);
        println!("{event} ({id}) in {bank}");
        for a in b.event_actions(id) {
            println!("  action {:#06x} target {} delay {} ms", a.action_type, a.target, a.delay_ms());
            if a.is_play() {
                // Parents (positioning / volume inherited from above).
                let up = b.ancestry(a.target);
                let parents: Vec<String> = up.iter().skip(1).map(|p| format!("{p} {:+.1}", b.mix_of(&[*p]).volume_db)).collect();
                println!("    parents {parents:?}");
                walk(b, a.target, 0);
            }
        }
    }
    Ok(())
}
