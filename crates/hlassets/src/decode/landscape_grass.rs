//! Landscape grass (docs/research/render-gap-analysis.md WP-B): the cooked per-component
//! grass maps and the `ULandscapeGrassType` assets they reference.
//!
//! **`FLandscapeComponentGrassData`** is serialized by `ULandscapeComponent::Serialize`
//! right after the tagged properties (UE 4.27, cooked, editor-only GUIDs filtered). Layout
//! verified on HL's Overland tiles (`/Game/Levels/Overland/HOG/FO_AO`, all 12 components,
//! 2026-10-03 probe):
//!
//! ```text
//! HeightData   BulkSerialize TArray<uint16>: i32 elem_size (= 2), i32 count (= verts²), data
//! WeightData   TMap<ULandscapeGrassType*, TArray<uint8>>:
//!              i32 n, n × { i32 FPackageIndex (an import), i32 count (= verts²), bytes }
//! (8 more bytes follow: bCooked + the cooked-mobile flag, not read)
//! ```
//!
//! Weights are row-major over the component's vertex grid (`(ComponentSizeQuads+1)²`, the same
//! grid `export::terrain` writes), 0..255 = the grass material's `LandscapeGrassOutput` for
//! that type: UE keeps an instance where `weight/255 > rand`, so it is a density multiplier.
//! The output already contains the material's own noise/dither (HL's grass masks are
//! stippled), so it is used as-is.

use anyhow::{Result, ensure};

use crate::props::{Properties, Value};
use crate::provider::Provider;
use crate::reader::Reader;
use crate::zen::{ObjRef, Object};

/// One component's cooked grass maps.
#[derive(Clone, Debug, Default)]
pub struct GrassData {
    /// Vertices per side.
    pub verts: usize,
    /// UE heightmap values (`(h - 32768) / 128` cm), row-major. Same grid as the terrain export.
    pub heights: Vec<u16>,
    /// (grass type object, weights row-major `verts²`).
    pub weights: Vec<(ObjRef, Vec<u8>)>,
}

/// Reads the grass data of a `LandscapeComponent` export. `Ok(None)` when the component has
/// none (an empty map, or a component cooked without grass maps).
pub fn read(p: &Provider, o: &Object) -> Result<Option<GrassData>> {
    let mut r = Reader::at(&o.bytes, o.native_pos);
    if r.remaining() < 12 {
        return Ok(None);
    }
    let (elem, count, bytes) = r.bulk_array()?;
    ensure!(elem == 2 || count == 0, "grass height elem size {elem}");
    let verts = (count as f64).sqrt().round() as usize;
    ensure!(verts * verts == count, "grass heights: {count} is not a square grid");
    let heights: Vec<u16> = bytes.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
    let n = r.i32()?;
    ensure!((0..=256).contains(&n), "grass weight map count {n}");
    let mut weights = Vec::with_capacity(n as usize);
    for _ in 0..n {
        let key = r.i32()?;
        let c = r.i32()?;
        ensure!(c >= 0 && (c as usize == count || count == 0), "grass weights: {c} values for a {count} grid");
        let w = r.take(c as usize)?.to_vec();
        let gt = o.resolve(p, key);
        if gt == ObjRef::Null || w.iter().all(|x| *x == 0) {
            continue;
        }
        weights.push((gt, w));
    }
    if weights.is_empty() || verts == 0 {
        return Ok(None);
    }
    Ok(Some(GrassData { verts, heights, weights }))
}

/// `FGrassVariety` (UE 4.27 + HL's season fields).
#[derive(Clone, Debug, Default)]
pub struct GrassVariety {
    /// Static mesh package path (`/Game/.../SM_GrassMain`).
    pub mesh: Option<String>,
    /// Per mesh slot (`OverrideMaterials`); `None` = the mesh's own.
    pub override_materials: Vec<Option<ObjRef>>,
    /// Instances per 10 m × 10 m at weight 1 (`LandscapeGrass.cpp`: `Extent² × Density / 1000²` cm).
    pub density: f32,
    pub use_grid: bool,
    pub jitter: f32,
    pub cull_start_cm: f32,
    pub cull_end_cm: f32,
    pub min_lod: i32,
    /// `Uniform` | `Free` | `LockXY`.
    pub scaling: String,
    pub scale_x: [f32; 2],
    pub scale_y: [f32; 2],
    pub scale_z: [f32; 2],
    pub random_rotation: bool,
    pub align_to_surface: bool,
    pub cast_shadow: bool,
    pub contact_shadow: bool,
    /// HL `OverrideMeshes`: (season `Winter|Spring|Summer|Fall`, mesh package path).
    pub season_meshes: Vec<(String, String)>,
}

