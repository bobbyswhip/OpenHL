//! Cooked Niagara assets → plain data (see [`super`]).
//!
//! Layouts (UE4.27): everything below is tagged properties except
//! - `FNiagaraVariable(Base|WithOffset)`: native (`props.rs` reads them),
//! - `UNiagaraSystem`'s native tail: `int32 N` + N tagged `FNiagaraEmitterCompiledData`.
//!
//! Format reference: UE4.27 Niagara headers (`NiagaraSystem.h`, `NiagaraEmitter.h`,
//! `NiagaraScript.h`, `NiagaraDataSet.h`, `NiagaraCommon.h`), reimplemented.

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{Context, Result, bail};

use crate::props::{Properties, Value};
use crate::provider::Provider;
use crate::reader::Reader;
use crate::zen::{ObjRef, Object, PackageHeader};

/// A Niagara type, reduced to what the VM and renderers need.
#[derive(Clone, Debug, PartialEq)]
pub enum VarType {
    Float,
    Vec2,
    Vec3,
    Vec4,
    Color,
    Quat,
    Int,
    Bool,
    /// Enums are int32 in the VM.
    Enum(String),
    Matrix,
    /// `FNiagaraID` {int32 Index, int32 AcquireTag}.
    Id,
    /// `FNiagaraSpawnInfo` {int32 Count, float InterpStartDt, float IntervalDt, int32 SpawnGroup}.
    SpawnInfo,
    /// A data interface (class name).
    DataInterface(String),
    /// Anything else (struct path).
    Other(String),
}

impl VarType {
    fn from_typedef(p: &Provider, h: &PackageHeader, td: Option<&Properties>) -> VarType {
        let Some(td) = td else { return VarType::Other("?".into()) };
        let under = td.get("UnderlyingType").and_then(|v| match v {
            Value::UInt(u) => Some(*u),
            Value::Int(i) => Some(*i as u64),
            _ => None,
        });
        let class = td.object("ClassStructOrEnum").map(|i| p.resolve_package_index(h, i));
        let name = class.and_then(|c| p.obj_name(c)).unwrap_or_default();
        match (under, name.as_str()) {
            (_, "NiagaraFloat") => VarType::Float,
            (_, "Vector2D") => VarType::Vec2,
            (_, "Vector") => VarType::Vec3,
            (_, "Vector4") => VarType::Vec4,
            (_, "LinearColor") => VarType::Color,
            (_, "Quat") => VarType::Quat,
            (_, "NiagaraInt32") => VarType::Int,
            (_, "NiagaraBool") => VarType::Bool,
            (_, "Matrix") => VarType::Matrix,
            (_, "NiagaraID") => VarType::Id,
            (_, "NiagaraSpawnInfo") => VarType::SpawnInfo,
            (Some(1), n) => VarType::DataInterface(n.to_owned()),
            (Some(3), n) => VarType::Enum(n.to_owned()),
            (_, n) => VarType::Other(n.to_owned()),
        }
    }

    /// (float components, int32 components) in a data set / parameter store.
    pub fn components(&self) -> (usize, usize) {
        match self {
            VarType::Float => (1, 0),
            VarType::Vec2 => (2, 0),
            VarType::Vec3 => (3, 0),
            VarType::Vec4 | VarType::Color | VarType::Quat => (4, 0),
            VarType::Matrix => (16, 0),
            VarType::Int | VarType::Bool | VarType::Enum(_) => (0, 1),
            VarType::Id => (0, 2),
            VarType::SpawnInfo => (2, 2),
            VarType::DataInterface(_) | VarType::Other(_) => (0, 0),
        }
    }

    /// Byte size in a parameter store (CPU, unpadded).
    pub fn byte_size(&self) -> usize {
        let (f, i) = self.components();
        (f + i) * 4
    }
}

#[derive(Clone, Debug)]
pub struct Var {
    pub name: String,
    pub ty: VarType,
    /// `VarData` (default value bytes), when cooked.
    pub data: Vec<u8>,
}

fn bytes_of(v: Option<&Value>) -> Vec<u8> {
    match v {
        Some(Value::Array(a)) => a.iter().filter_map(|x| if let Value::Byte(b) = x { Some(*b) } else { None }).collect(),
        _ => vec![],
    }
}

fn read_var(p: &Provider, h: &PackageHeader, v: &Value) -> Option<Var> {
    let s = v.as_struct()?;
    Some(Var { name: s.name("Name")?.to_owned(), ty: VarType::from_typedef(p, h, s.strukt("TypeDef")), data: bytes_of(s.get("VarData")) })
}

fn u(v: Option<&Value>) -> Option<u32> {
    match v? {
        Value::UInt(x) => Some(*x as u32),
        Value::Int(x) => Some(*x as u32),
        _ => None,
    }
}

fn enum_tail(v: Option<&str>) -> String {
    v.map(|s| s.rsplit("::").next().unwrap_or(s).to_owned()).unwrap_or_default()
}

/// A data set's compiled layout (`FNiagaraDataSetCompiledData`).
#[derive(Clone, Debug, Default)]
pub struct DataSetLayout {
    pub vars: Vec<LayoutVar>,
    pub float_components: u32,
    pub int_components: u32,
}

#[derive(Clone, Debug)]
pub struct LayoutVar {
    pub var: Var,
    /// Component indices (absolute) of each float / int32 field, in the struct's field order.
    pub floats: Vec<u32>,
    pub ints: Vec<u32>,
}

