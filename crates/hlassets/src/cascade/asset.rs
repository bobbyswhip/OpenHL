//! Cooked Cascade `UParticleSystem` → plain data ([`Plan`]): emitters, their LOD levels and the
//! modules of each, with every distribution as HL cooked it ([`super::dist`]).
//!
//! Layout (UE4.27, all tagged properties): `ParticleSystem.Emitters[]` → `ParticleSpriteEmitter`
//! (`EmitterName`, `LODLevels[]`) → `ParticleLODLevel` (`RequiredModule`, `SpawnModule`,
//! `TypeDataModule`, `Modules[]`, `bEnabled`) → `ParticleModule*`. A mesh emitter is a sprite
//! emitter whose LOD level has a `ParticleModuleTypeDataMesh`; a GPU emitter one with
//! `ParticleModuleTypeDataGpu`, whose `EmitterInfo` / `ResourceData` hold what HL's GPU simulation
//! runs on (see [`Gpu`]).

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{Context, Result, bail};

use super::dist::{Curve, FloatDist, Interp, Param, Point, Table, VecDist};
use crate::props::{Properties, Value};
use crate::provider::Provider;
use crate::zen::{ObjRef, Object};

/// `EParticleScreenAlignment`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Align {
    /// Uniform size (X) facing the camera plane.
    #[default]
    Square,
    /// X × Y facing the camera plane.
    Rectangle,
    Velocity,
    FacingCameraPosition,
    /// Mesh emitters: the type data's `MeshAlignment`.
    TypeSpecific,
}

/// `EParticleSortMode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Sort {
    #[default]
    None,
    ViewDepth,
    Distance,
}

/// `UParticleModuleRequired` (what the runtime uses of it).
#[derive(Clone, Debug, Default)]
pub struct Required {
    pub material: Option<String>,
    pub align: Align,
    pub local_space: bool,
    pub kill_on_deactivate: bool,
    pub kill_on_completed: bool,
    pub duration: f32,
    pub duration_low: f32,
    pub duration_range: bool,
    pub duration_recalc: bool,
    pub loops: i32,
    pub delay: f32,
    pub delay_low: f32,
    pub delay_range: bool,
    pub delay_first_loop_only: bool,
    pub sub_images: [u32; 2],
    /// `InterpolationMethod` ends in `_Blend`.
    pub sub_blend: bool,
    /// `PSUVIM_None` (no SubUV animation at all).
    pub sub_none: bool,
    /// `PSUVIM_Random*`: a random image per particle.
    pub sub_random: bool,
    pub sort: Sort,
    pub max_draw: Option<u32>,
}

/// `FParticleBurst`.
#[derive(Clone, Debug, Default)]
pub struct Burst {
    pub count: i32,
    /// -1: exactly `count`.
    pub count_low: i32,
    /// Fraction of the emitter's duration.
    pub time: f32,
}

/// `UParticleModuleSpawn` (the LOD level's spawn module).
#[derive(Clone, Debug, Default)]
pub struct Spawn {
    pub rate: FloatDist,
    pub rate_scale: FloatDist,
    pub burst_scale: FloatDist,
    pub bursts: Vec<Burst>,
    pub process_rate: bool,
}

/// `UParticleModuleTypeDataMesh`.
#[derive(Clone, Debug, Default)]
pub struct MeshType {
    pub mesh: Option<String>,
    pub override_material: bool,
    /// `MeshAlignment` faces the camera (`PSMA_MeshFaceCamera*`).
    pub face_camera: bool,
    /// Initial orientation (`RollPitchYawRange`, degrees: roll, pitch, yaw).
    pub roll_pitch_yaw: VecDist,
    /// `UParticleModuleMeshMaterial` slots (`None` keeps the mesh's own).
    pub materials: Vec<Option<String>>,
}

/// `UParticleModuleTypeDataRibbon` (UE 4.27 `FParticleRibbonEmitterInstance`): the emitter's
/// particles form trails, each drawn as one camera-facing strip through its particles in spawn
/// order (newest at the source), `TilingDistance` cm of trail per texture repeat.
/// `OPENHL_CASCADE_RIBBON=0` blocks ribbon emitters again (their systems are not built).
#[derive(Clone, Debug, PartialEq)]
pub struct RibbonType {
    /// `MaxTrailCount` (UE default 1).
    pub max_trails: u32,
    /// `MaxParticleInTrailCount` (UE default 500; 0 = unlimited).
    pub max_in_trail: u32,
    /// `TilingDistance` (cm; 0 = the texture stretches once over the trail).
    pub tiling_distance: f32,
    /// `bDeadTrailsOnDeactivate` (UE default true): a deactivated emitter stops feeding its trails.
    pub dead_on_deactivate: bool,
    /// `RenderAxis` (`Trails_CameraUp` default; `Trails_SourceUp`, `Trails_WorldUp`).
    pub render_axis: String,
}

impl Default for RibbonType {
    fn default() -> Self {
        RibbonType { max_trails: 1, max_in_trail: 500, tiling_distance: 0.0, dead_on_deactivate: true, render_axis: "Trails_CameraUp".into() }
    }
}

/// `OPENHL_CASCADE_RIBBON=0`: ribbon / trail-source modules block their emitter again (before
/// 2026-10-15, the whole system was then left undrawn).
pub fn ribbon_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_CASCADE_RIBBON").is_ok_and(|v| v.trim() == "0"))
}

