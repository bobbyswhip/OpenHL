//! The robe cloth solver (pure: no ECS, unit-tested): HL's Chaos clothing (`hlassets::decode::cloth`)
//! run as a small position-based dynamics solve, the way Chaos' PBD evolution does it, on the clothing
//! asset's own simulation mesh (a student robe: 266 particles, 468 triangles).
//!
//! Per frame: the sim mesh is skinned to the animated pose (`BoneData`, up to 12 influences), giving
//! every particle its animated position and normal. Kinematic particles (`MaxDistance` 0: the
//! shoulders, waist band and the panels' top rows) sit there. The rest integrate gravity under
//! `DampingCoefficient` and are solved, `SubdivisionCount` substeps x `IterationCount` iterations
//! (HL: 2 x 1), against:
//! - edge springs (`EdgeStiffness`) and bending springs across every shared edge (`BendingStiffness`),
//! - long-range tethers to the nearest kinematic particle (`TetherStiffness`, `LimitScale`),
//! - the anim drive (`AnimDriveStiffness` Low..High by the drive map),
//! - the max-distance sphere around the animated position (`MaxDistance` map),
//! - the backstop sphere behind the animated surface (`BackstopDistance` / `BackstopRadius` maps),
//! - the clothing's physics-asset capsules plus `CollisionThickness`, with friction.
//!
//! The simulation runs in world space; `LinearVelocityScale` / `AngularVelocityScale` < 1 carry that
//! share of the reference bone's motion into the particles as Chaos' local space does (HL's robe
//! AnimBP interactor sets both to 1: the full inertia). Units are metres in Bevy / glTF space.
//!
//! Not run: aerodynamic drag / lift and wind (no wind in our world), self-collision (off in HL's
//! configs), the fictitious angular force.

use bevy::math::{Affine3A, Mat3, Vec3};
use hlassets::decode::cloth::{ClothAsset, ClothConfig};
use std::collections::HashMap;

/// UE cm (component / bone space) → glTF metres.
pub fn gl(p: [f32; 3]) -> Vec3 {
    Vec3::new(p[0], p[2], p[1]) * 0.01
}

/// A capsule (`a == b`: a sphere) on a bone slot, bone space (m).
#[derive(Clone, Debug)]
pub struct Collider {
    pub bone: usize,
    pub a: Vec3,
    pub b: Vec3,
    pub ra: f32,
    pub rb: f32,
}

/// One clothing asset, ready to simulate (shared by every character wearing the mesh).
#[derive(Clone, Debug)]
pub struct Model {
    pub name: String,
    /// Bone names the sim mesh and the colliders use (slots).
    pub bones: Vec<String>,
    /// The reference bone's slot (the simulation's local space).
    pub reference: Option<usize>,
    pub rest: Vec<Vec3>,
    pub rest_normals: Vec<Vec3>,
    /// Per particle: up to 4 (slot, weight) influences (HL authors at most 4: `MaxBoneWeights`).
    pub influences: Vec<Vec<(u16, f32)>>,
    pub inv_mass: Vec<f32>,
    pub max_dist: Vec<f32>,
    pub backstop_dist: Vec<f32>,
    pub backstop_radius: Vec<f32>,
    pub drive: Vec<f32>,
    pub tris: Vec<[u32; 3]>,
    pub edges: Vec<(u32, u32, f32)>,
    pub bends: Vec<(u32, u32, f32)>,
    /// (particle, kinematic anchor, rest length).
    pub tethers: Vec<(u32, u32, f32)>,
    /// Per particle: an edge neighbour (its frame's tangent, [`particle_frames`]).
    pub nb: Vec<u32>,
    /// The mapping normals at rest ([`MAP_WINDING`]).
    pub rest_map_normals: Vec<Vec3>,
    pub colliders: Vec<Collider>,
    pub config: ClothConfig,
    /// A robe under `ABP_Robe_ClothJoints_Base`'s interactor ([`apply_robe_interactor`]).
    pub interactor: bool,
    /// +1 / -1: the triangle winding of the normals the render mapping uses ([`MAP_WINDING`]; the UE → glTF swap
    /// mirrors the handedness).
    pub winding: f32,
}

/// HL's robe secondary AnimBP (`ABP_Robe_ClothJoints_Base`) ends in a cloth interactor that the sim
/// runs under: tether stiffness SET (1, 1), bending stiffness SCALE 0.95, linear velocity scale
/// (1, 1, 1), angular velocity scale 1, fictitious angular scale 1.
pub fn apply_robe_interactor(c: &mut ClothConfig) {
    c.tether_stiffness = [1.0, 1.0];
    c.bending_stiffness *= 0.95;
    c.linear_velocity_scale = [1.0; 3];
    c.angular_velocity_scale = 1.0;
    c.fictitious_angular_scale = 1.0;
}

/// The winding of the sim normals the render mapping (`FMeshToMeshVertData`) is baked against: UE's
/// triangle normal `(b - a) x (c - a)` in UE space, which the UE → glTF axis swap mirrors, hence -1.
/// NOT the authored `PhysicalMeshData.Normals`: on HL's robes those point the other way (mean dot
/// -0.99..-1.0 on every StuRobe01 asset). Choosing the winding to agree with them (RC48) mapped every
/// render vertex `2 x distance` (up to ~11 cm) to the wrong side of the sim surface, sinking the robe
/// into the legs and opening holes at the hip. `examples/cloth_rest_check` (hlassets) measures it on
/// HL's data: this convention reproduces the render mesh at rest to p50 0.01-0.09 cm, the authored
/// normals miss by p50 0.2-2.4 cm, max 11.6 cm.
pub const MAP_WINDING: f32 = -1.0;

/// Particles that move at most this far (m) are kinematic.
const KINEMATIC_M: f32 = 1e-4;