impl DataSetLayout {
    fn read(p: &Provider, h: &PackageHeader, s: &Properties) -> DataSetLayout {
        let vars = s.array("Variables").unwrap_or(&[]);
        let layouts = s.array("VariableLayouts").unwrap_or(&[]);
        let mut out = DataSetLayout { vars: vec![], float_components: u(s.get("TotalFloatComponents")).unwrap_or(0), int_components: u(s.get("TotalInt32Components")).unwrap_or(0) };
        for (v, l) in vars.iter().zip(layouts) {
            let Some(var) = read_var(p, h, v) else { continue };
            let Some(l) = l.as_struct() else { continue };
            let fs = u(l.get("FloatComponentStart")).unwrap_or(0);
            let is = u(l.get("Int32ComponentStart")).unwrap_or(0);
            let li = l.strukt("LayoutInfo");
            let offs = |n: &str| -> Vec<u32> { li.and_then(|li| li.array(n)).unwrap_or(&[]).iter().filter_map(|x| u(Some(x))).collect() };
            let floats = offs("FloatComponentRegisterOffsets").into_iter().map(|o| fs + o).collect();
            let ints = offs("Int32ComponentRegisterOffsets").into_iter().map(|o| is + o).collect();
            out.vars.push(LayoutVar { var, floats, ints });
        }
        out
    }

    pub fn find(&self, name: &str) -> Option<&LayoutVar> {
        self.vars.iter().find(|v| v.var.name == name)
    }
}

/// A curve-style data interface, sampled through its cooked LUT (what CPU `SampleCurve`
/// uses in cooked builds; the rich-curve keys are stripped).
#[derive(Clone, Debug, Default)]
pub struct CurveLut {
    /// Values per sample (1 float curve, 3 vector, 4 colour).
    pub width: usize,
    pub lut: Vec<f32>,
    pub min_time: f32,
    pub inv_range: f32,
    pub samples_minus_one: f32,
}

impl CurveLut {
    /// `UNiagaraDataInterfaceCurveBase::SampleLUT` (linear between LUT entries, clamped).
    pub fn sample(&self, t: f32, out: &mut [f32]) {
        let n = self.lut.len().checked_div(self.width).unwrap_or(0);
        if n == 0 {
            out.iter_mut().for_each(|x| *x = 0.0);
            return;
        }
        let x = ((t - self.min_time) * self.inv_range).clamp(0.0, 1.0) * self.samples_minus_one.max(0.0);
        let i0 = (x.floor() as usize).min(n - 1);
        let i1 = (i0 + 1).min(n - 1);
        let f = x - x.floor();
        for (k, o) in out.iter_mut().enumerate().take(self.width) {
            let a = self.lut[i0 * self.width + k];
            let b = self.lut[i1 * self.width + k];
            *o = a + (b - a) * f;
        }
    }
}

/// A 2D/3D RGBA float grid (vector fields; data-interface textures, downsampled).
#[derive(Clone, Debug, Default)]
pub struct Grid {
    pub size: [u32; 3],
    pub texels: Arc<Vec<[f32; 4]>>,
}

impl Grid {
    /// Trilinear sample at normalised `uvw`, wrapping or clamping per axis.
    pub fn sample(&self, uvw: [f32; 3], wrap: [bool; 3]) -> [f32; 4] {
        let [w, h, d] = self.size;
        if self.texels.is_empty() || w == 0 || h == 0 || d == 0 {
            return [0.0; 4];
        }
        let axis = |u: f32, n: u32, wrap: bool| -> (usize, usize, f32) {
            let x = u * n as f32 - 0.5;
            if wrap {
                let f = x - x.floor();
                let i0 = (x.floor() as i64).rem_euclid(n as i64) as usize;
                (i0, (i0 + 1) % n as usize, f)
            } else {
                let x = x.clamp(0.0, (n - 1) as f32);
                let i0 = x.floor() as usize;
                (i0, (i0 + 1).min(n as usize - 1), x - i0 as f32)
            }
        };
        let (x0, x1, fx) = axis(uvw[0], w, wrap[0]);
        let (y0, y1, fy) = axis(uvw[1], h, wrap[1]);
        let (z0, z1, fz) = axis(uvw[2], d, wrap[2]);
        let at = |x: usize, y: usize, z: usize| self.texels[(z * h as usize + y) * w as usize + x];
        let lerp = |a: [f32; 4], b: [f32; 4], t: f32| [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t, a[3] + (b[3] - a[3]) * t];
        let plane = |z: usize| lerp(lerp(at(x0, y0, z), at(x1, y0, z), fx), lerp(at(x0, y1, z), at(x1, y1, z), fx), fy);
        lerp(plane(z0), plane(z1), fz)
    }
}

#[derive(Clone, Debug)]
pub enum DataInterface {
    Curve(CurveLut),
    /// `UNiagaraDataInterfaceVectorField` over a cooked `UVectorFieldStatic` (half4 texels).
    VectorField { grid: Arc<Grid>, min: [f32; 3], max: [f32; 3], tile: [bool; 3] },
    /// `UNiagaraDataInterfaceTexture` (decoded at ≤ 256 px).
    Texture(Arc<Grid>),
    /// `UNiagaraDataInterfaceParticleRead`: reads another (or its own) emitter's particles by
    /// index / persistent ID (`EmitterName`, the source emitter's unique name).
    ParticleRead { emitter: String },
    /// Anything we don't model yet (class name): its functions return zeros.
    Other(String),
}

impl DataInterface {
    /// Short description (dev tools).
    pub fn kind(&self) -> String {
        match self {
            DataInterface::Curve(c) => format!("Curve{}", c.width),
            DataInterface::VectorField { grid, .. } => format!("VectorField{:?}", grid.size),
            DataInterface::Texture(g) => format!("Texture{:?}", g.size),
            DataInterface::ParticleRead { .. } => "NiagaraDataInterfaceParticleRead".into(),
            DataInterface::Other(c) => c.clone(),
        }
    }
}

