//! UE-space math in double precision and the single UE → glTF conversion
//! (docs/design/M2-level-format.md, tools/hlconv/README.md "Coordinate
//! conventions"): position `(x, z, y) * 0.01`, quaternion `(x, z, y, −w)`
//! (w ≥ 0), scale `(x, z, y)`. Same algebra as hlconv's `LevelMath.cs`.

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct D3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

// Named like hlconv's LevelMath.cs helpers (component-wise mul), called by name throughout.
#[allow(clippy::should_implement_trait)]
impl D3 {
    pub const ZERO: D3 = D3 { x: 0.0, y: 0.0, z: 0.0 };
    pub const ONE: D3 = D3 { x: 1.0, y: 1.0, z: 1.0 };
    pub fn new(x: f64, y: f64, z: f64) -> D3 {
        D3 { x, y, z }
    }
    pub fn from_f32(v: [f32; 3]) -> D3 {
        D3::new(v[0] as f64, v[1] as f64, v[2] as f64)
    }
    pub fn add(self, o: D3) -> D3 {
        D3::new(self.x + o.x, self.y + o.y, self.z + o.z)
    }
    pub fn sub(self, o: D3) -> D3 {
        D3::new(self.x - o.x, self.y - o.y, self.z - o.z)
    }
    pub fn scale(self, s: f64) -> D3 {
        D3::new(self.x * s, self.y * s, self.z * s)
    }
    pub fn mul(self, o: D3) -> D3 {
        D3::new(self.x * o.x, self.y * o.y, self.z * o.z)
    }
    pub fn len(self) -> f64 {
        (self.x * self.x + self.y * self.y + self.z * self.z).sqrt()
    }
    pub fn max_abs(self) -> f64 {
        self.x.abs().max(self.y.abs()).max(self.z.abs())
    }
    pub fn min(self, o: D3) -> D3 {
        D3::new(self.x.min(o.x), self.y.min(o.y), self.z.min(o.z))
    }
    pub fn max(self, o: D3) -> D3 {
        D3::new(self.x.max(o.x), self.y.max(o.y), self.z.max(o.z))
    }
    pub fn arr(self) -> [f64; 3] {
        [self.x, self.y, self.z]
    }
    pub fn dot(self, o: D3) -> f64 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }
    pub fn cross(self, o: D3) -> D3 {
        D3::new(self.y * o.z - self.z * o.y, self.z * o.x - self.x * o.z, self.x * o.y - self.y * o.x)
    }
    pub fn normalized(self) -> D3 {
        let l = self.len();
        if l < 1e-12 { self } else { self.scale(1.0 / l) }
    }
}

/// Quaternion, Hamilton product, v' = q v q* (UE's FQuat algebra).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DQ {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub w: f64,
}

