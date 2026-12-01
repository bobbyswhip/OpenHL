//! The Cascade CPU simulation: UE4.27's `FParticleEmitterInstance::Tick` on a [`Plan`], writing
//! each emitter's particles into the Niagara-shaped rows ([`super::layout`]) the spell-VFX
//! renderers already draw.
//!
//! Per emitter and tick (as UE): emitter time / loops / delay → kill particles past their life →
//! reset (velocity, size, rotation rate, colour from their bases; relative time advances) →
//! update modules in the LOD level's order → spawn (rate + bursts; spawn modules in order, each new
//! particle pre-aged by its spawn time) → integrate (location += velocity · dt, rotation += rate ·
//! dt). GPU emitters (`TypeDataGpu`) run their spawn modules the same way, then HL's GPU
//! simulation from its baked data ([`super::asset::Gpu`]): constant acceleration, drag, colour and
//! size / SubUV curves over life.
//!
//! Spaces: UE cm, Z-up. Local-space emitters simulate in the component's space (the renderer
//! applies the owner transform), world-space ones in world space.

use std::f32::consts::{PI, TAU};
use std::sync::Arc;

use super::asset::{Align, Gpu, Lod, Module, Plan};
use super::dist::Params;
use super::layout as col;
use crate::niagara::sim::{EmitterState, Ground, Owner, exec_state};
use crate::niagara::vm::{DataBuffer, Rng};

/// Hard per-emitter particle cap (a broken spawn rate must never stall a frame).
pub const MAX_PARTICLES: usize = 2000;
/// Longest single step; longer ones are split.
const MAX_STEP: f32 = 0.05;
/// Most simulated time per tick (catch-up after a hitch is not worth the frame).
const MAX_TICK: f32 = 0.25;

#[derive(Clone, Debug, Default)]
struct P {
    pos: [f32; 3],
    vel: [f32; 3],
    base_vel: [f32; 3],
    size: [f32; 3],
    base_size: [f32; 3],
    rot: f32,
    rot_rate: f32,
    base_rot_rate: f32,
    color: [f32; 4],
    base_color: [f32; 4],
    rel: f32,
    inv_life: f32,
    /// Seconds alive (SubUV movies).
    age: f32,
    sub: f32,
    accel: [f32; 3],
    dynp: [f32; 4],
    /// Mesh rotation (degrees: roll, pitch, yaw) and its rate; initial orientation.
    mesh_rot: [f32; 3],
    mesh_rate: [f32; 3],
    mesh_init: [f32; 3],
    orbit_off: [f32; 3],
    orbit_rot: [f32; 3],
    orbit_rate: [f32; 3],
    light: bool,
    light_color: [f32; 4],
    light_radius: f32,
    cam_off: f32,
    collisions: u32,
    frozen: bool,
    /// Placed by a collision this tick (not integrated).
    hold: bool,
    dead: bool,
    drag: f32,
    /// Spawn serial within the emitter (ribbons link their particles in this order).
    seq: u32,
}

/// An event an emitter generated this tick (`EPET_Spawn` 0, `Death` 1, `Collision` 2), in
/// world space.
#[derive(Clone, Debug)]
struct Event {
    kind: u8,
    name: String,
    pos: [f32; 3],
    vel: [f32; 3],
}

struct Em {
    ps: Vec<P>,
    lod: usize,
    /// `EmitterTime` (within the loop, delay included) and `SecondsSinceCreation`.
    time: f32,
    since: f32,
    loops: i32,
    duration: f32,
    delay: f32,
    fraction: f32,
    bursts_fired: Vec<bool>,
    started: bool,
    rng: Rng,
    events: Vec<Event>,
    /// `LocationEmitter`: the source emitter's live particles this step (world position,
    /// world velocity, sprite rotation) and the sequential pick.
    loc_src: Vec<([f32; 3], [f32; 3], f32)>,
    loc_next: usize,
    /// Ribbons: the trail source this step (world, cm; `None` = no source particle), where it was
    /// last step, the spawn-per-unit remainder, and the next spawn serial.
    trail_src: Option<[f32; 3]>,
    last_src: Option<[f32; 3]>,
    spu_frac: f32,
    serial: u32,
}

impl Em {
    fn new(rng: Rng) -> Em {
        Em { ps: vec![], lod: 0, time: 0.0, since: 0.0, loops: 0, duration: 0.0, delay: 0.0, fraction: 0.0, bursts_fired: vec![], started: false, rng, events: vec![], loc_src: vec![], loc_next: 0, trail_src: None, last_src: None, spu_frac: 0.0, serial: 0 }
    }
}

/// What the world hands a tick.
#[derive(Clone, Copy, Debug)]
pub struct Ctx {
    pub owner: Owner,
    pub ground: Option<Ground>,
}

/// One live Cascade system instance.
pub struct Sim {
    pub plan: Arc<Plan>,
    ems: Vec<Em>,
    /// Instance parameters (`SpawnScale`, `SplashWidth`, ...).
    pub params: Params,
    pub complete: bool,
    pub age: f32,
    warmed: bool,
}

fn add(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn mul(a: [f32; 3], k: f32) -> [f32; 3] {
    [a[0] * k, a[1] * k, a[2] * k]
}
fn mulv(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] * b[0], a[1] * b[1], a[2] * b[2]]
}
fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
fn len(a: [f32; 3]) -> f32 {
    dot(a, a).sqrt()
}
fn norm(a: [f32; 3]) -> [f32; 3] {
    let l = len(a);
    if l > 1e-8 { mul(a, 1.0 / l) } else { [0.0; 3] }
}

/// `q · v` (UE quaternion x, y, z, w).
fn rotate(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let u = [q[0], q[1], q[2]];
    let t = mul(cross(u, v), 2.0);
    add(add(v, mul(t, q[3])), cross(u, t))
}

fn inv(q: [f32; 4]) -> [f32; 4] {
    [-q[0], -q[1], -q[2], q[3]]
}

fn qmul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

/// UE `FRotator::Quaternion` (degrees).
pub fn rotator_quat(pitch: f32, yaw: f32, roll: f32) -> [f32; 4] {
    let h = PI / 360.0;
    let (sp, cp) = (pitch.rem_euclid(360.0) * h).sin_cos();
    let (sy, cy) = (yaw.rem_euclid(360.0) * h).sin_cos();
    let (sr, cr) = (roll.rem_euclid(360.0) * h).sin_cos();
    [cr * sp * sy - sr * cp * cy, -cr * sp * cy - sr * cp * sy, cr * cp * sy - sr * sp * cy, cr * cp * cy + sr * sp * sy]
}

/// Owner transform helpers for one emitter's simulation space.
#[derive(Clone, Copy)]
struct Space {
    local: bool,
    q: [f32; 4],
    s: [f32; 3],
    t: [f32; 3],
}

impl Space {
    /// `EmitterToSimulation.TransformVector`: component vectors into simulation space.
    fn vector(&self, v: [f32; 3]) -> [f32; 3] {
        if self.local { v } else { rotate(self.q, mulv(v, self.s)) }
    }
    /// A world vector into simulation space.
    fn from_world(&self, v: [f32; 3]) -> [f32; 3] {
        if self.local {
            let r = rotate(inv(self.q), v);
            [r[0] / nz(self.s[0]), r[1] / nz(self.s[1]), r[2] / nz(self.s[2])]
        } else {
            v
        }
    }
    /// A world point into simulation space.
    fn point_from_world(&self, p: [f32; 3]) -> [f32; 3] {
        if self.local { self.from_world(sub(p, self.t)) } else { p }
    }
    /// A simulation-space point in the world.
    fn to_world(&self, p: [f32; 3]) -> [f32; 3] {
        if self.local { add(rotate(self.q, mulv(p, self.s)), self.t) } else { p }
    }
    fn vec_to_world(&self, v: [f32; 3]) -> [f32; 3] {
        if self.local { rotate(self.q, mulv(v, self.s)) } else { v }
    }
    /// A module vector flagged world-space (`bAlwaysInWorldSpace` / `bInWorldSpace`) or not.
    fn module(&self, v: [f32; 3], world: bool) -> [f32; 3] {
        match (self.local, world) {
            (true, true) => self.from_world(v),
            (false, false) => self.vector(v),
            _ => v,
        }
    }
    fn origin(&self) -> [f32; 3] {
        if self.local { [0.0; 3] } else { self.t }
    }
}

fn nz(x: f32) -> f32 {
    if x.abs() > 1e-6 { x } else { 1.0 }
}