/// What HL's GPU sprite simulation runs on (`FGPUSpriteEmitterInfo` + `FGPUSpriteResourceData`):
/// the over-life curves are baked here, not in the modules' raw tables (those were left stale
/// by the cooker on GPU emitters: `P_Waterfall_Base`'s raw AlphaOverLife reads 25 → 0 while the
/// editor curve and this data agree on 0 → 0.29 → 0).
#[derive(Clone, Debug, Default)]
pub struct Gpu {
    /// Spawn modules in order (the CPU part of a GPU emitter), as module indices into the LOD's
    /// `modules` (the type data lists them; `Required` excluded).
    pub spawn_modules: Vec<usize>,
    pub constant_acceleration: [f32; 3],
    pub inv_max_size: [f32; 2],
    pub max_particles: u32,
    /// RGBA samples over relative time (0..1), `* color_scale + color_bias`.
    pub color: Vec<[f32; 4]>,
    pub color_scale: [f32; 4],
    pub color_bias: [f32; 4],
    /// (size x, size y, sub image, unused) samples, `* misc_scale + misc_bias`.
    pub misc: Vec<[f32; 4]>,
    pub misc_scale: [f32; 4],
    pub misc_bias: [f32; 4],
    pub drag_scale: f32,
    pub drag_bias: f32,
    /// (speed scale x, y, max scale x, y).
    pub size_by_speed: [f32; 4],
    /// `PivotOffset` (UE convention: −0.5 = centred), when set.
    pub pivot: Option<[f32; 2]>,
}

/// `FParticleEvent_GenerateInfo`.
#[derive(Clone, Debug)]
pub struct EventGen {
    /// `EPET_Spawn` 0, `EPET_Death` 1, `EPET_Collision` 2.
    pub kind: u8,
    pub name: String,
    pub frequency: i32,
}

/// One enabled module, in the LOD level's order (spawn ones run in this order at spawn, update
/// ones each tick).
#[derive(Clone, Debug)]
pub enum Module {
    Lifetime(FloatDist),
    Size(VecDist),
    SizeMultiplyLife { d: VecDist, axes: [bool; 3] },
    SizeScale(VecDist),
    SizeScaleBySpeed { scale: [f32; 2], max: [f32; 2] },
    Color { color: VecDist, alpha: FloatDist, clamp: bool },
    ColorOverLife { color: VecDist, alpha: FloatDist, clamp: bool },
    ColorScaleOverLife { color: VecDist, alpha: FloatDist, emitter_time: bool },
    Velocity { v: VecDist, radial: FloatDist, world: bool, owner_scale: bool },
    VelocityCone { angle: FloatDist, velocity: FloatDist, dir: [f32; 3], world: bool },
    VelocityInheritParent { scale: VecDist },
    VelocityOverLifetime { v: VecDist, absolute: bool, world: bool },
    Location { d: VecDist },
    Cylinder { radius: FloatDist, height: FloatDist, axis: usize, start: VecDist, flags: [bool; 6], surface: bool, velocity: bool, velocity_scale: FloatDist, radial_velocity: bool },
    Sphere { radius: FloatDist, start: VecDist, flags: [bool; 6], surface: bool, velocity: bool, velocity_scale: FloatDist },
    AccelerationConstant { a: [f32; 3], world: bool },
    Acceleration { d: VecDist, world: bool },
    AccelerationOverLifetime(VecDist),
    Drag(FloatDist),
    Rotation(FloatDist),
    RotationRate(FloatDist),
    RotationRateMultiplyLife(FloatDist),
    MeshRotation(VecDist),
    MeshRotationRate(VecDist),
    SubUV(FloatDist),
    SubUVMovie { fps: FloatDist, start_frame: i32, emitter_time: bool },
    Dynamic { params: [Option<(FloatDist, bool, bool)>; 4] },
    PivotOffset([f32; 2]),
    CameraOffset { d: FloatDist, spawn_only: bool },
    KillHeight { height: FloatDist, floor: bool, absolute: bool },
    Orbit { offset: VecDist, rotation: VecDist, rate: VecDist },
    Light { color: VecDist, brightness: FloatDist, radius: FloatDist, fraction: f32 },
    Collision { damping: VecDist, max: FloatDist, kill: bool, freeze: bool, delay: FloatDist },
    EventGenerator(Vec<EventGen>),
    EventReceiverSpawn { count: FloatDist, kind: u8, name: String, inherit_velocity: bool, velocity_scale: VecDist },
    /// `UParticleModuleOrientationAxisLock`: `EPAL_*` (1 X, 2 Y, 3 Z, 4 −X, 5 −Y, 6 −Z, 7 rotate
    /// around X, 8 Y, 9 Z).
    AxisLock(u8),
    /// `UParticleModuleLocationEmitter`: spawn at a live particle of the emitter named `source`
    /// (`ELESM_Random` / `ELESM_Sequential`), optionally inheriting its velocity and rotation
    /// (scaled). Levioso's `P_Levioso_Impact` core, the finisher blast's and Avada Kedavra's smoke
    /// cores spawn this way.
    LocationEmitter { source: String, sequential: bool, inherit_vel: bool, vel_scale: f32, inherit_rot: bool, rot_scale: f32 },
    /// `UParticleModuleSpawnPerUnit`: `per_unit` particles per `unit` cm the source moves
    /// (ribbon emitters only: the trail's spawn; UE's `bIgnoreSpawnRateWhenMoving`,
    /// `MovementTolerance`, `bProcessSpawnRate`).
    SpawnPerUnit { unit: f32, per_unit: FloatDist, ignore_rate_moving: bool, tolerance: f32, process_rate: bool },
    /// `UParticleModuleTrailSource` (enabled): a ribbon's source is the first live particle of the
    /// emitter named here (`PET2SRCM_Particle`); `None` = the emitter's own location
    /// (`PET2SRCM_Default`).
    TrailSource { emitter: Option<String> },
}

impl Module {
    pub fn spawns(&self) -> bool {
        !matches!(
            self,
            Module::Drag(_) | Module::SizeScaleBySpeed { .. } | Module::KillHeight { .. } | Module::Collision { .. } | Module::EventGenerator(_) | Module::EventReceiverSpawn { .. } | Module::AccelerationOverLifetime(_) | Module::SpawnPerUnit { .. } | Module::TrailSource { .. }
        )
    }
}

/// One LOD level of an emitter.
#[derive(Clone, Debug, Default)]
pub struct Lod {
    pub enabled: bool,
    pub req: Required,
    pub spawn: Spawn,
    pub modules: Vec<Module>,
    pub mesh: Option<MeshType>,
    pub gpu: Option<Gpu>,
    /// Ribbon type data ([`RibbonType`]).
    pub ribbon: Option<RibbonType>,
}

