//! HL's day/night-driven local lights (docs/design/regional-mood.md §4.1): the Forbidden Forest's
//! canopy spotlights.
//!
//! The forest tiles' lighting sublevels (`HN_AN_Lighting` 31, `HN_AR` 25, `HN_AU` 29, `HN_AO` 13,
//! `HN_AP` 2) place `SpotLight` actors tagged `FF_Spotlight` (gobo `T_foliage_gobo_MSK`, cones
//! 35-70°, 25-50 m, `bCastVolumetricShadow`) whose own `Intensity` is a placeholder (0.3 / 1 lm;
//! one 3000 lm). Each carries a `DayNightAtmosphereLightControllerComponent` whose `Intensity`
//! float curve, keyed by the **sun's elevation in degrees**, is the light's intensity in the
//! light's units: `C_ForbiddenForest_Spotlight_Intensity_01` = −20° → 10 000 lm, −6° → 500, 0° → 15,
//! 12° → 10 (the plain `…_Intensity`: −43° → 18 000, −13° → 15 000, −2.8° → 100, 12° → 15). By day the shafts are the volumetric fog's; after dusk the spotlights
//! are the moonlight shafts through the canopy. The world export already carries the lights
//! (`level.json`, spawned by `world::spawn_lights`) but not the controller, so they stayed at
//! their placeholder intensity.
//!
//! - Extraction (`openhl assets ppvolumes`, or in the background on the first run):
//!   `<cache>\<build>\look\daynightlights.json` — every controller in a level the world streams:
//!   `"<Level>:<Actor>.<LightComponent>"` (the `level.json` light `source`) → curve keys, the
//!   sun / moon `LightIntensityMod` (read as written; their struct default is not in the kit).
//! - Runtime: `world::spawn_lights` tags point / spot lights with [`LevelLightSource`];
//!   [`attach`] gives the ones in the table a [`DayNightCurveLight`], and [`drive`] sets their
//!   intensity from `DayNight::sun_alt` through the curve (the light's units → Bevy via
//!   `light_units::local_lumens`), hidden below 1e-3 of a candela. Applied as HL's data reads;
//!   the controller's colour / fade parameters (`SkyParams`) are not modelled (unknown C++).
//!
//! `OPENHL_DAYNIGHT_LIGHTS=0` = off (the placeholder intensities, as before).

use std::collections::BTreeMap;
use std::sync::Arc;

use bevy::prelude::*;
use serde::{Deserialize, Serialize};

pub const DATA_FILE: &str = "daynightlights.json";
/// Bump when [`DnLightsData`] or what the extraction resolves changes (2: the light's
/// `wLightFunctionTexture`, overcast-2 item 5).
pub const DATA_VERSION: u32 = 2;

/// One controller: the intensity curve (sun elevation ° → intensity in the light's units).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DnLightCtl {
    pub curve: String,
    pub keys: Vec<[f32; 2]>,
    #[serde(default = "one")]
    pub sun_mod: f32,
    #[serde(default = "one")]
    pub moon_mod: f32,
    /// The driven light's `wLightFunctionTexture` (`/Game/...` texture package): the forest gobo
    /// `T_foliage_gobo_MSK`, for worlds exported before `level.json` carried `light_function`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub light_function: Option<String>,
}

fn one() -> f32 {
    1.0
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DnLightsData {
    pub version: u32,
    pub build: String,
    /// `level.json` light source (`<Level>:<Actor>.<Component>`) → controller.
    pub lights: BTreeMap<String, DnLightCtl>,
    #[serde(default)]
    pub notes: Vec<String>,
}

impl DnLightsData {
    pub fn describe(&self) -> String {
        let curves: std::collections::BTreeSet<&str> = self.lights.values().map(|c| c.curve.rsplit('/').next().unwrap_or(&c.curve)).collect();
        format!("{} day/night-driven lights over {} curve(s)", self.lights.len(), curves.len())
    }
}

pub fn enabled() -> bool {
    !std::env::var("OPENHL_DAYNIGHT_LIGHTS").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off"))
}

#[derive(Resource, Default)]
pub struct DnLights(pub Option<Arc<DnLightsData>>);

/// The `level.json` `source` of a spawned point / spot light (`world::spawn_lights`).
#[derive(Component, Clone, Debug)]
pub struct LevelLightSource(pub String);

/// A light whose intensity HL's day/night controller drives.
#[derive(Component, Clone, Debug)]
pub struct DayNightCurveLight {
    pub keys: Vec<[f32; 2]>,
    /// UE units name of the light (`Lumens`, `Candelas`, …).
    pub units: String,
    /// Spot outer half-angle (°) for the lumen conversion; `None` for point lights.
    pub outer_deg: Option<f32>,
    pub last_alt: f32,
}

/// The light's intensity at sun elevation `alt_deg` (the light's own UE units).
pub fn intensity_at(keys: &[[f32; 2]], alt_deg: f32) -> f32 {
    super::curve_eval(keys, alt_deg).max(0.0)
}

pub fn find_cached() -> Option<std::path::PathBuf> {
    let root = crate::world::default_root()?.join("cache");
    std::fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|e| e.path().join("look").join(DATA_FILE))
        .filter_map(|f| Some((f.metadata().ok()?.modified().ok()?, f)))
        .max_by_key(|(m, _)| *m)
        .map(|(_, f)| f)
}

