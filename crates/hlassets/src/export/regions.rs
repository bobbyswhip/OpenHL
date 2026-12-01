//! HL's Overland regions (`WorldRegions`: `HogwartsRegion`, `ForbiddenForestRegion`, ...) as
//! outlines, read the way HL's map screen reads them: the `BP_RegionSpline_C` actors in
//! `/Game/Levels/Overland/Overland_Global_Map`, one closed spline per region (sub-regions, level
//! bounds and special cases skipped), sampled along UE's Hermite segments. Positions are UE world
//! centimetres (x, y), the same space as [`super::gathering::Point::ue`].
//!
//! The server uses them to tag gathering nodes and players with their region (economy Stage B:
//! the allowance ring, the Wilds and the Contested regions, docs/design/economy.md §2). The
//! client's map (`client::hlui::mapdata`) reads the same splines for its labels.
//!
//! Cached as JSON by the caller ([`load_or_scan`]).

use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::provider::Provider;

/// Bump when the record layout or the sweep's rules change (invalidates caches).
pub const VERSION: u32 = 1;

const LEVEL: &str = "/Game/Levels/Overland/Overland_Global_Map";

/// One HL region and its outlines (UE cm, x/y).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct RegionShape {
    /// `WorldRegions.Name` (`HogwartsRegion`).
    pub key: String,
    pub outlines: Vec<Vec<[f32; 2]>>,
}

impl RegionShape {
    /// Is the UE point (cm) inside one of this region's outlines?
    pub fn contains(&self, x: f32, y: f32) -> bool {
        self.outlines.iter().any(|o| inside(o, x, y))
    }
}

/// The first region (in `regions` order) whose outline holds the UE point (cm).
pub fn region_at(regions: &[RegionShape], x: f32, y: f32) -> Option<usize> {
    regions.iter().position(|r| r.contains(x, y))
}

/// Even-odd point in polygon.
fn inside(poly: &[[f32; 2]], x: f32, y: f32) -> bool {
    let mut c = false;
    let n = poly.len();
    if n < 3 {
        return false;
    }
    let mut j = n - 1;
    for i in 0..n {
        let (a, b) = (poly[i], poly[j]);
        if (a[1] > y) != (b[1] > y) && x < (b[0] - a[0]) * (y - a[1]) / (b[1] - a[1]) + a[0] {
            c = !c;
        }
        j = i;
    }
    c
}

#[derive(Serialize, Deserialize)]
struct Cache {
    version: u32,
    regions: Vec<RegionShape>,
}

/// Reads every region outline from the Overland's global map.
pub fn scan(p: &Provider) -> Result<Vec<RegionShape>> {
    scan_filtered(p, |region, flags| (!flags.sub && !flags.bounds && !flags.inner_bounds && !flags.special).then(|| region.to_owned()))
}

/// A region spline's flags (`BP_RegionSpline_C`).
#[derive(Clone, Copy, Debug, Default)]
pub struct SplineFlags {
    pub sub: bool,
    pub bounds: bool,
    pub inner_bounds: bool,
    pub special: bool,
}

/// The outlines broom / mount height limits apply to (rc94 locomotion): every main region (as
/// [`scan`]) plus the castle's footprint, the `HogwartsBounds` inner level-bounds spline, under
/// `MountRegionHeights`' key `HogwartsCastleBounds`. `HogwartsInitialRegion` is HL's `HogwartsRegion`
/// (the map spline's own name; the server's region index aliases it the same way).
pub fn flight_shapes(p: &Provider) -> Result<Vec<RegionShape>> {
    scan_filtered(p, |region, f| match region {
        "HogwartsBounds" if f.inner_bounds => Some("HogwartsCastleBounds".into()),
        "HogwartsInitialRegion" if !f.sub && !f.bounds && !f.inner_bounds && !f.special => Some("HogwartsRegion".into()),
        "MapBounds" | "InvalidRegion" => None,
        r if !f.sub && !f.bounds && !f.inner_bounds && !f.special => Some(r.to_owned()),
        _ => None,
    })
}

/// HL's broom / mount height limit per region (`/Game/Pawn/Player/Broom/Data/DA_BroomFlyHeights`,
/// `MountRegionHeights.HeightMap`): (`ERegionType` name, absolute UE world Z in cm, `bAllowBuffer`).
pub fn fly_heights(p: &Provider) -> Result<Vec<(String, f32, bool)>> {
    use crate::props::Value;
    use crate::zen::Object;
    let path = "/Game/Pawn/Player/Broom/Data/DA_BroomFlyHeights";
    let h = p.header_by_path(path)?;
    let i = h.main_export().context("DA_BroomFlyHeights: no main export")?;
    let o = Object::load(p, h, i)?;
    let Some(Value::Map(m)) = o.props.get("HeightMap") else { anyhow::bail!("DA_BroomFlyHeights: no HeightMap") };
    let mut out = vec![];
    for (k, v) in m {
        let (Value::Name(k), Value::Struct { props, .. }) = (k, v) else { continue };
        let Some(Value::Float(z)) = props.get("RegionHeight") else { continue };
        let buffer = matches!(props.get("bAllowBuffer"), Some(Value::Bool(true)));
        out.push((k.rsplit("::").next().unwrap_or(k).to_owned(), *z, buffer));
    }
    Ok(out)
}