#[derive(Clone, Debug, Default)]
pub struct EmitterPlan {
    pub name: String,
    /// At least one; index = LOD (`ParticleSystem.LODDistances`).
    pub lods: Vec<Lod>,
}

impl EmitterPlan {
    pub fn collides(&self) -> bool {
        self.lods.iter().any(|l| l.modules.iter().any(|m| matches!(m, Module::Collision { .. })))
    }
    pub fn lights(&self) -> bool {
        self.lods.first().is_some_and(|l| l.modules.iter().any(|m| matches!(m, Module::Light { .. })))
    }
}

/// A Cascade system ready to simulate.
#[derive(Clone, Debug, Default)]
pub struct Plan {
    pub path: String,
    pub name: String,
    pub emitters: Vec<EmitterPlan>,
    pub lod_distances: Vec<f32>,
    pub warmup_time: f32,
    pub warmup_tick_rate: f32,
    /// Modules left out (logged once by the loader): `<emitter>: <class>`.
    pub unsupported: Vec<String>,
}

fn tail(v: Option<&str>) -> &str {
    v.map(|s| s.rsplit("::").next().unwrap_or(s)).unwrap_or("")
}

fn num(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Int(i) => Some(*i),
        Value::UInt(u) => Some(*u as i64),
        Value::Byte(b) => Some(*b as i64),
        Value::Float(f) => Some(*f as i64),
        _ => None,
    }
}

fn f(p: &Properties, k: &str, d: f32) -> f32 {
    p.f32(k).unwrap_or(d)
}

fn b(p: &Properties, k: &str, d: bool) -> bool {
    p.bool(k).unwrap_or(d)
}

fn vec3(v: Option<&Value>) -> Option<[f32; 3]> {
    match v? {
        Value::Vector(v) => Some(*v),
        Value::Vector4(v) | Value::LinearColor(v) => Some([v[0], v[1], v[2]]),
        _ => None,
    }
}

fn vec4(v: Option<&Value>) -> Option<[f32; 4]> {
    match v? {
        Value::Vector4(v) | Value::LinearColor(v) | Value::Quat(v) => Some(*v),
        Value::Vector(v) => Some([v[0], v[1], v[2], 0.0]),
        _ => None,
    }
}

fn vec2(v: Option<&Value>) -> Option<[f32; 2]> {
    match v? {
        Value::Vector2D(v) => Some(*v),
        _ => None,
    }
}

fn lock_flag(name: Option<&str>) -> u8 {
    match tail(name) {
        "EDVLF_XY" => 1,
        "EDVLF_XZ" => 2,
        "EDVLF_YZ" => 3,
        "EDVLF_XYZ" => 4,
        _ => 0,
    }
}

fn table(s: &Properties) -> Table {
    let floats = |k: &str| s.array(k).unwrap_or(&[]).iter().filter_map(Value::as_f32).collect::<Vec<_>>();
    let byte = |k: &str| num(s.get(k)).unwrap_or(0).clamp(0, 255) as u8;
    Table {
        values: floats("Values"),
        op: byte("Op"),
        entry_count: byte("EntryCount"),
        entry_stride: byte("EntryStride"),
        sub_entry_stride: byte("SubEntryStride"),
        time_scale: f(s, "TimeScale", 0.0),
        time_bias: f(s, "TimeBias", 0.0),
        lock_flag: byte("LockFlag"),
    }
}

fn interp(mode: Option<&str>) -> Interp {
    match tail(mode) {
        "CIM_Constant" => Interp::Constant,
        "CIM_Linear" | "" => Interp::Linear,
        _ => Interp::Cubic,
    }
}

/// `FInterpCurve*` → [`Curve`] (out values flattened: float, vector, vector2D, two vectors).
fn curve(s: Option<&Properties>) -> Curve {
    let flat = |v: Option<&Value>| -> Vec<f32> {
        match v {
            Some(Value::Float(x)) => vec![*x],
            Some(Value::Vector(x)) => x.to_vec(),
            Some(Value::Vector2D(x)) => x.to_vec(),
            Some(Value::Struct { props, .. }) => {
                // FTwoVectors {v1, v2}.
                let mut o = vec3(props.get("v1")).unwrap_or([0.0; 3]).to_vec();
                o.extend(vec3(props.get("v2")).unwrap_or([0.0; 3]));
                o
            }
            _ => vec![],
        }
    };
    let points = s
        .and_then(|s| s.array("Points"))
        .unwrap_or(&[])
        .iter()
        .filter_map(Value::as_struct)
        .map(|p| Point { t: f(p, "InVal", 0.0), out: flat(p.get("OutVal")), arrive: flat(p.get("ArriveTangent")), leave: flat(p.get("LeaveTangent")), mode: interp(p.name("InterpMode")) })
        .collect();
    Curve { points }
}

fn param(o: &Properties, vector: bool) -> Param {
    let v = |k: &str, d: f32| -> [f32; 3] {
        if vector {
            vec3(o.get(k)).unwrap_or([d; 3])
        } else {
            [o.f32(k).unwrap_or(d); 3]
        }
    };
    let mode = |s: &str| match tail(Some(s)) {
        "DPM_Abs" => 1,
        "DPM_Direct" => 2,
        _ => 0,
    };
    let modes = if vector {
        let arr: Vec<u8> = o.array("ParamModes").unwrap_or(&[]).iter().map(|x| x.as_name().map_or(0, mode)).collect();
        [0, 1, 2].map(|k| arr.get(k).copied().unwrap_or(0))
    } else {
        [o.name("ParamMode").map_or(0, mode); 3]
    };
    Param { name: o.name("ParameterName").unwrap_or("").to_owned(), min_in: v("MinInput", 0.0), max_in: v("MaxInput", 1.0), min_out: v("MinOutput", 0.0), max_out: v("MaxOutput", 1.0), modes, constant: v("Constant", 0.0) }
}

/// Decoding context: one package, its distribution objects cached.
pub struct Dec<'a> {
    pub p: &'a Provider,
    objs: HashMap<ObjRef, Option<Arc<Object>>>,
    pub unsupported: Vec<String>,
}

