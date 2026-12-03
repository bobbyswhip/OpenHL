//! The Room of Requirement's lighting identity (ror-lighting pass, 2026-11-01).
//!
//! HL lights its Room (`Sanctuary`) through a *lighting identity*, not the time of day:
//! - `SUB_Global_Light` holds the Overland's own light rig (`GlobalLightingMasterWithClouds`,
//!   `DA_LightingDefaults_Overland`) whose `DayNightMaster` takes its time from
//!   `TimeSourceSanctuaryIdentityLightProbeCapture`;
//! - `BP_Sanc_Lighting_Identity_Master` maps each `ESanctuaryIdentity` (Default, Potioneer,
//!   Herbologist, Magizoologist, DarkWizard) to a `SanctuaryIdentitySettingsAsset`
//!   (`DA_Sanc_<Mzoo>_PHYSICAL_LightingIdentity`, ...): the sun's direction and intensity (the
//!   Magizoologist's: 100 000 lux at pitch -30 through the roof light; Potioneer / DarkWizard /
//!   Default: off), the sky light, fog and post;
//! - every probe volume of the Room's levels holds one key per identity (5), in that enum order
//!   (keys 2 and 3, the two noon identities, are the bright ones: Main volume L0 ~270 / ~190 against
//!   0.02-0.1 for the night ones);
//! - `BP_Environment_Light_Master` components override their spot light per identity (the hub's
//!   two roof spots: 0 lm by default, 2 000 000 lm for the Magizoologist).
//!
//! The player's identity starts at HL's `MiscDataDynamic` `SanctuaryLightingIdentity` (`Mzoo`).
//! Before this pass the Room was keyed by the Overland clock (13:00 picked key 4, the DarkWizard's
//! night), had the exported default sun (2 598 lux pointing 2.6 degrees *up*) and no roof spots:
//! the meter read EV100 ~2 and auto exposure added +11 stops.
//!
//! ror-shell pass: the identity is **per Room** (HL's: it follows the hub floor's style, which HL's
//! Transform All sets; `client::ror::shell` puts the Room's into [`SanctuaryLighting::room`]), and its
//! post-process settings (exposure bias curve, grading, bloom, vignette) light the Room through
//! HL's `SanctuaryLightingIdentityVolume` (`render::ppv` extracts one volume per identity, gated by a
//! named domain this module raises: [`select_identity_look`]). `OPENHL_ROR_IDENTITY_LOOK=0`: no
//! identity post (the Room's own volumes only, as before). The levels HL doesn't stream in a revealed
//! Room ([`LookData::dropped`]) keep their probe volumes out of it.
//!
//! `OPENHL_ROR_LIGHTING=0`: all of this off (time-of-day keys, the exported sun, zero-lumen
//! lights skipped). `OPENHL_ROR_IDENTITY=<Default|Potioneer|Herbologist|Magizoologist|DarkWizard>`
//! (or HL's short names `Intro`/`Potnr`/`Hbgst`/`Mzoo`/`Dwiz`) picks another identity.

use std::sync::{Arc, Mutex, OnceLock};

use bevy::prelude::*;
use serde::{Deserialize, Serialize};

/// The Room's separate-world key.
pub const WORLD: &str = "Sanctuary";
/// Cached extraction ([`LookData`]) next to the other look data.
pub const DATA_FILE: &str = "sanctuary_lighting.json";
/// v2 (ror-shell): `dropped` (the levels a revealed Room doesn't stream).
pub const DATA_VERSION: u32 = 2;

/// HL's `ESanctuaryIdentity`, in enum (= probe key) order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Identity {
    Default,
    Potioneer,
    Herbologist,
    Magizoologist,
    DarkWizard,
}

impl Identity {
    pub const ALL: [Identity; 5] = [Identity::Default, Identity::Potioneer, Identity::Herbologist, Identity::Magizoologist, Identity::DarkWizard];
    /// HL's player default when its database cannot be read (`MiscDataDynamic`: `Mzoo`).
    pub const HL_DEFAULT: Identity = Identity::Magizoologist;

    /// The probe key HL captured this identity in.
    pub fn key(self) -> usize {
        Self::ALL.iter().position(|i| *i == self).unwrap_or(0)
    }