#[allow(clippy::should_implement_trait)]
impl DQ {
    pub const IDENTITY: DQ = DQ { x: 0.0, y: 0.0, z: 0.0, w: 1.0 };
    pub fn new(x: f64, y: f64, z: f64, w: f64) -> DQ {
        DQ { x, y, z, w }
    }
    pub fn mul(self, b: DQ) -> DQ {
        let a = self;
        DQ::new(
            a.w * b.x + a.x * b.w + a.y * b.z - a.z * b.y,
            a.w * b.y - a.x * b.z + a.y * b.w + a.z * b.x,
            a.w * b.z + a.x * b.y - a.y * b.x + a.z * b.w,
            a.w * b.w - a.x * b.x - a.y * b.y - a.z * b.z,
        )
    }
    pub fn normalized(self) -> DQ {
        let n = (self.x * self.x + self.y * self.y + self.z * self.z + self.w * self.w).sqrt();
        if n < 1e-12 { DQ::IDENTITY } else { DQ::new(self.x / n, self.y / n, self.z / n, self.w / n) }
    }
    /// UE `FQuat::RotateVector`.
    /// Conjugate (the inverse rotation for a unit quaternion).
    pub fn conj(self) -> DQ {
        DQ::new(-self.x, -self.y, -self.z, self.w)
    }
    pub fn rotate(self, v: D3) -> D3 {
        let tx = 2.0 * (self.y * v.z - self.z * v.y);
        let ty = 2.0 * (self.z * v.x - self.x * v.z);
        let tz = 2.0 * (self.x * v.y - self.y * v.x);
        D3::new(
            v.x + self.w * tx + (self.y * tz - self.z * ty),
            v.y + self.w * ty + (self.z * tx - self.x * tz),
            v.z + self.w * tz + (self.x * ty - self.y * tx),
        )
    }
    /// UE4 `FRotator::Quaternion()` (degrees; pitch about Y, yaw about Z, roll about X).
    pub fn from_rotator(pitch: f64, yaw: f64, roll: f64) -> DQ {
        let h = std::f64::consts::PI / 360.0;
        let (sp, cp) = ((pitch % 360.0) * h).sin_cos();
        let (sy, cy) = ((yaw % 360.0) * h).sin_cos();
        let (sr, cr) = ((roll % 360.0) * h).sin_cos();
        DQ::new(
            cr * sp * sy - sr * cp * cy,
            -cr * sp * cy - sr * cp * sy,
            cr * cp * sy - sr * sp * cy,
            cr * cp * cy + sr * sp * sy,
        )
    }
    pub fn from_f32(q: [f32; 4]) -> DQ {
        DQ::new(q[0] as f64, q[1] as f64, q[2] as f64, q[3] as f64).normalized()
    }
    /// Rotation of `deg` around a unit `axis`.
    pub fn from_axis_angle(axis: D3, deg: f64) -> DQ {
        let h = deg.to_radians() * 0.5;
        let (s, c) = h.sin_cos();
        DQ::new(axis.x * s, axis.y * s, axis.z * s, c)
    }
    /// Shortest-arc rotation mapping unit vector `from` onto unit vector `to`
    /// (used for spline-mesh chord placement: aligning the mesh's forward axis).
    pub fn align(from: D3, to: D3) -> DQ {
        let d = from.dot(to);
        if d > 1.0 - 1e-9 {
            return DQ::IDENTITY;
        }
        if d < -1.0 + 1e-9 {
            // 180°: any axis perpendicular to `from` gives the same result.
            let perp = if from.x.abs() < 0.9 { D3::new(1.0, 0.0, 0.0) } else { D3::new(0.0, 1.0, 0.0) };
            let axis = from.cross(perp).normalized();
            return DQ::new(axis.x, axis.y, axis.z, 0.0);
        }
        let c = from.cross(to);
        DQ::new(c.x, c.y, c.z, 1.0 + d).normalized()
    }
    /// Yaw in degrees (UE Z-up).
    pub fn yaw_deg(self) -> f64 {
        (2.0 * (self.w * self.z + self.x * self.y)).atan2(1.0 - 2.0 * (self.y * self.y + self.z * self.z)).to_degrees()
    }
}

/// UE `FTransform` (scale, rotate, translate). `compose(child, parent)` = UE's `child * parent`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Xf {
    pub t: D3,
    pub r: DQ,
    pub s: D3,
}

impl Xf {
    pub const IDENTITY: Xf = Xf { t: D3::ZERO, r: DQ::IDENTITY, s: D3::ONE };
    pub fn compose(child: Xf, parent: Xf) -> Xf {
        Xf { t: parent.r.rotate(parent.s.mul(child.t)).add(parent.t), r: parent.r.mul(child.r).normalized(), s: parent.s.mul(child.s) }
    }
    pub fn apply(&self, p: D3) -> D3 {
        self.r.rotate(self.s.mul(p)).add(self.t)
    }
    /// Relative transform from `RelativeLocation/Rotation/Scale3D` values.
    pub fn from_parts(loc: Option<[f32; 3]>, rot: Option<[f32; 3]>, scale: Option<[f32; 3]>) -> Xf {
        Xf {
            t: loc.map_or(D3::ZERO, D3::from_f32),
            r: rot.map_or(DQ::IDENTITY, |r| DQ::from_rotator(r[0] as f64, r[1] as f64, r[2] as f64)),
            s: scale.map_or(D3::ONE, D3::from_f32),
        }
    }
    /// A (tagged) `Transform` struct: Rotation (Quat), Translation, Scale3D.
    pub fn from_quat_parts(t: [f32; 3], q: [f32; 4], s: [f32; 3]) -> Xf {
        Xf { t: D3::from_f32(t), r: DQ::from_f32(q), s: D3::from_f32(s) }
    }
}

