//! Placed ambience emitters (docs/design/polish-ledger.md "Atmosphere"): HL's world is full of
//! `AkAmbientSound` actors and `AkComponent`s carrying an `AkAudioEvent` (wind in the pines, grass
//! rustle, water drips, rain on bushes, crowd murmur, library creaks, ...) with `innerRadius` /
//! `outerRadius` attenuation in cm. ~12,000 components in 1,184 maps; the Overland ones live in the
//! `CO_xx_Audio` sub-levels at absolute positions. This sweep reads them like
//! [`super::gathering`] reads its points; the client plays them near the listener
//! (`sfx::emitters`). The Wwise event is kept as its package path
//! (`/Game/WWise/Events/Ambience/AmbientSounds/Grassland/Amb3D_Grass_Play`).

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::decode::level::{Gatherer, Options};
use crate::decode::math::{D3, Xf};
use crate::provider::Provider;
use crate::zen::ObjRef;

/// Bump when the record layout or the sweep's rules change (invalidates caches).
/// 3 (rc84): HL's audio-only WorldFX presets are swept too ([`scan`]; 2 missed their
/// object-reference `SFXAudioEvent`). 4 (rc113): the levels HL streams in with a transform are
/// placed with the world index's hints ([`scan_placed`]), as the rooms since rc111.
pub const VERSION: u32 = 4;

/// Radius used when the component leaves it at the engine default (cm).
pub const DEFAULT_OUTER_CM: f32 = 3000.0;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Emitter {
    /// Event package path (`/Game/WWise/Events/Ambience/...`).
    pub event: String,
    /// The umap it is placed in (for the log).
    pub level: String,
    /// World position, UE centimetres.
    pub ue: [f64; 3],
    pub inner_cm: f32,
    pub outer_cm: f32,
    /// A WorldFX preset's time rule (`OnlyDay`, `OnlyNight`); empty = always.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub rule: String,
}

#[derive(Serialize, Deserialize)]
struct Cache {
    version: u32,
    emitters: Vec<Emitter>,
    /// rc113: how many streaming hints placed the sweep; 0 = none.
    #[serde(default)]
    hints: usize,
}

/// Events worth playing as placed ambience.
fn wanted(event: &str) -> bool {
    event.contains("/WWise/Events/Ambience")
}

/// One WorldFX preset row's sound (`DT_WorldFXPreset_*` rows with an `SFXAudioEvent`).
struct PresetAudio {
    row: String,
    event: String,
    rule: String,
    outer: f32,
    inner: f32,
}

/// The rows of WorldFX preset table `table` that name a sound. `SFXAudioEvent` is an object
/// reference (an import of the table's package), resolved through the table's own header.
fn preset_audio_rows(p: &Provider, table: &str) -> Vec<PresetAudio> {
    let (Ok(h), Ok(rows)) = (p.header_by_path(table), crate::decode::datatable::rows(p, table)) else { return vec![] };
    rows.into_iter()
        .filter_map(|(row, props)| {
            let event = match props.get("SFXAudioEvent") {
                Some(v) if v.as_soft().is_some() => v.as_soft().map(str::to_owned),
                Some(v) => v.as_object().filter(|i| *i != 0).and_then(|i| p.obj_package_path(p.resolve_package_index(&h, i))),
                None => None,
            }?;
            let event = event.split('.').next().unwrap_or(&event).to_owned();
            if event.is_empty() || event == "None" {
                return None;
            }
            let rule = props.strukt("Rule").and_then(|s| s.name("Name")).filter(|n| *n != "None").unwrap_or_default().to_owned();
            let outer = props.f32("SFXOuterRadius").filter(|v| *v > 0.0).unwrap_or(DEFAULT_OUTER_CM);
            let inner = props.f32("SFXInnerRadius").filter(|v| *v > 0.0).unwrap_or(outer * 0.5).min(outer);
            Some(PresetAudio { row, event, rule, outer, inner })
        })
        .collect()
}