    /// `ESanctuaryIdentity::Magizoologist`, `Mzoo`, `magizoologist`, ... (`Intro` = Default).
    pub fn parse(s: &str) -> Option<Identity> {
        let s = s.trim();
        let s = s.rsplit("::").next().unwrap_or(s).to_ascii_lowercase();
        Some(match s.as_str() {
            "default" | "intro" => Identity::Default,
            "potioneer" | "potnr" => Identity::Potioneer,
            "herbologist" | "hbgst" => Identity::Herbologist,
            "magizoologist" | "mzoo" => Identity::Magizoologist,
            "darkwizard" | "dwiz" => Identity::DarkWizard,
            _ => return None,
        })
    }
}

/// `OPENHL_ROR_LIGHTING=0`: the Room is lit as before this pass.
pub fn enabled() -> bool {
    static V: OnceLock<bool> = OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_ROR_LIGHTING").is_ok_and(|v| v.trim() == "0" || v.eq_ignore_ascii_case("off")))
}

fn env_identity() -> Option<Identity> {
    static V: OnceLock<Option<Identity>> = OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_ROR_IDENTITY").ok().and_then(|v| Identity::parse(&v)))
}

/// The probe key a volume is built from instead of the time of day: the identity's, for the
/// Room's identity-captured volumes (one key per identity); `None` = the time-of-day blend.
pub fn probe_key(world: Option<&str>, keys: u32, identity: Option<Identity>) -> Option<usize> {
    let id = identity?;
    (world.is_some_and(|w| w.eq_ignore_ascii_case(WORLD)) && keys as usize == Identity::ALL.len()).then(|| id.key())
}

/// One identity's global light (from its `SanctuaryIdentitySettingsAsset`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct IdentityLook {
    pub identity: Option<Identity>,
    pub asset: String,
    /// The sun (`DirectionalLightParamsFull`); `None` = `DirectionalLightOff`.
    pub sun: Option<Sun>,
    /// `SkyLightParamsFull` `Basic.Intensity` (unset: `None`).
    pub sky_intensity: Option<f32>,
    /// The identity's fixed clock (`TimeSourceFromDateTime`), hours.
    pub hour: Option<f32>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Sun {
    /// UE rotator (pitch, yaw, roll), degrees: the light shines along its +X.
    pub rotator: [f32; 3],
    /// UE lux.
    pub intensity: f32,
    pub temperature_k: Option<f32>,
}

/// A `BP_Environment_Light_Master` override of one level light for one identity.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LightOverride {
    /// The light's `level.json` `source` (`SUB_Study_Hub_Light:SpotLight6.LightComponent0`).
    pub source: String,
    pub identity: Option<Identity>,
    /// In the light's own units (the hub spots: lumens).
    pub intensity: Option<f32>,
    pub color: Option<[f32; 3]>,
    pub temperature_k: Option<f32>,
    pub attenuation_cm: Option<f32>,
    pub volumetric: Option<f32>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct LookData {
    pub version: u32,
    pub build: String,
    /// HL's player default (`MiscDataDynamic` `SanctuaryLightingIdentity`).
    pub default_identity: Option<Identity>,
    pub identities: Vec<IdentityLook>,
    pub overrides: Vec<LightOverride>,
    /// The Room's levels HL doesn't stream in a freshly revealed Room (lowercase package paths,
    /// `hlassets::worldindex::ror_dropped_levels`), whatever `OPENHL_ROR_SHELL` said at extraction.
    #[serde(default)]
    pub dropped: Vec<String>,
    #[serde(default)]
    pub notes: Vec<String>,
}

impl LookData {
    pub fn identity(&self, id: Identity) -> Option<&IdentityLook> {
        self.identities.iter().find(|l| l.identity == Some(id))
    }
}

/// The Room's identity and HL's data for it.
#[derive(Resource, Default)]
pub struct SanctuaryLighting {
    pub look: Option<Arc<LookData>>,
    /// The identity of the Room I'm in, from its style (`client::ror::shell`); `None` = HL's default.
    pub room: Option<Identity>,
}

impl SanctuaryLighting {
    /// The identity the Room is lit with (`None` with `OPENHL_ROR_LIGHTING=0`).
    pub fn identity(&self) -> Option<Identity> {
        if !enabled() {
            return None;
        }
        Some(env_identity().or(self.room).or_else(|| self.look.as_ref().and_then(|l| l.default_identity)).unwrap_or(Identity::HL_DEFAULT))
    }

