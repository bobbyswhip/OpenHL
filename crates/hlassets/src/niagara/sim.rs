//! System / emitter / particle simulation on the VectorVM (`super::vm`), the way UE4.27's
//! `FNiagaraSystemSimulation` + `FNiagaraEmitterInstance` drive HL's compiled scripts:
//!
//! 1. the system spawn script (first tick) and update script run on the instance's system
//!    data set (data set 0) with the per-instance parameter data set (data set 1, `Engine.*` /
//!    `User.*` by name);
//! 2. each emitter reads its execution state and spawn infos (`SpawnAttributes`) from the
//!    system data;
//! 3. existing particles run the update script (dead ones are compacted away by
//!    `acquireindex`), then each spawn info runs the spawn script for its new particles.
//!
//! Script parameters are bound **by name** into each script's external store before it runs:
//! the system data set (`<Emitter>.X`, `System.X`), the instance's user parameters (`User.X`),
//! spawn info (`<Emitter>.SpawnInterval` / `InterpSpawnStartDt` / `SpawnGroup`), and `PREV_X`
//! (last frame's value) for interpolated spawning. Values we don't know keep their cooked
//! defaults (e.g. parameter-collection values).
//!
//! GPU emitters (no bytecode) are skipped here; see docs/design/spell-vfx.md.

use std::sync::Arc;

use anyhow::Result;

use super::asset::{DataInterface, DataSetLayout, Emitter, Script, System, VarType};
use super::vm::{self, DataBuffer, DataSetBinding, ExternalFns, IdTable, Program, Rng, Scratch};

/// UE's `ENiagaraExecutionState`.
pub mod exec_state {
    pub const ACTIVE: i32 = 0;
    pub const INACTIVE: i32 = 1;
    pub const INACTIVE_CLEAR: i32 = 2;
    pub const COMPLETE: i32 = 3;
    pub const DISABLED: i32 = 4;
}

/// Byte sizes of the engine parameter blocks at the start of a particle script's constants.
pub const GLOBAL_BLOCK: usize = 32;
pub const SYSTEM_BLOCK: usize = 48;
pub const OWNER_BLOCK: usize = 496;
pub const EMITTER_BLOCK: usize = 32;
pub const ENGINE_BLOCKS: usize = GLOBAL_BLOCK + SYSTEM_BLOCK + OWNER_BLOCK + EMITTER_BLOCK;

/// A script ready to run: program + how its constant table is assembled.
#[derive(Debug)]
pub struct CompiledScript {
    pub script: Script,
    pub program: Program,
    /// `[GSOE][ext]` (particle) or `[G][ext]` (system).
    pub particle: bool,
    pub interpolated: bool,
    /// Byte length of the "current" half of the external store (the whole store unless
    /// interpolated, where `PREV_` copies fill the second half).
    pub ext_cur: usize,
}

impl CompiledScript {
    fn new(script: &Script) -> Result<Option<CompiledScript>> {
        if !script.has_vm() {
            return Ok(None);
        }
        let sig = |i: u8| script.functions.get(i as usize).map(|f| (f.inputs, f.outputs));
        let program = Program::new(&script.bytecode, script.num_temp_registers, &sig)?;
        let particle = script.usage.starts_with("Particle");
        let interpolated = script.usage == "ParticleSpawnScriptInterpolated";
        let ext_cur = if interpolated { script.params.data.len() / 2 } else { script.params.data.len() };
        Ok(Some(CompiledScript { script: script.clone(), program, particle, interpolated, ext_cur }))
    }

    /// Where the literals start in the constant table.
    pub fn literal_base(&self) -> usize {
        match (self.particle, self.interpolated) {
            (true, true) => 2 * ENGINE_BLOCKS + self.script.params.data.len(),
            (true, false) => ENGINE_BLOCKS + self.script.params.data.len(),
            (false, _) => GLOBAL_BLOCK + self.script.params.data.len(),
        }
    }
}

#[derive(Debug)]
pub struct CompiledEmitter {
    pub emitter: Emitter,
    pub spawn: Option<CompiledScript>,
    pub update: Option<CompiledScript>,
    /// System data-set component indices of each spawn info (floats: InterpStartDt,
    /// IntervalDt; ints: Count, SpawnGroup).
    pub spawn_infos: Vec<(Vec<u32>, Vec<u32>)>,
    pub exec_state: Option<u32>,
    /// Particle attribute lookups for renderers.
    pub layout: DataSetLayout,
    /// GPU emitters: HL's compute shader on the CPU (`super::gpu`), once attached.
    pub gpu: Option<Arc<super::gpu::GpuProgram>>,
    /// ...or attached unparsed ([`CompiledSystem::attach_gpu_lazy`]): parsed when it first runs.
    pub gpu_lazy: Option<Arc<super::gpu::LazyProgram>>,
    /// Event handlers resolved to their source emitter and event data set.
    pub events: Vec<CompiledEvent>,
    /// A Cascade emitter (`crate::cascade`): runs on the Cascade simulation, not on scripts.
    pub cascade: bool,
    /// ...with a Collision module (it wants the floor, [`Instance::ground`]).
    pub cascade_collision: bool,
}

/// An emitter's event handler (`FNiagaraEventScriptProperties`), resolved: its compiled event
/// script, the source emitter (index) and which of that emitter's event generators it reads.
#[derive(Debug)]
pub struct CompiledEvent {
    pub script: CompiledScript,
    pub source: usize,
    pub generator: usize,
    pub handler: super::asset::EventHandler,
}

impl CompiledEmitter {
    /// Simulated here: CPU emitters on the VectorVM, GPU emitters on their compute shader.
    /// CPU emitters that sample a skeletal mesh run on the instance's [`Instance::body`] points
    /// (bone / socket queries); GPU ones still need the skinned-mesh buffers HL's shaders read
    /// and are skipped (their zero samples normalise into NaNs).
    /// GPU emitters that sample a skeletal mesh run on a synthetic mesh built from the
    /// instance's body points ([`super::gpu::SkelMesh`]), CPU ones on the points themselves.
    pub fn runnable(&self) -> bool {
        self.emitter.enabled && (self.cascade || self.has_gpu() || (!self.emitter.gpu && self.update.is_some() && self.spawn.is_some()))
    }

    /// A compute shader is attached (parsed or not).
    pub fn has_gpu(&self) -> bool {
        self.gpu.is_some() || self.gpu_lazy.is_some()
    }

    /// The attached program, parsed now if it was attached lazily and this is its first use.
    pub fn gpu_program(&self) -> Option<Arc<super::gpu::GpuProgram>> {
        self.gpu.clone().or_else(|| self.gpu_lazy.as_ref().and_then(|l| l.get()))
    }

    pub fn needs_skeletal_mesh(&self) -> bool {
        let e = &self.emitter;
        [&e.spawn, &e.update, &e.gpu_script].into_iter().flatten().any(|s| s.params.data_interfaces.iter().any(|d| matches!(&**d, super::asset::DataInterface::Other(c) if c.contains("SkeletalMesh"))))
    }

    /// The emitter collides with the scene (`UNiagaraDataInterfaceCollisionQuery`: depth-buffer
    /// collision on the GPU, line traces on the CPU), so it wants an [`Instance::ground`].
    pub fn uses_collision(&self) -> bool {
        if self.cascade_collision {
            return true;
        }
        let e = &self.emitter;
        [&e.spawn, &e.update, &e.gpu_script].into_iter().flatten().any(|s| s.params.data_interfaces.iter().any(|d| matches!(&**d, super::asset::DataInterface::Other(c) if c.contains("CollisionQuery"))))
    }
}

/// A Niagara system compiled for the CPU runtime (shared by all its instances).
#[derive(Debug)]
pub struct CompiledSystem {
    pub system: System,
    pub spawn: Option<CompiledScript>,
    pub update: Option<CompiledScript>,
    pub emitters: Vec<CompiledEmitter>,
    pub sys_exec_state: Option<u32>,
}

impl CompiledSystem {
    pub fn new(system: System) -> Result<CompiledSystem> {
        let spawn = system.spawn.as_ref().map(CompiledScript::new).transpose()?.flatten();
        let update = system.update.as_ref().map(CompiledScript::new).transpose()?.flatten();
        let mut emitters = vec![];
        for e in &system.emitters {
            let spawn_infos = e
                .spawn_attributes
                .iter()
                .filter_map(|n| system.layout.find(n))
                .map(|v| (v.floats.clone(), v.ints.clone()))
                .collect();
            let exec_state = system.layout.find(&format!("{}.ExecutionState", e.name)).and_then(|v| v.ints.first().copied());
            let (spawn, update) = if e.gpu {
                (None, None)
            } else {
                (e.spawn.as_ref().map(CompiledScript::new).transpose()?.flatten(), e.update.as_ref().map(CompiledScript::new).transpose()?.flatten())
            };
            let cascade_plan = system.cascade.as_ref().and_then(|c| c.emitters.get(emitters.len()));
            emitters.push(CompiledEmitter {
                emitter: e.clone(),
                spawn,
                update,
                spawn_infos,
                exec_state,
                layout: e.layout.clone(),
                gpu: None,
                gpu_lazy: None,
                events: vec![],
                cascade: system.cascade.is_some(),
                cascade_collision: cascade_plan.is_some_and(|c| c.collides()),
            });
        }
        // Event handlers -> (source emitter, generator). HL's location-event ribbons (Expelliarmus'
        // trails, Levioso's impact, Incendio's blast, the fizzles) spawn only through these.
        for i in 0..emitters.len() {
            let e = &system.emitters[i];
            if e.gpu {
                continue;
            }
            for h in &e.event_handlers {
                let Some(sc) = h.script.as_ref().map(CompiledScript::new).transpose()?.flatten() else { continue };
                let source = system.emitters.iter().position(|s| s.handle_id == h.source_emitter).unwrap_or(i);
                let Some(generator) = system.emitters[source].event_generators.iter().position(|g| g.id == h.source_event) else { continue };
                emitters[i].events.push(CompiledEvent { script: sc, source, generator, handler: h.clone() });
            }
        }
        let sys_exec_state = system.layout.find("System.ExecutionState").and_then(|v| v.ints.first().copied());
        Ok(CompiledSystem { system, spawn, update, emitters, sys_exec_state })
    }

    /// Attaches built GPU programs (`super::gpu::build_programs`) to their emitters.
    pub fn attach_gpu(&mut self, programs: impl IntoIterator<Item = (usize, Arc<super::gpu::GpuProgram>)>) {
        for (i, p) in programs {
            if let Some(e) = self.emitters.get_mut(i) {
                e.gpu = Some(p);
            }
        }
    }

    /// [`Self::attach_gpu`] with programs parsed on first use (`super::gpu::build_programs_lazy`).
    pub fn attach_gpu_lazy(&mut self, programs: impl IntoIterator<Item = (usize, Arc<super::gpu::LazyProgram>)>) {
        for (i, p) in programs {
            if let Some(e) = self.emitters.get_mut(i) {
                e.gpu_lazy = Some(p);
            }
        }
    }

    /// GPU emitters needing a compute shader: (emitter index, its GPU compute script).
    pub fn gpu_scripts(&self) -> Vec<(usize, Script)> {
        self.emitters.iter().enumerate().filter(|(_, e)| e.emitter.gpu && e.emitter.enabled).filter_map(|(i, e)| e.emitter.gpu_script.clone().map(|s| (i, s))).collect()
    }
}

/// Dedicated simulation threads for live effects (never the frame's own task pools, which world
/// streaming can keep busy for seconds): `OPENHL_SPELLVFX_THREADS`, default a quarter of the
/// cores (2..=6).
pub fn pool() -> &'static rayon::ThreadPool {
    static POOL: std::sync::OnceLock<rayon::ThreadPool> = std::sync::OnceLock::new();
    POOL.get_or_init(|| {
        let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
        let n = std::env::var("OPENHL_SPELLVFX_THREADS").ok().and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or((cores / 4).clamp(2, 6)).clamp(1, 32);
        rayon::ThreadPoolBuilder::new().num_threads(n).thread_name(|i| format!("niagara-sim-{i}")).build().unwrap_or_else(|_| rayon::ThreadPoolBuilder::new().num_threads(1).build().expect("one thread"))
    })
}

/// What the world tells an instance each tick.
#[derive(Clone, Copy, Debug)]
pub struct Owner {
    /// UE space (cm, Z-up): the component's world transform.
    pub position: [f32; 3],
    pub rotation: [f32; 4],
    pub scale: [f32; 3],
    pub velocity: [f32; 3],
    /// Requested state: `exec_state::ACTIVE`, or `INACTIVE` to let it finish.
    pub exec_state: i32,
    pub lod_distance: f32,
}

impl Default for Owner {
    fn default() -> Self {
        Owner { position: [0.0; 3], rotation: [0.0, 0.0, 0.0, 1.0], scale: [1.0; 3], velocity: [0.0; 3], exec_state: exec_state::ACTIVE, lod_distance: 1000.0 }
    }
}

/// Camera (UE space) for the camera data interface.
#[derive(Clone, Copy, Debug, Default)]
pub struct Camera {
    pub position: [f32; 3],
    pub forward: [f32; 3],
    pub up: [f32; 3],
    pub right: [f32; 3],
    /// Vertical field of view (radians), aspect (w/h), viewport size (px).
    pub fov_y: f32,
    pub aspect: f32,
    pub size: [f32; 2],
}

/// The floor under an effect (UE world cm): a point on it and its unit normal (facing the
/// side the effect is on). HL's collision modules collide with the scene: GPU emitters through
/// the depth buffer and GBuffer normal (`UNiagaraDataInterfaceCollisionQuery`'s
/// `PerformQuery` / `QuerySceneDepth`), CPU emitters through physics line traces
/// (`PerformCollisionQuery{Sync,Async}CPU`). We have no scene textures for spell effects, so
/// the caller hands in this plane (one physics ray down at the effect) and both paths see it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ground {
    pub point: [f32; 3],
    pub normal: [f32; 3],
}

impl Ground {
    /// Signed distance of `p` above the plane.
    pub fn height(&self, p: [f32; 3]) -> f32 {
        (0..3).map(|k| (p[k] - self.point[k]) * self.normal[k]).sum()
    }

    /// Where the segment `a` → `b` crosses the plane from its front side (a line trace that
    /// starts above the floor and ends on or below it).
    pub fn trace(&self, a: [f32; 3], b: [f32; 3]) -> Option<[f32; 3]> {
        let (ha, hb) = (self.height(a), self.height(b));
        // Impacts sit on the surface, so spawn jitter starts some particles a hair below it:
        // within `SURFACE_SKIN` they still land on it (before, they fell forever).
        let skin = if world_collision_enabled() { SURFACE_SKIN } else { 0.0 };
        if !(ha >= -skin && hb <= 0.0 && ha > hb) {
            return None;
        }
        let t = (ha / (ha - hb)).max(0.0);
        Some([a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t])
    }

    /// The plane as the scene textures a GPU emitter samples (`gpu::SceneGround`), seen from
    /// `c` with the projection of [`Instance::view_block`]: device Z per screen UV on a
    /// `SCENE_GRID`² grid, and the encoded GBuffer normal.
    pub fn scene(&self, c: &Camera) -> super::gpu::SceneGround {
        self.scene_sized(c, SCENE_GRID)
    }