/// `DetermineUnitDirection`: per axis in [−1, 1] (or one side) by the module's Positive / Negative flags.
fn unit_dir(flags: &[bool; 6], rng: &mut Rng) -> [f32; 3] {
    let mut d = [0.0; 3];
    for (k, o) in d.iter_mut().enumerate() {
        *o = match (flags[k], flags[k + 3]) {
            (true, true) => rng.frac() * 2.0 - 1.0,
            (true, false) => rng.frac(),
            (false, true) => -rng.frac(),
            _ => 0.0,
        };
    }
    d
}

/// Samples a baked GPU curve (`samples` over relative time 0..1) as the curve texture does.
fn gpu_curve(samples: &[[f32; 4]], t: f32, scale: [f32; 4], bias: [f32; 4]) -> [f32; 4] {
    let n = samples.len();
    if n == 0 {
        return bias;
    }
    let x = t.clamp(0.0, 1.0) * (n - 1) as f32;
    let i0 = (x as usize).min(n - 1);
    let i1 = (i0 + 1).min(n - 1);
    let f = x - i0 as f32;
    let mut o = [0.0; 4];
    for k in 0..4 {
        let v = samples[i0][k] + (samples[i1][k] - samples[i0][k]) * f;
        o[k] = v * scale[k] + bias[k];
    }
    o
}

impl Sim {
    pub fn new(plan: Arc<Plan>, seed: u64) -> Sim {
        let mut rng = Rng(seed.max(1) | 1);
        let ems = plan.emitters.iter().map(|_| Em::new(Rng(((rng.next_u32() as u64) << 32) | rng.next_u32() as u64 | 1))).collect();
        Sim { plan, ems, params: Params::default(), complete: false, age: 0.0, warmed: false }
    }

    /// An instance parameter from raw little-endian floats (1 scalar, 2 random scalar, 3 vector,
    /// 4 colour, 6 random vector).
    pub fn set_param(&mut self, name: &str, data: &[u8]) {
        let v: Vec<f32> = data.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
        let name = name.strip_prefix("User.").unwrap_or(name);
        self.params.set(name, v);
    }

    /// Particles alive (all emitters).
    pub fn count(&self) -> usize {
        self.ems.iter().map(|e| e.ps.len()).sum()
    }

    /// Advances by `dt` and writes every emitter's rows into `out` (one state per emitter, the
    /// Niagara instance's: its `particles`, `state`, scalability `spawn_count_scale` / `disabled`).
    pub fn tick(&mut self, dt: f32, ctx: &Ctx, out: &mut [EmitterState]) {
        if self.complete {
            return;
        }
        if !self.warmed {
            self.warmed = true;
            let w = self.plan.warmup_time.min(10.0);
            if w > 0.0 {
                let step = if self.plan.warmup_tick_rate > 0.0 { self.plan.warmup_tick_rate.max(1.0 / 60.0) } else { MAX_STEP };
                let mut t = 0.0;
                while t < w {
                    self.step(step.min(w - t), ctx, out);
                    t += step;
                }
            }
        }
        let mut left = dt.clamp(0.0, MAX_TICK);
        while left > 1e-5 {
            let h = left.min(MAX_STEP);
            self.step(h, ctx, out);
            left -= h;
        }
        self.write(ctx, out);
    }

    fn lod_for(&self, distance: f32, n: usize) -> usize {
        let mut l = 0;
        for (i, d) in self.plan.lod_distances.iter().enumerate() {
            if distance >= *d {
                l = i;
            }
        }
        l.min(n.saturating_sub(1))
    }

    fn step(&mut self, dt: f32, ctx: &Ctx, out: &mut [EmitterState]) {
        let plan = self.plan.clone();
        let active = ctx.owner.exec_state == exec_state::ACTIVE;
        let mut any = false;
        // `LocationEmitter` sources: each receiving emitter gets its source's live particles as
        // they stand before this step (UE reads the source instance's current particles).
        for (i, e) in plan.emitters.iter().enumerate() {
            let lod = &e.lods[self.ems[i].lod.min(e.lods.len() - 1)];
            let Some(src) = lod.modules.iter().find_map(|m| if let Module::LocationEmitter { source, .. } = m { Some(source) } else { None }) else { continue };
            let snap = plan.emitters.iter().position(|s| s.name.eq_ignore_ascii_case(src)).filter(|&j| j != i).map(|j| {
                let sl = &plan.emitters[j].lods[self.ems[j].lod.min(plan.emitters[j].lods.len() - 1)];
                let sp = space_of(sl, &ctx.owner);
                self.ems[j].ps.iter().filter(|p| !p.dead).map(|p| (sp.to_world(p.pos), sp.vec_to_world(p.vel), p.rot)).collect::<Vec<_>>()
            });
            self.ems[i].loc_src = snap.unwrap_or_default();
        }
        // Ribbon trail sources (`UParticleModuleTrailSource`): the emitter's own location, or the
        // oldest live particle of the named source emitter (UE's trail index 0).
        for (i, e) in plan.emitters.iter().enumerate() {
            let lod = &e.lods[self.ems[i].lod.min(e.lods.len() - 1)];
            if lod.ribbon.is_none() {
                continue;
            }
            let named = lod.modules.iter().find_map(|m| if let Module::TrailSource { emitter: Some(n) } = m { Some(n.clone()) } else { None });
            let src = match named {
                None => Some(ctx.owner.position),
                Some(n) => plan.emitters.iter().position(|s| s.name.eq_ignore_ascii_case(&n)).filter(|&j| j != i).and_then(|j| {
                    let sl = &plan.emitters[j].lods[self.ems[j].lod.min(plan.emitters[j].lods.len() - 1)];
                    let sp = space_of(sl, &ctx.owner);
                    self.ems[j].ps.iter().filter(|p| !p.dead).min_by_key(|p| p.seq).map(|p| sp.to_world(p.pos))
                }),
            };
            self.ems[i].trail_src = src;
        }
        for (i, e) in plan.emitters.iter().enumerate() {
            let (scale, disabled) = out.get(i).map_or((1.0, false), |s| (s.spawn_count_scale, s.disabled));
            let lod_i = self.lod_for(ctx.owner.lod_distance, e.lods.len());
            let em = &mut self.ems[i];
            if disabled {
                em.ps.clear();
                continue;
            }
            em.lod = lod_i;
            let lod = &e.lods[em.lod];
            let alive = tick_emitter(em, lod, dt, ctx, &self.params, active, scale);
            any |= alive;
        }
        // Event receivers spawn from this tick's events (any emitter's, matched by kind and name).
        let events: Vec<Event> = self.ems.iter_mut().flat_map(|e| std::mem::take(&mut e.events)).collect();
        if !events.is_empty() {
            for (i, e) in plan.emitters.iter().enumerate() {
                let em = &mut self.ems[i];
                let lod = &e.lods[em.lod.min(e.lods.len() - 1)];
                for m in &lod.modules {
                    let Module::EventReceiverSpawn { count, kind, name, inherit_velocity, velocity_scale } = m else { continue };
                    for ev in events.iter().filter(|ev| ev.kind == *kind && (name.is_empty() || name == "None" || ev.name.eq_ignore_ascii_case(name))).take(64) {
                        let et = em.time - em.delay;
                        let n = count.sample(et, &self.params, &mut em.rng).max(0.0).round() as usize;
                        let space = space_of(lod, &ctx.owner);
                        let at = space.point_from_world(ev.pos);
                        let vel = if *inherit_velocity { mulv(space.from_world(ev.vel), velocity_scale.sample(et, &self.params, &mut em.rng)) } else { [0.0; 3] };
                        for _ in 0..n.min(32) {
                            spawn_one(em, lod, &space, ctx, &self.params, et, 0.0, at, vel);
                        }
                        any = true;
                    }
                }
            }
        }
        self.age += dt;
        if !any && self.age > 0.05 {
            self.complete = true;
        }
    }

