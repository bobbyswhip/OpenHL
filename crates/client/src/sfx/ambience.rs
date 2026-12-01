//! Ambience beds (docs/design/sfx.md item 2; rc84 rework): HL's own 2D bed for the place the
//! listener is in, played the way HL's Wwise plays it ([`super::beds`]):
//!
//! - **which bed**: `assets/sfx/ambience.ron` maps the world region (glob on its key, then its
//!   kind) to an HL bed event. The castle plays HL's castle bed
//!   (`Amb_2D_Hogwarts_Lerp_Location_Loop_Start`, which `SUB_Audio_Hogwarts`' level script posts
//!   on the player), Hogsmeade its village / shop beds, the Overland HL's global bed; a separate
//!   world (dungeon) the bed its own level script starts, or none.
//! - **its states**: the Wwise states HL's level volumes set around the listener
//!   ([`super::areastate`]: `Location_General`, the castle room, ...), the global `TimeOfDay`
//!   (Day / Night; HL's beds are silent at its default `Off`), and for any of the bed's switch
//!   groups no volume set, the value named after the world region (`hwi_kitchens_int` ->
//!   `kitchens`, `hw_clocktower` -> `clocktower_Exterior`) when the bank has that package — HL's
//!   castle room values are those names.
//! - **its RTPCs**: `Indoor` (100 indoors: the castle's room tones fade in and its open-air layer
//!   fades out, as HL's curves say) and `RainIntensity`.
//!
//! Before rc84 the castle kinds were listed with no bed and the loop played one layer at a fixed
//! level: the castle was silent but for the placed emitters, and the Overland bed had no rain or
//! indoor response. `OPENHL_SFX_BEDS=0` restores the single-layer loop.

use bevy::prelude::*;

use super::{Sfx, beds, rules::fnv};

#[derive(serde::Deserialize, Debug, Default, Clone)]
pub struct Bed {
    #[serde(default)]
    pub day: Option<String>,
    /// Falls back to day when absent.
    #[serde(default)]
    pub night: Option<String>,
}

#[derive(serde::Deserialize, Debug, Default, Clone)]
pub struct RegionBed {
    /// Glob on the world region key (`*` wildcards, case-insensitive).
    pub region: String,
    #[serde(default)]
    pub day: Option<String>,
    /// Falls back to day when absent.
    #[serde(default)]
    pub night: Option<String>,
}

#[derive(serde::Deserialize, Debug, Default)]
pub struct AmbienceRules {
    /// Region-key globs, first match wins (before `by_kind`).
    #[serde(default)]
    pub by_region: Vec<RegionBed>,
    /// `region_kind` -> HL ambience event paths (`/Game/WWise/Events/...`). A listed kind with no
    /// event is silent.
    pub by_kind: std::collections::HashMap<String, Bed>,
    pub default: Option<String>,
}

impl AmbienceRules {
    pub fn load() -> AmbienceRules {
        let candidates = [std::path::PathBuf::from("assets/sfx/ambience.ron"), std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("assets/sfx/ambience.ron"))).unwrap_or_default()];
        for p in candidates {
            if let Ok(s) = std::fs::read_to_string(&p) {
                match ron::from_str(&s) {
                    Ok(r) => return r,
                    Err(e) => warn!("sfx: ambience.ron: {e}"),
                }
            }
        }
        AmbienceRules::default()
    }

    fn pick(b: &Bed, night: bool) -> Option<&str> {
        if night { b.night.as_deref().or(b.day.as_deref()) } else { b.day.as_deref() }
    }

    /// The bed event for a region (key, kind) at a time of day.
    pub fn event_for<'a>(&'a self, region: Option<&str>, kind: &str, night: bool) -> Option<&'a str> {
        if let Some(key) = region
            && let Some(r) = self.by_region.iter().find(|r| crate::audio::rules::glob(&r.region, key))
        {
            return if night { r.night.as_deref().or(r.day.as_deref()) } else { r.day.as_deref() };
        }
        if let Some(b) = self.by_kind.get(kind) {
            return Self::pick(b, night);
        }
        self.default.as_deref()
    }
}