    /// A level of the Room HL doesn't stream in a revealed Room (its probe volumes stay out;
    /// `OPENHL_ROR_SHELL=0`: none).
    pub fn drops(&self, level: &str) -> bool {
        hlassets::worldindex::ror_shell_enabled() && self.look.as_ref().is_some_and(|l| l.dropped.iter().any(|d| d.eq_ignore_ascii_case(level.trim_end_matches(".umap"))))
    }

    /// The identity's sky light intensity (UE `SkyLight` scale; the Overland's day sky is ~2.1) while
    /// `world` (the probes' current separate world) is the Room and the identity lights a sky;
    /// `None` = no sky term there (a night identity, another dungeon, or HL data not loaded yet).
    pub fn room_sky(&self, world: Option<&str>) -> Option<f32> {
        if !world.is_some_and(|w| w.eq_ignore_ascii_case(WORLD)) {
            return None;
        }
        let id = self.identity()?;
        self.look.as_ref()?.identity(id)?.sky_intensity.filter(|i| *i > 0.0)
    }
}

/// `OPENHL_ROR_IDENTITY_LOOK=0`: the Room's identity sets no post-process (exposure curve, grading).
pub fn look_enabled() -> bool {
    enabled() && shared::social::env_on("OPENHL_ROR_IDENTITY_LOOK")
}

/// The named blend domain that gates an identity's post-process volume (`render::ppv`).
pub fn identity_domain(id: Identity) -> String {
    format!("SanctuaryIdentity.{id:?}")
}

/// The volume raising the current identity's domain.
pub const SELECTOR: &str = "SanctuaryIdentitySelector";

/// Keeps the Room's post-process data raising the current identity's domain (one unbound selector
/// volume, replaced when the identity changes): the identity's own volume then blends in.
pub fn select_identity_look(res: Res<SanctuaryLighting>, dv: Option<ResMut<crate::render::ppv::DungeonPpVolumes>>) {
    let Some(mut dv) = dv else { return };
    if !look_enabled() || dv.key.as_deref().is_none_or(|k| !k.eq_ignore_ascii_case(WORLD)) {
        return;
    }
    let Some(data) = dv.data.clone() else { return };
    let want = res.identity().map(|id| vec![(identity_domain(id), 1.0)]).unwrap_or_default();
    if data.volumes.iter().any(|v| v.name == SELECTOR && v.sets_domains == want) {
        return;
    }
    let mut d = (*data).clone();
    d.volumes.retain(|v| v.name != SELECTOR);
    if !want.is_empty() {
        d.volumes.push(crate::render::ppv::PpVolume {
            name: SELECTOR.into(),
            level: String::new(),
            class: "SanctuaryLightingIdentityVolume".into(),
            priority: 0.0,
            blend_radius_cm: 0.0,
            blend_weight: 1.0,
            bounds: None,
            indoors_outdoors: None,
            day_night: None,
            overcast: None,
            domains: vec![],
            settings: Default::default(),
            sets_domains: want,
            hl_blend_radius_cm: None,
        });
    }
    info!("ror lighting: the Room's post follows identity {:?}", res.identity());
    dv.data = Some(Arc::new(d));
}

/// UE rotator -> the Bevy direction a light with it shines along (UE +X; Bevy = UE (x, z, y)).
pub fn ue_rotator_dir(r: [f32; 3]) -> Vec3 {
    let (p, y) = (r[0].to_radians(), r[1].to_radians());
    let f = Vec3::new(p.cos() * y.cos(), p.cos() * y.sin(), p.sin());
    Vec3::new(f.x, f.z, f.y).normalize_or(Vec3::NEG_Y)
}

// ---------------------------------------------------------------------------
// Extraction (HL's identity assets and light overrides)
// ---------------------------------------------------------------------------