type GridEntry =(Arc<Grid>, [f32; 3], [f32; 3]);

/// Process-wide cache of decoded fields/textures (many emitters share `TilingCurl32` etc.).
fn shared_grid(key: &str, load: impl FnOnce() -> Option<(Grid, [f32; 3], [f32; 3])>) -> Option<GridEntry> {
    static CACHE: std::sync::Mutex<Option<HashMap<String, Option<GridEntry>>>> = std::sync::Mutex::new(None);
    if let Some(v) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).get(key) {
        return v.clone();
    }
    let v = load().map(|(g, mn, mx)| (Arc::new(g), mn, mx));
    CACHE.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(key.to_owned(), v.clone());
    v
}

/// A cooked `UVectorFieldStatic`: size, bounds and its `SourceData` (FFloat16Color texels).
fn load_vector_field(p: &Provider, r: ObjRef) -> Option<(Grid, [f32; 3], [f32; 3])> {
    let o = Object::load_ref(p, r).ok()?;
    let size = [o.props.i32("SizeX")? as u32, o.props.i32("SizeY")? as u32, o.props.i32("SizeZ")? as u32];
    let (min, max) = match o.props.get("Bounds") {
        Some(Value::Box { min, max, .. }) => (*min, *max),
        _ => ([-100.0; 3], [100.0; 3]),
    };
    let mut rd = Reader::at(&o.bytes, o.native_pos);
    let bh = crate::decode::bulk::read_header(&mut rd, &o.header).ok()?;
    let data = crate::decode::bulk::read_payload(p, &o.header, &bh, &o.bytes).ok()?;
    let n = (size[0] * size[1] * size[2]) as usize;
    if data.len() < n * 8 {
        return None;
    }
    let half = crate::decode::staticmesh::half;
    let texels = data.as_chunks::<8>().0.iter().take(n).map(|c| [half(u16::from_le_bytes([c[0], c[1]])), half(u16::from_le_bytes([c[2], c[3]])), half(u16::from_le_bytes([c[4], c[5]])), half(u16::from_le_bytes([c[6], c[7]]))]).collect();
    Some((Grid { size, texels: Arc::new(texels) }, min, max))
}

/// A data-interface texture, decoded from its smallest mip at least 64 px (≤ 256 px).
fn load_di_texture(p: &Provider, r: ObjRef) -> Option<Grid> {
    let o = Object::load_ref(p, r).ok()?;
    let t = crate::decode::texture::decode_object(p, &o).ok()?;
    let mip = t.mips.iter().filter(|m| !m.data.is_empty()).find(|m| m.width <= 256 && m.height <= 256).or_else(|| t.mips.iter().rev().find(|m| !m.data.is_empty()))?;
    let img = crate::decode::bcn::decode_level(&t.pixel_format, mip.width, mip.height, &mip.data)?;
    let texels = img.d.as_chunks::<4>().0.iter().map(|c| [c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0, c[3] as f32 / 255.0]).collect();
    Some(Grid { size: [img.w, img.h, 1], texels: Arc::new(texels) })
}

/// `FVMExternalFunctionBindingInfo`.
#[derive(Clone, Debug)]
pub struct ExtFn {
    pub name: String,
    pub owner: String,
    /// One bool per input (true = the input is a constant).
    pub inputs: usize,
    pub outputs: usize,
    pub specifiers: Vec<(String, String)>,
}

/// `OPENHL_NIAGARA_RIP_FILL=0`: a script's `Constants.*` parameters keep only the cooked
/// execution store's values (before rc93). On: a constant the execution store left zero takes the
/// script's `RapidIterationParameters` value of the same name, as UE fills the execution store from
/// them at load when the cook didn't bake the constants into literals. HL's wall torch
/// (`VFX_NS_Fire_Torch_Med`) cooks every `Constants.VFX_NE_Flame_Spriteless.*` range / curve scale as
/// 0 in the execution store (its loop duration came out one tick, its sprite size NaN).
pub fn rapid_iteration_fill_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    match RIP_FILL_OVERRIDE.load(std::sync::atomic::Ordering::Relaxed) {
        1 => true,
        2 => false,
        _ => *ON.get_or_init(|| !std::env::var("OPENHL_NIAGARA_RIP_FILL").is_ok_and(|v| v.trim() == "0")),
    }
}

/// Research override of [`rapid_iteration_fill_enabled`] (0 = the env default, 1 = on, 2 = off),
/// for A/B loads in one process (`niagara_probe ripdiff`).
pub static RIP_FILL_OVERRIDE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// Constants filled from rapid-iteration parameters so far in this process (`niagara_probe ripdiff`).
pub static RIP_FILLED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Their names, `<script>/<param>`, while [`RIP_FILL_LOG`] is on.
pub static RIP_FILL_LOG: std::sync::Mutex<Option<Vec<String>>> = std::sync::Mutex::new(None);

/// Copies `rip`'s value into every all-zero `Constants.*` parameter of `exec` with the same name and
/// size ([`rapid_iteration_fill_enabled`]). Returns how many were filled.
pub fn fill_from_rapid_iteration(exec: &mut ParamStore, rip: &ParamStore) -> usize {
    let mut n = 0;
    for (name, ty, off) in exec.params.clone() {
        if !name.starts_with("Constants.") || matches!(ty, VarType::DataInterface(_)) {
            continue;
        }
        let size = ty.byte_size();
        let Some((_, rty, roff)) = rip.params.iter().find(|(rn, ..)| *rn == name) else { continue };
        if rty.byte_size() != size || size == 0 {
            continue;
        }
        let (Some(dst), Some(src)) = (exec.data.get(off..off + size), rip.data.get(*roff..*roff + size)) else { continue };
        if dst.iter().all(|b| *b == 0) && src.iter().any(|b| *b != 0) {
            let src = src.to_vec();
            if let Ok(mut log) = RIP_FILL_LOG.lock()
                && let Some(v) = log.as_mut()
            {
                let val = if size == 4 { format!("{}", f32::from_le_bytes([src[0], src[1], src[2], src[3]])) } else { format!("{} B", size) };
                v.push(format!("{name} = {val}"));
            }
            exec.data[off..off + size].copy_from_slice(&src);
            n += 1;
        }
    }
    RIP_FILLED.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
    n
}