pub fn load_cached() -> Option<DnLightsData> {
    let f = find_cached()?;
    let d: DnLightsData = serde_json::from_slice(&std::fs::read(&f).ok()?).ok()?;
    (d.version == DATA_VERSION).then_some(d)
}

pub fn load_or_spawn_extract() -> Option<DnLightsData> {
    if let Some(d) = load_cached() {
        return Some(d);
    }
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::Builder::new()
        .name("daynightlights-extract".into())
        .spawn(|| match super::run() {
            Ok(f) => match load_cached().filter(|_| super::areafog::look_hotswap()) {
                Some(d) => {
                    info!("render: extracted HL's day/night-driven lights next to {} (swapping them in now)", f.display());
                    if let Ok(mut s) = EXTRACTED.get_or_init(Default::default).lock() {
                        *s = Some(d);
                    }
                }
                None => info!("render: extracted HL's day/night-driven lights next to {} (used from the next launch)", f.display()),
            },
            Err(e) => info!("render: no day/night-driven lights ({e:#})"),
        })
        .ok();
    None
}

/// Day/night light table extracted during this run (`areafog::swap_in_extracted_look`).
static EXTRACTED: std::sync::OnceLock<std::sync::Mutex<Option<DnLightsData>>> = std::sync::OnceLock::new();

pub(crate) fn take_extracted() -> Option<DnLightsData> {
    EXTRACTED.get().and_then(|s| s.try_lock().ok().and_then(|mut s| s.take()))
}

/// Newly spawned level lights in the table get their controller.
/// Interiors pass: when the table itself arrives (swapped in mid-run on a fresh home), every level
/// light already spawned without a controller is attached too.
#[allow(clippy::type_complexity)]
pub fn attach(
    mut commands: Commands,
    data: Res<DnLights>,
    added: Query<(Entity, &LevelLightSource, Option<&SpotLight>), Added<LevelLightSource>>,
    waiting: Query<(Entity, &LevelLightSource, Option<&SpotLight>), Without<DayNightCurveLight>>,
    mut n: Local<usize>,
) {
    let Some(d) = data.0.as_ref() else { return };
    let all = data.is_changed() && !data.is_added();
    let lights: Vec<(Entity, &LevelLightSource, Option<&SpotLight>)> = if all { waiting.iter().collect() } else { added.iter().collect() };
    for (e, src, spot) in lights {
        let Some(ctl) = d.lights.get(&src.0) else { continue };
        let units = ctl_units(&src.0);
        // HL's light function texture (the forest gobo) when the world's `level.json` predates it.
        if let Some(lf) = ctl.light_function.as_ref().filter(|_| spot.is_some()) {
            commands.entity(e).try_insert(crate::render::gobo::LightFunction(lf.clone()));
        }
        commands.entity(e).try_insert(DayNightCurveLight {
            keys: ctl.keys.clone(),
            units,
            outer_deg: spot.map(|s| s.outer_angle.to_degrees()),
            last_alt: f32::NAN,
        });
        *n += 1;
        if *n == 1 || n.is_multiple_of(25) {
            info!("render: {} day/night-driven light(s) attached (latest {}: {})", *n, src.0, ctl.curve.rsplit('/').next().unwrap_or(""));
        }
    }
}

/// Units are not in the source key; HL's forest spotlights are all `Lumens` and the controller
/// writes the curve in the light's units, which the export records per light. Until the export
/// carries them on the key, Lumens (every controller-driven light found so far).
fn ctl_units(_source: &str) -> String {
    "Lumens".to_owned()
}

