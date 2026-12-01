//! HL's volumetric-cloud presets per weather (atmos v7; missed-details §6 "Atmos v6, part 2").
//!
//! [V] Every open-world weather sequence (`/Weather/Sequences/WEA_*_SR`) carries a
//! `SceneAction_WeatherSequenceCloudsPresetDataTable` whose `Preset.RowName` picks a row of
//! `/AvaRenderTech/VolumetricClouds/PresetTables/D_VolumetricCloudsPresets`, plus (most of them) a
//! `SceneAction_WeatherSequenceCloudsWindParams` (`WindSpeed`, `WeatherSpeed`, `HighAltitudeSpeed`):
//!
//! | kind | sequence | preset row | WindSpeed |
//! |---|---|---|---|
//! | Clear | WEA_Clear_SR | none (the level's own layer stays) | none |
//! | Overcast | WEA_Overcast_01_SR | CLO_Cumulus_MidOvercast | (−1, 0.5) |
//! | OvercastWindy | WEA_Overcast_Windy_01_SR | CLO_Cumulus_MidOvercast | (−2, 1) |
//! | OvercastHeavy | WEA_Overcast_Heavy_01_SR | CLO_Cumulus_HeavyOvercast | (−1, 0.5) |
//! | LightRain | WEA_LightRain_01_SR | CLO_Cumulus_LightRain | (−1, 0.5) |
//! | Misty | WEA_Misty_01_SR | CLO_Cumulus_Misty | (−1, 0.5) |
//! | Storm | WEA_Stormy_01_SR | CLO_Cumulus_Stormy | (−2, 1) |
//! | StoryStorm | WEA_FIG_07_Storm_SR | CLO_Cumulus_HeavyOvercast | none |
//!
//! The level's own cloud layer (coverage 0.715, density 130, docs/design/visuals.md) is the
//! `CLO_Cumulus_HeavyOvercast` row ([`LEVEL_ROW`]), so `render::clouds`' stand-in constants were
//! fitted to it. The preset therefore reaches `clouds.rs` as **ratios against that row**
//! ([`CloudSky`]): Clear (no preset action, as HL) and the default stay exactly as before.
//!
//! Per row: `WeatherCoverage.Chance` → coverage; `Detail.Density` × the cloud-type LUT's column
//! (`OverrideTypeLut`, X = `WeatherType.Chance`, Y = layer height top→bottom, R = density; all the
//! CLO_Cumulus_* rows use `T_VolumetricCloudsTypeLUT_Cumulus2`) × `LayerVerticalHeight` → the
//! column's optical depth; the LUT column's top → the slab's thickness. The weather-map noise
//! (Perlin/Worley scales, `Focus`), erosion, anvil and the high-altitude layer have no counterpart
//! in the 2D slab stand-in [I: not ported]. Wind = |WindSpeed| against the level row's
//! sequence (−1, 0.5) [I: magnitude only; the stand-in's direction is its own]; sequences with no
//! wind action keep the level's.
//!
//! Blend: HL plays the preset action over the sequence's blend-in; ours eases the ratios with the
//! server weather's half-life ([`HALF_LIFE`], `server::weather` BLEND_HALF_LIFE) [I].
//!
//! Data: `look/cloudpresets.json` ([`DATA_VERSION`]), extracted in the background on the first
//! launch and picked up as soon as it lands (no restart). Missing data = ratios 1 (unchanged sky).

use std::sync::{Arc, OnceLock};

use bevy::prelude::*;
use serde::{Deserialize, Serialize};
use shared::weather::WeatherKind;

pub const DATA_FILE: &str = "cloudpresets.json";
pub const DATA_VERSION: u32 = 1;
pub const TABLE: &str = "/AvaRenderTech/VolumetricClouds/PresetTables/D_VolumetricCloudsPresets";
/// The level's own layer (see module doc): the baseline every ratio is taken against.
pub const LEVEL_ROW: &str = "CLO_Cumulus_HeavyOvercast";
/// The level row's sequence wind (`WEA_Overcast_Heavy_01_SR` `WindSpeed`).
const LEVEL_WIND: [f32; 2] = [-1.0, 0.5];
/// Seconds; the server weather's cross-fade half-life.
pub const HALF_LIFE: f32 = 25.0;

