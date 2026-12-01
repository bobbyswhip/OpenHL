//! HL's exponential height fog in its own colour, outdoors (per-area atmosphere).
//!
//! HL's Overland height fog has black inscattering colours: its colour comes from the sky
//! atmosphere (`Sky.ArtDirection.HeightFogContribution` 1), which our atmosphere medium draws as
//! its sun-lit height-fog term (render/sky.rs). Some areas take the fog's colour off the sky: the
//! Forbidden Forest's `BlendableGlobalLightingVolume_ForbiddenForest` (`HN_Regional_Lighting`,
//! priority 10 000, 50 m blend) sets `HeightFogContribution` 0, `FogInscatteringColor`
//! (0.12, 0.15, 0.16), density 0.015 with falloff 0.01 (an almost height-less layer), so the
//! woods fade into a dark teal murk. That share of the fog ([`OwnFog::share`]) is drawn here as
//! the camera's `DistanceFog` (the medium keeps its density: near the camera it stands in for HL's
//! sky-lit volumetric fog, which replaces the exponential fog within `VolumetricFogDistance`):
//! - colour = HL's inscattering radiance × `EXPOSURE_GAIN` × the camera's exposure (Bevy mixes
//!   the fog colour into the already exposed scene colour, the lit surfaces carry the exposure);
//! - exponential falloff with UE's extinction at the camera height (UE integrates the height fog
//!   with `exp2`, hence the ln 2 in [`OwnFog::extinction_m`]); alpha = share × `FogMaxOpacity`;
//! - no directional in-scattering (HL's `DirectionalInscatteringColor` is zero there).
//!
//! It blends with the volumes by camera position like UE (the volume's weight moves the share,
//! colour and density). Indoors (area context Interior / DeepInterior, the test `render::volfog`
//! takes over on; see [`fog_owned_indoors`]) the interior volumetric fog box owns the fog, and while the camera is underwater the water's own
//! `DistanceFog` (`water::apply_underwater`, [`crate::water::UnderwaterFog`]) wins.
//! `OPENHL_AREA_HEIGHT_FOG=0` = off.
//!
//! RC45 night pass (the Forbidden Forest's flat teal-blue wash at night): UE never draws the
//! analytic exponential fog inside the froxel grid's reach. `HeightFogCommon.ush` `CalculateHeightFog`
//! passes `ExcludeDistance = View.VolumetricFogMaxDistance / cos(view angle)` to
//! `GetExponentialHeightFog`, which starts the line integral there; within `VolumetricFogDistance`
//! (HL 500 m) the volumetric fog alone draws the murk, lit by the scene's lights and sky
//! (`WLightScatteringCS`: past `VolumetricFogHeightFogColorationBlend{Start,Full}Distance` its colour
//! is the inscattering tint at the *lit* fog's luminance, dark under the moon). Our `DistanceFog` laid
//! HL's constant inscattering radiance (0.12) from the camera out: under the +12-stop night exposure
//! a constant teal veil over the whole forest. Where the froxel box runs on the camera and HL's
//! volumetric fog is on, the own-colour fog now starts at the box's reach ([`exclude_distance`]):
//! Bevy's `DistanceFog` has no exponential start distance, so the start is a linear ramp over
//! `2 / extinction` (where UE's `1 − 2^(−…)` reaches ~86 %) ([`excluded_falloff`]).
//! `OPENHL_OWN_FOG_EXCLUDE=0` = from the camera out, as RC44/RC45.
//!
//! RC35 (owner: "the terrain disappeared" at the Forbidden Forest edge, RC34 log 22:37:46-22:38:04;
//! `scratch/research/terrain-vanish.md`): a camera's `DistanceFog` is part of Bevy's mesh pipeline
//! *view key* (`MeshPipelineKey::DISTANCE_FOG`). Inserting it on entering the forest's fog area
//! (and removing it on leaving, going indoors, or the water taking over) re-specialized every mesh
//! of the main view, terrain included; nothing draws until its new pipeline compiles, which on a
//! cold driver cache took 4-6 s per pipeline (the terrain's was still `creating` 8 s later). The
//! world camera now always carries a `DistanceFog` ([`stable_key`]): when there is nothing to draw
//! it is [`clear_fog`] (alpha 0, density 0: `fog.wgsl` mixes by 0, a no-op), so the view key never
//! changes. `OPENHL_FOG_KEY_STABLE=0` = the old insert / remove.