    /// [`Ground::scene`] on a `g`² grid.
    pub fn scene_sized(&self, c: &Camera, g: usize) -> super::gpu::SceneGround {
        let n = self.normal;
        let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let (ty, near) = ((c.fov_y.max(0.1) * 0.5).tan(), VIEW_NEAR);
        let tx = ty * c.aspect.max(0.1);
        // View depth t along D = forward + right·sx·tx + up·sy·ty meets the plane where
        // n·(cam + t·D) = n·point; device Z = near / t, affine in (sx, sy).
        let den = dot(n, self.point) - dot(n, c.position);
        let (nf, nr, nu) = (dot(n, c.forward), dot(n, c.right) * tx, dot(n, c.up) * ty);
        let k = if den.abs() > 1e-3 { near / den } else { 0.0 };
        let texels: Vec<[f32; 4]> = (0..g * g)
            .map(|i| {
                let (u, v) = (((i % g) as f32 + 0.5) / g as f32, ((i / g) as f32 + 0.5) / g as f32);
                // ScreenUV = ScreenPos × (0.5, −0.5) + 0.5 (the view block's ScreenPositionScaleBias).
                let (sx, sy) = (2.0 * u - 1.0, 1.0 - 2.0 * v);
                let z = k * (nf + nr * sx + nu * sy);
                [z, z, z, 1.0]
            })
            .collect();
        super::gpu::SceneGround {
            depth: crate::dxvm::Tex { w: g as u32, h: g as u32, d: 1, texels: Arc::new(texels), wrap: [false; 3] },
            normal: [n[0] * 0.5 + 0.5, n[1] * 0.5 + 0.5, n[2] * 0.5 + 0.5, 1.0],
            normal_tex: None,
        }
    }
}

/// What a collision query hit (UE world cm): the point, the surface normal (facing the side the
/// segment came from) and its physical material's friction / restitution.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SceneHit {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub friction: f32,
    pub restitution: f32,
}

impl SceneHit {
    /// UE's default physical material (friction 0.7, restitution 0.3).
    pub fn new(position: [f32; 3], normal: [f32; 3]) -> SceneHit {
        SceneHit { position, normal, friction: 0.7, restitution: 0.3 }
    }
}

/// The world HL's collision modules collide with, beyond [`Instance::ground`]: walls, props,
/// bodies. CPU emitters' collision traces (`PerformCollisionQuery{Sync,Async}CPU`) call it per
/// particle; GPU emitters' depth-buffer collisions see it as the scene depth / GBuffer normal,
/// built by tracing camera rays around the effect ([`scene_view`]). It runs on the simulation
/// threads, so the client hands in a snapshot of the colliders near the effect (see
/// docs/properties/env-escapes.md, "Spell VFX simulation runtime"), never a live physics world.
pub trait SceneQuery: Send + Sync {
    /// The first surface the segment `a` → `b` (UE world cm) enters, if any.
    fn trace(&self, a: [f32; 3], b: [f32; 3]) -> Option<SceneHit>;
}

impl SceneQuery for Ground {
    fn trace(&self, a: [f32; 3], b: [f32; 3]) -> Option<SceneHit> {
        Ground::trace(self, a, b).map(|p| SceneHit::new(p, self.normal))
    }
}

/// An oriented box (UE world cm): centre, unit axes, half extents along them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SceneBox {
    pub center: [f32; 3],
    pub axes: [[f32; 3]; 3],
    pub half: [f32; 3],
}

/// The world object an effect burns on, as HL's prop fire sees it (spellpass fixes 2026-10-28):
/// `VFX_NS_FireProp_Flames` projects box samples to the screen, reads the scene depth / GBuffer
/// normal there and keeps a flame only where the custom stencil is the burning object's
/// (`User.StencilValue`). Its GPU scene reads see `shape` alone (traced over `radius` cm around
/// `center`, UE world cm): pixels off the object have no surface, so samples there fail the
/// shader's burn-ring distance test as off-stencil pixels fail HL's. Without it they saw one
/// camera-facing plane through the owner and the flames filled a flat sheet.
#[derive(Clone)]
pub struct SurfaceObject {
    pub shape: Arc<dyn SceneQuery>,
    pub center: [f32; 3],
    pub radius: f32,
}

/// A ready-made [`SceneQuery`] over simple shapes (UE world cm): planes, spheres, oriented boxes
/// (e.g. a body as a box or a few spheres, a crate, a wall).
#[derive(Clone, Debug, Default)]
pub struct SceneShapes {
    pub planes: Vec<Ground>,
    pub spheres: Vec<([f32; 3], f32)>,
    pub boxes: Vec<SceneBox>,
}

fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

impl SceneQuery for SceneShapes {
    fn trace(&self, a: [f32; 3], b: [f32; 3]) -> Option<SceneHit> {
        let d = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let at = |t: f32| [a[0] + d[0] * t, a[1] + d[1] * t, a[2] + d[2] * t];
        let mut best: Option<(f32, SceneHit)> = None;
        let mut keep = |t: f32, h: SceneHit| {
            if (0.0..=1.0).contains(&t) && best.is_none_or(|(bt, _)| t < bt) {
                best = Some((t, h));
            }
        };
        for p in &self.planes {
            if let Some(h) = SceneQuery::trace(p, a, b) {
                let l = dot3(d, d).max(1e-12);
                keep(dot3([h.position[0] - a[0], h.position[1] - a[1], h.position[2] - a[2]], d) / l, h);
            }
        }
        for &(c, r) in &self.spheres {
            // |a + t d - c|² = r², entering root only (a outside).
            let m = [a[0] - c[0], a[1] - c[1], a[2] - c[2]];
            let (qa, qb, qc) = (dot3(d, d), 2.0 * dot3(m, d), dot3(m, m) - r * r);
            if qc < 0.0 || qa < 1e-12 {
                continue;
            }
            let disc = qb * qb - 4.0 * qa * qc;
            if disc < 0.0 {
                continue;
            }
            let t = (-qb - disc.sqrt()) / (2.0 * qa);
            let p = at(t);
            let n = [(p[0] - c[0]) / r, (p[1] - c[1]) / r, (p[2] - c[2]) / r];
            keep(t, SceneHit::new(p, n));
        }
        for bx in &self.boxes {
            // Slabs in the box's frame; the entering face's normal.
            let m = [a[0] - bx.center[0], a[1] - bx.center[1], a[2] - bx.center[2]];
            let (mut t0, mut t1, mut face) = (f32::NEG_INFINITY, f32::INFINITY, None);
            let mut inside = true;
            let mut ok = true;
            for k in 0..3 {
                let (o, v, h) = (dot3(m, bx.axes[k]), dot3(d, bx.axes[k]), bx.half[k]);
                if o.abs() > h {
                    inside = false;
                }
                if v.abs() < 1e-9 {
                    if o.abs() > h {
                        ok = false;
                        break;
                    }
                    continue;
                }
                let (mut ta, mut tb) = ((-h - o) / v, (h - o) / v);
                let mut sign = -1.0;
                if ta > tb {
                    std::mem::swap(&mut ta, &mut tb);
                    sign = 1.0;
                }
                if ta > t0 {
                    t0 = ta;
                    face = Some((k, sign));
                }
                t1 = t1.min(tb);
            }
            if !ok || inside || t0 > t1 {
                continue;
            }
            let Some((k, sign)) = face else { continue };
            let n = bx.axes[k].map(|x| x * sign);
            keep(t0, SceneHit::new(at(t0), n));
        }
        best.map(|(_, h)| h)
    }
}

/// `OPENHL_NIAGARA_WORLD_COLLISION=0`: collisions see only [`Instance::ground`] (the floor
/// plane), never [`Instance::world`] (before 2026-10-28).
pub fn world_collision_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_NIAGARA_WORLD_COLLISION").is_ok_and(|v| v.trim() == "0"))
}

/// Most [`SceneQuery::trace`] calls per script run (CPU) or per scene view (GPU):
/// `OPENHL_NIAGARA_COLLISION_RAYS`, default 256. Past it, only the floor plane answers.
pub fn collision_rays() -> usize {
    static V: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_NIAGARA_COLLISION_RAYS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(256).clamp(16, 65536))
}

/// The nearer hit of the floor plane and the world (`world` only while `budget` lasts).
fn trace_scene(ground: Option<Ground>, world: Option<&dyn SceneQuery>, budget: &mut usize, a: [f32; 3], b: [f32; 3]) -> Option<SceneHit> {
    let g = ground.and_then(|g| SceneQuery::trace(&g, a, b));
    let w = match world {
        Some(w) if *budget > 0 => {
            *budget -= 1;
            w.trace(a, b)
        }
        _ => None,
    };
    let d = |h: &SceneHit| (0..3).map(|k| (h.position[k] - a[k]).powi(2)).sum::<f32>();
    match (g, w) {
        (Some(g), Some(w)) => Some(if d(&w) < d(&g) { w } else { g }),
        (g, w) => g.or(w),
    }
}

/// Half-size (cm) of the region around the owner whose scene the GPU view traces.
const SCENE_RADIUS: f32 = 600.0;

/// The scene textures a GPU emitter samples (`gpu::SceneGround`) for the floor plane plus the
/// world: screen cells whose rays can reach the region around `owner` are traced from the camera
/// (at most `cap` rays; the grid is sized to fit); other cells see the floor plane only.
pub fn scene_view(ground: Option<Ground>, world: &dyn SceneQuery, c: &Camera, owner: [f32; 3], cap: usize) -> super::gpu::SceneGround {
    scene_view_in(ground, world, c, owner, SCENE_RADIUS, cap)
}

/// [`scene_view`] over the region `radius` cm around `owner` (a burning object's own size,
/// [`SurfaceObject`], instead of the spell effects' 6 m).
pub fn scene_view_in(ground: Option<Ground>, world: &dyn SceneQuery, c: &Camera, owner: [f32; 3], radius: f32, cap: usize) -> super::gpu::SceneGround {
    let radius = radius.max(1.0);
    let (ty, near) = ((c.fov_y.max(0.1) * 0.5).tan(), VIEW_NEAR);
    let tx = ty * c.aspect.max(0.1);
    // The region's screen window (UV), from its 8 corners in front of the camera.
    let (mut u0, mut u1, mut v0, mut v1) = (1.0f32, 0.0f32, 1.0f32, 0.0f32);
    let mut any_behind = false;
    for k in 0..8 {
        let p = [owner[0] + if k & 1 == 0 { -radius } else { radius }, owner[1] + if k & 2 == 0 { -radius } else { radius }, owner[2] + if k & 4 == 0 { -radius } else { radius }];
        let r = [p[0] - c.position[0], p[1] - c.position[1], p[2] - c.position[2]];
        let z = dot3(r, c.forward);
        if z <= near {
            any_behind = true;
            continue;
        }
        let (sx, sy) = (dot3(r, c.right) / (z * tx), dot3(r, c.up) / (z * ty));
        let (u, v) = (sx * 0.5 + 0.5, 0.5 - sy * 0.5);
        u0 = u0.min(u);
        u1 = u1.max(u);
        v0 = v0.min(v);
        v1 = v1.max(v);
    }
    if any_behind {
        (u0, u1, v0, v1) = (0.0, 1.0, 0.0, 1.0);
    }
    let (u0, u1, v0, v1) = (u0.clamp(0.0, 1.0), u1.clamp(0.0, 1.0), v0.clamp(0.0, 1.0), v1.clamp(0.0, 1.0));
    let area = ((u1 - u0) * (v1 - v0)).max(1e-4);
    let g = ((cap as f32 / area).sqrt().floor() as usize).clamp(8, 128);
    let base = ground.map(|gr| gr.scene_sized(c, g));
    let far = (0..3).map(|k| (owner[k] - c.position[k]).powi(2)).sum::<f32>().sqrt() + 2.0 * radius;
    let gn = ground.map_or([0.0, 0.0, 1.0], |gr| gr.normal);
    let enc = |n: [f32; 3]| [n[0] * 0.5 + 0.5, n[1] * 0.5 + 0.5, n[2] * 0.5 + 0.5, 1.0];
    let mut depth: Vec<[f32; 4]> = base.as_ref().map_or_else(|| vec![[0.0; 4]; g * g], |b| b.depth.texels.to_vec());
    let mut normals = vec![enc(gn); g * g];
    let mut budget = cap;
    for i in 0..g * g {
        let (u, v) = (((i % g) as f32 + 0.5) / g as f32, ((i / g) as f32 + 0.5) / g as f32);
        if u < u0 || u > u1 || v < v0 || v > v1 || budget == 0 {
            continue;
        }
        budget -= 1;
        let (sx, sy) = (2.0 * u - 1.0, 1.0 - 2.0 * v);
        let dir = [0, 1, 2].map(|k| c.forward[k] + c.right[k] * sx * tx + c.up[k] * sy * ty);
        let end = [0, 1, 2].map(|k| c.position[k] + dir[k] * far);
        let mut wb = 1;
        if let Some(h) = trace_scene(ground, Some(world), &mut wb, c.position, end) {
            let z = dot3([h.position[0] - c.position[0], h.position[1] - c.position[1], h.position[2] - c.position[2]], c.forward);
            if z > near {
                let dz = near / z;
                depth[i] = [dz, dz, dz, 1.0];
                normals[i] = enc(h.normal);
            }
        }
    }
    let tex = |t: Vec<[f32; 4]>| crate::dxvm::Tex { w: g as u32, h: g as u32, d: 1, texels: Arc::new(t), wrap: [false; 3] };
    super::gpu::SceneGround { depth: tex(depth), normal: enc(gn), normal_tex: Some(tex(normals)) }
}

/// How far behind the floor plane a trace may start and still hit it (cm).
const SURFACE_SKIN: f32 = 5.0;

/// Side of the screen-space depth grid [`Ground::scene`] builds.
const SCENE_GRID: usize = 32;
/// The view block's near plane (cm).
const VIEW_NEAR: f32 = 10.0;

/// CPU collision traces (`PerformCollisionQueryAsyncCPU`), double-buffered as UE's
/// `FNiagaraDICollisionQueryBatch`: a query submitted this tick gets an ID and its result is
/// read back with that ID on the next tick.
#[derive(Default)]
struct Traces {
    prev: Vec<Option<SceneHit>>,
    cur: Vec<Option<SceneHit>>,
}

#[derive(Default)]
pub struct EmitterState {
    /// GPU emitters: their particle data in the shader's component-major buffers.
    pub gpu: super::gpu::GpuState,
    /// The GPU shader failed once (unsupported op / binding): the emitter stays off.
    pub gpu_failed: bool,
    /// Why ([`Instance::run_gpu`]'s error), for the coverage probe.
    pub gpu_error: Option<String>,
    /// Current particles.
    pub particles: DataBuffer,
    spare: DataBuffer,
    ids: IdTable,
    pub total_spawned: i32,
    pub age: f32,
    pub state: i32,
    /// HL's scalability at the chosen quality level (`super::scalability`): the spawn-count
    /// scale (`Engine.<Emitter>.SpawnCountScale`) and whether the emitter runs at all.
    pub spawn_count_scale: f32,
    pub disabled: bool,
    random_seed: i32,
    /// HL's `bDeterminism`: `random_seed` is the emitter's own `RandomSeed` and its VM random
    /// stream restarts from it every run ([`Instance::det_rng`]).
    deterministic: bool,
    /// Last frame's external stores of the spawn script (for `PREV_` / interpolation).
    prev_ext: Vec<u8>,
    prev_engine: Vec<u8>,
    /// GPU emitters: last tick's engine blocks and external cbuffer, bound as the shader's
    /// previous-frame buffers (`PREV_` / interpolated spawn; [`prev_frame_enabled`]).
    gpu_prev_blocks: Vec<u8>,
    gpu_prev_ext: Vec<u8>,
    /// The events this emitter's scripts wrote on its last tick, one buffer per generator.
    pub events: Vec<DataBuffer>,
}