impl<'a> Dec<'a> {
    pub fn new(p: &'a Provider) -> Self {
        Dec { p, objs: HashMap::new(), unsupported: vec![] }
    }

    fn obj(&mut self, r: ObjRef) -> Option<Arc<Object>> {
        if !matches!(r, ObjRef::Export { .. }) {
            return None;
        }
        let p = self.p;
        self.objs.entry(r).or_insert_with(|| Object::load_ref(p, r).ok().map(Arc::new)).clone()
    }

    fn obj_at(&mut self, owner: &Object, i: Option<i32>) -> Option<Arc<Object>> {
        let r = owner.resolve(self.p, i.filter(|i| *i != 0)?);
        self.obj(r)
    }

    fn class(&self, o: &Object) -> String {
        self.p.class_name(&o.header, o.index)
    }

    fn path_of(&self, owner: &Object, i: Option<i32>) -> Option<String> {
        let r = owner.resolve(self.p, i.filter(|i| *i != 0)?);
        self.p.obj_package_path(r)
    }

    /// A `FRawDistributionFloat` property of `o`.
    fn float(&mut self, o: &Object, name: &str) -> FloatDist {
        self.float_in(o, o.props.strukt(name))
    }

    fn float_in(&mut self, o: &Object, s: Option<&Properties>) -> FloatDist {
        let Some(s) = s else { return FloatDist::Const(0.0) };
        if let Some(t) = s.strukt("Table").map(table).filter(Table::baked) {
            return FloatDist::Table(t);
        }
        if let Some(d) = self.obj_at(o, s.object("Distribution")) {
            let p = &d.props;
            return match self.class(&d).as_str() {
                "DistributionFloatConstant" => FloatDist::Const(f(p, "Constant", 0.0)),
                "DistributionFloatUniform" => FloatDist::Uniform(f(p, "Min", 0.0), f(p, "Max", 0.0)),
                "DistributionFloatConstantCurve" => FloatDist::Curve(curve(p.strukt("ConstantCurve"))),
                "DistributionFloatUniformCurve" => FloatDist::UniformCurve(curve(p.strukt("ConstantCurve"))),
                c if c.contains("Parameter") => FloatDist::Param(param(p, false)),
                c => {
                    self.unsupported.push(format!("distribution {c}"));
                    FloatDist::Const(f(s, "MinValue", 0.0))
                }
            };
        }
        FloatDist::Const(f(s, "MinValue", 0.0))
    }

    /// A `FRawDistributionVector` property of `o`.
    fn vector(&mut self, o: &Object, name: &str) -> VecDist {
        let Some(s) = o.props.strukt(name) else { return VecDist::Const([0.0; 3], 0) };
        if let Some(t) = s.strukt("Table").map(table).filter(Table::baked) {
            return VecDist::Table(t);
        }
        if let Some(d) = self.obj_at(o, s.object("Distribution")) {
            let p = &d.props;
            let lock = if p.bool("bLockAxes").unwrap_or(true) { lock_flag(p.name("LockedAxes")) } else { 0 };
            return match self.class(&d).as_str() {
                "DistributionVectorConstant" => VecDist::Const(vec3(p.get("Constant")).unwrap_or([0.0; 3]), lock),
                "DistributionVectorUniform" => VecDist::Uniform { min: vec3(p.get("Min")).unwrap_or([0.0; 3]), max: vec3(p.get("Max")).unwrap_or([0.0; 3]), lock },
                "DistributionVectorConstantCurve" => VecDist::Curve(curve(p.strukt("ConstantCurve")), lock),
                "DistributionVectorUniformCurve" => VecDist::UniformCurve(curve(p.strukt("ConstantCurve")), lock),
                c if c.contains("Parameter") => VecDist::Param(param(p, true)),
                c => {
                    self.unsupported.push(format!("distribution {c}"));
                    VecDist::Const(vec3(s.get("MinValueVec")).unwrap_or([0.0; 3]), 0)
                }
            };
        }
        VecDist::Const(vec3(s.get("MinValueVec")).unwrap_or([0.0; 3]), 0)
    }

    fn required(&mut self, o: &Object) -> Required {
        let p = &o.props;
        let align = match tail(p.name("ScreenAlignment")) {
            "PSA_Rectangle" => Align::Rectangle,
            "PSA_Velocity" | "PSA_AwayFromCenter" => Align::Velocity,
            "PSA_FacingCameraPosition" | "PSA_FacingCameraDistanceBlend" => Align::FacingCameraPosition,
            "PSA_TypeSpecific" => Align::TypeSpecific,
            _ => Align::Square,
        };
        let interp = tail(p.name("InterpolationMethod")).to_owned();
        Required {
            material: self.path_of(o, p.object("Material")),
            align,
            local_space: b(p, "bUseLocalSpace", false),
            kill_on_deactivate: b(p, "bKillOnDeactivate", false),
            kill_on_completed: b(p, "bKillOnCompleted", false),
            duration: f(p, "EmitterDuration", 1.0),
            duration_low: f(p, "EmitterDurationLow", 0.0),
            duration_range: b(p, "bEmitterDurationUseRange", false),
            duration_recalc: b(p, "bDurationRecalcEachLoop", false),
            loops: num(p.get("EmitterLoops")).unwrap_or(0) as i32,
            delay: f(p, "EmitterDelay", 0.0),
            delay_low: f(p, "EmitterDelayLow", 0.0),
            delay_range: b(p, "bEmitterDelayUseRange", false),
            delay_first_loop_only: b(p, "bDelayFirstLoopOnly", false),
            sub_images: [num(p.get("SubImages_Horizontal")).unwrap_or(1).max(1) as u32, num(p.get("SubImages_Vertical")).unwrap_or(1).max(1) as u32],
            sub_blend: interp.ends_with("_Blend"),
            sub_none: interp.is_empty() || interp == "PSUVIM_None",
            sub_random: interp.starts_with("PSUVIM_Random"),
            sort: match tail(p.name("SortMode")) {
                "PSORTMODE_ViewProjDepth" => Sort::ViewDepth,
                "PSORTMODE_DistanceToView" => Sort::Distance,
                _ => Sort::None,
            },
            max_draw: if b(p, "bUseMaxDrawCount", false) { num(p.get("MaxDrawCount")).map(|n| n.max(0) as u32) } else { None },
        }
    }