    /// The Niagara-shaped rows ([`super::layout`]) of every emitter.
    fn write(&self, ctx: &Ctx, out: &mut [EmitterState]) {
        let o = &ctx.owner;
        for (i, e) in self.plan.emitters.iter().enumerate() {
            let Some(st) = out.get_mut(i) else { continue };
            let em = &self.ems[i];
            let lod = &e.lods[em.lod.min(e.lods.len() - 1)];
            let req = &lod.req;
            let n = em.ps.len().min(req.max_draw.map_or(usize::MAX, |m| m as usize));
            let b = &mut st.particles;
            if b.floats.len() < col::FLOATS {
                *b = DataBuffer::new(col::FLOATS, 0);
            }
            b.reserve_rows(n);
            b.count = n;
            st.state = if self.complete { exec_state::COMPLETE } else { exec_state::ACTIVE };
            let space = space_of(lod, o);
            let mesh = lod.mesh.is_some();
            let has_mesh_rot = lod.modules.iter().any(|m| matches!(m, Module::MeshRotation(_) | Module::MeshRotationRate(_)));
            let axis = lod.modules.iter().find_map(|m| if let Module::AxisLock(a) = m { Some(*a) } else { None }).unwrap_or(0);
            let axis_v = match axis {
                1 | 7 => [1.0, 0.0, 0.0],
                2 | 8 => [0.0, 1.0, 0.0],
                3 | 9 => [0.0, 0.0, 1.0],
                4 => [-1.0, 0.0, 0.0],
                5 => [0.0, -1.0, 0.0],
                6 => [0.0, 0.0, -1.0],
                _ => [0.0, 0.0, 1.0],
            };
            // The lock axis is the component's (into simulation space).
            let axis_v = space.vector(axis_v);
            let pivot = lod.modules.iter().find_map(|m| if let Module::PivotOffset(p) = m { Some(*p) } else { None });
            let fl = &mut b.floats;
            for (r, p) in em.ps.iter().take(n).enumerate() {
                let pos = if p.orbit_off != [0.0; 3] {
                    let r3 = p.orbit_rot.map(|x| x * 360.0);
                    add(p.pos, space.module(rotate(rotator_quat(r3[1], r3[2], r3[0]), p.orbit_off), false))
                } else {
                    p.pos
                };
                let mut put = |c: usize, v: f32| fl[c][r] = v;
                for k in 0..3 {
                    put(col::POSITION + k, pos[k]);
                    put(col::VELOCITY + k, p.vel[k]);
                }
                for k in 0..4 {
                    put(col::COLOR + k, p.color[k]);
                    put(col::DYNAMIC + k, p.dynp[k]);
                    put(col::LIGHT_COLOR + k, if p.light { p.light_color[k] } else { 0.0 });
                }
                // Sprites: Cascade scales by the component (`GetParticleSize`); square ones use X.
                let (sx, sy) = match req.align {
                    Align::Square | Align::FacingCameraPosition => (p.size[0], p.size[0]),
                    _ => (p.size[0], p.size[1]),
                };
                put(col::SPRITE_SIZE, sx * o.scale[0]);
                put(col::SPRITE_SIZE + 1, sy * o.scale[1]);
                put(col::SPRITE_ROTATION, p.rot.to_degrees());
                put(col::SUB_IMAGE, p.sub);
                put(col::AGE, p.rel.clamp(0.0, 1.0));
                // Meshes: local-space ones get the owner's scale from the renderer.
                let ms = if space.local { p.size } else { mulv(p.size, o.scale) };
                for k in 0..3 {
                    put(col::SCALE + k, ms[k]);
                    put(col::FACING + k, axis_v[k]);
                    put(col::ALIGNMENT + k, axis_v[k]);
                }
                let q = if mesh {
                    let rot = if has_mesh_rot {
                        p.mesh_rot
                    } else {
                        // UE's mesh emitter without a MeshRotation module: the sprite rotation on all three axes.
                        let d = p.rot.to_degrees();
                        [d, d, d]
                    };
                    qmul(rotator_quat(rot[1], rot[2], rot[0]), rotator_quat(p.mesh_init[1], p.mesh_init[2], p.mesh_init[0]))
                } else {
                    [0.0, 0.0, 0.0, 1.0]
                };
                for k in 0..4 {
                    put(col::ORIENTATION + k, q[k]);
                }
                let pv = pivot.unwrap_or([0.5, 0.5]);
                put(col::PIVOT, pv[0]);
                put(col::PIVOT + 1, pv[1]);
                put(col::CAMERA_OFFSET, p.cam_off);
                put(col::LIGHT_RADIUS, if p.light { p.light_radius } else { 0.0 });
                // Ribbons: UE puts the strip's edges at +-Size.X around the particle (full width
                // 2 x Size.X, cm); newest particle first along the trail (from the source).
                put(col::RIBBON_WIDTH, 2.0 * p.size[0] * o.scale[0]);
                put(col::RIBBON_LINK, -(p.seq as f32));
            }
        }
    }
}

fn space_of(lod: &Lod, o: &Owner) -> Space {
    Space { local: lod.req.local_space, q: o.rotation, s: o.scale, t: o.position }
}

/// `SetupEmitterDuration`: this loop's delay and duration (delay included, as UE counts it).
fn setup_duration(em: &mut Em, lod: &Lod) {
    let r = &lod.req;
    em.delay = if r.delay_first_loop_only && em.loops > 0 {
        0.0
    } else if r.delay_range {
        r.delay_low + (r.delay - r.delay_low) * em.rng.frac()
    } else {
        r.delay
    };
    let d = if r.duration_range { r.duration_low + (r.duration - r.duration_low) * em.rng.frac() } else { r.duration };
    em.duration = d + em.delay;
}

/// One emitter, one step. Returns whether it is still alive (particles, or spawning to come).
fn tick_emitter(em: &mut Em, lod: &Lod, dt: f32, ctx: &Ctx, params: &Params, active: bool, scale: f32) -> bool {
    let r = &lod.req;
    // Emitter time (`Tick_EmitterTimeSetup`, non-legacy).
    if !em.started {
        em.started = true;
        setup_duration(em, lod);
        em.bursts_fired = vec![false; lod.spawn.bursts.len()];
    }
    em.since += dt;
    em.time += dt;
    if em.duration > 0.0 && em.time >= em.duration {
        em.loops += 1;
        em.time -= em.duration;
        em.bursts_fired.iter_mut().for_each(|b| *b = false);
        if r.duration_recalc || (r.delay_first_loop_only && em.loops == 1) {
            setup_duration(em, lod);
        }
    }
    let delay = if r.delay_first_loop_only && em.loops > 0 { 0.0 } else { em.delay };
    let et = em.time - delay;
    let looping_done = r.loops > 0 && em.loops >= r.loops;
    if (!active && r.kill_on_deactivate) || (looping_done && r.kill_on_completed) {
        em.ps.clear();
    }
    let space = space_of(lod, &ctx.owner);
    if let Some(g) = &lod.gpu {
        update_gpu(em, lod, g, dt, &space, params);
    } else {
        update_cpu(em, lod, dt, et, ctx, &space, params);
    }
    // Spawn.
    let cap = lod.gpu.as_ref().map_or(MAX_PARTICLES, |g| if g.max_particles > 0 { (g.max_particles as usize).min(MAX_PARTICLES) } else { MAX_PARTICLES });
    // Ribbons spawn at their trail source only (none: no spawning).
    let ribbon_src = lod.ribbon.as_ref().map(|_| em.trail_src);
    let can_spawn = active && lod.enabled && et >= 0.0 && !looping_done && !matches!(ribbon_src, Some(None));
    let mut skip_rate = false;
    if let Some(Some(src)) = ribbon_src {
        // `UParticleModuleSpawnPerUnit` (`FParticleRibbonEmitterInstance::Spawn`): particles along
        // the path the source moved this step, oldest first.
        let last = em.last_src.unwrap_or(src);
        em.last_src = Some(src);
        if let Some(Module::SpawnPerUnit { unit, per_unit, ignore_rate_moving, tolerance, process_rate }) = lod.modules.iter().find(|m| matches!(m, Module::SpawnPerUnit { .. })) {
            let moved = len(sub(src, last));
            skip_rate = !*process_rate || (*ignore_rate_moving && moved > *tolerance);
            if can_spawn && moved > *tolerance {
                let want = em.spu_frac + moved * per_unit.sample(et, params, &mut em.rng).max(0.0) * scale / unit;
                let n = want.floor().max(0.0) as usize;
                em.spu_frac = want - n as f32;
                for k in 0..n.min(MAX_PARTICLES.saturating_sub(em.ps.len())) {
                    let a = (k + 1) as f32 / n as f32;
                    let at = space.point_from_world(add(last, mul(sub(src, last), a)));
                    spawn_one(em, lod, &space, ctx, params, et, 0.0, at, [0.0; 3]);
                }
            }
        }
    }
    if can_spawn {
        let sp = &lod.spawn;
        let mut rate = 0.0;
        if sp.process_rate && !skip_rate {
            let rs = sp.rate_scale.sample(et, params, &mut em.rng).max(0.0);
            rate = sp.rate.sample(et, params, &mut em.rng) * rs * scale;
        }
        let mut burst = 0usize;
        let dur = (em.duration - delay).max(0.0);
        for (k, bu) in sp.bursts.iter().enumerate() {
            if em.bursts_fired.get(k).copied().unwrap_or(true) {
                continue;
            }
            let at = if dur > 0.0 { bu.time * dur } else { bu.time };
            if et >= at {
                em.bursts_fired[k] = true;
                let n = if bu.count_low > -1 { bu.count_low as f32 + (bu.count - bu.count_low).max(0) as f32 * em.rng.frac() } else { bu.count as f32 };
                let bs = sp.burst_scale.sample(et, params, &mut em.rng);
                burst += (n * bs * scale).max(0.0).round() as usize;
            }
        }
        let origin = match ribbon_src {
            Some(Some(src)) => space.point_from_world(src),
            _ => space.origin(),
        };
        if rate > 0.0 {
            let old = em.fraction;
            let newl = old + dt * rate;
            let number = newl.floor() as usize;
            let inc = 1.0 / rate;
            let start = dt + old * inc - inc;
            em.fraction = newl - number as f32;
            for k in 0..number.min(cap.saturating_sub(em.ps.len())) {
                let st = (start - k as f32 * inc).clamp(0.0, dt);
                spawn_one(em, lod, &space, ctx, params, et, st, origin, [0.0; 3]);
            }
        }
        for _ in 0..burst.min(cap.saturating_sub(em.ps.len())) {
            spawn_one(em, lod, &space, ctx, params, et, 0.0, origin, [0.0; 3]);
        }
    }
    // A trail keeps its newest `MaxParticleInTrailCount` particles.
    if let Some(rb) = &lod.ribbon
        && rb.max_in_trail > 0
        && em.ps.len() > rb.max_in_trail as usize
    {
        let excess = em.ps.len() - rb.max_in_trail as usize;
        em.ps.drain(0..excess);
    }
    // Integrate (`UpdateBoundingBox`).
    for p in em.ps.iter_mut() {
        if p.frozen || p.hold {
            p.hold = false;
            continue;
        }
        p.pos = add(p.pos, mul(p.vel, dt));
        p.rot += p.rot_rate * dt;
        p.mesh_rot = add(p.mesh_rot, mul(p.mesh_rate, dt));
        p.orbit_rot = add(p.orbit_rot, mul(p.orbit_rate, dt));
    }
    !em.ps.is_empty() || (active && !looping_done)
}