impl Model {
    pub fn new(a: &ClothAsset, interactor: bool) -> Model {
        let m = &a.lod0;
        let n = m.positions.len();
        let rest: Vec<Vec3> = m.positions.iter().map(|p| gl(*p)).collect();
        let rest_normals: Vec<Vec3> = (0..n).map(|i| m.normals.get(i).map_or(Vec3::Y, |v| Vec3::new(v[0], v[2], v[1]).normalize_or(Vec3::Y))).collect();
        let max_dist: Vec<f32> = m.max_distance.iter().map(|d| d.max(0.0) * 0.01).collect();
        let inv_mass: Vec<f32> = max_dist.iter().map(|&d| if d <= KINEMATIC_M { 0.0 } else { 1.0 }).collect();
        let tris: Vec<[u32; 3]> = m.indices.chunks_exact(3).map(|t| [t[0], t[1], t[2]]).filter(|t| t.iter().all(|&i| (i as usize) < n)).collect();
        // Edges, and the opposite vertices across each shared edge (bending).
        let mut edge_tris: HashMap<(u32, u32), Vec<u32>> = HashMap::new();
        for t in &tris {
            for k in 0..3 {
                let (i, j, o) = (t[k], t[(k + 1) % 3], t[(k + 2) % 3]);
                edge_tris.entry((i.min(j), i.max(j))).or_default().push(o);
            }
        }
        let mut keys: Vec<(u32, u32)> = edge_tris.keys().copied().collect();
        keys.sort_unstable();
        let mut edges = vec![];
        let mut bends = vec![];
        for (i, j) in keys {
            edges.push((i, j, rest[i as usize].distance(rest[j as usize])));
            if let [o1, o2, ..] = edge_tris[&(i, j)][..]
                && o1 != o2
            {
                bends.push((o1, o2, rest[o1 as usize].distance(rest[o2 as usize])));
            }
        }
        // Tethers: each dynamic particle to its nearest kinematic one.
        let fixed: Vec<usize> = (0..n).filter(|&i| inv_mass[i] == 0.0).collect();
        let tethers = if fixed.is_empty() {
            vec![]
        } else {
            (0..n)
                .filter(|&i| inv_mass[i] > 0.0)
                .map(|i| {
                    let (k, d) = fixed.iter().map(|&k| (k, rest[i].distance(rest[k]))).min_by(|a, b| a.1.total_cmp(&b.1)).unwrap_or((i, 0.0));
                    (i as u32, k as u32, d)
                })
                .collect()
        };
        let mut bones = a.bones.clone();
        let slot = |bones: &mut Vec<String>, name: &str| match bones.iter().position(|b| b == name) {
            Some(i) => i,
            None => {
                bones.push(name.to_owned());
                bones.len() - 1
            }
        };
        let colliders: Vec<Collider> = a.colliders.iter().map(|c| Collider { bone: slot(&mut bones, &c.bone), a: gl(c.a), b: gl(c.b), ra: c.ra * 0.01, rb: c.rb * 0.01 }).collect();
        let mut config = a.config.clone();
        if interactor {
            apply_robe_interactor(&mut config);
        }
        let mut model = Model {
            name: a.name.clone(),
            reference: None,
            rest_normals,
            influences: m.influences.iter().map(|v| v.iter().take(4).copied().collect()).collect(),
            inv_mass,
            backstop_dist: m.backstop_distance.iter().map(|d| d * 0.01).collect(),
            backstop_radius: m.backstop_radius.iter().map(|d| d * 0.01).collect(),
            drive: m.anim_drive.clone(),
            tris,
            edges,
            bends,
            tethers,
            nb: vec![],
            rest_map_normals: vec![],
            colliders,
            config,
            interactor,
            max_dist,
            rest,
            bones,
            winding: 1.0,
        };
        model.influences.resize(n, vec![]);
        model.reference = a.bones.iter().position(|b| b == "Hips").or(if a.bones.is_empty() { None } else { Some(0) });
        model.winding = MAP_WINDING;
        model.rest_map_normals = normals(&model.rest, &model.tris, model.winding);
        let mut nb: Vec<u32> = (0..n as u32).collect();
        for &(i, j, _) in model.edges.iter().rev() {
            nb[i as usize] = j;
            nb[j as usize] = i;
        }
        model.nb = nb;
        model
    }

    /// Mean dot of the mapping normals ([`MAP_WINDING`]) with the authored ones at rest: about -1 on
    /// HL's robes (diagnostics).
    pub fn authored_agreement(&self) -> f32 {
        let computed = normals(&self.rest, &self.tris, self.winding);
        computed.iter().zip(&self.rest_normals).map(|(a, b)| a.dot(*b)).sum::<f32>() / self.len().max(1) as f32
    }

    pub fn len(&self) -> usize {
        self.rest.len()
    }
}

/// Area-weighted vertex normals of `x` over `tris` (times `winding`).
pub fn normals(x: &[Vec3], tris: &[[u32; 3]], winding: f32) -> Vec<Vec3> {
    let mut n = vec![Vec3::ZERO; x.len()];
    for t in tris {
        let (a, b, c) = (x[t[0] as usize], x[t[1] as usize], x[t[2] as usize]);
        let f = (b - a).cross(c - a) * winding;
        for &i in t {
            n[i as usize] += f;
        }
    }
    for v in &mut n {
        *v = v.normalize_or(Vec3::Y);
    }
    n
}

/// One character's simulation of one [`Model`].
#[derive(Clone, Debug, Default)]
pub struct State {
    pub x: Vec<Vec3>,
    pub prev: Vec<Vec3>,
    pub anim: Vec<Vec3>,
    pub anim_n: Vec<Vec3>,
    /// The reference bone's world transform last step.
    pub ref_prev: Option<Affine3A>,
    /// The colliders (own and extra, world space, radii with thickness) at the end of last step:
    /// substeps move them from there to this step's, as the kinematic targets move.
    pub cols_prev: Vec<WorldCapsule>,
    /// Its wearer rides a mount or broom (cloth targets on): [`riding_config`] replaces the asset's.
    pub riding: bool,
    pub live: bool,
}

/// The animated (skinned) particle positions and normals: `skin[slot]` is a bone's
/// `world * inverse_bind` (mesh model space → world).
pub fn skin(model: &Model, skin: &[Affine3A], anim: &mut Vec<Vec3>, anim_n: &mut Vec<Vec3>) {
    let n = model.len();
    anim.resize(n, Vec3::ZERO);
    anim_n.resize(n, Vec3::Y);
    for i in 0..n {
        let (mut p, mut nn, mut wsum) = (Vec3::ZERO, Vec3::ZERO, 0.0);
        for &(s, w) in &model.influences[i] {
            let Some(m) = skin.get(s as usize) else { continue };
            p += m.transform_point3(model.rest[i]) * w;
            nn += m.transform_vector3(model.rest_normals[i]) * w;
            wsum += w;
        }
        if wsum > 0.0 {
            anim[i] = p / wsum;
            anim_n[i] = nn.normalize_or(Vec3::Y);
        }
    }
}

/// Snaps the cloth to its animated pose (first frame, teleports, hitches).
pub fn reset(model: &Model, st: &mut State, skin_m: &[Affine3A]) {
    let (mut a, mut an) = (std::mem::take(&mut st.anim), std::mem::take(&mut st.anim_n));
    skin(model, skin_m, &mut a, &mut an);
    st.x = a.clone();
    st.prev = a.clone();
    st.anim = a;
    st.anim_n = an;
    st.ref_prev = model.reference.and_then(|r| skin_m.get(r)).copied();
    st.cols_prev.clear();
    st.live = true;
}

/// Closest point on segment `a..b` to `p`, and its parameter.
fn closest(a: Vec3, b: Vec3, p: Vec3) -> (Vec3, f32) {
    let ab = b - a;
    let l2 = ab.length_squared();
    if l2 < 1e-12 {
        return (a, 0.0);
    }
    let t = ((p - a).dot(ab) / l2).clamp(0.0, 1.0);
    (a + ab * t, t)
}

/// A world-space capsule from outside the clothing's own physics asset (`a`, `b`, `ra`, `rb`, m): a
/// collision source such as the creature under a rider (`SK_<Mount>_Rider_Cloth_Physics`).
pub type WorldCapsule = (Vec3, Vec3, f32, f32);

/// `OPENHL_CLOTH_WORLD_DAMP=1`: damp the particles' world velocity (RC48..rc93), which acts as air
/// drag at riding speed. Off (default): Chaos' `FPerParticleDampVelocity`, which damps only the
/// deviation from the cloth's rigid motion (mean linear velocity plus angular velocity about the
/// centre of mass), so a robe carried at 18 m/s is not blown up behind its wearer.
pub fn world_damping() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("OPENHL_CLOTH_WORLD_DAMP").is_ok_and(|v| v.trim() == "1"))
}