#[derive(Resource)]
pub struct Rules(AmbienceRules);

/// HL's `Indoor` game parameter and the rain one the beds' curves read.
pub const RTPC_INDOOR: &str = "Indoor";
pub const RTPC_RAIN: &str = "RainIntensity";

/// The beds' level under the SFX bus (dB; `OPENHL_AMBIENCE_DB` overrides). HL's layers carry
/// their own authored volumes (-1..-23 dB) on top.
/// `OPENHL_MENU_AMBIENCE=1`: the world's ambience bed and placed emitters play behind the launcher
/// and loading screen again (rc91). Off: silent until the player is in game (rc92: the menu's
/// clock-tower view flipped between two regions and started / stopped HL's open-air gust layer
/// every few seconds for the whole menu).
pub fn menu_ambience() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("OPENHL_MENU_AMBIENCE").is_ok_and(|v| v.trim() == "1"))
}

/// Whether world ambience is held back for the menu ([`menu_ambience`]).
pub fn in_menu(menu: Option<&crate::audio::MusicMenu>) -> bool {
    !menu_ambience() && menu.is_some_and(|m| m.0)
}

pub fn bed_db() -> f32 {
    static DB: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *DB.get_or_init(|| std::env::var("OPENHL_AMBIENCE_DB").ok().and_then(|v| v.parse().ok()).unwrap_or(-4.0))
}

/// Candidate state values named after a world region key: HL's castle room values are the
/// region's base name (`hwi_kitchens_int` -> `kitchens`) or, for an exterior wing, the base name
/// with `_Exterior` (`hw_clocktower` -> `clocktower_Exterior`).
pub fn region_values(key: &str) -> Vec<String> {
    let k = key.split('@').next().unwrap_or(key).to_ascii_lowercase();
    let base = k.trim_start_matches("hwi_").trim_start_matches("hw_").trim_start_matches("hm_");
    let base = base.strip_suffix("_int").or_else(|| base.strip_suffix("_master")).unwrap_or(base);
    vec![base.to_owned(), format!("{base}_exterior"), format!("{base}_interior")]
}

/// The Wwise states for a bed: the area's tags, then for every switch group of the bank that no
/// tag or global state sets, the first region-named value the bank has a package for.
pub fn bed_states(bank: &hlassets::wwise::Bank, tags: &[(String, String)], region: Option<&str>, globals: &[u32]) -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> = tags.iter().map(|(g, v)| (fnv(g), fnv(v))).collect();
    let Some(key) = region else { return out };
    let values: Vec<u32> = region_values(key).iter().map(|v| fnv(v)).collect();
    let mut groups: Vec<u32> = bank
        .objects
        .values()
        .filter_map(|o| match o {
            hlassets::wwise::Obj::SwitchContainer(s) => Some(s.group_id),
            _ => None,
        })
        .collect();
    groups.sort_unstable();
    groups.dedup();
    for g in groups {
        if out.iter().any(|(k, _)| *k == g) || globals.contains(&g) {
            continue;
        }
        if let Some(v) = values.iter().find(|v| beds::has_value(bank, g, **v)) {
            out.push((g, *v));
        }
    }
    out
}

/// What the last bed decision was made from (event, region, night, world, indoor, world beds known).
type LastBed = (Option<String>, Option<String>, bool, Option<String>, bool, bool);