/// Kills particles past their life (and those a module marked), with death events.
fn kill(em: &mut Em, lod: &Lod, space: &Space) {
    let death = lod.modules.iter().find_map(|m| if let Module::EventGenerator(g) = m { g.iter().find(|e| e.kind == 1).map(|e| e.name.clone()) } else { None });
    let mut ev = vec![];
    em.ps.retain(|p| {
        let gone = p.dead || p.rel > 1.0;
        if gone && let Some(n) = &death {
            ev.push(Event { kind: 1, name: n.clone(), pos: space.to_world(p.pos), vel: space.vec_to_world(p.vel) });
        }
        !gone
    });
    em.events.extend(ev);
}

fn update_cpu(em: &mut Em, lod: &Lod, dt: f32, et: f32, ctx: &Ctx, space: &Space, params: &Params) {
    kill(em, lod, space);
    for p in em.ps.iter_mut() {
        p.vel = p.base_vel;
        p.size = p.base_size;
        p.rot_rate = p.base_rot_rate;
        p.color = p.base_color;
        p.rel += p.inv_life * dt;
        p.age += dt;
    }
    let collision_event = lod.modules.iter().find_map(|m| if let Module::EventGenerator(g) = m { g.iter().find(|e| e.kind == 2).map(|e| e.name.clone()) } else { None });
    let frames = (lod.req.sub_images[0] * lod.req.sub_images[1]).max(1) as f32;
    let rng = &mut em.rng;
    for m in &lod.modules {
        match m {
            Module::SizeMultiplyLife { d, axes } => {
                for p in em.ps.iter_mut() {
                    let s = d.sample(p.rel, params, rng);
                    for k in 0..3 {
                        if axes[k] {
                            p.size[k] *= s[k];
                        }
                    }
                }
            }
            Module::SizeScale(d) => {
                for p in em.ps.iter_mut() {
                    p.size = mulv(p.base_size, d.sample(p.rel, params, rng));
                }
            }
            Module::SizeScaleBySpeed { scale, max } => {
                for p in em.ps.iter_mut() {
                    let v = len(p.vel);
                    p.size[0] *= (v * scale[0]).clamp(1.0, max[0].max(1.0));
                    p.size[1] *= (v * scale[1]).clamp(1.0, max[1].max(1.0));
                }
            }
            Module::ColorOverLife { color, alpha, clamp } => {
                for p in em.ps.iter_mut() {
                    let c = color.sample(p.rel, params, rng);
                    let a = alpha.sample(p.rel, params, rng);
                    p.color = [c[0], c[1], c[2], if *clamp { a.clamp(0.0, 1.0) } else { a }];
                }
            }
            Module::ColorScaleOverLife { color, alpha, emitter_time } => {
                for p in em.ps.iter_mut() {
                    let t = if *emitter_time { et } else { p.rel };
                    let c = color.sample(t, params, rng);
                    let a = alpha.sample(t, params, rng);
                    p.color = [p.color[0] * c[0], p.color[1] * c[1], p.color[2] * c[2], p.color[3] * a];
                }
            }
            Module::VelocityOverLifetime { v, absolute, world } => {
                for p in em.ps.iter_mut() {
                    let s = v.sample(p.rel, params, rng);
                    if *absolute {
                        let s = space.module(s, *world);
                        p.vel = s;
                        p.base_vel = s;
                    } else {
                        p.vel = mulv(p.vel, s);
                    }
                }
            }
            Module::AccelerationConstant { a, world } => {
                let a = space.module(*a, *world);
                for p in em.ps.iter_mut() {
                    p.vel = add(p.vel, mul(a, dt));
                    p.base_vel = add(p.base_vel, mul(a, dt));
                }
            }
            Module::Acceleration { .. } => {
                for p in em.ps.iter_mut() {
                    p.vel = add(p.vel, mul(p.accel, dt));
                    p.base_vel = add(p.base_vel, mul(p.accel, dt));
                }
            }
            Module::AccelerationOverLifetime(d) => {
                for p in em.ps.iter_mut() {
                    let a = space.module(d.sample(p.rel, params, rng), false);
                    p.vel = add(p.vel, mul(a, dt));
                    p.base_vel = add(p.base_vel, mul(a, dt));
                }
            }
            Module::Drag(d) => {
                for p in em.ps.iter_mut() {
                    let k = d.sample(p.rel, params, rng);
                    let dv = mul(p.vel, -k * dt);
                    p.vel = add(p.vel, dv);
                    p.base_vel = add(p.base_vel, dv);
                }
            }
            Module::RotationRateMultiplyLife(d) => {
                for p in em.ps.iter_mut() {
                    p.rot_rate *= d.sample(p.rel, params, rng);
                }
            }
            Module::SubUV(d) if !lod.req.sub_none && !lod.req.sub_random => {
                for p in em.ps.iter_mut() {
                    let v = d.sample(p.rel, params, rng);
                    p.sub = if lod.req.sub_blend { v } else { v.trunc() };
                }
            }
            Module::SubUVMovie { fps, start_frame, emitter_time } => {
                for p in em.ps.iter_mut() {
                    let t = if *emitter_time { et } else { p.age };
                    let rate = fps.sample(p.rel, params, rng);
                    p.sub = ((t * rate).floor() + (*start_frame - 1).max(0) as f32).rem_euclid(frames);
                }
            }
            Module::Dynamic { params: dp } => {
                for p in em.ps.iter_mut() {
                    for (k, d) in dp.iter().enumerate() {
                        if let Some((d, use_et, spawn_only)) = d
                            && !spawn_only
                        {
                            p.dynp[k] = d.sample(if *use_et { et } else { p.rel }, params, rng);
                        }
                    }
                }
            }
            Module::CameraOffset { d, spawn_only: false } => {
                for p in em.ps.iter_mut() {
                    p.cam_off = d.sample(p.rel, params, rng);
                }
            }
            Module::KillHeight { height, floor, absolute } => {
                let mut h = height.sample(et, params, rng);
                if !absolute {
                    h += ctx.owner.position[2];
                }
                for p in em.ps.iter_mut() {
                    let z = space.to_world(p.pos)[2];
                    if (*floor && z < h) || (!*floor && z > h) {
                        p.dead = true;
                    }
                }
            }
            Module::Light { color, brightness, radius, .. } => {
                for p in em.ps.iter_mut().filter(|p| p.light) {
                    let c = color.sample(p.rel, params, rng);
                    let br = brightness.sample(p.rel, params, rng);
                    let a = p.color[3].max(0.0);
                    p.light_color = [p.color[0] * c[0] * br * a, p.color[1] * c[1] * br * a, p.color[2] * c[2] * br * a, 1.0];
                    p.light_radius = radius.sample(p.rel, params, rng) * (p.size[0] + p.size[1]) * 0.5;
                }
            }
            Module::Collision { damping, max, kill, freeze, delay } => {
                let Some(g) = ctx.ground else { continue };
                if et < delay.sample(et, params, rng) {
                    continue;
                }
                let max_n = max.sample(et, params, rng).max(0.0) as u32;
                let mut evs = vec![];
                for p in em.ps.iter_mut().filter(|p| !p.frozen && !p.dead) {
                    let a = space.to_world(p.pos);
                    let bw = space.to_world(add(p.pos, mul(p.vel, dt)));
                    let Some(hit) = g.trace(a, bw) else { continue };
                    p.collisions += 1;
                    if let Some(n) = &collision_event {
                        evs.push(Event { kind: 2, name: n.clone(), pos: hit, vel: space.vec_to_world(p.vel) });
                    }
                    if p.collisions > max_n {
                        if *kill {
                            p.dead = true;
                        } else if *freeze {
                            p.frozen = true;
                            p.pos = space.point_from_world(hit);
                        }
                        continue;
                    }
                    // Reflect off the floor, damped (`DampingFactor` per axis).
                    let nrm = space.from_world(g.normal);
                    let nrm = norm(nrm);
                    let v = p.vel;
                    let refl = sub(v, mul(nrm, 2.0 * dot(v, nrm)));
                    let dmp = damping.sample(et, params, rng);
                    let nv = mulv(refl, dmp);
                    p.vel = nv;
                    p.base_vel = nv;
                    p.pos = space.point_from_world(add(hit, mul(g.normal, 0.5)));
                    p.hold = true;
                }
                em.events.extend(evs);
            }
            _ => {}
        }
    }
}

