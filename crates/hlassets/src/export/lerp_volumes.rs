//! HL's audio area volumes (rc84 audio): `LerpVolume` / `LerpVolumeAttached` actors carry
//! interpolants that set game state while the player is inside them. Their *tag* interpolants
//! (`LerpVolumeTagInterpolant`: a tag name and a string value) are Wwise states: the castle's
//! `SUB_Audio_Hogwarts` sets `Location_General` = `Hogwarts` / `Hogwarts_Exterior`; every castle
//! interior (`SUB_GryffindorCommonRoom_INT`: `LerpVolumeAttached-Gryffindor_ComRm_BigRm`, ...)
//! tags its rooms, attached to the room's `AkSpatialAudioVolume`; Hogsmeade tags its streets.
//! HL's castle ambience bed and its castle music switch both key on those room states. Scalar
//! interpolants (`LerpVolumeScalarInterpolant`) are RTPC-like values (`Amb_2D_Hogsmeade_TownAll`).
//!
//! A `LerpVolume` is its own brush; a `LerpVolumeAttached` takes the brush of the volume named by
//! `AttachVolume`. Same sweep shape as [`super::ak_rooms`], cached in `<rt>/lerp_volumes.json`.

use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::decode::level::{Gatherer, Options};
use crate::decode::math::{D3, DQ};
use crate::provider::Provider;
use crate::zen::ObjRef;

/// Bump when the record layout or the sweep's rules change (invalidates caches).
pub const VERSION: u32 = 2;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct LerpVolume {
    /// The actor's name (`LerpVolumeAttached-Gryffindor_ComRm_BigRm`), for logs.
    pub name: String,
    pub level: String,
    /// Box centre (UE cm), rotation (x, y, z, w), half extents (cm).
    pub ue: [f64; 3],
    pub rot: [f64; 4],
    pub half_cm: [f64; 3],
    pub priority: f32,
    /// `(tag name, value)`: Wwise state group and value names.
    pub tags: Vec<(String, String)>,
    /// `(scalar name, value)`.
    pub scalars: Vec<(String, f32)>,
}

impl LerpVolume {
    pub fn contains(&self, p: [f64; 3]) -> bool {
        let q = DQ { x: self.rot[0], y: self.rot[1], z: self.rot[2], w: self.rot[3] };
        let l = q.conj().rotate(D3::new(p[0] - self.ue[0], p[1] - self.ue[1], p[2] - self.ue[2]));
        l.x.abs() <= self.half_cm[0] && l.y.abs() <= self.half_cm[1] && l.z.abs() <= self.half_cm[2]
    }

    pub fn volume(&self) -> f64 {
        8.0 * self.half_cm[0] * self.half_cm[1] * self.half_cm[2]
    }
}

#[derive(Serialize, Deserialize)]
struct Cache {
    version: u32,
    volumes: Vec<LerpVolume>,
    /// rc111: streaming hints used ([`super::ak_rooms::streamer_hints`]); 0 = none.
    #[serde(default)]
    hints: usize,
}

const CLASSES: [&str; 2] = ["LerpVolume", "LerpVolumeAttached"];

/// Sweeps every map for lerp volumes with at least one tag or scalar interpolant.
pub fn scan(p: &Provider) -> Result<Vec<LerpVolume>> {
    scan_placed(p, Default::default())
}

