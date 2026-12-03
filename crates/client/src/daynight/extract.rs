//! Reads HL's day/night data from the install (`openhl assets daynight`, or in the
//! background on the first run): the curves and rig parameters ([`DayNightData`]),
//! the star catalog (`/NiagaraStarField/DT_StarCatalog`, stars to magnitude
//! [`STAR_MAG_LIMIT`]) and the moon / Milky Way textures, into
//! `%LOCALAPPDATA%\OpenHL\cache\<build>\daynight\`.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use hlassets::{
    locate,
    props::{Properties, Value},
    provider::Provider,
    zen::Object,
};

use super::curves::{CURVES, Curve, DayNightData, Interp, Key};

/// Faintest star kept (HL's catalog goes to ~7.9; the naked-eye limit is ~6.5).
pub const STAR_MAG_LIMIT: f32 = 6.5;
pub const DATA_FILE: &str = "daynight.json";
pub const STARS_FILE: &str = "stars.bin";
pub const MOON_FILE: &str = "moon.png";
pub const MILKY_WAY_FILE: &str = "milkyway.png";

const EPHEMERIS: &str = "/Game/Environment/DayNightSky/Overland/DA_Overland_Ephemeris_Basis";
const DAY_RIG: &str = "/Game/Environment/DayNightSky/Overland/DA_DayLightRig_Overland";
const NIGHT_RIG: &str = "/Game/Environment/DayNightSky/Overland/DA_NightLightRig_Overland";
const SLOTS: &str = "/Game/Environment/DayNightSky/Overland/DA_TimeSourceSlotSetup_Overland";
const DEFAULTS: &str = "/Game/Environment/GlobalLightRig/Overland/DA_LightingDefaults_Overland";
const STAR_CATALOG: &str = "/NiagaraStarField/DT_StarCatalog";
const MOON_TEX: &str = "/DayNight/Moon/T_MoonSquare_NASA_D_NoMip";
const MILKY_WAY_TEX: &str = "/DayNight/MilkyWay/T_MilkyWayStripe_D";

/// The newest `%LOCALAPPDATA%\OpenHL\cache\*\daynight` holding a `daynight.json`.
pub fn find_cached() -> Option<PathBuf> {
    let root = crate::world::default_root()?.join("cache");
    std::fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|e| e.path().join("daynight"))
        .filter_map(|d| Some((d.join(DATA_FILE).metadata().ok()?.modified().ok()?, d)))
        .max_by_key(|(t, _)| *t)
        .map(|(_, d)| d)
}

/// Opens the install and writes everything into [`out_dir`]. Returns the directory.
pub fn run() -> Result<PathBuf> {
    let install = locate::find_install()?;
    let p = crate::world::direct::shared_provider()?; // one provider for every first-run extractor (one install index, one bounded header cache)
    let dir = locate::cache_dir(&install.build_id)?.join("daynight");
    std::fs::create_dir_all(&dir)?;
    let mut data = read_data(&p)?;
    data.build = install.build_id.clone();
    std::fs::write(dir.join(DATA_FILE), serde_json::to_vec_pretty(&data)?)?;
    let stars = read_stars(&p)?;
    std::fs::write(dir.join(STARS_FILE), &stars)?;
    for (tex, file) in [(MOON_TEX, MOON_FILE), (MILKY_WAY_TEX, MILKY_WAY_FILE)] {
        if let Err(e) = write_png(&p, tex, &dir.join(file)) {
            eprintln!("daynight: {tex}: {e:#}");
        }
    }
    Ok(dir)
}

/// The main export of a package (named like the package), else its first export.
pub(crate) fn main_object(p: &Provider, pkg: &str) -> Result<Object> {
    let h = p.header_by_path(pkg).with_context(|| pkg.to_owned())?;
    let leaf = pkg.rsplit('/').next().unwrap_or(pkg);
    let i = (0..h.exports.len()).find(|&i| h.exports[i].name.eq_ignore_ascii_case(leaf)).unwrap_or(0);
    Object::load(p, h.clone(), i).with_context(|| format!("{pkg}: export {i}"))
}

pub(crate) fn curve_keys(props: &Properties) -> Vec<Key> {
    props
        .strukt("FloatCurve")
        .or_else(|| props.strukt("FloatCurves"))
        .and_then(|c| c.array("Keys"))
        .unwrap_or(&[])
        .iter()
        .filter_map(Value::as_struct)
        .map(|k| {
            let f = |n: &str| k.f32(n).unwrap_or(0.0);
            let interp = match k.name("InterpMode").unwrap_or("RCIM_Cubic").rsplit("::").next().unwrap_or("") {
                "RCIM_Linear" => Interp::Linear,
                "RCIM_Constant" => Interp::Constant,
                _ => Interp::Cubic,
            };
            Key(f("Time"), f("Value"), f("ArriveTangent"), f("LeaveTangent"), interp)
        })
        .collect()
}