/// A parameter store (`FNiagaraParameterStore` / `FNiagaraScriptExecutionParameterStore`).
#[derive(Clone, Debug, Default)]
pub struct ParamStore {
    /// (name, type, byte offset) — data interfaces' offsets index `data_interfaces`.
    pub params: Vec<(String, VarType, usize)>,
    pub data: Vec<u8>,
    pub data_interfaces: Vec<Arc<DataInterface>>,
}

impl ParamStore {
    /// By name, exact first, then case-insensitively as UE's `FName` compares (OpenHL, ambvol:
    /// `VFX_NS_AMB_Bees` reads `User.Spawnrate` from a `User.spawnRate` parameter, and
    /// `BP_VFX_Container` sets `User.Spawnrate` on systems that declare `User.spawnRate`).
    pub fn offset(&self, name: &str) -> Option<(usize, &VarType)> {
        self.params.iter().find(|(n, ..)| n == name).or_else(|| self.params.iter().find(|(n, ..)| n.eq_ignore_ascii_case(name))).map(|(_, t, o)| (*o, t))
    }
}

#[derive(Clone, Debug)]
pub struct Script {
    pub name: String,
    /// `ENiagaraScriptUsage` tail (`SystemSpawnScript`, `ParticleUpdateScript`, ...).
    pub usage: String,
    pub bytecode: Vec<u8>,
    pub num_temp_registers: usize,
    pub literals: Vec<u8>,
    pub num_user_ptrs: usize,
    pub attributes: Vec<Var>,
    pub params: ParamStore,
    pub functions: Vec<ExtFn>,
    /// `DataInterfaceInfo` names (same order as `params.data_interfaces`), with their user
    /// pointer index (≥ 0 = a `User.` data interface bound from the instance).
    pub di_names: Vec<(String, i32)>,
    /// Compile tags (GPU scripts keep their trimmed constants here).
    pub compile_tags: Vec<Var>,
    /// Native bytes after the tagged properties (GPU scripts: the shader map reference).
    pub native: Vec<u8>,
    /// GPU scripts: the package's name map (the frozen shader map's script names index it,
    /// e.g. the attributes a particle-read data interface reads).
    pub names: Arc<Vec<String>>,
}

impl Script {
    pub fn has_vm(&self) -> bool {
        !self.bytecode.is_empty()
    }
}

#[derive(Clone, Debug, Default)]
pub struct Renderer {
    /// `NiagaraSpriteRendererProperties` → "sprite", ribbon, mesh, light, component, ...
    pub kind: String,
    pub class: String,
    /// The renderer's tagged properties (defaults where absent).
    pub props: Properties,
    /// Material package path (sprite / ribbon) or mesh override materials.
    pub material: Option<String>,
    /// Mesh renderers: mesh package paths.
    pub meshes: Vec<String>,
    /// Mesh renderers with `bOverrideMaterials`: per mesh material slot, HL's replacement
    /// (`OverrideMaterials[k].ExplicitMat`); `None` keeps the mesh's own material.
    pub override_materials: Vec<Option<String>>,
    /// Attribute bindings: renderer slot (`PositionBinding` → "Position") → data-set variable name
    /// (with [`Renderer::source_emitter`]: the emitter-level parameter, e.g.
    /// `VFX_NE_Flame_Spriteless.Position`).
    pub bindings: HashMap<String, String>,
    /// `SourceMode = Emitter`: one sprite / mesh from the emitter's own parameters (the system
    /// data set), not from particles — HL's "spriteless" torch and brazier flames.
    pub source_emitter: bool,
    /// For resolving object refs inside `props`.
    pub header: Option<Arc<PackageHeader>>,
}

#[derive(Clone, Debug)]
pub struct Emitter {
    /// Handle name (the system's namespace for this emitter, e.g. `VFX_NE_Foo`).
    pub name: String,
    pub enabled: bool,
    pub gpu: bool,
    pub local_space: bool,
    pub interpolated_spawn: bool,
    pub spawn: Option<Script>,
    pub update: Option<Script>,
    /// GPU emitters: the combined compute script (no bytecode, but compile tags/params).
    pub gpu_script: Option<Script>,
    pub renderers: Vec<Renderer>,
    /// Particle data set.
    pub layout: DataSetLayout,
    /// System data-set names this emitter's spawn infos are read from.
    pub spawn_attributes: Vec<String>,
    pub props: Properties,
    /// Requires persistent IDs (ribbons with `RibbonLinkOrder`, ...).
    pub requires_ids: bool,
    /// `EmitterHandles[k].Id`: what event handlers name as their `SourceEmitterID`.
    pub handle_id: [u8; 16],
    /// Event data sets this emitter's scripts write (`*ScriptProps.EventGenerators`).
    pub event_generators: Vec<EventGenerator>,
    /// `EventHandlerScriptProps`: scripts run per event another (or this) emitter wrote.
    pub event_handlers: Vec<EventHandler>,
}