/// rc111: [`scan`] with the world index's streaming hints, so levels HL streams in with a
/// transform (the Grand Staircase, shop interiors) are placed ([`super::ak_rooms::streamer_hints`]).
pub fn scan_placed(p: &Provider, hints: std::collections::HashMap<String, String>) -> Result<Vec<LerpVolume>> {
    use rayon::prelude::*;
    let maps: Vec<(u64, String)> = p.packages().filter(|(_, _, is_map)| *is_map).map(|(id, path, _)| (id, path.to_owned())).collect();
    let hits: Vec<(u64, String, Vec<u32>)> = maps
        .par_iter()
        .filter_map(|(id, path)| {
            let h = p.header_uncached(*id).ok()?;
            let idx: Vec<u32> = (0..h.exports.len())
                .filter(|&i| {
                    let e = &h.exports[i];
                    !e.is_template() && e.data_offset != u64::MAX && CLASSES.contains(&p.class_name(&h, i).as_str())
                })
                .map(|i| i as u32)
                .collect();
            (!idx.is_empty()).then(|| (*id, path.clone(), idx))
        })
        .collect();
    let mut g = Gatherer::new(p, Options { world_mode: true, radius_cm: None, origin: D3::ZERO, no_placement: false });
    g.streamer_hints = hints;
    let mut out = vec![];
    for (pkg, level, idx) in hits {
        let placement = g.resolve_placement(&level, 0);
        let level_name = level.rsplit('/').next().unwrap_or(&level).to_owned();
        let h = p.header(pkg)?;
        for i in idx {
            let r = ObjRef::Export { pkg, index: i };
            let Some(o) = g.obj(r) else { continue };
            let (mut tags, mut scalars) = (vec![], vec![]);
            for v in o.props.array("Interpolants").unwrap_or(&[]) {
                let Some(ir) = v.as_object().map(|x| o.resolve(p, x)) else { continue };
                let Some(io) = g.obj(ir) else { continue };
                let Some(name) = io.props.strukt("Name").and_then(|s| s.name("Name")).map(str::to_owned) else { continue };
                let class = match ir {
                    ObjRef::Export { pkg: q, index } => p.header(q).ok().map(|hh| p.class_name(&hh, index as usize)).unwrap_or_default(),
                    _ => String::new(),
                };
                match (io.props.get("Value"), class.as_str()) {
                    (Some(val), _) if val.as_str().is_some() => tags.push((name, val.as_str().unwrap_or_default().to_owned())),
                    (Some(val), _) if val.as_f32().is_some() => scalars.push((name, val.as_f32().unwrap_or_default())),
                    // A tag left at its default value (HL's `None`, SUB_Audio_Hogwarts' third volume).
                    (None, "LerpVolumeTagInterpolant") => tags.push((name, "None".to_owned())),
                    _ => {}
                }
            }
            if tags.is_empty() && scalars.is_empty() {
                continue;
            }
            // Attached: the brush of the volume it rides on; else its own.
            let shape = g.prop_obj(r, "AttachVolume").filter(|x| matches!(x, ObjRef::Export { .. })).unwrap_or(r);
            let Some((ue, rot, half_cm)) = super::ak_rooms::brush_box(&mut g, shape, placement) else { continue };
            let priority = g.prop_f32(r, "Priority").unwrap_or(0.0);
            out.push(LerpVolume { name: h.exports[i as usize].name.clone(), level: level_name.clone(), ue, rot, half_cm, priority, tags, scalars });
        }
    }
    out.sort_by(|a, b| (a.level.as_str(), a.name.as_str()).cmp(&(b.level.as_str(), b.name.as_str())));
    out.dedup();
    Ok(out)
}

/// The cached sweep at `cache`, or a fresh one (written there).
pub fn load_or_scan(p: &Provider, cache: &Path) -> Result<(Vec<LerpVolume>, bool)> {
    if let Some(v) = load_cached(cache) {
        return Ok((v, true));
    }
    let hints = cache.parent().map(super::ak_rooms::streamer_hints).unwrap_or_default();
    let n = hints.len();
    let volumes = scan_placed(p, hints)?;
    if let Some(d) = cache.parent() {
        std::fs::create_dir_all(d).ok();
    }
    crate::cache::write_file_atomic(cache, &serde_json::to_vec(&Cache { version: VERSION, volumes: volumes.clone(), hints: n })?).with_context(|| format!("writing {}", cache.display()))?;
    Ok((volumes, false))
}

/// The cached sweep if it is current.
pub fn load_cached(cache: &Path) -> Option<Vec<LerpVolume>> {
    let c = serde_json::from_slice::<Cache>(&std::fs::read(cache).ok()?).ok()?;
    let unplaced = c.hints == 0 && cache.with_file_name("index.json").exists();
    (c.version == VERSION && !unplaced).then_some(c.volumes)
}

/// A volume with a half extent past this (cm, 2 km) is a mis-scaled actor of a streamed level
/// (the same guard as the reverb rooms); only priority-0 ones may be that big.
pub const MAX_HALF_CM: f64 = 200_000.0;

/// The states the volumes around UE point `p` set: per tag name, the value of the containing
/// volume with the highest priority, then the smallest box. Sorted by tag name.
pub fn states_at(volumes: &[LerpVolume], p: [f64; 3]) -> Vec<(String, String)> {
    let mut best: std::collections::BTreeMap<&str, (&LerpVolume, &str)> = Default::default();
    for v in around(volumes, p) {
        for (k, val) in &v.tags {
            if best.get(k.as_str()).is_none_or(|(b, _)| wins(v, b)) {
                best.insert(k, (v, val));
            }
        }
    }
    best.into_iter().map(|(k, (_, v))| (k.to_owned(), v.to_owned())).collect()
}

/// The scalars the volumes around `p` set (same precedence as [`states_at`]).
pub fn scalars_at(volumes: &[LerpVolume], p: [f64; 3]) -> Vec<(String, f32)> {
    let mut best: std::collections::BTreeMap<&str, (&LerpVolume, f32)> = Default::default();
    for v in around(volumes, p) {
        for (k, val) in &v.scalars {
            if best.get(k.as_str()).is_none_or(|(b, _)| wins(v, b)) {
                best.insert(k, (v, *val));
            }
        }
    }
    best.into_iter().map(|(k, (_, v))| (k.to_owned(), v)).collect()
}

