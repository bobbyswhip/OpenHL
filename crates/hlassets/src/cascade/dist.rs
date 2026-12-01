//! Cascade distributions: UE4.27 `FRawDistributionFloat` / `FRawDistributionVector` (a cooked
//! `FDistributionLookupTable`) and the `UDistribution*` objects the cooker keeps when it cannot bake
//! one (instance parameters) or when the raw struct only names its object.
//!
//! Lookup tables, as cooked by HL (checked against the Creator Kit's editor curves for
//! `P_Waterfall_Base` / `P_Waterfall_LargeMist`, see `super` docs):
//! - `Op` 1 (`RDO_None`): one value per sample; `Op` 2 (`RDO_Random`): a (min, max) pair per
//!   sample, `SubEntryStride` apart, picked uniformly; `Op` 3 (`RDO_Extreme`): min or max.
//! - sample index = `(t − TimeBias) · TimeScale` (`TimeScale` = (EntryCount − 1) / curve length),
//!   linear between samples and clamped at the ends.
//! - `LockFlag` (vectors): `EDVLF_XY` 1, `XZ` 2, `YZ` 3, `XYZ` 4 share one random number.

use crate::niagara::vm::Rng;

pub const OP_NONE: u8 = 1;
pub const OP_RANDOM: u8 = 2;
pub const OP_EXTREME: u8 = 3;

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Instance parameters (`UParticleSystemComponent::InstanceParameters`, a WorldFX preset's
/// `CascadeInstanceParameters`): name → 1 float (scalar), 2 (random scalar: high, low), 3 (vector),
/// 4 (colour) or 6 (random vector: high xyz, low xyz).
#[derive(Clone, Debug, Default)]
pub struct Params(pub Vec<(String, Vec<f32>)>);

impl Params {
    /// UE names compare case-insensitively.
    pub fn get(&self, name: &str) -> Option<&[f32]> {
        self.0.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_slice())
    }
    pub fn set(&mut self, name: &str, v: Vec<f32>) {
        match self.0.iter_mut().find(|(n, _)| n.eq_ignore_ascii_case(name)) {
            Some(slot) => slot.1 = v,
            None => self.0.push((name.to_owned(), v)),
        }
    }
}

/// `FDistributionLookupTable`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Table {
    pub values: Vec<f32>,
    pub op: u8,
    pub entry_count: u8,
    pub entry_stride: u8,
    pub sub_entry_stride: u8,
    pub time_scale: f32,
    pub time_bias: f32,
    pub lock_flag: u8,
}

impl Table {
    /// Usable as cooked (`Op` set and values present).
    pub fn baked(&self) -> bool {
        self.op != 0 && !self.values.is_empty()
    }

    /// `FDistributionLookupTable::GetEntry`: the two samples around `t` and the blend between.
    fn entry(&self, t: f32) -> (usize, usize, f32) {
        let n = (self.entry_count as usize).max(1);
        let idx = ((t - self.time_bias) * self.time_scale).max(0.0);
        let i1 = (idx as usize).min(n - 1);
        let i2 = (i1 + 1).min(n - 1);
        (i1, i2, (idx - i1 as f32).clamp(0.0, 1.0))
    }

    fn at(&self, i: usize) -> f32 {
        self.values.get(i).copied().unwrap_or(0.0)
    }

    /// Samples `out.len()` components at `t` (`rand` draws one uniform [0, 1) per axis).
    pub fn sample(&self, t: f32, out: &mut [f32], rng: &mut Rng) {
        let (i1, i2, a) = self.entry(t);
        let es = (self.entry_stride as usize).max(1);
        let ss = self.sub_entry_stride as usize;
        let (b1, b2) = (i1 * es, i2 * es);
        match self.op {
            OP_RANDOM | OP_EXTREME => {
                let mut r = [rng.frac(), 0.0, 0.0];
                if out.len() > 1 {
                    r[1] = rng.frac();
                    r[2] = rng.frac();
                    lock(self.lock_flag, &mut r);
                }
                if self.op == OP_EXTREME {
                    r = r.map(|x| if x > 0.5 { 1.0 } else { 0.0 });
                }
                for (k, o) in out.iter_mut().enumerate() {
                    let lo = lerp(self.at(b1 + k), self.at(b1 + ss + k), r[k.min(2)]);
                    let hi = lerp(self.at(b2 + k), self.at(b2 + ss + k), r[k.min(2)]);
                    *o = lerp(lo, hi, a);
                }
            }
            _ => {
                for (k, o) in out.iter_mut().enumerate() {
                    *o = lerp(self.at(b1 + k), self.at(b2 + k), a);
                }
            }
        }
    }
}