/// One event data set an emitter's update (or spawn) script writes (`FNiagaraEventGeneratorProperties`).
#[derive(Clone, Debug)]
pub struct EventGenerator {
    pub id: String,
    /// Written by the spawn script / the update script (one data set either way; an interpolated
    /// spawn script carries the update's writes too).
    pub spawn: bool,
    pub update: bool,
    pub max_per_frame: i32,
    pub layout: DataSetLayout,
}

/// `FNiagaraEventScriptProperties`.
#[derive(Clone, Debug)]
pub struct EventHandler {
    pub script: Option<Script>,
    /// `EScriptExecutionMode`: `EveryParticle`, `SpawnedParticles` or `SingleParticle`.
    pub mode: String,
    pub spawn_number: u32,
    pub max_events_per_frame: u32,
    pub source_emitter: [u8; 16],
    pub source_event: String,
    pub random_spawn_number: bool,
    pub min_spawn_number: u32,
}

#[derive(Clone, Debug)]
pub struct System {
    pub path: String,
    pub name: String,
    pub emitters: Vec<Emitter>,
    pub spawn: Option<Script>,
    pub update: Option<Script>,
    /// System instance data set (persistent `System.*` / `<Emitter>.*` attributes).
    pub layout: DataSetLayout,
    /// Per-instance parameter data sets fed to the system scripts (`Engine.*`, `User.*`).
    pub spawn_instance_params: DataSetLayout,
    pub update_instance_params: DataSetLayout,
    /// User parameters (`User.*`) and their defaults.
    pub user: ParamStore,
    pub warmup_time: f32,
    pub warmup_ticks: i32,
    pub warmup_delta: f32,
    pub fixed_bounds: Option<([f32; 3], [f32; 3])>,
    /// The system's `UNiagaraEffectType` package (HL's scalability tiers per kind of effect).
    pub effect_type: Option<String>,
    pub props: Properties,
    /// A Cascade system ([`crate::cascade`]): simulated by its own CPU runtime; the emitters above
    /// are script-less and only carry its renderers and particle layout.
    pub cascade: Option<Arc<crate::cascade::asset::Plan>>,
}

/// Parses `int32 N` + N tagged structs (`UNiagaraSystem::Serialize`'s emitter compiled data).
fn system_native(o: &Object) -> Result<Vec<Properties>> {
    let mut r = Reader::at(&o.bytes, o.native_pos);
    let n = r.i32()?;
    let mut out = vec![];
    for _ in 0..n.max(0) {
        out.push(crate::props::read_tagged(&mut r, &o.header.names)?);
    }
    Ok(out)
}

struct Ctx<'a> {
    p: &'a Provider,
    h: Arc<PackageHeader>,
    di_cache: HashMap<ObjRef, Arc<DataInterface>>,
}

