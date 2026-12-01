//! rc90 light (owner on rc89: "I walk through a place and it gets darker, then I stand in a small
//! sliver of light and the whole room lights up ... darker / brighter based on where the character
//! is"): HL's room probe volumes composited into one irradiance volume around the camera.
//!
//! Root cause (scratch notes rc90-light-protocol.md): Bevy draws 8 irradiance volumes per view and
//! `update_probes` kept the [`super::MAX_RESIDENT`] (5) volumes nearest the *camera* resident, the
//! Overland tiles first. In the Faculty Tower the camera has 65 HL room volumes within 25 m (rooms
//! 3-9 m across); two HN_BB tiles took two slots, so three room volumes lit the castle around the
//! camera and every other room surface in view fell back to the tile's light. Each step of the
//! camera re-ranked the rooms: a room lit up when its volume became one of the three nearest and
//! went back to the tile's light when the camera stepped away. HL draws every volume of every
//! streamed level, so its rooms never depend on where the camera stands.
//!
//! Here the room volumes (not the Overland tiles or their LODs, not HL's dark designs, nothing
//! larger than [`MEMBER_MAX_HALF_M`]) inside a box around the camera are baked into one atlas on a
//! worker: per texel and face, the same weighted blend the vendored irradiance_volume.wgsl makes of
//! every volume covering the point (Bevy's box falloff x HL's inside mask x 8^priority, HL's
//! light-leak offset along the face's normal), its weight relative to the highest member priority
//! in the alpha. The box is snapped to a world grid ([`SNAP_M`]), so it moves only when the camera
//! crosses a grid line, with every room within ~30 m in it; a move crossfades the new composite in
//! over the old one (the shared part has the same light, so nothing in view changes).
//! `OPENHL_PROBE_COMPOSITE=0`: the rc89 rule (each room volume resident by camera distance).

use super::*;

/// Composite texel size (m). HL's room volumes space their probes ~2 m apart (median 2.1 m).
pub const CELL_M: f32 = 1.0;
/// Half extents (m, Bevy axes) of the composite box.
pub const HALF_M: Vec3 = Vec3::new(40.0, 24.0, 40.0);
/// The box centre snaps to this grid (m): it stays put until the camera crosses a grid line, and the
/// camera is always at least `HALF_M - SNAP_M / 2` inside it.
pub const SNAP_M: Vec3 = Vec3::new(16.0, 8.0, 16.0);
/// Volumes with a larger box half-diagonal (m) stay single volumes (courtyard / EXT boxes that span
/// the whole box; few, and resident by distance as before).
pub const MEMBER_MAX_HALF_M: f32 = 20.0;
/// The composite's own edge fade (m).
pub const EDGE_M: f32 = 2.0;
/// Least seconds between two composite builds while a composite is drawn (a broom crossing the castle).
pub const MIN_INTERVAL_S: f32 = 1.0;
/// Bevy's light-probe falloff floor (light_probe.wgsl).
const FALLOFF_MIN: f32 = 0.0001;
/// The shader's inside-mask clip (irradiance_volume.wgsl).
const ALPHA_CLIP: f32 = 0.00001;
/// The least alpha a covered composite texel keeps (above the shader's clip).
const ALPHA_FLOOR: f32 = 0.00002;
/// The shader's priority saturation (8^12).
const PRIO_SAT: f32 = 12.0;

/// `OPENHL_PROBE_COMPOSITE=0`: off (rc89 residency).
pub fn enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_PROBE_COMPOSITE").is_ok_and(|v| v.trim() == "0" || v.eq_ignore_ascii_case("off")))
}

/// Which composite the camera wants: the world it is for and the snapped grid cell.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    pub world: Option<String>,
    pub cell: IVec3,
}

/// The grid cell of a camera position.
pub fn snap(cam: Vec3) -> IVec3 {
    (cam / SNAP_M).round().as_ivec3()
}

/// The composite box of a grid cell: min corner (m) and texel counts (Bevy axes).
pub fn bounds(cell: IVec3) -> (Vec3, UVec3) {
    let centre = cell.as_vec3() * SNAP_M;
    let n = (HALF_M * 2.0 / CELL_M).ceil().as_uvec3();
    (centre - n.as_vec3() * CELL_M * 0.5, n)
}