/// `EDistributionVectorLockFlags` on per-axis random numbers / values.
pub fn lock(flag: u8, r: &mut [f32; 3]) {
    match flag {
        1 => r[1] = r[0],
        2 => r[2] = r[0],
        3 => r[2] = r[1],
        4 => {
            r[1] = r[0];
            r[2] = r[0];
        }
        _ => {}
    }
}

/// `EInterpCurveMode`, reduced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interp {
    Linear,
    Constant,
    /// `CIM_Curve*`: Hermite with the stored tangents.
    Cubic,
}

/// One `FInterpCurvePoint*` (`out`, tangents: `width` components each).
#[derive(Clone, Debug, PartialEq)]
pub struct Point {
    pub t: f32,
    pub out: Vec<f32>,
    pub arrive: Vec<f32>,
    pub leave: Vec<f32>,
    pub mode: Interp,
}

/// `FInterpCurve*` (float, vector, vector2D, two vectors), `width` components per point.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Curve {
    pub points: Vec<Point>,
}

impl Curve {
    /// `FInterpCurve::Eval` (clamped before the first / after the last point).
    pub fn eval(&self, t: f32, out: &mut [f32]) {
        let pts = &self.points;
        let get = |v: &[f32], k: usize| v.get(k).copied().unwrap_or(0.0);
        let Some(first) = pts.first() else {
            out.iter_mut().for_each(|o| *o = 0.0);
            return;
        };
        let last = pts.last().expect("non-empty");
        if pts.len() == 1 || t <= first.t {
            out.iter_mut().enumerate().for_each(|(k, o)| *o = get(&first.out, k));
            return;
        }
        if t >= last.t {
            out.iter_mut().enumerate().for_each(|(k, o)| *o = get(&last.out, k));
            return;
        }
        let i = pts.windows(2).position(|w| t < w[1].t).unwrap_or(pts.len() - 2);
        let (p0, p1) = (&pts[i], &pts[i + 1]);
        let diff = p1.t - p0.t;
        let a = if diff > 0.0 { (t - p0.t) / diff } else { 0.0 };
        for (k, o) in out.iter_mut().enumerate() {
            let (v0, v1) = (get(&p0.out, k), get(&p1.out, k));
            *o = match p0.mode {
                Interp::Constant => v0,
                Interp::Linear => lerp(v0, v1, a),
                Interp::Cubic => {
                    let (t0, t1) = (get(&p0.leave, k) * diff, get(&p1.arrive, k) * diff);
                    let (a2, a3) = (a * a, a * a * a);
                    v0 * (2.0 * a3 - 3.0 * a2 + 1.0) + t0 * (a3 - 2.0 * a2 + a) + v1 * (-2.0 * a3 + 3.0 * a2) + t1 * (a3 - a2)
                }
            };
        }
    }
}

/// `UDistributionFloatParticleParameter` / `UDistributionVectorParticleParameter`: an instance
/// parameter mapped from its input range to its output range (`DPM_Normal`), its absolute value
/// mapped (`DPM_Abs`) or taken as is (`DPM_Direct`); `constant` when the component does not set it.
#[derive(Clone, Debug, PartialEq)]
pub struct Param {
    pub name: String,
    pub min_in: [f32; 3],
    pub max_in: [f32; 3],
    pub min_out: [f32; 3],
    pub max_out: [f32; 3],
    /// 0 normal, 1 abs, 2 direct (per axis for vectors).
    pub modes: [u8; 3],
    pub constant: [f32; 3],
}

impl Param {
    fn map(&self, k: usize, x: f32) -> f32 {
        match self.modes[k] {
            2 => x,
            m => {
                let x = if m == 1 { x.abs() } else { x };
                let (lo, hi) = (self.min_in[k], self.max_in[k]);
                if hi <= lo {
                    return self.min_out[k];
                }
                self.min_out[k] + (x.clamp(lo, hi) - lo) * (self.max_out[k] - self.min_out[k]) / (hi - lo)
            }
        }
    }