impl Ctx<'_> {
    fn load(&self, i: i32) -> Option<Object> {
        let r = self.p.resolve_package_index(&self.h, i);
        Object::load_ref(self.p, r).ok()
    }

    fn data_interface(&mut self, i: i32) -> Arc<DataInterface> {
        let r = self.p.resolve_package_index(&self.h, i);
        if let Some(d) = self.di_cache.get(&r) {
            return d.clone();
        }
        let d = Arc::new(match Object::load_ref(self.p, r) {
            Ok(o) => {
                let class = self.p.class_name(&o.header, o.index);
                let width = match class.as_str() {
                    "NiagaraDataInterfaceCurve" => 1,
                    "NiagaraDataInterfaceVector2DCurve" => 2,
                    "NiagaraDataInterfaceVectorCurve" => 3,
                    "NiagaraDataInterfaceVector4Curve" | "NiagaraDataInterfaceColorCurve" => 4,
                    _ => 0,
                };
                if width > 0 {
                    let lut: Vec<f32> = o.props.array("ShaderLUT").unwrap_or(&[]).iter().filter_map(Value::as_f32).collect();
                    let min_time = o.props.f32("LUTMinTime").unwrap_or(0.0);
                    let inv_range = o.props.f32("LUTInvTimeRange").unwrap_or(1.0);
                    let smo = o.props.f32("LUTNumSamplesMinusOne").unwrap_or(lut.len().checked_div(width).unwrap_or(0).saturating_sub(1) as f32);
                    DataInterface::Curve(CurveLut { width, lut, min_time, inv_range, samples_minus_one: smo })
                } else if class == "NiagaraDataInterfaceVectorField" {
                    let tile = [o.props.bool("bTileX").unwrap_or(false), o.props.bool("bTileY").unwrap_or(false), o.props.bool("bTileZ").unwrap_or(false)];
                    let field = o.props.object("Field").map(|i| o.resolve(self.p, i)).filter(|r| matches!(r, ObjRef::Export { .. }));
                    let loaded = field.and_then(|r| {
                        let key = self.p.obj_package_path(r)?;
                        shared_grid(&key, || load_vector_field(self.p, r))
                    });
                    match loaded {
                        Some((grid, min, max)) => DataInterface::VectorField { grid, min, max, tile },
                        // No field assigned: UE samples a zero field over unit bounds.
                        None => DataInterface::VectorField { grid: Arc::new(Grid::default()), min: [-1.0; 3], max: [1.0; 3], tile },
                    }
                } else if class == "NiagaraDataInterfaceTexture" {
                    let tex = o.props.object("Texture").map(|i| o.resolve(self.p, i)).filter(|r| matches!(r, ObjRef::Export { .. }));
                    let grid = tex.and_then(|r| {
                        let key = self.p.obj_package_path(r)?;
                        shared_grid(&key, || load_di_texture(self.p, r).map(|g| (g, [0.0; 3], [1.0; 3]))).map(|(g, ..)| g)
                    });
                    DataInterface::Texture(grid.unwrap_or_default())
                } else if class == "NiagaraDataInterfaceParticleRead" {
                    DataInterface::ParticleRead { emitter: o.props.get("EmitterName").and_then(Value::as_str).unwrap_or("").to_owned() }
                } else {
                    DataInterface::Other(class)
                }
            }
            Err(_) => DataInterface::Other("?".into()),
        });
        self.di_cache.insert(r, d.clone());
        d
    }

    fn param_store(&mut self, s: Option<&Properties>) -> ParamStore {
        let Some(s) = s else { return ParamStore::default() };
        let mut out = ParamStore { data: bytes_of(s.get("ParameterData")), ..Default::default() };
        for v in s.array("SortedParameterOffsets").unwrap_or(&[]) {
            let Some(st) = v.as_struct() else { continue };
            let Some(name) = st.name("Name") else { continue };
            let ty = VarType::from_typedef(self.p, &self.h, st.strukt("TypeDef"));
            let off = st.i32("Offset").unwrap_or(0).max(0) as usize;
            out.params.push((name.to_owned(), ty, off));
        }
        for v in s.array("DataInterfaces").unwrap_or(&[]) {
            let d = v.as_object().map(|i| self.data_interface(i)).unwrap_or_else(|| Arc::new(DataInterface::Other("null".into())));
            out.data_interfaces.push(d);
        }
        out
    }

    fn script(&mut self, i: Option<i32>) -> Option<Script> {
        let o = self.load(i?)?;
        let props = &o.props;
        let vm = props.strukt("CachedScriptVM");
        let mut s = Script {
            name: o.name().to_owned(),
            usage: enum_tail(props.name("Usage")),
            bytecode: vm.map(|vm| bytes_of(vm.get("ByteCode"))).unwrap_or_default(),
            num_temp_registers: vm.and_then(|vm| vm.i32("NumTempRegisters")).unwrap_or(0).max(0) as usize,
            literals: vm.map(|vm| bytes_of(vm.get("ScriptLiterals"))).unwrap_or_default(),
            num_user_ptrs: vm.and_then(|vm| vm.i32("NumUserPtrs")).unwrap_or(0).max(0) as usize,
            attributes: vec![],
            params: ParamStore::default(),
            functions: vec![],
            di_names: vec![],
            compile_tags: vec![],
            native: if props.name("Usage").is_some_and(|u| u.ends_with("ParticleGPUComputeScript")) { o.bytes[o.native_pos..].to_vec() } else { vec![] },
            names: if props.name("Usage").is_some_and(|u| u.ends_with("ParticleGPUComputeScript")) { Arc::new(self.h.names.clone()) } else { Arc::default() },
        };
        if s.usage.is_empty() {
            s.usage = "ParticleSpawnScript".into(); // the enum's default (value 0) isn't serialized
        }
        // Script props are relative to their own package (same as the system's).
        s.params = self.param_store(props.strukt("ScriptExecutionParamStore"));
        if rapid_iteration_fill_enabled() {
            let rip = self.param_store(props.strukt("RapidIterationParameters"));
            fill_from_rapid_iteration(&mut s.params, &rip);
        }
        if let Some(vm) = vm {
            s.attributes = vm.array("Attributes").unwrap_or(&[]).iter().filter_map(|v| read_var(self.p, &self.h, v)).collect();
            for f in vm.array("CalledVMExternalFunctions").unwrap_or(&[]) {
                let Some(f) = f.as_struct() else { continue };
                let specifiers = f
                    .array("FunctionSpecifiers")
                    .unwrap_or(&[])
                    .iter()
                    .filter_map(|x| x.as_struct())
                    .map(|x| (x.name("Key").unwrap_or("").to_owned(), x.name("Value").unwrap_or("").to_owned()))
                    .collect();
                s.functions.push(ExtFn {
                    name: f.name("Name").unwrap_or("").to_owned(),
                    owner: f.name("OwnerName").unwrap_or("").to_owned(),
                    inputs: f.array("InputParamLocations").map_or(0, <[Value]>::len),
                    outputs: f.i32("NumOutputs").unwrap_or(0).max(0) as usize,
                    specifiers,
                });
            }
            for d in vm.array("DataInterfaceInfo").unwrap_or(&[]) {
                let Some(d) = d.as_struct() else { continue };
                s.di_names.push((d.name("Name").unwrap_or("").to_owned(), d.i32("UserPtrIdx").unwrap_or(-1)));
            }
            for t in vm.array("CompileTags").unwrap_or(&[]) {
                if let Some(v) = t.as_struct().and_then(|t| t.get("Variable")).and_then(|v| read_var(self.p, &self.h, v)) {
                    s.compile_tags.push(v);
                }
            }
        }
        Some(s)
    }

    fn renderer(&mut self, i: i32) -> Option<Renderer> {
        let o = self.load(i)?;
        let class = self.p.class_name(&o.header, o.index);
        let kind = match class.as_str() {
            "NiagaraSpriteRendererProperties" => "sprite",
            "NiagaraRibbonRendererProperties" => "ribbon",
            "NiagaraMeshRendererProperties" => "mesh",
            "NiagaraLightRendererProperties" => "light",
            "NiagaraComponentRendererProperties" => "component",
            _ => "other",
        }
        .to_owned();
        let props = (*o.props).clone();
        let obj_path = |i: i32| self.p.obj_package_path(self.p.resolve_package_index(&o.header, i));
        let material = props.object("Material").and_then(obj_path);
        let mut meshes = vec![];
        for m in props.array("Meshes").unwrap_or(&[]) {
            if let Some(path) = m.as_struct().and_then(|m| m.object("Mesh")).and_then(obj_path) {
                meshes.push(path);
            }
        }
        if let Some(path) = props.object("ParticleMesh").and_then(obj_path) {
            meshes.push(path);
        }
        let override_materials = if props.bool("bOverrideMaterials").unwrap_or(false) {
            props.array("OverrideMaterials").unwrap_or(&[]).iter().map(|m| m.as_struct().and_then(|m| m.object("ExplicitMat")).and_then(obj_path)).collect()
        } else {
            vec![]
        };
        let source_emitter = enum_tail(props.name("SourceMode")) == "Emitter";
        let mut bindings = HashMap::new();
        for prop in &props.0 {
            let Some(slot) = prop.name.strip_suffix("Binding") else { continue };
            let Some(b) = prop.value.as_struct() else { continue };
            let var = if source_emitter { b.strukt("ParamMapVariable").and_then(|v| v.name("Name")) } else { None }.or_else(|| b.strukt("DataSetVariable").and_then(|v| v.name("Name")));
            if let Some(var) = var {
                bindings.insert(slot.to_owned(), var.to_owned());
            }
        }
        Some(Renderer { kind, class, props, material, meshes, override_materials, bindings, source_emitter, header: Some(o.header.clone()) })
    }
}

