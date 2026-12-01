//! The Hogwarts Express line (docs/design/polish-ledger.md "World life"): `BP_Hogwarts_Express_Navigation_Spline`'s
//! `TrainNavigationSplineComponent` in `Overland_Global_Tech` holds the whole track as a Hermite spline (UE
//! `SplineCurves.Position`: points with arrive / leave tangents, parameter = point index). Exported once to
//! `expressline.json` in Bevy metres (`x, z, y` swap, world origin subtracted) with the baked arc length per segment.

use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::props::Value;
use crate::provider::Provider;
use crate::zen::Object;

pub const VERSION: u32 = 1;
const MAP: &str = "/Game/Levels/Overland/Overland_Global_Tech";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
pub struct Line {
    /// Spline points in Bevy metres: (position, arrive tangent, leave tangent).
    pub points: Vec<([f32; 3], [f32; 3], [f32; 3])>,
    /// Arc length (m) at each point (`len[0] = 0`), measured over 16 samples per segment.
    pub len: Vec<f32>,
}

impl Line {
    pub fn total(&self) -> f32 {
        self.len.last().copied().unwrap_or(0.0)
    }

    fn seg(&self, i: usize, t: f32) -> ([f32; 3], [f32; 3]) {
        let (p0, _, l0) = self.points[i];
        let (p1, a1, _) = self.points[i + 1];
        let (t2, t3) = (t * t, t * t * t);
        let h = [2.0 * t3 - 3.0 * t2 + 1.0, t3 - 2.0 * t2 + t, -2.0 * t3 + 3.0 * t2, t3 - t2];
        let dh = [6.0 * t2 - 6.0 * t, 3.0 * t2 - 4.0 * t + 1.0, -6.0 * t2 + 6.0 * t, 3.0 * t2 - 2.0 * t];
        let mut pos = [0.0; 3];
        let mut d = [0.0; 3];
        for k in 0..3 {
            pos[k] = h[0] * p0[k] + h[1] * l0[k] + h[2] * p1[k] + h[3] * a1[k];
            d[k] = dh[0] * p0[k] + dh[1] * l0[k] + dh[2] * p1[k] + dh[3] * a1[k];
        }
        (pos, d)
    }

    /// Position and unit tangent at arc length `s` metres (clamped to the line).
    pub fn at(&self, s: f32) -> ([f32; 3], [f32; 3]) {
        if self.points.len() < 2 {
            return ([0.0; 3], [1.0, 0.0, 0.0]);
        }
        let s = s.clamp(0.0, self.total());
        let i = self.len.partition_point(|l| *l <= s).saturating_sub(1).min(self.points.len() - 2);
        let (a, b) = (self.len[i], self.len[i + 1]);
        let t = if b > a { (s - a) / (b - a) } else { 0.0 };
        let (pos, d) = self.seg(i, t);
        let n = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt().max(1e-6);
        (pos, [d[0] / n, d[1] / n, d[2] / n])
    }

    /// Arc length of the point on the line nearest `p` (coarse: the sampled segments), and its distance.
    pub fn nearest(&self, p: [f32; 3]) -> (f32, f32) {
        let mut best = (0.0, f32::INFINITY);
        for i in 0..self.points.len().saturating_sub(1) {
            for k in 0..8 {
                let t = k as f32 / 8.0;
                let (q, _) = self.seg(i, t);
                let d = ((q[0] - p[0]).powi(2) + (q[1] - p[1]).powi(2) + (q[2] - p[2]).powi(2)).sqrt();
                if d < best.1 {
                    best = (self.len[i] + (self.len[i + 1] - self.len[i]) * t, d);
                }
            }
        }
        best
    }
}

fn bevy(v: [f32; 3], origin: [f32; 3], scale: f32) -> [f32; 3] {
    [(v[0] - origin[0]) * scale, (v[2] - origin[2]) * scale, (v[1] - origin[1]) * scale]
}

/// Reads the track from the install. `origin_ue_cm` is the world's origin (`world.json`).
pub fn build(p: &Provider, origin_ue_cm: [f32; 3]) -> Result<Line> {
    let h = p.header_by_path(MAP)?;
    let mut line = Line::default();
    for i in 0..h.exports.len() {
        if p.class_name(&h, i) != "TrainNavigationSplineComponent" {
            continue;
        }
        let o = Object::load(p, h.clone(), i)?;
        let Some(Value::Struct { props: curves, .. }) = o.props.get("SplineCurves") else { continue };
        let Some(Value::Struct { props: pos, .. }) = curves.get("Position") else { continue };
        let Some(Value::Array(points)) = pos.get("Points") else { continue };
        for pt in points {
            let Value::Struct { props, .. } = pt else { continue };
            let v = |k: &str| props.vector(k).unwrap_or([0.0; 3]);
            line.points.push((bevy(v("OutVal"), origin_ue_cm, 0.01), bevy(v("ArriveTangent"), [0.0; 3], 0.01), bevy(v("LeaveTangent"), [0.0; 3], 0.01)));
        }
        break;
    }
    anyhow::ensure!(line.points.len() >= 2, "no Hogwarts Express spline in {MAP}");
    line.len.push(0.0);
    for i in 0..line.points.len() - 1 {
        let mut acc = 0.0;
        let mut prev = line.seg(i, 0.0).0;
        for k in 1..=16 {
            let q = line.seg(i, k as f32 / 16.0).0;
            acc += ((q[0] - prev[0]).powi(2) + (q[1] - prev[1]).powi(2) + (q[2] - prev[2]).powi(2)).sqrt();
            prev = q;
        }
        let last = *line.len.last().unwrap_or(&0.0);
        line.len.push(last + acc);
    }
    Ok(line)
}

#[derive(Serialize, Deserialize)]
struct Cache {
    version: u32,
    line: Line,
}

pub fn load_cached(cache: &Path) -> Option<Line> {
    let c: Cache = serde_json::from_slice(&std::fs::read(cache).ok()?).ok()?;
    (c.version == VERSION).then_some(c.line)
}

pub fn load_or_build(p: &Provider, origin_ue_cm: [f32; 3], cache: &Path) -> Result<(Line, bool)> {
    if let Some(l) = load_cached(cache) {
        return Ok((l, true));
    }
    let line = build(p, origin_ue_cm)?;
    if let Some(d) = cache.parent() {
        std::fs::create_dir_all(d).ok();
    }
    crate::cache::write_file_atomic(cache, &serde_json::to_vec(&Cache { version: VERSION, line: line.clone() })?).with_context(|| format!("writing {}", cache.display()))?;
    Ok((line, false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn straight_line_arc_length_and_lookup() {
        let mut l = Line::default();
        l.points = vec![([0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [10.0, 0.0, 0.0]), ([10.0, 0.0, 0.0], [10.0, 0.0, 0.0], [10.0, 0.0, 0.0])];
        l.len = vec![0.0, 10.0];
        let (p, d) = l.at(5.0);
        assert!((p[0] - 5.0).abs() < 1e-3 && d[0] > 0.99);
        let (s, dist) = l.nearest([5.0, 0.0, 3.0]);
        assert!((s - 5.0).abs() < 1.5 && (dist - 3.0).abs() < 0.5);
    }
}