/// Sweeps every map for placed ambience emitters.
pub fn scan(p: &Provider) -> Result<Vec<Emitter>> {
    scan_placed(p, Default::default())
}

/// rc113: [`scan`] with the world index's streaming hints ([`super::ak_rooms::streamer_hints`]).
/// Without them the emitters of the 32 levels HL streams in with a transform (the Restricted
/// Library's, the Grand Staircase's, every Hogsmeade interior's rain on the roof) sat at their
/// own local coordinates, ~6 km from the castle, and were never heard.
pub fn scan_placed(p: &Provider, hints: HashMap<String, String>) -> Result<Vec<Emitter>> {
    use rayon::prelude::*;
    let maps: Vec<(u64, String)> = p.packages().filter(|(_, _, is_map)| *is_map).map(|(id, path, _)| (id, path.to_owned())).collect();
    let hits: Vec<(u64, String, Vec<u32>)> = maps
        .par_iter()
        .filter_map(|(id, path)| {
            let h = p.header_uncached(*id).ok()?;
            let idx: Vec<u32> = (0..h.exports.len())
                .filter(|&i| {
                    let e = &h.exports[i];
                    !e.is_template() && e.data_offset != u64::MAX && matches!(p.class_name(&h, i).as_str(), "AkComponent" | "WorldFXPresetComponent")
                })
                .map(|i| i as u32)
                .collect();
            (!idx.is_empty()).then(|| (*id, path.clone(), idx))
        })
        .collect();
    let mut g = Gatherer::new(p, Options { world_mode: true, radius_cm: None, origin: D3::ZERO, no_placement: false });
    g.streamer_hints = hints;
    let mut tables: HashMap<String, Vec<PresetAudio>> = HashMap::new();
    let mut out = vec![];
    for (pkg, level, idx) in hits {
        let placement = g.resolve_placement(&level, 0);
        let level_name = level.rsplit('/').next().unwrap_or(&level).to_owned();
        let Ok(h) = p.header(pkg) else { continue };
        for i in idx {
            let r = ObjRef::Export { pkg, index: i };
            let Some(o) = g.obj(r) else { continue };
            let (ev, rule, outer, inner) = if p.class_name(&h, i as usize) == "WorldFXPresetComponent" {
                // HL's audio-only WorldFX presets (`DT_WorldFXPreset_*_AudioOnly`: the castle's
                // window wind, pigeons, creaks, drips, birds, crickets): the row's `SFXAudioEvent`.
                let Some(handle) = o.props.strukt("Preset") else { continue };
                let Some(row) = handle.name("RowName").map(str::to_owned) else { continue };
                let table = match handle.object("DataTable").map(|x| o.resolve(p, x)).and_then(|t| p.obj_package_path(t)) {
                    Some(t) => t,
                    None => crate::decode::level::WORLDFX_DEFAULT_TABLE.to_owned(),
                };
                let rows = tables.entry(table.clone()).or_insert_with(|| preset_audio_rows(p, &table));
                let Some(a) = rows.iter().find(|a| a.row.eq_ignore_ascii_case(&row)) else { continue };
                (a.event.clone(), a.rule.clone(), a.outer, a.inner)
            } else {
                let Some(ev) = g.prop_obj(r, "AkAudioEvent").and_then(|e| p.obj_package_path(e)) else { continue };
                let outer = g.prop_f32(r, "outerRadius").filter(|v| *v > 0.0).unwrap_or(DEFAULT_OUTER_CM);
                let inner = g.prop_f32(r, "innerRadius").unwrap_or(outer * 0.5).min(outer);
                (ev, String::new(), outer, inner)
            };
            if !wanted(&ev) {
                continue;
            }
            let local = g.component_level_xf(r, 0);
            let w = Xf::compose(local, placement);
            out.push(Emitter { event: ev, level: level_name.clone(), ue: w.t.arr(), inner_cm: inner, outer_cm: outer, rule });
        }
    }
    out.sort_by(|a, b| (a.level.as_str(), a.event.as_str(), a.ue[0].to_bits(), a.ue[1].to_bits()).cmp(&(b.level.as_str(), b.event.as_str(), b.ue[0].to_bits(), b.ue[1].to_bits())));
    out.dedup();
    Ok(out)
}

