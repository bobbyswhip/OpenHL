//! Landscape grass layer (docs/research/render-gap-analysis.md WP-B): `grass.json` +
//! `grass_weights.bin` next to a tier's `terrain.json`, plus the grass meshes and materials in
//! the shared pools.
//!
//! - **Data**: HL's cooked per-component grass maps ([`crate::decode::landscape_grass`]), one
//!   R8 map per (component, grass type) on the terrain's vertex grid, and every referenced
//!   `LandscapeGrassType`'s varieties (mesh, density, cull distances, scale/rotation rules,
//!   shadow flags, season meshes, override materials).
//! - **Lazy**: written by [`RtWorld::ensure_grass`] the first time a tier holding a terrain is
//!   requested (also for tiers materialised before grass existed: the tier stays cached, only
//!   this layer is added). `grass.json` carries [`GRASS_VERSION`]; a different version is
//!   rewritten.
//! - **Placement is the client's** (`client::terrain::grass`): instances are generated from the
//!   maps at runtime (UE's rule) and merged per cell, so nothing per instance is stored here.
//!
//! grass.json (format 1):
//! ```text
//! { format, version, source, verts, weights_file,
//!   types: [{ name, path, varieties: [{ mesh, seasons{season: mesh}, material_map{own: override},
//!             density, grid, jitter, cull_start_m, cull_end_m, min_lod, scaling, scale_x/y/z [min,max],
//!             random_rotation, align, shadow, contact_shadow }] }],
//!   components: [{ name, section_base [x,y], offset, types [type index per map] }],
//!   wind: { material key: scan_wind record } }
//! ```

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Mutex;

use anyhow::{Context, Result};
use serde_json::{Map, Value as J, json};

use super::world::{RtWorld, TierReport, write_atomic};
use crate::decode::landscape_grass::{self, GrassType};
use crate::provider::Provider;
use crate::zen::{ObjRef, Object};

/// Bump when grass.json / grass_weights.bin change (rewritten lazily per tier).
pub const GRASS_VERSION: u64 = 1;
pub const FILE: &str = "grass.json";
pub const WEIGHTS_FILE: &str = "grass_weights.bin";

/// One component's maps.
pub struct CompGrass {
    pub name: String,
    pub section_base: (i32, i32),
    /// (index into [`Grass::types`], weights).
    pub maps: Vec<(usize, Vec<u8>)>,
}

/// A landscape level's grass, decoded.
pub struct Grass {
    pub source: String,
    pub verts: usize,
    pub types: Vec<GrassType>,
    pub comps: Vec<CompGrass>,
}

fn section_base(o: &Object) -> (i32, i32) {
    let n = |k: &str| match o.props.get(k) {
        Some(crate::props::Value::Int(i)) => *i as i32,
        _ => 0,
    };
    (n("SectionBaseX"), n("SectionBaseY"))
}

/// Grass of every `LandscapeComponent` in `umap`. `Ok(None)` when none carries grass maps.
pub fn decode(p: &Provider, umap: &str) -> Result<Option<Grass>> {
    let h = p.header_by_path(umap)?;
    let mut types: Vec<GrassType> = vec![];
    let mut type_idx: HashMap<ObjRef, usize> = HashMap::new();
    let mut comps = vec![];
    let mut verts = 0;
    for i in 0..h.exports.len() {
        if h.exports[i].is_template() || h.exports[i].data_offset == u64::MAX || p.class_name(&h, i) != "LandscapeComponent" {
            continue;
        }
        let o = Object::load(p, h.clone(), i)?;
        let gd = match landscape_grass::read(p, &o) {
            Ok(Some(g)) => g,
            Ok(None) => continue,
            Err(e) => {
                eprintln!("grass: {umap} {}: {e:#}", o.name());
                continue;
            }
        };
        if verts != 0 && gd.verts != verts {
            eprintln!("grass: {umap} {}: {} verts, expected {verts}", o.name(), gd.verts);
            continue;
        }
        verts = gd.verts;
        let mut maps = vec![];
        for (gt, w) in gd.weights {
            let idx = match type_idx.get(&gt) {
                Some(i) => *i,
                None => {
                    let t = landscape_grass::grass_type(p, gt).with_context(|| format!("grass type {:?}", p.obj_name(gt)))?;
                    types.push(t);
                    type_idx.insert(gt, types.len() - 1);
                    types.len() - 1
                }
            };
            maps.push((idx, w));
        }
        comps.push(CompGrass { name: o.name().to_owned(), section_base: section_base(&o), maps });
    }
    if comps.is_empty() {
        return Ok(None);
    }
    Ok(Some(Grass { source: h.path.clone(), verts, types, comps }))
}