    fn spawn(&mut self, o: &Object) -> Spawn {
        let p = &o.props;
        let bursts = p
            .array("BurstList")
            .unwrap_or(&[])
            .iter()
            .filter_map(Value::as_struct)
            .map(|s| Burst { count: num(s.get("Count")).unwrap_or(0) as i32, count_low: num(s.get("CountLow")).unwrap_or(-1) as i32, time: f(s, "Time", 0.0) })
            .collect();
        let burst_scale = if p.strukt("BurstScale").is_some() { self.float(o, "BurstScale") } else { FloatDist::Const(1.0) };
        let rate_scale = if p.strukt("RateScale").is_some() { self.float(o, "RateScale") } else { FloatDist::Const(1.0) };
        Spawn { rate: self.float(o, "Rate"), rate_scale, burst_scale, bursts, process_rate: b(p, "bProcessSpawnRate", true) }
    }

    fn mesh(&mut self, o: &Object) -> MeshType {
        let p = &o.props;
        let align = tail(p.name("MeshAlignment"));
        MeshType {
            mesh: self.path_of(o, p.object("Mesh")),
            override_material: b(p, "bOverrideMaterial", false),
            face_camera: b(p, "bCameraFacing", false) || align.starts_with("PSMA_MeshFaceCamera") || align.is_empty(),
            roll_pitch_yaw: if p.strukt("RollPitchYawRange").is_some() { self.vector(o, "RollPitchYawRange") } else { VecDist::Const([0.0; 3], 0) },
            materials: vec![],
        }
    }

    fn gpu(&mut self, o: &Object, modules: &[(ObjRef, usize)]) -> Gpu {
        let p = &o.props;
        let info = p.strukt("EmitterInfo");
        let res = p.strukt("ResourceData");
        let mut g = Gpu { inv_max_size: [1.0, 1.0], size_by_speed: [0.0, 0.0, 1.0, 1.0], ..Default::default() };
        if let Some(info) = info {
            for m in info.array("SpawnModules").unwrap_or(&[]).iter().filter_map(Value::as_object) {
                let r = o.resolve(self.p, m);
                if let Some((_, k)) = modules.iter().find(|(mr, _)| *mr == r) {
                    g.spawn_modules.push(*k);
                }
            }
            g.constant_acceleration = vec3(info.get("ConstantAcceleration")).unwrap_or([0.0; 3]);
            g.inv_max_size = vec2(info.get("InvMaxSize")).unwrap_or([1.0, 1.0]);
            g.max_particles = num(info.get("MaxParticleCount")).unwrap_or(0).max(0) as u32;
        }
        if let Some(r) = res {
            let samples = |k: &str| -> Vec<[f32; 4]> {
                r.array(k).unwrap_or(&[]).iter().filter_map(Value::as_color).map(|c| c.map(|x| x as f32 / 255.0)).collect()
            };
            g.color = samples("QuantizedColorSamples");
            g.misc = samples("QuantizedMiscSamples");
            g.color_scale = vec4(r.get("ColorScale")).unwrap_or([0.0; 4]);
            g.color_bias = vec4(r.get("ColorBias")).unwrap_or([1.0; 4]);
            g.misc_scale = vec4(r.get("MiscScale")).unwrap_or([0.0; 4]);
            g.misc_bias = vec4(r.get("MiscBias")).unwrap_or([0.0; 4]);
            g.drag_scale = f(r, "DragCoefficientScale", 0.0);
            g.drag_bias = f(r, "DragCoefficientBias", 0.0);
            g.size_by_speed = vec4(r.get("SizeBySpeed")).unwrap_or([0.0, 0.0, 1.0, 1.0]);
            g.pivot = vec2(r.get("PivotOffset"));
        }
        g
    }