/// Whether volume `v` (box transform `t`, half extents `half` in m) goes into the composite.
pub fn eligible(level: &str, dark: bool, half: Vec3) -> bool {
    !dark && !is_tile_lighting(level) && !is_lighting_lod(level) && half.length() <= MEMBER_MAX_HALF_M
}

/// The world-space AABB of an oriented box.
pub fn obb_aabb(t: &Transform) -> (Vec3, Vec3) {
    let m = Mat3::from_quat(t.rotation);
    let h = t.scale.abs() * 0.5;
    let e = Vec3::new(
        m.x_axis.x.abs() * h.x + m.y_axis.x.abs() * h.y + m.z_axis.x.abs() * h.z,
        m.x_axis.y.abs() * h.x + m.y_axis.y.abs() * h.y + m.z_axis.y.abs() * h.z,
        m.x_axis.z.abs() * h.x + m.y_axis.z.abs() * h.y + m.z_axis.z.abs() * h.z,
    );
    (t.translation - e, t.translation + e)
}

/// Whether an oriented box overlaps the composite box of `cell`.
pub fn overlaps(t: &Transform, cell: IVec3) -> bool {
    let (lo, hi) = obb_aabb(t);
    let (min, n) = bounds(cell);
    let max = min + n.as_vec3() * CELL_M;
    lo.cmple(max).all() && hi.cmpge(min).all()
}

/// One member volume ready to sample: its atlas as f32 RGBA (the layout of `build_atlas`).
pub struct Member {
    /// World -> the volume's unit cube (edges at +-0.5).
    pub light_from_world: bevy::math::Affine3A,
    pub dims: UVec3,
    pub atlas: Vec<f32>,
    pub falloff: Vec3,
    pub prio: f32,
    /// HL's light-leak correction (cells), 0 = none.
    pub leak: f32,
}

impl Member {
    /// From a built atlas (Rgba16Float bytes) and the volume's Bevy transform.
    pub fn new(t: &Transform, atlas: &[u8], dims: UVec3, falloff: Vec3, prio: f32, leak: f32) -> Self {
        let atlas = atlas.as_chunks::<2>().0.iter().map(|b| hlassets::decode::bc6h::half_to_f32(u16::from_le_bytes(*b))).collect();
        Self { light_from_world: t.compute_affine().inverse(), dims, atlas, falloff, prio, leak }
    }

    /// The shader's box weight at unit-cube position `l` (0 outside).
    fn falloff_weight(&self, l: Vec3) -> f32 {
        let f = self.falloff.max(Vec3::splat(FALLOFF_MIN));
        let a = ((Vec3::ONE - 2.0 * l.abs()) / (2.0 * f)).clamp(Vec3::ZERO, Vec3::ONE);
        a.min_element()
    }

    /// Trilinear RGBA of face `face` (0..6: +x -x +y -y +z -z, Bevy axes) at unit-cube position `l`,
    /// clamped as the shader clamps (`stp` within half a texel of the edge).
    fn sample(&self, l: Vec3, face: usize) -> Vec4 {
        let d = self.dims.max(UVec3::ONE);
        let res = d.as_vec3();
        let stp = ((l + 0.5) * res).clamp(Vec3::splat(0.5), res - 0.5) - 0.5;
        let i0 = stp.floor().max(Vec3::ZERO).as_uvec3().min(d - 1);
        let i1 = (i0 + 1).min(d - 1);
        let f = stp - i0.as_vec3();
        let (axis, neg) = (face / 2, face % 2);
        let (w, h) = (d.x as usize, 2 * d.y as usize);
        let at = |x: u32, y: u32, z: u32| {
            let o = (((z as usize + axis * d.z as usize) * h + y as usize + neg * d.y as usize) * w + x as usize) * 4;
            self.atlas.get(o..o + 4).map_or(Vec4::ZERO, |s| Vec4::new(s[0], s[1], s[2], s[3]))
        };
        let lx = |y: u32, z: u32| at(i0.x, y, z).lerp(at(i1.x, y, z), f.x);
        let ly = |z: u32| lx(i0.y, z).lerp(lx(i1.y, z), f.y);
        ly(i0.z).lerp(ly(i1.z), f.z)
    }

