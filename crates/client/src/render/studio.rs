//! rc85: the character creator's studio look (scratch notes rc84-creator-lighting.md).
//!
//! The studio sits at y 3000 inside an unlit backdrop, but the world camera kept the world's eye:
//! the auto exposure metered the dark backdrop and lifted the character, and the world's sun / moon
//! and sky light added to the studio's own key and fill, so the character changed with the hour.
//! While [`StudioLook`] exists (the launcher inserts it with the studio and removes it with it), the
//! studio is its own room: a fixed exposure ([`studio_exposure`] stops on the camera's EV100), no sun,
//! moon or sky light on the camera, and the studio's own key / fill / rim (launcher `enter_creator`).
//! `OPENHL_STUDIO_LOOK=0`: the world's eye and light as before; `OPENHL_STUDIO_EXPOSURE=<stops>`.

use bevy::prelude::*;

/// Present while the creator studio is on screen.
#[derive(Resource, Default, Clone, Copy, Debug)]
pub struct StudioLook;

/// `OPENHL_STUDIO_LOOK=0` turns the studio look off (read once).
pub fn enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| shared::social::env_on("OPENHL_STUDIO_LOOK"))
}

/// The studio's fixed exposure in stops on the camera's EV100 (Bevy's `exposure`: the key's 6000 lx
/// on a 0.35-albedo robe pre-exposes at ~0.5; -0.8 stops puts it near 0.3, a lit mid tone; the
/// world's eye had it at +0.8..+2.2, washing the robes out).
pub const STUDIO_EXPOSURE: f32 = -0.8;

/// The eye (stops) the unlit backdrop was tuned under (rc84: the world's auto exposure in the studio).
const BACKDROP_TUNED_STOPS: f32 = 2.2;

/// The unlit backdrop's colour gain under the fixed eye, so the surround keeps its rc84 look.
pub fn backdrop_gain() -> f32 {
    if enabled() { (BACKDROP_TUNED_STOPS - studio_exposure()).exp2() } else { 1.0 }
}

pub fn studio_exposure() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_STUDIO_EXPOSURE").ok().and_then(|v| v.trim().parse::<f32>().ok()).filter(|v| v.is_finite()).unwrap_or(STUDIO_EXPOSURE))
}

/// The auto-exposure histogram range that pins the eye at `stops`: every pixel lands at or past the
/// range's top or below it, so the meter reads the range's start and a flat curve gives `-start`.
pub fn pinned_range(stops: f32) -> std::ops::RangeInclusive<f32> {
    -stops..=-stops + 0.01
}

/// Whether the studio look applies now.
pub fn active(studio: Option<&StudioLook>) -> bool {
    studio.is_some() && enabled()
}

/// The world's sun and moon go dark for the studio (daynight `drive_lights` rewrites them every
/// frame, so they come back on their own), and the camera's sky light is parked and restored.
#[allow(clippy::type_complexity)]
pub fn studio_lights(
    studio: Option<Res<StudioLook>>,
    mut suns: Query<&mut DirectionalLight, Or<(With<crate::world::LevelSun>, With<crate::daynight::MoonLight>)>>,
    mut cams: Query<(Entity, &mut bevy::light::EnvironmentMapLight), With<Camera3d>>,
    mut kept: Local<std::collections::HashMap<Entity, f32>>,
) {
    let on = active(studio.as_deref());
    if on {
        for mut l in &mut suns {
            if l.illuminance != 0.0 {
                l.illuminance = 0.0;
            }
        }
    }
    for (e, mut env) in &mut cams {
        if on {
            if env.intensity != 0.0 {
                kept.entry(e).or_insert(env.intensity);
                env.intensity = 0.0;
            }
        } else if let Some(i) = kept.remove(&e) {
            env.intensity = i;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_range_reads_back_the_stops() {
        let r = pinned_range(-1.3);
        assert!((-r.start() - -1.3).abs() < 1e-6 && r.end() > r.start());
    }

    /// The studio parks the sun and the camera's sky light and gives the sky light back after.
    #[test]
    fn studio_lights_initialise_in_world_and_restore() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_systems(Update, studio_lights);
        let sun = app.world_mut().spawn((crate::world::LevelSun, DirectionalLight { illuminance: 7000.0, ..default() })).id();
        let cam = app.world_mut().spawn((Camera3d::default(), bevy::light::EnvironmentMapLight { intensity: 2.0, ..default() })).id();
        app.insert_resource(StudioLook);
        app.update();
        assert_eq!(app.world().get::<DirectionalLight>(sun).unwrap().illuminance, 0.0);
        assert_eq!(app.world().get::<bevy::light::EnvironmentMapLight>(cam).unwrap().intensity, 0.0);
        app.world_mut().remove_resource::<StudioLook>();
        app.update();
        assert_eq!(app.world().get::<bevy::light::EnvironmentMapLight>(cam).unwrap().intensity, 2.0);
    }
}