/// `FTransform::SetFromMatrix` on a row-major UE `FMatrix` (f32, as UE/CUE4Parse
/// compute it), then widened like hlconv's `Xf.From(FTransform)`.
pub fn transform_from_matrix(m: &[f32; 16]) -> Xf {
    let mut a = *m;
    let det = det4(&a);
    // ExtractScaling (tolerance SMALL_NUMBER = 1e-8).
    let mut scale = [0f32; 3];
    for (row, s) in scale.iter_mut().enumerate() {
        let o = row * 4;
        let sq = a[o] * a[o] + a[o + 1] * a[o + 1] + a[o + 2] * a[o + 2];
        if sq > 1e-8 {
            let v = sq.sqrt();
            *s = v;
            let inv = 1.0 / v;
            a[o] *= inv;
            a[o + 1] *= inv;
            a[o + 2] *= inv;
        }
    }
    if det < 0.0 {
        scale[0] = -scale[0];
        a[0] = -a[0];
        a[1] = -a[1];
        a[2] = -a[2];
    }
    let q = quat_from_matrix(&a);
    let t = [m[12], m[13], m[14]];
    // CUE4Parse normalises the float quaternion; hlconv then widens and normalises again.
    let n = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    let q = if n > 1e-8 { [q[0] / n, q[1] / n, q[2] / n, q[3] / n] } else { [0.0, 0.0, 0.0, 1.0] };
    Xf { t: D3::from_f32(t), r: DQ::from_f32(q), s: D3::from_f32(scale) }
}

fn det4(m: &[f32; 16]) -> f32 {
    let g = |r: usize, c: usize| m[r * 4 + c];
    g(0, 0) * (g(1, 1) * (g(2, 2) * g(3, 3) - g(2, 3) * g(3, 2)) - g(2, 1) * (g(1, 2) * g(3, 3) - g(1, 3) * g(3, 2)) + g(3, 1) * (g(1, 2) * g(2, 3) - g(1, 3) * g(2, 2)))
        - g(1, 0) * (g(0, 1) * (g(2, 2) * g(3, 3) - g(2, 3) * g(3, 2)) - g(2, 1) * (g(0, 2) * g(3, 3) - g(0, 3) * g(3, 2)) + g(3, 1) * (g(0, 2) * g(2, 3) - g(0, 3) * g(2, 2)))
        + g(2, 0) * (g(0, 1) * (g(1, 2) * g(3, 3) - g(1, 3) * g(3, 2)) - g(1, 1) * (g(0, 2) * g(3, 3) - g(0, 3) * g(3, 2)) + g(3, 1) * (g(0, 2) * g(1, 3) - g(0, 3) * g(1, 2)))
        - g(3, 0) * (g(0, 1) * (g(1, 2) * g(2, 3) - g(1, 3) * g(2, 2)) - g(1, 1) * (g(0, 2) * g(2, 3) - g(0, 3) * g(2, 2)) + g(2, 1) * (g(0, 2) * g(1, 3) - g(0, 3) * g(1, 2)))
}