/// Higher priority, then the smaller box.
fn wins(v: &LerpVolume, b: &LerpVolume) -> bool {
    v.priority > b.priority || (v.priority == b.priority && v.volume() < b.volume())
}

/// A giant the sweep mis-scaled: past [`MAX_HALF_CM`] with a priority (a streamed level's), or
/// in a castle interior sub-level (`SUB_*_INT`, rc86). Those rooms are metres across in HL, but
/// nine `LerpVolumeAttached` boxes of the Hufflepuff dorms, the Greenhouses and the Gryffindor
/// stairs come out 20-45 km wide: as the smallest box wherever no room volume covers, one of
/// them set `HuffPuff_UpBedroom6` at the clock tower courtyard and flipped the faculty tower to
/// the Hufflepuff common room (bed and music). `OPENHL_LERP_INT_GIANTS=1`: keep them (rc85).
pub fn mis_scaled(v: &LerpVolume) -> bool {
    let reach = v.half_cm[0].max(v.half_cm[1]).max(v.half_cm[2]);
    static KEEP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let keep = *KEEP.get_or_init(|| std::env::var("OPENHL_LERP_INT_GIANTS").is_ok_and(|v| v.trim() == "1"));
    reach > MAX_HALF_CM && (v.priority > 0.0 || (!keep && v.level.to_ascii_lowercase().ends_with("_int")))
}

/// The volumes containing `p` (mis-scaled giants left out, [`mis_scaled`]).
fn around(volumes: &[LerpVolume], p: [f64; 3]) -> impl Iterator<Item = &LerpVolume> {
    volumes.iter().filter(move |v| {
        let reach = v.half_cm[0].max(v.half_cm[1]).max(v.half_cm[2]);
        if mis_scaled(v) {
            return false;
        }
        let d = [p[0] - v.ue[0], p[1] - v.ue[1], p[2] - v.ue[2]];
        !d.iter().any(|c| c.abs() > reach * 1.8) && v.contains(p)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vol(name: &str, half: f64, priority: f32, tags: &[(&str, &str)]) -> LerpVolume {
        LerpVolume {
            name: name.into(),
            level: "L".into(),
            ue: [0.0; 3],
            rot: [0.0, 0.0, 0.0, 1.0],
            half_cm: [half; 3],
            priority,
            tags: tags.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect(),
            scalars: vec![],
        }
    }

    /// The castle-wide volume sets Location_General; a room's smaller volume wins its own tag.
    #[test]
    fn smallest_and_highest_priority_win_per_tag() {
        let all = vol("HogwartsAll", 50_000.0, 1.0, &[("Location_General", "Hogwarts")]);
        let room = vol("ComRm", 1_000.0, 1.0, &[("Room", "Gryffindor_ComRm_BigRm")]);
        let hall = vol("Hall", 3_000.0, 1.0, &[("Room", "Gryffindor_ComRmHall")]);
        let s = states_at(&[all.clone(), room, hall], [0.0, 0.0, 0.0]);
        assert_eq!(s, vec![("Location_General".into(), "Hogwarts".into()), ("Room".into(), "Gryffindor_ComRm_BigRm".into())]);
        let s = states_at(&[all, vol("Hall", 3_000.0, 1.0, &[("Room", "Hall")])], [2_000.0, 0.0, 0.0]);
        assert_eq!(s[1].1, "Hall");
        assert!(states_at(&[vol("far", 10.0, 0.0, &[("X", "Y")])], [500.0, 0.0, 0.0]).is_empty());
    }

    /// rc86: a castle interior sub-level's 40 km "room" (HL's mis-scaled Hufflepuff dorm box) sets
    /// nothing; a priority-0 global box of an Overland level still applies.
    #[test]
    fn mis_scaled_interior_giants_are_ignored() {
        let mut giant = vol("LerpVolumeAttached-HuffPuff_UpBedroom6", 2_000_000.0, 0.0, &[("Location_Hogwarts_Ambience", "HuffPuff_UpBedroom6")]);
        giant.level = "SUB_HufflepuffBasement_Int".into();
        let mut overland = vol("LerpVolumeAttached_OutdoorOverland", 7_000_000.0, 0.0, &[("Location_Overland", "None")]);
        overland.level = "Overland_Global_Audio_Ambience".into();
        let s = states_at(&[giant.clone(), overland], [100.0, 0.0, 0.0]);
        if std::env::var_os("OPENHL_LERP_INT_GIANTS").is_none() {
            assert!(mis_scaled(&giant));
            assert_eq!(s, vec![("Location_Overland".into(), "None".into())]);
        }
    }
}
