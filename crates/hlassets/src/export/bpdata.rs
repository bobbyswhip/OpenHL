//! Readers for the data half of Blueprint-scripted world events (docs/design/polish-ledger.md "World life"): the
//! K2 graph itself is not decoded, but what it drives is plain data in the Blueprint's own package:
//! - **UE Timelines** (`TimelineTemplate`: float / vector / event tracks, each a curve export),
//! - **spline components** (`SplineComponent.SplineCurves`: Hermite points + the distance reparameterisation table
//!   that `GetLocationAtDistanceAlongSpline` uses) with their relative transform.
//! Hand ports (kites, fireworks, the squid) evaluate these to bake motion into a solved [`super::scenerig::Timeline`].

use std::collections::HashMap;

use crate::props::{Properties, Value};
use crate::provider::Provider;
use crate::zen::{ObjRef, Object, PackageHeader};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Interp {
    Constant,
    Linear,
    Cubic,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CurveKey {
    pub time: f32,
    pub value: f32,
    pub interp: Interp,
    pub arrive: f32,
    pub leave: f32,
}

/// A rich float curve (`FRichCurve`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Curve(pub Vec<CurveKey>);

impl Curve {
    /// Value at `t` (clamped to the first / last key; UE's cubic uses the keys' tangents times the key spacing).
    pub fn eval(&self, t: f32) -> f32 {
        let (Some(first), Some(last)) = (self.0.first(), self.0.last()) else { return 0.0 };
        if t <= first.time {
            return first.value;
        }
        if t >= last.time {
            return last.value;
        }
        let i = self.0.partition_point(|k| k.time <= t).saturating_sub(1);
        let (a, b) = (self.0[i], self.0[i + 1]);
        let d = b.time - a.time;
        if d <= 0.0 {
            return a.value;
        }
        let u = (t - a.time) / d;
        match a.interp {
            Interp::Constant => a.value,
            Interp::Linear => a.value + (b.value - a.value) * u,
            Interp::Cubic => {
                let (u2, u3) = (u * u, u * u * u);
                (2.0 * u3 - 3.0 * u2 + 1.0) * a.value + (u3 - 2.0 * u2 + u) * a.leave * d + (-2.0 * u3 + 3.0 * u2) * b.value + (u3 - u2) * b.arrive * d
            }
        }
    }
    pub fn end_time(&self) -> f32 {
        self.0.last().map_or(0.0, |k| k.time)
    }
}

/// One `TimelineTemplate`.
#[derive(Clone, Debug, Default)]
pub struct BpTimeline {
    /// `TimelineLength` (s at play rate 1); with `LengthMode = TL_LastKeyFrame` it is the last key's time.
    pub length: f32,
    pub looping: bool,
    pub floats: HashMap<String, Curve>,
    pub vectors: HashMap<String, [Curve; 3]>,
    /// Event tracks: track name -> key times.
    pub events: HashMap<String, Vec<f32>>,
}

fn export_of(h: &PackageHeader, p: &Provider, v: &Value) -> Option<usize> {
    match v {
        Value::Object(i) => match p.resolve_package_index(h, *i) {
            ObjRef::Export { pkg, index } if pkg == h.id => Some(index as usize),
            _ => None,
        },
        _ => None,
    }
}

fn curve_of(props: &Properties) -> Curve {
    let mut out = vec![];
    if let Some(keys) = props.strukt("FloatCurve").and_then(|c| c.array("Keys")) {
        for k in keys {
            let Value::Struct { props: k, .. } = k else { continue };
            let interp = match k.name("InterpMode").unwrap_or("") {
                m if m.ends_with("RCIM_Constant") => Interp::Constant,
                m if m.ends_with("RCIM_Cubic") => Interp::Cubic,
                _ => Interp::Linear,
            };
            out.push(CurveKey {
                time: k.f32("Time").unwrap_or(0.0),
                value: k.f32("Value").unwrap_or(0.0),
                interp,
                arrive: k.f32("ArriveTangent").unwrap_or(0.0),
                leave: k.f32("LeaveTangent").unwrap_or(0.0),
            });
        }
    }
    Curve(out)
}

/// A `CurveVector` export holds `FloatCurves[3]`, each `{Keys}` directly (no `FloatCurve` wrapper).
fn vector_curves(props: &Properties) -> [Curve; 3] {
    let mut out: [Curve; 3] = Default::default();
    if let Some(a) = props.array("FloatCurves") {
        for (i, c) in a.iter().take(3).enumerate() {
            if let Value::Struct { props, .. } = c {
                let wrapped = Properties(vec![crate::props::Property { name: "FloatCurve".into(), array_index: 0, value: Value::Struct { ty: String::new(), props: props.clone() } }]);
                out[i] = curve_of(&wrapped);
            }
        }
    }
    out
}

/// Every `TimelineTemplate` of a Blueprint package, by its `VariableName` (`MoveAlongSpline`).
pub fn read_timelines(p: &Provider, h: &std::sync::Arc<PackageHeader>) -> HashMap<String, BpTimeline> {
    let mut out = HashMap::new();
    let load = |i: usize| Object::load(p, h.clone(), i).ok();
    for i in 0..h.exports.len() {
        if p.class_name(h, i) != "TimelineTemplate" {
            continue;
        }
        let Some(o) = load(i) else { continue };
        let Some(name) = o.props.name("VariableName").map(str::to_owned) else { continue };
        let mut t = BpTimeline { length: o.props.f32("TimelineLength").unwrap_or(0.0), looping: o.props.bool("bLoop").unwrap_or(false), ..Default::default() };
        for tr in o.props.array("FloatTracks").unwrap_or(&[]) {
            let Value::Struct { props, .. } = tr else { continue };
            if let (Some(n), Some(c)) = (props.name("TrackName"), props.get("CurveFloat").and_then(|v| export_of(h, p, v)).and_then(load)) {
                t.floats.insert(n.to_owned(), curve_of(&c.props));
            }
        }
        for tr in o.props.array("VectorTracks").unwrap_or(&[]) {
            let Value::Struct { props, .. } = tr else { continue };
            if let (Some(n), Some(c)) = (props.name("TrackName"), props.get("CurveVector").and_then(|v| export_of(h, p, v)).and_then(load)) {
                t.vectors.insert(n.to_owned(), vector_curves(&c.props));
            }
        }
        for tr in o.props.array("EventTracks").unwrap_or(&[]) {
            let Value::Struct { props, .. } = tr else { continue };
            if let (Some(n), Some(c)) = (props.name("TrackName"), props.get("CurveKeys").and_then(|v| export_of(h, p, v)).and_then(load)) {
                t.events.insert(n.to_owned(), curve_of(&c.props).0.iter().map(|k| k.time).collect());
            }
        }
        // `TL_LastKeyFrame`: the timeline runs to its last key.
        if o.props.name("LengthMode").is_some_and(|m| m.ends_with("TL_LastKeyFrame")) {
            let last = t.floats.values().map(Curve::end_time).chain(t.vectors.values().flat_map(|v| v.iter().map(Curve::end_time))).fold(0.0, f32::max);
            if last > 0.0 {
                t.length = last;
            }
        }
        out.insert(name, t);
    }
    out
}

/// One point of a spline: (position, arrive tangent, leave tangent), UE centimetres.
pub type SplinePoint = ([f32; 3], [f32; 3], [f32; 3]);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Spline {
    /// The component's own transform relative to its Blueprint's root (UE cm, yaw degrees).
    pub rel_loc: [f32; 3],
    pub rel_yaw_deg: f32,
    pub closed: bool,
    pub points: Vec<SplinePoint>,
    /// `ReparamTable`: (distance cm, input key) pairs.
    pub reparam: Vec<(f32, f32)>,
}

impl Spline {
    /// Total length (cm).
    pub fn length(&self) -> f32 {
        self.reparam.last().map_or(0.0, |r| r.0)
    }

    /// Position (cm) in the spline's own frame at input key `u`.
    fn at_key(&self, u: f32) -> [f32; 3] {
        let n = self.points.len();
        if n == 0 {
            return [0.0; 3];
        }
        if n == 1 {
            return self.points[0].0;
        }
        // A closed spline has a virtual last point at key `n` that repeats the first.
        let segs = if self.closed { n } else { n - 1 };
        let u = u.clamp(0.0, segs as f32);
        let i = (u.floor() as usize).min(segs - 1);
        let t = u - i as f32;
        let (p0, _, l0) = self.points[i];
        let (p1, a1, _) = self.points[(i + 1) % n];
        let (t2, t3) = (t * t, t * t * t);
        let h = [2.0 * t3 - 3.0 * t2 + 1.0, t3 - 2.0 * t2 + t, -2.0 * t3 + 3.0 * t2, t3 - t2];
        let mut out = [0.0; 3];
        for k in 0..3 {
            out[k] = h[0] * p0[k] + h[1] * l0[k] + h[2] * p1[k] + h[3] * a1[k];
        }
        out
    }

    /// `GetLocationAtDistanceAlongSpline(d, Local)`: position (cm, spline frame).
    pub fn at_distance_local(&self, d: f32) -> [f32; 3] {
        let d = d.clamp(0.0, self.length());
        let i = self.reparam.partition_point(|r| r.0 <= d).saturating_sub(1).min(self.reparam.len().saturating_sub(2));
        let u = match (self.reparam.get(i), self.reparam.get(i + 1)) {
            (Some(a), Some(b)) if b.0 > a.0 => a.1 + (b.1 - a.1) * (d - a.0) / (b.0 - a.0),
            (Some(a), _) => a.1,
            _ => 0.0,
        };
        self.at_key(u)
    }

    /// Same, in the Blueprint root's frame (the component's relative transform applied: yaw then offset).
    pub fn at_distance(&self, d: f32) -> [f32; 3] {
        let p = self.at_distance_local(d);
        let (s, c) = self.rel_yaw_deg.to_radians().sin_cos();
        [self.rel_loc[0] + p[0] * c - p[1] * s, self.rel_loc[1] + p[0] * s + p[1] * c, self.rel_loc[2] + p[2]]
    }
}

/// Every `SplineComponent` of a Blueprint package by export name (`Deploy_GEN_VARIABLE` -> `Deploy`).
pub fn read_splines(p: &Provider, h: &std::sync::Arc<PackageHeader>) -> HashMap<String, Spline> {
    let mut out = HashMap::new();
    for i in 0..h.exports.len() {
        if p.class_name(h, i) != "SplineComponent" {
            continue;
        }
        let Ok(o) = Object::load(p, h.clone(), i) else { continue };
        let name = h.exports[i].name.trim_end_matches("_GEN_VARIABLE").to_owned();
        let mut s = Spline { rel_loc: o.props.vector("RelativeLocation").unwrap_or([0.0; 3]), rel_yaw_deg: o.props.rotator("RelativeRotation").map_or(0.0, |r| r[1]), ..Default::default() };
        let Some(Value::Struct { props: curves, .. }) = o.props.get("SplineCurves") else { continue };
        if let Some(Value::Struct { props: pos, .. }) = curves.get("Position") {
            s.closed = pos.bool("bIsLooped").unwrap_or(false);
            for pt in pos.array("Points").unwrap_or(&[]) {
                let Value::Struct { props, .. } = pt else { continue };
                let v = |k: &str| props.vector(k).unwrap_or([0.0; 3]);
                s.points.push((v("OutVal"), v("ArriveTangent"), v("LeaveTangent")));
            }
        }
        if let Some(Value::Struct { props: rp, .. }) = curves.get("ReparamTable") {
            for pt in rp.array("Points").unwrap_or(&[]) {
                let Value::Struct { props, .. } = pt else { continue };
                s.reparam.push((props.f32("InVal").unwrap_or(0.0), props.f32("OutVal").unwrap_or(0.0)));
            }
        }
        out.insert(name, s);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curve_linear_and_clamped() {
        let k = |time, value| CurveKey { time, value, interp: Interp::Linear, arrive: 0.0, leave: 0.0 };
        let c = Curve(vec![k(0.0, 0.0), k(2.0, 4.0)]);
        assert_eq!(c.eval(-1.0), 0.0);
        assert_eq!(c.eval(1.0), 2.0);
        assert_eq!(c.eval(9.0), 4.0);
    }

    #[test]
    fn spline_distance_lookup() {
        // A straight 100 cm segment, reparam 1:1.
        let s = Spline {
            points: vec![([0.0; 3], [100.0, 0.0, 0.0], [100.0, 0.0, 0.0]), ([100.0, 0.0, 0.0], [100.0, 0.0, 0.0], [100.0, 0.0, 0.0])],
            reparam: vec![(0.0, 0.0), (100.0, 1.0)],
            ..Default::default()
        };
        assert!((s.at_distance(25.0)[0] - 25.0).abs() < 0.01);
        assert!((s.length() - 100.0).abs() < 0.01);
    }
}