#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod extract_impl {
    use anyhow::{Context, Result};
    use hlassets::{
        locate,
        props::{Properties, Value},
        provider::Provider,
        zen::Object,
    };

    use super::{DATA_VERSION, Identity, IdentityLook, LightOverride, LookData, Sun};

    const MASTER: &str = "/Game/Environment/Sanctuary/Blueprints/Lighting/BP_Sanc_Lighting_Identity_Master";

    fn load_prop(p: &Provider, o: &Object, name: &str) -> Option<Object> {
        let i = o.props.object(name)?;
        Object::load_ref(p, o.resolve(p, i)).ok()
    }

    fn rgb(v: Option<&Value>) -> Option<[f32; 3]> {
        v.and_then(Value::as_linear_color).map(|c| [c[0], c[1], c[2]])
    }

    fn identity_look(p: &Provider, id: Option<Identity>, da: &Object) -> IdentityLook {
        let mut out = IdentityLook { identity: id, asset: da.name().to_owned(), ..Default::default() };
        let settings = da.props.strukt("IdentitySettings");
        if let Some(i) = settings.and_then(|s| s.strukt("GlobalLightingSettings")).and_then(|g| g.object("GlobalLightingBlendable"))
            && let Ok(blend) = Object::load_ref(p, da.resolve(p, i))
        {
            let dir = load_prop(p, &blend, "DirectionalLightDirection").and_then(|d| d.props.rotator("Direction"));
            if let Some(params) = load_prop(p, &blend, "DirectionalLightParameters")
                && p.class_name(&params.header, params.index) != "DirectionalLightOff"
            {
                let basic = params.props.strukt("Parameters").and_then(|s| s.strukt("Basic"));
                let intensity = basic.and_then(|b| b.f32("Intensity")).unwrap_or(0.0);
                let temp = basic.filter(|b| b.bool("bUseTemperature") == Some(true)).map(|b| b.f32("Temperature").unwrap_or(6500.0));
                out.sun = Some(Sun { rotator: dir.unwrap_or([-45.0, 0.0, 0.0]), intensity, temperature_k: temp });
            }
            out.sky_intensity = load_prop(p, &blend, "SkyLightParameters").and_then(|s| s.props.strukt("Parameters").and_then(|s| s.strukt("Basic")).and_then(|b| b.f32("Intensity")));
        }
        // The identity's clock: its first `TimeSourceFromDateTime`.
        if let Some(ts) = settings.and_then(|s| s.strukt("DayNightSettings")).and_then(|d| d.array("TimeSources")).and_then(|a| a.first()).and_then(Value::as_object)
            && let Ok(t) = Object::load_ref(p, da.resolve(p, ts))
            && let Some(dt) = t.props.strukt("DateTime")
        {
            let h = dt.get("Hour").and_then(|v| match v {
                Value::Int(i) => Some(*i as f32),
                _ => None,
            });
            let m = dt.get("Minute").and_then(|v| match v {
                Value::Int(i) => Some(*i as f32),
                _ => None,
            });
            // Raw clock as authored (`AmPm` kept apart: informational only, the identity's light is
            // its own sun and probe key, not this clock).
            out.hour = h.map(|h| h + m.unwrap_or(0.0) / 60.0 + if dt.name("AmPm").is_some_and(|n| n.ends_with("PM")) && h < 12.0 { 12.0 } else { 0.0 });
        }
        out
    }

    fn overrides_of(p: &Provider, level: &str, out: &mut Vec<LightOverride>) -> Result<usize> {
        let h = p.header_by_path(level)?;
        let leaf = level.rsplit('/').next().unwrap_or(level);
        let mut n = 0;
        for i in 0..h.exports.len() {
            if p.class_name(&h, i) != "BP_Environment_Light_Master_C" {
                continue;
            }
            let Ok(o) = Object::load(p, h.clone(), i) else { continue };
            let actor = h.exports[i].outer as usize;
            let Some(actor_name) = h.exports.get(actor).map(|e| e.name.clone()) else { continue };
            let Ok(a) = Object::load(p, h.clone(), actor) else { continue };
            let Some(comp) = a.props.object("LightComponent").and_then(|c| p.obj_name(a.resolve(p, c))) else { continue };
            let source = format!("{leaf}:{actor_name}.{comp}");
            let Some(Value::Map(entries)) = o.props.get("IdentityOverrides") else { continue };
            for (k, v) in entries {
                let (Some(id), Some(s)) = (k.as_name().and_then(Identity::parse), v.as_struct()) else { continue };
                let on = |f: &str| s.bool(&format!("bOverride_{f}")) == Some(true);
                out.push(LightOverride {
                    source: source.clone(),
                    identity: Some(id),
                    intensity: on("Intensity").then(|| s.f32("Intensity").unwrap_or(0.0)),
                    color: if on("Color") { rgb(s.get("LightColor")).or(Some([1.0; 3])) } else { None },
                    temperature_k: on("Temperature").then(|| s.f32("LightTemperature").unwrap_or(6500.0)),
                    attenuation_cm: on("AttenuationRadius").then(|| s.f32("AttenuationRadius")).flatten(),
                    volumetric: on("VolumetricScatteringIntensity").then(|| s.f32("VolumetricScatteringIntensity").unwrap_or(1.0)),
                });
                n += 1;
            }
        }
        Ok(n)
    }

    fn props_identity_map(props: &Properties) -> Vec<(String, i32)> {
        match props.get("IdentitySettings") {
            Some(Value::Map(m)) => m.iter().filter_map(|(k, v)| Some((k.as_name()?.to_owned(), v.as_object()?))).collect(),
            _ => vec![],
        }
    }

    /// HL's identity assets (`SanctuaryIdentitySettingsAsset`s of `BP_Sanc_Lighting_Identity_Master`), by
    /// identity; unreadable ones as notes.
    pub fn identity_assets(p: &Provider) -> Result<(Vec<(Option<Identity>, Object)>, Vec<String>)> {
        let h = p.header_by_path(MASTER)?;
        let comp = (0..h.exports.len()).find(|&i| p.class_name(&h, i) == "SanctuaryLightingIdentityMasterComponent").context("no SanctuaryLightingIdentityMasterComponent")?;
        let master = Object::load(p, h, comp)?;
        let (mut out, mut notes) = (vec![], vec![]);
        for (name, idx) in props_identity_map(&master.props) {
            match Object::load_ref(p, master.resolve(p, idx)) {
                Ok(da) => out.push((Identity::parse(&name), da)),
                Err(e) => notes.push(format!("{name}: {e:#}")),
            }
        }
        Ok((out, notes))
    }

    pub fn extract(p: &Provider, build_id: &str, default_identity: Option<Identity>) -> Result<LookData> {
        let mut data = LookData { version: DATA_VERSION, build: build_id.to_owned(), default_identity, ..Default::default() };
        let (assets, notes) = identity_assets(p)?;
        data.notes.extend(notes);
        for (id, da) in &assets {
            data.identities.push(identity_look(p, *id, da));
        }
        data.dropped = hlassets::worldindex::ror_dropped_levels(p, super::WORLD);
        // Every light override in the Room's levels.
        let rt = hlassets::export::world::rt_dir(&locate::cache_dir(build_id)?)?;
        let path = rt.join("worlds").join(hlassets::export::sanitize(super::WORLD)).join("index.json");
        let (ix, _) = hlassets::worldindex::load_or_build_separate_world(p, build_id, super::WORLD, &path, false)?;
        let mut levels: Vec<String> = ix.regions.iter().flat_map(|r| r.detail.iter().map(|l| l.trim_end_matches(".umap").to_owned())).collect();
        levels.sort();
        levels.dedup();
        for l in &levels {
            if let Err(e) = overrides_of(p, l, &mut data.overrides) {
                data.notes.push(format!("{l}: {e:#}"));
            }
        }
        data.notes.push(format!("{} identities, {} light overrides over {} levels", data.identities.len(), data.overrides.len(), levels.len()));
        Ok(data)
    }

    /// HL's player default identity (`MiscDataDynamic`, `Player` / `SanctuaryLightingIdentity`).
    pub fn hl_default_identity(install: &locate::Install) -> Option<Identity> {
        let db = hlassets::gamedb::GameDb::open(install).ok()?;
        let v: String = db
            .conn()
            .query_row("SELECT DataValue FROM MiscDataDynamic WHERE DataOwner = 'Player' AND DataName = 'SanctuaryLightingIdentity'", [], |r| r.get(0))
            .ok()?;
        Identity::parse(&v)
    }

    pub fn run() -> Result<(LookData, std::path::PathBuf)> {
        let install = locate::find_install()?;
        let p = crate::world::direct::shared_provider()?; // one provider for every first-run extractor (one install index, one bounded header cache)
        let data = extract(&p, &install.build_id, hl_default_identity(&install))?;
        let f = locate::cache_dir(&install.build_id)?.join("look").join(super::DATA_FILE);
        if let Some(d) = f.parent() {
            std::fs::create_dir_all(d)?;
        }
        hlassets::cache::write_file_atomic(&f, &serde_json::to_vec_pretty(&data)?)?;
        Ok((data, f))
    }
}