use bevy::{
    camera::Exposure,
    pbr::{DistanceFog, FogFalloff},
    prelude::*,
};

use super::areafog::{AreaLighting, OwnFog};

/// Marks the `DistanceFog` this module put on a camera (it never touches anyone else's).
#[derive(Component)]
pub struct AreaHeightFog;

pub fn enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_AREA_HEIGHT_FOG").map_or(true, |v| v != "0" && !v.eq_ignore_ascii_case("off")))
}

/// `OPENHL_FOG_KEY_STABLE=0`: insert / remove the camera's `DistanceFog` as the fog comes and goes
/// (pre-RC35; every change re-specializes the whole main view, see the module doc).
pub fn stable_key() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_FOG_KEY_STABLE").map_or(true, |v| v != "0" && !v.eq_ignore_ascii_case("off")))
}

/// A `DistanceFog` that draws nothing (alpha 0 and density 0) but keeps `DISTANCE_FOG` in the
/// camera's pipeline key.
pub fn clear_fog() -> DistanceFog {
    DistanceFog {
        color: Color::linear_rgba(0.0, 0.0, 0.0, 0.0),
        directional_light_color: Color::NONE,
        directional_light_exponent: 8.0,
        falloff: FogFalloff::Exponential { density: 0.0 },
    }
}

/// The `DistanceFog` the world camera should carry: the fog to draw, else (with `stable`) the
/// [`clear_fog`] placeholder, else none.
fn target(draw: Option<DistanceFog>, stable: bool) -> Option<DistanceFog> {
    draw.or_else(|| stable.then(clear_fog))
}

/// The camera's distance fog for HL's own-colour height fog (`exposure` = the camera's
/// `Exposure::exposure()`); `None` when there is nothing to draw.
pub fn distance_fog(o: &OwnFog, exposure: f32) -> Option<DistanceFog> {
    distance_fog_from(o, exposure, None)
}

/// `OPENHL_OWN_FOG_EXCLUDE=0`: the own-colour fog starts at the camera even where the froxel fog
/// covers the near range (RC44/RC45).
pub fn exclude_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_OWN_FOG_EXCLUDE").is_ok_and(|v| v.trim() == "0" || v.trim().eq_ignore_ascii_case("off")))
}

/// UE's `ExcludeDistance` (m) for the analytic fog: the froxel grid's reach (`VolumetricFogDistance`)
/// when HL's volumetric fog is on and the camera renders it (`froxel_on`), else none.
pub fn exclude_distance(vol: Option<&super::areafog::VolFogTerms>, froxel_on: bool, enabled: bool) -> Option<f32> {
    let v = vol?;
    (enabled && froxel_on && v.on && v.distance_m > 0.0).then_some(v.distance_m)
}

/// The analytic fog starting at `start_m` with extinction `ext` (/m): UE integrates from the exclusion
/// distance, `1 − exp(−ext (d − start))`; Bevy's only fog with a start is linear, so the ramp runs
/// over `2 / ext` (where the exponential reaches ~86 %).
pub fn excluded_falloff(start_m: f32, ext: f32) -> FogFalloff {
    FogFalloff::Linear { start: start_m, end: start_m + 2.0 / ext.max(1e-6) }
}

