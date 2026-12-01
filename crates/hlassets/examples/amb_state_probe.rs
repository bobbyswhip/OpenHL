//! Dev-only (audio gap pass 2026-10-16): which Wwise state groups / RTPCs HL's ambience beds and
//! mixer key on, matched against candidate names by FNV hash. Prints every node of the banks
//! given as args (parent, state groups, RTPCs, media), then scans every bank for the candidates.
//! `cargo run -p hlassets --example amb_state_probe -- ambienceoverland_global_akb ...`.
use std::collections::{BTreeMap, BTreeSet};

use hlassets::{
    locate,
    sfx::SfxCache,
    wwise::{Obj, names::fnv},
};

const CANDIDATES: &[&str] = &[
    "Season", "Seasons", "Winter", "Fall", "Summer", "Spring", "Weather", "Weather_Type", "WeatherType", "Weather_State", "Snow", "Snowing", "Snow_Intensity",
    "SnowIntensity", "Rain", "Raining", "Rain_Intensity", "RainIntensity", "Wind", "Wind_Intensity", "WindIntensity", "Wind_Speed", "WindSpeed", "Storm", "Blizzard",
    "Underwater", "UnderWater", "Under_Water", "Is_Underwater", "IsUnderwater", "Player_Underwater", "PlayerUnderwater", "Underwater_State", "Swimming", "Swim",
    "Player_Swimming", "Diving", "Dive", "Submerged", "Water", "In_Water", "Player_State", "PlayerState", "Listener_Underwater", "Camera_Underwater",
    "CameraUnderwater", "Mix_Underwater", "Underwater_Mix", "UnderwaterMix", "Snapshot_Underwater", "Player_Is_Underwater", "Player_Diving", "Swim_State", "SwimState",
    "Swimming_State", "Player_Swim", "Water_Depth", "WaterDepth", "Depth", "Submersion", "Player_Submerged", "Underwater_RTPC", "RTPC_Underwater", "Underwater_Amount", "Underwater_LPF", "UnderwaterLPF", "Underwater_Filter", "Time_Of_Day", "TimeOfDay", "Altitude", "Height", "Elevation",
    // rc84: HL's castle / Hogsmeade lerp-volume tags (SUB_Audio_Hogwarts, SUB_Audio_Hogsmeade).
    "Location", "Location_General", "Location_SNY", "Hogwarts", "Hogwarts_Exterior", "IndoorsAudio", "HW AudioVolumesOverlapped", "GreatHallVolumesOverlapped",
    "GreenhouseVolumesOverlapped", "PotionsClassroomVolumesOverlapped", "Hogsmeade", "Hogsmeade_Graveyard", "Hogsmeade_HogsheadAlley", "Hogsmeade_LowerHighStreet",
    "Hogsmeade_Ollivanders", "Hogsmeade_Plaza", "Hogsmeade_TownProper", "HogsmeadeDistance", "InTown", "OuterRing", "FarAway", "Music_HogsmeadeDistance_State", "Indoors",
    "Outdoors", "Interior", "Exterior", "GreatHall", "Great_Hall", "CommonRoom", "Common_Room", "Library", "Dungeon", "Dungeons", "Greenhouse", "PotionsClassroom", "Castle",
    "Overland", "None", "Hogwarts_Interior", "Hogwarts_Indoors", "Hogwarts_Outdoors", "Hogwarts_All", "Weather_Intensity", "Rain_Amount", "Occlusion", "WallOcclusion",
    "Distance_From_Wall", "DistanceFromWall", "Wind_Amount",
];

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let cache = SfxCache::open(&install)?;
    let want: BTreeMap<u32, &str> = CANDIDATES.iter().map(|n| (fnv(n), *n)).collect();
    let name = |id: u32| want.get(&id).map_or(format!("#{id}"), |n| n.to_string());
    for bank in std::env::args().skip(1) {
        let l = cache.bank(&bank)?;
        println!("== {bank} ({} objects)", l.bank.objects.len());
        for (id, o) in &l.bank.objects {
            let (kind, base, extra) = match o {
                Obj::Sound(s) => ("Sound", Some(&s.base), format!("media {}", s.source_id)),
                Obj::ActorMixer(a) => ("ActorMixer", Some(&a.base), format!("children {:?}", a.children)),
                Obj::LayerContainer(a) => ("Layer", Some(&a.base), format!("children {:?}", a.children)),
                Obj::RandomSequenceContainer(r) => ("RanSeq", Some(&r.base), String::new()),
                Obj::SwitchContainer(s) => ("Switch", Some(&s.base), format!("group {} default {}", name(s.group_id), s.default_switch)),
                Obj::Event(e) => {
                    let acts: Vec<String> = e
                        .actions
                        .iter()
                        .map(|a| match l.bank.objects.get(a) {
                            Some(Obj::EventAction(x)) => format!("{:#06x} target {} group {} value {}", x.action_type, x.target, name(x.group), name(x.value)),
                            _ => format!("? {a}"),
                        })
                        .collect();
                    ("Event", None, format!("actions {acts:?}"))
                }
                _ => continue,
            };
            match base {
                Some(b) => println!(
                    "  {kind} {id}: parent {} bus {} states {:?} rtpcs {:?} {extra}",
                    b.parent,
                    b.bus,
                    b.state_groups.iter().map(|(g, v)| (name(*g), v.iter().map(|x| name(*x)).collect::<Vec<_>>())).collect::<Vec<_>>(),
                    b.rtpcs.iter().map(|(r, p)| (name(*r), *p)).collect::<Vec<_>>()
                ),
                None => println!("  {kind} {id} {extra}"),
            }
        }
    }
    // Every bank: which candidates appear as a state group or RTPC, and on how many nodes.
    let mut hits: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for bank in cache.all_banks() {
        let Ok(l) = cache.bank(&bank) else { continue };
        let short = bank.rsplit('/').next().unwrap_or(&bank).to_string();
        for o in l.bank.objects.values() {
            let base = match o {
                Obj::Sound(s) => &s.base,
                Obj::ActorMixer(a) | Obj::LayerContainer(a) => &a.base,
                Obj::RandomSequenceContainer(r) => &r.base,
                Obj::SwitchContainer(s) => {
                    if let Some(n) = want.get(&s.group_id) {
                        hits.entry(format!("switch-group {n}")).or_default().insert(short.clone());
                    }
                    &s.base
                }
                _ => continue,
            };
            for (g, _) in &base.state_groups {
                if let Some(n) = want.get(g) {
                    hits.entry(format!("state {n}")).or_default().insert(short.clone());
                }
            }
            for (r, _) in &base.rtpcs {
                if let Some(n) = want.get(r) {
                    hits.entry(format!("rtpc {n}")).or_default().insert(short.clone());
                }
            }
        }
    }
    for (k, v) in hits {
        let list: Vec<_> = v.iter().take(12).cloned().collect();
        println!("{k}: {} banks e.g. {list:?}", v.len());
    }
    Ok(())
}
