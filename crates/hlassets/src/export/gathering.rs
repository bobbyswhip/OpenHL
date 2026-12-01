//! Potions, gathering & magical beasts (docs/design/potions-gathering.md): HL's placed
//! gathering points, read from the cooked levels the same way [`super::encounters`] reads the
//! spawn volumes.
//!
//! - **Forageable populations**: HL scatters its Overland ingredients with foliage types whose
//!   component class is a gameplay blueprint (`FT_LeechJuice_Population` →
//!   `BP_LeechJuice_Population_C`, a `FoliageInstancedStaticMeshComponent` subclass). Every
//!   foliage instance of such a component is one harvestable spot (the level loader already
//!   draws those instances as the ingredient's mesh). One record per instance.
//! - **Placed harvestables**: `BP_Horklump_C`, `BP_LeechForagable_C`, `BP_LacewingFly_C`, the
//!   wild `BP_Plant_<Herb>_C` pots, the `BP_Moonstone_{S,M,L}_C` deposits (mostly dungeons).
//! - **Stations**: the Potions classroom's brewing stations (`BP_StationClassPotion_C` & co.)
//!   and the Greenhouses' potting tables (static meshes `SM_PottingTable`).
//! - **Beast dens**: `BP_BeastDen_Marker_C` and the per-species `BP_<Beast>Den_C` actors (the
//!   game DB's `BeastDenLocations` has 56 of them with positions; the sweep adds the rest).
//!
//! Each record carries the world positions of the meshes that draw it (`parts`), so a client
//! can hide exactly those tier instances for a player who has harvested the spot.
//!
//! The sweep reads every map header once (uncached) and is cached as JSON by the caller
//! ([`load_or_scan`]).

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::decode::level::{Gatherer, Options, per_instance_data};
use crate::decode::math::{D3, Xf, transform_from_matrix};
use crate::provider::Provider;
use crate::zen::ObjRef;

/// Bump when the record layout or the sweep's rules change (invalidates caches).
pub const VERSION: u32 = 1;

/// What a record is.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    /// A foliage instance of a `BP_*_Population_C` forageable component.
    Population,
    /// A placed harvestable actor (`BP_Horklump_C`, `BP_Plant_Dittany_C`, `BP_Moonstone_L_C`...).
    Actor,
    /// A potion brewing station.
    BrewStation,
    /// A potting table (Herbology).
    PottingTable,
    /// A beast den marker / den actor.
    Den,
}

/// One placed gathering point.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Point {
    pub category: Category,
    /// HL class (`BP_LeechJuice_Population_C`, `BP_Plant_Dittany_C`, `SM_PottingTable`...).
    pub class: String,
    /// The umap it is placed in.
    pub level: String,
    /// Stable id: `<level>:<export>[#<instance>]`.
    pub key: String,
    /// World position, UE centimetres.
    pub ue: [f64; 3],
    pub yaw_deg: f64,
    /// World positions (UE cm) of the meshes that draw this point.
    pub parts: Vec<[f64; 3]>,
}

#[derive(Serialize, Deserialize)]
struct Cache {
    version: u32,
    points: Vec<Point>,
}

/// Placed actor classes this sweep keeps (exact `_C` names, or prefixes ending in `*`).
const ACTORS: &[&str] = &[
    "BP_Horklump_C",
    "BP_LeechForagable_C",
    "BP_LacewingFly_C",
    "BP_Forageable_Leaping_Toadstool_Mound_C",
    "BP_Plant_*",
    "BP_Moonstone_*",
];

const STATIONS: &[&str] = &["BP_StationClassPotion_C", "BP_Station_StandClassPotion_1p_C", "BP_PotionStation_C", "BP_PotionStation_Classroom_C", "BP_SANC_PotionStation*"];

fn matches(list: &[&str], class: &str) -> bool {
    list.iter().any(|p| match p.strip_suffix('*') {
        Some(prefix) => class.starts_with(prefix),
        None => class == *p,
    })
}