/// The cached sweep at `cache`, or a fresh one (written there).
pub fn load_or_scan(p: &Provider, cache: &Path) -> Result<(Vec<Emitter>, bool)> {
    if let Some(e) = load_cached(cache) {
        return Ok((e, true));
    }
    let hints = cache.parent().map(super::ak_rooms::streamer_hints).unwrap_or_default();
    let n = hints.len();
    let emitters = scan_placed(p, hints)?;
    if let Some(d) = cache.parent() {
        std::fs::create_dir_all(d).ok();
    }
    crate::cache::write_file_atomic(cache, &serde_json::to_vec(&Cache { version: VERSION, emitters: emitters.clone(), hints: n })?).with_context(|| format!("writing {}", cache.display()))?;
    Ok((emitters, false))
}

/// The cached sweep if it is current (rc113: one swept before the world index existed is redone
/// once the index is there, as `ak_rooms`).
pub fn load_cached(cache: &Path) -> Option<Vec<Emitter>> {
    let c = serde_json::from_slice::<Cache>(&std::fs::read(cache).ok()?).ok()?;
    let unplaced = c.hints == 0 && cache.with_file_name("index.json").exists();
    (c.version == VERSION && !unplaced).then_some(c.emitters)
}

/// `(bank candidates, event name)` for a Wwise event package path: HL's banks are named after the
/// event folders (`Events/Ambience/AmbientSounds/Grassland/X` -> `Ambience_AmbientSounds_Grassland_AKB`),
/// lower-cased like the rest of the client's bank names; candidates go from the full folder chain
/// to shorter prefixes (events in deeper sub-folders live in a parent folder's bank).
pub fn bank_candidates(event: &str) -> (Vec<String>, String) {
    let rest = event.split("/WWise/Events/").nth(1).unwrap_or(event);
    let mut parts: Vec<&str> = rest.split('/').collect();
    let name = parts.pop().unwrap_or("").split('.').next().unwrap_or("").to_owned();
    let mut cands = vec![];
    // rc84: the 2D bed banks are named after a token of the event, not a folder:
    // `AmbienceOverland/Amb2D_Overland_Global_Play` lives in `ambienceoverland_global_akb`,
    // `AmbienceHogsmeade/Amb2D_Hogsmeade_HoneyDukes_Play` in `ambiencehogsmeade_honeydukes_akb`.
    if let Some(folder) = parts.last() {
        let tokens: Vec<&str> = name.split('_').collect();
        for t in tokens.iter().skip(1).filter(|t| !matches!(t.to_ascii_lowercase().as_str(), "play" | "loop" | "start" | "stop")) {
            cands.push(format!("{}_{}_akb", folder.to_ascii_lowercase(), t.to_ascii_lowercase()));
        }
    }
    while !parts.is_empty() {
        cands.push(format!("{}_akb", parts.join("_").to_ascii_lowercase()));
        parts.pop();
    }
    (cands, name)
}

// ---------------------------------------------------------------------------
// Separate worlds (Stream W audio pass, 2026-10-21)
// ---------------------------------------------------------------------------

/// Bump when [`WorldAudio`]'s layout or rules change.
pub const WORLDS_VERSION: u32 = 1;

