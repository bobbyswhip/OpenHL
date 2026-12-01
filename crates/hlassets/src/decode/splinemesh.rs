//! `USplineMeshComponent` deformation (UE 4.27 `SplineMeshComponent.cpp`): a static mesh bent
//! along one cubic Hermite segment. Used for the segments too curved for the straight-chord
//! approximation in [`super::level`] (Overland cliffs, dirt banks, walls; Hogsmeade gutters and
//! curbs — docs/design/asset-gaps.md): each such component becomes its own pool mesh whose
//! package path carries the parameters (`<mesh>#spline{json}`), so the cache can rebuild it.
//!
//! Per vertex (UE space, cm): `alpha` = position along the forward axis between the mesh's
//! bounds (or `SplineBoundaryMin/Max`), the forward coordinate is zeroed, and the vertex goes
//! through the slice transform at `alpha`: origin = Hermite(StartPos, StartTangent, EndPos,
//! EndTangent), forward = its normalized derivative, X = (Up × forward), Y = forward × X, both
//! rolled by lerp(StartRoll, EndRoll), scaled by lerp(StartScale, EndScale) and offset by
//! lerp(StartOffset, EndOffset) (the lerps through SmoothStep when `bSmoothInterpRollScale`).

use serde::{Deserialize, Serialize};

use anyhow::Result;

use super::math::D3;
use super::staticmesh::{self, StaticMesh};
use crate::provider::Provider;

/// Package-path marker of a deformed spline mesh.
pub const TAG: &str = "#spline";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SplineParams {
    pub start_pos: [f64; 3],
    pub start_tangent: [f64; 3],
    pub start_scale: [f64; 2],
    pub start_roll: f64,
    pub start_offset: [f64; 2],
    pub end_pos: [f64; 3],
    pub end_tangent: [f64; 3],
    pub end_scale: [f64; 2],
    pub end_roll: f64,
    pub end_offset: [f64; 2],
    pub up: [f64; 3],
    /// 0 = X, 1 = Y, 2 = Z.
    pub axis: u8,
    pub smooth: bool,
    pub boundary: [f64; 2],
}

impl Default for SplineParams {
    /// `USplineMeshComponent`'s constructor defaults (the cooked data omits values equal to them).
    fn default() -> Self {
        SplineParams {
            start_pos: [0.0; 3],
            start_tangent: [100.0, 0.0, 0.0],
            start_scale: [1.0, 1.0],
            start_roll: 0.0,
            start_offset: [0.0; 2],
            end_pos: [100.0, 0.0, 0.0],
            end_tangent: [100.0, 0.0, 0.0],
            end_scale: [1.0, 1.0],
            end_roll: 0.0,
            end_offset: [0.0; 2],
            up: [0.0, 0.0, 1.0],
            axis: 0,
            smooth: false,
            boundary: [0.0, 0.0],
        }
    }
}

fn v(a: [f64; 3]) -> D3 {
    D3::new(a[0], a[1], a[2])
}

fn cross(a: D3, b: D3) -> D3 {
    D3::new(a.y * b.z - a.z * b.y, a.z * b.x - a.x * b.z, a.x * b.y - a.y * b.x)
}

fn norm(a: D3) -> D3 {
    let l = a.len();
    if l > 1e-9 { a.scale(1.0 / l) } else { D3::new(0.0, 0.0, 0.0) }
}

fn lerp2(a: [f64; 2], b: [f64; 2], t: f64) -> [f64; 2] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
}

/// One slice: origin, the three output axes for the mesh's local (forward-zeroed) coordinates.
struct Slice {
    origin: D3,
    /// Basis columns for local X, Y, Z (already scaled), UE `FTransform(X, Y, Z, origin)` order.
    cols: [D3; 3],
    /// Unscaled rotation columns (for normals / tangents).
    rot: [D3; 3],
}

impl SplineParams {
    /// The parameters as a pool path suffix (`#spline{json}`).
    pub fn tag(&self) -> String {
        format!("{TAG}{}", serde_json::to_string(self).unwrap_or_default())
    }