/// HL's sequence for each kind.
pub fn sequence(kind: WeatherKind) -> &'static str {
    match kind {
        WeatherKind::Clear => "WEA_Clear_SR",
        WeatherKind::Overcast => "WEA_Overcast_01_SR",
        WeatherKind::OvercastWindy => "WEA_Overcast_Windy_01_SR",
        WeatherKind::OvercastHeavy => "WEA_Overcast_Heavy_01_SR",
        WeatherKind::LightRain => "WEA_LightRain_01_SR",
        WeatherKind::Misty => "WEA_Misty_01_SR",
        WeatherKind::Storm => "WEA_Stormy_01_SR",
        WeatherKind::StoryStorm => "WEA_FIG_07_Storm_SR",
        WeatherKind::Snow => "WEA_Snow_01_SR",
    }
}

/// One `D_VolumetricCloudsPresets` row (the fields the stand-in can use) and its type-LUT column.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PresetRow {
    pub name: String,
    /// `WeatherCoverage.Chance`.
    pub coverage: f32,
    /// `WeatherType.Chance` (the type LUT's X).
    pub cloud_type: f32,
    /// `Detail.Density`.
    pub density: f32,
    /// `Detail.LayerVerticalHeight`.
    pub vertical_height: f32,
    /// `OverrideTypeLut` package, if any.
    pub type_lut: Option<String>,
    /// The LUT column at `cloud_type`: mean R over the layer height (0..1) and the top of the
    /// cloudy part (fraction of the layer, R > 0.05). None without a LUT.
    pub column: Option<(f32, f32)>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SequenceClouds {
    pub sequence: String,
    /// The enabled preset action's row, if the sequence has one.
    pub preset: Option<String>,
    /// `WindParams.WindSpeed` (x, y), if the sequence has a wind action.
    pub wind: Option<[f32; 2]>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CloudPresetData {
    pub version: u32,
    pub build: String,
    pub rows: Vec<PresetRow>,
    pub sequences: Vec<SequenceClouds>,
}

/// What `render::clouds` multiplies its level-fitted constants by (1 = the level's layer).
#[derive(Resource, Clone, Copy, Debug, PartialEq)]
pub struct CloudSky {
    /// Coverage (the stand-in's coverage threshold).
    pub cover: f32,
    /// Extinction per metre.
    pub density: f32,
    /// Slab thickness (base fixed, top moves).
    pub thickness: f32,
    /// Wind speed.
    pub wind: f32,
}

impl Default for CloudSky {
    fn default() -> Self {
        CloudSky { cover: 1.0, density: 1.0, thickness: 1.0, wind: 1.0 }
    }
}

impl CloudSky {
    fn lerp(self, o: CloudSky, k: f32) -> CloudSky {
        let l = |a: f32, b: f32| a + (b - a) * k;
        CloudSky { cover: l(self.cover, o.cover), density: l(self.density, o.density), thickness: l(self.thickness, o.thickness), wind: l(self.wind, o.wind) }
    }
}

impl CloudPresetData {
    fn row(&self, name: &str) -> Option<&PresetRow> {
        self.rows.iter().find(|r| r.name.eq_ignore_ascii_case(name))
    }

    /// The ratios for `kind` (see module doc); None if the level row is missing.
    pub fn target(&self, kind: WeatherKind) -> Option<CloudSky> {
        let base = self.row(LEVEL_ROW)?;
        let seq = self.sequences.iter().find(|s| s.sequence == sequence(kind));
        let row = seq.and_then(|s| s.preset.as_deref()).and_then(|n| self.row(n)).unwrap_or(base);
        let (mean0, top0) = base.column.unwrap_or((1.0, 1.0));
        let (mean, top) = row.column.unwrap_or((mean0, top0));
        let thickness = (top * row.vertical_height) / (top0 * base.vertical_height).max(1e-3);
        // Column optical depth ∝ Density × LUT mean × vertical height; the slab spreads it over
        // `thickness`.
        let depth = (row.density * mean * row.vertical_height) / (base.density * mean0 * base.vertical_height).max(1e-3);
        let len = |w: [f32; 2]| (w[0] * w[0] + w[1] * w[1]).sqrt();
        let wind = seq.and_then(|s| s.wind).map_or(1.0, |w| len(w) / len(LEVEL_WIND));
        Some(CloudSky {
            cover: row.coverage / base.coverage.max(1e-3),
            density: depth / thickness.max(1e-3),
            thickness: thickness.max(0.05),
            wind,
        })
    }
}

// ---------------------------------------------------------------------------
// Extraction
// ---------------------------------------------------------------------------

#[cfg(not(target_arch = "wasm32"))]
mod extract_impl {
    use anyhow::{Context, Result};
    use hlassets::{props::Properties, provider::Provider, zen::Object};

    use super::{CloudPresetData, DATA_VERSION, PresetRow, SequenceClouds, TABLE, sequence};
    use shared::weather::WeatherKind;

    /// Mean R and the top of R > 0.05 (fraction of the layer) of the LUT column at `x` (0..1).
    /// The LUT's Y runs from the layer top (row 0) to its bottom.
    pub fn lut_column(w: u32, h: u32, rgba: &[u8], x: f32) -> Option<(f32, f32)> {
        if w == 0 || h < 2 || rgba.len() < (w * h * 4) as usize {
            return None;
        }
        let col = ((x.clamp(0.0, 1.0) * (w - 1) as f32).round() as u32).min(w - 1);
        let r = |y: u32| rgba[((y * w + col) * 4) as usize] as f32 / 255.0;
        let mean = (0..h).map(r).sum::<f32>() / h as f32;
        let top = (0..h).find(|&y| r(y) > 0.05).map_or(0.0, |y| (h - 1 - y) as f32 / (h - 1) as f32);
        Some((mean, top))
    }

    fn chance(p: &Properties, s: &str) -> Option<f32> {
        p.strukt(s)?.f32("Chance")
    }

    fn sequence_clouds(p: &Provider, name: &str) -> Result<SequenceClouds> {
        let path = format!("/Weather/Sequences/{name}");
        let h = p.header_by_path(&path)?;
        let mut out = SequenceClouds { sequence: name.to_owned(), preset: None, wind: None };
        for i in 0..h.exports.len() {
            let class = p.class_name(&h, i);
            let preset = class.contains("CloudsPresetDataTable");
            let wind = class.contains("CloudsWindParams");
            if !preset && !wind {
                continue;
            }
            let o = Object::load(p, h.clone(), i)?;
            if o.props.bool("Enabled") == Some(false) {
                continue;
            }
            if preset && out.preset.is_none() {
                out.preset = o.props.strukt("Preset").and_then(|s| s.name("RowName")).map(str::to_owned);
            }
            if wind && out.wind.is_none() {
                out.wind = o.props.strukt("WindParams").and_then(|s| s.vector("WindSpeed")).map(|v| [v[0], v[1]]);
            }
        }
        Ok(out)
    }

    fn extract(p: &Provider, build_id: &str) -> Result<CloudPresetData> {
        let h = p.header_by_path(TABLE)?;
        let mut luts: std::collections::HashMap<String, Option<hlassets::decode::bcn::Rgba>> = Default::default();
        let mut rows = Vec::new();
        for (name, props) in hlassets::decode::datatable::rows(p, TABLE).context("cloud preset table")? {
            let detail = props.strukt("Detail");
            let type_lut = props.object("OverrideTypeLut").filter(|&i| i != 0).and_then(|i| p.obj_package_path(p.resolve_package_index(&h, i)));
            let cloud_type = chance(&props, "WeatherType").unwrap_or(0.0);
            let column = type_lut.as_ref().and_then(|path| {
                let img = luts
                    .entry(path.clone())
                    .or_insert_with(|| hlassets::decode::texture::decode(p, path).ok().and_then(|t| hlassets::export::texture::decode_rgba(&t).ok()))
                    .as_ref()?;
                lut_column(img.w, img.h, &img.d, cloud_type)
            });
            rows.push(PresetRow {
                name,
                coverage: chance(&props, "WeatherCoverage").unwrap_or(0.0),
                cloud_type,
                density: detail.and_then(|d| d.f32("Density")).unwrap_or(0.0),
                vertical_height: detail.and_then(|d| d.f32("LayerVerticalHeight")).unwrap_or(1.0),
                type_lut,
                column,
            });
        }
        let mut sequences = Vec::new();
        for k in WeatherKind::ROTATION {
            let s = sequence(k);
            if sequences.iter().any(|x: &SequenceClouds| x.sequence == s) {
                continue;
            }
            sequences.push(sequence_clouds(p, s).with_context(|| s.to_owned())?);
        }
        Ok(CloudPresetData { version: DATA_VERSION, build: build_id.to_owned(), rows, sequences })
    }

    pub fn run() -> Result<(std::path::PathBuf, CloudPresetData)> {
        let install = hlassets::locate::find_install()?;
        let p = Provider::for_install(&install)?;
        let data = extract(&p, &install.build_id)?;
        let dir = hlassets::locate::cache_dir(&install.build_id)?.join("look");
        std::fs::create_dir_all(&dir).context("look cache dir")?;
        let f = dir.join(super::DATA_FILE);
        std::fs::write(&f, serde_json::to_vec_pretty(&data)?)?;
        Ok((f, data))
    }
}

pub fn load_cached() -> Option<CloudPresetData> {
    let root = crate::world::default_root()?.join("cache");
    let f = std::fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|e| e.path().join("look").join(DATA_FILE))
        .filter_map(|f| Some((f.metadata().ok()?.modified().ok()?, f)))
        .max_by_key(|(t, _)| *t)
        .map(|(_, f)| f)?;
    let d: CloudPresetData = serde_json::from_slice(&std::fs::read(&f).ok()?).ok()?;
    (d.version == DATA_VERSION).then_some(d)
}