/// A body's points and the synthetic mesh built from them.
type BodyMesh = (Arc<Vec<[f32; 3]>>, Arc<super::gpu::SkelMesh>);

/// One live system instance.
pub struct Instance {
    pub sys: Arc<CompiledSystem>,
    pub owner: Owner,
    pub camera: Camera,
    /// GPU emitters that sample the scene (depth / GBuffer / stencil: HL's prop fires'
    /// `MoveToDepth_CullUnneeded`, depth collisions) see a flat surface through the owner instead
    /// of empty sky. On for effects attached to a world object; off for spells (their sparks
    /// would otherwise collide with that imaginary surface).
    pub surface_at_owner: bool,
    /// The floor under the effect (see [`Ground`]): what HL's depth-buffer collisions and CPU
    /// collision traces hit. `None`: nothing to collide with (sparks fall forever).
    pub ground: Option<Ground>,
    /// The world around the effect (walls, props, bodies) its collisions also see; the client's
    /// snapshot ([`SceneQuery`]). `None`: the floor plane only.
    pub world: Option<Arc<dyn SceneQuery>>,
    /// With [`Instance::surface_at_owner`]: the object the effect stands on ([`SurfaceObject`]);
    /// its GPU scene reads see that object alone instead of the flat surface through the owner.
    pub surface: Option<SurfaceObject>,
    traces: Traces,
    /// This tick's [`Ground::scene`], built on the first GPU emitter that reads the scene.
    scene: Option<Arc<super::gpu::SceneGround>>,
    /// The "skeletal mesh" HL's spawn-on-body modules sample: points in the owner's local space
    /// (UE cm, before the owner's scale), e.g. a burning object's mesh vertices or a body's
    /// bones. Empty: a human-sized capsule (feet at the owner, 1.7 m tall).
    pub body: Arc<Vec<[f32; 3]>>,
    /// Stream C: the real surface over [`Instance::body`] (normals + triangles of the character's
    /// own skinned mesh), set with it; `None` or not fitting: the synthetic strung mesh.
    pub body_topo: Option<Arc<super::gpu::BodyTopo>>,
    /// The GPU skeletal-mesh DIs' synthetic mesh, built from [`Instance::body`] (keyed by it).
    skel_mesh: Option<BodyMesh>,
    /// Last tick's owner transform (the mesh DIs' previous-frame transform).
    prev_l2w: Option<[f32; 16]>,
    sys_data: DataBuffer,
    pub emitters: Vec<EmitterState>,
    /// User parameters (`User.*`): the system defaults, then the component's overrides.
    pub user: Vec<u8>,
    pub age: f32,
    pub tick_count: i32,
    pub time: f32,
    pub complete: bool,
    rng: Rng,
    scratch: Scratch,
    spawned: bool,
    /// A Cascade system's simulation (`crate::cascade::sim`), which [`Instance::tick`] runs
    /// instead of the scripts; it writes [`Instance::emitters`]' particle rows.
    cascade: Option<Box<crate::cascade::sim::Sim>>,
}

/// `OPENHL_NIAGARA_PREV_FRAME=0`: GPU emitters see this tick's parameters as their previous
/// frame's too, and CPU `PREV_` copies are taken at each spawn (before 2026-10-28).
pub fn prev_frame_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_NIAGARA_PREV_FRAME").is_ok_and(|v| v.trim() == "0"))
}

/// `OPENHL_NIAGARA_SUBSTEP=0`: a step longer than [`max_step`] runs as one tick clamped to it
/// (the rest of the time is dropped), as before 2026-10-28.
pub fn substeps_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_NIAGARA_SUBSTEP").is_ok_and(|v| v.trim() == "0"))
}

/// Longest single tick (s): `OPENHL_NIAGARA_MAX_STEP`, default 0.1 (UE's own clamp), 1/240..0.25.
pub fn max_step() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_NIAGARA_MAX_STEP").ok().and_then(|v| v.trim().parse::<f32>().ok()).unwrap_or(0.1).clamp(1.0 / 240.0, 0.25))
}

/// `OPENHL_NIAGARA_SKEL_FIX=0`: CPU skeletal-mesh bone reads take input 0 (the DI handle) as the
/// bone, the local-space variants answer in world space and unseeded random picks repeat per
/// lane (before 2026-10-28).
pub fn skel_fix_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_NIAGARA_SKEL_FIX").is_ok_and(|v| v.trim() == "0"))
}

thread_local! {
    static CALL_SALT: std::cell::Cell<u32> = const { std::cell::Cell::new(0x1234_5678) };
}

/// `OPENHL_NIAGARA_PARTICLE_READ=0`: particle reads (`UNiagaraDataInterfaceParticleRead`)
/// answer zeros, as before 2026-10-28.
pub fn particle_read_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_NIAGARA_PARTICLE_READ").is_ok_and(|v| v.trim() == "0"))
}

/// `OPENHL_NIAGARA_DETERMINISM=0`: emitters HL marks `bDeterminism` get a random seed like the
/// rest (before 2026-10-28).
pub fn determinism_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_NIAGARA_DETERMINISM").is_ok_and(|v| v.trim() == "0"))
}

/// `OPENHL_NIAGARA_TRACE_LOG=1` (dev): every CPU collision trace to stderr.
fn trace_log() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("OPENHL_NIAGARA_TRACE_LOG").is_ok_and(|v| v.trim() == "1"))
}

/// At most this many sub-steps per step (longer gaps still lose the remainder).
const MAX_SUBSTEPS: usize = 8;

fn put(buf: &mut [u8], off: usize, v: &[u8]) {
    if off + v.len() <= buf.len() {
        buf[off..off + v.len()].copy_from_slice(v);
    }
}
fn put_f(buf: &mut [u8], off: usize, v: f32) {
    put(buf, off, &v.to_le_bytes());
}
fn put_i(buf: &mut [u8], off: usize, v: i32) {
    put(buf, off, &v.to_le_bytes());
}

/// Row-major 4×4 (UE `FMatrix`, row vectors) from rotation/scale/translation.
fn matrix(rot: [f32; 4], scale: [f32; 3], pos: [f32; 3]) -> [f32; 16] {
    let [x, y, z, w] = rot;
    let (xx, yy, zz) = (x * x, y * y, z * z);
    let (xy, xz, yz) = (x * y, x * z, y * z);
    let (wx, wy, wz) = (w * x, w * y, w * z);
    // UE FQuat::ToMatrix: rows are the rotated X/Y/Z axes.
    let r = [
        [1.0 - 2.0 * (yy + zz), 2.0 * (xy + wz), 2.0 * (xz - wy)],
        [2.0 * (xy - wz), 1.0 - 2.0 * (xx + zz), 2.0 * (yz + wx)],
        [2.0 * (xz + wy), 2.0 * (yz - wx), 1.0 - 2.0 * (xx + yy)],
    ];
    let mut m = [0f32; 16];
    for i in 0..3 {
        for j in 0..3 {
            m[i * 4 + j] = r[i][j] * scale[i];
        }
    }
    m[12] = pos[0];
    m[13] = pos[1];
    m[14] = pos[2];
    m[15] = 1.0;
    m
}

fn transpose(m: &[f32; 16]) -> [f32; 16] {
    let mut t = [0f32; 16];
    for i in 0..4 {
        for j in 0..4 {
            t[i * 4 + j] = m[j * 4 + i];
        }
    }
    t
}

/// Inverse of an affine row-vector matrix (rotation·scale + translation).
fn inverse_affine(m: &[f32; 16]) -> [f32; 16] {
    let a = [[m[0], m[1], m[2]], [m[4], m[5], m[6]], [m[8], m[9], m[10]]];
    let det = a[0][0] * (a[1][1] * a[2][2] - a[1][2] * a[2][1]) - a[0][1] * (a[1][0] * a[2][2] - a[1][2] * a[2][0]) + a[0][2] * (a[1][0] * a[2][1] - a[1][1] * a[2][0]);
    let inv_det = if det.abs() > 1e-12 { 1.0 / det } else { 0.0 };
    let mut inv = [[0f32; 3]; 3];
    inv[0][0] = (a[1][1] * a[2][2] - a[1][2] * a[2][1]) * inv_det;
    inv[0][1] = (a[0][2] * a[2][1] - a[0][1] * a[2][2]) * inv_det;
    inv[0][2] = (a[0][1] * a[1][2] - a[0][2] * a[1][1]) * inv_det;
    inv[1][0] = (a[1][2] * a[2][0] - a[1][0] * a[2][2]) * inv_det;
    inv[1][1] = (a[0][0] * a[2][2] - a[0][2] * a[2][0]) * inv_det;
    inv[1][2] = (a[0][2] * a[1][0] - a[0][0] * a[1][2]) * inv_det;
    inv[2][0] = (a[1][0] * a[2][1] - a[1][1] * a[2][0]) * inv_det;
    inv[2][1] = (a[0][1] * a[2][0] - a[0][0] * a[2][1]) * inv_det;
    inv[2][2] = (a[0][0] * a[1][1] - a[0][1] * a[1][0]) * inv_det;
    let t = [m[12], m[13], m[14]];
    let mut out = [0f32; 16];
    for i in 0..3 {
        for j in 0..3 {
            out[i * 4 + j] = inv[i][j];
        }
    }
    for j in 0..3 {
        out[12 + j] = -(t[0] * inv[0][j] + t[1] * inv[1][j] + t[2] * inv[2][j]);
    }
    out[15] = 1.0;
    out
}

/// Row-vector matrix product `a * b` (UE convention: `v * a * b`).
fn mat_mul(a: &[f32; 16], b: &[f32; 16]) -> [f32; 16] {
    let mut o = [0f32; 16];
    for i in 0..4 {
        for j in 0..4 {
            o[i * 4 + j] = (0..4).map(|k| a[i * 4 + k] * b[k * 4 + j]).sum();
        }
    }
    o
}

/// General 4×4 inverse (cofactors); singular → zeros.
fn mat_inverse(m: &[f32; 16]) -> [f32; 16] {
    let m: [f64; 16] = m.map(|x| x as f64);
    let mut inv = [0f64; 16];
    inv[0] = m[5] * m[10] * m[15] - m[5] * m[11] * m[14] - m[9] * m[6] * m[15] + m[9] * m[7] * m[14] + m[13] * m[6] * m[11] - m[13] * m[7] * m[10];
    inv[4] = -m[4] * m[10] * m[15] + m[4] * m[11] * m[14] + m[8] * m[6] * m[15] - m[8] * m[7] * m[14] - m[12] * m[6] * m[11] + m[12] * m[7] * m[10];
    inv[8] = m[4] * m[9] * m[15] - m[4] * m[11] * m[13] - m[8] * m[5] * m[15] + m[8] * m[7] * m[13] + m[12] * m[5] * m[11] - m[12] * m[7] * m[9];
    inv[12] = -m[4] * m[9] * m[14] + m[4] * m[10] * m[13] + m[8] * m[5] * m[14] - m[8] * m[6] * m[13] - m[12] * m[5] * m[10] + m[12] * m[6] * m[9];
    inv[1] = -m[1] * m[10] * m[15] + m[1] * m[11] * m[14] + m[9] * m[2] * m[15] - m[9] * m[3] * m[14] - m[13] * m[2] * m[11] + m[13] * m[3] * m[10];
    inv[5] = m[0] * m[10] * m[15] - m[0] * m[11] * m[14] - m[8] * m[2] * m[15] + m[8] * m[3] * m[14] + m[12] * m[2] * m[11] - m[12] * m[3] * m[10];
    inv[9] = -m[0] * m[9] * m[15] + m[0] * m[11] * m[13] + m[8] * m[1] * m[15] - m[8] * m[3] * m[13] - m[12] * m[1] * m[11] + m[12] * m[3] * m[9];
    inv[13] = m[0] * m[9] * m[14] - m[0] * m[10] * m[13] - m[8] * m[1] * m[14] + m[8] * m[2] * m[13] + m[12] * m[1] * m[10] - m[12] * m[2] * m[9];
    inv[2] = m[1] * m[6] * m[15] - m[1] * m[7] * m[14] - m[5] * m[2] * m[15] + m[5] * m[3] * m[14] + m[13] * m[2] * m[7] - m[13] * m[3] * m[6];
    inv[6] = -m[0] * m[6] * m[15] + m[0] * m[7] * m[14] + m[4] * m[2] * m[15] - m[4] * m[3] * m[14] - m[12] * m[2] * m[7] + m[12] * m[3] * m[6];
    inv[10] = m[0] * m[5] * m[15] - m[0] * m[7] * m[13] - m[4] * m[1] * m[15] + m[4] * m[3] * m[13] + m[12] * m[1] * m[7] - m[12] * m[3] * m[5];
    inv[14] = -m[0] * m[5] * m[14] + m[0] * m[6] * m[13] + m[4] * m[1] * m[14] - m[4] * m[2] * m[13] - m[12] * m[1] * m[6] + m[12] * m[2] * m[5];
    inv[3] = -m[1] * m[6] * m[11] + m[1] * m[7] * m[10] + m[5] * m[2] * m[11] - m[5] * m[3] * m[10] - m[9] * m[2] * m[7] + m[9] * m[3] * m[6];
    inv[7] = m[0] * m[6] * m[11] - m[0] * m[7] * m[10] - m[4] * m[2] * m[11] + m[4] * m[3] * m[10] + m[8] * m[2] * m[7] - m[8] * m[3] * m[6];
    inv[11] = -m[0] * m[5] * m[11] + m[0] * m[7] * m[9] + m[4] * m[1] * m[11] - m[4] * m[3] * m[9] - m[8] * m[1] * m[7] + m[8] * m[3] * m[5];
    inv[15] = m[0] * m[5] * m[10] - m[0] * m[6] * m[9] - m[4] * m[1] * m[10] + m[4] * m[2] * m[9] + m[8] * m[1] * m[6] - m[8] * m[2] * m[5];
    let det = m[0] * inv[0] + m[1] * inv[4] + m[2] * inv[8] + m[3] * inv[12];
    if det.abs() < 1e-20 {
        return [0.0; 16];
    }
    inv.map(|x| (x / det) as f32)
}

fn put_m(buf: &mut [u8], off: usize, m: &[f32; 16]) {
    for (k, v) in m.iter().enumerate() {
        put_f(buf, off + k * 4, *v);
    }
}

fn rotate(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let [x, y, z, w] = q;
    let u = [x, y, z];
    let cross = |a: [f32; 3], b: [f32; 3]| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
    let t = cross(u, v).map(|c| 2.0 * c);
    let c2 = cross(u, t);
    [v[0] + w * t[0] + c2[0], v[1] + w * t[1] + c2[1], v[2] + w * t[2] + c2[2]]
}

/// Data-interface calls for one script.
struct Ext<'a> {
    script: &'a Script,
    user_dis: &'a [Arc<DataInterface>],
    user_names: &'a [(String, VarType, usize)],
    camera: Camera,
    num_particles: i32,
    /// Skeletal-mesh queries: the body's points (world, UE cm) and the owner's rotation /
    /// velocity (what bone data reports for them).
    body: &'a [[f32; 3]],
    owner: Owner,
    /// What CPU collision traces hit ([`Instance::ground`]).
    ground: Option<Ground>,
    /// [`Instance::world`] (when [`world_collision_enabled`]) and the traces it may still answer
    /// in this script run ([`collision_rays`]).
    world: Option<Arc<dyn SceneQuery>>,
    trace_budget: usize,
    traces: &'a mut Traces,
    /// The system (emitter layouts for particle reads).
    sys: &'a CompiledSystem,
    /// Particle-read sources this script reads: a copy of each source emitter's particles and
    /// its ID -> row table, taken as the script starts ([`Instance::particle_reads`]).
    reads: Vec<ReadSrc>,
}