fn update_gpu(em: &mut Em, lod: &Lod, g: &Gpu, dt: f32, space: &Space, _params: &Params) {
    kill(em, lod, space);
    // HL's GPU emitters take their constant acceleration in world space (`bAlwaysInWorldSpace`).
    let acc = space.from_world(g.constant_acceleration);
    for p in em.ps.iter_mut() {
        p.rel += p.inv_life * dt;
        p.age += dt;
        p.vel = add(p.vel, mul(acc, dt));
        let dv = mul(p.vel, -p.drag * dt);
        p.vel = add(p.vel, dv);
        p.base_vel = p.vel;
        gpu_curves(p, lod, g);
    }
}

/// Colour, size and SubUV from HL's baked GPU curves at the particle's relative time.
fn gpu_curves(p: &mut P, lod: &Lod, g: &Gpu) {
    let c = gpu_curve(&g.color, p.rel, g.color_scale, g.color_bias);
    p.color = c;
    let m = gpu_curve(&g.misc, p.rel, g.misc_scale, g.misc_bias);
    let mut sx = p.base_size[0] * g.inv_max_size[0] * m[0];
    let mut sy = p.base_size[1] * g.inv_max_size[1] * m[1];
    if g.size_by_speed[0] != 0.0 || g.size_by_speed[1] != 0.0 {
        let v = len(p.vel);
        sx *= (v * g.size_by_speed[0]).clamp(1.0, g.size_by_speed[2].max(1.0));
        sy *= (v * g.size_by_speed[1]).clamp(1.0, g.size_by_speed[3].max(1.0));
    }
    p.size = [sx, sy, p.base_size[2]];
    p.sub = if lod.req.sub_none { 0.0 } else if lod.req.sub_blend { m[2] } else { m[2].trunc() };
}

