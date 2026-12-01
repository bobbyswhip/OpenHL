//! Where the listener is, as HL's audio sees it (rc84 audio): the Wwise states HL's level
//! volumes set there (`hlassets::export::lerp_volumes`: `Location_General` = `Hogwarts`, the
//! castle room, Hogsmeade's street), whether the camera is indoors (HL's `Indoor` RTPC), and the
//! world region. The ambience beds ([`super::ambience`]) and the music director read it.
//!
//! The sweep runs once on a background thread (`<rt>/lerp_volumes.json`); until it is ready the
//! tags are empty and the beds fall back to the region. `OPENHL_LERP_STATES=0`: no tags at all.

use std::sync::{Mutex, mpsc};

use bevy::prelude::*;
use hlassets::export::lerp_volumes::{self, LerpVolume};

/// `OPENHL_LERP_STATES=0`: see the module doc.
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_LERP_STATES").is_ok_and(|v| v.trim() == "0"))
}

/// The listener's audio area.
#[derive(Resource, Default, Clone, Debug, PartialEq)]
pub struct AudioArea {
    /// HL's level-volume states around the listener: (state group, value) names.
    pub tags: Vec<(String, String)>,
    /// Their scalar values (RTPC names, e.g. Hogsmeade's `Amb_2D_Hogsmeade_TownAll`).
    pub scalars: Vec<(String, f32)>,
    /// The camera is indoors (an interior region and under cover): HL's `Indoor` = 100.
    pub indoor: bool,
    /// The smallest world region around the listener: (key, kind).
    pub region: Option<(String, String)>,
    /// The volumes have been loaded (tags are meaningful).
    pub tags_ready: bool,
}

type Loaded = (Vec<LerpVolume>, [f64; 3]);

#[derive(Default)]
pub struct State {
    started: bool,
    rx: Option<Mutex<mpsc::Receiver<anyhow::Result<Loaded>>>>,
    loaded: Option<Loaded>,
    next: f32,
    /// The last value of every tag a volume has set (Wwise states hold until set again).
    held: std::collections::BTreeMap<String, String>,
}

/// Wwise states are sticky: a group no volume around the listener sets keeps its last value
/// (HL's castle room tone stays on in a corridor no room volume covers). `held` is updated.
pub fn hold(held: &mut std::collections::BTreeMap<String, String>, current: Vec<(String, String)>) -> Vec<(String, String)> {
    for (k, v) in current {
        held.insert(k, v);
    }
    held.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
}

fn spawn_loader(st: &mut State) {
    st.started = true;
    let (tx, rx) = mpsc::channel();
    st.rx = Some(Mutex::new(rx));
    let spawned = std::thread::Builder::new().name("openhl-lerpvol".into()).spawn(move || {
        let run = || -> anyhow::Result<Loaded> {
            let install = hlassets::locate::find_install()?;
            let rt = hlassets::export::world::rt_dir(&hlassets::locate::cache_dir(&install.build_id)?)?;
            let cache = rt.join("lerp_volumes.json");
            let vols = match lerp_volumes::load_cached(&cache) {
                Some(v) => v,
                None => lerp_volumes::load_or_scan(&hlassets::provider::Provider::for_install(&install)?, &cache)?.0,
            };
            let origin = std::fs::read(rt.join("world").join("world.json"))
                .ok()
                .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                .and_then(|v| v.get("origin_ue_cm").and_then(|o| o.as_array()).map(|a| a.iter().map(|x| x.as_f64().unwrap_or(0.0)).collect::<Vec<_>>()))
                .and_then(|v| <[f64; 3]>::try_from(v).ok())
                .unwrap_or([354430.0, -443246.0, -83000.0]);
            Ok((vols, origin))
        };
        let _ = tx.send(run());
    });
    if let Err(e) = spawned {
        warn!("sfx: area states off (no thread: {e})");
    }
}

/// Whether HL's own volumes put the listener in a castle room (rc86): a `Location_Hogwarts_Ambience`
/// value set right here (not held) that is not one of its `*_Exterior` values. Most of the
/// castle's halls and corridors lie in `castle_wing` regions, not `interior` ones, so the region
/// test alone called the Central Hall, the faculty stairs and the clock tower airlock outdoors:
/// `Indoor` 0 silenced HL's room tones and let outdoor wind / tree / bird emitters through.
/// `OPENHL_AUDIO_ROOM_INDOOR=0`: the region test only (rc85).
pub fn in_castle_room(current: &[(String, String)]) -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_AUDIO_ROOM_INDOOR").is_ok_and(|v| v.trim() == "0"))
        && current.iter().any(|(g, v)| g == "Location_Hogwarts_Ambience" && !v.to_ascii_lowercase().contains("exterior"))
}