/// The robe interactor ([`apply_robe_interactor`]) while the cloth targets are on (a rider): its
/// `Anim Drive Stiffness` SET (0.5, 0.5) as well, which holds the skirt near its aimed pose (down the
/// creature's flanks, `appearance::cloth`) instead of letting it pile up round the hips. On foot the
/// asset's own anim drive stays (unchanged since RC48); applying the SET only while riding is our
/// reading of the AnimBP's `Set` / `Restore Cloth Interactor Values` (its script is not run).
/// `OPENHL_RIDER_CLOTH_DRIVE=0`: the asset's anim drive while riding too.
pub fn riding_config(base: &ClothConfig) -> ClothConfig {
    ClothConfig { anim_drive_stiffness: [0.5, 0.5], ..base.clone() }
}

/// See [`riding_config`].
pub fn riding_drive() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_RIDER_CLOTH_DRIVE").is_ok_and(|v| v.trim() == "0"))
}

/// `OPENHL_CLOTH_COLLIDER_LERP=0`: test every substep against the colliders' end-of-step pose.
pub fn collider_lerp() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_CLOTH_COLLIDER_LERP").is_ok_and(|v| v.trim() == "0"))
}

/// Chaos' `FPerParticleDampVelocity` on the Verlet velocities `x - prev` of the dynamic particles:
/// each moves `k` of the way from its velocity to the rigid-body velocity of the whole set at its
/// position (`v_cm + w x (x - x_cm)`, uniform mass).
fn damp_rigid(model: &Model, x: &[Vec3], prev: &mut [Vec3], k: f32) {
    let (mut xcm, mut vcm, mut n) = (Vec3::ZERO, Vec3::ZERO, 0.0f32);
    for i in 0..x.len() {
        if model.inv_mass[i] > 0.0 {
            xcm += x[i];
            vcm += x[i] - prev[i];
            n += 1.0;
        }
    }
    if n < 1.0 {
        return;
    }
    xcm /= n;
    vcm /= n;
    let (mut l, mut inertia) = (Vec3::ZERO, Mat3::ZERO);
    for i in 0..x.len() {
        if model.inv_mass[i] > 0.0 {
            let r = x[i] - xcm;
            l += r.cross(x[i] - prev[i]);
            inertia += Mat3::from_diagonal(Vec3::splat(r.length_squared())) - outer(r, r);
        }
    }
    // (A degenerate set, a line or a point, has no angular part.)
    let w = if inertia.determinant().abs() > 1e-12 { inertia.inverse() * l } else { Vec3::ZERO };
    for i in 0..x.len() {
        if model.inv_mass[i] > 0.0 {
            let v = x[i] - prev[i];
            let rigid = vcm + w.cross(x[i] - xcm);
            prev[i] = x[i] - (v + (rigid - v) * k);
        }
    }
}

fn outer(a: Vec3, b: Vec3) -> Mat3 {
    Mat3::from_cols(a * b.x, a * b.y, a * b.z)
}

/// Advances `dt` seconds. `skin_m` as for [`skin`]; `bone_world[slot]` is each slot bone's world
/// transform (colliders); `extra` are world-space collision sources beyond the clothing's own
/// physics asset (the creature under a rider). `gravity` is world acceleration (m/s²).
pub fn step(model: &Model, st: &mut State, skin_m: &[Affine3A], bone_world: &[Option<Affine3A>], extra: &[WorldCapsule], dt: f32, gravity: Vec3) {
    if !st.live || st.x.len() != model.len() {
        reset(model, st, skin_m);
        return;
    }
    let ride_cfg = (st.riding && model.interactor && riding_drive()).then(|| riding_config(&model.config));
    let c = ride_cfg.as_ref().unwrap_or(&model.config);
    let n = model.len();
    // The previous animated pose (substeps interpolate the kinematic targets).
    let anim0 = std::mem::take(&mut st.anim);
    let mut anim1 = Vec::with_capacity(n);
    let mut anim_n = std::mem::take(&mut st.anim_n);
    skin(model, skin_m, &mut anim1, &mut anim_n);
    // Velocity scales: carry (1 - scale) of the reference bone's motion straight into the particles.
    let ref_now = model.reference.and_then(|r| skin_m.get(r)).copied();
    // (Linear and angular together: the rigid carry of each point, per world axis.)
    let keep_frac = (Vec3::ONE - Vec3::from(c.linear_velocity_scale).min(Vec3::splat(c.angular_velocity_scale))).clamp(Vec3::ZERO, Vec3::ONE);
    let carry = match (st.ref_prev, ref_now) {
        (Some(r0), Some(r1)) if keep_frac.max_element() > 0.0 => Some(r1 * r0.inverse()),
        _ => None,
    };
    let carried = |v: Vec3| carry.map_or(v, |d| v + (d.transform_point3(v) - v) * keep_frac);
    for i in 0..n {
        st.x[i] = carried(st.x[i]);
        st.prev[i] = carried(st.prev[i]);
    }
    st.ref_prev = ref_now;
    let subs = c.subdivisions.max(1) as usize;
    let iters = c.iterations.clamp(1, c.max_iterations.max(1)) as usize;
    let h = dt / subs as f32;
    // Chaos' damping is per-solve; keep it frame-rate independent at 60 Hz.
    let keep = (1.0 - c.damping.clamp(0.0, 1.0)).powf(h * 60.0);
    let g = gravity * c.gravity_scale;
    let thickness = c.collision_thickness * 0.01;
    // Colliders in world space this frame.
    let cols: Vec<(Vec3, Vec3, f32, f32)> = model
        .colliders
        .iter()
        .filter_map(|cl| {
            let m = bone_world.get(cl.bone).copied().flatten()?;
            Some((m.transform_point3(cl.a), m.transform_point3(cl.b), cl.ra + thickness, cl.rb + thickness))
        })
        .chain(extra.iter().map(|&(a, b, ra, rb)| (a, b, ra + thickness, rb + thickness)))
        .collect();
    // Where they were at the end of last step (carried like the particles): each substep tests
    // the colliders where they are at that substep. Testing every substep against the end pose put
    // them up to a frame's travel ahead of the cloth (30 cm at 18 m/s): a rider's skirt was shoved
    // off the creature's back and the wearer's own legs in flight. `OPENHL_CLOTH_COLLIDER_LERP=0`:
    // the end pose throughout (rc93).
    let cols0: Vec<WorldCapsule> = if collider_lerp() && st.cols_prev.len() == cols.len() {
        st.cols_prev.iter().map(|&(a, b, ra, rb)| (carried(a), carried(b), ra, rb)).collect()
    } else {
        cols.clone()
    };
    let mut cols_s = cols.clone();
    let world_damp = world_damping();
    let edge_k = c.edge_stiffness.clamp(0.0, 1.0);
    let bend_k = c.bending_stiffness.clamp(0.0, 1.0);
    let tether_k = c.tether_stiffness[0].clamp(0.0, 1.0);
    let (drive_lo, drive_hi) = (c.anim_drive_stiffness[0], c.anim_drive_stiffness[1]);
    let mut anim = vec![Vec3::ZERO; n];
    for s in 0..subs {
        let f = (s + 1) as f32 / subs as f32;
        for i in 0..n {
            anim[i] = if anim0.len() == n { anim0[i].lerp(anim1[i], f) } else { anim1[i] };
        }
        for (k, c) in cols_s.iter_mut().enumerate() {
            let (a0, b0, ra0, rb0) = cols0[k];
            let (a1, b1, ra1, rb1) = cols[k];
            *c = (a0.lerp(a1, f), b0.lerp(b1, f), ra0 + (ra1 - ra0) * f, rb0 + (rb1 - rb0) * f);
        }
        // Integrate.
        if !world_damp {
            damp_rigid(model, &st.x, &mut st.prev, 1.0 - keep);
        }
        for i in 0..n {
            if model.inv_mass[i] == 0.0 {
                st.prev[i] = st.x[i];
                st.x[i] = anim[i];
                continue;
            }
            let v = (st.x[i] - st.prev[i]) * (if world_damp { keep } else { 1.0 });
            st.prev[i] = st.x[i];
            st.x[i] += v + g * h * h;
        }
        for _ in 0..iters {
            // Edges.
            for &(i, j, l) in &model.edges {
                let (i, j) = (i as usize, j as usize);
                let (wi, wj) = (model.inv_mass[i], model.inv_mass[j]);
                let w = wi + wj;
                if w == 0.0 {
                    continue;
                }
                let d = st.x[j] - st.x[i];
                let len = d.length();
                if len < 1e-9 {
                    continue;
                }
                let corr = d * ((len - l) / (len * w) * edge_k);
                st.x[i] += corr * wi;
                st.x[j] -= corr * wj;
            }
            // Bending (cross-edge distance springs).
            if bend_k > 0.0 {
                for &(i, j, l) in &model.bends {
                    let (i, j) = (i as usize, j as usize);
                    let (wi, wj) = (model.inv_mass[i], model.inv_mass[j]);
                    let w = wi + wj;
                    if w == 0.0 {
                        continue;
                    }
                    let d = st.x[j] - st.x[i];
                    let len = d.length();
                    if len < 1e-9 {
                        continue;
                    }
                    let corr = d * ((len - l) / (len * w) * bend_k);
                    st.x[i] += corr * wi;
                    st.x[j] -= corr * wj;
                }
            }
            // Long-range tethers (only ever pull in).
            for &(i, k, l) in &model.tethers {
                let (i, k) = (i as usize, k as usize);
                let d = st.x[i] - anim[k];
                let len = d.length();
                let lim = l * c.limit_scale;
                if len > lim && len > 1e-9 {
                    st.x[i] -= d * ((len - lim) / len * tether_k);
                }
            }
        }
        // Per particle: drive, max distance, backstop, collision.
        for i in 0..n {
            if model.inv_mass[i] == 0.0 {
                continue;
            }
            let drive = drive_lo + (drive_hi - drive_lo) * model.drive[i].clamp(0.0, 1.0);
            if drive > 0.0 {
                let pull = (anim[i] - st.x[i]) * drive.min(1.0);
                st.x[i] += pull;
            }
            let d = st.x[i] - anim[i];
            let md = model.max_dist[i];
            if d.length_squared() > md * md {
                st.x[i] = anim[i] + d.normalize_or_zero() * md;
            }
            let br = model.backstop_radius[i];
            if br > 0.0 {
                let centre = anim[i] - anim_n[i] * (model.backstop_dist[i] + br);
                let e = st.x[i] - centre;
                let el = e.length();
                if el < br {
                    st.x[i] = centre + if el > 1e-9 { e / el } else { anim_n[i] } * br;
                }
            }
            for &(a, b, ra, rb) in &cols_s {
                let (q, t) = closest(a, b, st.x[i]);
                let r = ra + (rb - ra) * t;
                let e = st.x[i] - q;
                let el = e.length();
                if el < r {
                    let nrm = if el > 1e-9 { e / el } else { anim_n[i] };
                    st.x[i] = q + nrm * r;
                    // Friction: damp the motion along the surface this substep.
                    let mv = st.x[i] - st.prev[i];
                    let tang = mv - nrm * mv.dot(nrm);
                    st.prev[i] += tang * c.friction.clamp(0.0, 1.0);
                }
            }
        }
    }
    st.anim = anim1;
    st.anim_n = anim_n;
    st.cols_prev = cols;
}

