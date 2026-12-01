//! Season and snow in the ambience (2026-10-16 audio follow-up).
//!
//! HL has no "snow" ambience bed (no event under `/Game/WWise/Events/**` names snow, blizzard or
//! winter ambience). Winter is a Wwise **state**: the ambience banks' Season switch containers
//! (`ambience_ambientsounds_grassland_akb` & co., 17 banks; group `Season`, values `Fall` /
//! `Winter` / `Spring` / `Summer`, default `Fall`) pick their winter variants from it, as HL's
//! own calendar sets it. So:
//! - the global `Season` state follows the calendar ([`crate::world::seasons::SeasonState`]),
//!   and is `Winter` whenever the replicated weather is [`WeatherKind::Snow`];
//! - while it snows outdoors, HL's own mountain wind (`Amb3D_Wind_Mountain_Play`,
//!   `ambience_worldfxs_wind_akb`, a `WindSpeed`-driven wind bed) plays as the winter wind, at a
//!   level that follows the snow amount; indoors (the weather effects' own shelter test) stays out of it.
//!
//! `OPENHL_SFX_SNOW=0`: no global Season state and no snow wind (the pre-2026-10-16 ambience).

use bevy::prelude::*;
use shared::weather::WeatherKind;

use super::{LoopWant, Sfx, SfxTarget, rules::fnv};
use crate::world::seasons::Season;

pub const WIND_BANK: &str = "ambience_worldfxs_wind_akb";
pub const WINTER_WIND: &str = "Amb3D_Wind_Mountain_Play";

/// `OPENHL_SFX_SNOW=0`: see the module doc.
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_SFX_SNOW").is_ok_and(|v| v.trim() == "0"))
}

/// HL's `Season` state value for the calendar season and the weather.
pub fn season_value(season: Season, weather: Option<WeatherKind>) -> &'static str {
    if weather == Some(WeatherKind::Snow) {
        return "Winter";
    }
    match season {
        Season::Fall => "Fall",
        Season::Winter => "Winter",
        Season::Spring => "Spring",
        Season::Summer => "Summer",
    }
}

/// The winter wind's level for a snow amount (0..1), `None` = silent.
pub fn wind_gain_db(snow: f32) -> Option<f32> {
    (snow > 0.05).then(|| -22.0 + 14.0 * snow.clamp(0.0, 1.0))
}

pub fn weather_bed(
    sfx: Option<Res<Sfx>>,
    weather: Option<Res<crate::weather::Weather>>,
    season: Option<Res<crate::world::seasons::SeasonState>>,
    stream: Option<Res<crate::world::stream::WorldStream>>,
    shelter: Option<Res<crate::render::rainocc::CameraShelter>>,
    cams: Query<&GlobalTransform, With<Camera3d>>,
    mut last_state: Local<Option<&'static str>>,
    mut next_region: Local<f32>,
    mut inside: Local<bool>,
    mut playing: Local<bool>,
    time: Res<Time>,
) {
    let Some(sfx) = sfx else { return };
    if !enabled() {
        return;
    }
    let w = weather.as_deref().map(|w| w.0);
    let value = season_value(season.as_deref().map_or(Season::Fall, |s| s.season), w.map(|w| w.kind));
    if *last_state != Some(value) {
        *last_state = Some(value);
        sfx.set_global_state(fnv("Season"), fnv(value));
        info!("sfx: Wwise state Season = {value}");
    }
    let Some(pos) = cams.iter().next().map(GlobalTransform::translation) else { return };
    // Indoors or not, 4 Hz: the weather effects' own test (`weather::camera_indoors`: interior
    // regions plus the rain-occlusion shelter), so the wind stops where the snow does.
    let now = time.elapsed_secs();
    if now >= *next_region {
        *next_region = now + 0.25;
        *inside = crate::weather::camera_indoors(stream.as_deref(), Some(pos), shelter.as_deref());
    }
    let snowing = w.filter(|w| w.kind == WeatherKind::Snow || w.snow > 0.05);
    let want = snowing
        .filter(|_| !*inside)
        .and_then(|w| wind_gain_db(if w.kind == WeatherKind::Snow { w.snow.max(0.6) } else { w.snow }))
        .map(|gain_db| LoopWant { bank: WIND_BANK, target: SfxTarget::Id(fnv(WINTER_WIND)), gain_db, pos });
    if want.is_some() != *playing {
        *playing = want.is_some();
        info!("sfx: winter wind {} ({WIND_BANK} event {})", if *playing { "on" } else { "off" }, fnv(WINTER_WIND));
    }
    // rc84: its own loop key. It shared "weather" with the rain bed (`weather::update_audio`), so
    // this system's `None` every frame it didn't snow stopped HL's `Amb_2D_Rain` right after it
    // started: rain was never heard outdoors.
    super::set_loop(&sfx, WINTER_WIND_KEY, want);
}

/// The winter wind's loop key (distinct from the rain bed's).
pub const WINTER_WIND_KEY: &str = "winter_wind";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snow_is_winter_and_winds_up_with_the_snow() {
        assert_eq!(season_value(Season::Spring, Some(WeatherKind::Snow)), "Winter");
        assert_eq!(season_value(Season::Summer, Some(WeatherKind::Clear)), "Summer");
        assert_eq!(season_value(Season::Fall, None), "Fall");
        // HL's Season switch values hash to what the ambience banks key on.
        assert_eq!(fnv("Fall"), 2512384458);
        assert_eq!(fnv("Winter"), 2965343494);
        assert_eq!(wind_gain_db(0.0), None);
        assert!(wind_gain_db(1.0).unwrap() > wind_gain_db(0.3).unwrap());
    }

    #[test]
    fn weather_bed_initialises() {
        use bevy::ecs::system::IntoSystem;
        let mut w = World::new();
        w.init_resource::<Time>();
        let mut s = IntoSystem::into_system(weather_bed);
        s.initialize(&mut w);
    }
}