/// Classifies an export's class (`None` = not ours). `in_greenhouse`: potting-table meshes are
/// only looked for in the Greenhouses' maps (static meshes are everywhere; their mesh has to be
/// read to know, so the search is scoped).
fn classify(class: &str, in_greenhouse: bool) -> Option<Category> {
    if class.ends_with("_Population_C") {
        Some(Category::Population)
    } else if class.contains("NonForagable") {
        None
    } else if matches(ACTORS, class) {
        Some(Category::Actor)
    } else if matches(STATIONS, class) {
        Some(Category::BrewStation)
    } else if class == "BP_BeastDen_Marker_C" || class == "BP_CreatureOverlandDen_C" || (class.starts_with("BP_") && (class.ends_with("Den_C") || class.contains("Den_COASTAL") || class.contains("Den_Coast") || class.contains("Den_DarkForest"))) {
        Some(Category::Den)
    } else if in_greenhouse && class == "StaticMeshComponent" {
        // Resolved in pass 2 (only `SM_PottingTable` meshes are kept).
        Some(Category::PottingTable)
    } else {
        None
    }
}

fn world_of(g: &mut Gatherer, comp: Option<ObjRef>, placement: Xf) -> Xf {
    let local = match comp {
        Some(c) if g.obj(c).is_some() => g.component_level_xf(c, 0),
        _ => Xf::IDENTITY,
    };
    Xf::compose(local, placement)
}

/// Pass-1 hits: (package id, map path, (export index, category)).
type Hits = Vec<(u64, String, Vec<(u32, Category)>)>;

/// Sweeps every map for HL's gathering points, stations and dens.
pub fn scan(p: &Provider) -> Result<Vec<Point>> {
    use rayon::prelude::*;
    let maps: Vec<(u64, String)> = p.packages().filter(|(_, _, is_map)| *is_map).map(|(id, path, _)| (id, path.to_owned())).collect();
    // Pass 1 (parallel, uncached headers): which maps hold candidates, and which exports.
    let hits: Hits = maps
        .par_iter()
        .filter_map(|(id, path)| {
            let h = p.header_uncached(*id).ok()?;
            let gh = path.to_ascii_lowercase().contains("greenhouse");
            let idx: Vec<(u32, Category)> = (0..h.exports.len())
                .filter_map(|i| {
                    let e = &h.exports[i];
                    if e.is_template() || e.data_offset == u64::MAX {
                        return None;
                    }
                    classify(&p.class_name(&h, i), gh).map(|c| (i as u32, c))
                })
                .collect();
            (!idx.is_empty()).then(|| (*id, path.clone(), idx))
        })
        .collect();
    // Pass 2 (one gatherer: shared placement cache): transforms.
    let mut g = Gatherer::new(p, Options { world_mode: true, radius_cm: None, origin: D3::ZERO, no_placement: false });
    let mut out = vec![];
    for (pkg, level, idx) in hits {
        let Ok(h) = p.header(pkg) else { continue };
        let placement = g.resolve_placement(&level, 0);
        let level_name = level.rsplit('/').next().unwrap_or(&level).to_owned();
        // Children (components) per actor export, for the actors' mesh parts.
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        if idx.iter().any(|(_, c)| matches!(c, Category::Actor | Category::BrewStation | Category::Den)) {
            for j in 0..h.exports.len() {
                if let ObjRef::Export { pkg: op, index } = p.resolve(&h, h.exports[j].outer)
                    && op == pkg
                {
                    children.entry(index).or_default().push(j as u32);
                }
            }
        }
        for (i, cat) in idx {
            let r = ObjRef::Export { pkg, index: i };
            if g.obj(r).is_none() {
                continue;
            }
            let class = p.class_name(&h, i as usize);
            let name = h.exports[i as usize].name.clone();
            match cat {
                Category::Population => {
                    let comp_world = world_of(&mut g, Some(r), placement);
                    let Some(o) = g.obj(r) else { continue };
                    let Ok(inst) = per_instance_data(&o) else { continue };
                    for (n, m) in inst.iter().enumerate() {
                        let w = Xf::compose(transform_from_matrix(m), comp_world);
                        out.push(Point {
                            category: cat,
                            class: class.clone(),
                            level: level.clone(),
                            key: format!("{level_name}:{name}#{n}"),
                            ue: w.t.arr(),
                            yaw_deg: w.r.yaw_deg(),
                            parts: vec![w.t.arr()],
                        });
                    }
                }
                Category::PottingTable => {
                    let mesh = g.prop_obj(r, "StaticMesh").and_then(|m| p.obj_name(m)).unwrap_or_default();
                    if !mesh.contains("PottingTable") {
                        continue;
                    }
                    let w = world_of(&mut g, Some(r), placement);
                    out.push(Point { category: cat, class: mesh, level: level.clone(), key: format!("{level_name}:{name}"), ue: w.t.arr(), yaw_deg: w.r.yaw_deg(), parts: vec![w.t.arr()] });
                }
                Category::Actor | Category::BrewStation | Category::Den => {
                    let root = g.prop_obj(r, "RootComponent").filter(|c| matches!(c, ObjRef::Export { .. }));
                    let w = world_of(&mut g, root, placement);
                    let mut parts = vec![];
                    for &c in children.get(&i).map(Vec::as_slice).unwrap_or(&[]) {
                        let chain = p.class_chain(&h, c as usize);
                        if !chain.iter().any(|k| k == "StaticMeshComponent" || k == "SkeletalMeshComponent") {
                            continue;
                        }
                        let cr = ObjRef::Export { pkg, index: c };
                        if g.obj(cr).is_none() {
                            continue;
                        }
                        parts.push(world_of(&mut g, Some(cr), placement).t.arr());
                    }
                    out.push(Point { category: cat, class, level: level.clone(), key: format!("{level_name}:{name}"), ue: w.t.arr(), yaw_deg: w.r.yaw_deg(), parts });
                }
            }
        }
    }
    out.sort_by(|a, b| a.key.cmp(&b.key));
    out.dedup_by(|a, b| a.key == b.key);
    Ok(out)
}