/// Which separate world (dungeon, Azkaban, the Room of Requirement) each swept level belongs to,
/// and the 2D ambience bed each world's own level script starts. The sweep ([`scan`]) reads every
/// map, dungeons included, but a dungeon's emitters sit in that world's local frame (origin 0), so
/// the client must place and play them only there. HL starts a dungeon's bed from its `_Audio`
/// level's script ("Start 2D Ambience Loop": `Azkaban_Dungeon_Audio` posts `Amb_2D_Azkaban_Loop`,
/// `Sub_Cav_Dungeon_05_Audio` `Amb_2D_Dungeon_Loop_Start`), which a component sweep can't see: the
/// event is an import of the level package, read here from its import table.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct WorldAudio {
    pub version: u32,
    pub build: String,
    /// Lower-cased short level name (as [`Emitter::level`]) -> its separate world key.
    pub level_world: HashMap<String, String>,
    /// World key -> the 2D bed events its levels import (package paths, sorted; usually one).
    pub beds: HashMap<String, Vec<String>>,
}

impl WorldAudio {
    /// The separate world `level` (an [`Emitter::level`]) belongs to; `None`: the Overland.
    pub fn world_of(&self, level: &str) -> Option<&str> {
        self.level_world.get(&level.to_ascii_lowercase()).map(String::as_str)
    }
}

/// A 2D ambience bed event's leaf name (`Amb_2D_Azkaban_Loop`, `Amb2D_PensiveTomb_FIG_07_Hall_Play`),
/// not a stop event and not a 3D emitter.
pub fn is_bed_event(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    (l.starts_with("amb_2d") || l.starts_with("amb2d")) && !l.contains("_stop") && !l.contains("_3d_")
}

/// The [`WorldAudio`] of the given separate worlds (`(world key, its level package paths)`).
pub fn scan_worlds(p: &Provider, build: &str, worlds: &[(String, Vec<String>)]) -> WorldAudio {
    let mut out = WorldAudio { version: WORLDS_VERSION, build: build.to_owned(), ..Default::default() };
    for (key, levels) in worlds {
        let mut beds: Vec<String> = vec![];
        for level in levels {
            let level = level.trim_end_matches(".umap");
            let short = level.rsplit('/').next().unwrap_or(level).to_ascii_lowercase();
            out.level_world.entry(short).or_insert_with(|| key.clone());
            let Some(h) = p.package_id(level).and_then(|id| p.header_uncached(id).ok()) else { continue };
            for &ip in &h.imported_packages {
                let Some(path) = p.package_path(ip) else { continue };
                if path.contains("/WWise/Events/") && is_bed_event(path.rsplit('/').next().unwrap_or("")) && !beds.iter().any(|b| b == path) {
                    beds.push(path.to_owned());
                }
            }
        }
        beds.sort();
        if !beds.is_empty() {
            out.beds.insert(key.clone(), beds);
        }
    }
    out
}

/// The cached [`WorldAudio`] at `cache` if it is current for `build`, else a fresh [`scan_worlds`]
/// (written there). `worlds` is only called on a miss.
pub fn load_or_scan_worlds(p: &Provider, build: &str, cache: &Path, worlds: impl FnOnce() -> Vec<(String, Vec<String>)>) -> Result<WorldAudio> {
    if let Some(w) = load_cached_worlds(cache, build) {
        return Ok(w);
    }
    let w = scan_worlds(p, build, &worlds());
    if let Some(d) = cache.parent() {
        std::fs::create_dir_all(d).ok();
    }
    crate::cache::write_file_atomic(cache, &serde_json::to_vec(&w)?).with_context(|| format!("writing {}", cache.display()))?;
    Ok(w)
}

/// The cached [`WorldAudio`] if it is current for `build`.
pub fn load_cached_worlds(cache: &Path, build: &str) -> Option<WorldAudio> {
    let w = serde_json::from_slice::<WorldAudio>(&std::fs::read(cache).ok()?).ok()?;
    (w.version == WORLDS_VERSION && w.build == build).then_some(w)
}