    /// The leak-corrected sample position for a face's normal (irradiance_volume.wgsl).
    fn leak_pos(&self, l: Vec3, face: usize) -> Vec3 {
        if self.leak <= 0.0 {
            return l;
        }
        let res = self.dims.max(UVec3::ONE).as_vec3();
        let nc = self.light_from_world.transform_vector3(face_dir(face)) * res;
        if nc.length_squared() <= 1e-12 { l } else { l + nc.normalize() * self.leak / res }
    }
}

/// The world (Bevy) direction of atlas face `face`.
pub fn face_dir(face: usize) -> Vec3 {
    let a = [Vec3::X, Vec3::Y, Vec3::Z][face / 2];
    if face % 2 == 0 { a } else { -a }
}

/// The composite atlas over the box at `min` with `n` texels of [`CELL_M`]: (Rgba16Float atlas, dims,
/// composite priority). `None` when no member covers any texel.
pub fn composite(members: &[Member], min: Vec3, n: UVec3) -> Option<(Vec<u8>, UVec3, f32)> {
    if members.is_empty() || n.min_element() == 0 {
        return None;
    }
    let prio = members.iter().map(|m| m.prio.clamp(0.0, PRIO_SAT)).fold(0.0f32, f32::max);
    let texels = (n.x * n.y * n.z) as usize;
    let mut rgb = vec![Vec3::ZERO; texels * 6];
    let mut wsum = vec![0.0f32; texels * 6];
    let idx = |x: u32, y: u32, z: u32| ((z * n.y + y) * n.x + x) as usize;
    for m in members {
        let world_from_light = m.light_from_world.inverse();
        // The member's texel range in the composite (its box's world AABB).
        let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
        for c in 0..8 {
            let p = Vec3::new(if c & 1 == 0 { -0.5 } else { 0.5 }, if c & 2 == 0 { -0.5 } else { 0.5 }, if c & 4 == 0 { -0.5 } else { 0.5 });
            let q = world_from_light.transform_point3(p);
            lo = lo.min(q);
            hi = hi.max(q);
        }
        let a = ((lo - min) / CELL_M - 0.5).floor().max(Vec3::ZERO).as_uvec3();
        let b = ((hi - min) / CELL_M - 0.5).ceil().max(Vec3::ZERO).as_uvec3().min(n - 1);
        if (lo - min).cmpgt(n.as_vec3() * CELL_M).any() || (hi - min).cmplt(Vec3::ZERO).any() {
            continue;
        }
        let k = (3.0 * (m.prio.clamp(0.0, PRIO_SAT) - prio)).exp2();
        for z in a.z..=b.z {
            for y in a.y..=b.y {
                for x in a.x..=b.x {
                    let p = min + (UVec3::new(x, y, z).as_vec3() + 0.5) * CELL_M;
                    let l = m.light_from_world.transform_point3(p);
                    let fw = m.falloff_weight(l);
                    if fw <= 0.0 {
                        continue;
                    }
                    let t = idx(x, y, z);
                    for face in 0..6 {
                        let lp = m.leak_pos(l, face);
                        // The shader reads the weight (inside mask) once, from the x slice.
                        let alpha = m.sample(lp, 0).w.clamp(0.0, 1.0);
                        if alpha < ALPHA_CLIP {
                            continue;
                        }
                        let w = fw * alpha * k;
                        let s = m.sample(lp, face);
                        rgb[t * 6 + face] += s.truncate() * w;
                        wsum[t * 6 + face] += w;
                    }
                }
            }
        }
    }
    if wsum.iter().all(|w| *w <= 0.0) {
        return None;
    }
    let mut filled: Vec<bool> = wsum.iter().map(|w| *w > 0.0).collect();
    for (c, w) in rgb.iter_mut().zip(&wsum) {
        if *w > 0.0 {
            *c /= *w;
        }
    }
    // Uncovered texels next to covered ones take their neighbours' light (the GPU filters light and
    // weight apart: a room's edge must not fade towards black, only towards no weight).
    for _ in 0..2 {
        let mut add = vec![];
        for z in 0..n.z {
            for y in 0..n.y {
                for x in 0..n.x {
                    let t = idx(x, y, z);
                    for face in 0..6 {
                        if filled[t * 6 + face] {
                            continue;
                        }
                        let (mut s, mut c) = (Vec3::ZERO, 0.0);
                        for (dx, dy, dz) in [(-1i32, 0i32, 0i32), (1, 0, 0), (0, -1, 0), (0, 1, 0), (0, 0, -1), (0, 0, 1)] {
                            let (qx, qy, qz) = (x as i32 + dx, y as i32 + dy, z as i32 + dz);
                            if qx < 0 || qy < 0 || qz < 0 || qx >= n.x as i32 || qy >= n.y as i32 || qz >= n.z as i32 {
                                continue;
                            }
                            let q = idx(qx as u32, qy as u32, qz as u32) * 6 + face;
                            if filled[q] {
                                s += rgb[q];
                                c += 1.0;
                            }
                        }
                        if c > 0.0 {
                            add.push((t * 6 + face, s / c));
                        }
                    }
                }
            }
        }
        if add.is_empty() {
            break;
        }
        for (q, v) in add {
            rgb[q] = v;
            filled[q] = true;
        }
    }
    let (w, h) = (n.x as usize, 2 * n.y as usize);
    let mut data = vec![0u8; w * h * 3 * n.z as usize * 8];
    for z in 0..n.z {
        for y in 0..n.y {
            for x in 0..n.x {
                let t = idx(x, y, z);
                let wmax = (0..6).map(|f| wsum[t * 6 + f]).fold(0.0f32, f32::max);
                let alpha = if wmax > 0.0 { wmax.clamp(ALPHA_FLOOR, 1.0) } else { 0.0 };
                for face in 0..6 {
                    let (axis, neg) = (face / 2, face % 2);
                    let ty = y as usize + neg * n.y as usize;
                    let pz = z as usize + axis * n.z as usize;
                    let o = ((pz * h + ty) * w + x as usize) * 8;
                    let c = rgb[t * 6 + face];
                    for (k, ch) in [c.x, c.y, c.z, alpha].into_iter().enumerate() {
                        let (ch, _) = atlas_texel(ch);
                        data[o + k * 2..o + k * 2 + 2].copy_from_slice(&crate::render::tonemap::f16_bits(ch).to_le_bytes());
                    }
                }
            }
        }
    }
    Some((data, n, prio))
}