/// `SpawnParticles` for one particle: `PreSpawn` (at `at`, with `vel`), the spawn modules in
/// order (all of them, or the GPU type data's list), `PostSpawn` (pre-aged by `spawn_time`).
#[allow(clippy::too_many_arguments)]
fn spawn_one(em: &mut Em, lod: &Lod, space: &Space, ctx: &Ctx, params: &Params, et: f32, spawn_time: f32, at: [f32; 3], vel: [f32; 3]) {
    if em.ps.len() >= MAX_PARTICLES {
        return;
    }
    let has_color = lod.modules.iter().any(|m| matches!(m, Module::Color { .. } | Module::ColorOverLife { .. }));
    let has_size = lod.modules.iter().any(|m| matches!(m, Module::Size(_)));
    let mut p = P { pos: at, vel, base_vel: vel, dynp: [1.0; 4], seq: em.serial, ..Default::default() };
    em.serial = em.serial.wrapping_add(1);
    if !has_color {
        p.color = [1.0; 4];
        p.base_color = [1.0; 4];
    }
    if !has_size {
        p.size = [1.0; 3];
        p.base_size = [1.0; 3];
    }
    // `LocationEmitter` reads these while `rng` borrows the emitter.
    let loc_src = std::mem::take(&mut em.loc_src);
    let mut loc_next = em.loc_next;
    let rng = &mut em.rng;
    if let Some(m) = &lod.mesh {
        p.mesh_init = m.roll_pitch_yaw.sample(0.0, params, rng);
    }
    if lod.req.sub_random {
        let frames = (lod.req.sub_images[0] * lod.req.sub_images[1]).max(1);
        p.sub = (rng.next_u32() % frames) as f32;
    }
    let all: Vec<usize>;
    let order: &[usize] = match &lod.gpu {
        Some(g) if !g.spawn_modules.is_empty() => &g.spawn_modules,
        _ => {
            all = (0..lod.modules.len()).collect();
            &all
        }
    };
    let origin = space.origin();
    for &k in order {
        let Some(m) = lod.modules.get(k) else { continue };
        match m {
            Module::Lifetime(d) => {
                let l = d.sample(et, params, rng);
                p.inv_life = if p.inv_life > 0.0 {
                    1.0 / (l + 1.0 / p.inv_life)
                } else if l > 0.0 {
                    1.0 / l
                } else {
                    0.0
                };
                if p.rel <= 1.0 {
                    p.rel = spawn_time * p.inv_life;
                }
            }
            Module::Size(d) => {
                let v = d.sample(et, params, rng);
                p.size = add(p.size, v);
                p.base_size = add(p.base_size, v);
            }
            Module::SizeMultiplyLife { d, axes } => {
                let s = d.sample(p.rel, params, rng);
                for k in 0..3 {
                    if axes[k] {
                        p.size[k] *= s[k];
                    }
                }
            }
            Module::Color { color, alpha, clamp } => {
                let c = color.sample(et, params, rng);
                let a = alpha.sample(et, params, rng);
                p.color = [c[0], c[1], c[2], if *clamp { a.clamp(0.0, 1.0) } else { a }];
                p.base_color = p.color;
            }
            Module::ColorOverLife { color, alpha, clamp } => {
                let c = color.sample(p.rel, params, rng);
                let a = alpha.sample(p.rel, params, rng);
                p.color = [c[0], c[1], c[2], if *clamp { a.clamp(0.0, 1.0) } else { a }];
                p.base_color = p.color;
            }
            Module::ColorScaleOverLife { color, alpha, emitter_time } => {
                let t = if *emitter_time { et } else { p.rel };
                let c = color.sample(t, params, rng);
                let a = alpha.sample(t, params, rng);
                p.color = [p.color[0] * c[0], p.color[1] * c[1], p.color[2] * c[2], p.color[3] * a];
            }
            Module::Velocity { v, radial, world, owner_scale } => {
                let mut vv = space.module(v.sample(et, params, rng), *world);
                if *owner_scale {
                    vv = mulv(vv, ctx.owner.scale);
                }
                let from_origin = norm(sub(p.pos, origin));
                let rv = radial.sample(et, params, rng);
                vv = add(vv, mul(from_origin, rv));
                p.vel = add(p.vel, vv);
                p.base_vel = add(p.base_vel, vv);
            }
            Module::VelocityCone { angle, velocity, dir, world } => {
                // `Angle` in UE's "1 = 180°" units (the editor's cone preview); random lathe.
                let a = angle.sample(et, params, rng) * PI;
                let speed = velocity.sample(et, params, rng);
                let lathe = rng.frac() * TAU;
                let d0 = [a.sin() * lathe.cos(), a.sin() * lathe.sin(), a.cos()];
                let fwd = if len(*dir) > 1e-6 { norm(*dir) } else { [0.0, 0.0, 1.0] };
                let (mut up, mut right) = ([0.0, 0.0, 1.0], [1.0, 0.0, 0.0]);
                if (dot(fwd, up) - 1.0).abs() > 1e-6 && (dot(fwd, up) + 1.0).abs() > 1e-6 {
                    right = cross(up, fwd);
                    up = cross(fwd, right);
                } else {
                    up = cross(fwd, right);
                    right = cross(up, fwd);
                }
                let (x, y) = (norm(right), norm(up));
                let sd = add(add(mul(x, d0[0]), mul(y, d0[1])), mul(fwd, d0[2]));
                let sd = space.module(sd, *world);
                let v = mul(sd, speed);
                p.vel = add(p.vel, v);
                p.base_vel = add(p.base_vel, v);
            }
            Module::VelocityInheritParent { scale } => {
                let v = mulv(space.from_world(ctx.owner.velocity), scale.sample(et, params, rng));
                p.vel = add(p.vel, v);
                p.base_vel = add(p.base_vel, v);
            }
            Module::VelocityOverLifetime { v, absolute: true, world } => {
                let s = space.module(v.sample(p.rel, params, rng), *world);
                p.vel = s;
                p.base_vel = s;
            }
            Module::Location { d } => {
                let off = d.sample(et, params, rng);
                p.pos = add(p.pos, space.vector(off));
            }
            Module::LocationEmitter { sequential, inherit_vel, vel_scale, inherit_rot, rot_scale, .. } => {
                // No live source particle: UE leaves the particle where it spawned.
                if !loc_src.is_empty() {
                    let n = loc_src.len();
                    let k = if *sequential {
                        let k = loc_next % n;
                        loc_next = loc_next.wrapping_add(1);
                        k
                    } else {
                        (rng.next_u32() as usize) % n
                    };
                    let (wp, wv, r) = loc_src[k];
                    p.pos = space.point_from_world(wp);
                    if *inherit_vel {
                        let v = mul(space.from_world(wv), *vel_scale);
                        p.vel = add(p.vel, v);
                        p.base_vel = add(p.base_vel, v);
                    }
                    if *inherit_rot {
                        p.rot += r * rot_scale;
                    }
                }
            }
            Module::Cylinder { radius, height, axis, start, flags, surface, velocity, velocity_scale, radial_velocity } => {
                let (r0, r1) = match axis {
                    0 => (1, 2),
                    1 => (0, 2),
                    _ => (0, 1),
                };
                let start = start.sample(et, params, rng);
                let rad = radius.sample(et, params, rng);
                let h = height.sample(et, params, rng);
                let u = unit_dir(flags, rng);
                let n2 = {
                    let l = (u[r0] * u[r0] + u[r1] * u[r1]).sqrt();
                    if l > 1e-6 { [u[r0] / l, u[r1] / l] } else { [0.0, 0.0] }
                };
                let mut off = [0.0; 3];
                off[*axis] = u[*axis] * h * 0.5;
                if *surface {
                    off[r0] = n2[0] * rad;
                    off[r1] = n2[1] * rad;
                } else {
                    off[r0] = u[r0] * rad;
                    off[r1] = u[r1] * rad;
                }
                p.pos = add(p.pos, space.vector(add(off, start)));
                if *velocity {
                    let mut nd = norm(u);
                    if *radial_velocity {
                        nd[*axis] = 0.0;
                        nd[r0] = n2[0];
                        nd[r1] = n2[1];
                    }
                    let v = space.vector(mul(nd, velocity_scale.sample(et, params, rng)));
                    p.vel = add(p.vel, v);
                    p.base_vel = add(p.base_vel, v);
                }
            }
            Module::Sphere { radius, start, flags, surface, velocity, velocity_scale } => {
                let start = start.sample(et, params, rng);
                let rad = radius.sample(et, params, rng);
                let u = unit_dir(flags, rng);
                let nd = norm(u);
                let off = if *surface { mul(nd, rad) } else { mul(u, rad) };
                p.pos = add(p.pos, space.vector(add(off, start)));
                if *velocity {
                    let v = space.vector(mul(nd, velocity_scale.sample(et, params, rng)));
                    p.vel = add(p.vel, v);
                    p.base_vel = add(p.base_vel, v);
                }
            }
            Module::AccelerationConstant { a, world } => {
                let a = space.module(*a, *world);
                p.vel = add(p.vel, mul(a, spawn_time));
                p.base_vel = add(p.base_vel, mul(a, spawn_time));
            }
            Module::Acceleration { d, world } => {
                p.accel = space.module(d.sample(et, params, rng), *world);
                p.vel = add(p.vel, mul(p.accel, spawn_time));
                p.base_vel = add(p.base_vel, mul(p.accel, spawn_time));
            }
            Module::Rotation(d) => p.rot += TAU * d.sample(et, params, rng),
            Module::RotationRate(d) => {
                let r = TAU * d.sample(et, params, rng);
                p.rot_rate += r;
                p.base_rot_rate += r;
            }
            Module::MeshRotation(d) => p.mesh_rot = add(p.mesh_rot, mul(d.sample(et, params, rng), 360.0)),
            Module::MeshRotationRate(d) => p.mesh_rate = add(p.mesh_rate, mul(d.sample(et, params, rng), 360.0)),
            Module::SubUV(d) if !lod.req.sub_none && !lod.req.sub_random => {
                let v = d.sample(p.rel, params, rng);
                p.sub = if lod.req.sub_blend { v } else { v.trunc() };
            }
            Module::Dynamic { params: dp } => {
                for (k, d) in dp.iter().enumerate() {
                    if let Some((d, use_et, _)) = d {
                        p.dynp[k] = d.sample(if *use_et { et } else { p.rel }, params, rng);
                    }
                }
            }
            Module::CameraOffset { d, .. } => p.cam_off = d.sample(et, params, rng),
            Module::Orbit { offset, rotation, rate } => {
                p.orbit_off = add(p.orbit_off, offset.sample(et, params, rng));
                p.orbit_rot = add(p.orbit_rot, rotation.sample(et, params, rng));
                p.orbit_rate = add(p.orbit_rate, rate.sample(et, params, rng));
            }
            Module::Light { fraction, .. } => p.light = rng.frac() < *fraction,
            _ => {}
        }
    }
    if let Some(g) = &lod.gpu {
        p.drag = g.drag_bias + g.drag_scale * rng.frac();
        p.base_vel = p.vel;
        gpu_curves(&mut p, lod, g);
    }
    // `PostSpawn`: the particle has already lived `spawn_time` of this tick.
    p.pos = add(p.pos, mul(p.vel, spawn_time));
    p.age = spawn_time;
    let spawn_event = lod.modules.iter().find_map(|m| if let Module::EventGenerator(g) = m { g.iter().find(|e| e.kind == 0).map(|e| e.name.clone()) } else { None });
    if let Some(n) = spawn_event {
        em.events.push(Event { kind: 0, name: n, pos: space.to_world(p.pos), vel: space.vec_to_world(p.vel) });
    }
    em.loc_src = loc_src;
    em.loc_next = loc_next;
    em.ps.push(p);
}

#[cfg(test)]
pub(crate) mod tests_support {
    use super::super::asset::{EmitterPlan, Required, Spawn};
    use super::super::dist::{FloatDist, Table, VecDist};
    use super::*;

    pub fn tb(values: &[f32], op: u8, count: u8, stride: u8, sub: u8, scale: f32, lock: u8) -> Table {
        Table { values: values.to_vec(), op, entry_count: count, entry_stride: stride, sub_entry_stride: sub, time_scale: scale, time_bias: 0.0, lock_flag: lock }
    }