/// Filled by the background extraction when the cache had no data.
static EXTRACTED: OnceLock<Arc<CloudPresetData>> = OnceLock::new();

pub fn enabled() -> bool {
    !std::env::var("OPENHL_CLOUD_PRESETS").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off"))
}

// ---------------------------------------------------------------------------
// Runtime
// ---------------------------------------------------------------------------

#[derive(Resource, Default)]
pub(super) struct Presets(Option<Arc<CloudPresetData>>);

fn setup(mut commands: Commands) {
    if !enabled() {
        info!("clouds: weather presets off (OPENHL_CLOUD_PRESETS=0)");
        commands.insert_resource(Presets(None));
        return;
    }
    if let Some(d) = load_cached() {
        info!("clouds: HL cloud presets ({} rows, {} sequences)", d.rows.len(), d.sequences.len());
        commands.insert_resource(Presets(Some(Arc::new(d))));
        return;
    }
    commands.insert_resource(Presets(None));
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::Builder::new()
        .name("cloudpresets-extract".into())
        .spawn(|| match extract_impl::run() {
            Ok((f, d)) => {
                info!("clouds: extracted HL's cloud presets to {}", f.display());
                let _ = EXTRACTED.set(Arc::new(d));
            }
            Err(e) => info!("clouds: no HL cloud presets ({e:#}); the level's layer only"),
        })
        .ok();
}