/// Sun-elevation-driven intensities, re-evaluated when the sun moved ≥ ¼°.
pub fn drive(dn: Option<Res<crate::daynight::DayNight>>, mut lights: Query<(&mut DayNightCurveLight, Option<&mut SpotLight>, Option<&mut PointLight>, &mut Visibility)>) {
    let Some(dn) = dn else { return };
    let alt = dn.sun_alt;
    for (mut c, spot, point, mut vis) in &mut lights {
        if (c.last_alt - alt).abs() < 0.25 {
            continue;
        }
        c.last_alt = alt;
        let ue = intensity_at(&c.keys, alt);
        let lm = crate::world::light_units::local_lumens(ue, &c.units, c.outer_deg);
        let on = crate::world::light_units::candela(ue, &c.units, c.outer_deg) >= 1e-3;
        if let Some(mut s) = spot {
            s.intensity = lm;
        } else if let Some(mut p) = point {
            p.intensity = lm;
        }
        let want = if on { Visibility::Inherited } else { Visibility::Hidden };
        if *vis != want {
            *vis = want;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `C_ForbiddenForest_Spotlight_Intensity` (the plain one) as read from the kit; `_01` drives the forest.
    const FF: &[[f32; 2]] = &[[-43.0, 18000.0], [-13.0, 15000.0], [-2.8, 100.0], [12.0, 15.0]];

    #[test]
    fn forest_curve_is_moon_shafts_at_night_and_nothing_by_day() {
        // Noon (sun 49°): the curve's last key, 15 lm — invisible by day, as in HL.
        assert_eq!(intensity_at(FF, 49.0), 15.0);
        // Deep night: 18 000 lm; between keys linear.
        assert_eq!(intensity_at(FF, -50.0), 18000.0);
        assert!((intensity_at(FF, -28.0) - 16500.0).abs() < 1.0);
        assert!((intensity_at(FF, -2.8) - 100.0).abs() < 1e-3);
        // Through the lumen conversion a 35° cone at night is a real lamp, by day sub-candela.
        let night = crate::world::light_units::candela(intensity_at(FF, -20.0), "Lumens", Some(35.0));
        let day = crate::world::light_units::candela(intensity_at(FF, 49.0), "Lumens", Some(35.0));
        assert!(night > 10_000.0 && day < 15.0, "{night} {day}");
    }

    /// Interiors pass: a table swapped in mid-run (a fresh home's first run) reaches the lights
    /// spawned before it; `attach` and `swap_in_extracted_look` initialise in a World.
    #[test]
    fn a_late_table_attaches_lights_spawned_before_it() {
        let mut app = App::new();
        app.insert_resource(DnLights(None));
        app.add_systems(Update, (super::super::areafog::swap_in_extracted_look, attach).chain());
        let key = "HN_AN_Lighting:Forest_Spotlight2.LightComponent0";
        let e = app.world_mut().spawn((LevelLightSource(key.into()), SpotLight::default())).id();
        app.update();
        assert!(app.world().get::<DayNightCurveLight>(e).is_none());
        let mut data = DnLightsData { version: DATA_VERSION, ..Default::default() };
        data.lights.insert(key.into(), DnLightCtl { curve: "C_FF".into(), keys: FF.to_vec(), sun_mod: 1.0, moon_mod: 1.0, light_function: None });
        app.world_mut().resource_mut::<DnLights>().0 = Some(Arc::new(data));
        app.update();
        assert!(app.world().get::<DayNightCurveLight>(e).is_some(), "the swapped-in table attaches the light spawned earlier");
    }

    #[test]
    fn attach_and_drive_set_intensity_from_the_sun() {
        let mut app = App::new();
        let mut data = DnLightsData { version: DATA_VERSION, ..Default::default() };
        data.lights.insert("HN_AN_Lighting:Forest_Spotlight2.LightComponent0".into(), DnLightCtl { curve: "C_FF".into(), keys: FF.to_vec(), sun_mod: 1.0, moon_mod: 1.0, light_function: None });
        app.insert_resource(DnLights(Some(Arc::new(data))));
        app.insert_resource(crate::daynight::DayNight { sun_alt: -20.0, ..Default::default() });
        app.add_systems(Update, (attach, drive).chain());
        let spot = app
            .world_mut()
            .spawn((SpotLight { intensity: 1.0, outer_angle: 35f32.to_radians(), ..default() }, Visibility::Inherited, LevelLightSource("HN_AN_Lighting:Forest_Spotlight2.LightComponent0".into())))
            .id();
        let other = app.world_mut().spawn((SpotLight { intensity: 1.0, ..default() }, Visibility::Inherited, LevelLightSource("HN_AN_Lighting:Lantern.PointLight".into()))).id();
        app.update();
        app.update();
        let night = app.world().get::<SpotLight>(spot).unwrap().intensity;
        let expect = crate::world::light_units::local_lumens(intensity_at(FF, -20.0), "Lumens", Some(35.0));
        assert!((night - expect).abs() < 1e-3 * expect, "{night} vs {expect}");
        assert!(app.world().get::<DayNightCurveLight>(other).is_none());
        assert_eq!(app.world().get::<SpotLight>(other).unwrap().intensity, 1.0);
        // Noon: 15 lm in the cone, still on (above the candela floor), far dimmer.
        app.world_mut().resource_mut::<crate::daynight::DayNight>().sun_alt = 49.0;
        app.update();
        let day = app.world().get::<SpotLight>(spot).unwrap().intensity;
        assert!(day < night / 500.0 && *app.world().get::<Visibility>(spot).unwrap() == Visibility::Inherited, "{day}");
    }
}
