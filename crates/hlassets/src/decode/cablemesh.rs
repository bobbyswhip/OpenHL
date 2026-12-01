//! `UCableComponent` at rest (docs/design/asset-gaps.md): UE simulates cables (Verlet); at rest
//! one hangs between its component and its end point, sagging so its length is `CableLength`.
//! Each cable becomes its own pool mesh, `/OpenHL/Cable#cable{json}`: a tube (`CableWidth`,
//! `NumSides`) along a parabola whose arc length matches the cable, UV v along the length
//! (`TileMaterial` repeats), u around. Positions are relative to the cable's start (UE cm,
//! world axes); the instance transform is a translation to the start.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use super::math::D3;
use super::staticmesh::{MeshLod, Section, StaticMaterial, StaticMesh};
use crate::provider::Provider;
use crate::zen::ObjRef;

/// Package-path marker of a cable mesh.
pub const TAG: &str = "#cable";
/// The pseudo package cable meshes are keyed under.
pub const PACKAGE: &str = "/OpenHL/Cable";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CableParams {
    /// End point relative to the start (UE cm, world axes).
    pub end: [f64; 3],
    pub length: f64,
    pub width: f64,
    pub sides: u32,
    pub segments: u32,
    pub tile: f64,
    /// Material package path (`/Game/...`), object name after the last `/`.
    pub material: String,
}

impl CableParams {
    pub fn path(&self) -> String {
        format!("{PACKAGE}{TAG}{}", serde_json::to_string(self).unwrap_or_default())
    }

    pub fn parse(path: &str) -> Option<CableParams> {
        serde_json::from_str(path.split_once(TAG)?.1).ok()
    }

    /// Points along the resting cable (start at the origin).
    pub fn points(&self) -> Vec<D3> {
        let e = D3::new(self.end[0], self.end[1], self.end[2]);
        let chord = e.len().max(1e-3);
        // Parabolic sag h for arc length L over chord C: L ≈ C + 8h²/(3C).
        let slack = (self.length - chord).max(0.0);
        let h = (3.0 * chord * slack / 8.0).sqrt();
        let n = self.segments.clamp(2, 64) as usize;
        (0..=n)
            .map(|i| {
                let t = i as f64 / n as f64;
                e.scale(t).add(D3::new(0.0, 0.0, -4.0 * h * t * (1.0 - t)))
            })
            .collect()
    }
}

fn cross(a: D3, b: D3) -> D3 {
    D3::new(a.y * b.z - a.z * b.y, a.z * b.x - a.x * b.z, a.x * b.y - a.y * b.x)
}

fn norm(a: D3) -> D3 {
    let l = a.len();
    if l > 1e-9 { a.scale(1.0 / l) } else { D3::new(0.0, 0.0, 1.0) }
}

/// Builds the cable's mesh from its tagged path (the material resolved in the install).
pub fn decode(p: &Provider, path: &str) -> Result<StaticMesh> {
    let c = CableParams::parse(path).context("cable parameters")?;
    let pts = c.points();
    let sides = c.sides.clamp(3, 12) as usize;
    let r = (c.width * 0.5).max(0.5);
    let (mut pos, mut tx, mut tz, mut uv, mut idx) = (vec![], vec![], vec![], vec![], vec![]);
    let total: f64 = pts.windows(2).map(|w| w[1].sub(w[0]).len()).sum::<f64>().max(1e-3);
    let mut along = 0.0;
    for (i, &pt) in pts.iter().enumerate() {
        if i > 0 {
            along += pt.sub(pts[i - 1]).len();
        }
        let dir = norm(if i + 1 < pts.len() { pts[i + 1].sub(pt) } else { pt.sub(pts[i - 1]) });
        let side = norm(cross(dir, D3::new(0.0, 0.0, 1.0)));
        let side = if side.len() < 0.5 { D3::new(1.0, 0.0, 0.0) } else { side };
        let up = norm(cross(side, dir));
        for k in 0..=sides {
            let a = std::f64::consts::TAU * k as f64 / sides as f64;
            let n = side.scale(a.cos()).add(up.scale(a.sin()));
            let v = pt.add(n.scale(r));
            pos.push([v.x as f32, v.y as f32, v.z as f32]);
            tz.push([n.x as f32, n.y as f32, n.z as f32, 1.0]);
            tx.push([dir.x as f32, dir.y as f32, dir.z as f32, 0.0]);
            uv.push([(k as f64 / sides as f64) as f32, (along / total * c.tile.max(0.01)) as f32]);
        }
    }
    let ring = (sides + 1) as u32;
    for i in 0..(pts.len() as u32 - 1) {
        for k in 0..sides as u32 {
            let (a, b) = (i * ring + k, (i + 1) * ring + k);
            idx.extend_from_slice(&[a, b, a + 1, a + 1, b, b + 1]);
        }
    }
    let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
    for v in &pos {
        for k in 0..3 {
            lo[k] = lo[k].min(v[k]);
            hi[k] = hi[k].max(v[k]);
        }
    }
    let origin = [(lo[0] + hi[0]) * 0.5, (lo[1] + hi[1]) * 0.5, (lo[2] + hi[2]) * 0.5];
    let extent = [(hi[0] - lo[0]) * 0.5, (hi[1] - lo[1]) * 0.5, (hi[2] - lo[2]) * 0.5];
    let material = p.header_by_path(c.material.split('.').next().unwrap_or(&c.material)).ok().and_then(|h| h.main_export().map(|i| ObjRef::Export { pkg: h.id, index: i as u32 })).unwrap_or(ObjRef::Null);
    let name = c.material.rsplit('/').next().unwrap_or("").split('.').next().unwrap_or("").to_owned();
    let n = pos.len() as u32;
    let lod = MeshLod {
        index: 0,
        sections: vec![Section { material_index: 0, first_index: 0, num_triangles: (idx.len() / 3) as u32, min_vertex: 0, max_vertex: n.saturating_sub(1), enable_collision: false, cast_shadow: true }],
        positions: pos,
        tangent_x: tx,
        tangent_z: tz,
        uvs: vec![uv],
        indices: idx,
        full_precision_uvs: true,
        source: "cable",
        ..Default::default()
    };
    Ok(StaticMesh {
        path: path.to_owned(),
        name: "Cable".into(),
        lods: vec![lod],
        origin,
        extent,
        radius: (extent[0] * extent[0] + extent[1] * extent[1] + extent[2] * extent[2]).sqrt(),
        screen_sizes: vec![1.0],
        materials: vec![StaticMaterial { slot_name: "Cable".into(), material, material_name: name, material_path: Some(c.material.clone()) }],
        body_setup: ObjRef::Null,
        skipped_lods: vec![],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sag_matches_length() {
        let c = CableParams { end: [200.0, 0.0, 0.0], length: 240.0, width: 4.0, sides: 6, segments: 32, tile: 1.0, material: String::new() };
        let p = c.points();
        let len: f64 = p.windows(2).map(|w| w[1].sub(w[0]).len()).sum();
        assert!((len - 240.0).abs() < 6.0, "{len}");
        assert!(p[16].z < -50.0);
    }

    #[test]
    fn path_round_trips() {
        let c = CableParams { end: [1.0, 2.0, 3.0], length: 10.0, width: 2.0, sides: 4, segments: 8, tile: 1.0, material: "/Game/M/MI_Rope".into() };
        assert_eq!(CableParams::parse(&c.path()), Some(c));
    }
}