pub(super) fn ease_sky(time: Res<Time<Real>>, weather: Res<super::Weather>, mut presets: ResMut<Presets>, mut sky: ResMut<CloudSky>, mut last: Local<Option<WeatherKind>>) {
    if presets.0.is_none()
        && let Some(d) = EXTRACTED.get()
    {
        presets.0 = Some(d.clone());
    }
    let Some(data) = presets.0.as_ref() else { return };
    let kind = weather.0.kind;
    let Some(target) = data.target(kind) else { return };
    if *last != Some(kind) {
        info!(
            "clouds: {kind:?} → {} (cover ×{:.2}, density ×{:.2}, thickness ×{:.2}, wind ×{:.2})",
            data.sequences.iter().find(|s| s.sequence == sequence(kind)).and_then(|s| s.preset.as_deref()).unwrap_or(LEVEL_ROW),
            target.cover,
            target.density,
            target.thickness,
            target.wind
        );
        *last = Some(kind);
    }
    let k = 1.0 - 0.5f32.powf(time.delta_secs() / HALF_LIFE);
    let next = sky.lerp(target, k);
    if next != *sky {
        *sky = next;
    }
}

/// Resources + the startup load; [`ease_sky`] runs in `weather`'s chain right after its `ease`.
pub fn plugin(app: &mut App) {
    app.init_resource::<CloudSky>().init_resource::<Presets>().add_systems(Startup, setup);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(name: &str, coverage: f32, density: f32, column: (f32, f32)) -> PresetRow {
        PresetRow { name: name.into(), coverage, cloud_type: 0.0, density, vertical_height: 1.1, type_lut: None, column: Some(column) }
    }

    /// HL's rows (D_VolumetricCloudsPresets; LUT columns of T_VolumetricCloudsTypeLUT_Cumulus2
    /// measured at each row's WeatherType.Chance).
    fn data() -> CloudPresetData {
        let seq = |s: &str, p: Option<&str>, w: Option<[f32; 2]>| SequenceClouds { sequence: s.into(), preset: p.map(Into::into), wind: w };
        CloudPresetData {
            version: DATA_VERSION,
            build: "t".into(),
            rows: vec![row(LEVEL_ROW, 0.715237, 130.0, (0.431, 0.756)), row("CLO_Cumulus_Stormy", 0.581903, 100.0, (0.756, 0.976))],
            sequences: vec![seq("WEA_Clear_SR", None, None), seq("WEA_Stormy_01_SR", Some("CLO_Cumulus_Stormy"), Some([-2.0, 1.0]))],
        }
    }

    #[test]
    fn clear_keeps_the_level_layer() {
        assert_eq!(data().target(WeatherKind::Clear), Some(CloudSky::default()));
        // A sequence absent from the data also falls back to the level layer.
        assert_eq!(data().target(WeatherKind::Misty), Some(CloudSky::default()));
    }

    #[test]
    fn storm_is_taller_thicker_and_windier() {
        let s = data().target(WeatherKind::Storm).unwrap();
        assert!((s.cover - 0.581903 / 0.715237).abs() < 1e-4, "{s:?}");
        assert!((s.thickness - 0.976 / 0.756).abs() < 1e-3, "{s:?}");
        // Column optical depth: (100 × 0.756) / (130 × 0.431) ≈ 1.35× the level's.
        assert!(((s.density * s.thickness) - (100.0 * 0.756) / (130.0 * 0.431)).abs() < 1e-3, "{s:?}");
        assert!((s.wind - 2.0).abs() < 1e-4, "{s:?}");
    }

    #[test]
    fn lut_column_reads_top_down() {
        // 1 × 4: rows 0..1 empty (top), rows 2..3 full (bottom half).
        let px = [0u8, 0, 0, 255, 0, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255];
        let (mean, top) = extract_impl::lut_column(1, 4, &px, 0.5).unwrap();
        assert!((mean - 0.5).abs() < 1e-6 && (top - 1.0 / 3.0).abs() < 1e-6, "{mean} {top}");
    }

    #[test]
    fn ease_sky_initialises_in_world() {
        let mut world = World::new();
        world.init_resource::<Time<Real>>();
        world.init_resource::<super::super::Weather>();
        world.insert_resource(Presets(Some(Arc::new(data()))));
        world.init_resource::<CloudSky>();
        let id = world.register_system(ease_sky);
        world.run_system(id).unwrap();
    }
}