/// terrainfog pass (owner, RC45b at the forest edge: "what you're missing is fog"): the RC45
/// exclusion took the forest's near fog away by day too. Within the froxel reach HL draws the murk
/// with its volumetric fog, lit by the sky light (`SkyLight.VolumetricScatteringIntensity`, UE
/// default 1, not overridden by any FF volume) and coloured, past the coloration distances, by the
/// inscattering tint at the lit fog's luminance (`WLightScatteringCS`). Our froxel box carries no
/// sky term (`VolumetricFog::ambient_intensity` 0; areafog `PENDING`), so by day nothing drew the
/// forest's grey-teal depth haze inside 500 m. By day the own-colour fog now starts at the camera
/// again in HL's tint at the sky-lit luminance ([`lit_luminance`]); as the sky dims below the
/// constant inscattering radiance (dusk) it slides back to the RC45 exclusion, so the night keeps
/// HL's dark near range. `OPENHL_OWN_FOG_DAY=0` = the RC45 exclusion at every hour.
pub fn day_near_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_OWN_FOG_DAY").is_ok_and(|v| v.trim() == "0" || v.trim().eq_ignore_ascii_case("off")))
}

/// `OPENHL_OWN_FOG_DAY_LUM=<x>` (default 1): scales the sky-lit luminance of the day near fog
/// (UE's `SkyLight.VolumetricScatteringIntensity` stand-in).
pub fn day_lum_scale() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_OWN_FOG_DAY_LUM").ok().and_then(|v| v.trim().parse::<f32>().ok()).filter(|v| v.is_finite()).map_or(1.0, |v| v.max(0.0)))
}

/// The sky-lit fog's luminance (UE cd/m²): a uniform sky of horizontal illuminance `e_sky` (UE lux)
/// has radiance `e_sky / π`, which is what UE's SH sky light hands an isotropic froxel; `sky_k` =
/// the weather's and the area's sky-light ratios × [`day_lum_scale`].
pub fn lit_luminance(e_sky: f32, sky_k: f32) -> f32 {
    (e_sky.max(0.0) / std::f32::consts::PI) * sky_k.max(0.0)
}