/// The cached sweep at `cache`, or a fresh one (written there).
pub fn load_or_scan(p: &Provider, cache: &Path) -> Result<(Vec<Point>, bool)> {
    if let Some(points) = load_cached(cache) {
        return Ok((points, true));
    }
    let points = scan(p)?;
    if let Some(d) = cache.parent() {
        std::fs::create_dir_all(d).ok();
    }
    crate::cache::write_file_atomic(cache, &serde_json::to_vec(&Cache { version: VERSION, points: points.clone() })?).with_context(|| format!("writing {}", cache.display()))?;
    Ok((points, false))
}

/// The cached sweep at `cache` if it is current (a `--cache` world server has no provider).
pub fn load_cached(cache: &Path) -> Option<Vec<Point>> {
    let bytes = std::fs::read(cache).ok()?;
    let c = serde_json::from_slice::<Cache>(&bytes).ok()?;
    (c.version == VERSION).then_some(c.points)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes() {
        assert_eq!(classify("BP_LeechJuice_Population_C", false), Some(Category::Population));
        assert_eq!(classify("BP_Plant_Dittany_C", false), Some(Category::Actor));
        assert_eq!(classify("BP_Plant_HonkingDaffodils_NonForagable_C", false), None);
        assert_eq!(classify("BP_StationClassPotion_C", false), Some(Category::BrewStation));
        assert_eq!(classify("BP_MooncalfDen_C", false), Some(Category::Den));
        assert_eq!(classify("BP_JobberKnollTreeDen_COASTAL_C", false), Some(Category::Den));
        assert_eq!(classify("BP_BeastDen_Marker_C", false), Some(Category::Den));
        assert_eq!(classify("StaticMeshComponent", false), None);
        assert_eq!(classify("StaticMeshComponent", true), Some(Category::PottingTable));
        assert_eq!(classify("BP_Door_Template_C", true), None);
    }
}