fn cached() -> Option<LookData> {
    let root = crate::world::default_root()?.join("cache");
    let f = std::fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|e| e.path().join("look").join(DATA_FILE))
        .filter_map(|f| Some((f.metadata().ok()?.modified().ok()?, f)))
        .max_by_key(|(t, _)| *t)?
        .1;
    let d: LookData = serde_json::from_slice(&std::fs::read(f).ok()?).ok()?;
    (d.version == DATA_VERSION).then_some(d)
}

type Slot = Arc<Mutex<Option<LookData>>>;
static EXTRACTED: OnceLock<Slot> = OnceLock::new();

pub struct SanctuaryLightingPlugin;

impl Plugin for SanctuaryLightingPlugin {
    fn build(&self, app: &mut App) {
        let mut res = SanctuaryLighting::default();
        if enabled() {
            match cached() {
                Some(d) => res.look = Some(Arc::new(d)),
                #[cfg(not(target_arch = "wasm32"))]
                None => {
                    let slot = EXTRACTED.get_or_init(Default::default).clone();
                    std::thread::Builder::new()
                        .name("sanctuary-lighting".into())
                        .spawn(move || match extract_impl::run() {
                            Ok((d, f)) => {
                                info!("ror lighting: extracted HL's Room of Requirement identities to {} ({})", f.display(), d.notes.last().cloned().unwrap_or_default());
                                if let Ok(mut s) = slot.lock() {
                                    *s = Some(d);
                                }
                            }
                            Err(e) => info!("ror lighting: no Room of Requirement identity data ({e:#})"),
                        })
                        .ok();
                }
                #[cfg(target_arch = "wasm32")]
                None => {}
            }
        }
        app.insert_resource(res).add_systems(Update, (take_extracted, apply_identity, select_identity_look).chain());
    }
}