/// Rec. 709 luminance.
fn lum(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

/// How far the day near fog has taken over (0 = the RC45 night exclusion, 1 = from the camera at
/// the sky-lit luminance): 0 while the lit luminance is at or below the constant inscattering
/// radiance `l_const`, 1 from 16× it (four stops: civil twilight to day).
pub fn day_weight(l_lit: f32, l_const: f32) -> f32 {
    if l_lit <= 0.0 || l_const <= 0.0 {
        return if l_lit > 0.0 && l_const <= 0.0 { 1.0 } else { 0.0 };
    }
    ((l_lit / l_const).log2() / 4.0).clamp(0.0, 1.0)
}

/// The own-colour fog for the time of day: [`distance_fog_from`] at night (`w` 0), from the camera
/// in HL's tint at the sky-lit luminance `l_lit` by day (`w` 1), sliding in between (the start
/// distance and the luminance both follow [`day_weight`]).
pub fn distance_fog_lit(o: &OwnFog, exposure: f32, exclude_m: Option<f32>, l_lit: f32) -> Option<DistanceFog> {
    let l_c = lum(o.colour);
    let w = day_weight(l_lit, l_c);
    if w <= 0.0 {
        return distance_fog_from(o, exposure, exclude_m);
    }
    let target = l_c + (l_lit.max(l_c) - l_c) * w;
    let k = if l_c > 1e-9 { target / l_c } else { 0.0 };
    let lit = OwnFog { colour: if l_c > 1e-9 { o.colour.map(|c| c * k) } else { [target; 3] }, ..*o };
    let start = exclude_m.map(|d| d * (1.0 - w)).filter(|s| *s > 0.5);
    distance_fog_from(&lit, exposure, start)
}

/// [`distance_fog`] with UE's exclusion distance ([`exclude_distance`]).
pub fn distance_fog_from(o: &OwnFog, exposure: f32, exclude_m: Option<f32>) -> Option<DistanceFog> {
    let alpha = (o.share * o.max_opacity).clamp(0.0, 1.0);
    if alpha <= 1e-3 || o.extinction_m <= 0.0 {
        return None;
    }
    let gain = crate::world::light_units::EXPOSURE_GAIN * exposure;
    let [r, g, b] = o.colour.map(|c| c.max(0.0) * gain);
    Some(DistanceFog {
        color: Color::linear_rgba(r, g, b, alpha),
        directional_light_color: Color::NONE,
        directional_light_exponent: 8.0,
        falloff: match exclude_m {
            Some(d) => excluded_falloff(d, o.extinction_m),
            None => FogFalloff::Exponential { density: o.extinction_m },
        },
    })
}

fn same(a: &DistanceFog, b: &DistanceFog) -> bool {
    let close = |x: f32, y: f32| (x - y).abs() <= 1e-3 * x.abs().max(y.abs()).max(1e-12);
    let (ca, cb) = (a.color.to_linear(), b.color.to_linear());
    let falloff = match (&a.falloff, &b.falloff) {
        (FogFalloff::Exponential { density: x }, FogFalloff::Exponential { density: y }) => close(*x, *y),
        (FogFalloff::Linear { start: s0, end: e0 }, FogFalloff::Linear { start: s1, end: e1 }) => close(*s0, *s1) && close(*e0, *e1),
        _ => false,
    };
    falloff && close(ca.red, cb.red) && close(ca.green, cb.green) && close(ca.blue, cb.blue) && close(ca.alpha, cb.alpha)
}

/// Whether the interior volumetric fog (`render::volfog`) owns the fog here, so ours stays off.
///
/// volfog takes over on the area context (Interior / DeepInterior: the player inside one of HL's
/// InsideLoaded volumes), so this gate follows the same test. The raw `rainocc::camera_indoors`
/// (interior region bounds + anything overhead) must not be used here: `hwi_sanctum_int`'s bounds
/// span 5.8 x 5.5 km and cover the whole Forbidden Forest (and `hwi_astronomytower_int` much of it),
/// so every tree canopy over the camera read as "indoors" and switched the forest's teal murk off
/// (RC27: `camera indoors true` at the forest edge while areas said Exterior). Without area data
/// (no index, still loading) the old test stands.
fn fog_owned_indoors(
    areas: Option<&crate::world::areas::AreaState>,
    ws: Option<&crate::world::stream::WorldStream>,
    cam: Vec3,
    shelter: Option<&crate::render::rainocc::CameraShelter>,
) -> bool {
    use crate::world::areas::AreaContext;
    match areas.filter(|a| a.active && a.context != AreaContext::Loading) {
        Some(a) => matches!(a.context, AreaContext::Interior | AreaContext::DeepInterior),
        None => crate::render::rainocc::camera_indoors(ws, Some(cam), shelter),
    }
}

/// Puts HL's own-colour height fog on the active camera while outdoors in such an area, and takes
/// it off again (only its own: [`AreaHeightFog`]).
#[allow(clippy::type_complexity)]
pub fn apply(
    mut commands: Commands,
    area: Res<AreaLighting>,
    ws: Option<Res<crate::world::stream::WorldStream>>,
    shelter: Option<Res<crate::render::rainocc::CameraShelter>>,
    areas: Option<Res<crate::world::areas::AreaState>>,
    mut cams: Query<
        (
            Entity,
            &Camera,
            &GlobalTransform,
            Option<&Exposure>,
            Option<&mut DistanceFog>,
            Has<AreaHeightFog>,
            Has<crate::water::UnderwaterFog>,
            Has<bevy::core_pipeline::prepass::DepthPrepass>,
            Has<bevy::light::VolumetricFog>,
        ),
        With<Camera3d>,
    >,
    mut logged: Local<Option<bool>>,
    #[cfg(not(target_arch = "wasm32"))] current_world: Option<Res<crate::dungeons::travel::CurrentWorld>>,
    dn: Option<Res<crate::daynight::DayNight>>,
    wl: Option<Res<crate::weather::lighting::WeatherLighting>>,
    mut diag_at: Local<Option<std::time::Instant>>,
    sky_vis: Option<Res<crate::render::probes::CameraSkyVisibility>>,
) {
    // The sky-lit luminance of HL's volumetric fog for the day near fog (`distance_fog_lit`);
    // without the day/night rig there is no sky estimate and the RC45 exclusion holds.
    let l_lit = match (&dn, day_near_enabled()) {
        (Some(d), true) => lit_luminance(d.e_sky, wl.as_deref().map_or(1.0, |w| w.sky) * area.sky_light * day_lum_scale()),
        _ => 0.0,
    };
    // HL lights its fog through the probes' sky occlusion (`WVolumetricLighting.usf`): under the
    // canopy the sky-lit fog is as occluded as the floor (render::probes::CameraSkyVisibility).
    let sky_seen = sky_vis.as_deref().and_then(|v| v.0);
    let l_lit = l_lit * sky_seen.unwrap_or(1.0);
    // A separate world (a dungeon) has no Overland height fog: HL's dungeons carry no
    // ExponentialHeightFog (Cairn_Dungeon_8: only local fog sheets), and the Overland's would drown
    // its rock 4-11 m away in flat grey (RC39 render-151 follow-up). `OPENHL_DUNGEON_OVERLAND_FOG=1`: back on.
    #[cfg(not(target_arch = "wasm32"))]
    let in_dungeon = super::areafog::in_separate_world(current_world.as_deref()) && !std::env::var("OPENHL_DUNGEON_OVERLAND_FOG").is_ok_and(|v| v == "1");
    #[cfg(target_arch = "wasm32")]
    let in_dungeon = false;
    // Without any depth-prepass camera (a preset without one), every camera counts as the world's.
    let any_prepass = cams.iter().any(|c| c.7);
    for (e, cam, tf, exposure, fog, ours, underwater, prepass, froxel) in &mut cams {
        let world_cam = prepass || !any_prepass;
        // The world camera only (it has the depth prepass): the HUD minimap's camera turns on and off
        // at 10 Hz, so its fog was inserted and removed every few frames and the shared log flipped
        // "on"/"off" hundreds of times a minute (RC27 forest check).
        if !world_cam {
            if ours {
                commands.entity(e).try_remove::<(DistanceFog, AreaHeightFog)>();
            }
            continue;
        }
        if underwater {
            // The water's fog replaced ours on this camera.
            if ours {
                commands.entity(e).try_remove::<AreaHeightFog>();
            }
            continue;
        }
        let draw = if cam.is_active && enabled() && !in_dungeon && !fog_owned_indoors(areas.as_deref(), ws.as_deref(), tf.translation(), shelter.as_deref()) {
            let x = exposure.copied().unwrap_or_default().exposure();
            let exclude = exclude_distance(area.vol.as_ref(), froxel, exclude_enabled());
            let f = area.own_fog.as_ref().and_then(|o| distance_fog_lit(o, x, exclude, l_lit));
            // Every 10 s while the own-colour fog is in play: the day/night split (terrainfog pass).
            if let Some(o) = area.own_fog.as_ref()
                && diag_at.is_none_or(|t| t.elapsed().as_secs_f32() >= 10.0)
            {
                *diag_at = Some(std::time::Instant::now());
                info!(
                    "render: own-colour fog share {:.2} ext {:.5}/m | sky-lit {:.1} nits (probe sky visibility {}) vs constant {:.3} -> day weight {:.2}, starts at {}",
                    o.share,
                    o.extinction_m,
                    l_lit,
                    sky_seen.map_or("none".to_owned(), |v| format!("{v:.2}")),
                    lum(o.colour),
                    day_weight(l_lit, lum(o.colour)),
                    match f.as_ref().map(|f| &f.falloff) {
                        Some(FogFalloff::Linear { start, .. }) => format!("{start:.0} m"),
                        Some(_) => "the camera".to_owned(),
                        None => "-".to_owned(),
                    }
                );
            }
            f
        } else {
            None
        };
        let drawn = draw.is_some();
        // RC35: never remove the world camera's fog (a pipeline-key change), clear it instead.
        let want = target(draw, stable_key());
        match (want, fog) {
            (Some(w), Some(mut f)) if ours => {
                if !same(&f, &w) {
                    *f = w;
                }
            }
            // Someone else's distance fog: leave it alone.
            (Some(_), Some(_)) => {}
            (Some(w), None) => {
                commands.entity(e).try_insert((w, AreaHeightFog));
            }
            (None, Some(_)) if ours => {
                commands.entity(e).try_remove::<(DistanceFog, AreaHeightFog)>();
            }
            (None, None) if ours => {
                commands.entity(e).try_remove::<AreaHeightFog>();
            }
            _ => {}
        }
        if cam.is_active {
            let on = area.own_fog.is_some() && (if stable_key() { drawn } else { ours });
            if *logged != Some(on) && (on || logged.is_some()) {
                *logged = Some(on);
                info!("render: area height fog {}", match &area.own_fog {
                    Some(o) if on => format!("on (HL own-colour share {:.2}, colour {:?}, ext {:.5}/m)", o.share, o.colour, o.extinction_m),
                    _ => "off".to_owned(),
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn forest() -> OwnFog {
        OwnFog { share: 1.0, colour: [0.120771, 0.149469, 0.155208], extinction_m: 0.015 * 0.1 * std::f32::consts::LN_2, max_opacity: 1.0 }
    }

    #[test]
    fn forest_fog_is_dark_exposed_and_hl_dense() {
        let x = Exposure::default().exposure();
        let f = distance_fog(&forest(), x).unwrap();
        let c = f.color.to_linear();
        assert!((c.alpha - 1.0).abs() < 1e-6);
        assert!((c.green - 0.149469 * crate::world::light_units::EXPOSURE_GAIN * x).abs() < 1e-9, "{c:?}");
        // UE: 2^(−0.015/1000 per cm × 10 000 cm) = 0.901 left after 100 m → 9.9 % fog.
        let FogFalloff::Exponential { density } = f.falloff else { panic!() };
        assert!(((1.0 - (-density * 100.0).exp()) - (1.0 - 2f32.powf(-0.015 / 1000.0 * 10_000.0))).abs() < 1e-5);
        // Nothing to draw: no share, or no density.
        assert!(distance_fog(&OwnFog { share: 0.0, ..forest() }, x).is_none());
        assert!(distance_fog(&OwnFog { extinction_m: 0.0, ..forest() }, x).is_none());
        // A half-weighted volume half-fogs.
        let h = distance_fog(&OwnFog { share: 0.5, ..forest() }, x).unwrap();
        assert!((h.color.alpha() - 0.5).abs() < 1e-6);
    }

    /// RC45 night pass: UE's `ExcludeDistance` (`HeightFogCommon.ush` `CalculateHeightFog`): with
    /// the froxel fog on, the analytic own-colour fog starts at `VolumetricFogDistance`.
    #[test]
    fn own_fog_starts_past_the_froxel_reach() {
        use super::super::areafog::VolFogTerms;
        let vol = VolFogTerms {
            on: true,
            extinction_m: 1e-3,
            albedo: [1.0; 3],
            g: 0.2,
            near_m: [0.0; 2],
            distance_m: 500.0,
            emissive: [0.0; 3],
            ambient: [0.12, 0.15, 0.155],
            dir_inscatter: [0.0; 3],
            noise_min_max: [1.0, 1.0],
            noise_tiling_cm: 0.0,
            noise_wind_cm_s: [0.0; 3],
        };
        assert_eq!(exclude_distance(Some(&vol), true, true), Some(500.0));
        // No froxel fog on the camera (Medium preset), HL's volumetric fog off, or the escape: none.
        assert_eq!(exclude_distance(Some(&vol), false, true), None);
        assert_eq!(exclude_distance(Some(&VolFogTerms { on: false, ..vol }), true, true), None);
        assert_eq!(exclude_distance(Some(&vol), true, false), None);
        assert_eq!(exclude_distance(None, true, true), None);
        let x = Exposure::default().exposure();
        let f = distance_fog_from(&forest(), x, Some(500.0)).unwrap();
        let FogFalloff::Linear { start, end } = f.falloff else { panic!("{:?}", f.falloff) };
        assert_eq!(start, 500.0);
        // The ramp spans 2 / extinction (UE's exponential is ~86 % there).
        let ext = forest().extinction_m;
        assert!((end - start - 2.0 / ext).abs() < 1e-2, "{start} {end}");
        // Colour and alpha are unchanged; only where it starts moves.
        assert_eq!(f.color, distance_fog(&forest(), x).unwrap().color);
        // `same` compares linear falloffs (no per-frame rewrite).
        assert!(same(&f, &f.clone()));
    }

    /// terrainfog pass: by day the forest's own-colour fog draws from the camera again, in HL's tint
    /// at the sky-lit luminance; at night (sky below the constant inscattering radiance) it is the
    /// RC45 exclusion unchanged; dusk slides between them.
    #[test]
    fn day_near_fog_is_sky_lit_and_night_keeps_the_exclusion() {
        let x = Exposure::default().exposure();
        let o = forest();
        let l_c = lum(o.colour);
        // Night: the moonlit sky (e_sky ~0.01 lux) is far below 0.14 nits -> RC45 exactly.
        let night = lit_luminance(0.01, 1.0);
        assert_eq!(day_weight(night, l_c), 0.0);
        let n = distance_fog_lit(&o, x, Some(500.0), night).unwrap();
        assert!(same(&n, &distance_fog_from(&o, x, Some(500.0)).unwrap()));
        // Day: ~14 klux of sky -> from the camera (exponential), the tint's hue at the lit luminance.
        let day = lit_luminance(14_000.0, 1.0);
        assert!((day - 14_000.0 / std::f32::consts::PI).abs() < 1e-2);
        assert_eq!(day_weight(day, l_c), 1.0);
        let d = distance_fog_lit(&o, x, Some(500.0), day).unwrap();
        let FogFalloff::Exponential { density } = d.falloff else { panic!("{:?}", d.falloff) };
        assert!((density - o.extinction_m).abs() < 1e-9);
        let (c, c0) = (d.color.to_linear(), n.color.to_linear());
        assert!((c.alpha - c0.alpha).abs() < 1e-6, "same opacity");
        let k = day / l_c;
        assert!((c.green / c0.green - k).abs() / k < 1e-3, "lit x{k}: {c:?} vs {c0:?}");
        assert!((c.red / c.green - c0.red / c0.green).abs() < 1e-4, "same hue");
        // Dusk: four stops above the constant is full day; two stops is half way (start 250 m).
        assert!((day_weight(4.0 * l_c, l_c) - 0.5).abs() < 1e-5);
        let m = distance_fog_lit(&o, x, Some(500.0), 4.0 * l_c).unwrap();
        let FogFalloff::Linear { start, .. } = m.falloff else { panic!("{:?}", m.falloff) };
        assert!((start - 250.0).abs() < 1e-2, "{start}");
        // No froxel exclusion (Medium preset): from the camera at any hour, lit by day.
        let med = distance_fog_lit(&o, x, None, day).unwrap();
        assert!(matches!(med.falloff, FogFalloff::Exponential { .. }));
        assert!(day_weight(0.0, l_c) == 0.0 && day_weight(1.0, 0.0) == 1.0);
    }

    /// Whether `cam`'s fog would draw anything (alpha above 0).
    fn draws(app: &App, cam: Entity) -> bool {
        app.world().get::<DistanceFog>(cam).is_some_and(|f| f.color.alpha() > 0.0)
    }

    #[test]
    fn apply_initialises_and_owns_only_its_fog() {
        // `OPENHL_FOG_KEY_STABLE` unset in tests: the stable-key path.
        assert!(stable_key());
        let mut app = App::new();
        app.init_resource::<AreaLighting>().add_systems(Update, apply);
        let cam = app.world_mut().spawn((Camera3d::default(), Camera::default(), GlobalTransform::default())).id();
        app.update();
        // No fog area: the camera still carries a (clear) fog, so its pipeline key is fixed.
        assert!(app.world().get::<DistanceFog>(cam).is_some() && !draws(&app, cam));
        app.world_mut().resource_mut::<AreaLighting>().own_fog = Some(forest());
        app.update();
        assert!(draws(&app, cam) && app.world().get::<AreaHeightFog>(cam).is_some());
        // Underwater: the water's fog stays, ours lets go.
        app.world_mut().entity_mut(cam).insert(crate::water::UnderwaterFog);
        app.update();
        assert!(app.world().get::<AreaHeightFog>(cam).is_none() && app.world().get::<DistanceFog>(cam).is_some());
        app.world_mut().entity_mut(cam).remove::<(DistanceFog, crate::water::UnderwaterFog)>();
        // Back out of the water: ours again.
        app.update();
        assert!(draws(&app, cam) && app.world().get::<AreaHeightFog>(cam).is_some());
        // Leaving the area clears the fog but keeps the component (RC35 terrain vanish).
        app.world_mut().resource_mut::<AreaLighting>().own_fog = None;
        app.update();
        assert!(app.world().get::<DistanceFog>(cam).is_some() && !draws(&app, cam));
        assert!(app.world().get::<AreaHeightFog>(cam).is_some());
        // Someone else's fog is never touched.
        app.world_mut().entity_mut(cam).remove::<AreaHeightFog>();
        app.world_mut().entity_mut(cam).insert(DistanceFog { color: Color::WHITE, ..default() });
        app.update();
        assert_eq!(app.world().get::<DistanceFog>(cam).map(|f| f.color), Some(Color::WHITE));
    }

    /// RC35: the world camera's `DistanceFog` presence (Bevy's `MeshPipelineKey::DISTANCE_FOG`) does
    /// not change across fog on / off / inactive camera, so no view-wide re-specialization.
    #[test]
    fn fog_presence_is_stable_across_toggles() {
        let mut app = App::new();
        app.init_resource::<AreaLighting>().add_systems(Update, apply);
        let cam = app.world_mut().spawn((Camera3d::default(), Camera::default(), GlobalTransform::default())).id();
        let mut seen = vec![];
        for step in 0..8 {
            app.world_mut().resource_mut::<AreaLighting>().own_fog = (step % 2 == 1).then(forest);
            app.world_mut().get_mut::<Camera>(cam).unwrap().is_active = step != 6;
            app.update();
            seen.push(app.world().get::<DistanceFog>(cam).is_some());
        }
        assert!(seen.iter().all(|s| *s), "{seen:?}");
    }

    #[test]
    fn clear_fog_draws_nothing_and_escape_restores_removal() {
        let c = clear_fog();
        assert_eq!(c.color.alpha(), 0.0);
        assert_eq!(c.directional_light_color.alpha(), 0.0);
        let FogFalloff::Exponential { density } = c.falloff else { panic!() };
        // fog.wgsl: alpha *= 1 - 1 / exp(distance * density) = 0 at any distance.
        assert_eq!(1.0 - 1.0 / (1.0e6f32 * density).exp(), 0.0);
        let x = Exposure::default().exposure();
        // Stable: nothing to draw -> the clear fog; fog -> the fog.
        assert!(target(None, true).is_some_and(|f| f.color.alpha() == 0.0));
        assert!(target(distance_fog(&forest(), x), true).is_some_and(|f| f.color.alpha() > 0.0));
        // `OPENHL_FOG_KEY_STABLE=0`: nothing to draw -> no fog component (old behaviour).
        assert!(target(None, false).is_none());
    }
}