    /// `P_Waterfall_Base`'s `Splash_Large` emitter with HL's own values (cooked package +
    /// GPU resource data, `%TEMP%\casc\P_Waterfall_Base.txt`).
    pub fn waterfall_splash() -> Plan {
        let param = |name: &str, max: f32, c: f32| FloatDist::Param(super::super::dist::Param { name: name.into(), min_in: [0.0; 3], max_in: [max; 3], min_out: [0.0; 3], max_out: [max; 3], modes: [0; 3], constant: [c; 3] });
        let modules = vec![
            Module::Lifetime(FloatDist::Table(tb(&[0.5, 1.0], 2, 1, 2, 1, 0.0, 0))),
            Module::Size(VecDist::Table(tb(&[50.0, 50.0, 0.0, 200.0, 200.0, 0.0], 2, 1, 6, 3, 0.0, 1))),
            Module::Cylinder {
                radius: FloatDist::Table(tb(&[15.0], 1, 1, 1, 0, 0.0, 0)),
                height: param("SplashWidth", 1000.0, 300.0),
                axis: 1,
                start: VecDist::Table(tb(&[0.0, 0.0, 0.0], 1, 1, 3, 0, 0.0, 0)),
                flags: [true; 6],
                surface: false,
                velocity: false,
                velocity_scale: FloatDist::Const(1.0),
                radial_velocity: true,
            },
            Module::VelocityCone { angle: FloatDist::Table(tb(&[0.0, 0.15], 2, 1, 2, 1, 0.0, 0)), velocity: FloatDist::Table(tb(&[100.0, 300.0], 2, 1, 2, 1, 0.0, 0)), dir: [1.0, 0.0, 0.3], world: false },
            Module::AccelerationConstant { a: [0.0, 0.0, -900.0], world: true },
            Module::Rotation(FloatDist::Table(tb(&[-0.3, 0.3], 2, 1, 2, 1, 0.0, 0))),
            Module::RotationRate(FloatDist::Table(tb(&[-0.1, 0.1], 2, 1, 2, 1, 0.0, 0))),
        ];
        let misc: Vec<[f32; 4]> = (0..32).map(|i| {
            let s = i as f32 / 31.0;
            [s, s, s, 0.0]
        }).collect();
        let color: Vec<[f32; 4]> = [0, 85, 171, 255, 242, 227, 212, 197, 182, 167, 152, 137, 122, 107, 92, 77].iter().map(|a| [0.0, 0.0, 0.0, *a as f32 / 255.0]).collect();
        let gpu = Gpu {
            spawn_modules: vec![0, 1, 2, 3, 5, 6],
            constant_acceleration: [0.0, 0.0, -900.0],
            inv_max_size: [0.005, 0.005],
            max_particles: 34,
            color,
            color_scale: [0.0, 0.0, 0.0, 0.988_897_6],
            color_bias: [0.71875, 0.892_188, 1.0, 0.0],
            misc,
            misc_scale: [200.0, 200.0, 22.0, 0.0],
            misc_bias: [200.0, 200.0, 2.0, 0.0],
            drag_scale: 0.0,
            drag_bias: 0.0,
            size_by_speed: [0.0, 0.0, 1.0, 1.0],
            pivot: None,
        };
        let lod = Lod {
            ribbon: None,
            enabled: true,
            req: Required {
                material: Some("/Game/VFX/MasterMaterials/Particles/MaterialInstance/PMI_lit_Water_Splash_Large".into()),
                align: Align::Rectangle,
                duration: 1.0,
                duration_low: 0.3,
                duration_range: true,
                duration_recalc: true,
                sub_images: [5, 5],
                sub_blend: true,
                ..Default::default()
            },
            spawn: Spawn { rate: FloatDist::Table(tb(&[40.0], 1, 1, 1, 0, 0.0, 0)), rate_scale: param("SpawnScale", 3.0, 0.8), burst_scale: FloatDist::Const(1.0), bursts: vec![], process_rate: true },
            modules,
            mesh: None,
            gpu: Some(gpu),
        };
        Plan { path: "/Game/VFX/Particles/Ambient/Outdoor/P_Waterfall_Base".into(), name: "P_Waterfall_Base".into(), emitters: vec![EmitterPlan { name: "Splash_Large".into(), lods: vec![lod.clone(), lod] }], lod_distances: vec![0.0, 2500.0], ..Default::default() }
    }

}

#[cfg(test)]
mod tests {
    use super::super::asset::{Burst, EmitterPlan, Required, Spawn};
    use super::super::dist::{FloatDist, VecDist};
    use super::tests_support::waterfall_splash;
    use super::*;

    fn states(plan: &Plan) -> Vec<EmitterState> {
        plan.emitters
            .iter()
            .map(|_| {
                let mut s = EmitterState::default();
                s.spawn_count_scale = 1.0;
                s
            })
            .collect()
    }

    fn run(plan: &Arc<Plan>, seed: u64, ticks: usize, owner: Owner) -> (Sim, Vec<EmitterState>) {
        let mut sim = Sim::new(plan.clone(), seed);
        let mut st = states(plan);
        let ctx = Ctx { owner, ground: None };
        for _ in 0..ticks {
            sim.tick(1.0 / 30.0, &ctx, &mut st);
        }
        (sim, st)
    }

    fn col(st: &EmitterState, c: usize) -> &[f32] {
        &st.particles.floats[c][..st.particles.count]
    }

    /// The same seed gives the same particles, bit for bit (every client sees the same waterfall).
    #[test]
    fn waterfall_is_deterministic() {
        let plan = Arc::new(waterfall_splash());
        let owner = Owner { position: [1000.0, 2000.0, 300.0], ..Default::default() };
        let (_, a) = run(&plan, 0xC0FFEE, 90, owner);
        let (_, b) = run(&plan, 0xC0FFEE, 90, owner);
        assert!(a[0].particles.count > 0);
        assert_eq!(a[0].particles.count, b[0].particles.count);
        for c in 0..col::FLOATS {
            assert_eq!(col(&a[0], c), col(&b[0], c), "column {c}");
        }
        let (_, c) = run(&plan, 0xBEEF, 90, owner);
        assert_ne!(col(&a[0], col::POSITION), col(&c[0], col::POSITION), "another seed differs");
    }

    /// HL's numbers come out: rate 40 × SpawnScale 0.8 = 32/s for 0.5-1 s lives (≈ 24 alive, under
    /// the type data's 34 cap); sprites 50-200 cm growing ×1-2; colour = the GPU bias; SubUV
    /// frames 2..24; everything falls under -900 cm/s².
    #[test]
    fn waterfall_splash_matches_hl_numbers() {
        let plan = Arc::new(waterfall_splash());
        let owner = Owner { position: [0.0, 0.0, 0.0], ..Default::default() };
        let (_, st) = run(&plan, 42, 150, owner);
        let s = &st[0];
        let n = s.particles.count;
        assert!((10..=34).contains(&n), "alive {n}");
        for i in 0..n {
            let (w, h) = (col(s, col::SPRITE_SIZE)[i], col(s, col::SPRITE_SIZE + 1)[i]);
            assert!(w == h && (50.0..=400.0).contains(&w), "size {w}x{h}");
            let sub = col(s, col::SUB_IMAGE)[i];
            assert!((2.0..=24.0).contains(&sub), "sub image {sub}");
            assert!((col(s, col::COLOR)[i] - 0.71875).abs() < 1e-5 && (col(s, col::COLOR + 2)[i] - 1.0).abs() < 1e-5);
            let a = col(s, col::COLOR + 3)[i];
            assert!((0.0..=1.0).contains(&a));
            // Within the cylinder (±150 cm across, ±15 cm deep) plus a second of flight.
            // (cone up to 27° off its axis at up to 300 cm/s for up to 1 s).
            let (x, y) = (col(s, col::POSITION)[i], col(s, col::POSITION + 1)[i]);
            assert!(x.abs() < 400.0 && y.abs() < 350.0, "({x}, {y})");
            // At most +207 cm/s up at spawn; 0.3 s of -900 cm/s² later it is falling.
            let (vz, age) = (col(s, col::VELOCITY + 2)[i], col(s, col::AGE)[i]);
            assert!(vz < 210.0 && (age < 0.6 || vz < 0.0), "falls: vz {vz} at age {age}");
        }
        // The SpawnScale instance parameter doubles the rate (still capped at 34).
        let mut sim = Sim::new(plan.clone(), 42);
        sim.set_param("SpawnScale", &1.6f32.to_le_bytes());
        let mut st2 = states(&plan);
        let ctx = Ctx { owner, ground: None };
        for _ in 0..150 {
            sim.tick(1.0 / 30.0, &ctx, &mut st2);
        }
        assert!(st2[0].particles.count >= n, "{} vs {n}", st2[0].particles.count);
    }

    /// Owner rotation turns the spray with the component (world-space emitter), and a stopped owner
    /// lets the emitter finish.
    #[test]
    fn owner_transform_and_deactivation() {
        let plan = Arc::new(waterfall_splash());
        // Yaw 90°: the cone's +X goes to +Y.
        let q = rotator_quat(0.0, 90.0, 0.0);
        let owner = Owner { rotation: q, ..Default::default() };
        let (mut sim, mut st) = run(&plan, 7, 20, owner);
        let n = st[0].particles.count;
        let vy: f32 = col(&st[0], col::VELOCITY + 1).iter().sum::<f32>() / n as f32;
        let vx: f32 = col(&st[0], col::VELOCITY).iter().sum::<f32>() / n as f32;
        assert!(vy > 50.0 && vx.abs() < vy, "mean v ({vx}, {vy})");
        let ctx = Ctx { owner: Owner { exec_state: exec_state::INACTIVE, ..owner }, ground: None };
        for _ in 0..90 {
            sim.tick(1.0 / 30.0, &ctx, &mut st);
        }
        assert!(sim.complete && st[0].particles.count == 0);
    }