fn take_extracted(mut res: ResMut<SanctuaryLighting>) {
    let Some(slot) = EXTRACTED.get() else { return };
    if let Some(d) = slot.try_lock().ok().and_then(|mut s| s.take()) {
        res.look = Some(Arc::new(d));
    }
}

/// A level point / spot light HL authored at zero intensity in a separate world, kept hidden so an
/// identity override can switch it on (`world::spawn_lights`).
#[derive(Component, Clone, Copy, Debug, Default)]
pub struct DormantLevelLight;

type OverrideLight<'a> = (
    &'a crate::render::ppv::dnlights::LevelLightSource,
    Option<&'a mut PointLight>,
    Option<&'a mut SpotLight>,
    &'a mut Visibility,
    Option<&'a mut crate::render::volfog::LightScatter>,
);

/// In the Room: the identity's sun and HL's per-identity light overrides.
#[allow(clippy::type_complexity)]
fn apply_identity(
    res: Res<SanctuaryLighting>,
    world: Option<Res<crate::dungeons::travel::CurrentWorld>>,
    mut suns: Query<(&mut DirectionalLight, &mut Transform), With<crate::world::LevelSun>>,
    mut lights: Query<OverrideLight, Without<crate::world::LevelSun>>,
    mut logged: Local<Option<(Identity, usize)>>,
) {
    let in_room = matches!(world.as_deref(), Some(crate::dungeons::travel::CurrentWorld::Dungeon(k)) if k.eq_ignore_ascii_case(WORLD));
    let (Some(id), Some(look)) = (res.identity(), res.look.as_deref()) else { return };
    if !in_room {
        *logged = None;
        return;
    }
    use crate::world::light_units::{EXPOSURE_GAIN, kelvin_rgb, local_lumens, sun_lux_separate};
    let il = look.identity(id);
    for (mut l, mut tf) in &mut suns {
        let (lux, color, dir) = match il.and_then(|i| i.sun.as_ref()) {
            Some(s) => {
                let k = kelvin_rgb(s.temperature_k.unwrap_or(6500.0));
                (sun_lux_separate(s.intensity), Color::srgb(k[0], k[1], k[2]), ue_rotator_dir(s.rotator))
            }
            None => (0.0, l.color, tf.forward().as_vec3()),
        };
        if (l.illuminance - lux).abs() > 1e-3 * lux.max(1.0) {
            l.illuminance = lux;
            l.color = color;
            l.shadow_maps_enabled = lux > 0.0;
        }
        let want = Transform::IDENTITY.looking_to(dir, Vec3::Y);
        if tf.rotation.angle_between(want.rotation) > 1e-3 {
            tf.rotation = want.rotation;
        }
    }
    let mut n = 0;
    for (src, point, spot, mut vis, scatter) in &mut lights {
        let Some(o) = look.overrides.iter().find(|o| o.identity == Some(id) && o.source == src.0) else { continue };
        n += 1;
        let Some(intensity) = o.intensity else { continue };
        let temp = o.temperature_k.map_or([1.0; 3], kelvin_rgb);
        let c = o.color.unwrap_or([1.0; 3]);
        let color = Color::srgb(c[0] * temp[0], c[1] * temp[1], c[2] * temp[2]);
        let range = o.attenuation_cm.map(|a| a * 0.01);
        let lm = |outer: Option<f32>| local_lumens(intensity, "lumens", outer);
        if let Some(mut s) = spot {
            let v = lm(Some(s.outer_angle.to_degrees()));
            if (s.intensity - v).abs() > 1e-3 * v.max(1.0) {
                s.intensity = v;
                s.color = color;
                if let Some(r) = range {
                    s.range = r;
                }
            }
        } else if let Some(mut p) = point {
            let v = lm(None);
            if (p.intensity - v).abs() > 1e-3 * v.max(1.0) {
                p.intensity = v;
                p.color = color;
                if let Some(r) = range {
                    p.range = r;
                }
            }
        }
        let want = if intensity > 0.0 { Visibility::Inherited } else { Visibility::Hidden };
        if *vis != want {
            *vis = want;
        }
        if let (Some(mut sc), Some(v)) = (scatter, o.volumetric)
            && (sc.0 - v).abs() > 1e-4
        {
            sc.0 = v;
        }
    }
    if *logged != Some((id, n)) {
        let sun = il.and_then(|i| i.sun.as_ref()).map_or("off".to_owned(), |s| format!("{:.0} UE lux -> {:.0} lux at {:?}", s.intensity, sun_lux_separate(s.intensity), s.rotator));
        info!("ror lighting: identity {id:?} (probe key {}), sun {sun}, {n} light override(s) applied; exposure gain {EXPOSURE_GAIN}", id.key());
        *logged = Some((id, n));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identities_parse_and_key_in_hl_enum_order() {
        assert_eq!(Identity::parse("ESanctuaryIdentity::Magizoologist"), Some(Identity::Magizoologist));
        assert_eq!(Identity::parse("Mzoo"), Some(Identity::Magizoologist));
        assert_eq!(Identity::parse("intro"), Some(Identity::Default));
        assert_eq!(Identity::parse("nope"), None);
        let keys: Vec<usize> = Identity::ALL.iter().map(|i| i.key()).collect();
        assert_eq!(keys, vec![0, 1, 2, 3, 4]);
        assert_eq!(Identity::HL_DEFAULT.key(), 3);
    }

    #[test]
    fn only_the_rooms_identity_volumes_take_the_identity_key() {
        let id = Some(Identity::Magizoologist);
        assert_eq!(probe_key(Some("Sanctuary"), 5, id), Some(3));
        assert_eq!(probe_key(Some("sanctuary"), 5, id), Some(3));
        // RoHT's single-key volumes, other worlds, the Overland's 11 time keys: the clock as before.
        assert_eq!(probe_key(Some("Sanctuary"), 1, id), None);
        assert_eq!(probe_key(Some("Azkaban_Dungeon"), 5, id), None);
        assert_eq!(probe_key(None, 11, id), None);
        assert_eq!(probe_key(Some("Sanctuary"), 5, None), None);
    }

    #[test]
    fn room_sky_only_in_the_room_and_for_a_lit_identity() {
        let look = LookData {
            identities: vec![
                IdentityLook { identity: Some(Identity::Magizoologist), sky_intensity: Some(2.0), ..Default::default() },
                IdentityLook { identity: Some(Identity::Potioneer), sky_intensity: None, ..Default::default() },
            ],
            default_identity: Some(Identity::Magizoologist),
            ..Default::default()
        };
        let r = SanctuaryLighting { look: Some(Arc::new(look)), room: None };
        if enabled() && env_identity().is_none() {
            assert_eq!(r.room_sky(Some("Sanctuary")), Some(2.0));
        }
        assert_eq!(r.room_sky(Some("Azkaban_Dungeon")), None);
        assert_eq!(r.room_sky(None), None);
        assert_eq!(SanctuaryLighting::default().room_sky(Some("Sanctuary")), None, "no HL data: no sky term");
    }

    #[test]
    fn ue_rotator_matches_the_exported_sun() {
        // SUB_Global_Light's InternalDirectionalLight: rotator (2.566, -137.82, 0) was exported as a
        // Bevy light shining along (-0.740, 0.045, -0.671).
        let d = ue_rotator_dir([2.5663273, -137.82137, 0.0]);
        assert!((d - Vec3::new(-0.740, 0.045, -0.671)).length() < 2e-3, "{d}");
        // The Magizoologist's sun (pitch -30) shines downwards.
        assert!(ue_rotator_dir([-30.0, 138.804, 16.65]).y < -0.49);
    }

    #[test]
    fn apply_identity_initialises_and_lights_the_room() {
        use crate::dungeons::travel::CurrentWorld;
        use crate::render::ppv::dnlights::LevelLightSource;
        let mut app = App::new();
        let look = LookData {
            version: DATA_VERSION,
            default_identity: Some(Identity::Magizoologist),
            identities: vec![IdentityLook { identity: Some(Identity::Magizoologist), sun: Some(Sun { rotator: [-30.0, 138.8, 0.0], intensity: 100_000.0, temperature_k: None }), ..Default::default() }],
            overrides: vec![LightOverride { source: "SUB_Study_Hub_Light:SpotLight6.LightComponent0".into(), identity: Some(Identity::Magizoologist), intensity: Some(2.0e6), attenuation_cm: Some(6500.0), ..Default::default() }],
            ..Default::default()
        };
        app.add_plugins(MinimalPlugins).insert_resource(SanctuaryLighting { look: Some(Arc::new(look)), room: None }).insert_resource(CurrentWorld::Dungeon("Sanctuary".into())).add_systems(Update, apply_identity);
        let sun = app.world_mut().spawn((crate::world::LevelSun, DirectionalLight { illuminance: 186.0, ..default() }, Transform::default())).id();
        let spot = app.world_mut().spawn((LevelLightSource("SUB_Study_Hub_Light:SpotLight6.LightComponent0".into()), SpotLight { intensity: 0.0, outer_angle: 45f32.to_radians(), ..default() }, Visibility::Hidden, DormantLevelLight)).id();
        let other = app.world_mut().spawn((LevelLightSource("SUB_Study_Hub_Light:SpotLight7.LightComponent0".into()), SpotLight { intensity: 5.0, ..default() }, Visibility::Inherited)).id();
        app.update();
        let l = app.world().get::<DirectionalLight>(sun).unwrap();
        if enabled() {
            assert!((l.illuminance - 100_000.0 * crate::world::light_units::EXPOSURE_GAIN).abs() < 1.0);
            assert!(app.world().get::<Transform>(sun).unwrap().forward().y < -0.49);
            let s = app.world().get::<SpotLight>(spot).unwrap();
            assert!(s.intensity > 1.0e5 && (s.range - 65.0).abs() < 1e-3);
            assert_eq!(*app.world().get::<Visibility>(spot).unwrap(), Visibility::Inherited);
        }
        assert_eq!(app.world().get::<SpotLight>(other).unwrap().intensity, 5.0, "no override: untouched");
        // Outside the Room nothing is touched.
        app.insert_resource(CurrentWorld::Overland);
        app.world_mut().get_mut::<DirectionalLight>(sun).unwrap().illuminance = 7.0;
        app.update();
        assert_eq!(app.world().get::<DirectionalLight>(sun).unwrap().illuminance, 7.0);
    }
}