    fn raw(&self, params: &Params, rng: &mut Rng) -> [f32; 3] {
        let pick = |hi: f32, lo: f32, r: f32| lerp(lo, hi, r);
        match params.get(&self.name) {
            Some([x]) => [*x; 3],
            Some([hi, lo]) => [pick(*hi, *lo, rng.frac()); 3],
            Some([x, y, z]) | Some([x, y, z, _]) => [*x, *y, *z],
            Some([hx, hy, hz, lx, ly, lz]) => {
                let r = rng.frac();
                [pick(*hx, *lx, r), pick(*hy, *ly, r), pick(*hz, *lz, r)]
            }
            _ => self.constant,
        }
    }
}

/// A float distribution as the cooker left it.
#[derive(Clone, Debug, PartialEq)]
pub enum FloatDist {
    Const(f32),
    Table(Table),
    Uniform(f32, f32),
    Curve(Curve),
    /// `UDistributionFloatUniformCurve`: (min, max) curves, picked uniformly.
    UniformCurve(Curve),
    Param(Param),
}

impl Default for FloatDist {
    fn default() -> Self {
        FloatDist::Const(0.0)
    }
}

impl FloatDist {
    pub fn sample(&self, t: f32, params: &Params, rng: &mut Rng) -> f32 {
        match self {
            FloatDist::Const(c) => *c,
            FloatDist::Table(tb) => {
                let mut o = [0.0];
                tb.sample(t, &mut o, rng);
                o[0]
            }
            FloatDist::Uniform(lo, hi) => lerp(*lo, *hi, rng.frac()),
            FloatDist::Curve(c) => {
                let mut o = [0.0];
                c.eval(t, &mut o);
                o[0]
            }
            FloatDist::UniformCurve(c) => {
                let mut o = [0.0; 2];
                c.eval(t, &mut o);
                lerp(o[0], o[1], rng.frac())
            }
            FloatDist::Param(p) => {
                let r = p.raw(params, rng);
                p.map(0, r[0])
            }
        }
    }

    /// The value when nothing random or time-varying is involved (tests, logs).
    pub fn constant(&self) -> Option<f32> {
        match self {
            FloatDist::Const(c) => Some(*c),
            FloatDist::Table(t) if t.entry_count <= 1 && t.op == OP_NONE => t.values.first().copied(),
            _ => None,
        }
    }
}

/// A vector distribution as the cooker left it (`lock`: `EDistributionVectorLockFlags`).
#[derive(Clone, Debug, PartialEq)]
pub enum VecDist {
    Const([f32; 3], u8),
    Table(Table),
    Uniform { min: [f32; 3], max: [f32; 3], lock: u8 },
    Curve(Curve, u8),
    /// `UDistributionVectorUniformCurve`: points hold (max xyz, min xyz).
    UniformCurve(Curve, u8),
    Param(Param),
}

impl Default for VecDist {
    fn default() -> Self {
        VecDist::Const([0.0; 3], 0)
    }
}