pub fn ambience(
    mut commands: Commands,
    rules: Option<Res<Rules>>,
    sfx: Option<Res<Sfx>>,
    area: Option<Res<super::areastate::AudioArea>>,
    daynight: Option<Res<crate::daynight::DayNight>>,
    weather: Option<Res<crate::weather::Weather>>,
    cams: Query<&GlobalTransform, With<Camera3d>>,
    world: Option<Res<crate::dungeons::travel::CurrentWorld>>,
    menu: Option<Res<crate::audio::MusicMenu>>,
    mut last: Local<Option<LastBed>>,
    mut tod: Local<Option<bool>>,
    mut warned: Local<std::collections::HashSet<String>>,
    mut resolved: Local<std::collections::HashMap<String, Option<super::emitters::Resolved>>>,
) {
    let Some(sfx) = sfx else { return };
    let rules = match rules {
        Some(r) => r,
        None => {
            commands.insert_resource(Rules(AmbienceRules::load()));
            return;
        }
    };
    let Some(area) = area else { return };
    // The launcher / loading screen: HL's front end plays its menu music and no world ambience
    // (the castle bed is posted by SUB_Audio_Hogwarts' level script, in game).
    if in_menu(menu.as_deref()) {
        if last.take().is_some() {
            info!("sfx: ambience off in the menu");
        }
        beds::set_bed(&sfx, "ambience", None);
        super::set_loop(&sfx, "ambience", None);
        return;
    }
    let pos = cams.iter().next().map(GlobalTransform::translation).unwrap_or(Vec3::ZERO);
    let night = daynight.as_deref().filter(|_| crate::daynight::enabled()).is_some_and(|d| d.night);
    // HL's global TimeOfDay switch (Day / Night): the castle and Hogsmeade beds key on it.
    if *tod != Some(night) {
        *tod = Some(night);
        sfx.set_global_state(fnv("TimeOfDay"), fnv(if night { "Night" } else { "Day" }));
    }
    let (region, kind) = match &area.region {
        Some((k, kind)) => (Some(k.clone()), kind.clone()),
        None => (None, "overland".to_owned()),
    };
    let dungeon = match world.as_deref() {
        Some(crate::dungeons::travel::CurrentWorld::Dungeon(k)) if super::emitters::world_emitters_enabled() => Some(k.clone()),
        _ => None,
    };
    let rain = weather.as_deref().map_or(0.0, |w| crate::weather::liquid_rain(&w.0));
    // A separate world plays the bed its own level script starts (HL: `Amb_2D_Azkaban_Loop`,
    // `Amb_2D_Dungeon_Loop_Start`, ...), or none: never the Overland's wind in a cave.
    // Interior region boxes are loose (a Hogsmeade shop's box takes in the street outside it): out
    // in the open, an interior kind plays its outdoor bed.
    let (bed_region, bed_kind) = match kind.as_str() {
        "town_interior" if !area.indoor => (None, "town"),
        "overland_interior" if !area.indoor => (None, "overland_tile"),
        k => (region.as_deref(), k),
    };
    let event = match &dungeon {
        Some(k) => dungeon_bed(k, |e| super::emitters::resolve_now(&sfx, e).flatten().is_some()),
        None => rules.0.event_for(bed_region, bed_kind, night),
    };
    let indoor = area.indoor || dungeon.is_some();
    let key = (event.map(str::to_owned), region.clone(), night, dungeon.clone(), indoor, super::emitters::world_beds_known());
    let changed = last.as_ref() != Some(&key);
    if changed {
        info!("sfx: ambience region {region:?} ({kind}) night={night} indoor={indoor} world {dungeon:?} -> bed {event:?}");
        *last = Some(key);
    }
    let Some(event) = event else {
        beds::set_bed(&sfx, "ambience", None);
        super::set_loop(&sfx, "ambience", None);
        return;
    };
    let r = match resolved.get(event) {
        Some(r) => *r,
        None => {
            // rc93: candidate banks parse off the main thread; the bed waits for them.
            let Some(r) = super::emitters::resolve_now(&sfx, event) else { return };
            resolved.insert(event.to_owned(), r);
            r
        }
    };
    let Some(r) = r else {
        if warned.insert(event.to_owned()) {
            warn!("sfx: ambience bed {event} has no bank in the install");
        }
        beds::set_bed(&sfx, "ambience", None);
        super::set_loop(&sfx, "ambience", None);
        return;
    };
    if !beds::enabled() {
        super::set_loop(&sfx, "ambience", Some(super::LoopWant { bank: r.bank, target: super::SfxTarget::Id(r.id), gain_db: -14.0, pos }));
        return;
    }
    // rc93: the bank parses off the main thread; the bed starts on a later tick.
    let Some(loaded) = sfx.bank_now(r.bank) else { return };
    let globals = [fnv("TimeOfDay"), fnv("Season")];
    let states = bed_states(&loaded.bank, &area.tags, region.as_deref(), &globals);
    if changed {
        info!("sfx: ambience states {states:?}");
    }
    let mut rtpcs = vec![(fnv(RTPC_INDOOR), if indoor { 100.0 } else { 0.0 }), (fnv(RTPC_RAIN), (rain * 100.0).clamp(0.0, 100.0))];
    rtpcs.extend(area.scalars.iter().map(|(n, v)| (fnv(n), *v)));
    beds::set_bed(&sfx, "ambience", Some(beds::BedWant { bank: r.bank, event: r.id, states, rtpcs, gain_db: bed_db() }));
}