    /// One `ParticleModule*` (`None`: disabled, or not a module the runtime models).
    fn module(&mut self, o: &Object, emitter: &str) -> Option<Module> {
        let p = &o.props;
        if !b(p, "bEnabled", true) {
            return None;
        }
        let class = self.class(o);
        let world = b(p, "bAlwaysInWorldSpace", false) || b(p, "bInWorldSpace", false);
        let flags = |p: &Properties| ["Positive_X", "Positive_Y", "Positive_Z", "Negative_X", "Negative_Y", "Negative_Z"].map(|k| b(p, k, true));
        let base = class.trim_end_matches("_Seeded");
        Some(match base {
            "ParticleModuleLifetime" => Module::Lifetime(self.float(o, "Lifetime")),
            "ParticleModuleSize" => Module::Size(self.vector(o, "StartSize")),
            "ParticleModuleSizeMultiplyLife" => Module::SizeMultiplyLife { d: self.vector(o, "LifeMultiplier"), axes: [b(p, "MultiplyX", true), b(p, "MultiplyY", true), b(p, "MultiplyZ", true)] },
            "ParticleModuleSizeScale" => Module::SizeScale(self.vector(o, "SizeScale")),
            "ParticleModuleSizeScaleBySpeed" => Module::SizeScaleBySpeed { scale: vec2(p.get("SpeedScale")).unwrap_or([0.0; 2]), max: vec2(p.get("MaxScale")).unwrap_or([1.0; 2]) },
            "ParticleModuleColor" => Module::Color { color: self.vector(o, "StartColor"), alpha: if p.strukt("StartAlpha").is_some() { self.float(o, "StartAlpha") } else { FloatDist::Const(1.0) }, clamp: b(p, "bClampAlpha", true) },
            "ParticleModuleColorOverLife" => Module::ColorOverLife { color: self.vector(o, "ColorOverLife"), alpha: if p.strukt("AlphaOverLife").is_some() { self.float(o, "AlphaOverLife") } else { FloatDist::Const(1.0) }, clamp: b(p, "bClampAlpha", true) },
            "ParticleModuleColorScaleOverLife" => Module::ColorScaleOverLife {
                color: if p.strukt("ColorScaleOverLife").is_some() { self.vector(o, "ColorScaleOverLife") } else { VecDist::Const([1.0; 3], 0) },
                alpha: if p.strukt("AlphaScaleOverLife").is_some() { self.float(o, "AlphaScaleOverLife") } else { FloatDist::Const(1.0) },
                emitter_time: b(p, "bEmitterTime", false),
            },
            "ParticleModuleVelocity" => Module::Velocity { v: self.vector(o, "StartVelocity"), radial: self.float(o, "StartVelocityRadial"), world, owner_scale: b(p, "bApplyOwnerScale", false) },
            "ParticleModuleVelocityCone" => Module::VelocityCone { angle: self.float(o, "Angle"), velocity: self.float(o, "Velocity"), dir: vec3(p.get("Direction")).unwrap_or([0.0, 0.0, 1.0]), world },
            "ParticleModuleVelocityInheritParent" => Module::VelocityInheritParent { scale: if p.strukt("Scale").is_some() { self.vector(o, "Scale") } else { VecDist::Const([1.0; 3], 0) } },
            "ParticleModuleVelocityOverLifetime" => Module::VelocityOverLifetime { v: self.vector(o, "VelOverLife"), absolute: b(p, "Absolute", false), world },
            "ParticleModuleLocation" => Module::Location { d: self.vector(o, "StartLocation") },
            // Spell fidelity 2026-10-15; `OPENHL_CASCADE_LOCATION_EMITTER=0` leaves it blocked as
            // before (the emitter, and so the system, is not built).
            "ParticleModuleLocationEmitter" => Module::LocationEmitter {
                source: p.name("EmitterName").unwrap_or("None").to_owned(),
                sequential: tail(p.name("SelectionMethod")) == "ELESM_Sequential",
                inherit_vel: b(p, "InheritSourceVelocity", false),
                vel_scale: f(p, "InheritSourceVelocityScale", 1.0),
                inherit_rot: b(p, "bInheritSourceRotation", false),
                rot_scale: f(p, "InheritSourceRotationScale", 1.0),
            },
            "ParticleModuleLocationPrimitiveCylinder" => Module::Cylinder {
                radius: self.float(o, "StartRadius"),
                height: self.float(o, "StartHeight"),
                axis: match tail(p.name("HeightAxis")) {
                    "PMLPC_HEIGHTAXIS_X" => 0,
                    "PMLPC_HEIGHTAXIS_Y" => 1,
                    _ => 2,
                },
                start: self.vector(o, "StartLocation"),
                flags: flags(p),
                surface: b(p, "SurfaceOnly", false),
                velocity: b(p, "Velocity", false),
                velocity_scale: if p.strukt("VelocityScale").is_some() { self.float(o, "VelocityScale") } else { FloatDist::Const(1.0) },
                radial_velocity: b(p, "RadialVelocity", true),
            },
            "ParticleModuleLocationPrimitiveSphere" => Module::Sphere {
                radius: self.float(o, "StartRadius"),
                start: self.vector(o, "StartLocation"),
                flags: flags(p),
                surface: b(p, "SurfaceOnly", false),
                velocity: b(p, "Velocity", false),
                velocity_scale: if p.strukt("VelocityScale").is_some() { self.float(o, "VelocityScale") } else { FloatDist::Const(1.0) },
            },
            "ParticleModuleAccelerationConstant" => Module::AccelerationConstant { a: vec3(p.get("Acceleration")).unwrap_or([0.0; 3]), world },
            "ParticleModuleAcceleration" => Module::Acceleration { d: self.vector(o, "Acceleration"), world },
            "ParticleModuleAccelerationOverLifetime" => Module::AccelerationOverLifetime(self.vector(o, "AccelOverLife")),
            "ParticleModuleAccelerationDrag" => Module::Drag(if p.strukt("DragCoefficientRaw").is_some() { self.float(o, "DragCoefficientRaw") } else { self.legacy_float(o, "DragCoefficient") }),
            "ParticleModuleRotation" => Module::Rotation(self.float(o, "StartRotation")),
            "ParticleModuleRotationRate" => Module::RotationRate(self.float(o, "StartRotationRate")),
            "ParticleModuleRotationRateMultiplyLife" => Module::RotationRateMultiplyLife(self.float(o, "LifeMultiplier")),
            "ParticleModuleMeshRotation" => Module::MeshRotation(self.vector(o, "StartRotation")),
            "ParticleModuleMeshRotationRate" => Module::MeshRotationRate(self.vector(o, "StartRotationRate")),
            "ParticleModuleSubUV" => Module::SubUV(self.float(o, "SubImageIndex")),
            "ParticleModuleSubUVMovie" => Module::SubUVMovie { fps: if p.strukt("FrameRate").is_some() { self.float(o, "FrameRate") } else { FloatDist::Const(30.0) }, start_frame: num(p.get("StartingFrame")).unwrap_or(1) as i32, emitter_time: b(p, "bUseEmitterTime", false) },
            "ParticleModuleParameterDynamic" => {
                let mut params: [Option<(FloatDist, bool, bool)>; 4] = Default::default();
                for (k, s) in p.array("DynamicParams").unwrap_or(&[]).iter().filter_map(Value::as_struct).enumerate().take(4) {
                    let method = tail(s.name("ValueMethod"));
                    if !method.is_empty() && method != "EDPV_UserSet" {
                        self.unsupported.push(format!("{emitter}: ParameterDynamic {method}"));
                    }
                    let d = self.float_in(o, s.strukt("ParamValue"));
                    params[k] = Some((d, b(s, "bUseEmitterTime", false), b(s, "bSpawnTimeOnly", false)));
                }
                Module::Dynamic { params }
            }
            "ParticleModulePivotOffset" => Module::PivotOffset(vec2(p.get("PivotOffset")).unwrap_or([0.5, 0.5])),
            "ParticleModuleCameraOffset" => Module::CameraOffset { d: self.float(o, "CameraOffset"), spawn_only: b(p, "bSpawnTimeOnly", false) },
            "ParticleModuleKillHeight" => Module::KillHeight { height: self.float(o, "Height"), floor: b(p, "bFloor", false), absolute: b(p, "bAbsolute", false) },
            "ParticleModuleOrbit" => Module::Orbit { offset: self.vector(o, "OffsetAmount"), rotation: self.vector(o, "RotationAmount"), rate: self.vector(o, "RotationRateAmount") },
            "ParticleModuleLight" => Module::Light {
                color: if p.strukt("ColorScaleOverLife").is_some() { self.vector(o, "ColorScaleOverLife") } else { VecDist::Const([1.0; 3], 0) },
                brightness: if p.strukt("BrightnessOverLife").is_some() { self.float(o, "BrightnessOverLife") } else { FloatDist::Const(1.0) },
                radius: if p.strukt("RadiusScale").is_some() { self.float(o, "RadiusScale") } else { FloatDist::Const(1.0) },
                fraction: f(p, "SpawnFraction", 1.0),
            },
            "ParticleModuleCollision" => {
                let completion = tail(p.name("CollisionCompletionOption"));
                Module::Collision {
                    damping: self.vector(o, "DampingFactor"),
                    max: self.float(o, "MaxCollisions"),
                    kill: completion.is_empty() || completion == "EPCC_Kill",
                    freeze: completion.starts_with("EPCC_Freeze"),
                    delay: self.float(o, "DelayAmount"),
                }
            }
            "ParticleModuleEventGenerator" => Module::EventGenerator(
                p.array("Events")
                    .unwrap_or(&[])
                    .iter()
                    .filter_map(Value::as_struct)
                    .map(|e| EventGen {
                        kind: match tail(e.name("Type")) {
                            "EPET_Death" => 1,
                            "EPET_Collision" => 2,
                            "EPET_Spawn" => 0,
                            _ => 9,
                        },
                        name: e.name("CustomName").unwrap_or("").to_owned(),
                        frequency: num(e.get("Frequency")).unwrap_or(1) as i32,
                    })
                    .collect(),
            ),
            "ParticleModuleEventReceiverSpawn" => Module::EventReceiverSpawn {
                count: self.float(o, "SpawnCount"),
                kind: match tail(p.name("EventGeneratorType")) {
                    "EPET_Death" => 1,
                    "EPET_Collision" => 2,
                    "EPET_Spawn" => 0,
                    _ => 9,
                },
                name: p.name("EventName").unwrap_or("").to_owned(),
                inherit_velocity: b(p, "bInheritVelocity", false),
                velocity_scale: if p.strukt("InheritVelocityScale").is_some() { self.vector(o, "InheritVelocityScale") } else { VecDist::Const([1.0; 3], 0) },
            },
            "ParticleModuleOrientationAxisLock" => Module::AxisLock(match tail(p.name("LockAxisFlags")) {
                "EPAL_X" => 1,
                "EPAL_Y" => 2,
                "EPAL_Z" => 3,
                "EPAL_NEGATIVE_X" => 4,
                "EPAL_NEGATIVE_Y" => 5,
                "EPAL_NEGATIVE_Z" => 6,
                "EPAL_ROTATE_X" => 7,
                "EPAL_ROTATE_Y" => 8,
                "EPAL_ROTATE_Z" => 9,
                _ => 0,
            }),
            "ParticleModuleSpawnPerUnit" if ribbon_enabled() => Module::SpawnPerUnit {
                unit: f(p, "UnitScalar", 50.0).max(1e-3),
                per_unit: if p.strukt("SpawnPerUnit").is_some() { self.float(o, "SpawnPerUnit") } else { FloatDist::Const(0.0) },
                ignore_rate_moving: b(p, "bIgnoreSpawnRateWhenMoving", false),
                tolerance: f(p, "MovementTolerance", 0.1),
                process_rate: b(p, "bProcessSpawnRate", true),
            },
            "ParticleModuleTrailSource" if ribbon_enabled() => Module::TrailSource {
                emitter: (tail(p.name("SourceMethod")) == "PET2SRCM_Particle").then(|| p.name("SourceName").unwrap_or("None").to_owned()),
            },
            "ParticleModuleMeshMaterial" | "ParticleModuleTypeDataGpu" | "ParticleModuleTypeDataMesh" | "ParticleModuleTypeDataRibbon" | "ParticleModuleRequired" | "ParticleModuleSpawn" => return None,
            other => {
                // Decorative or engine-side modules (vector fields, attractors, KillBox, ...): the
                // emitter still draws without them.
                self.unsupported.push(format!("{emitter}: {other}"));
                return None;
            }
        })
    }