impl VecDist {
    pub fn sample(&self, t: f32, params: &Params, rng: &mut Rng) -> [f32; 3] {
        let locked = |mut v: [f32; 3], l: u8| {
            lock(l, &mut v);
            v
        };
        match self {
            VecDist::Const(c, l) => locked(*c, *l),
            VecDist::Table(tb) => {
                let mut o = [0.0; 3];
                tb.sample(t, &mut o, rng);
                o
            }
            VecDist::Uniform { min, max, lock: l } => {
                let mut r = [rng.frac(), rng.frac(), rng.frac()];
                lock(*l, &mut r);
                [lerp(min[0], max[0], r[0]), lerp(min[1], max[1], r[1]), lerp(min[2], max[2], r[2])]
            }
            VecDist::Curve(c, l) => {
                let mut o = [0.0; 3];
                c.eval(t, &mut o);
                locked(o, *l)
            }
            VecDist::UniformCurve(c, l) => {
                let mut o = [0.0; 6];
                c.eval(t, &mut o);
                let mut r = [rng.frac(), rng.frac(), rng.frac()];
                lock(*l, &mut r);
                [lerp(o[3], o[0], r[0]), lerp(o[4], o[1], r[1]), lerp(o[5], o[2], r[2])]
            }
            VecDist::Param(p) => {
                let r = p.raw(params, rng);
                [p.map(0, r[0]), p.map(1, r[1]), p.map(2, r[2])]
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(values: &[f32], op: u8, count: u8, stride: u8, sub: u8, scale: f32) -> Table {
        Table { values: values.to_vec(), op, entry_count: count, entry_stride: stride, sub_entry_stride: sub, time_scale: scale, time_bias: 0.0, lock_flag: 0 }
    }

    /// `P_Waterfall_Base`'s SubImageIndex ramp: 32 samples over relative time, `TimeScale` 31.
    #[test]
    fn curve_table_samples_by_time() {
        let v: Vec<f32> = (0..32).map(|i| i as f32 * 25.0 / 31.0).collect();
        let t = table(&v, OP_NONE, 32, 1, 0, 31.0);
        let mut rng = Rng(7);
        let at = |x: f32, rng: &mut Rng| FloatDist::Table(t.clone()).sample(x, &Params::default(), rng);
        assert_eq!(at(0.0, &mut rng), 0.0);
        assert!((at(1.0, &mut rng) - 25.0).abs() < 1e-4);
        assert!((at(0.5, &mut rng) - 12.5).abs() < 1e-3, "{}", at(0.5, &mut rng));
        assert!((at(2.0, &mut rng) - 25.0).abs() < 1e-4, "clamped after the end");
    }

    /// `ParticleModuleLifetime` (0.6..1.0, `Op` 2) and `SizeMultiplyLife` (2 samples, 0 → 3).
    #[test]
    fn random_and_two_sample_tables() {
        let life = table(&[0.6, 1.0], OP_RANDOM, 1, 2, 1, 0.0);
        let mut rng = Rng(12345);
        let (mut lo, mut hi) = (f32::MAX, f32::MIN);
        for _ in 0..2000 {
            let v = FloatDist::Table(life.clone()).sample(0.3, &Params::default(), &mut rng);
            lo = lo.min(v);
            hi = hi.max(v);
        }
        assert!(lo >= 0.6 && hi <= 1.0 && lo < 0.62 && hi > 0.98, "{lo}..{hi}");
        let mult = table(&[0.0, 0.0, 0.0, 3.0, 3.0, 3.0], OP_NONE, 2, 3, 0, 1.0);
        let v = VecDist::Table(mult).sample(0.5, &Params::default(), &mut rng);
        assert_eq!(v, [1.5, 1.5, 1.5]);
    }

    /// `StartSize` 50..200 with `LockFlag` XY: x and y share their random number, z its own.
    #[test]
    fn locked_axes_share_the_random_number() {
        let mut t = table(&[50.0, 50.0, 0.0, 200.0, 200.0, 0.0], OP_RANDOM, 1, 6, 3, 0.0);
        t.lock_flag = 1;
        let mut rng = Rng(99);
        for _ in 0..100 {
            let v = VecDist::Table(t.clone()).sample(0.0, &Params::default(), &mut rng);
            assert_eq!(v[0], v[1]);
            assert!((50.0..=200.0).contains(&v[0]) && v[2] == 0.0);
        }
    }

    /// `SplashWidth` (0..1000 → 0..1000, default 300) and `SpawnScale` (0..3 → 0..3).
    #[test]
    fn instance_parameters_map_and_default() {
        let p = Param { name: "SplashWidth".into(), min_in: [0.0; 3], max_in: [1000.0; 3], min_out: [0.0; 3], max_out: [1000.0; 3], modes: [0; 3], constant: [300.0; 3] };
        let d = FloatDist::Param(p);
        let mut rng = Rng(1);
        assert_eq!(d.sample(0.0, &Params::default(), &mut rng), 300.0);
        let mut ps = Params::default();
        ps.set("splashwidth", vec![450.0]);
        assert_eq!(d.sample(0.0, &ps, &mut rng), 450.0, "names are case-insensitive");
        ps.set("SplashWidth", vec![5000.0]);
        assert_eq!(d.sample(0.0, &ps, &mut rng), 1000.0, "clamped to the input range");
    }

    #[test]
    fn interp_curves() {
        let pt = |t: f32, v: f32, mode| Point { t, out: vec![v], arrive: vec![0.0], leave: vec![0.0], mode };
        let c = Curve { points: vec![pt(0.0, 0.0, Interp::Linear), pt(0.3, 0.3, Interp::Linear), pt(1.0, 0.0, Interp::Linear)] };
        let mut o = [0.0];
        c.eval(0.15, &mut o);
        assert!((o[0] - 0.15).abs() < 1e-6);
        c.eval(0.65, &mut o);
        assert!((o[0] - 0.15).abs() < 1e-6);
        // Flat tangents: a smoothstep between the points.
        let c = Curve { points: vec![pt(0.0, 2.0, Interp::Cubic), pt(1.0, 24.0, Interp::Linear)] };
        c.eval(0.5, &mut o);
        assert!((o[0] - 13.0).abs() < 1e-4);
        c.eval(1.5, &mut o);
        assert_eq!(o[0], 24.0);
    }
}