fn r2(x: f32) -> f64 {
    (x as f64 * 100.0).round() / 100.0
}

/// Writes the grass layer of the tier in `dir` if it has a terrain and no current grass.json.
/// Errors are logged, never fatal for the tier.
pub fn ensure_logged(w: &RtWorld, dir: &Path) {
    if let Err(e) = w.ensure_grass(dir) {
        eprintln!("grass: {}: {e:#}", dir.display());
    }
}

impl RtWorld {
    /// See the module doc. Returns whether a file was written.
    pub fn ensure_grass(&self, dir: &Path) -> Result<bool> {
        if std::env::var("OPENHL_GRASS").is_ok_and(|v| v == "0") {
            return Ok(false);
        }
        let tj = dir.join("terrain.json");
        if !tj.is_file() {
            return Ok(false);
        }
        let out = dir.join(FILE);
        let current = std::fs::read(&out).ok().and_then(|b| serde_json::from_slice::<J>(&b).ok()).and_then(|j| j["version"].as_u64()) == Some(GRASS_VERSION);
        if current {
            return Ok(false);
        }
        let t0 = std::time::Instant::now();
        let terrain: J = serde_json::from_slice(&std::fs::read(&tj)?)?;
        let source = terrain["source"].as_str().context("terrain.json has no source")?.to_owned();
        let p = &*self.provider;
        let Some(g) = decode(p, &source)? else {
            write_atomic(&out, &serde_json::to_vec(&json!({"format": 1, "version": GRASS_VERSION, "source": source, "types": [], "components": []}))?)?;
            return Ok(true);
        };
        // Meshes (each variety's mesh and its season meshes) → pool keys.
        let mut mesh_paths: Vec<String> = vec![];
        for t in &g.types {
            for v in &t.varieties {
                for m in v.mesh.iter().chain(v.season_meshes.iter().map(|(_, m)| m)) {
                    if !mesh_paths.iter().any(|x| x.eq_ignore_ascii_case(m)) {
                        mesh_paths.push(m.clone());
                    }
                }
            }
        }
        let keys: HashMap<String, String> = {
            let mut k = self.keys.lock().unwrap();
            mesh_paths.iter().map(|m| (m.to_ascii_lowercase(), k.assign(m))).collect()
        };
        let key_of = |m: &str| keys.get(&m.to_ascii_lowercase()).cloned();
        // Materials: every slot of every mesh, plus the varieties' overrides.
        let mut mats: BTreeMap<String, ObjRef> = BTreeMap::new();
        let mut slot_keys: HashMap<String, Vec<Option<String>>> = HashMap::new();
        for m in &mesh_paths {
            match crate::decode::splinemesh::decode(p, m) {
                Ok(sm) => {
                    let ks: Vec<Option<String>> = sm
                        .materials
                        .iter()
                        .map(|s| {
                            let k = self.mat_key(s.material)?;
                            mats.entry(k.clone()).or_insert(s.material);
                            Some(k)
                        })
                        .collect();
                    slot_keys.insert(m.to_ascii_lowercase(), ks);
                }
                Err(e) => eprintln!("grass: mesh {m}: {e:#}"),
            }
        }
        let mut types_json = vec![];
        for t in &g.types {
            let mut vs = vec![];
            for v in &t.varieties {
                let Some(mesh) = v.mesh.as_deref().and_then(key_of) else { continue };
                let mut seasons = Map::new();
                for (s, m) in &v.season_meshes {
                    if let Some(k) = key_of(m) {
                        seasons.insert(s.to_ascii_lowercase(), json!(k));
                    }
                }
                // Override materials by slot → {mesh's own material key: override key}, for the
                // variety's mesh and its season meshes (same slot layout in HL).
                let mut mmap = Map::new();
                for (slot, o) in v.override_materials.iter().enumerate() {
                    let Some(o) = *o else { continue };
                    let Some(ok) = self.mat_key(o) else { continue };
                    mats.entry(ok.clone()).or_insert(o);
                    for m in v.mesh.iter().chain(v.season_meshes.iter().map(|(_, m)| m)) {
                        if let Some(Some(own)) = slot_keys.get(&m.to_ascii_lowercase()).and_then(|s| s.get(slot)) {
                            mmap.insert(own.clone(), json!(ok));
                        }
                    }
                }
                vs.push(json!({
                    "mesh": mesh, "seasons": seasons, "material_map": mmap,
                    "density": r2(v.density), "grid": v.use_grid, "jitter": r2(v.jitter),
                    "cull_start_m": r2(v.cull_start_cm * 0.01), "cull_end_m": r2(v.cull_end_cm * 0.01), "min_lod": v.min_lod,
                    "scaling": v.scaling, "scale_x": [r2(v.scale_x[0]), r2(v.scale_x[1])], "scale_y": [r2(v.scale_y[0]), r2(v.scale_y[1])], "scale_z": [r2(v.scale_z[0]), r2(v.scale_z[1])],
                    "random_rotation": v.random_rotation, "align": v.align_to_surface, "shadow": v.cast_shadow, "contact_shadow": v.contact_shadow,
                }));
            }
            types_json.push(json!({"name": t.name, "path": t.path, "varieties": vs}));
        }
        // Pools.
        let mut rep = TierReport::default();
        let pending = Mutex::new(vec![]);
        let jobs: Vec<(String, String)> = mesh_paths.iter().filter_map(|m| key_of(m).map(|k| (k, m.clone()))).collect();
        self.write_meshes(&jobs, &mut rep, &pending);
        self.write_materials(&mats, &mut rep, &pending)?;
        for n in self.wait_pending(pending) {
            rep.failures.push(format!("{n}: another tier was writing it and did not finish"));
        }
        self.save_keys()?;
        let names: BTreeMap<String, ()> = mats.keys().map(|k| (k.clone(), ())).collect();
        let wind = super::objects::scan_wind(&self.root.join("materials"), &names);
        // Weights + JSON (last: marks the layer complete).
        let mut bin = vec![];
        let mut comps = vec![];
        for c in &g.comps {
            let off = bin.len();
            for (_, w) in &c.maps {
                bin.extend_from_slice(w);
            }
            comps.push(json!({"name": c.name, "section_base": [c.section_base.0, c.section_base.1], "offset": off, "types": c.maps.iter().map(|m| m.0).collect::<Vec<_>>()}));
        }
        write_atomic(&dir.join(WEIGHTS_FILE), &bin)?;
        let j = json!({
            "format": 1, "version": GRASS_VERSION, "source": g.source, "verts": g.verts, "weights_file": WEIGHTS_FILE,
            "types": types_json, "components": comps, "wind": wind,
        });
        write_atomic(&out, &serde_json::to_vec_pretty(&j)?)?;
        eprintln!(
            "grass: {} — {} components, {} types, {} meshes ({} written), {} materials ({} written) in {:.0} ms{}",
            g.source,
            g.comps.len(),
            g.types.len(),
            mesh_paths.len(),
            rep.meshes_written,
            mats.len(),
            rep.materials_written,
            t0.elapsed().as_secs_f64() * 1000.0,
            rep.failures.first().map(|f| format!(", {} failures (first: {f})", rep.failures.len())).unwrap_or_default()
        );
        Ok(true)
    }
}