    /// Splits `<package>#spline{json}` into the package and its parameters.
    pub fn split(path: &str) -> (&str, Option<SplineParams>) {
        match path.split_once(TAG) {
            Some((pkg, json)) => (pkg, serde_json::from_str(json).ok()),
            None => (path, None),
        }
    }

    fn slice(&self, alpha: f64) -> Slice {
        let t = alpha;
        let (p0, t0, p1, t1) = (v(self.start_pos), v(self.start_tangent), v(self.end_pos), v(self.end_tangent));
        let (t2, t3) = (t * t, t * t * t);
        // FMath::CubicInterp / CubicInterpDerivative.
        let pos = p0.scale(2.0 * t3 - 3.0 * t2 + 1.0).add(t0.scale(t3 - 2.0 * t2 + t)).add(p1.scale(-2.0 * t3 + 3.0 * t2)).add(t1.scale(t3 - t2));
        let d = p0.scale(6.0 * t2 - 6.0 * t).add(t0.scale(3.0 * t2 - 4.0 * t + 1.0)).add(p1.scale(-6.0 * t2 + 6.0 * t)).add(t1.scale(3.0 * t2 - 2.0 * t));
        let mut dir = norm(d);
        if dir.len() < 0.5 {
            dir = norm(p1.sub(p0));
        }
        let up = v(self.up);
        let mut bx = norm(cross(up, dir));
        if bx.len() < 0.5 {
            bx = norm(cross(D3::new(1.0, 0.0, 0.0), dir));
        }
        let by = norm(cross(dir, bx));
        let h = if self.smooth { t * t * (3.0 - 2.0 * t) } else { t };
        let off = lerp2(self.start_offset, self.end_offset, h);
        let roll = self.start_roll + (self.end_roll - self.start_roll) * h;
        let sc = lerp2(self.start_scale, self.end_scale, h);
        let (s, c) = roll.sin_cos();
        let xv = bx.scale(c).sub(by.scale(s));
        let yv = by.scale(c).add(bx.scale(s));
        let origin = pos.add(xv.scale(off[0])).add(yv.scale(off[1]));
        // FTransform(SplineDir, XVec, YVec) for X forward, (YVec, SplineDir, XVec) for Y, (XVec, YVec, SplineDir) for Z;
        // scale (1, sx, sy) / (sy, 1, sx) / (sx, sy, 1).
        let (rot, scale) = match self.axis {
            1 => ([yv, dir, xv], [sc[1], 1.0, sc[0]]),
            2 => ([xv, yv, dir], [sc[0], sc[1], 1.0]),
            _ => ([dir, xv, yv], [1.0, sc[0], sc[1]]),
        };
        Slice { origin, cols: [rot[0].scale(scale[0]), rot[1].scale(scale[1]), rot[2].scale(scale[2])], rot }
    }