/// An orthonormal frame (tangent towards `towards`, bitangent, normal) as columns.
fn frame(n: Vec3, towards: Vec3) -> Mat3 {
    let t = (towards - n * towards.dot(n)).try_normalize().unwrap_or_else(|| n.any_orthonormal_vector());
    Mat3::from_cols(t, n.cross(t), n)
}

/// Each particle's rigid frame: the transform that takes its rest neighbourhood (mesh model space)
/// onto the simulated one (world): `x_i + R_i (v - rest_i)`, `R_i` turning the rest frame (mapping
/// normal, direction to an edge neighbour) into the current one. Render vertices skinned to their
/// triangle's three particles by the barycentric weights then follow UE's mesh-to-mesh mapping to
/// first order, exactly at rest and under rigid motion, with no per-vertex CPU work: the GPU skins
/// them (`cloth::simulate_cloth`).
pub fn particle_frames(model: &Model, x: &[Vec3], n: &[Vec3], out: &mut Vec<Affine3A>) {
    out.clear();
    for i in 0..model.len() {
        let j = model.nb[i] as usize;
        let f0 = frame(model.rest_map_normals[i], model.rest[j] - model.rest[i]);
        let f1 = frame(n[i], x[j] - x[i]);
        let r = f1 * f0.transpose();
        out.push(Affine3A::from_mat3_translation(r, x[i] - r * model.rest[i]));
    }
}

/// Bevy's per-skin joint limit (`bevy_pbr::render::skin::MAX_JOINTS`).
pub const MAX_SKIN_JOINTS: usize = 256;

/// One joint of a cloth section's GPU skin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkinSlot {
    /// A sim particle's frame ([`particle_frames`]).
    Particle(u32),
    /// A model bone slot: stands in for kinematic particles when a section references more particles
    /// than a skin has joints (HL's 263 / 283-particle robes); kinematic particles sit on the skinned
    /// pose, so their dominant bone carries them.
    Bone(u16),
}

/// A cloth section's GPU skin: its joints and every render vertex's (up to 3) influences.
#[derive(Clone, Debug, Default)]
pub struct SkinPlan {
    pub slots: Vec<SkinSlot>,
    pub joints: Vec<[u16; 4]>,
    pub weights: Vec<[f32; 4]>,
}

impl SkinPlan {
    /// The particles whose frames the skin reads.
    pub fn particles(&self) -> impl Iterator<Item = (usize, u32)> + '_ {
        self.slots.iter().enumerate().filter_map(|(k, s)| if let SkinSlot::Particle(i) = s { Some((k, *i)) } else { None })
    }
}

/// The GPU skin of a section mapped by `map` onto `model` (`None`: it cannot fit [`MAX_SKIN_JOINTS`]).
pub fn skin_plan(model: &Model, map: &[MapVert]) -> Option<SkinPlan> {
    let mut used: Vec<u32> = map.iter().flat_map(|m| m.tri).collect();
    used.sort_unstable();
    used.dedup();
    let substitute = used.len() > MAX_SKIN_JOINTS;
    let dominant = |i: u32| model.influences.get(i as usize).and_then(|v| v.iter().max_by(|a, b| a.1.total_cmp(&b.1))).map(|b| b.0);
    let mut slots: Vec<SkinSlot> = vec![];
    let mut slot_of: HashMap<u32, u16> = HashMap::new();
    for &i in &used {
        let s = match (substitute && model.inv_mass[i as usize] == 0.0, dominant(i)) {
            (true, Some(b)) => SkinSlot::Bone(b),
            _ => SkinSlot::Particle(i),
        };
        let k = match slots.iter().position(|x| *x == s) {
            Some(k) => k,
            None => {
                slots.push(s);
                slots.len() - 1
            }
        };
        slot_of.insert(i, k as u16);
    }
    if slots.len() > MAX_SKIN_JOINTS {
        return None;
    }
    let mut joints = Vec::with_capacity(map.len());
    let mut weights = Vec::with_capacity(map.len());
    for m in map {
        let mut j = [0u16; 4];
        let mut w = [0f32; 4];
        let mut k = 0;
        for (c, &i) in m.tri.iter().enumerate() {
            let s = slot_of[&i];
            // The same joint twice (two kinematic corners on one bone): one influence.
            match j[..k].iter().position(|x| *x == s) {
                Some(e) => w[e] += m.pos[c],
                None => {
                    j[k] = s;
                    w[k] = m.pos[c];
                    k += 1;
                }
            }
        }
        joints.push(j);
        weights.push(w);
    }
    Some(SkinPlan { slots, joints, weights })
}