/// Counts per event name (for logs).
pub fn histogram(e: &[Emitter]) -> Vec<(String, usize)> {
    let mut m: HashMap<&str, usize> = HashMap::new();
    for x in e {
        *m.entry(x.event.rsplit('/').next().unwrap_or(&x.event)).or_default() += 1;
    }
    let mut v: Vec<(String, usize)> = m.into_iter().map(|(k, n)| (k.to_owned(), n)).collect();
    v.sort_by_key(|x| std::cmp::Reverse(x.1));
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn banks_from_event_paths() {
        let (c, n) = bank_candidates("/Game/WWise/Events/Ambience/AmbientSounds/Grassland/Amb3D_Grass_Play.Amb3D_Grass_Play");
        assert_eq!(n, "Amb3D_Grass_Play");
        assert!(c.iter().position(|x| x == "ambience_ambientsounds_grassland_akb") < c.iter().position(|x| x == "ambience_ambientsounds_akb"));
        assert_eq!(c.last().map(String::as_str), Some("ambience_akb"));
        let (c, _) = bank_candidates("/Game/WWise/Events/AmbienceOverland/Amb2D_Overland_Global_Play");
        assert!(c.contains(&"ambienceoverland_global_akb".to_owned()));
        let (c, _) = bank_candidates("/Game/WWise/Events/AmbienceHogsmeade/Amb2D_Hogsmeade_HoneyDukes_Play");
        assert!(c.contains(&"ambiencehogsmeade_honeydukes_akb".to_owned()));
        assert!(wanted("/Game/WWise/Events/Ambience/MultiSource/X"));
        assert!(!wanted("/Game/WWise/Events/Doors/X"));
    }

    /// HL's dungeon beds (as the `_Audio` level scripts import them) are beds; stops and the
    /// Vivarium's 3D sources are not.
    #[test]
    fn bed_events() {
        assert!(is_bed_event("Amb_2D_Azkaban_Loop"));
        assert!(is_bed_event("Amb_2D_Dungeon_Loop_Start"));
        assert!(is_bed_event("Amb2D_PensiveTomb_FIG_07_Hall_Play"));
        assert!(!is_bed_event("Amb2D_Mission_SNC_01_Library_Main_Stop"));
        assert!(!is_bed_event("Amb2D_3D_Sanc_Bio_Coast_Cave_Play"));
        assert!(!is_bed_event("Amb_3D_Fire_Burning_Loop"));
        let w = WorldAudio { level_world: [("azkaban_dungeon_audio".to_owned(), "Azkaban_Dungeon".to_owned())].into(), ..Default::default() };
        assert_eq!(w.world_of("Azkaban_Dungeon_Audio"), Some("Azkaban_Dungeon"));
        assert_eq!(w.world_of("CO_AA_Audio"), None);
    }

    /// rc113: a sweep from before the placement hints (v3), or one swept without hints while the
    /// world index is there, is redone; a placed one, or one with no index to place it by, is kept.
    #[test]
    fn an_unplaced_sweep_is_redone_once_the_index_exists() {
        let dir = std::env::temp_dir().join(format!("openhl-ambient-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cache = dir.join("ambient_audio.json");
        let e = Emitter { event: "/Game/WWise/Events/Ambience/X".into(), level: "L".into(), ue: [1.0, 2.0, 3.0], inner_cm: 1.0, outer_cm: 2.0, rule: String::new() };
        let write = |version: u32, hints: usize| std::fs::write(&cache, serde_json::to_vec(&Cache { version, emitters: vec![e.clone()], hints }).unwrap()).unwrap();
        write(3, 0);
        assert!(load_cached(&cache).is_none(), "v3 swept the streamed levels unplaced");
        write(VERSION, 0);
        assert_eq!(load_cached(&cache).map(|v| v.len()), Some(1), "no index: nothing to place by");
        std::fs::write(dir.join("index.json"), b"{}").unwrap();
        assert!(load_cached(&cache).is_none(), "the index is there now: sweep again");
        write(VERSION, 781);
        assert_eq!(load_cached(&cache), Some(vec![e]));
        let _ = std::fs::remove_file(dir.join("index.json"));
        let _ = std::fs::remove_file(&cache);
        let _ = std::fs::remove_dir(&dir);
    }
}