    /// Bends every LOD of `mesh` in place (positions, normals, tangents, bounds).
    pub fn deform(&self, mesh: &mut StaticMesh) {
        let a = self.axis as usize;
        let (lo, hi) = if self.boundary[0] != self.boundary[1] {
            (self.boundary[0], self.boundary[1])
        } else {
            let (o, e) = (mesh.origin[a] as f64, mesh.extent[a] as f64);
            (o - e, o + e)
        };
        let span = (hi - lo).abs().max(1e-3);
        let (mut bmin, mut bmax) = ([f64::MAX; 3], [f64::MIN; 3]);
        for (li, lod) in mesh.lods.iter_mut().enumerate() {
            for i in 0..lod.positions.len() {
                let p = lod.positions[i];
                let alpha = (p[a] as f64 - lo) / span;
                let s = self.slice(alpha);
                let mut l = [p[0] as f64, p[1] as f64, p[2] as f64];
                l[a] = 0.0;
                let w = s.origin.add(s.cols[0].scale(l[0])).add(s.cols[1].scale(l[1])).add(s.cols[2].scale(l[2]));
                lod.positions[i] = [w.x as f32, w.y as f32, w.z as f32];
                let rot = |t: [f32; 4]| -> [f32; 4] {
                    let r = norm(s.rot[0].scale(t[0] as f64).add(s.rot[1].scale(t[1] as f64)).add(s.rot[2].scale(t[2] as f64)));
                    [r.x as f32, r.y as f32, r.z as f32, t[3]]
                };
                if let Some(t) = lod.tangent_x.get_mut(i) {
                    *t = rot(*t);
                }
                if let Some(t) = lod.tangent_z.get_mut(i) {
                    *t = rot(*t);
                }
                if li == 0 {
                    for k in 0..3 {
                        let c = [w.x, w.y, w.z][k];
                        bmin[k] = bmin[k].min(c);
                        bmax[k] = bmax[k].max(c);
                    }
                }
            }
        }
        if bmin[0] <= bmax[0] {
            let o = [(bmin[0] + bmax[0]) * 0.5, (bmin[1] + bmax[1]) * 0.5, (bmin[2] + bmax[2]) * 0.5];
            let e = [(bmax[0] - bmin[0]) * 0.5, (bmax[1] - bmin[1]) * 0.5, (bmax[2] - bmin[2]) * 0.5];
            mesh.origin = [o[0] as f32, o[1] as f32, o[2] as f32];
            mesh.extent = [e[0] as f32, e[1] as f32, e[2] as f32];
            mesh.radius = (e[0] * e[0] + e[1] * e[1] + e[2] * e[2]).sqrt() as f32;
        }
    }
}

/// Decodes a pool mesh path: a plain package, or `<package>#spline{json}` bent by its parameters
/// (the result keeps the tagged path, so sidecars and keys match the pool entry).
/// Cables at rest (`#cable`, [`super::cablemesh`]) are built here too.
pub fn decode(p: &Provider, path: &str) -> Result<StaticMesh> {
    if path.contains(super::cablemesh::TAG) {
        return super::cablemesh::decode(p, path);
    }
    let (pkg, sp) = SplineParams::split(path);
    let mut m = staticmesh::decode(p, pkg)?;
    if let Some(sp) = sp {
        sp.deform(&mut m);
        m.path = path.to_owned();
    }
    Ok(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn straight_default_is_identity_along_x() {
        // Default params: a 100 cm straight segment along X; a mesh spanning x 0..100 maps onto itself.
        let p = SplineParams::default();
        let s = p.slice(0.5);
        assert!((s.origin.x - 50.0).abs() < 1e-6 && s.origin.y.abs() < 1e-6 && s.origin.z.abs() < 1e-6);
        assert!((s.cols[0].x - 1.0).abs() < 1e-9);
        // Local +Y stays +Y, +Z stays +Z.
        assert!((s.cols[1].y - 1.0).abs() < 1e-9 && (s.cols[2].z - 1.0).abs() < 1e-9);
    }

    #[test]
    fn tag_round_trips() {
        let p = SplineParams { start_roll: 0.25, axis: 1, ..Default::default() };
        let path = format!("/Game/M/SM_Wall{}", p.tag());
        let (pkg, q) = SplineParams::split(&path);
        assert_eq!(pkg, "/Game/M/SM_Wall");
        assert_eq!(q, Some(p));
    }

    #[test]
    fn quarter_turn_ends_rotated() {
        // A quarter circle in XY: the end slice's forward is +Y.
        let p = SplineParams { end_pos: [100.0, 100.0, 0.0], start_tangent: [157.0, 0.0, 0.0], end_tangent: [0.0, 157.0, 0.0], ..Default::default() };
        let s = p.slice(1.0);
        assert!((s.rot[0].y - 1.0).abs() < 1e-6, "{:?}", s.rot[0]);
        assert!((s.origin.x - 100.0).abs() < 1e-6 && (s.origin.y - 100.0).abs() < 1e-6);
    }
}