/// The weight of a composite that is leaving: held at its weight while its successor fades in
/// (`successor` = Some(successor at full weight)), dropped once the successor is full, faded out
/// by `ds` when nothing replaces it.
pub fn leaving_fade(successor: Option<bool>, fade: f32, ds: f32) -> f32 {
    match successor {
        Some(true) => 0.0,
        Some(false) => fade,
        None => (fade - ds).max(0.0),
    }
}

/// The packed marker of a composite (see `hl_intensity`): its priority, no leak (baked per face).
pub fn intensity(prio: f32) -> f32 {
    -(1.0 + prio.round().clamp(0.0, PRIO_SAT))
}

/// The composite's Bevy transform and falloff for a grid cell.
pub fn transform(cell: IVec3) -> (Transform, Vec3) {
    let (min, n) = bounds(cell);
    let size = n.as_vec3() * CELL_M;
    (Transform { translation: min + size * 0.5, rotation: Quat::IDENTITY, scale: size }, Vec3::splat(EDGE_M) / size)
}

/// A finished composite build.
pub struct Built {
    pub atlas: Vec<u8>,
    pub dims: UVec3,
    pub prio: f32,
    /// Member payloads read for it (cached for the next build and the fog's sky visibility).
    pub raws: Vec<(usize, Arc<Vec<u8>>)>,
    pub ms: f32,
}

/// A drawn composite.
pub struct Live {
    pub key: Key,
    /// The blend it was built for (k0, k1, t, sky key).
    pub built: (usize, usize, f32, i32),
    pub members: Vec<usize>,
    pub entity: Entity,
    pub image: Handle<Image>,
    pub fade: f32,
    pub shown: f32,
    pub intensity: f32,
}

/// The composite's runtime state (in `Probes`).
#[derive(Default)]
pub struct State {
    /// The composite the camera wants now (`None`: no room volume around it).
    pub want: Option<Key>,
    /// A cell whose members turned out to cover no texel (not rebuilt again).
    pub empty: Option<Key>,
    pub live: Option<Live>,
    pub leaving: Vec<Live>,
    #[allow(clippy::type_complexity)]
    pub task: Option<(Key, (usize, usize, f32, i32), Vec<usize>, Task<Option<Built>>)>,
    pub last_start: f32,
    pub raws: HashMap<usize, Arc<Vec<u8>>>,
}

