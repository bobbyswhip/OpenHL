//! `openhl assets soundscape [--night] <region key>...` (rc84 audio): what the soundscape plays at
//! the centre of each world region, through the client's own decisions, console only (no window,
//! no audio device): HL's level-volume states there, the ambience bed and its layers indoors and
//! outdoors, the music HL's graph picks, and the placed emitters in reach with their room verdict.

use std::collections::HashMap;

use anyhow::{Context, Result};
use bevy::math::Vec3;

use super::{ambience, beds, emitters, rules::fnv};

pub struct Region {
    key: String,
    kind: String,
    lo: Vec3,
    hi: Vec3,
}

fn regions(rt: &std::path::Path) -> Result<(Vec<Region>, [f64; 3])> {
    let j: serde_json::Value = serde_json::from_slice(&std::fs::read(rt.join("world").join("world.json"))?)?;
    let o = j["origin_ue_cm"].as_array().map(|a| [a[0].as_f64().unwrap_or(0.0), a[1].as_f64().unwrap_or(0.0), a[2].as_f64().unwrap_or(0.0)]).unwrap_or([354430.0, -443246.0, -83000.0]);
    let v3 = |v: &serde_json::Value| Vec3::new(v[0].as_f64().unwrap_or(0.0) as f32, v[1].as_f64().unwrap_or(0.0) as f32, v[2].as_f64().unwrap_or(0.0) as f32);
    let mut out = vec![];
    for r in j["regions"].as_array().context("world.json regions")? {
        let Some(b) = r.get("bounds").filter(|b| b.is_object()) else { continue };
        out.push(Region { key: r["key"].as_str().unwrap_or("").to_owned(), kind: r["kind"].as_str().unwrap_or("").to_owned(), lo: v3(&b["min"]), hi: v3(&b["max"]) });
    }
    Ok((out, o))
}

/// The smallest region containing `p` (the music / ambience area rule, 3D).
fn area(rs: &[Region], p: Vec3) -> Option<&Region> {
    rs.iter()
        .filter(|r| !matches!(r.kind.as_str(), "global" | "shell" | "farfoliage" | "feature" | "holiday" | "seasonal"))
        .filter(|r| p.cmpge(r.lo - Vec3::Y * 2.0).all() && p.cmple(r.hi + Vec3::Y * 2.0).all())
        .min_by(|a, b| {
            let v = |r: &Region| {
                let s = r.hi - r.lo;
                s.x * s.y.max(1.0) * s.z
            };
            v(a).total_cmp(&v(b))
        })
}

/// Where a probe / render listens, and what HL's audio sees there.
pub struct Place {
    pub p: Vec3,
    pub region: String,
    pub kind: String,
    pub tags: Vec<(String, String)>,
    pub scalars: Vec<(String, f32)>,
    /// Indoors as the game decides it needs the cover ray; here: an interior region, unless HL's
    /// own volumes say this is a street (`Location` = `Hogsmeade_*` with no shop).
    pub indoor: bool,
}

/// `vol:<text>`: the centre of HL's first lerp volume whose name or tag value holds the text (a
/// room's own volume: an exact place), at ear height above its floor. Else a region's centre.
pub fn place(key: &str, vols: &[hlassets::export::lerp_volumes::LerpVolume], rs: &[Region], origin: [f64; 3]) -> Result<Place> {
    let p = if let Some(text) = key.strip_prefix("at:") {
        // A Bevy position from a log line (`at:46.6,22.0,-60.2`), e.g. where a player stood.
        let v: Vec<f32> = text.split(',').map(|s| s.trim().parse::<f32>()).collect::<Result<_, _>>().with_context(|| format!("{key}: want at:x,y,z"))?;
        anyhow::ensure!(v.len() == 3, "{key}: want at:x,y,z");
        Vec3::new(v[0], v[1] + 1.6, v[2])
    } else if let Some(text) = key.strip_prefix("vol:") {
        let t = text.to_ascii_lowercase();
        let v = vols.iter().find(|v| v.name.to_ascii_lowercase().contains(&t) || v.tags.iter().any(|(_, x)| x.to_ascii_lowercase().contains(&t))).with_context(|| format!("{key}: no such volume"))?;
        let c = Vec3::new(((v.ue[0] - origin[0]) * 0.01) as f32, ((v.ue[2] - origin[2]) * 0.01) as f32, ((v.ue[1] - origin[1]) * 0.01) as f32);
        c - Vec3::Y * ((v.half_cm[2] * 0.01) as f32 - 1.6).max(0.0)
    } else {
        let r = rs.iter().find(|r| r.key.eq_ignore_ascii_case(key)).with_context(|| format!("{key}: no such region"))?;
        Vec3::new((r.lo.x + r.hi.x) * 0.5, r.lo.y + ((r.hi.y - r.lo.y) * 0.25).min(3.0), (r.lo.z + r.hi.z) * 0.5)
    };
    let ue = super::areastate::to_ue(p, origin);
    let a = area(rs, p).with_context(|| format!("{key}: in no region"))?;
    let tags = hlassets::export::lerp_volumes::states_at(vols, ue);
    let scalars = hlassets::export::lerp_volumes::scalars_at(vols, ue);
    let street = tags.iter().any(|(g, v)| g == "Location" && matches!(v.as_str(), "Hogsmeade_Plaza" | "Hogsmeade_TownProper" | "Hogsmeade_LowerHighStreet" | "Hogsmeade_HogsheadAlley" | "Hogsmeade_Graveyard"));
    // (The game also needs a roof overhead for a castle room: a room volume is taken as covered.)
    let indoor = !street && (matches!(a.kind.as_str(), "interior" | "town_interior" | "overland_interior") || super::areastate::in_castle_room(&tags));
    Ok(Place { p, region: a.key.clone(), kind: a.kind.clone(), tags, scalars, indoor })
}