/// UE `FQuat(const FMatrix&)` on a rotation (scale-removed) matrix.
///
/// UE itself never special-cases a degenerate (near-zero-scale) axis here: `SetFromMatrix`
/// zeroes/leaves-unnormalised whatever row had ~0 scale and runs this same trace formula on it
/// regardless, so a door-frame trim or handrail cap with e.g. `RelativeScale3D = (0.0001, 1, 1)`
/// still gets a real rotation out of the other two (valid, orthonormal) rows — forcing identity
/// here (as this used to) silently discarded that and rendered such parts unrotated.
fn quat_from_matrix(m: &[f32; 16]) -> [f32; 4] {
    let g = |r: usize, c: usize| m[r * 4 + c];
    let tr = g(0, 0) + g(1, 1) + g(2, 2);
    if tr > 0.0 {
        let inv_s = 1.0 / (tr + 1.0).sqrt();
        let w = 0.5 * (1.0 / inv_s);
        let s = 0.5 * inv_s;
        [(g(1, 2) - g(2, 1)) * s, (g(2, 0) - g(0, 2)) * s, (g(0, 1) - g(1, 0)) * s, w]
    } else {
        let mut i = 0;
        if g(1, 1) > g(0, 0) {
            i = 1;
        }
        if g(2, 2) > g(i, i) {
            i = 2;
        }
        let nxt = [1, 2, 0];
        let j = nxt[i];
        let k = nxt[j];
        // Only non-negative for a genuinely orthonormal input; a degenerate (zero-scale-axis)
        // matrix can push it slightly below 0 from float error, which would otherwise NaN.
        let s = (g(i, i) - g(j, j) - g(k, k) + 1.0).max(0.0);
        let inv_s = 1.0 / s.sqrt();
        let mut qt = [0f32; 4];
        qt[i] = 0.5 * (1.0 / inv_s);
        let s = 0.5 * inv_s;
        qt[3] = (g(j, k) - g(k, j)) * s;
        qt[j] = (g(i, j) + g(j, i)) * s;
        qt[k] = (g(i, k) + g(k, i)) * s;
        qt
    }
}

/// UE → glTF (the one conversion).
pub mod gl {
    use super::{D3, DQ};
    pub fn pos(ue: D3) -> D3 {
        D3::new(ue.x * 0.01, ue.z * 0.01, ue.y * 0.01)
    }
    pub fn dir(ue: D3) -> D3 {
        D3::new(ue.x, ue.z, ue.y)
    }
    pub fn rot(q: DQ) -> DQ {
        let r = DQ::new(q.x, q.z, q.y, -q.w);
        if r.w < 0.0 { DQ::new(-r.x, -r.y, -r.z, -r.w) } else { r }
    }
    /// .NET `Math.Round(v, digits)` (banker's rounding on the scaled value).
    pub fn r(v: f64, digits: i32) -> f64 {
        let p = 10f64.powi(digits);
        let x = v * p;
        let rounded = x.round_ties_even();
        let out = rounded / p;
        if out == 0.0 { 0.0 } else { out }
    }
    pub fn arr(v: D3, digits: i32) -> [f64; 3] {
        [r(v.x, digits), r(v.y, digits), r(v.z, digits)]
    }
    pub fn qarr(q: DQ) -> [f64; 4] {
        [r(q.x, 6), r(q.y, 6), r(q.z, 6), r(q.w, 6)]
    }
}