/// Every `BP_RegionSpline_C` outline `keep` names (`None` skips the spline), grouped by that name.
pub fn scan_filtered(p: &Provider, keep: impl Fn(&str, SplineFlags) -> Option<String>) -> Result<Vec<RegionShape>> {
    use crate::props::{Properties, Value};
    use crate::zen::Object;
    let h = p.header_by_path(LEVEL)?;
    let v3 = |v: Option<&Value>| match v {
        Some(Value::Vector(a)) => Some(*a),
        _ => None,
    };
    let flag = |pr: &Properties, n: &str| matches!(pr.get(n), Some(Value::Bool(true)));
    let mut out: Vec<RegionShape> = vec![];
    for i in 0..h.exports.len() {
        if p.class_name(&h, i) != "BP_RegionSpline_C" {
            continue;
        }
        let Ok(a) = Object::load(p, h.clone(), i) else { continue };
        let pr = &a.props;
        let flags = SplineFlags { sub: flag(pr, "IsSubRegion"), bounds: flag(pr, "IsLevelBounds"), inner_bounds: flag(pr, "IsInnerLevelBounds"), special: flag(pr, "IsSpecialCase") };
        let Some(Value::Name(region)) = pr.get("Region") else { continue };
        let Some(region) = keep(region.rsplit("::").next().unwrap_or(region), flags) else { continue };
        let Some(Value::Object(si)) = pr.get("Spline") else { continue };
        if *si <= 0 {
            continue;
        }
        let Ok(sc) = Object::load(p, h.clone(), (*si - 1) as usize) else { continue };
        let base = v3(sc.props.get("RelativeLocation")).unwrap_or([0.0; 3]);
        let Some(Value::Struct { props: curves, .. }) = sc.props.get("SplineCurves") else { continue };
        let Some(Value::Struct { props: pos, .. }) = curves.get("Position") else { continue };
        let Some(Value::Array(pts)) = pos.get("Points") else { continue };
        let keys: Vec<([f32; 3], [f32; 3], [f32; 3])> = pts
            .iter()
            .filter_map(|v| match v {
                Value::Struct { props, .. } => Some((v3(props.get("OutVal"))?, v3(props.get("ArriveTangent")).unwrap_or([0.0; 3]), v3(props.get("LeaveTangent")).unwrap_or([0.0; 3]))),
                _ => None,
            })
            .collect();
        if keys.len() < 3 {
            continue;
        }
        out_push(&mut out, region, hermite_loop(base, &keys));
    }
    out.sort_by(|a, b| a.key.cmp(&b.key));
    Ok(out)
}

fn out_push(out: &mut Vec<RegionShape>, key: String, outline: Vec<[f32; 2]>) {
    match out.iter_mut().find(|r| r.key == key) {
        Some(r) => r.outlines.push(outline),
        None => out.push(RegionShape { key, outlines: vec![outline] }),
    }
}

/// A closed spline, 8 samples per segment (UE: Hermite with the leave / arrive tangents).
fn hermite_loop(base: [f32; 3], keys: &[([f32; 3], [f32; 3], [f32; 3])]) -> Vec<[f32; 2]> {
    let mut poly = Vec::with_capacity(keys.len() * 8);
    for k in 0..keys.len() {
        let (p0, _, m0) = keys[k];
        let (p1, m1, _) = keys[(k + 1) % keys.len()];
        for j in 0..8 {
            let t = j as f32 / 8.0;
            let (t2, t3) = (t * t, t * t * t);
            let (h00, h10, h01, h11) = (2.0 * t3 - 3.0 * t2 + 1.0, t3 - 2.0 * t2 + t, -2.0 * t3 + 3.0 * t2, t3 - t2);
            let c = |i: usize| base[i] + p0[i] * h00 + m0[i] * h10 + p1[i] * h01 + m1[i] * h11;
            poly.push([c(0), c(1)]);
        }
    }
    poly
}

/// The cached outlines at `cache`, or a fresh scan (written there).
pub fn load_or_scan(p: &Provider, cache: &Path) -> Result<(Vec<RegionShape>, bool)> {
    if let Some(r) = load_cached(cache) {
        return Ok((r, true));
    }
    let regions = scan(p)?;
    if let Some(d) = cache.parent() {
        std::fs::create_dir_all(d).ok();
    }
    crate::cache::write_file_atomic(cache, &serde_json::to_vec(&Cache { version: VERSION, regions: regions.clone() })?).with_context(|| format!("writing {}", cache.display()))?;
    Ok((regions, false))
}

/// The cached outlines at `cache` if current (a `--cache` world server has no provider).
pub fn load_cached(cache: &Path) -> Option<Vec<RegionShape>> {
    let c = serde_json::from_slice::<Cache>(&std::fs::read(cache).ok()?).ok()?;
    (c.version == VERSION).then_some(c.regions)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn point_in_outline() {
        let sq = RegionShape { key: "R".into(), outlines: vec![vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]]] };
        let far = RegionShape { key: "F".into(), outlines: vec![vec![[100.0, 100.0], [110.0, 100.0], [110.0, 110.0]]] };
        let rs = [far, sq.clone()];
        assert!(sq.contains(5.0, 5.0));
        assert!(!sq.contains(15.0, 5.0));
        assert_eq!(region_at(&rs, 3.0, 3.0), Some(1));
        assert_eq!(region_at(&rs, -3.0, 3.0), None);
    }

    #[test]
    fn hermite_with_zero_tangents_passes_through_the_keys() {
        let k = |x: f32, y: f32| ([x, y, 0.0], [0.0; 3], [0.0; 3]);
        let poly = hermite_loop([1.0, 2.0, 0.0], &[k(0.0, 0.0), k(10.0, 0.0), k(10.0, 10.0)]);
        assert_eq!(poly.len(), 24);
        assert_eq!(poly[0], [1.0, 2.0]);
        assert_eq!(poly[8], [11.0, 2.0]);
    }
}