/// Default data-set attribute a renderer slot reads when the binding wasn't customised.
pub fn default_binding(slot: &str) -> &'static str {
    match slot {
        "Position" => "Position",
        "Color" => "Color",
        "Velocity" => "Velocity",
        "SpriteRotation" => "SpriteRotation",
        "SpriteSize" => "SpriteSize",
        "SpriteFacing" => "SpriteFacing",
        "SpriteAlignment" => "SpriteAlignment",
        "SubImageIndex" => "SubImageIndex",
        "DynamicMaterial" => "DynamicMaterialParameter",
        "DynamicMaterial1" => "DynamicMaterialParameter1",
        "DynamicMaterial2" => "DynamicMaterialParameter2",
        "DynamicMaterial3" => "DynamicMaterialParameter3",
        "CameraOffset" => "CameraOffset",
        "UVScale" => "UVScale",
        "MaterialRandom" => "MaterialRandom",
        "NormalizedAge" => "NormalizedAge",
        "RibbonWidth" => "RibbonWidth",
        "RibbonTwist" => "RibbonTwist",
        "RibbonFacing" => "RibbonFacing",
        "RibbonId" => "RibbonID",
        "RibbonLinkOrder" => "RibbonLinkOrder",
        "RibbonUVDistance" => "RibbonUVDistance",
        "Mesh Orientation" | "MeshOrientation" => "MeshOrientation",
        "Scale" => "Scale",
        "LightRadius" => "LightRadius",
        "LightExponent" => "LightExponent",
        "LightRenderingEnabled" => "LightRenderingEnabled",
        "VolumetricScattering" => "LightVolumetricScattering",
        "RendererVisibilityTag" => "VisibilityTag",
        "MeshIndex" => "MeshIndex",
        _ => "",
    }
}

impl Renderer {
    /// The particle attribute this renderer reads for `slot` ("Position", "Color", ...).
    /// Borrowed: the renderers call this ~12 times per emitter per frame.
    pub fn binding(&self, slot: &str) -> &str {
        self.bindings.get(slot).map_or_else(|| default_binding(slot), String::as_str)
    }
    pub fn enum_prop(&self, name: &str) -> String {
        enum_tail(self.props.name(name))
    }
}