    /// A pre-raw `UDistributionFloat*` object property (old `AccelerationDrag.DragCoefficient`).
    fn legacy_float(&mut self, o: &Object, name: &str) -> FloatDist {
        let Some(d) = self.obj_at(o, o.props.object(name)) else { return FloatDist::Const(0.0) };
        match self.class(&d).as_str() {
            "DistributionFloatUniform" => FloatDist::Uniform(f(&d.props, "Min", 0.0), f(&d.props, "Max", 0.0)),
            "DistributionFloatConstantCurve" => FloatDist::Curve(curve(d.props.strukt("ConstantCurve"))),
            _ => FloatDist::Const(f(&d.props, "Constant", 0.0)),
        }
    }

    /// Modules that need what we do not build (skeletal sockets, `LocationEmitterDirect`, project
    /// modules): the emitter is left out.
    fn blocks_emitter(class: &str) -> bool {
        class.starts_with("ParticleModuleLocationBoneSocket")
            || class.starts_with("ParticleModuleLocationSkelVert")
            || (class.starts_with("ParticleModuleLocationEmitter") && (class != "ParticleModuleLocationEmitter" || !location_emitter_enabled()))
            || (!ribbon_enabled() && (class.starts_with("ParticleModuleTypeDataRibbon") || class.starts_with("ParticleModuleTrailSource")))
            || class.starts_with("ParticleModuleTypeDataBeam")
            || class.starts_with("ParticleModuleTypeDataAnimTrail")
            || !class.starts_with("ParticleModule")
    }