    /// Bursts fire once per loop; a lifetime of 0 lives forever; the floor stops colliding particles.
    #[test]
    fn bursts_and_collision() {
        let lod = Lod {
            enabled: true,
            req: Required { duration: 1.0, loops: 1, ..Default::default() },
            spawn: Spawn { rate: FloatDist::Const(0.0), rate_scale: FloatDist::Const(1.0), burst_scale: FloatDist::Const(1.0), bursts: vec![Burst { count: 10, count_low: -1, time: 0.0 }], process_rate: true },
            modules: vec![
                Module::Lifetime(FloatDist::Const(0.0)),
                Module::Size(VecDist::Const([10.0; 3], 0)),
                Module::Velocity { v: VecDist::Const([0.0, 0.0, -500.0], 0), radial: FloatDist::Const(0.0), world: true, owner_scale: false },
                Module::Collision { damping: VecDist::Const([0.5; 3], 0), max: FloatDist::Const(0.0), kill: false, freeze: true, delay: FloatDist::Const(0.0) },
            ],
            ..Default::default()
        };
        let plan = Arc::new(Plan { emitters: vec![EmitterPlan { name: "Drops".into(), lods: vec![lod] }], ..Default::default() });
        let mut sim = Sim::new(plan.clone(), 3);
        let mut st = states(&plan);
        let ctx = Ctx { owner: Owner { position: [0.0, 0.0, 100.0], ..Default::default() }, ground: Some(Ground { point: [0.0, 0.0, 0.0], normal: [0.0, 0.0, 1.0] }) };
        for _ in 0..60 {
            sim.tick(1.0 / 30.0, &ctx, &mut st);
        }
        assert_eq!(st[0].particles.count, 10, "one burst, lifetime 0 = forever");
        for z in col(&st[0], col::POSITION + 2) {
            assert!(z.abs() < 1.0, "frozen on the floor: z {z}");
        }
    }

    /// `ParticleModuleLocationEmitter`: the receiver's particles spawn on the source's live ones
    /// (world space), and inherit their velocity when asked; with no source particle they stay
    /// where they spawned.
    #[test]
    fn location_emitter_spawns_on_the_source() {
        let burst = |n: i32, time: f32| Spawn { rate: FloatDist::Const(0.0), rate_scale: FloatDist::Const(1.0), burst_scale: FloatDist::Const(1.0), bursts: vec![Burst { count: n, count_low: -1, time }], process_rate: true };
        let src = Lod {
            enabled: true,
            req: Required { duration: 2.0, loops: 1, ..Default::default() },
            spawn: burst(4, 0.0),
            modules: vec![
                Module::Lifetime(FloatDist::Const(0.0)),
                Module::Location { d: VecDist::Const([300.0, 0.0, 0.0], 0) },
                Module::Velocity { v: VecDist::Const([0.0, 0.0, 100.0], 0), radial: FloatDist::Const(0.0), world: true, owner_scale: false },
            ],
            ..Default::default()
        };
        let dst = |inherit_vel: bool| Lod {
            enabled: true,
            req: Required { duration: 2.0, loops: 1, ..Default::default() },
            // Burst times are fractions of the duration: 0.25 × 2 s = 0.5 s.
            spawn: burst(6, 0.25),
            modules: vec![Module::Lifetime(FloatDist::Const(0.0)), Module::LocationEmitter { source: "Src".into(), sequential: true, inherit_vel, vel_scale: 0.5, inherit_rot: false, rot_scale: 1.0 }],
            ..Default::default()
        };
        for inherit in [false, true] {
            let plan = Arc::new(Plan { emitters: vec![EmitterPlan { name: "Src".into(), lods: vec![src.clone()] }, EmitterPlan { name: "Core".into(), lods: vec![dst(inherit)] }], ..Default::default() });
            let mut sim = Sim::new(plan.clone(), 5);
            let mut st = states(&plan);
            let ctx = Ctx { owner: Owner { position: [1000.0, 0.0, 0.0], ..Default::default() }, ground: None };
            for _ in 0..24 {
                sim.tick(1.0 / 30.0, &ctx, &mut st);
            }
            assert_eq!(st[1].particles.count, 6);
            let (xs, zs) = (col(&st[1], col::POSITION), col(&st[1], col::POSITION + 2));
            for i in 0..6 {
                // The source sits 300 cm along X from the owner and rises at 1 m/s.
                assert!((xs[i] - 1300.0).abs() < 1.0, "x {}", xs[i]);
                assert!(zs[i] > 20.0, "spawned on a risen source particle: z {}", zs[i]);
            }
            let vz = col(&st[1], col::VELOCITY + 2)[0];
            assert!(if inherit { (vz - 50.0).abs() < 1.0 } else { vz.abs() < 1e-3 }, "inherit {inherit}: vz {vz}");
        }
        // No source by that name: the particles stay at the owner.
        let plan = Arc::new(Plan { emitters: vec![EmitterPlan { name: "Core".into(), lods: vec![dst(false)] }], ..Default::default() });
        let (_, st) = run(&plan, 9, 24, Owner { position: [1000.0, 0.0, 0.0], ..Default::default() });
        assert!(col(&st[0], col::POSITION).iter().all(|x| (x - 1000.0).abs() < 1.0));
    }

    /// `ParticleModuleTypeDataRibbon` + `SpawnPerUnit` (Imperius' eye ribbons): one particle per
    /// `UnitScalar` cm the source moves (none while it stands still), at most
    /// `MaxParticleInTrailCount` kept (the newest), linked newest first, strip width 2 x Size.X; a
    /// `TrailSource` naming a missing emitter spawns nothing.
    #[test]
    fn ribbon_trail_spawns_per_unit_moved() {
        use super::super::asset::RibbonType;
        let lod = |source: Option<String>| Lod {
            enabled: true,
            req: Required { duration: 0.0, ..Default::default() },
            spawn: Spawn { rate: FloatDist::Const(0.0), rate_scale: FloatDist::Const(1.0), burst_scale: FloatDist::Const(1.0), bursts: vec![], process_rate: true },
            modules: vec![
                Module::Lifetime(FloatDist::Const(5.0)),
                Module::Size(VecDist::Const([4.0; 3], 0)),
                Module::SpawnPerUnit { unit: 10.0, per_unit: FloatDist::Const(1.0), ignore_rate_moving: false, tolerance: 0.1, process_rate: true },
                Module::TrailSource { emitter: source },
            ],
            ribbon: Some(RibbonType { max_in_trail: 12, tiling_distance: 800.0, ..Default::default() }),
            ..Default::default()
        };
        let plan = Arc::new(Plan { emitters: vec![EmitterPlan { name: "Ribbon".into(), lods: vec![lod(None)] }], ..Default::default() });
        let mut sim = Sim::new(plan.clone(), 7);
        let mut st = states(&plan);
        // Standing still: nothing.
        let at = |x: f32| Ctx { owner: Owner { position: [x, 0.0, 100.0], ..Default::default() }, ground: None };
        for _ in 0..5 {
            sim.tick(1.0 / 30.0, &at(0.0), &mut st);
        }
        assert_eq!(st[0].particles.count, 0);
        // 50 cm per tick: 5 per tick, the oldest dropped past 12.
        for k in 1..=2 {
            sim.tick(1.0 / 30.0, &at(50.0 * k as f32), &mut st);
        }
        assert_eq!(st[0].particles.count, 10);
        let xs = col(&st[0], col::POSITION);
        assert!(xs.iter().all(|x| (0.0..=100.0 + 1e-3).contains(x)), "{xs:?}");
        for k in 3..=6 {
            sim.tick(1.0 / 30.0, &at(50.0 * k as f32), &mut st);
        }
        assert_eq!(st[0].particles.count, 12);
        let (link, width) = (col(&st[0], col::RIBBON_LINK), col(&st[0], col::RIBBON_WIDTH));
        assert!(width.iter().all(|w| (w - 8.0).abs() < 1e-4), "{width:?}");
        // Newest has the lowest link order and sits at the source.
        let newest = (0..12).min_by(|&a, &b| link[a].total_cmp(&link[b])).unwrap();
        assert!((col(&st[0], col::POSITION)[newest] - 300.0).abs() < 1e-3);
        // A trail source emitter that does not exist: no source, no particles.
        let plan = Arc::new(Plan { emitters: vec![EmitterPlan { name: "Ribbon".into(), lods: vec![lod(Some("Lead".into()))] }], ..Default::default() });
        let mut sim = Sim::new(plan.clone(), 7);
        let mut st = states(&plan);
        for k in 0..6 {
            sim.tick(1.0 / 30.0, &at(50.0 * k as f32), &mut st);
        }
        assert_eq!(st[0].particles.count, 0);
    }
}