/// The bed of separate world `key`: the first of its HL 2D beds that resolves to a bank
/// (`resolves`), else none.
fn dungeon_bed(key: &str, resolves: impl Fn(&str) -> bool) -> Option<&'static str> {
    super::emitters::world_beds(key).iter().map(String::as_str).find(|e| resolves(e))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A world with no known bed is silent, never the Overland default.
    #[test]
    fn unknown_dungeon_has_no_bed() {
        assert_eq!(dungeon_bed("No_Such_World", |_| true), None);
    }

    #[test]
    fn ambience_initialises() {
        use bevy::ecs::system::IntoSystem;
        let mut world = World::new();
        IntoSystem::into_system(ambience).initialize(&mut world);
    }

    /// rc92: no world ambience behind the launcher; in game (or with no menu resource, the render
    /// tool) it plays.
    #[test]
    fn menu_holds_world_ambience() {
        use crate::audio::MusicMenu;
        assert_eq!(in_menu(Some(&MusicMenu(true))), !menu_ambience());
        assert!(!in_menu(Some(&MusicMenu(false))));
        assert!(!in_menu(None));
    }

    /// The menu path fades the bed out and stops (an initialised, run system in the launcher).
    #[test]
    fn ambience_runs_in_the_menu() {
        let mut app = App::new();
        app.insert_resource(crate::audio::MusicMenu(true)).init_resource::<super::super::areastate::AudioArea>().add_systems(Update, ambience);
        app.update();
        app.update();
    }

    /// The shipped file parses; the castle (wings and interiors) plays HL's castle bed, Hogsmeade
    /// its beds, the Overland HL's global bed.
    #[test]
    fn shipped_beds_parse() {
        let r: AmbienceRules = ron::from_str(include_str!("../../../../assets/sfx/ambience.ron")).expect("ambience.ron parses");
        let castle = |k: &str, kind: &str| r.event_for(Some(k), kind, false).unwrap_or_default().to_owned();
        assert!(castle("hwi_gryffindorcommonroom_int", "interior").ends_with("Amb_2D_Hogwarts_Lerp_Location_Loop_Start"));
        assert!(castle("hw_quadcourtyard", "castle_wing").ends_with("Amb_2D_Hogwarts_Lerp_Location_Loop_Start"));
        assert!(castle("hwi_greathall_int", "interior").ends_with("Amb_2D_Hogwarts_Lerp_Location_Loop_Start"));
        assert!(r.event_for(Some("hm_stream_sub_plaza_a"), "town", true).is_some_and(|e| e.contains("Hogsmeade")));
        assert!(r.event_for(Some("hm_streamthreebroomsticksint"), "town_interior", false).is_some_and(|e| e.ends_with("ThreeBroomsticks_Play")));
        assert!(r.event_for(Some("ol_hn_az"), "overland_tile", false).is_some_and(|e| e.ends_with("Amb2D_Overland_Global_Play")));
    }

    /// HL's castle room values are the region names.
    #[test]
    fn room_values_from_region_keys() {
        assert_eq!(region_values("hwi_kitchens_int")[0], "kitchens");
        assert_eq!(region_values("hw_clocktower")[1], "clocktower_exterior");
        assert_eq!(region_values("hw_dadatower_master@winter")[1], "dadatower_exterior");
        assert_eq!(fnv("kitchens"), 127237690);
        assert_eq!(fnv("ClockTower_Exterior"), 2406847849);
        assert_eq!(fnv(RTPC_INDOOR), 340398852);
    }
}