/// One `UNiagaraDataInterfaceParticleRead` source as a script sees it.
struct ReadSrc {
    emitter: usize,
    data: DataBuffer,
    rows: Vec<i32>,
}

impl Ext<'_> {
    fn di_for(&self, owner: &str) -> Option<Arc<DataInterface>> {
        let j = self.script.di_names.iter().position(|(n, _)| n == owner)?;
        let (_, user_ptr) = &self.script.di_names[j];
        if *user_ptr >= 0 || owner.starts_with("User.") {
            // A user-parameter data interface: look it up on the instance by name.
            if let Some((_, _, off)) = self.user_names.iter().find(|(n, ..)| n == owner) {
                return self.user_dis.get(*off).cloned();
            }
        }
        self.script.params.data_interfaces.get(j).cloned()
    }
}

impl Ext<'_> {
    /// The particle-read source behind data interface `owner`, if it is one.
    fn read_src(&self, owner: &str) -> Option<&ReadSrc> {
        let di = self.di_for(owner)?;
        let DataInterface::ParticleRead { emitter } = &*di else { return None };
        let idx = self.sys.emitters.iter().position(|e| &e.emitter.name == emitter)?;
        self.reads.iter().find(|r| r.emitter == idx)
    }
}

impl ExternalFns for Ext<'_> {
    fn call(&mut self, func: usize, n: usize, inputs: &[Vec<u32>], outputs: &mut [Vec<u32>]) {
        let Some(f) = self.script.functions.get(func) else { return };
        let fin = |k: usize, i: usize| inputs.get(k).map_or(0.0, |v| f32::from_bits(v[i]));
        match f.name.as_str() {
            "SampleCurve" | "SampleVectorCurve" | "SampleColorCurve" | "SampleVector2DCurve" | "SampleVector4Curve" => {
                let Some(di) = self.di_for(&f.owner) else { return };
                let DataInterface::Curve(c) = &*di else { return };
                let mut tmp = [0f32; 4];
                for i in 0..n {
                    c.sample(fin(0, i), &mut tmp[..c.width.min(4)]);
                    for (k, o) in outputs.iter_mut().enumerate() {
                        o[i] = tmp.get(k).copied().unwrap_or(0.0).to_bits();
                    }
                }
            }
            "GetCameraPropertiesCPU/GPU" => {
                // Outputs: camera position, forward, up, right (world, UE units).
                let vals: Vec<f32> = [self.camera.position, self.camera.forward, self.camera.up, self.camera.right].concat();
                for (k, o) in outputs.iter_mut().enumerate() {
                    let v = vals.get(k).copied().unwrap_or(0.0).to_bits();
                    o.iter_mut().for_each(|x| *x = v);
                }
            }
            "SampleField" | "GetTilingAxes" | "GetDimensions" | "GetBounds" => {
                let Some(di) = self.di_for(&f.owner) else { return };
                let DataInterface::VectorField { grid, min, max, tile } = &*di else { return };
                match f.name.as_str() {
                    "SampleField" => {
                        for i in 0..n {
                            let pos = [fin(0, i), fin(1, i), fin(2, i)];
                            let uvw = [0, 1, 2].map(|k| (pos[k] - min[k]) / (max[k] - min[k]).max(1e-6));
                            let v = grid.sample(uvw, *tile);
                            for (k, o) in outputs.iter_mut().enumerate().take(3) {
                                o[i] = v[k].to_bits();
                            }
                        }
                    }
                    other => {
                        let vals: Vec<f32> = match other {
                            "GetTilingAxes" => tile.map(|t| if t { 1.0 } else { 0.0 }).to_vec(),
                            "GetDimensions" => grid.size.map(|s| s as f32).to_vec(),
                            _ => [min.as_slice(), max.as_slice()].concat(),
                        };
                        for (k, o) in outputs.iter_mut().enumerate() {
                            let v = vals.get(k).copied().unwrap_or(0.0).to_bits();
                            o.iter_mut().for_each(|x| *x = v);
                        }
                    }
                }
            }
            // Skeletal mesh (bones / sockets) on the body points: HL's spawn-on-body modules pick
            // a random bone, then read its world position, rotation and velocity.
            "RandomBone" | "RandomFilteredSocketOrBone" | "RandomFilteredBone" | "RandomFilteredSocket" | "RandomTriangle" | "RandomVertex" => {
                let n_pts = self.body.len().max(1) as u32;
                // Unseeded calls pass only the DI handle: without a per-call salt, lane i of every
                // tick picked the same point, so a steady spawner used one or two body points.
                let salt = if skel_fix_enabled() { CALL_SALT.with(|c| { let v = c.get().wrapping_add(0x6d2b_79f5); c.set(v); v }) } else { 0 };
                for o in outputs.iter_mut().take(1) {
                    for (i, x) in o.iter_mut().enumerate().take(n) {
                        // A stable per-lane hash of the RandomInfo seeds (UE seeds per particle).
                        let h = inputs.iter().fold(0x9e37_79b9u32 ^ i as u32 ^ salt, |a, v| (a ^ v[i]).wrapping_mul(0x85eb_ca6b).rotate_left(13));
                        *x = h % n_pts;
                    }
                }
            }
            "GetSkinnedBoneDataWSInterpolated" | "GetSkinnedBoneDataWS" | "GetSkinnedBoneData" | "GetSkinnedBoneDataInterpolated" | "GetSocketTransform" => {
                // (DI user-pointer handle, Bone, [Interp]) → Position, Rotation, Velocity. The bone
                // is input 1: input 0 is the per-instance DI's handle (the same for every lane, so
                // every particle read one point). `GetSkinnedBoneData[Interpolated]` (no WS) answer
                // in the mesh's own space: the owner's, unrotated and still.
                let fix = skel_fix_enabled();
                let world = !fix || f.name.contains("WS") || f.name == "GetSocketTransform";
                let bone_in = if fix && inputs.len() >= 2 { 1 } else { 0 };
                let (r, v) = if world { (self.owner.rotation, self.owner.velocity) } else { ([0.0, 0.0, 0.0, 1.0], [0.0; 3]) };
                let o = self.owner;
                let inv = [-o.rotation[0], -o.rotation[1], -o.rotation[2], o.rotation[3]];
                for i in 0..n {
                    let k = inputs.get(bone_in).map_or(0, |v| v[i]) as usize;
                    let mut p = self.body.get(k.min(self.body.len().saturating_sub(1))).copied().unwrap_or(o.position);
                    if !world {
                        let l = rotate(inv, [p[0] - o.position[0], p[1] - o.position[1], p[2] - o.position[2]]);
                        p = [0, 1, 2].map(|a| if o.scale[a].abs() > 1e-6 { l[a] / o.scale[a] } else { l[a] });
                    }
                    let vals = [p[0], p[1], p[2], r[0], r[1], r[2], r[3], v[0], v[1], v[2]];
                    for (j, o) in outputs.iter_mut().enumerate() {
                        o[i] = vals.get(j).copied().unwrap_or(0.0).to_bits();
                    }
                }
            }
            "GetBoneCount" | "GetFilteredBoneCount" | "GetFilteredSocketCount" | "GetVertexCount" | "GetTriangleCount" => {
                let c = self.body.len() as u32;
                outputs.iter_mut().for_each(|o| o.iter_mut().for_each(|x| *x = c));
            }
            // UE 4.27 `UNiagaraDataInterfaceCollisionQuery` CPU traces against the floor.
            // Async: (DI, PreviousFrameQueryID, TraceStartWorld, TraceEndWorld, TraceChannel,
            // SkipTrace) → (CurrentFrameQueryID, CollisionValid, IsTraceInsideMesh,
            // CollisionPosWorld, CollisionNormal, Friction, Restitution, PhysicalMaterialIdx):
            // this tick's trace is submitted under a new ID, the result returned is the one
            // submitted last tick under PreviousFrameQueryID. Sync: (DI, start, end, channel, …)
            // → the same outputs without the ID, for this trace.
            "PerformCollisionQueryAsyncCPU" | "PerformCollisionQuerySyncCPU" if (self.ground.is_some() || self.world.is_some()) && inputs.len() >= 8 => {
                let world = self.world.clone();
                let is_async = f.name.contains("Async");
                // Inputs after the DI's user-pointer handle (input 0).
                let base = 1 + usize::from(is_async);
                let v3 = |k: usize, i: usize| [fin(base + k, i), fin(base + k + 1, i), fin(base + k + 2, i)];
                let skip_at = base + 7;
                let skip_id = usize::from(is_async).min(outputs.len());
                let outs = &mut outputs[skip_id..];
                let mut ids = vec![0u32; n];
                for (i, id) in ids.iter_mut().enumerate() {
                    let hit_now = trace_scene(self.ground, world.as_deref(), &mut self.trace_budget, v3(0, i), v3(3, i));
                    if trace_log() {
                        eprintln!("trace {} {:?} -> {:?} raw={:?} hit={:?}", f.name, v3(0, i), v3(3, i), inputs.iter().map(|v| v[i] as i32).collect::<Vec<_>>(), hit_now.map(|h| h.position));
                    }
                    let hit = if is_async {
                        let skip = inputs.get(skip_at).is_some_and(|v| v[i] != 0);
                        if !skip {
                            self.traces.cur.push(hit_now);
                            *id = self.traces.cur.len() as u32;
                        }
                        let prev = inputs.get(1).map_or(0, |v| v[i] as i32);
                        if prev >= 1 { self.traces.prev.get(prev as usize - 1).copied().flatten() } else { None }
                    } else {
                        hit_now
                    };
                    let vals: [f32; 10] = match hit {
                        Some(h) => [0.0, 0.0, h.position[0], h.position[1], h.position[2], h.normal[0], h.normal[1], h.normal[2], h.friction, h.restitution],
                        None => [0.0; 10],
                    };
                    for (k, o) in outs.iter_mut().enumerate() {
                        // Valid, inside-mesh (never: traces start above the floor), position,
                        // normal, friction, restitution, physical material index.
                        o[i] = match k {
                            0 if hit.is_some() => u32::MAX,
                            2..=9 => vals[k].to_bits(),
                            _ => 0,
                        };
                    }
                }
                if is_async && let Some(o) = outputs.first_mut() {
                    o[..n].copy_from_slice(&ids);
                }
            }
            // UE 4.27 `UNiagaraDataInterfaceParticleRead` (CPU): the source emitter's particles by
            // index (`Get <Type> By Index`: handle, index -> valid, value) or persistent ID
            // (`Get <Type> By ID`: handle, ID index, acquire tag -> valid, value); the attribute is
            // the call's `Attribute` specifier. HL's Accio / Levioso target spirals (the ribbon and
            // its light follow the spiral's own head) and Crucio's beam read particles this way;
            // zeros put them at the world origin.
            name if particle_read_enabled() && self.read_src(&f.owner).is_some() && (name.ends_with(" By Index") || name.ends_with(" By ID") || name.starts_with("Get Num") || name == "Get Spawned ID At Index" || name == "Get Particle Index") => {
                let src = self.read_src(&f.owner).expect("checked");
                let attr = f.specifiers.iter().find(|(k, _)| k == "Attribute").map_or("", |(_, v)| v.as_str());
                let layout = &self.sys.emitters[src.emitter].layout;
                let var = layout.find(attr).or_else(|| layout.find(&format!("Particles.{attr}")));
                let count = src.data.count;
                let get_in = |k: usize, i: usize| inputs.get(k).map_or(0, |v| v[i]) as i32;
                match name {
                    "Get Num Particles" | "Get Num Spawned Particles" => {
                        let c = if name == "Get Num Particles" { count as u32 } else { 0 };
                        outputs.iter_mut().for_each(|o| o[..n].iter_mut().for_each(|x| *x = c));
                    }
                    "Get Particle Index" => {
                        for i in 0..n {
                            let row = src.rows.get(get_in(1, i).max(0) as usize).copied().unwrap_or(-1);
                            if let Some(o) = outputs.first_mut() {
                                o[i] = row as u32;
                            }
                        }
                    }
                    _ => {
                        let by_id = name.ends_with(" By ID");
                        for i in 0..n {
                            let row = if by_id { src.rows.get(get_in(1, i).max(0) as usize).copied().unwrap_or(-1) } else { get_in(1, i) };
                            let ok = row >= 0 && (row as usize) < count && var.is_some();
                            if let Some(o) = outputs.first_mut() {
                                o[i] = if ok { u32::MAX } else { 0 };
                            }
                            let Some(v) = var.filter(|_| ok) else {
                                outputs.iter_mut().skip(1).for_each(|o| o[i] = 0);
                                continue;
                            };
                            let r = row as usize;
                            let vals = v.floats.iter().map(|c| src.data.floats.get(*c as usize).and_then(|col| col.get(r)).map_or(0, |x| x.to_bits())).chain(v.ints.iter().map(|c| src.data.ints.get(*c as usize).and_then(|col| col.get(r)).map_or(0, |x| *x as u32)));
                            for (o, x) in outputs.iter_mut().skip(1).zip(vals) {
                                o[i] = x;
                            }
                        }
                    }
                }
            }
            "IsValid" => outputs.iter_mut().for_each(|o| o.iter_mut().for_each(|x| *x = u32::MAX)),
            "Get Num Particles" => outputs.iter_mut().for_each(|o| o.iter_mut().for_each(|x| *x = self.num_particles as u32)),
            "GetNumMeshes" => outputs.iter_mut().for_each(|o| o.iter_mut().for_each(|x| *x = 1)),
            // Collision queries, vector fields, skeletal meshes, particle reads: no result
            // (zeros = "no hit", "no force", "invalid"), see the design doc's open items.
            _ => {
                let kind = self.di_for(&f.owner).map(|d| d.kind());
                // HL's accessibility colour remap (`UNiagaraDataInterfaceAccessibilityColorRemap`,
                // `ColorTableTag` e.g. NiagaraVFX.Shield.Purple): with the default (no colour-blind)
                // table the colour goes through unchanged. Zeros made every remapped colour black /
                // alpha 0 (render-81: the purple Protego shield drew nothing).
                // The DI is per-instance (`UserPtrIdx` 0), so the VM passes its user-pointer
                // handle as input 0 ahead of the RGBA (5 in, 4 out): skip it. Copying from input 0
                // shifted every channel (polish-36: purple (2, 0.1, 20) drew as green (0, 2, 0.1)).
                // HL's table (`UI_DT_ColorTable` row `NiagaraVFX.Shield.Purple`) only differs from
                // the input for the colour-blind modes; NormalVision keeps the authored colour.
                if kind.as_deref().is_some_and(|k| k.contains("ColorRemap")) {
                    let skip = inputs.len().saturating_sub(outputs.len());
                    for (k, o) in outputs.iter_mut().enumerate() {
                        match inputs.get(k + skip) {
                            Some(src) => o[..n].copy_from_slice(&src[..n]),
                            None => o[..n].iter_mut().for_each(|x| *x = 1.0f32.to_bits()),
                        }
                    }
                }
                // Each unhandled (function, interface) once, so zeroed outputs are visible in logs.
                static SEEN: std::sync::Mutex<Option<std::collections::HashSet<(String, String)>>> = std::sync::Mutex::new(None);
                if let Ok(mut g) = SEEN.lock()
                    && g.get_or_insert_with(Default::default).insert((f.name.clone(), kind.clone().unwrap_or_default()))
                {
                    eprintln!("niagara: data-interface call {} on {} ({} in, {} out): {}", f.name, kind.clone().unwrap_or_else(|| "?".into()), inputs.len(), outputs.len(), if f.name.is_empty() { "?" } else { "zeros unless handled" });
                }
                if !kind.as_deref().is_some_and(|k| k.contains("ColorRemap")) {
                    note_unhandled(&self.script.name, &f.name, kind.as_deref().unwrap_or("?"));
                }
            }
        }
    }
}