/// Bevy metres -> UE centimetres in the Overland's frame.
pub fn to_ue(p: Vec3, origin: [f64; 3]) -> [f64; 3] {
    [p.x as f64 * 100.0 + origin[0], p.z as f64 * 100.0 + origin[1], p.y as f64 * 100.0 + origin[2]]
}

/// 4 Hz: the listener's tags, indoor flag and region into [`AudioArea`].
pub fn drive(
    time: Res<Time>,
    stream: Option<Res<crate::world::stream::WorldStream>>,
    shelter: Option<Res<crate::render::rainocc::CameraShelter>>,
    world: Option<Res<crate::dungeons::travel::CurrentWorld>>,
    cams: Query<&GlobalTransform, With<Camera3d>>,
    mut area: ResMut<AudioArea>,
    mut st: Local<State>,
) {
    if enabled() && !st.started {
        spawn_loader(&mut st);
    }
    if let Some(rx) = st.rx.take() {
        match rx.lock().ok().and_then(|r| r.try_recv().ok()) {
            Some(Ok(l)) => {
                info!("sfx: area states: {} HL lerp volumes with tags", l.0.len());
                st.loaded = Some(l);
            }
            Some(Err(e)) => warn!("sfx: area states off ({e:#})"),
            None => st.rx = Some(rx),
        }
    }
    let now = time.elapsed_secs();
    if now < st.next {
        return;
    }
    st.next = now + 0.25;
    let Some(pos) = cams.iter().next().map(GlobalTransform::translation) else { return };
    let overland = world.as_deref().is_none_or(|w| *w == crate::dungeons::travel::CurrentWorld::Overland);
    // A separate world sits in its own frame: the Overland's volumes don't apply there.
    let (current, scalars) = match (&st.loaded, overland) {
        (Some((v, o)), true) => (lerp_volumes::states_at(v, to_ue(pos, *o)), lerp_volumes::scalars_at(v, to_ue(pos, *o))),
        _ => (vec![], vec![]),
    };
    if !overland {
        st.held.clear();
    }
    // Under a roof in a room HL's volumes name is indoors, whatever region box it falls in.
    let room = in_castle_room(&current) && shelter.as_deref().is_some_and(|s| s.covered);
    let tags = hold(&mut st.held, current);
    let region = stream.as_deref().and_then(|s| {
        let a = crate::audio::area_at(pos, s);
        a.region.zip(a.kind)
    });
    let indoor = room || crate::weather::camera_indoors(stream.as_deref(), Some(pos), shelter.as_deref());
    let next = AudioArea { tags, scalars, indoor, region, tags_ready: st.loaded.is_some() };
    if *area != next {
        if area.tags != next.tags || area.indoor != next.indoor || area.region != next.region {
            info!("sfx: area {:?} indoor {} tags {:?}", next.region.as_ref().map(|r| r.0.as_str()), next.indoor, next.tags);
        }
        *area = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drive_initialises() {
        use bevy::ecs::system::IntoSystem;
        let mut w = World::new();
        w.init_resource::<Time>();
        w.init_resource::<AudioArea>();
        IntoSystem::into_system(drive).initialize(&mut w);
    }

    /// A room's state holds in a corridor no room volume covers; a new room replaces it.
    #[test]
    fn states_hold_until_set_again() {
        let mut held = Default::default();
        let room = |v: &str| vec![("Location_General".to_owned(), "Hogwarts".to_owned()), ("Location_Hogwarts_Ambience".to_owned(), v.to_owned())];
        assert_eq!(hold(&mut held, room("Gryffindor_ComRm_BigRm"))[1].1, "Gryffindor_ComRm_BigRm");
        let corridor = hold(&mut held, vec![("Location_General".to_owned(), "Hogwarts".to_owned())]);
        assert_eq!(corridor[1].1, "Gryffindor_ComRm_BigRm");
        assert_eq!(hold(&mut held, room("kitchens"))[1].1, "kitchens");
    }

    /// rc86: a castle room HL's volumes name is indoors; its exterior values and other groups are not.
    #[test]
    fn castle_rooms_are_indoors() {
        let t = |g: &str, v: &str| vec![(g.to_owned(), v.to_owned())];
        if std::env::var_os("OPENHL_AUDIO_ROOM_INDOOR").is_none() {
            assert!(in_castle_room(&t("Location_Hogwarts_Ambience", "CentralHall_BigRm")));
        }
        assert!(!in_castle_room(&t("Location_Hogwarts_Ambience", "ClockTower_Exterior")));
        assert!(!in_castle_room(&t("Location", "HW_ClockTower_Courtyard_Area")));
        assert!(!in_castle_room(&[]));
    }

    #[test]
    fn ue_frame_round_trip() {
        let o = [354430.0, -443246.0, -83000.0];
        assert_eq!(to_ue(Vec3::new(1.0, 2.0, 3.0), o), [354530.0, -442946.0, -82800.0]);
    }
}