pub fn read_data(p: &Provider) -> Result<DayNightData> {
    let mut d = DayNightData::default();
    for (role, asset) in CURVES {
        match main_object(p, asset) {
            Ok(o) => {
                let keys = curve_keys(&o.props);
                if keys.is_empty() {
                    eprintln!("daynight: {asset}: no curve keys");
                }
                d.curves.insert((*role).to_owned(), Curve { asset: (*asset).to_owned(), keys });
            }
            Err(e) => eprintln!("daynight: {e:#}"),
        }
    }
    if let Ok(o) = main_object(p, EPHEMERIS)
        && let Some(t) = o.props.strukt("TopographicObserver")
    {
        d.latitude_deg = t.f32("LatitudeDegrees").unwrap_or(d.latitude_deg);
        d.azimuth_offset_deg = t.f32("WorldAzimuthOffsetDegrees").unwrap_or(0.0);
    }
    if let Ok(o) = main_object(p, DAY_RIG)
        && let Some(l) = o.props.strukt("Sun").and_then(|s| s.strukt("DirectionalLight"))
    {
        d.sun_lux = l.f32("Intensity").unwrap_or(d.sun_lux);
        d.sun_temperature_k = l.f32("Temperature").unwrap_or(d.sun_temperature_k);
    }
    if let Ok(o) = main_object(p, NIGHT_RIG)
        && let Some(l) = o.props.strukt("FullMoon").and_then(|s| s.strukt("DirectionalLight"))
    {
        d.moon_lux = l.f32("Intensity").unwrap_or(d.moon_lux);
        d.moon_temperature_k = l.f32("Temperature").unwrap_or(d.moon_temperature_k);
        if let Some(c) = l.get("LightColor").and_then(Value::as_color) {
            d.moon_color = [c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0];
        }
    }
    if let Ok(o) = main_object(p, SLOTS) {
        for s in o.props.array("SlotTimes").unwrap_or(&[]).iter().filter_map(Value::as_struct) {
            let (Some(name), Some(t)) = (s.name("Name"), s.strukt("Time")) else { continue };
            let h = t.i32("Hour").unwrap_or(0) % 12;
            let pm = t.name("AmPm").is_some_and(|a| a.ends_with("PM"));
            d.slots.insert(name.to_owned(), ((h + if pm { 12 } else { 0 }) * 60 + t.i32("Minute").unwrap_or(0)) as f32);
        }
    }
    // Custom blendables are sub-objects of the defaults asset.
    if let Ok(h) = p.header_by_path(DEFAULTS) {
        for i in 0..h.exports.len() {
            if !h.exports[i].name.starts_with("GlobalLightingCustomBlendablesValueScalar") {
                continue;
            }
            if let Ok(o) = Object::load(p, h.clone(), i)
                && let (Some(n), Some(v)) = (o.props.strukt("Name").and_then(|n| n.name("Name")), o.props.f32("Value"))
            {
                d.blendables.insert(n.to_owned(), v);
            }
        }
    }
    Ok(d)
}

/// `[ra, dec, temperature K, magnitude]` f32 LE per star, brightest first.
pub fn read_stars(p: &Provider) -> Result<Vec<u8>> {
    let rows = hlassets::decode::datatable::rows(p, STAR_CATALOG)?;
    let mut stars: Vec<[f32; 4]> = rows
        .iter()
        .filter_map(|(_, r)| Some([r.f32("RightAscention")?, r.f32("Declination")?, r.f32("Temperature").unwrap_or(6000.0), r.f32("Magnitude")?]))
        .filter(|s| s[3] <= STAR_MAG_LIMIT)
        .collect();
    stars.sort_by(|a, b| a[3].total_cmp(&b[3]));
    Ok(stars.iter().flat_map(|s| s.iter().flat_map(|x| x.to_le_bytes())).collect())
}

fn write_png(p: &Provider, tex: &str, out: &Path) -> Result<()> {
    let x = hlassets::decode::texture::decode(p, tex)?;
    let img = hlassets::export::texture::decode_rgba(&x)?;
    let rgba = bevy::image::Image::new(
        bevy::render::render_resource::Extent3d { width: img.w, height: img.h, depth_or_array_layers: 1 },
        bevy::render::render_resource::TextureDimension::D2,
        img.d.clone(),
        bevy::render::render_resource::TextureFormat::Rgba8UnormSrgb,
        bevy::asset::RenderAssetUsages::MAIN_WORLD,
    );
    rgba.try_into_dynamic().map_err(|e| anyhow::anyhow!("{e:?}"))?.save(out)?;
    Ok(())
}