/// CPU data-interface calls answered with zeros (`Ext::call`'s fallback), counted per
/// (script, function, interface class): what `spellvfx_coverage` reports as degraded.
static UNHANDLED: std::sync::Mutex<Option<std::collections::BTreeMap<(String, String, String), u64>>> = std::sync::Mutex::new(None);

thread_local! {
    /// `<system>/<emitter>` whose script runs on this thread (diagnostics only).
    static RUNNING: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

fn set_running(sys: &str, emitter: &str) {
    RUNNING.with(|r| {
        let mut r = r.borrow_mut();
        r.clear();
        r.push_str(sys);
        r.push('/');
        r.push_str(emitter);
    });
}

fn note_unhandled(script: &str, func: &str, kind: &str) {
    let who = RUNNING.with(|r| r.borrow().clone());
    if let Ok(mut g) = UNHANDLED.lock() {
        *g.get_or_insert_with(Default::default).entry((format!("{who}:{script}"), func.to_owned(), kind.to_owned())).or_default() += 1;
    }
}

/// Drains the unhandled data-interface call counts ((script, function, interface), calls).
pub fn take_unhandled() -> Vec<((String, String, String), u64)> {
    UNHANDLED.lock().ok().and_then(|mut g| g.take()).map(|m| m.into_iter().collect()).unwrap_or_default()
}

impl Instance {
    pub fn new(sys: Arc<CompiledSystem>, seed: u64) -> Instance {
        let user = sys.system.user.data.clone();
        let mut rng = Rng(seed.max(1) | 1);
        let emitters = sys
            .emitters
            .iter()
            .map(|e| {
                let mut st = EmitterState { random_seed: rng.next_u32() as i32, spawn_count_scale: 1.0, ..Default::default() };
                // UE 4.27 `FNiagaraEmitterInstance::Init`: a deterministic emitter's seed is its
                // `RandomSeed` (+ the system's seed offset, 0 for spells), else random.
                if determinism_enabled() && e.emitter.props.bool("bDeterminism").unwrap_or(false) {
                    st.random_seed = e.emitter.props.i32("RandomSeed").unwrap_or(0);
                    st.deterministic = true;
                }
                st.particles = DataBuffer::new(e.layout.float_components as usize, e.layout.int_components as usize);
                st.events = e.emitter.event_generators.iter().map(|g| DataBuffer::new(g.layout.float_components as usize, g.layout.int_components as usize)).collect();
                st.spare = st.particles.clone();
                st
            })
            .collect();
        let sys_data = DataBuffer::new(sys.system.layout.float_components as usize, sys.system.layout.int_components as usize);
        let cascade = sys.system.cascade.as_ref().map(|plan| Box::new(crate::cascade::sim::Sim::new(plan.clone(), seed)));
        Instance { sys, owner: Owner::default(), camera: Camera::default(), surface_at_owner: false, ground: None, world: None, surface: None, traces: Traces::default(), scene: None, body: Arc::new(vec![]), body_topo: None, skel_mesh: None, prev_l2w: None, sys_data, emitters, user, age: 0.0, tick_count: 0, time: 0.0, complete: false, rng, scratch: Scratch::default(), spawned: false, cascade }
    }

    /// Sets a user parameter (`User.X`) from raw bytes (component overrides).
    pub fn set_user(&mut self, name: &str, data: &[u8]) {
        // Cascade: an instance parameter (`SpawnScale`, `SplashWidth`, ...).
        if let Some(c) = self.cascade.as_mut() {
            c.set_param(name, data);
            return;
        }
        if let Some((off, _)) = self.sys.system.user.offset(name) {
            put(&mut self.user, off, data);
        }
    }

    /// Applies HL's scalability for this instance's quality level (one entry per emitter).
    pub fn set_scalability(&mut self, emitters: &[super::scalability::EmitterScalability]) {
        for (st, sc) in self.emitters.iter_mut().zip(emitters) {
            st.spawn_count_scale = sc.spawn_count_scale;
            st.disabled = !sc.enabled;
        }
    }

    /// Instance parameter data set (system scripts' data set 1), filled by name.
    fn instance_params(&self, layout: &DataSetLayout, dt: f32) -> DataBuffer {
        let mut b = DataBuffer::new(layout.float_components as usize, layout.int_components as usize);
        b.reserve_rows(1);
        b.count = 1;
        let o = &self.owner;
        for v in &layout.vars {
            let name = v.var.name.as_str();
            let fl: Option<Vec<f32>> = match name {
                "Engine.Owner.Position" => Some(o.position.to_vec()),
                "Engine.Owner.Velocity" => Some(o.velocity.to_vec()),
                "Engine.Owner.Scale" => Some(o.scale.to_vec()),
                "Engine.Owner.Rotation" => Some(o.rotation.to_vec()),
                "Engine.Owner.LODDistance" => Some(vec![o.lod_distance]),
                "Engine.Owner.LODDistanceFraction" => Some(vec![(o.lod_distance / 5000.0).clamp(0.0, 1.0)]),
                "Engine.DeltaTime" => Some(vec![dt]),
                "Engine.InverseDeltaTime" => Some(vec![if dt > 0.0 { 1.0 / dt } else { 0.0 }]),
                "Engine.Time" | "Engine.RealTime" => Some(vec![self.time]),
                "Engine.System.Age" => Some(vec![self.age]),
                "Engine.Owner.TimeSinceRendered" => Some(vec![0.0]),
                n if n.ends_with(".SpawnCountScale") => {
                    let en = n.strip_prefix("Engine.").unwrap_or(n).trim_end_matches(".SpawnCountScale");
                    Some(vec![self.sys.emitters.iter().position(|e| e.emitter.name == en).map_or(1.0, |i| self.emitters[i].spawn_count_scale)])
                }
                // Niagara parameter collections (`NPC.<Collection>.<Name>`, e.g. the weather's
                // `NP_Weather_Surface.StormIntensity`), set by the game through [`set_npc`].
                n if n.starts_with("NPC.") => npc_get(n),
                n if n.starts_with("User.") => self.sys.system.user.offset(n).map(|(off, ty)| {
                    let (nf, _) = ty.components();
                    (0..nf).map(|k| self.user.get(off + k * 4..off + k * 4 + 4).map_or(0.0, |s| f32::from_le_bytes([s[0], s[1], s[2], s[3]]))).collect()
                }),
                _ => None,
            };
            if let Some(fl) = fl {
                for (c, x) in v.floats.iter().zip(fl) {
                    b.floats[*c as usize][0] = x;
                }
            }
            let it: Option<Vec<i32>> = match name {
                "Engine.Owner.ExecutionState" => Some(vec![o.exec_state]),
                "Engine.System.TickCount" => Some(vec![self.tick_count]),
                "Engine.Emitter.InstanceSeed" => Some(vec![self.emitters.first().map_or(0, |e| e.random_seed)]),
                "Engine.Emitter.TotalSpawnedParticles" => Some(vec![self.emitters.first().map_or(0, |e| e.total_spawned)]),
                "Engine.System.NumEmitters" => Some(vec![self.emitters.len() as i32]),
                "Engine.System.NumEmittersAlive" => Some(vec![self.emitters.iter().filter(|e| e.state != exec_state::COMPLETE).count() as i32]),
                n if n.starts_with("Engine.") && n.ends_with(".NumParticles") => {
                    let en = &n["Engine.".len()..n.len() - ".NumParticles".len()];
                    self.sys.emitters.iter().position(|e| e.emitter.name == en).map(|i| vec![self.emitters[i].particles.count as i32])
                }
                n if n.starts_with("User.") => self.sys.system.user.offset(n).map(|(off, ty)| {
                    let (_, ni) = ty.components();
                    (0..ni).map(|k| self.user.get(off + k * 4..off + k * 4 + 4).map_or(0, |s| i32::from_le_bytes([s[0], s[1], s[2], s[3]]))).collect()
                }),
                _ => None,
            };
            if let Some(it) = it {
                for (c, x) in v.ints.iter().zip(it) {
                    b.ints[*c as usize][0] = x;
                }
            }
        }
        b
    }

    /// The 32-byte global block (`Engine.DeltaTime`, `InverseDeltaTime`, `Time`, `RealTime`).
    fn global_block(&self, dt: f32) -> [u8; GLOBAL_BLOCK] {
        let mut g = [0u8; GLOBAL_BLOCK];
        put_f(&mut g, 0, dt);
        put_f(&mut g, 4, if dt > 0.0 { 1.0 / dt } else { 0.0 });
        put_f(&mut g, 8, self.time);
        put_f(&mut g, 12, self.time);
        put_f(&mut g, 16, dt);
        g
    }

    /// `[G][S][O][E]` for one emitter.
    fn engine_blocks(&self, dt: f32, em: usize) -> Vec<u8> {
        let mut b = vec![0u8; ENGINE_BLOCKS];
        put(&mut b, 0, &self.global_block(dt));
        let s = GLOBAL_BLOCK;
        put_f(&mut b, s, 0.0); // time since rendered
        put_f(&mut b, s + 4, self.owner.lod_distance);
        put_f(&mut b, s + 8, (self.owner.lod_distance / 5000.0).clamp(0.0, 1.0));
        put_f(&mut b, s + 12, self.age);
        put_i(&mut b, s + 16, self.owner.exec_state);
        put_i(&mut b, s + 20, self.tick_count);
        put_i(&mut b, s + 24, self.emitters.len() as i32);
        put_i(&mut b, s + 28, self.emitters.iter().filter(|e| e.state != exec_state::COMPLETE).count() as i32);
        let o = s + SYSTEM_BLOCK;
        let ow = &self.owner;
        let l2w = matrix(ow.rotation, ow.scale, ow.position);
        let w2l = inverse_affine(&l2w);
        let l2w_ns = matrix(ow.rotation, [1.0; 3], ow.position);
        let w2l_ns = inverse_affine(&l2w_ns);
        put_m(&mut b, o, &l2w);
        put_m(&mut b, o + 64, &w2l);
        put_m(&mut b, o + 128, &transpose(&l2w));
        put_m(&mut b, o + 192, &transpose(&w2l));
        put_m(&mut b, o + 256, &l2w_ns);
        put_m(&mut b, o + 320, &w2l_ns);
        for (k, v) in ow.rotation.iter().enumerate() {
            put_f(&mut b, o + 384 + k * 4, *v);
        }
        for (slot, v) in [(400, ow.position), (416, ow.velocity), (432, rotate(ow.rotation, [1.0, 0.0, 0.0])), (448, rotate(ow.rotation, [0.0, 1.0, 0.0])), (464, rotate(ow.rotation, [0.0, 0.0, 1.0])), (480, ow.scale)] {
            for (k, x) in v.iter().enumerate() {
                put_f(&mut b, o + slot + k * 4, *x);
            }
        }
        let e = o + OWNER_BLOCK;
        let st = &self.emitters[em];
        put_i(&mut b, e, st.particles.count as i32);
        put_i(&mut b, e + 4, st.total_spawned);
        put_f(&mut b, e + 8, st.spawn_count_scale);
        put_f(&mut b, e + 12, st.age);
        put_i(&mut b, e + 16, st.random_seed);
        put_i(&mut b, e + 20, st.random_seed);
        b
    }

    /// Fills a script's external store by name. `spawn` = (interval, interp start dt, group).
    /// A GPU script's external constant buffer: its cooked parameter store in HLSL packing,
    /// values bound by name exactly like the VM's external store (`PREV_X` ← `X`).
    fn gpu_external(&self, prog: &super::gpu::GpuProgram, prev: bool) -> Vec<u8> {
        let (fields, size) = if prev { (&prog.external_prev, prog.external_prev_size) } else { (&prog.external, prog.external_size) };
        let mut out = vec![0u8; size.max(16)];
        let sc = &prog.script;
        let layout = &self.sys.system.layout;
        for (name, ty, poff) in fields {
            let sz = ty.byte_size();
            let base = name.strip_prefix("PREV_").unwrap_or(name);
            // Cooked default first.
            if let Some((uoff, _)) = sc.params.offset(base)
                && let Some(src) = sc.params.data.get(uoff..uoff + sz)
            {
                put(&mut out, *poff, src);
            }
            if base.starts_with("User.") {
                if let Some((uoff, _)) = self.sys.system.user.offset(base)
                    && let Some(src) = self.user.get(uoff..uoff + sz)
                {
                    put(&mut out, *poff, src);
                }
                continue;
            }
            if base.starts_with("NPC.") {
                put_npc(&mut out, *poff, ty, base);
                continue;
            }
            if let Some(v) = layout.find(base)
                && self.sys_data.count > 0
            {
                let mut k = 0;
                for c in &v.floats {
                    put_f(&mut out, poff + k * 4, self.sys_data.floats[*c as usize][0]);
                    k += 1;
                }
                for c in &v.ints {
                    put_i(&mut out, poff + k * 4, self.sys_data.ints[*c as usize][0]);
                    k += 1;
                }
            }
        }
        out
    }

    /// The particle-read sources a GPU emitter's shader reads ([`super::gpu::ReadSource`]): the
    /// source emitter's particles (GPU: its own component-major buffers; CPU: its columns) and,
    /// per attribute the shader names, the source component. HL's GPU trails (Confringo's
    /// tap-hit and Diffindo's debris `GPUTrail_Trail` / `_Debris_*`, Glacius' fizzle receiver)
    /// spawn along their source emitter's particles this way; unbound they never spawned.
    fn gpu_reads(&self, prog: &super::gpu::GpuProgram) -> Vec<super::gpu::ReadSource> {
        if !particle_read_enabled() {
            return vec![];
        }
        let mut out = vec![];
        for (k, (dp, di)) in prog.bindings.dis.iter().zip(&prog.script.params.data_interfaces).enumerate() {
            let (Some(super::gpu::DiParams::ParticleRead(rp)), DataInterface::ParticleRead { emitter }) = (dp, &**di) else { continue };
            let Some(src) = self.sys.emitters.iter().position(|e| &e.emitter.name == emitter) else { continue };
            let (ce, st) = (&self.sys.emitters[src], &self.emitters[src]);
            let comp = |name: &str| -> u32 {
                // FNames compare case-insensitively (the metaballs read `position`).
                let v = ce.layout.find(name).or_else(|| ce.layout.vars.iter().find(|v| v.var.name.eq_ignore_ascii_case(name) || v.var.name.strip_prefix("Particles.").is_some_and(|n| n.eq_ignore_ascii_case(name))));
                v.and_then(|v| v.floats.first().or(v.ints.first()).copied()).unwrap_or(u32::MAX)
            };
            let mut attr_index: Vec<u32> = rp.attrs.iter().map(|a| if a.is_empty() || a == "None" { u32::MAX } else { comp(a) }).collect();
            let acquire_reg = ce.layout.find("ID").and_then(|v| v.ints.get(1).copied()).unwrap_or(u32::MAX);
            attr_index.resize(attr_index.len().div_ceil(4).max(1) * 4, u32::MAX);
            let r = if ce.has_gpu() {
                let g = &st.gpu;
                super::gpu::ReadSource { di: k, id_to_index: g.id_to_index.clone(), spawned: g.spawned_ids.clone(), spawn_tag: g.tick.saturating_sub(1), acquire_reg, floats: Arc::new(g.floats.clone()), ints: Arc::new(g.ints.clone()), stride: g.capacity.max(1), count: g.count, attr_index }
            } else {
                let p = &st.particles;
                let n = p.count;
                let stride = n.max(1);
                let floats: Vec<u32> = p.floats.iter().flat_map(|c| (0..stride).map(move |i| c.get(i).map_or(0, |x| x.to_bits()))).collect();
                let ints: Vec<u32> = p.ints.iter().flat_map(|c| (0..stride).map(move |i| c.get(i).map_or(0, |x| *x as u32))).collect();
                let id_to_index = Arc::new(st.ids.rows.iter().map(|r| if *r < 0 { u32::MAX } else { *r as u32 }).collect());
                super::gpu::ReadSource { di: k, id_to_index, spawned: Arc::default(), spawn_tag: st.ids.acquire_tag as u32, acquire_reg, floats: Arc::new(floats), ints: Arc::new(ints), stride: stride as u32, count: n as u32, attr_index }
            };
            out.push(r);
        }
        out
    }

    /// The previous-frame external cbuffer (`PREV_X` fields) filled from last tick's current one
    /// (`last`, laid out as [`super::gpu::GpuProgram::external`]); names without a current twin
    /// keep what [`Instance::gpu_external`] gives them.
    fn gpu_external_prev(&self, prog: &super::gpu::GpuProgram, last: &[u8]) -> Vec<u8> {
        let mut out = self.gpu_external(prog, true);
        for (name, ty, poff) in &prog.external_prev {
            let base = name.strip_prefix("PREV_").unwrap_or(name);
            let Some((_, _, coff)) = prog.external.iter().find(|(n, ..)| n == base) else { continue };
            let sz = ty.byte_size();
            if let Some(src) = last.get(*coff..*coff + sz) {
                put(&mut out, *poff, src);
            }
        }
        out
    }

    /// UE4.27 `FViewUniformShaderParameters` (the members HL's GPU emitters read: matrices,
    /// camera basis, depth transform, screen scale/bias, origins, buffer size), from the camera.
    fn view_block(&self) -> Vec<u8> {
        let c = &self.camera;
        let mut v = vec![0u8; 131 * 16];
        let cam = c.position;
        let (r, u, fw) = (c.right, c.up, c.forward);
        // Translated world (world + PreViewTranslation) → view: rows = basis columns.
        let tw2v = [r[0], u[0], fw[0], 0.0, r[1], u[1], fw[1], 0.0, r[2], u[2], fw[2], 0.0, 0.0, 0.0, 0.0, 1.0];
        let near = VIEW_NEAR;
        let ty = (c.fov_y.max(0.1) * 0.5).tan();
        let tx = ty * c.aspect.max(0.1);
        // Reversed-Z, infinite far (UE FReversedZPerspectiveMatrix).
        let proj = [1.0 / tx, 0.0, 0.0, 0.0, 0.0, 1.0 / ty, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, near, 0.0];
        let t = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, -cam[0], -cam[1], -cam[2], 1.0];
        let tw2clip = mat_mul(&tw2v, &proj);
        let w2v = mat_mul(&t, &tw2v);
        let w2clip = mat_mul(&w2v, &proj);
        let clip2w = mat_inverse(&w2clip);
        let v2tw = transpose(&tw2v);
        let clip2v = mat_inverse(&proj);
        let clip2tw = mat_inverse(&tw2clip);
        let screen_to_clip = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, proj[10], 1.0, 0.0, 0.0, proj[14], 0.0];
        let s2w = mat_mul(&screen_to_clip, &clip2w);
        let s2tw = mat_mul(&screen_to_clip, &clip2tw);
        for (row, m) in [(0, tw2clip), (4, w2clip), (8, clip2w), (12, tw2v), (16, v2tw), (20, tw2v), (24, v2tw), (28, proj), (32, proj), (36, clip2v), (40, clip2tw), (44, clip2tw), (48, s2w), (52, s2tw)] {
            put_m(&mut v, row * 16, &m);
        }
        let vec = |v: &mut Vec<u8>, row: usize, x: [f32; 4]| {
            for (k, f) in x.iter().enumerate() {
                put_f(v, row * 16 + k * 4, *f);
            }
        };
        vec(&mut v, 60, [fw[0], fw[1], fw[2], 0.0]);
        vec(&mut v, 61, [u[0], u[1], u[2], 0.0]);
        vec(&mut v, 62, [r[0], r[1], r[2], 0.0]);
        vec(&mut v, 63, [u[0], u[1], u[2], 0.0]);
        vec(&mut v, 64, [r[0], r[1], r[2], 0.0]);
        vec(&mut v, 65, [0.0, 0.0, 1.0 / near, 0.0]);
        vec(&mut v, 66, [0.5, -0.5, 0.5, 0.5]);
        vec(&mut v, 67, [cam[0], cam[1], cam[2], 0.0]);
        vec(&mut v, 68, [0.0, 0.0, 0.0, 0.0]);
        vec(&mut v, 69, [cam[0], cam[1], cam[2], 0.0]);
        vec(&mut v, 70, [-cam[0], -cam[1], -cam[2], 0.0]);
        let (w, h) = (c.size[0].max(1.0), c.size[1].max(1.0));
        for row in [72, 128, 129, 130] {
            vec(&mut v, row, [w, h, 1.0 / w, 1.0 / h]);
        }
        v
    }

    /// [`Instance::body`] in the owner's space (UE cm), or the default capsule.
    fn body_local(&self) -> &[[f32; 3]] {
        static CAPSULE: std::sync::OnceLock<Vec<[f32; 3]>> = std::sync::OnceLock::new();
        if self.body.is_empty() {
            CAPSULE.get_or_init(|| {
                (0..48u32)
                    .map(|i| {
                        let a = i as f32 * 2.399_963; // golden angle
                        let z = 10.0 + 160.0 * (i as f32 + 0.5) / 48.0;
                        let r = 22.0 * (1.0 - ((z - 95.0) / 95.0).powi(4)).max(0.2);
                        [r * a.cos(), r * a.sin(), z]
                    })
                    .collect()
            })
        } else {
            &self.body
        }
    }

    /// [`Instance::body`] in world space (UE cm) for this tick.
    fn body_world(&self) -> Vec<[f32; 3]> {
        let o = &self.owner;
        self.body_local()
            .iter()
            .map(|p| {
                let r = rotate(o.rotation, [p[0] * o.scale[0], p[1] * o.scale[1], p[2] * o.scale[2]]);
                [r[0] + o.position[0], r[1] + o.position[1], r[2] + o.position[2]]
            })
            .collect()
    }

    /// Reversed-Z device depth of the owner as the camera sees it (see `GpuTick::scene_device_z`;
    /// the near plane is the view block's 10 cm).
    fn scene_device_z(&self) -> f32 {
        if !self.surface_at_owner {
            return 0.0;
        }
        let c = &self.camera;
        let d = (0..3).map(|k| (self.owner.position[k] - c.position[k]) * c.forward[k]).sum::<f32>();
        if d > 10.0 { 10.0 / d } else { 1.0 }
    }

    fn run_gpu(&mut self, em: usize, dt: f32, prog: &super::gpu::GpuProgram, spawn: &[(i32, f32, f32, i32)]) {
        let blocks = self.engine_blocks(dt, em);
        let external = self.gpu_external(prog, false);
        // The previous frame's buffers (UE binds last tick's Global / System / Owner / Emitter /
        // External parameters as the shader's second set): HL's interpolated spawning reads the
        // owner's previous position (`PREV Engine.Owner.Position`, 1,248 reads over the spell
        // shaders) to spread a tick's new particles along the path the owner moved. The same
        // values for both made every moving GPU emitter drop each tick's particles in one clump.
        let prev_on = prev_frame_enabled();
        let (prev_blocks, external_prev) = {
            let st = &self.emitters[em];
            let pb = if prev_on && st.gpu_prev_blocks.len() == blocks.len() { st.gpu_prev_blocks.clone() } else { blocks.clone() };
            let pe = if prev_on && st.gpu_prev_ext.len() == external.len() { self.gpu_external_prev(prog, &st.gpu_prev_ext) } else { self.gpu_external(prog, true) };
            (pb, pe)
        };
        let view = self.view_block();
        let ce = &self.sys.emitters[em];
        let (nf, ni) = (ce.layout.float_components as usize, ce.layout.int_components as usize);
        // Spawn-on-body GPU emitters: the synthetic mesh over the body points, rebuilt when the
        // caller hands in new points (an animated character's bones each frame).
        let mesh = if ce.needs_skeletal_mesh() {
            if !self.skel_mesh.as_ref().is_some_and(|(b, _)| Arc::ptr_eq(b, &self.body)) {
                let mesh = match self.body_topo.as_deref().filter(|t| !self.body.is_empty() && t.fits(self.body.len())) {
                    Some(topo) => super::gpu::SkelMesh::from_surface(&self.body, topo),
                    None => super::gpu::SkelMesh::new(self.body_local()),
                };
                self.skel_mesh = Some((self.body.clone(), Arc::new(mesh)));
            }
            self.skel_mesh.as_ref().map(|(_, m)| m.clone())
        } else {
            None
        };
        let o = &self.owner;
        let l2w = matrix(o.rotation, o.scale, o.position);
        let skel = mesh.as_deref().map(|mesh| super::gpu::SkelTick { mesh, transform: l2w, prev_transform: self.prev_l2w.unwrap_or(l2w), rotation: o.rotation, inv_dt: 1.0 / dt.max(1e-4) });
        // The floor as scene textures, once per tick, for shaders that read the scene.
        if self.surface_at_owner && self.scene.is_none() && prog.reads_scene {
            if let Some(s) = &self.surface {
                self.scene = Some(Arc::new(scene_view_in(None, s.shape.as_ref(), &self.camera, s.center, s.radius, collision_rays())));
            }
        }
        if !self.surface_at_owner && self.scene.is_none() && prog.reads_scene {
            match (self.world.as_deref().filter(|_| world_collision_enabled()), self.ground) {
                (Some(w), g) => self.scene = Some(Arc::new(scene_view(g, w, &self.camera, self.owner.position, collision_rays()))),
                (None, Some(g)) => self.scene = Some(Arc::new(g.scene(&self.camera))),
                (None, None) => {}
            }
        }
        let scene = self.scene.clone();
        let reads = self.gpu_reads(prog);
        let tick = super::gpu::GpuTick {
            float_components: nf,
            int_components: ni,
            spawn,
            global: &blocks[..GLOBAL_BLOCK],
            system: &blocks[GLOBAL_BLOCK..GLOBAL_BLOCK + SYSTEM_BLOCK],
            owner: &blocks[GLOBAL_BLOCK + SYSTEM_BLOCK..GLOBAL_BLOCK + SYSTEM_BLOCK + OWNER_BLOCK],
            emitter: &blocks[ENGINE_BLOCKS - EMITTER_BLOCK..ENGINE_BLOCKS],
            prev: [&prev_blocks[..GLOBAL_BLOCK], &prev_blocks[GLOBAL_BLOCK..GLOBAL_BLOCK + SYSTEM_BLOCK], &prev_blocks[GLOBAL_BLOCK + SYSTEM_BLOCK..GLOBAL_BLOCK + SYSTEM_BLOCK + OWNER_BLOCK], &prev_blocks[ENGINE_BLOCKS - EMITTER_BLOCK..ENGINE_BLOCKS]],
            external: &external,
            external_prev: &external_prev,
            view: &view,
            scene_device_z: self.scene_device_z(),
            ground: scene.as_deref(),
            skel,
            reads: &reads,
        };
        let st = &mut self.emitters[em];
        let result = super::gpu::tick(prog, &mut st.gpu, &tick);
        drop(tick);
        st.gpu_prev_blocks = blocks;
        st.gpu_prev_ext = external;
        match result {
            Ok(_) => {
                let spawned: i32 = spawn.iter().map(|s| s.0.max(0)).sum();
                st.total_spawned += spawned;
                super::gpu::read_back(&st.gpu, nf, ni, &mut st.particles);
            }
            Err(e) => {
                // A shader we can't run must never take the frame down: drop this emitter.
                eprintln!("niagara gpu: {} / {}: {e:#}", self.sys.system.name, ce.emitter.name);
                st.gpu_error = Some(format!("{e:#}"));
                st.gpu_failed = true;
                st.particles.clear();
                st.gpu = Default::default();
            }
        }
    }

    fn ext_store(&self, sc: &CompiledScript, n: usize, spawn: Option<(f32, f32, i32)>) -> Vec<u8> {
        let mut data = sc.script.params.data.clone();
        let layout = &self.sys.system.layout;
        for (name, ty, off) in &sc.script.params.params {
            if matches!(ty, VarType::DataInterface(_)) || name.starts_with("PREV_") {
                continue;
            }
            let off = *off;
            if name == "Engine.ExecutionCount" {
                put_i(&mut data, off, n as i32);
                continue;
            }
            if let Some((interval, start, group)) = spawn {
                if name.ends_with(".SpawnInterval") {
                    put_f(&mut data, off, interval);
                    continue;
                }
                if name.ends_with(".InterpSpawnStartDt") {
                    put_f(&mut data, off, start);
                    continue;
                }
                if name.ends_with(".SpawnGroup") {
                    put_i(&mut data, off, group);
                    continue;
                }
            }
            // OpenHL (ambvol): parameter collections reach the VM's external constants too (the
            // ambient volumes' weather spawn module reads `NPC_EnvironmentalGlobals.DayNightLerp`,
            // `.Season` and `NP_Weather_Surface.StormIntensity` there; unset they stay at the cooked
            // default, which zeroed every weather-controlled spawn).
            if name.starts_with("NPC.") {
                put_npc(&mut data, off, ty, name);
                continue;
            }
            if name.starts_with("User.") {
                if let Some((uoff, _)) = self.sys.system.user.offset(name) {
                    let sz = ty.byte_size();
                    if let Some(src) = self.user.get(uoff..uoff + sz) {
                        put(&mut data, off, src);
                    }
                }
                continue;
            }
            // System data set (persistent `System.X` / `<Emitter>.X` attributes).
            if let Some(v) = layout.find(name)
                && self.sys_data.count > 0
            {
                let mut k = 0;
                for c in &v.floats {
                    put_f(&mut data, off + k * 4, self.sys_data.floats[*c as usize][0]);
                    k += 1;
                }
                for c in &v.ints {
                    put_i(&mut data, off + k * 4, self.sys_data.ints[*c as usize][0]);
                    k += 1;
                }
            }
        }
        data
    }

    fn run_system_script(&mut self, spawn: bool, dt: f32) {
        let sys = self.sys.clone();
        let Some(sc) = (if spawn { &sys.spawn } else { &sys.update }) else { return };
        set_running(&sys.system.name, "System");
        let params = self.instance_params(if spawn { &sys.system.spawn_instance_params } else { &sys.system.update_instance_params }, dt);
        let mut consts = Vec::with_capacity(sc.literal_base() + sc.script.literals.len());
        consts.extend_from_slice(&self.global_block(dt));
        consts.extend_from_slice(&self.ext_store(sc, 1, None));
        consts.extend_from_slice(&sc.script.literals);
        let mut out = DataBuffer::new(self.sys_data.floats.len(), self.sys_data.ints.len());
        out.reserve_rows(1);
        let input = std::mem::take(&mut self.sys_data);
        {
            let mut ds = [
                DataSetBinding { input: if spawn { None } else { Some(&input) }, input_start: 0, output: Some(&mut out), ids: None },
                DataSetBinding { input: Some(&params), input_start: 0, output: None, ids: None },
            ];
            let reads = self.particle_reads(&sc.script);
            let body = self.body_world();
            let mut ext = Ext { script: &sc.script, user_dis: &sys.system.user.data_interfaces, user_names: &sys.system.user.params, camera: self.camera, num_particles: 0, body: &body, owner: self.owner, ground: self.ground, world: self.world.clone().filter(|_| world_collision_enabled()), trace_budget: collision_rays(), traces: &mut self.traces, sys: &sys, reads };
            vm::exec(&sc.program, &consts, &mut ds, &mut ext, 1, &mut self.rng, &mut self.scratch);
        }
        // A system script that didn't write a row (e.g. it killed itself) keeps nothing.
        self.sys_data = if out.count > 0 { out } else { input };
    }

    fn run_particles(&mut self, em: usize, dt: f32, spawn_info: Option<(i32, f32, f32, i32)>) {
        let sys = self.sys.clone();
        let ce = &sys.emitters[em];
        let sc = match spawn_info {
            Some(_) => ce.spawn.as_ref(),
            None => ce.update.as_ref(),
        };
        let Some(sc) = sc else { return };
        set_running(&sys.system.name, &ce.emitter.name);
        let n = match spawn_info {
            Some((count, ..)) => count.max(0) as usize,
            None => self.emitters[em].particles.count,
        };
        if n == 0 {
            return;
        }
        let engine = self.engine_blocks(dt, em);
        let ext = self.ext_store(sc, n, spawn_info.map(|(_, start, interval, group)| (interval, start, group)));
        let mut consts = Vec::with_capacity(sc.literal_base() + sc.script.literals.len());
        consts.extend_from_slice(&engine);
        if sc.interpolated {
            let st = &self.emitters[em];
            let mut prev_ext = ext.clone();
            // PREV_X = last frame's X (first frame: the current value).
            if !st.prev_ext.is_empty() {
                for (name, ty, off) in &sc.script.params.params {
                    let Some(base) = name.strip_prefix("PREV_") else { continue };
                    if let Some((_, _, src_off)) = sc.script.params.params.iter().find(|(n, ..)| n == base) {
                        let sz = ty.byte_size();
                        if let Some(src) = st.prev_ext.get(*src_off..*src_off + sz) {
                            put(&mut prev_ext, *off, src);
                        }
                    }
                }
            } else {
                for (name, ty, off) in &sc.script.params.params {
                    let Some(base) = name.strip_prefix("PREV_") else { continue };
                    if let Some((_, _, src_off)) = sc.script.params.params.iter().find(|(n, ..)| n == base) {
                        let sz = ty.byte_size();
                        let src = ext[*src_off..(*src_off + sz).min(ext.len())].to_vec();
                        put(&mut prev_ext, *off, &src);
                    }
                }
            }
            let prev_engine = if st.prev_engine.len() == ENGINE_BLOCKS { st.prev_engine.clone() } else { engine.clone() };
            let cur = sc.ext_cur.min(prev_ext.len());
            consts.extend_from_slice(&prev_ext[..cur]);
            consts.extend_from_slice(&prev_engine);
            consts.extend_from_slice(&prev_ext[cur..]);
        } else {
            consts.extend_from_slice(&ext);
        }
        consts.extend_from_slice(&sc.script.literals);

        let st = &mut self.emitters[em];
        st.ids.acquire_tag = self.tick_count;
        let reads = self.particle_reads(&sc.script);
        let body = self.body_world();
        let mut det = self.det_rng(em, if spawn_info.is_some() { 1 } else { 2 });
        let rng = match det.as_mut() {
            Some(r) => r,
            None => &mut self.rng,
        };
        let st = &mut self.emitters[em];
        let mut ext_fns = Ext { script: &sc.script, user_dis: &sys.system.user.data_interfaces, user_names: &sys.system.user.params, camera: self.camera, num_particles: st.particles.count as i32, body: &body, owner: self.owner, ground: self.ground, world: self.world.clone().filter(|_| world_collision_enabled()), trace_budget: collision_rays(), traces: &mut self.traces, sys: &sys, reads };
        match spawn_info {
            None => {
                // Update: read current → write spare (compacted), then swap.
                st.spare.clear();
                st.spare.reserve_rows(n);
                {
                    // Data set 0: the particles; 1..: the update script's event writes, in order.
                    let mut ds = vec![DataSetBinding { input: Some(&st.particles), input_start: 0, output: Some(&mut st.spare), ids: Some(&mut st.ids) }];
                    for (g, buf) in ce.emitter.event_generators.iter().zip(st.events.iter_mut()) {
                        if g.update {
                            buf.reserve_rows(buf.count + n);
                            ds.push(DataSetBinding { input: None, input_start: 0, output: Some(buf), ids: None });
                        }
                    }
                    vm::exec(&sc.program, &consts, &mut ds, &mut ext_fns, n, rng, &mut self.scratch);
                }
                std::mem::swap(&mut st.particles, &mut st.spare);
            }
            Some((count, ..)) => {
                let before = st.particles.count;
                st.particles.reserve_rows(before + n);
                {
                    let mut ds = vec![DataSetBinding { input: None, input_start: 0, output: Some(&mut st.particles), ids: Some(&mut st.ids) }];
                    for (g, buf) in ce.emitter.event_generators.iter().zip(st.events.iter_mut()) {
                        if g.spawn || (sc.interpolated && g.update) {
                            buf.reserve_rows(buf.count + n);
                            ds.push(DataSetBinding { input: None, input_start: 0, output: Some(buf), ids: None });
                        }
                    }
                    vm::exec(&sc.program, &consts, &mut ds, &mut ext_fns, n, rng, &mut self.scratch);
                }
                st.total_spawned += count;
                if !prev_frame_enabled() {
                    st.prev_ext = ext;
                    st.prev_engine = engine;
                }
            }
        }
    }

    /// UE 4.27's `SpawnedParticles` event handlers: per event the source wrote (at most
    /// `MaxEventsPerFrame`), spawn `SpawnNumber` particles with the spawn script, then run the
    /// event script on them with that event as data set 1 (its payload: position, velocity, ...).
    /// `EveryParticle` / `SingleParticle` handlers run the event script over the existing
    /// particles once per event instead.
    fn run_event_handlers(&mut self, em: usize, dt: f32) {
        let sys = self.sys.clone();
        for (ev, h) in sys.emitters[em].events.iter().enumerate() {
            let events = self.emitters[h.source].events.get(h.generator).cloned().unwrap_or_default();
            let max = if h.handler.max_events_per_frame > 0 { h.handler.max_events_per_frame as usize } else { usize::MAX };
            for row in 0..events.count.min(max).min(256) {
                match h.handler.mode.as_str() {
                    "SpawnedParticles" | "" => {
                        let hi = h.handler.spawn_number;
                        let lo = h.handler.min_spawn_number.min(hi);
                        let num = if h.handler.random_spawn_number { lo + self.rng.next_u32() % (hi - lo + 1) } else { hi };
                        if num == 0 {
                            continue;
                        }
                        let start = self.emitters[em].particles.count;
                        self.run_particles(em, dt, Some((num.min(4096) as i32, 0.0, 0.0, 0)));
                        self.run_event_script(em, ev, dt, &events, row, start);
                    }
                    _ => self.run_event_script(em, ev, dt, &events, row, 0),
                }
            }
        }
    }

    /// Runs event handler `ev` of emitter `em` on particles `[start, count)` with event `row` of
    /// `events` bound as data set 1. Rows are pre-filled with the particles' current values, so
    /// attributes the event script doesn't write keep theirs.
    fn run_event_script(&mut self, em: usize, ev: usize, dt: f32, events: &DataBuffer, row: usize, start: usize) {
        let sys = self.sys.clone();
        let sc = &sys.emitters[em].events[ev].script;
        set_running(&sys.system.name, &sys.emitters[em].emitter.name);
        let n = self.emitters[em].particles.count.saturating_sub(start);
        if n == 0 {
            return;
        }
        let engine = self.engine_blocks(dt, em);
        let ext = self.ext_store(sc, n, None);
        let mut consts = Vec::with_capacity(sc.literal_base() + sc.script.literals.len());
        consts.extend_from_slice(&engine);
        consts.extend_from_slice(&ext);
        consts.extend_from_slice(&sc.script.literals);
        let reads = self.particle_reads(&sc.script);
        let body = self.body_world();
        let mut det = self.det_rng(em, 3 + row as u32);
        let rng = match det.as_mut() {
            Some(r) => r,
            None => &mut self.rng,
        };
        let st = &mut self.emitters[em];
        let mut out = st.particles.clone();
        out.count = 0;
        for r in 0..n {
            out.copy_row_from(r, &st.particles, start + r);
        }
        let mut ext_fns = Ext { script: &sc.script, user_dis: &sys.system.user.data_interfaces, user_names: &sys.system.user.params, camera: self.camera, num_particles: st.particles.count as i32, body: &body, owner: self.owner, ground: self.ground, world: self.world.clone().filter(|_| world_collision_enabled()), trace_budget: collision_rays(), traces: &mut self.traces, sys: &sys, reads };
        {
            let mut ds = [DataSetBinding { input: Some(&st.particles), input_start: start, output: Some(&mut out), ids: Some(&mut st.ids) }, DataSetBinding { input: Some(events), input_start: row, output: None, ids: None }];
            vm::exec(&sc.program, &consts, &mut ds, &mut ext_fns, n, rng, &mut self.scratch);
        }
        let kept = out.count.min(n);
        for r in 0..kept {
            st.particles.copy_row_from(start + r, &out, r);
        }
        st.particles.count = start + kept;
    }

    /// A deterministic emitter's VM random stream for one script run: a hash of its seed, the
    /// tick and the run (`salt`), so the same seed draws the same numbers every play.
    fn det_rng(&self, em: usize, salt: u32) -> Option<Rng> {
        let st = &self.emitters[em];
        if !st.deterministic {
            return None;
        }
        let h = (st.random_seed as u32 as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ ((self.tick_count as u32 as u64) << 20) ^ ((em as u64) << 8) ^ salt as u64;
        let h = (h ^ (h >> 31)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        Some(Rng((h ^ (h >> 29)) | 1))
    }

    /// Copies of the emitters `script`'s particle-read data interfaces read (see [`ReadSrc`]).
    fn particle_reads(&self, script: &Script) -> Vec<ReadSrc> {
        if !particle_read_enabled() {
            return vec![];
        }
        let mut out: Vec<ReadSrc> = vec![];
        let dis = script.params.data_interfaces.iter().chain(self.sys.system.user.data_interfaces.iter());
        for di in dis {
            let DataInterface::ParticleRead { emitter } = &**di else { continue };
            let Some(idx) = self.sys.emitters.iter().position(|e| &e.emitter.name == emitter) else { continue };
            if out.iter().any(|r| r.emitter == idx) {
                continue;
            }
            let st = &self.emitters[idx];
            out.push(ReadSrc { emitter: idx, data: st.particles.clone(), rows: st.ids.rows.clone() });
        }
        out
    }

    /// Advances the instance by `dt` seconds. The first call runs the system's warmup first, as
    /// `FNiagaraSystemInstance` does on activation: `WarmupTickCount` ticks of `WarmupTickDelta`
    /// with the owner where it was spawned (HL's Stupefy bolt starts with 2 × 1/15 s of trail
    /// built, Petrificus' projectile and wand tip with 29 × 1/15 s = 1.93 s; without it they
    /// started empty and grew in).
    pub fn tick(&mut self, dt: f32) {
        if let Some(c) = self.cascade.as_mut() {
            let ctx = crate::cascade::sim::Ctx { owner: self.owner, ground: self.ground };
            c.tick(dt, &ctx, &mut self.emitters);
            self.complete = c.complete;
            self.age += dt;
            self.time += dt;
            self.tick_count += 1;
            return;
        }
        if !self.spawned {
            self.warm_up();
        }
        // A step longer than a tick may be (a late simulation thread folds the missed frames into
        // one step; far ambient effects tick at 10 Hz) runs as equal sub-steps with the owner
        // moving along a line from where it last was, as HL's frames would have. Before, one
        // tick clamped to 0.1 s dropped the rest of the time (effects slowed down under load)
        // and a moving owner jumped, spawning that whole stretch's particles at its end.
        let max = max_step();
        if dt > max && substeps_enabled() && self.tick_count > 0 {
            let n = ((dt / max).ceil() as usize).clamp(1, MAX_SUBSTEPS);
            let h = dt / n as f32;
            let end = self.owner.position;
            let start = self.prev_l2w.map_or(end, |m| [m[12], m[13], m[14]]);
            for i in 1..=n {
                let t = i as f32 / n as f32;
                self.owner.position = [0, 1, 2].map(|k| start[k] + (end[k] - start[k]) * t);
                self.tick_once(h);
            }
            self.owner.position = end;
            return;
        }
        self.tick_once(dt);
    }

    /// The system's warmup (`WarmupTickCount` ticks of `WarmupTickDelta`, see [`Instance::tick`]),
    /// run now with the owner where it is; a later [`Instance::tick`] doesn't run it again. Lets a
    /// caller warm a long-warmup system ahead of the frame it is shown on (Petrificus' bolt: 1.93 s).
    pub fn warm_up(&mut self) {
        if self.spawned || self.cascade.is_some() {
            return;
        }
        let ticks = self.warmup_ticks();
        let delta = self.warmup_delta();
        // Bounded: a broken asset must never stall a simulation thread.
        for _ in 0..ticks.min(120) {
            self.tick_once(delta);
        }
    }

    /// Ticks of the system's warmup (0: none).
    pub fn warmup_ticks(&self) -> i32 {
        let s = &self.sys.system;
        let delta = self.warmup_delta();
        if s.warmup_ticks > 0 { s.warmup_ticks } else if s.warmup_time > 0.0 { (s.warmup_time / delta).ceil() as i32 } else { 0 }
    }

    fn warmup_delta(&self) -> f32 {
        let d = self.sys.system.warmup_delta;
        if d > 1e-4 { d } else { 1.0 / 15.0 }
    }

    fn tick_once(&mut self, dt: f32) {
        if self.complete {
            return;
        }
        let dt = dt.clamp(1e-4, max_step().max(0.1));
        let sys = self.sys.clone();
        // Last tick's CPU traces become readable; this tick's scene is rebuilt on demand.
        self.traces.prev = std::mem::take(&mut self.traces.cur);
        self.scene = None;
        if !self.spawned {
            self.spawned = true;
            self.run_system_script(true, dt);
        }
        self.run_system_script(false, dt);
        let sys_state = sys.sys_exec_state.and_then(|c| self.sys_data.ints.get(c as usize)).and_then(|c| c.first()).copied().unwrap_or(exec_state::ACTIVE);
        let mut any_alive = false;
        for em in 0..sys.emitters.len() {
            let ce = &sys.emitters[em];
            if !ce.runnable() || self.emitters[em].disabled {
                self.emitters[em].state = exec_state::COMPLETE;
                continue;
            }
            let state = ce.exec_state.and_then(|c| self.sys_data.ints.get(c as usize)).and_then(|c| c.first()).copied().unwrap_or(exec_state::ACTIVE);
            let state = if sys_state == exec_state::COMPLETE || sys_state == exec_state::INACTIVE_CLEAR { sys_state } else { state };
            self.emitters[em].state = state;
            match state {
                exec_state::INACTIVE_CLEAR | exec_state::COMPLETE | exec_state::DISABLED => {
                    self.emitters[em].particles.clear();
                    continue;
                }
                _ => {}
            }
            self.emitters[em].age += dt;
            let infos: Vec<(i32, f32, f32, i32)> = if state == exec_state::ACTIVE {
                ce.spawn_infos
                    .iter()
                    .map(|(f, i)| {
                        let fv = |k: usize| f.get(k).and_then(|c| self.sys_data.floats.get(*c as usize)).and_then(|c| c.first()).copied().unwrap_or(0.0);
                        let iv = |k: usize| i.get(k).and_then(|c| self.sys_data.ints.get(*c as usize)).and_then(|c| c.first()).copied().unwrap_or(0);
                        (iv(0), fv(0), fv(1), iv(1))
                    })
                    .collect()
            } else {
                vec![]
            };
            if ce.has_gpu() {
                // (A lazily attached program is parsed here, on the simulation thread, the first
                // time any instance of the system ticks; one that does not parse never runs.)
                let Some(prog) = ce.gpu_program() else { continue };
                if self.emitters[em].gpu_failed {
                    continue;
                }
                self.run_gpu(em, dt, &prog, &infos);
                if self.emitters[em].particles.count > 0 || state == exec_state::ACTIVE {
                    any_alive = true;
                }
                continue;
            }
            // This tick's events replace the last tick's (handlers read them once: emitters after
            // the source this tick, emitters before it on the next).
            for b in &mut self.emitters[em].events {
                b.clear();
            }
            // Update existing particles first, then spawn this frame's new ones.
            self.run_particles(em, dt, None);
            if state == exec_state::ACTIVE {
                for info in infos {
                    if info.0 > 0 {
                        // Cap a single burst (a broken spawn count must never stall a frame).
                        let info = (info.0.min(4096), info.1, info.2, info.3);
                        self.run_particles(em, dt, Some(info));
                    }
                }
            }
            if state == exec_state::ACTIVE {
                self.run_event_handlers(em, dt);
            }
            // This tick's parameters become next tick's `PREV_` copies, every tick (UE copies them
            // each frame). Before, they were taken at each spawn: a tick with no spawn left them a
            // frame stale, and a second spawn info in the same tick saw this tick's values as its
            // previous ones (no interpolation along the owner's path).
            if prev_frame_enabled()
                && let Some(sc) = ce.spawn.as_ref().filter(|s| s.interpolated)
            {
                let engine = self.engine_blocks(dt, em);
                let ext = self.ext_store(sc, 0, None);
                let st = &mut self.emitters[em];
                st.prev_engine = engine;
                st.prev_ext = ext;
            }
            if self.emitters[em].particles.count > 0 || state == exec_state::ACTIVE {
                any_alive = true;
            }
        }
        self.age += dt;
        self.time += dt;
        self.tick_count += 1;
        self.prev_l2w = Some(matrix(self.owner.rotation, self.owner.scale, self.owner.position));
        if sys_state == exec_state::COMPLETE || (!any_alive && self.age > 0.05) {
            self.complete = true;
        }
    }

    /// Reads particle attribute `name` (component `k`) of emitter `em`, row `i`.
    pub fn float(&self, em: usize, name: &str) -> Option<Vec<&[f32]>> {
        let v = self.sys.emitters[em].layout.find(name)?;
        let p = &self.emitters[em].particles;
        Some(v.floats.iter().map(|c| &p.floats[*c as usize][..p.count.min(p.floats[*c as usize].len())]).collect())
    }

    pub fn int(&self, em: usize, name: &str) -> Option<&[i32]> {
        let v = self.sys.emitters[em].layout.find(name)?;
        let c = *v.ints.first()?;
        let p = &self.emitters[em].particles;
        Some(&p.ints[c as usize][..p.count.min(p.ints[c as usize].len())])
    }

    /// A copy of what the renderers read (owner transform + live particle rows), so a
    /// simulation step can run on another thread while the previous step is drawn.
    pub fn snapshot(&self) -> Snapshot {
        let particles = self
            .emitters
            .iter()
            .map(|e| {
                let p = &e.particles;
                let n = p.count;
                DataBuffer { floats: p.floats.iter().map(|c| c[..n.min(c.len())].to_vec()).collect(), ints: p.ints.iter().map(|c| c[..n.min(c.len())].to_vec()).collect(), count: n }
            })
            .collect();
        Snapshot { owner: self.owner, particles, system: self.sys_data.clone(), complete: self.complete }
    }

    /// A system data-set value (e.g. `<Emitter>.X` used by renderers' parameter bindings).
    pub fn system_value(&self, name: &str) -> Option<Vec<f32>> {
        let v = self.sys.system.layout.find(name)?;
        if self.sys_data.count == 0 {
            return None;
        }
        Some(v.floats.iter().map(|c| self.sys_data.floats[*c as usize][0]).collect())
    }

    /// A system data-set integer value (spawn counts, execution states).
    pub fn system_ints(&self, name: &str) -> Option<Vec<i32>> {
        let v = self.sys.system.layout.find(name)?;
        if self.sys_data.count == 0 {
            return None;
        }
        Some(v.ints.iter().map(|c| self.sys_data.ints[*c as usize][0]).collect())
    }
}

/// One finished simulation step as the renderers see it ([`Instance::snapshot`]).
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub owner: Owner,
    /// Per emitter: live particle rows only.
    pub particles: Vec<DataBuffer>,
    /// The system data set (one row): emitter-level values that `SourceMode = Emitter`
    /// renderers draw from.
    pub system: DataBuffer,
    pub complete: bool,
}