/// A `ULandscapeGrassType`.
#[derive(Clone, Debug, Default)]
pub struct GrassType {
    pub name: String,
    pub path: String,
    pub varieties: Vec<GrassVariety>,
}

fn num(p: &Properties, k: &str) -> Option<f32> {
    match p.get(k)? {
        Value::Float(f) => Some(*f),
        Value::Double(d) => Some(*d as f32),
        Value::Int(i) => Some(*i as f32),
        Value::UInt(u) => Some(*u as f32),
        Value::Byte(b) => Some(*b as f32),
        _ => None,
    }
}

fn range(p: &Properties, k: &str, def: [f32; 2]) -> [f32; 2] {
    p.strukt(k).map_or(def, |s| [num(s, "Min").unwrap_or(def[0]), num(s, "Max").unwrap_or(def[1])])
}

/// Package path of a soft path `/Game/A/B.B` → `/Game/A/B`.
fn soft_pkg(s: &str) -> String {
    s.split('.').next().unwrap_or(s).to_owned()
}

/// Decodes a grass type object.
pub fn grass_type(p: &Provider, r: ObjRef) -> Result<GrassType> {
    let o = Object::load_ref(p, r)?;
    let mut gt = GrassType { name: o.name().to_owned(), path: p.obj_package_path(r).unwrap_or_default(), varieties: vec![] };
    for v in o.props.array("GrassVarieties").unwrap_or(&[]) {
        let Some(s) = v.as_struct() else { continue };
        let mesh = s.object("GrassMesh").map(|i| o.resolve(p, i)).filter(|r| *r != ObjRef::Null).and_then(|r| p.obj_package_path(r));
        let override_materials = s
            .array("OverrideMaterials")
            .unwrap_or(&[])
            .iter()
            .map(|m| m.as_object().map(|i| o.resolve(p, i)).filter(|r| *r != ObjRef::Null))
            .collect();
        let mut season_meshes = vec![];
        if let Some(Value::Map(m)) = s.get("OverrideMeshes") {
            for (k, v) in m {
                let (Some(season), Some(path)) = (k.as_name(), v.as_soft().map(soft_pkg).or_else(|| match v {
                    Value::SoftObject { path, .. } => Some(soft_pkg(path)),
                    _ => None,
                })) else {
                    continue;
                };
                let season = season.rsplit("::").next().unwrap_or(season).trim_start_matches("Season_").to_owned();
                if !path.is_empty() {
                    season_meshes.push((season, path));
                }
            }
        }
        gt.varieties.push(GrassVariety {
            mesh,
            override_materials,
            density: num(s, "GrassDensity").unwrap_or(400.0),
            use_grid: s.bool("bUseGrid").unwrap_or(false),
            jitter: num(s, "PlacementJitter").unwrap_or(1.0),
            cull_start_cm: num(s, "StartCullDistance").unwrap_or(10000.0),
            cull_end_cm: num(s, "EndCullDistance").unwrap_or(10000.0),
            min_lod: num(s, "MinLOD").map_or(-1, |x| x as i32),
            scaling: s.name("Scaling").map(|n| n.rsplit("::").next().unwrap_or(n).to_owned()).unwrap_or_else(|| "Uniform".into()),
            scale_x: range(s, "ScaleX", [1.0, 1.0]),
            scale_y: range(s, "ScaleY", [1.0, 1.0]),
            scale_z: range(s, "ScaleZ", [1.0, 1.0]),
            random_rotation: s.bool("RandomRotation").unwrap_or(true),
            align_to_surface: s.bool("AlignToSurface").unwrap_or(true),
            cast_shadow: s.bool("bCastDynamicShadow").unwrap_or(true),
            contact_shadow: s.bool("bCastContactShadow").unwrap_or(true),
            season_meshes,
        });
    }
    Ok(gt)
}