    fn lod(&mut self, o: &Object, emitter: &str) -> Result<Lod> {
        let p = &o.props;
        let mut lod = Lod { enabled: b(p, "bEnabled", true), ..Default::default() };
        let req = self.obj_at(o, p.object("RequiredModule")).context("no RequiredModule")?;
        lod.req = self.required(&req);
        if let Some(s) = self.obj_at(o, p.object("SpawnModule")) {
            lod.spawn = self.spawn(&s);
        }
        let mut refs: Vec<(ObjRef, usize)> = vec![];
        for m in p.array("Modules").unwrap_or(&[]).iter().filter_map(Value::as_object) {
            let Some(mo) = self.obj_at(o, Some(m)) else { continue };
            let class = self.class(&mo);
            if Self::blocks_emitter(&class) && b(&mo.props, "bEnabled", true) {
                bail!("{emitter}: {class} (not supported)");
            }
            if class == "ParticleModuleMeshMaterial" {
                let mats: Vec<Option<String>> = mo.props.array("MeshMaterials").unwrap_or(&[]).iter().map(|x| self.path_of(&mo, x.as_object())).collect();
                lod.mesh.get_or_insert_with(MeshType::default).materials = mats;
                continue;
            }
            if let Some(module) = self.module(&mo, emitter) {
                refs.push((mo.obj_ref(), lod.modules.len()));
                lod.modules.push(module);
            }
        }
        if let Some(td) = self.obj_at(o, p.object("TypeDataModule")) {
            let class = self.class(&td);
            match class.as_str() {
                "ParticleModuleTypeDataMesh" => {
                    let mats = lod.mesh.take().map(|m| m.materials).unwrap_or_default();
                    let mut m = self.mesh(&td);
                    m.materials = mats;
                    lod.mesh = Some(m);
                }
                "ParticleModuleTypeDataGpu" => lod.gpu = Some(self.gpu(&td, &refs)),
                "ParticleModuleTypeDataRibbon" if ribbon_enabled() => lod.ribbon = Some(ribbon_type(&td.props)),
                c => bail!("{emitter}: {c} (not supported)"),
            }
        }
        // A MeshMaterial module without mesh type data means nothing.
        if lod.mesh.as_ref().is_some_and(|m| m.mesh.is_none()) {
            lod.mesh = None;
        }
        Ok(lod)
    }
}

/// A `ParticleModuleTypeDataRibbon`'s properties (UE defaults where the cooker left them out).
pub fn ribbon_type(p: &Properties) -> RibbonType {
    let d = RibbonType::default();
    RibbonType {
        max_trails: num(p.get("MaxTrailCount")).map_or(d.max_trails, |n| n.max(1) as u32),
        max_in_trail: num(p.get("MaxParticleInTrailCount")).map_or(d.max_in_trail, |n| n.max(0) as u32),
        tiling_distance: f(p, "TilingDistance", 0.0).max(0.0),
        dead_on_deactivate: b(p, "bDeadTrailsOnDeactivate", true),
        render_axis: p.name("RenderAxis").map_or(d.render_axis, |n| tail(Some(n)).to_owned()),
    }
}

/// Decodes a cooked Cascade system package into a [`Plan`]. Decorative modules the runtime does not
/// model are left out (listed in [`Plan::unsupported`]); an emitter that cannot run without
/// what we do not build fails the system.
pub fn load_plan(p: &Provider, path: &str) -> Result<Plan> {
    let path = path.split('.').next().unwrap_or(path);
    let h = p.header_by_path(path)?;
    let idx = h.main_export().context("no exports")?;
    let class = p.class_name(&h, idx);
    if class != "ParticleSystem" {
        bail!("{path} is a {class}, not a ParticleSystem");
    }
    let o = Object::load(p, h.clone(), idx)?;
    let mut d = Dec::new(p);
    let props = &o.props;
    let mut plan = Plan {
        path: h.path.clone(),
        name: o.name().to_owned(),
        emitters: vec![],
        lod_distances: props.array("LODDistances").unwrap_or(&[]).iter().filter_map(Value::as_f32).collect(),
        warmup_time: f(props, "WarmupTime", 0.0),
        warmup_tick_rate: f(props, "WarmupTickRate", 0.0),
        unsupported: vec![],
    };
    let mut skipped = vec![];
    for e in props.array("Emitters").unwrap_or(&[]).iter().filter_map(Value::as_object) {
        let Some(eo) = d.obj_at(&o, Some(e)) else { continue };
        let name = eo.props.name("EmitterName").unwrap_or("Particle Emitter").to_owned();
        let mut lods = vec![];
        let mut err = None;
        for l in eo.props.array("LODLevels").unwrap_or(&[]).iter().filter_map(Value::as_object) {
            let Some(lo) = d.obj_at(&eo, Some(l)) else { continue };
            match d.lod(&lo, &name) {
                Ok(lod) => lods.push(lod),
                Err(e) => {
                    err = Some(e);
                    break;
                }
            }
        }
        match err {
            Some(e) => skipped.push(format!("{e:#}")),
            None if lods.is_empty() => skipped.push(format!("{name}: no LOD levels")),
            None => plan.emitters.push(EmitterPlan { name, lods }),
        }
    }
    // An emitter that needs what we do not build (skeletal sockets, another emitter's particles,
    // ribbons, HL's own Incendio module) leaves the whole system undrawn: half an effect in the
    // wrong place is worse than none (Spider impacts, Inferi fire, torch fire, classroom lights).
    if !skipped.is_empty() {
        bail!("{path}: needs what the Cascade runtime does not model ({})", skipped.join("; "));
    }
    plan.unsupported = std::mem::take(&mut d.unsupported);
    plan.unsupported.sort();
    plan.unsupported.dedup();
    if plan.emitters.is_empty() {
        bail!("{path}: no emitters");
    }
    Ok(plan)
}

/// `OPENHL_CASCADE_LOCATION_EMITTER=0`: `ParticleModuleLocationEmitter` blocks its emitter again (A/B).
pub fn location_emitter_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_CASCADE_LOCATION_EMITTER").is_ok_and(|v| v.trim() == "0"))
}