/// World AABB of a mesh's (origin, extent) box under a transform.
pub fn world_aabb(origin: D3, extent: D3, w: &Xf) -> (D3, D3) {
    let mut lo = D3::new(f64::MAX, f64::MAX, f64::MAX);
    let mut hi = D3::new(f64::MIN, f64::MIN, f64::MIN);
    for i in 0..8 {
        let c = origin.add(D3::new(
            if i & 1 == 0 { -extent.x } else { extent.x },
            if i & 2 == 0 { -extent.y } else { extent.y },
            if i & 4 == 0 { -extent.z } else { extent.z },
        ));
        let p = w.apply(c);
        lo = lo.min(p);
        hi = hi.max(p);
    }
    (lo, hi)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotator_yaw_90_rotates_x_to_y() {
        let q = DQ::from_rotator(0.0, 90.0, 0.0);
        let v = q.rotate(D3::new(1.0, 0.0, 0.0));
        assert!((v.x).abs() < 1e-9 && (v.y - 1.0).abs() < 1e-9);
    }

    /// rc90 (`gates::door_native_rotator`): UE yaw -90° is +90° about glb +Y, the turn the client
    /// gave frameless door leaves since RC27.
    #[test]
    fn door_native_yaw_is_a_glb_quarter_turn() {
        let q = gl::rot(DQ::from_rotator(0.0, -90.0, 0.0));
        assert!((q.y - std::f64::consts::FRAC_1_SQRT_2).abs() < 1e-9 && (q.w - std::f64::consts::FRAC_1_SQRT_2).abs() < 1e-9, "{q:?}");
    }

    #[test]
    fn matrix_roundtrip() {
        // Yaw 30°, scale (2, -1, 3), translation (10, 20, 30): build the UE row-major matrix.
        let q = DQ::from_rotator(0.0, 30.0, 0.0);
        let s = D3::new(2.0, -1.0, 3.0);
        let ax = [D3::new(1.0, 0.0, 0.0), D3::new(0.0, 1.0, 0.0), D3::new(0.0, 0.0, 1.0)];
        let mut m = [0f32; 16];
        for (row, a) in ax.iter().enumerate() {
            let v = q.rotate(*a).scale([s.x, s.y, s.z][row]);
            m[row * 4] = v.x as f32;
            m[row * 4 + 1] = v.y as f32;
            m[row * 4 + 2] = v.z as f32;
        }
        m[12] = 10.0;
        m[13] = 20.0;
        m[14] = 30.0;
        m[15] = 1.0;
        let x = transform_from_matrix(&m);
        // Same placement of every point (the sign may move between axes).
        let orig = Xf { t: D3::new(10.0, 20.0, 30.0), r: q, s };
        for p in [D3::new(1.0, 2.0, 3.0), D3::new(-4.0, 0.5, 9.0)] {
            assert!(x.apply(p).sub(orig.apply(p)).len() < 1e-4);
        }
    }

    #[test]
    fn matrix_decompose_keeps_rotation_on_degenerate_axis() {
        // A component scaled ~0 on X (a thin trim/cap) but with a real yaw on the surviving
        // Y/Z rows must still decompose to that yaw, not identity.
        let q = DQ::from_rotator(0.0, 40.0, 0.0);
        let ax = [D3::new(1.0, 0.0, 0.0), D3::new(0.0, 1.0, 0.0), D3::new(0.0, 0.0, 1.0)];
        let s = [1e-6, 1.0, 1.0];
        let mut m = [0f32; 16];
        for (row, a) in ax.iter().enumerate() {
            let v = q.rotate(*a).scale(s[row]);
            m[row * 4] = v.x as f32;
            m[row * 4 + 1] = v.y as f32;
            m[row * 4 + 2] = v.z as f32;
        }
        m[15] = 1.0;
        let x = transform_from_matrix(&m);
        assert!((x.r.rotate(D3::new(0.0, 0.0, 1.0)).sub(q.rotate(D3::new(0.0, 0.0, 1.0))).len()) < 1e-3);
    }

    #[test]
    fn align_maps_from_onto_to() {
        let from = D3::new(1.0, 0.0, 0.0);
        let to = D3::new(0.0, 1.0, 0.0).normalized();
        let q = DQ::align(from, to);
        let r = q.rotate(from);
        assert!(r.sub(to).len() < 1e-9);
        // Opposite vectors (180°) must still land exactly on `to`.
        let q2 = DQ::align(D3::new(1.0, 0.0, 0.0), D3::new(-1.0, 0.0, 0.0));
        assert!(q2.rotate(D3::new(1.0, 0.0, 0.0)).sub(D3::new(-1.0, 0.0, 0.0)).len() < 1e-9);
    }

    #[test]
    fn dotnet_rounding() {
        assert_eq!(gl::r(2.5, 0), 2.0);
        assert_eq!(gl::r(0.125, 2), 0.12);
        assert_eq!(gl::r(-0.0000001, 4), 0.0);
    }
}