impl Snapshot {
    pub fn count(&self, em: usize) -> usize {
        self.particles.get(em).map_or(0, |p| p.count)
    }
    /// Particle attribute `name` of emitter `em` (one slice per component).
    pub fn float(&self, sys: &CompiledSystem, em: usize, name: &str) -> Option<Vec<&[f32]>> {
        let v = sys.emitters.get(em)?.layout.find(name)?;
        let p = self.particles.get(em)?;
        v.floats.iter().map(|c| p.floats.get(*c as usize).map(|col| &col[..p.count.min(col.len())])).collect()
    }
    /// A system data-set value (one row) as component slices, like [`Snapshot::float`].
    pub fn system_float(&self, sys: &CompiledSystem, name: &str) -> Option<Vec<&[f32]>> {
        let v = sys.system.layout.find(name)?;
        if self.system.count == 0 || v.floats.is_empty() {
            return None;
        }
        v.floats.iter().map(|c| self.system.floats.get(*c as usize).map(|col| &col[..1.min(col.len())])).collect()
    }
    pub fn system_int(&self, sys: &CompiledSystem, name: &str) -> Option<&[i32]> {
        let v = sys.system.layout.find(name)?;
        if self.system.count == 0 {
            return None;
        }
        let col = self.system.ints.get(*v.ints.first()? as usize)?;
        Some(&col[..1.min(col.len())])
    }