impl State {
    /// Whether the composite for the camera is drawn at full weight (or none is wanted).
    pub fn settled(&self) -> bool {
        match &self.want {
            None => true,
            Some(k) => self.live.as_ref().is_some_and(|l| &l.key == k && (l.fade >= 1.0 || !probe_fade_enabled())),
        }
    }

    /// Despawns everything at once (world swap, data swap).
    pub fn clear(&mut self, commands: &mut Commands) {
        for l in self.live.take().into_iter().chain(self.leaving.drain(..)) {
            commands.entity(l.entity).try_despawn();
        }
        self.task = None;
    }
}

/// Builds the composite for `key` from member volumes (clones prepared for the build, with their
/// blend keys and bounce scale) on the calling thread.
#[allow(clippy::type_complexity)]
pub fn build(key: &Key, vols: Vec<(usize, ProbeVolume, Option<Arc<Vec<u8>>>, (usize, usize, f32), f32)>, bin: &std::path::Path, origin: [f32; 3], sky: &[Vec3; 6], hemi: &[Vec3; 6]) -> Option<Built> {
    let start = std::time::Instant::now();
    let mut members = Vec::with_capacity(vols.len());
    let mut raws = Vec::with_capacity(vols.len());
    for (i, v, raw, (k0, k1, t), scale) in vols {
        let Some(raw) = raw.or_else(|| load_raw(&v, bin)) else { continue };
        let (atlas, dims) = build_atlas_padded(&v, &raw, k0, k1, t, sky, hemi, scale, 0);
        let (tr, _) = transform_of(&v, origin);
        let leak = if v.leak < 0.0 { DEFAULT_LEAK } else { v.leak }.clamp(0.0, 1.98);
        members.push(Member::new(&tr, &atlas, dims, volume_falloff(v.probes, 0), v.priority.round().clamp(0.0, prio_max()), leak));
        raws.push((i, raw));
    }
    let (min, n) = bounds(key.cell);
    let (atlas, dims, prio) = composite(&members, min, n)?;
    Some(Built { atlas, dims, prio, raws, ms: start.elapsed().as_secs_f32() * 1000.0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(x: f32) -> [u8; 2] {
        crate::render::tonemap::f16_bits(x).to_le_bytes()
    }

    /// A uniform 2x2x2 member atlas: every face `rgb`, alpha `a`.
    fn uniform_atlas(rgb: Vec3, a: f32) -> Vec<u8> {
        let texels = 2 * 4 * 6;
        (0..texels).flat_map(|_| [h(rgb.x), h(rgb.y), h(rgb.z), h(a)].concat()).collect()
    }

    fn member(centre: Vec3, size: f32, rgb: Vec3, prio: f32) -> Member {
        let t = Transform { translation: centre, rotation: Quat::IDENTITY, scale: Vec3::splat(size) };
        Member::new(&t, &uniform_atlas(rgb, 1.0), UVec3::splat(2), Vec3::splat(0.05), prio, 0.0)
    }

    fn read(atlas: &[u8], n: UVec3, x: u32, y: u32, z: u32, face: usize) -> Vec4 {
        let (w, h) = (n.x as usize, 2 * n.y as usize);
        let (axis, neg) = (face / 2, face % 2);
        let o = (((z as usize + axis * n.z as usize) * h + y as usize + neg * n.y as usize) * w + x as usize) * 8;
        let f = |k: usize| hlassets::decode::bc6h::half_to_f32(u16::from_le_bytes([atlas[o + k * 2], atlas[o + k * 2 + 1]]));
        Vec4::new(f(0), f(1), f(2), f(3))
    }

    /// The camera's grid cell, not its exact position, picks the composite: walking within a cell
    /// keeps the same box, and the box always reaches far past the 25 m room reach.
    #[test]
    fn composite_box_follows_the_grid_not_the_camera() {
        let a = snap(Vec3::new(49.3, 23.7, -67.3));
        assert_eq!(a, snap(Vec3::new(54.0, 26.0, -70.0)));
        for cam in [Vec3::new(49.3, 23.7, -67.3), Vec3::new(56.9, 23.7, -74.3), Vec3::new(-7.9, 3.9, 7.9)] {
            let (min, n) = bounds(snap(cam));
            let max = min + n.as_vec3() * CELL_M;
            let margin = (cam - min).min(max - cam);
            assert!(margin.cmpge(HALF_M - SNAP_M * 0.5 - Vec3::splat(0.01)).all(), "{cam} {margin}");
        }
    }

    /// Inside one member the composite carries its light; where two overlap the higher priority
    /// takes 8x per level, as the shader weighs them; outside every member the weight is 0 and the
    /// light is carried over from the neighbours (no fade to black at a room's edge).
    #[test]
    fn composite_blends_members_as_the_shader_does() {
        let (min, n) = (Vec3::ZERO, UVec3::new(12, 4, 4));
        let low = member(Vec3::new(4.0, 2.0, 2.0), 6.0, Vec3::splat(1.0), 1.0);
        let high = member(Vec3::new(6.0, 2.0, 2.0), 6.0, Vec3::splat(10.0), 2.0);
        let (atlas, dims, prio) = composite(&[low, high], min, n).unwrap();
        assert_eq!((dims, prio), (n, 2.0));
        // x = 1.5 m: only `low` (falloff ramp 0.3 m), at 1/8 of the composite's priority.
        let a = read(&atlas, n, 1, 2, 2, 0);
        assert!((a.x - 1.0).abs() < 1e-2 && (a.w - 0.125).abs() < 1e-3, "{a}");
        // x = 4.5 m: both at full weight: (1 + 8 * 10) / 9.
        let b = read(&atlas, n, 4, 2, 2, 3);
        assert!((b.x - 81.0 / 9.0).abs() < 0.05 && (b.w - 1.0).abs() < 1e-3, "{b}");
        // x = 10.5 m: outside both: no weight, the neighbour's light.
        let c = read(&atlas, n, 10, 2, 2, 0);
        assert_eq!(c.w, 0.0);
        assert!(c.x > 1.0, "{c}");
    }

    /// The inside mask clips a member as the shader clips it (alpha < 1e-5 contributes nothing).
    #[test]
    fn masked_members_add_nothing() {
        let t = Transform { translation: Vec3::splat(2.0), rotation: Quat::IDENTITY, scale: Vec3::splat(4.0) };
        let m = Member::new(&t, &uniform_atlas(Vec3::splat(5.0), 0.0), UVec3::splat(2), Vec3::splat(0.25), 1.0, 0.0);
        assert!(composite(&[m], Vec3::ZERO, UVec3::splat(4)).is_none());
    }

    #[test]
    fn eligibility_keeps_tiles_lods_dark_and_big_volumes_single() {
        assert!(eligible("/Game/Levels/Hogwarts/SubLevels/SUB_FacultyTowerHalls_LIGHTING", false, Vec3::new(9.3, 3.4, 7.2)));
        assert!(!eligible("/Game/Levels/Overland/SubLevels/HN_BB_Lighting", false, Vec3::splat(5.0)));
        assert!(!eligible("/Game/Levels/Overland/SubLevels/HN_AU_LightingLOD/HN_AU_Lighting_LOD1", false, Vec3::splat(5.0)));
        assert!(!eligible("/Game/Levels/Hogwarts/SubLevels/SUB_X_LIGHTING", true, Vec3::splat(5.0)));
        assert!(!eligible("/Game/Levels/Hogwarts/SubLevels/SUB_QuadCourtyard_Ext", false, Vec3::new(35.4, 35.1, 28.0)));
    }

    /// A replaced composite never fades out under its successor (no dip through the tile light):
    /// it holds until the successor is full, then goes; with no successor it fades.
    #[test]
    fn replaced_composite_holds_until_its_successor_is_full() {
        assert_eq!(leaving_fade(Some(false), 1.0, 0.1), 1.0);
        assert_eq!(leaving_fade(Some(true), 1.0, 0.1), 0.0);
        assert!((leaving_fade(None, 1.0, 0.1) - 0.9).abs() < 1e-6);
        assert_eq!(leaving_fade(None, 0.05, 0.1), 0.0);
    }

    /// The packed marker decodes in the shader to the composite's priority and no leak.
    #[test]
    fn composite_marker_is_a_plain_hl_priority() {
        let v = intensity(3.0);
        let meta = -v;
        assert_eq!(meta.floor() - 1.0, 3.0);
        assert_eq!(meta.fract(), 0.0);
        assert_eq!(volume_class(with_fade(v, 0.5)), 1);
    }
}