/// Decodes a Niagara system package.
pub fn load_system(p: &Provider, path: &str) -> Result<System> {
    let path = path.split('.').next().unwrap_or(path);
    let h = p.header_by_path(path)?;
    let idx = h.main_export().context("no exports")?;
    let class = p.class_name(&h, idx);
    // A Cascade system (the level layer's `P_*` placements) runs on `crate::cascade`.
    if class == "ParticleSystem" {
        return crate::cascade::load_system(p, path);
    }
    if class != "NiagaraSystem" {
        bail!("{path} is a {class}, not a NiagaraSystem");
    }
    let o = Object::load(p, h.clone(), idx)?;
    let mut cx = Ctx { p, h: h.clone(), di_cache: HashMap::new() };
    let props = (*o.props).clone();
    let compiled = props.strukt("SystemCompiledData");
    let emitter_compiled = system_native(&o).unwrap_or_default();
    let mut sys = System {
        path: h.path.clone(),
        name: o.name().to_owned(),
        emitters: vec![],
        spawn: cx.script(props.object("SystemSpawnScript")),
        update: cx.script(props.object("SystemUpdateScript")),
        layout: compiled.and_then(|c| c.strukt("DataSetCompiledData")).map(|s| DataSetLayout::read(p, &h, s)).unwrap_or_default(),
        spawn_instance_params: compiled.and_then(|c| c.strukt("SpawnInstanceParamsDataSetCompiledData")).map(|s| DataSetLayout::read(p, &h, s)).unwrap_or_default(),
        update_instance_params: compiled.and_then(|c| c.strukt("UpdateInstanceParamsDataSetCompiledData")).map(|s| DataSetLayout::read(p, &h, s)).unwrap_or_default(),
        user: ParamStore::default(),
        warmup_time: props.f32("WarmupTime").unwrap_or(0.0),
        warmup_ticks: props.i32("WarmupTickCount").unwrap_or(0),
        warmup_delta: props.f32("WarmupTickDelta").unwrap_or(1.0 / 15.0),
        fixed_bounds: match props.get("FixedBounds") {
            Some(Value::Box { min, max, valid: true }) if props.bool("bFixedBounds").unwrap_or(false) => Some((*min, *max)),
            _ => None,
        },
        effect_type: props.object("EffectType").and_then(|i| p.obj_package_path(p.resolve_package_index(&h, i))),
        props: Properties::default(),
        cascade: None,
    };
    sys.user = cx.param_store(props.strukt("ExposedParameters"));
    for (k, handle) in props.array("EmitterHandles").unwrap_or(&[]).iter().enumerate() {
        let Some(hs) = handle.as_struct() else { continue };
        let name = hs.name("Name").unwrap_or("").to_owned();
        let enabled = hs.bool("bIsEnabled").unwrap_or(true);
        let Some(eo) = hs.object("Instance").and_then(|i| cx.load(i)) else { continue };
        let ep = (*eo.props).clone();
        let gpu = enum_tail(ep.name("SimTarget")) == "GPUComputeSim";
        let spawn = cx.script(ep.strukt("SpawnScriptProps").and_then(|s| s.object("Script")));
        let update = cx.script(ep.strukt("UpdateScriptProps").and_then(|s| s.object("Script")));
        let gpu_script = cx.script(ep.object("GPUComputeScript"));
        let renderers = ep.array("RendererProperties").unwrap_or(&[]).iter().filter_map(|r| r.as_object()).filter(|i| *i != 0).filter_map(|i| cx.renderer(i)).collect();
        let ec = emitter_compiled.get(k);
        let layout = ec.and_then(|c| c.strukt("DataSetCompiledData")).map(|s| DataSetLayout::read(p, &h, s)).unwrap_or_default();
        let spawn_attributes = ec.and_then(|c| c.array("SpawnAttributes")).unwrap_or(&[]).iter().filter_map(|v| v.as_name().map(str::to_owned)).collect();
        let requires_ids = ec.and_then(|c| c.strukt("DataSetCompiledData")).and_then(|d| d.bool("bRequiresPersistentIDs")).unwrap_or(false);
        let handle_id = match hs.get("Id") {
            Some(Value::Guid(g)) => *g,
            _ => [0; 16],
        };
        let mut event_generators = vec![];
        for (key, spawn_gen) in [("SpawnScriptProps", true), ("UpdateScriptProps", false)] {
            for g in ep.strukt(key).and_then(|s| s.array("EventGenerators")).unwrap_or(&[]).iter().filter_map(Value::as_struct) {
                let id = g.name("ID").unwrap_or("").to_owned();
                if let Some(e) = event_generators.iter_mut().find(|e: &&mut EventGenerator| e.id == id) {
                    e.spawn |= spawn_gen;
                    e.update |= !spawn_gen;
                    continue;
                }
                event_generators.push(EventGenerator {
                    id,
                    spawn: spawn_gen,
                    update: !spawn_gen,
                    max_per_frame: g.i32("MaxEventsPerFrame").unwrap_or(64),
                    layout: g.strukt("DataSetCompiledData").map(|d| DataSetLayout::read(p, &h, d)).unwrap_or_default(),
                });
            }
        }
        let uint = |v: Option<&Value>| match v {
            Some(Value::UInt(u)) => *u as u32,
            Some(Value::Int(i)) => (*i).max(0) as u32,
            _ => 0,
        };
        let mut event_handlers = vec![];
        for e in ep.array("EventHandlerScriptProps").unwrap_or(&[]).iter().filter_map(Value::as_struct) {
            event_handlers.push(EventHandler {
                script: cx.script(e.object("Script")),
                mode: enum_tail(e.name("ExecutionMode")),
                spawn_number: uint(e.get("SpawnNumber")),
                max_events_per_frame: uint(e.get("MaxEventsPerFrame")),
                source_emitter: match e.get("SourceEmitterID") {
                    Some(Value::Guid(g)) => *g,
                    _ => [0; 16],
                },
                source_event: e.name("SourceEventName").unwrap_or("").to_owned(),
                random_spawn_number: e.bool("bRandomSpawnNumber").unwrap_or(false),
                min_spawn_number: uint(e.get("MinSpawnNumber")),
            });
        }
        sys.emitters.push(Emitter {
            name,
            enabled,
            gpu,
            local_space: ep.bool("bLocalSpace").unwrap_or(false),
            interpolated_spawn: ep.bool("bInterpolatedSpawning").unwrap_or(false),
            spawn,
            update,
            gpu_script,
            renderers,
            layout,
            spawn_attributes,
            props: ep,
            requires_ids,
            handle_id,
            event_generators,
            event_handlers,
        });
    }
    sys.props = props;
    Ok(sys)
}

#[cfg(test)]
mod rip_tests {
    use super::*;

    /// rc93: an execution-store constant cooked as zero takes its rapid-iteration value; a set
    /// value, a different size or a non-constant stays.
    #[test]
    fn zero_constants_fill_from_rapid_iteration() {
        let f = |v: &[f32]| v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
        let mut exec = ParamStore {
            params: vec![("Constants.E.RandomRangeFloat.Minimum".into(), VarType::Float, 0), ("Constants.E.Loop Duration".into(), VarType::Float, 4), ("Engine.DeltaTime".into(), VarType::Float, 8)],
            data: f(&[0.0, 5.0, 0.0]),
            data_interfaces: vec![],
        };
        let rip = ParamStore {
            params: vec![("Constants.E.Loop Duration".into(), VarType::Float, 0), ("Constants.E.RandomRangeFloat.Minimum".into(), VarType::Float, 4), ("Engine.DeltaTime".into(), VarType::Float, 8)],
            data: f(&[9.0, 1.5, 3.0]),
            data_interfaces: vec![],
        };
        assert_eq!(fill_from_rapid_iteration(&mut exec, &rip), 1);
        assert_eq!(exec.data, f(&[1.5, 5.0, 0.0]));
    }
}