/// A render vertex on the sim mesh (`FMeshToMeshVertData`, converted).
#[derive(Clone, Copy, Debug)]
pub struct MapVert {
    pub tri: [u32; 3],
    pub pos: Vec3,
    pub pos_d: f32,
    pub nrm: Vec3,
    pub nrm_d: f32,
    pub tan: Vec3,
    pub tan_d: f32,
}

impl MapVert {
    pub fn from_hl(m: &hlassets::decode::skeletalmesh::MeshToMeshVert) -> MapVert {
        let v = |a: [f32; 4]| Vec3::new(a[0], a[1], a[2]);
        MapVert {
            tri: [m.source[0] as u32, m.source[1] as u32, m.source[2] as u32],
            pos: v(m.position),
            pos_d: m.position[3] * 0.01,
            nrm: v(m.normal),
            nrm_d: m.normal[3] * 0.01,
            tan: v(m.tangent),
            tan_d: m.tangent[3] * 0.01,
        }
    }
}

/// UE's `ClothingMeshUtils` skinning of render vertices onto the simulated mesh: position, normal
/// and tangent (world space). The reference the GPU skin ([`particle_frames`]) is tested against.
#[cfg_attr(not(test), allow(dead_code))]
pub fn map_vertex(m: &MapVert, x: &[Vec3], n: &[Vec3]) -> Option<(Vec3, Vec3, Vec3)> {
    let [a, b, c] = m.tri.map(|i| i as usize);
    let (xa, xb, xc) = (*x.get(a)?, *x.get(b)?, *x.get(c)?);
    let (na, nb, nc) = (*n.get(a)?, *n.get(b)?, *n.get(c)?);
    let at = |w: Vec3, d: f32| (xa * w.x + xb * w.y + xc * w.z) + (na * w.x + nb * w.y + nc * w.z) * d;
    let p = at(m.pos, m.pos_d);
    let nrm = (at(m.nrm, m.nrm_d) - p).normalize_or(Vec3::Y);
    let tan = (at(m.tan, m.tan_d) - p).normalize_or(Vec3::X);
    Some((p, nrm, tan))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hlassets::decode::cloth::{ClothCollider, ClothSimMesh};

    /// A 5 x 5 sheet (UE cm, hanging in the XZ plane from its top row), skinned to one bone.
    fn sheet(colliders: Vec<ClothCollider>) -> ClothAsset {
        grid(5, 5, colliders)
    }

    fn grid(w: usize, hgt: usize, colliders: Vec<ClothCollider>) -> ClothAsset {
        let mut m = ClothSimMesh::default();
        for r in 0..hgt {
            for c in 0..w {
                // UE (x, y, z): x across, z up; row 0 at the top (z = 100).
                m.positions.push([c as f32 * 10.0, 0.0, 100.0 - r as f32 * 10.0]);
                m.normals.push([0.0, -1.0, 0.0]);
                m.max_distance.push(if r == 0 { 0.0 } else { 100.0 });
                m.influences.push(vec![(0, 1.0)]);
            }
        }
        let n = m.positions.len();
        m.backstop_distance = vec![0.0; n];
        m.backstop_radius = vec![0.0; n];
        m.anim_drive = vec![0.0; n];
        for r in 0..hgt - 1 {
            for c in 0..w - 1 {
                let i = (r * w + c) as u32;
                m.indices.extend([i, i + 1, i + w as u32, i + 1, i + w as u32 + 1, i + w as u32]);
            }
        }
        ClothAsset { name: "sheet".into(), bones: vec!["Hips".into()], reference_bone: 0, config: ClothConfig { subdivisions: 2, max_iterations: 2, ..ClothConfig::default() }, physics_asset: None, colliders, lod0: m }
    }

    fn run(model: &Model, st: &mut State, skin_at: impl Fn(f32) -> Affine3A, secs: f32) {
        let frames = (secs * 60.0) as usize;
        for f in 0..frames {
            let m = skin_at(f as f32 / 60.0);
            step(model, st, &[m], &[Some(m)], &[], 1.0 / 60.0, Vec3::NEG_Y * 9.81);
        }
    }

    #[test]
    fn model_from_asset() {
        let m = Model::new(&sheet(vec![]), false);
        assert_eq!(m.len(), 25);
        assert_eq!(m.tris.len(), 32);
        assert_eq!(m.inv_mass.iter().filter(|w| **w == 0.0).count(), 5, "top row kinematic");
        assert_eq!(m.tethers.len(), 20);
        assert_eq!(m.edges.len(), 4 * 5 * 2 + 16, "grid edges plus one diagonal per quad");
        assert!(!m.bends.is_empty());
        // glTF space: UE z (up) is Y.
        assert!((m.rest[0] - Vec3::new(0.0, 1.0, 0.0)).length() < 1e-6);
        // Authored like HL's robes: normals (-Y in UE = -Z here) opposite the triangles' UE normals
        // (+Y). The mapping winding follows the triangles, not the authored normals.
        let n = normals(&m.rest, &m.tris, m.winding);
        assert!(n.iter().all(|v| v.distance(Vec3::Z) < 1e-4), "UE (b-a)x(c-a) = +Y -> glTF +Z");
        assert!(m.authored_agreement() < -0.9);
        let mut c = m.config.clone();
        apply_robe_interactor(&mut c);
        assert_eq!((c.tether_stiffness, c.linear_velocity_scale, c.angular_velocity_scale), ([1.0, 1.0], [1.0; 3], 1.0));
    }

    /// At rest the sheet keeps its shape (no sag beyond the springs' give), pinned row exact.
    #[test]
    fn hangs_at_rest() {
        let m = Model::new(&sheet(vec![]), false);
        let mut st = State::default();
        run(&m, &mut st, |_| Affine3A::IDENTITY, 3.0);
        for i in 0..5 {
            assert!(st.x[i].distance(m.rest[i]) < 1e-5, "pinned particle {i} moved");
        }
        let sag = (5..25).map(|i| st.x[i].distance(m.rest[i])).fold(0.0f32, f32::max);
        assert!(sag < 0.03, "the sheet sagged {sag} m");
        assert!(st.x.iter().all(|p| p.is_finite()));
    }

    /// Moving the bone sideways: the bottom row trails behind (inertia), within its max distance, then
    /// settles back under the bone.
    #[test]
    fn trails_and_settles() {
        let m = Model::new(&sheet(vec![]), false);
        let mut st = State::default();
        run(&m, &mut st, |_| Affine3A::IDENTITY, 0.5);
        // 2 m/s along +X for half a second.
        run(&m, &mut st, |t| Affine3A::from_translation(Vec3::X * (2.0 * t)), 0.5);
        let bone = Affine3A::from_translation(Vec3::X * 1.0);
        let tip = 22;
        let lag = bone.transform_point3(m.rest[tip]).x - st.x[tip].x;
        assert!(lag > 0.01, "bottom row did not trail: {lag}");
        assert!(st.x[tip].distance(bone.transform_point3(m.rest[tip])) <= 1.0 + 1e-4, "max distance (1 m) held");
        run(&m, &mut st, |_| bone, 4.0);
        assert!(st.x[tip].distance(bone.transform_point3(m.rest[tip])) < 0.05, "did not settle");
    }

    /// A capsule through the sheet pushes the particles out to its radius plus the thickness.
    #[test]
    fn capsule_pushes_cloth_out() {
        // A leg capsule (UE: along x at y = -2 cm, z = 70) right where the sheet hangs.
        let leg = ClothCollider { bone: "LeftUpLeg".into(), a: [-10.0, -2.0, 70.0], b: [50.0, -2.0, 70.0], ra: 8.0, rb: 8.0 };
        let m = Model::new(&sheet(vec![leg]), false);
        assert_eq!(m.bones, vec!["Hips".to_owned(), "LeftUpLeg".to_owned()]);
        let mut st = State::default();
        let id = Affine3A::IDENTITY;
        for _ in 0..120 {
            step(&m, &mut st, &[id], &[Some(id), Some(id)], &[], 1.0 / 60.0, Vec3::NEG_Y * 9.81);
        }
        let axis_a = gl([-10.0, -2.0, 70.0]);
        let axis_b = gl([50.0, -2.0, 70.0]);
        let r = 0.08 + m.config.collision_thickness * 0.01;
        for (i, p) in st.x.iter().enumerate() {
            if m.inv_mass[i] == 0.0 {
                continue;
            }
            let (q, _) = closest(axis_a, axis_b, *p);
            assert!(p.distance(q) >= r - 2e-3, "particle {i} inside the capsule: {} < {r}", p.distance(q));
        }
    }

    /// Teleport-free large step: nothing explodes with a long frame.
    #[test]
    fn long_frame_stays_finite() {
        let m = Model::new(&sheet(vec![]), true);
        let mut st = State::default();
        let id = Affine3A::IDENTITY;
        step(&m, &mut st, &[id], &[Some(id)], &[], 1.0 / 60.0, Vec3::NEG_Y * 9.81);
        step(&m, &mut st, &[Affine3A::from_translation(Vec3::X * 0.5)], &[None], &[], 0.25, Vec3::NEG_Y * 9.81);
        assert!(st.x.iter().all(|p| p.is_finite()));
    }

    /// rc94 rider cloth: carried at mount speed (18 m/s, ramped up over 1 s, then held), the sheet
    /// hangs as it does at rest: Chaos damps only the deviation from the cloth's rigid motion, so
    /// steady travel is no air drag (world damping held the bottom row out behind the bone).
    #[test]
    fn steady_travel_is_not_drag() {
        let m = Model::new(&sheet(vec![]), true);
        let mut st = State::default();
        run(&m, &mut st, |_| Affine3A::IDENTITY, 1.0);
        let rest_tip = st.x[22];
        // x(t): 9 t² for t < 1, then 9 + 18 (t - 1).
        let at = |t: f32| Affine3A::from_translation(Vec3::X * if t < 1.0 { 9.0 * t * t } else { 9.0 + 18.0 * (t - 1.0) });
        let mut t = 0.0;
        for _ in 0..(4.0 * 60.0) as usize {
            t += 1.0 / 60.0;
            let b = at(t);
            step(&m, &mut st, &[b], &[Some(b)], &[], 1.0 / 60.0, Vec3::NEG_Y * 9.81);
        }
        let b = at(t);
        let off = st.x[22] - b.transform_point3(rest_tip);
        assert!(off.length() < 0.03, "bottom row {off} m off its hanging pose at 18 m/s");
        assert!(st.x.iter().all(|p| p.is_finite()));
    }

    /// rc94 rider cloth: while its wearer rides, a robe takes the interactor's anim drive (0.5, 0.5)
    /// and holds its animated (aimed) pose against gravity; on foot it hangs as before.
    #[test]
    fn riding_drive_holds_the_aimed_pose() {
        let m = Model::new(&sheet(vec![]), true);
        // The animated pose: the sheet swung 80° up about its top edge (glTF X), out in front.
        let top = Vec3::new(0.0, 1.0, 0.0);
        let aimed = Affine3A::from_translation(top) * Affine3A::from_rotation_x(-80f32.to_radians()) * Affine3A::from_translation(-top);
        let bottom = |st: &State| st.x[22];
        let want = aimed.transform_point3(m.rest[22]);
        let (mut riding, mut foot) = (State { riding: true, ..State::default() }, State::default());
        for _ in 0..240 {
            step(&m, &mut riding, &[aimed], &[Some(aimed)], &[], 1.0 / 60.0, Vec3::NEG_Y * 9.81);
            step(&m, &mut foot, &[aimed], &[Some(aimed)], &[], 1.0 / 60.0, Vec3::NEG_Y * 9.81);
        }
        let (r, f) = (bottom(&riding).distance(want), bottom(&foot).distance(want));
        assert!(r < 0.1 && f > 0.25, "bottom row off its aimed pose: riding {r} m, on foot {f} m");
    }

    /// rc94 rider cloth in flight: a collision source carried along with the cloth at 18 m/s (the
    /// creature's back behind a rider's skirt) leaves the cloth where it hangs at rest. Tested
    /// against its end-of-step pose in every substep it ran up to a frame's travel ahead of the
    /// cloth and shoved it off.
    #[test]
    fn travelling_collider_does_not_shove_the_cloth() {
        let m = Model::new(&sheet(vec![]), true);
        // Across the sheet (glTF X), r 15 cm, 5 cm clear behind it (-Z). (Tested against its
        // end-of-step pose in every substep it sat up to a frame's travel nearer the cloth than it
        // was: 15 cm at 18 m/s and 2 substeps.)
        let z = -(0.15 + m.config.collision_thickness * 0.01 + 0.05);
        let behind: WorldCapsule = (Vec3::new(-1.0, 0.75, z), Vec3::new(1.0, 0.75, z), 0.15, 0.15);
        let moved = |b: Affine3A| (b.transform_point3(behind.0), b.transform_point3(behind.1), behind.2, behind.3);
        // Travelling +Z (the sheet's front), gently enough that it never swings back onto the
        // capsule: 0.5 m/s² for 36 s, then 18 m/s.
        let at = |t: f32| Affine3A::from_translation(Vec3::Z * if t < 36.0 { 0.25 * t * t } else { 324.0 + 18.0 * (t - 36.0) });
        let (mut with, mut without) = (State::default(), State::default());
        let id = Affine3A::IDENTITY;
        for _ in 0..120 {
            step(&m, &mut with, &[id], &[Some(id)], &[behind], 1.0 / 60.0, Vec3::NEG_Y * 9.81);
            step(&m, &mut without, &[id], &[Some(id)], &[], 1.0 / 60.0, Vec3::NEG_Y * 9.81);
        }
        let (mut t, mut worst) = (0.0f32, 0.0f32);
        for _ in 0..(38 * 60) {
            t += 1.0 / 60.0;
            let b = at(t);
            step(&m, &mut with, &[b], &[Some(b)], &[moved(b)], 1.0 / 60.0, Vec3::NEG_Y * 9.81);
            step(&m, &mut without, &[b], &[Some(b)], &[], 1.0 / 60.0, Vec3::NEG_Y * 9.81);
            worst = with.x.iter().zip(&without.x).map(|(p, q)| p.distance(*q)).fold(worst, f32::max);
        }
        // The capsule it never reaches changes nothing.
        assert!(worst < 0.002, "a collider the cloth never reaches moved it {worst} m");
    }

    /// rc94 rider cloth: a world-space collision source (the creature's back under a rider) holds the
    /// free cloth outside it, the clothing's own colliders untouched.
    #[test]
    fn extra_capsule_pushes_the_cloth_out() {
        let m = Model::new(&sheet(vec![]), true);
        let mut st = State::default();
        // A horizontal capsule (r 0.15 m) through the sheet's middle rows, across it (glTF X).
        let back: WorldCapsule = (Vec3::new(-1.0, 0.75, 0.0), Vec3::new(1.0, 0.75, 0.0), 0.15, 0.15);
        let id = Affine3A::IDENTITY;
        for _ in 0..180 {
            step(&m, &mut st, &[id], &[Some(id)], &[back], 1.0 / 60.0, Vec3::NEG_Y * 9.81);
        }
        let r = 0.15 + m.config.collision_thickness * 0.01;
        for (i, p) in st.x.iter().enumerate() {
            let (q, _) = closest(back.0, back.1, *p);
            assert!(p.distance(q) >= r - 2e-3, "particle {i} inside the mount: {} < {r}", p.distance(q));
        }
        // Without it, the same rows hang through where the capsule is.
        let mut free = State::default();
        for _ in 0..180 {
            step(&m, &mut free, &[id], &[Some(id)], &[], 1.0 / 60.0, Vec3::NEG_Y * 9.81);
        }
        assert!(free.x.iter().any(|p| p.distance(closest(back.0, back.1, *p).0) < r - 0.01));
    }

    /// UE's `FMeshToMeshVertData` for a render point `r` (UE cm) over sim triangle `t`: barycentric
    /// weights in the plane plus the distance along the UE triangle normal `(b - a) x (c - a)`.
    fn ue_mapping(x: &[[f32; 3]], t: [u32; 3], w: [f32; 3], d: f32) -> ([f32; 3], MapVert) {
        let v = |i: u32| Vec3::from(x[i as usize]);
        let (a, b, c) = (v(t[0]), v(t[1]), v(t[2]));
        let n = (b - a).cross(c - a).normalize();
        let r = a * w[0] + b * w[1] + c * w[2] + n * d;
        let mv = hlassets::decode::skeletalmesh::MeshToMeshVert { position: [w[0], w[1], w[2], d], normal: [w[0], w[1], w[2], d + 1.0], tangent: [w[0], w[1], w[2], d], source: [t[0] as u16, t[1] as u16, t[2] as u16, 0], weight: 1.0 };
        (r.to_array(), MapVert::from_hl(&mv))
    }

    /// Rest-pose identity: at rest (reset, and held still) the sim equals the skinned sim mesh, and
    /// every render vertex mapped onto it lands on its own skinned bind position, offsets included
    /// (both sides of the surface), under an arbitrary bone transform.
    #[test]
    fn rest_pose_identity() {
        let a = sheet(vec![]);
        let m = Model::new(&a, true);
        let bone = Affine3A::from_rotation_translation(bevy::math::Quat::from_rotation_y(0.7) * bevy::math::Quat::from_rotation_x(0.2), Vec3::new(3.0, 0.5, -2.0));
        let mut st = State::default();
        reset(&m, &mut st, &[bone]);
        for i in 0..m.len() {
            assert!(st.x[i].distance(bone.transform_point3(m.rest[i])) < 1e-5, "particle {i} off its skinned rest");
        }
        // Held still without gravity: nothing drifts.
        for _ in 0..60 {
            step(&m, &mut st, &[bone], &[Some(bone)], &[], 1.0 / 60.0, Vec3::ZERO);
        }
        let drift = (0..m.len()).map(|i| st.x[i].distance(bone.transform_point3(m.rest[i]))).fold(0.0f32, f32::max);
        assert!(drift < 1e-4, "drift at rest {drift} m");
        let n = normals(&st.x, &m.tris, m.winding);
        let x = &a.lod0.positions;
        for (t, w, d) in [([0u32, 1, 5], [0.2f32, 0.3, 0.5], 2.5f32), ([6, 7, 11], [0.6, 0.1, 0.3], -3.0), ([12, 13, 17], [1.0, 0.0, 0.0], 5.0)] {
            let (r, mv) = ue_mapping(x, t, w, d);
            let (p, nn, _) = map_vertex(&mv, &st.x, &n).unwrap();
            let want = bone.transform_point3(gl(r));
            assert!(p.distance(want) < 1e-4, "render vertex {t:?} {d} cm: {p} vs {want} ({} cm off)", p.distance(want) * 100.0);
            // The mapped normal is the sim's (UE-convention) normal.
            let v = |i: u32| Vec3::from(x[i as usize]);
            let ue_n = (v(t[1]) - v(t[0])).cross(v(t[2]) - v(t[0])).normalize();
            assert!(nn.dot(bone.transform_vector3(gl(ue_n.to_array()).normalize())) > 0.99);
        }
    }

    /// GPU skinning of a render vertex by a [`SkinPlan`] (`bone`: the joint matrix of a bone slot).
    fn gpu_skin(plan: &SkinPlan, frames: &[Affine3A], bone: Affine3A, vi: usize, v: Vec3) -> Vec3 {
        let mut p = Vec3::ZERO;
        for k in 0..4 {
            let w = plan.weights[vi][k];
            if w == 0.0 {
                continue;
            }
            let m = match plan.slots[plan.joints[vi][k] as usize] {
                SkinSlot::Particle(i) => frames[i as usize],
                SkinSlot::Bone(_) => bone,
            };
            p += m.transform_point3(v) * w;
        }
        p
    }

    fn render_verts(a: &ClothAsset) -> Vec<(Vec3, MapVert)> {
        let x = &a.lod0.positions;
        [([0u32, 1, 5], [0.2f32, 0.3, 0.5], 2.5f32), ([6, 7, 11], [0.6, 0.1, 0.3], -3.0), ([12, 13, 17], [1.0, 0.0, 0.0], 5.0), ([16, 17, 21], [0.3, 0.3, 0.4], 1.0)]
            .into_iter()
            .map(|(t, w, d)| {
                let (r, mv) = ue_mapping(x, t, w, d);
                (gl(r), mv)
            })
            .collect()
    }

    /// GPU path rest identity: at rest every particle frame IS the bone transform, so the skinned render
    /// vertices land exactly on their skinned bind positions.
    #[test]
    fn particle_frames_rest_identity() {
        let a = sheet(vec![]);
        let m = Model::new(&a, true);
        let bone = Affine3A::from_rotation_translation(bevy::math::Quat::from_rotation_y(-1.1) * bevy::math::Quat::from_rotation_z(0.3), Vec3::new(-4.0, 1.5, 7.0));
        let mut st = State::default();
        reset(&m, &mut st, &[bone]);
        let n = normals(&st.x, &m.tris, m.winding);
        let mut frames = vec![];
        particle_frames(&m, &st.x, &n, &mut frames);
        for (i, f) in frames.iter().enumerate() {
            assert!(f.matrix3.abs_diff_eq(bone.matrix3, 1e-4) && f.translation.abs_diff_eq(bone.translation, 1e-4), "frame {i} is not the bone at rest");
        }
        let rv = render_verts(&a);
        let plan = skin_plan(&m, &rv.iter().map(|r| r.1).collect::<Vec<_>>()).unwrap();
        for (vi, (v, _)) in rv.iter().enumerate() {
            let p = gpu_skin(&plan, &frames, bone, vi, *v);
            assert!(p.distance(bone.transform_point3(*v)) < 1e-4, "vertex {vi}: {p}");
        }
    }

    /// Deformed (trailing behind a moving bone): the GPU skin follows UE's CPU mapping closely.
    #[test]
    fn particle_frames_follow_the_mapping() {
        let a = sheet(vec![]);
        let m = Model::new(&a, true);
        let mut st = State::default();
        run(&m, &mut st, |_| Affine3A::IDENTITY, 0.5);
        run(&m, &mut st, |t| Affine3A::from_translation(Vec3::X * (2.0 * t)) * Affine3A::from_rotation_y(t), 0.4);
        let n = normals(&st.x, &m.tris, m.winding);
        let mut frames = vec![];
        particle_frames(&m, &st.x, &n, &mut frames);
        let rv = render_verts(&a);
        let plan = skin_plan(&m, &rv.iter().map(|r| r.1).collect::<Vec<_>>()).unwrap();
        let lag = (5..25).map(|i| st.x[i].distance(m.rest[i])).fold(0.0f32, f32::max);
        assert!(lag > 0.05, "the sheet should be deformed: {lag}");
        for (vi, (v, mv)) in rv.iter().enumerate() {
            let p = gpu_skin(&plan, &frames, Affine3A::IDENTITY, vi, *v);
            let (q, _, _) = map_vertex(mv, &st.x, &n).unwrap();
            assert!(p.distance(q) < 0.01, "vertex {vi}: GPU {p} vs mapping {q}: {} cm", p.distance(q) * 100.0);
        }
    }

    /// A section over more particles than a skin has joints: kinematic ones go to their bone.
    #[test]
    fn skin_plan_fits_big_sections() {
        let a = grid(20, 15, vec![]);
        let mut m = Model::new(&a, true);
        // Make the top three rows kinematic (60 particles): 300 - 60 + 1 bone = 241 joints.
        for i in 0..60 {
            m.inv_mass[i] = 0.0;
        }
        let w = 20u32;
        let map: Vec<MapVert> = (0..14u32)
            .flat_map(|r| (0..19u32).map(move |c| (r, c)))
            .map(|(r, c)| MapVert { tri: [r * w + c, r * w + c + 1, (r + 1) * w + c], pos: Vec3::new(0.2, 0.3, 0.5), pos_d: 0.0, nrm: Vec3::ZERO, nrm_d: 0.0, tan: Vec3::ZERO, tan_d: 0.0 })
            .collect();
        let plan = skin_plan(&m, &map).unwrap();
        assert!(plan.slots.len() <= MAX_SKIN_JOINTS, "{}", plan.slots.len());
        assert_eq!(plan.slots.iter().filter(|s| matches!(s, SkinSlot::Bone(0))).count(), 1);
        assert!(plan.weights.iter().all(|w| (w.iter().sum::<f32>() - 1.0).abs() < 1e-6));
        // The small sheet keeps one joint per particle.
        let s = Model::new(&sheet(vec![]), true);
        let rv = render_verts(&sheet(vec![]));
        assert!(skin_plan(&s, &rv.iter().map(|r| r.1).collect::<Vec<_>>()).unwrap().slots.iter().all(|s| matches!(s, SkinSlot::Particle(_))));
    }

    /// Cost of one robe-sized section per frame (`cargo test --release -- --ignored --nocapture
    /// robe_cost`): a 15 x 14 sheet (210 particles, HL's StuRobe01 skirt), 12 leg / hip capsules,
    /// HL's 2 substeps, 1800 render vertices; the GPU-skin path (step + frames) against RC48's CPU
    /// path (step + mapping every render vertex).
    #[test]
    #[ignore]
    fn robe_cost() {
        let caps: Vec<ClothCollider> = (0..12).map(|k| ClothCollider { bone: "Hips".into(), a: [k as f32 * 10.0, -5.0, 90.0], b: [k as f32 * 10.0, -5.0, 20.0], ra: 7.0, rb: 5.0 }).collect();
        let mut a = grid(15, 14, caps);
        a.config.subdivisions = 2;
        a.config.iterations = 1;
        let m = Model::new(&a, true);
        let map: Vec<MapVert> = (0..1800u32)
            .map(|k| {
                let (r, c) = ((k / 14) % 13, k % 14);
                MapVert { tri: [r * 15 + c, r * 15 + c + 1, (r + 1) * 15 + c], pos: Vec3::new(0.3, 0.3, 0.4), pos_d: 0.01, nrm: Vec3::new(0.3, 0.3, 0.4), nrm_d: 0.02, tan: Vec3::new(0.3, 0.3, 0.4), tan_d: 0.01 }
            })
            .collect();
        let plan = skin_plan(&m, &map).unwrap();
        let mut st = State::default();
        let (mut frames, n_frames) = (vec![], 600);
        let bone = |f: usize| Affine3A::from_translation(Vec3::X * (f as f32 * 0.03));
        let t = std::time::Instant::now();
        for f in 0..n_frames {
            let b = bone(f);
            step(&m, &mut st, &[b], &[Some(b)], &[], 1.0 / 60.0, Vec3::NEG_Y * 9.81);
            let n = normals(&st.x, &m.tris, m.winding);
            particle_frames(&m, &st.x, &n, &mut frames);
            let inv = b.inverse();
            let local: Vec<Affine3A> = plan.particles().map(|(_, i)| inv * frames[i as usize]).collect();
            std::hint::black_box(local);
        }
        let gpu = t.elapsed().as_secs_f32() * 1e6 / n_frames as f32;
        let mut st = State::default();
        let t = std::time::Instant::now();
        for f in 0..n_frames {
            let b = bone(f);
            step(&m, &mut st, &[b], &[Some(b)], &[], 1.0 / 60.0, Vec3::NEG_Y * 9.81);
            let n = normals(&st.x, &m.tris, m.winding);
            let out: Vec<_> = map.iter().map(|v| map_vertex(v, &st.x, &n)).collect();
            std::hint::black_box(out);
        }
        let cpu = t.elapsed().as_secs_f32() * 1e6 / n_frames as f32;
        println!("robe section per frame: GPU-skin path {gpu:.0} us, RC48 CPU-mapping path {cpu:.0} us (sim + mapping, before any mesh upload)");
    }

    #[test]
    fn render_vertex_mapping() {
        let x = [Vec3::ZERO, Vec3::X, Vec3::Z];
        let n = [Vec3::Y; 3];
        let m = MapVert { tri: [0, 1, 2], pos: Vec3::new(0.5, 0.25, 0.25), pos_d: 0.02, nrm: Vec3::new(0.5, 0.25, 0.25), nrm_d: 0.03, tan: Vec3::new(0.0, 1.0, 0.0), tan_d: 0.02 };
        let (p, nn, t) = map_vertex(&m, &x, &n).unwrap();
        assert!(p.distance(Vec3::new(0.25, 0.02, 0.25)) < 1e-6);
        assert!(nn.distance(Vec3::Y) < 1e-5);
        assert!((t - (Vec3::new(1.0, 0.02, 0.0) - Vec3::new(0.25, 0.02, 0.25)).normalize()).length() < 1e-5);
    }
}