/// The world regions and the Overland origin from `<rt>/world/world.json`.
pub fn world_regions(rt: &std::path::Path) -> Result<(Vec<Region>, [f64; 3])> {
    regions(rt)
}

/// Interior region boxes (castle rooms, shops, overland interiors): the emitters' room test.
pub fn interior_boxes(rs: &[Region]) -> Vec<(Vec3, Vec3)> {
    rs.iter().filter(|q| matches!(q.kind.as_str(), "interior" | "town_interior" | "overland_interior")).map(|q| (q.lo, q.hi)).collect()
}

pub fn main(args: &[String]) -> Result<()> {
    let night = args.iter().any(|a| a == "--night");
    let keys: Vec<&String> = args.iter().filter(|a| !a.starts_with("--")).collect();
    anyhow::ensure!(!keys.is_empty(), "soundscape [--night] <region key>...");
    let install = hlassets::locate::find_install()?;
    let rt = hlassets::export::world::rt_dir(&hlassets::locate::cache_dir(&install.build_id)?)?;
    let provider = hlassets::provider::Provider::for_install(&install)?;
    let (vols, _) = hlassets::export::lerp_volumes::load_or_scan(&provider, &rt.join("lerp_volumes.json"))?;
    let (ems, _) = hlassets::export::ambient_audio::load_or_scan(&provider, &rt.join("ambient_audio.json"))?;
    let cache = hlassets::sfx::SfxCache::open(&install)?;
    let (rs, origin) = regions(&rt)?;
    let amb = ambience::AmbienceRules::load();
    let music_rules = crate::audio::rules::Rules::load(None)?;
    let graph = crate::audio::graph::MusicGraph::load(&crate::audio::graph::MusicGraph::default_dir()?)?;
    println!("{} lerp volumes, {} placed emitters; time {}", vols.len(), ems.len(), if night { "night" } else { "day" });
    for key in keys {
        let pl = match place(key, &vols, &rs, origin) {
            Ok(pl) => pl,
            Err(e) => {
                println!("\n== {e:#}");
                continue;
            }
        };
        let Some(a) = rs.iter().find(|r| r.key == pl.region) else { continue };
        let Place { p, tags, scalars, indoor, .. } = pl;
        let street = indoor != matches!(a.kind.as_str(), "interior" | "town_interior" | "overland_interior");
        let (bed_key, bed_kind) = if street && a.kind == "town_interior" { (None, "town") } else { (Some(a.key.as_str()), a.kind.as_str()) };
        println!("\n== {key} at ({:.1}, {:.1}, {:.1}): area {} ({}), indoor {indoor}", p.x, p.y, p.z, a.key, a.kind);
        println!("  HL volume states : {tags:?} scalars {scalars:?}");
        // Ambience bed.
        match amb.event_for(bed_key, bed_kind, night) {
            Some(ev) => {
                let (cands, name) = hlassets::export::ambient_audio::bank_candidates(ev);
                let id = fnv(&name);
                let bank = cands.iter().find_map(|c| cache.bank(c).ok().filter(|b| b.bank.objects.contains_key(&id)).map(|b| (c.clone(), b)));
                match bank {
                    Some((bank_name, b)) => {
                        let mut states = ambience::bed_states(&b.bank, &tags, Some(&a.key), &[fnv("TimeOfDay"), fnv("Season")]);
                        states.push((fnv("TimeOfDay"), fnv(if night { "Night" } else { "Day" })));
                        let st: HashMap<u32, u32> = states.iter().copied().collect();
                        let layers = beds::layers(&b.bank, id, &st, &mut |_| 0);
                        let lvl = |indoor: bool| -> Vec<String> {
                            let mut rt = vec![(fnv(ambience::RTPC_INDOOR), if indoor { 100.0 } else { 0.0 })];
                            rt.extend(scalars.iter().map(|(n, v)| (fnv(n), *v)));
                            layers.iter().map(|l| format!("{}:{:+.0}", l.media, ambience::bed_db() + beds::layer_db(&b.bank, l.sound, &rt, &st))).collect()
                        };
                        println!("  ambience bed     : {name} ({bank_name}), states {states:?}");
                        println!("  bed layers       : indoors [{}] | outdoors [{}]", lvl(true).join(", "), lvl(false).join(", "));
                    }
                    None => println!("  ambience bed     : {name}: no bank in the install"),
                }
            }
            None => println!("  ambience bed     : none"),
        }
        // HL's rain bed at a steady rain (RainIntensity 60): what plays here if it rains.
        if let Ok(b) = cache.bank("ambience_weather_rain_akb") {
            let id = fnv("Amb_2D_Rain");
            let layers = beds::layers(&b.bank, id, &HashMap::new(), &mut |_| 0);
            let follows = beds::uses_rtpc(&b.bank, fnv(ambience::RTPC_INDOOR));
            let rt = [(fnv(ambience::RTPC_INDOOR), if indoor { 100.0 } else { 0.0 }), (fnv(ambience::RTPC_RAIN), 60.0)];
            let lv: Vec<String> = layers.iter().map(|l| format!("{}:{:+.0}", l.media, crate::weather::rain_bed_db(indoor && !follows) + beds::layer_db(&b.bank, l.sound, &rt, &HashMap::new()))).collect();
            println!("  rain (if raining): [{}]{}", lv.join(", "), if follows { " (HL's own Indoor curve)" } else if indoor { " (muffled indoors)" } else { "" });
        }
        // Music.
        let input = crate::audio::rules::AreaInput { region: Some(a.key.clone()), kind: Some(a.kind.clone()), map_region: None };
        let (mut s, label) = music_rules.states(&input, night, crate::audio::rules::Activity::Explore);
        for (g, v) in &tags {
            s.entry(crate::audio::graph::wwise_id(g)).or_insert_with(|| crate::audio::graph::wwise_id(v));
        }
        let path = graph.resolve(music_rules.root, &s, &mut crate::audio::graph::Rng::new(1));
        let leaf = path.last().copied().unwrap_or(0);
        let tag = music_rules.tag(leaf).map(|t| format!(" \"{t}\"")).unwrap_or_default();
        let mut segs = vec![];
        if leaf != 0 {
            graph.segments_under(leaf, &mut segs, 0);
        }
        println!("  music            : {} -> {}{tag} ({} segments)", label.as_deref().unwrap_or("-"), if leaf == 0 { "silence".to_owned() } else { graph.label(leaf) }, segs.len());
        // Placed emitters in 30 m.
        let mut near: HashMap<String, (usize, usize)> = HashMap::new();
        for e in &ems {
            let ep = Vec3::new(((e.ue[0] - origin[0]) * 0.01) as f32, ((e.ue[2] - origin[2]) * 0.01) as f32, ((e.ue[1] - origin[1]) * 0.01) as f32);
            if ep.distance(p) > 30.0 {
                continue;
            }
            let inside = rs.iter().filter(|q| matches!(q.kind.as_str(), "interior" | "town_interior" | "overland_interior")).any(|q| ep.cmpge(q.lo).all() && ep.cmple(q.hi).all());
            let name = e.event.rsplit('/').next().unwrap_or(&e.event).to_owned();
            let sp = |b: bool| if b { emitters::Space::Inside } else { emitters::Space::Outside };
            let heard = emitters::room_db(sp(indoor), sp(inside), &e.event).is_some();
            let n = near.entry(name).or_default();
            n.0 += 1;
            n.1 += usize::from(!heard);
        }
        let mut near: Vec<_> = near.into_iter().collect();
        near.sort_by_key(|x| std::cmp::Reverse(x.1.0));
        let list: Vec<String> = near.iter().take(10).map(|(n, (c, dropped))| if *dropped > 0 { format!("{n} x{c} ({dropped} not heard: outdoors)") } else { format!("{n} x{c}") }).collect();
        println!("  emitters <= 30 m : {}", if list.is_empty() { "none".to_owned() } else { list.join(", ") });
    }
    Ok(())
}