    pub fn int(&self, sys: &CompiledSystem, em: usize, name: &str) -> Option<&[i32]> {
        let v = sys.emitters.get(em)?.layout.find(name)?;
        let p = self.particles.get(em)?;
        let col = p.ints.get(*v.ints.first()? as usize)?;
        Some(&col[..p.count.min(col.len())])
    }
}


/// Global Niagara parameter collection values (`NPC.<Collection>.<Name>` → floats), shared by every
/// instance like UE's collection instances. Unset names read as `None` (the variable keeps its
/// default).
static NPC_VALUES: std::sync::RwLock<Option<std::collections::HashMap<String, Vec<f32>>>> = std::sync::RwLock::new(None);

/// Sets a parameter collection value, e.g. `set_npc("NPC.NP_Weather_Surface.StormIntensity", &[0.6])`.
pub fn set_npc(name: &str, v: &[f32]) {
    let mut g = NPC_VALUES.write().unwrap_or_else(|e| e.into_inner());
    g.get_or_insert_with(Default::default).insert(name.to_owned(), v.to_vec());
}

fn npc_get(name: &str) -> Option<Vec<f32>> {
    NPC_VALUES.read().ok()?.as_ref()?.get(name).cloned()
}

/// Writes a set collection value into a parameter store at `off` (floats as floats; ints / enums
/// as integers; bools as Niagara's -1 / 0). Unset names leave the cooked default.
fn put_npc(buf: &mut [u8], off: usize, ty: &VarType, name: &str) {
    let Some(v) = npc_get(name) else { return };
    let (nf, ni) = ty.components();
    for (k, x) in v.iter().take(nf).enumerate() {
        put_f(buf, off + k * 4, *x);
    }
    for (k, x) in v.iter().take(ni).enumerate() {
        let i = if matches!(ty, VarType::Bool) { if *x != 0.0 { -1 } else { 0 } } else { *x as i32 };
        put_i(buf, off + (nf + k) * 4, i);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bilinear, clamped (as `dxvm` samples a non-wrapping texture).
    fn sample(t: &crate::dxvm::Tex, u: f32, v: f32) -> f32 {
        let c = |x: f32, n: u32| {
            let x = (x * n as f32 - 0.5).clamp(0.0, (n - 1) as f32);
            let i = x.floor() as usize;
            (i, (i + 1).min(n as usize - 1), x - i as f32)
        };
        let ((x0, x1, fx), (y0, y1, fy)) = (c(u, t.w), c(v, t.h));
        let at = |x: usize, y: usize| t.texels[y * t.w as usize + x][0];
        let a = at(x0, y0) + (at(x1, y0) - at(x0, y0)) * fx;
        let b = at(x0, y1) + (at(x1, y1) - at(x0, y1)) * fx;
        a + (b - a) * fy
    }

    /// The shape scene: the nearest entered surface wins, with that surface's outward normal;
    /// segments starting inside a shape or ending before it miss.
    #[test]
    fn scene_shapes_trace_nearest_surface() {
        let axes = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        let w = SceneShapes { planes: vec![Ground { point: [0.0, 0.0, 0.0], normal: [0.0, 0.0, 1.0] }], spheres: vec![([0.0, 300.0, 100.0], 50.0)], boxes: vec![SceneBox { center: [200.0, 0.0, 100.0], axes, half: [10.0, 100.0, 100.0] }] };
        let h = w.trace([0.0, 0.0, 100.0], [400.0, 0.0, 100.0]).expect("wall");
        assert!((h.position[0] - 190.0).abs() < 1e-3 && h.normal == [-1.0, 0.0, 0.0], "{h:?}");
        let h = w.trace([0.0, 0.0, 100.0], [0.0, 400.0, 100.0]).expect("sphere");
        assert!((h.position[1] - 250.0).abs() < 1e-3 && (h.normal[1] + 1.0).abs() < 1e-5, "{h:?}");
        let h = w.trace([150.0, 0.0, 50.0], [250.0, 0.0, -50.0]).expect("floor or wall");
        assert!((h.position[0] - 190.0).abs() < 1e-3, "the wall comes first: {h:?}");
        assert!(w.trace([0.0, 0.0, 100.0], [100.0, 0.0, 100.0]).is_none(), "ends short");
        assert!(w.trace([200.0, 0.0, 100.0], [400.0, 0.0, 100.0]).is_none(), "starts inside");
        // The GPU view sees the wall where the camera looks at it, the floor elsewhere.
        let cam = Camera { position: [-500.0, 0.0, 100.0], forward: [1.0, 0.0, 0.0], up: [0.0, 0.0, 1.0], right: [0.0, 1.0, 0.0], fov_y: 1.2, aspect: 1.0, size: [512.0, 512.0] };
        let v = scene_view(Some(w.planes[0]), &w, &cam, [150.0, 0.0, 100.0], 4096);
        let g = v.depth.w as usize;
        let centre = v.depth.texels[(g / 2) * g + g / 2][0];
        assert!((centre - VIEW_NEAR / 690.0).abs() < 1e-3, "wall depth at the centre: {centre}");
        let n = v.normal_tex.expect("normals").texels[(g / 2) * g + g / 2];
        assert!(n[0] < 0.01 && (n[2] - 0.5).abs() < 1e-3, "wall normal -X: {n:?}");
    }

    /// A burning object's own view ([`SurfaceObject`]): surface where the camera sees the box, no
    /// surface beside it (the prop fire's samples there die as HL's off-stencil ones do), and the
    /// grid is fine enough to resolve a 1 m crate 5 m away.
    #[test]
    fn object_view_sees_only_the_object() {
        let axes = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        let crate_ = SceneShapes { boxes: vec![SceneBox { center: [0.0, 0.0, 50.0], axes, half: [50.0, 50.0, 50.0] }], ..Default::default() };
        let cam = Camera { position: [-500.0, 0.0, 50.0], forward: [1.0, 0.0, 0.0], up: [0.0, 0.0, 1.0], right: [0.0, 1.0, 0.0], fov_y: 1.2, aspect: 1.77, size: [960.0, 540.0] };
        let v = scene_view_in(None, &crate_, &cam, [0.0, 0.0, 50.0], 120.0, 256);
        assert!(v.depth.w >= 32, "grid {} for a small object", v.depth.w);
        let centre = sample(&v.depth, 0.5, 0.5);
        assert!((centre - VIEW_NEAR / 450.0).abs() < 2e-4, "the crate's face at 4.5 m: {centre}");
        assert!(sample(&v.depth, 0.5, 0.05) <= 0.0, "above it: no surface");
        assert!(sample(&v.depth, 0.95, 0.5) <= 0.0, "beside it: no surface");
    }

    #[test]
    fn ground_trace_hits_from_above_only() {
        let g = Ground { point: [0.0, 0.0, -100.0], normal: [0.0, 0.0, 1.0] };
        let hit = g.trace([10.0, 0.0, 0.0], [10.0, 0.0, -200.0]).expect("crosses the floor");
        assert!((hit[2] + 100.0).abs() < 1e-3 && (hit[0] - 10.0).abs() < 1e-3);
        assert!(g.trace([0.0, 0.0, -150.0], [0.0, 0.0, -300.0]).is_none(), "starts below the floor");
        assert!(g.trace([0.0, 0.0, 0.0], [0.0, 0.0, -50.0]).is_none(), "ends above it");
    }

    /// The depth grid reads back each floor point's own view depth where the camera sees it
    /// (what `CalcSceneDepth` + `WorldPositionFromSceneDepth` turn into that point again), and
    /// nothing above the horizon.
    #[test]
    fn ground_scene_depth_matches_the_plane() {
        let cam = Camera { position: [-500.0, 0.0, 150.0], forward: [1.0, 0.0, 0.0], up: [0.0, 0.0, 1.0], right: [0.0, 1.0, 0.0], fov_y: 1.2, aspect: 1.77, size: [1920.0, 1080.0] };
        let g = Ground { point: [0.0, 0.0, -100.0], normal: [0.0, 0.0, 1.0] };
        let s = g.scene(&cam);
        assert_eq!(s.normal, [0.5, 0.5, 1.0, 1.0]);
        let ty = (cam.fov_y * 0.5).tan();
        let tx = ty * cam.aspect;
        for p in [[300.0, 50.0, -100.0], [0.0, -200.0, -100.0], [1500.0, 300.0, -100.0]] {
            let d = [p[0] - cam.position[0], p[1] - cam.position[1], p[2] - cam.position[2]];
            let (vz, vx, vy) = (d[0], d[1], d[2]);
            let (sx, sy) = (vx / (tx * vz), vy / (ty * vz));
            let (u, v) = (sx * 0.5 + 0.5, 0.5 - sy * 0.5);
            let z = sample(&s.depth, u, v);
            assert!((z - VIEW_NEAR / vz).abs() < 1e-5, "{p:?}: device z {z} vs {}", VIEW_NEAR / vz);
        }
        // Looking up at the sky: no surface (device Z <= 0, i.e. infinitely far or behind).
        assert!(sample(&s.depth, 0.5, 0.05) <= 0.0);
    }
}
