//! Altitude haze: HL's `MountViewDistanceLimiter` (docs/research/flight-rendering.md §1.1 row 3,
//! WP-FL4).
//!
//! HL (`Overland_Global_Tech`, `CameraHeightWithCullingRenderSettingsComponent`): while the player
//! flies (`BroomFlight.MountViewDistanceLimiter`), a distance fog ramps in with the camera's height,
//! from `StartEffectHeightMeters` 85 to `FullEffectHeightMeters` 200. It blends the scene toward the
//! sky (`MI_PP_DistanceFogSky`, `SkyBlendPercent` 100) by `FullDistance` 500 m, at most
//! `MaxFogOnOffValue` 0.3. The on/off value moves at `FogOnOffInterpSpeed` 0.25 a second. HL does
//! not draw more at altitude; it hazes the far ground so the LOD1 proxies and impostors read as
//! atmosphere.
//!
//! Here the blend lives in the vendored atmosphere's sky/aerial composite (`render_sky.wgsl`,
//! `AtmosphereSettings::altitude_fog`): each scene pixel moves toward the sky-view LUT colour of its
//! own direction. The height is the camera's height above the landscape under it (the last known
//! ground height when no terrain component is loaded there). `OPENHL_ALTITUDE_FOG=0` turns it off.

use bevy::{pbr::AtmosphereSettings, prelude::*};
use shared::flight::{Flight, MoveMode};

use crate::camera::LocalPlayer;

/// HL `StartEffectHeightMeters` / `FullEffectHeightMeters`.
const START_M: f32 = 85.0;
const FULL_M: f32 = 200.0;
/// HL `DistanceFogData.FullDistance` (m).
const FULL_DISTANCE_M: f32 = 500.0;
/// HL `MaxFogOnOffValue` and `FogOnOffInterpSpeed` (per second).
const MAX_ON: f32 = 0.3;
const ON_SPEED: f32 = 0.25;

fn enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_ALTITUDE_FOG").map_or(true, |v| v != "0"))
}

#[derive(Default)]
pub(super) struct AltFog {
    /// The eased on/off value (0..MAX_ON).
    on: f32,
    /// Last known landscape height under the camera.
    ground: Option<f32>,
    logged_on: bool,
}

/// The height weight: 0 at or below 85 m, 1 at 200 m and above.
fn height_weight(h: f32) -> f32 {
    ((h - START_M) / (FULL_M - START_M)).clamp(0.0, 1.0)
}

/// Moves `v` toward `target` at `speed` per second (UE `FInterpConstantTo`).
fn interp_constant(v: f32, target: f32, dt: f32, speed: f32) -> f32 {
    let step = speed * dt;
    if v < target { (v + step).min(target) } else { (v - step).max(target) }
}

pub(super) fn update(
    time: Res<Time<Real>>,
    look: Res<super::HlLook>,
    terrains: Option<Res<crate::terrain::Terrains>>,
    players: Query<&Flight, With<LocalPlayer>>,
    mut cams: Query<(&Camera, &GlobalTransform, &mut AtmosphereSettings), With<Camera3d>>,
    mut st: Local<AltFog>,
) {
    let Some((_, cam_tf, mut settings)) = cams.iter_mut().find(|(c, _, _)| c.is_active) else { return };
    let flying = players.iter().next().is_some_and(|f| matches!(f.mode, MoveMode::Broom | MoveMode::MountFly));
    let cam = cam_tf.translation();
    if let Some(g) = terrains.as_ref().and_then(|t| t.height_at(cam)) {
        st.ground = Some(g);
    }
    let target = if enabled() && flying { MAX_ON } else { 0.0 };
    st.on = interp_constant(st.on, target, time.delta_secs().min(0.25), ON_SPEED);
    let h = st.ground.map_or(0.0, |g| cam.y - g);
    let fog = st.on * height_weight(h);
    // Atmosphere units = world metres × the aerial perspective scale (`sky::HlLook::aerial_scale`).
    let distance = FULL_DISTANCE_M * look.aerial_scale();
    if settings.altitude_fog != fog || settings.altitude_fog_distance != distance {
        settings.altitude_fog = fog;
        settings.altitude_fog_distance = distance;
    }
    let on = fog > 0.01;
    if on != st.logged_on {
        st.logged_on = on;
        info!("render: altitude haze {} (camera {:.0} m above ground)", if on { "on" } else { "off" }, h);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hl_ramp() {
        assert_eq!(height_weight(50.0), 0.0);
        assert_eq!(height_weight(85.0), 0.0);
        assert!((height_weight(142.5) - 0.5).abs() < 1e-6);
        assert_eq!(height_weight(250.0), 1.0);
        // 0 -> 0.3 at 0.25/s: 1.2 s.
        let mut v = 0.0;
        for _ in 0..12 {
            v = interp_constant(v, MAX_ON, 0.1, ON_SPEED);
        }
        assert!((v - MAX_ON).abs() < 1e-5);
    }
}
