//! HL's GPU Niagara emitters, run on the CPU from their own compiled compute shaders
//! (docs/design/spell-vfx.md): the cooked GPU script holds the frozen `FNiagaraShaderMap`
//! (the shader map's resource hash + every parameter binding); the DXBC comes from the shader
//! archives (`crate::shaderlib`) and runs on `crate::dxvm`.
//!
//! Frozen `FNiagaraShader` layout (UE4.27, verified against HL's data: 395 spell emitters):
//! the `FShader` base ends with `u32 Target (5 = compute)`, `i32 ResourceIndex`,
//! `u32 NumInstructions`, `u32 SortKey`; then, with `R` = `FShaderResourceParameter`
//! `{u16 BaseIndex, u16 NumResources}`, `RW` = SRV `R` + UAV `R`, `P` = `FShaderParameter`
//! `{u16 BufferIndex, u16 BaseIndex, u16 NumBytes}`, `U` = `FShaderUniformBufferParameter`
//! `{u16 BaseIndex}`:
//! `R FloatInput, R IntInput, R HalfInput, RW FloatOutput, RW IntOutput, RW HalfOutput,
//! RW InstanceCounts, P ReadInstanceCountOffset, P WriteInstanceCountOffset, R FreeIDs,
//! RW IDToIndex, U Global[2], U System[2], U Owner[2], U Emitter[2], U External[2], U View,
//! P SimStart, P EmitterTickCounter, P EmitterSpawnInfoOffsets, P EmitterSpawnInfoParams,
//! P NumEventsPerParticle, P NumParticlesPerEvent, P CopyInstancesBeforeStart,
//! P NumSpawnedInstances, P UpdateStartInstance, P DefaultSimulationStageIndex,
//! P SimulationStageIndex, P SimulationStageIterationInfo, P SimulationStageNormalizedIterationIndex,
//! P DispatchThreadIdToLinear, P ComponentBufferSizeRead, P ComponentBufferSizeWrite, …,
//! TMemoryImageArray<{TIndexedPtr DIType, TMemoryImagePtr Params}> DataInterfaceParameters`.
//! Frozen pointers are `(offset << 1) | 1`, relative to the pointer itself.

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};

use super::asset::{DataInterface, Script, VarType};
use crate::dxbc;
use crate::dxvm::{self, Bindings, Buf, Program};

/// A `$Globals` parameter: (cbuffer slot, byte offset, byte size).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Param {
    pub buf: u32,
    pub base: u32,
    pub size: u32,
}

impl Param {
    fn bound(&self) -> bool {
        self.size > 0
    }
}

#[derive(Clone, Debug, Default)]
pub struct CurveParams {
    pub min_time: Param,
    pub max_time: Param,
    pub inv_range: Param,
    pub num_minus_one: Param,
    pub lut: Option<u32>,
}

/// A data interface's frozen shader parameters (UE4.27 `F*DIParameters` layouts, after the
/// 8-byte header).
#[derive(Clone, Debug)]
pub enum DiParams {
    /// `{MinTime P, MaxTime P, InvTimeRange P, CurveLUTNumMinusOne P, CurveLUT R}`.
    Curve(CurveParams),
    /// `{Sampler R, Texture R, TilingAxes P, Dimensions P, MinBounds P, MaxBounds P}`.
    VectorField { tex: Option<u32>, tiling: Param, dims: Param, min: Param, max: Param },
    /// `{Texture R, Sampler R, Dimensions P}`.
    Texture { tex: Option<u32>, dims: Param },
    /// HL's wind map `{Texture R, Sampler R, P, Texture R, Sampler R, P, Texture R}`. We bind
    /// calm air: unit direction with zero strength (HL's shaders normalise the direction, so a
    /// zero texture would make NaNs), transforms one.
    WindMap { tex: [Option<u32>; 3], params: [Param; 2] },
    /// UE4.27 `FNiagaraDataInterfaceParametersCS_SkeletalMesh`.
    SkeletalMesh(Box<SkelParams>),
    /// UE4.27 `FNiagaraDataInterfaceParametersCS_ParticleRead` (see [`ReadParams`]).
    ParticleRead(Box<ReadParams>),
}

/// The particle-read DI's frozen bindings. Layout (after the 8-byte header), checked on HL's
/// GPU trails (Confringo / Diffindo `GPUTrail_*`, Glacius' fizzle receiver) and Ancient Magic's
/// metaballs: P NumSpawnedParticles, P SpawnedParticlesAcquireTag, P InstanceCountOffset,
/// R SpawnedIDs, R IDToIndexTable, R InputFloat, R InputInt, R InputHalf, P StrideFloat,
/// P StrideHalf, P StrideInt, P AttributeIndices (a uint per attribute), P, P AcquireTag register,
/// P; then at +88 the frozen `AttributeNames` and `AttributeTypes` arrays. The names are frozen
/// FNames: the shader map's script-name table (package name index, number, patched offsets)
/// says which name lands in which slot ([`frozen_names`]).
#[derive(Clone, Debug, Default)]
pub struct ReadParams {
    pub num_spawned: Param,
    pub acquire_tag: Param,
    pub count_offset: Param,
    pub spawned_ids: Option<u32>,
    pub id_to_index: Option<u32>,
    /// The source's int component holding `ID.AcquireTag` (by-ID reads check it).
    pub acquire_reg: Param,
    pub float: Option<u32>,
    pub int: Option<u32>,
    pub stride_float: Param,
    pub stride_int: Param,
    pub attr_indices: Param,
    /// The attributes the shader reads, in `AttributeIndices` order (empty: not resolved).
    pub attrs: Vec<String>,
}

/// One particle-read source for a dispatch: the source emitter's particles component-major
/// (`stride` rows per component), its count, and per [`ReadParams::attrs`] entry the source
/// component (`u32::MAX`: the source has no such attribute; HL's shader then reads invalid).
#[derive(Clone, Debug, Default)]
pub struct ReadSource {
    pub di: usize,
    /// Persistent ID → row of the source (`u32::MAX` = free), the IDs it spawned on its last
    /// tick and their acquire tag, and its `ID.AcquireTag` int component.
    pub id_to_index: Arc<Vec<u32>>,
    pub spawned: Arc<Vec<u32>>,
    pub spawn_tag: u32,
    pub acquire_reg: u32,
    pub floats: Arc<Vec<u32>>,
    pub ints: Arc<Vec<u32>>,
    pub stride: u32,
    pub count: u32,
    pub attr_index: Vec<u32>,
}

/// Resolves the frozen FNames of the `n` 8-byte slots at native offset `data`: the shader map
/// content ends with its script-name table (`u32 count`, then per name `u32 name index, u32
/// number, i32 offsets, u32 offset × n`, offsets relative to the frozen content, which starts at
/// native byte [`FROZEN_BASE`] after a 7-word header and its `u32` size). `None`-named slots are
/// never patched and come back empty (Ancient Magic's metaballs: slot 0 `None`, slot 1
/// `position`). `None` when no slot resolves.
pub fn frozen_names(native: &[u8], names: &[String], data: usize, n: usize) -> Option<Vec<String>> {
    if n == 0 || names.is_empty() {
        return None;
    }
    let base = FROZEN_BASE;
    let u = |o: usize| native.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    // Candidate tables from the end of the data backwards (the table sits near the end).
    let mut i = native.len().saturating_sub(8);
    while i > 0 {
        i -= 1;
        let Some(count) = u(i) else { continue };
        if count == 0 || count > 4096 {
            continue;
        }
        let mut pos = i + 4;
        let mut entries: Vec<(u32, u32)> = vec![];
        let mut ok = true;
        for _ in 0..count {
            let (Some(name), Some(number), Some(k)) = (u(pos), u(pos + 4), u(pos + 8)) else {
                ok = false;
                break;
            };
            if name as usize >= names.len() || number > 1024 || k == 0 || k > 4096 {
                ok = false;
                break;
            }
            pos += 12;
            for _ in 0..k {
                let Some(off) = u(pos) else {
                    ok = false;
                    break;
                };
                if off as usize >= native.len() {
                    ok = false;
                    break;
                }
                entries.push((off, name));
                pos += 4;
            }
            if !ok {
                break;
            }
        }
        if !ok {
            continue;
        }
        let slot = |j: usize| entries.iter().find(|(o, _)| *o as usize + base == data + 8 * j).map(|(_, nm)| names[*nm as usize].clone());
        let found: Vec<Option<String>> = (0..n).map(slot).collect();
        if found.iter().any(Option::is_some) {
            return Some(found.into_iter().map(Option::unwrap_or_default).collect());
        }
    }
    None
}

/// Where the frozen shader-map content starts in a GPU script's native bytes.
const FROZEN_BASE: usize = 32;

/// The skeletal-mesh DI's frozen bindings. Layout (u16 index from the struct start, after the
/// 8-byte header; R = 2, P = 3 u16s), checked against all 18 of HL's GPU spell emitters that
/// sample a mesh (their bound registers / cbuffer rows match what each shader reads):
/// R×12 @4 (index, vertex, skin weight, skin weight lookup, current / previous bone matrices,
/// current / previous sampling bones, tangent, texcoord, colour, triangle prob+alias),
/// P×2 @28 (sampling-region triangle / vertex counts), R×4 @34 (region prob+alias, region
/// triangle indices, region vertices, triangle matrices offset), P×11 @42 (triangle count,
/// vertex count, weight stride, skin weight index size, texcoord count, weight count, bone
/// count, filtered / unfiltered bone counts, random max bone, excluded bone), R @75 (filtered
/// and unfiltered bones), P×2 @77 (filtered socket count, socket bone offset), 16 u16s we
/// don't use, P×6 @99 (instance transform, previous transform, rotation, previous rotation,
/// inverse delta time, enabled features).
#[derive(Clone, Debug, Default)]
pub struct SkelParams {
    pub res: [Option<u32>; 12],
    pub region_tris: Param,
    pub region_verts: Param,
    pub region_res: [Option<u32>; 4],
    pub counts: [Param; 11],
    pub filtered_bones: Option<u32>,
    pub sockets: [Param; 2],
    pub instance: [Param; 6],
}

/// A synthetic skinned mesh standing in for the body a spawn-on-body effect samples: the body
/// points as vertices (component space) and as bones, triangles strung through consecutive
/// points, every vertex fully weighted to an identity bone, uniform triangle sampling.
#[derive(Clone, Debug)]
pub struct SkelMesh {
    /// Typed SRV contents and channel counts, in [`SkelParams::res`] order.
    pub res: [(Arc<Vec<u32>>, u32); 12],
    pub region_res: [(Arc<Vec<u32>>, u32); 4],
    pub filtered_bones: Arc<Vec<u32>>,
    pub triangles: u32,
    pub vertices: u32,
    pub bones: u32,
}

/// Bone-matrix slots: any 8- or 16-bit bone index the skin-weight words decode to (see
/// [`SkelMesh::new`]) lands on an identity bone.
const IDENTITY_BONES: usize = 256;

impl SkelMesh {
    /// `points`: component-space positions (UE cm); at least one.
    pub fn new(points: &[[f32; 3]]) -> SkelMesh {
        let mut pts: Vec<[f32; 3]> = points.to_vec();
        if pts.is_empty() {
            pts.push([0.0; 3]);
        }
        while pts.len() < 3 {
            pts.push(pts[pts.len() - 1]);
        }
        let n = pts.len();
        let t = n - 2;
        let f = |x: f32| x.to_bits();
        let centre = pts.iter().fold([0.0f32; 3], |a, p| [a[0] + p[0], a[1] + p[1], a[2] + p[2]]).map(|c| c / n as f32);
        let verts: Vec<u32> = pts.iter().flat_map(|p| p.map(f)).collect();
        let indices: Vec<u32> = (0..t as u32).flat_map(|i| [i, i + 1, i + 2]).collect();
        // Skin weights: every word 0x000000FF, whatever the stride / index size: indices decode
        // to bone 255 (8-bit) or 255, 0 (16-bit) and weights to (1, 0, 0, 0).
        let skin = vec![0xFFu32; n * 8 + 8];
        let identity: Vec<u32> = (0..IDENTITY_BONES).flat_map(|_| [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0].map(f)).collect();
        let identity = Arc::new(identity);
        let sampling: Arc<Vec<u32>> = Arc::new(pts.iter().flat_map(|p| [p[0], p[1], p[2], 0.0, 0.0, 0.0, 0.0, 1.0].map(f)).collect());
        // Tangent frame: X around the body, Z (normal) out from its centre.
        let tangents: Vec<u32> = pts
            .iter()
            .flat_map(|p| {
                let d = [p[0] - centre[0], p[1] - centre[1]];
                let l = (d[0] * d[0] + d[1] * d[1]).sqrt();
                let nz = if l > 1e-3 { [d[0] / l, d[1] / l, 0.0] } else { [0.0, 0.0, 1.0] };
                let tx = if l > 1e-3 { [-nz[1], nz[0], 0.0] } else { [1.0, 0.0, 0.0] };
                [tx[0], tx[1], tx[2], 0.0, nz[0], nz[1], nz[2], 1.0].map(f)
            })
            .collect();
        let prob_alias: Arc<Vec<u32>> = Arc::new((0..t as u32).flat_map(|i| [f(1.0), i]).collect());
        let one = |v: Vec<u32>| (Arc::new(v), 1u32);
        SkelMesh {
            res: [
                one(indices),
                one(verts),
                one(skin),
                one(vec![0; n + 1]),
                (identity.clone(), 4),
                (identity, 4),
                (sampling.clone(), 4),
                (sampling, 4),
                (Arc::new(tangents), 4),
                (Arc::new(vec![0; n * 2]), 2),
                (Arc::new(vec![f(1.0); n * 4]), 4),
                (prob_alias.clone(), 2),
            ],
            region_res: [(prob_alias, 2), one((0..t as u32).collect()), one((0..n as u32).collect()), one(vec![0; n.max(t) + 1])],
            filtered_bones: Arc::new((0..n as u32).collect()),
            triangles: t as u32,
            vertices: n as u32,
            bones: n as u32,
        }
    }
}

/// A body's real surface for the skeletal-mesh DI (stream C, 2026-10-19): per point (the
/// instance's body points) its normal, and triangles over those points, all in the owner's space
/// (UE cm). The client CPU-skins a subset of the character's own mesh triangles each frame
/// (`client::spellvfx::bodysurf`), so spawn-on-body emitters (Glacius' ice, Incendio / Confringo /
/// Flipendo target attachments, Levioso's AttachToTarget) sample the body's skin as HL does.
#[derive(Clone, Debug, Default)]
pub struct BodyTopo {
    pub normals: Vec<[f32; 3]>,
    pub tris: Vec<[u32; 3]>,
}

impl BodyTopo {
    /// Whether it describes `n` points (every index in range, a normal per point, a triangle).
    pub fn fits(&self, n: usize) -> bool {
        n >= 3 && self.normals.len() == n && !self.tris.is_empty() && self.tris.iter().all(|t| t.iter().all(|&i| (i as usize) < n))
    }
}

impl SkelMesh {
    /// The DI's mesh from a real surface: `points` (owner space, UE cm) with `topo`'s normals and
    /// triangles; every vertex fully weighted to an identity bone (the points are already
    /// skinned), the points doubling as bones / sockets as in [`SkelMesh::new`], uniform triangle
    /// sampling. Falls back to [`SkelMesh::new`] when `topo` doesn't fit `points`.
    pub fn from_surface(points: &[[f32; 3]], topo: &BodyTopo) -> SkelMesh {
        if !topo.fits(points.len()) {
            return SkelMesh::new(points);
        }
        let n = points.len();
        let t = topo.tris.len();
        let f = |x: f32| x.to_bits();
        let verts: Vec<u32> = points.iter().flat_map(|p| p.map(f)).collect();
        let indices: Vec<u32> = topo.tris.iter().flat_map(|t| *t).collect();
        let skin = vec![0xFFu32; n * 8 + 8];
        let identity: Vec<u32> = (0..IDENTITY_BONES).flat_map(|_| [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0].map(f)).collect();
        let identity = Arc::new(identity);
        let sampling: Arc<Vec<u32>> = Arc::new(points.iter().flat_map(|p| [p[0], p[1], p[2], 0.0, 0.0, 0.0, 0.0, 1.0].map(f)).collect());
        // Tangent frame from the real normal: X any perpendicular, Z the normal.
        let tangents: Vec<u32> = topo
            .normals
            .iter()
            .flat_map(|nz| {
                let l = (nz[0] * nz[0] + nz[1] * nz[1] + nz[2] * nz[2]).sqrt();
                let nz = if l > 1e-6 { [nz[0] / l, nz[1] / l, nz[2] / l] } else { [0.0, 0.0, 1.0] };
                // cross(up, n), or cross(X, n) when n is near up.
                let a = if nz[2].abs() < 0.9 { [0.0, 0.0, 1.0] } else { [1.0, 0.0, 0.0] };
                let c = [a[1] * nz[2] - a[2] * nz[1], a[2] * nz[0] - a[0] * nz[2], a[0] * nz[1] - a[1] * nz[0]];
                let cl = (c[0] * c[0] + c[1] * c[1] + c[2] * c[2]).sqrt().max(1e-6);
                [c[0] / cl, c[1] / cl, c[2] / cl, 0.0, nz[0], nz[1], nz[2], 1.0].map(f)
            })
            .collect();
        let prob_alias: Arc<Vec<u32>> = Arc::new((0..t as u32).flat_map(|i| [f(1.0), i]).collect());
        let one = |v: Vec<u32>| (Arc::new(v), 1u32);
        SkelMesh {
            res: [
                one(indices),
                one(verts),
                one(skin),
                one(vec![0; n + 1]),
                (identity.clone(), 4),
                (identity, 4),
                (sampling.clone(), 4),
                (sampling, 4),
                (Arc::new(tangents), 4),
                (Arc::new(vec![0; n * 2]), 2),
                (Arc::new(vec![f(1.0); n * 4]), 4),
                (prob_alias.clone(), 2),
            ],
            region_res: [(prob_alias, 2), one((0..t as u32).collect()), one((0..n as u32).collect()), one(vec![0; n.max(t) + 1])],
            filtered_bones: Arc::new((0..n as u32).collect()),
            triangles: t as u32,
            vertices: n as u32,
            bones: n as u32,
        }
    }
}

/// What a skeletal-mesh DI binds this tick: the mesh, the owner's transform (UE `FMatrix`
/// layout, current and previous), rotation and inverse delta time.
#[derive(Clone, Debug)]
pub struct SkelTick<'a> {
    pub mesh: &'a SkelMesh,
    pub transform: [f32; 16],
    pub prev_transform: [f32; 16],
    pub rotation: [f32; 4],
    pub inv_dt: f32,
}

#[derive(Clone, Debug, Default)]
pub struct GpuBindings {
    pub float_in: Option<u32>,
    pub int_in: Option<u32>,
    pub half_in: Option<u32>,
    pub float_out: Option<u32>,
    pub int_out: Option<u32>,
    pub half_out: Option<u32>,
    pub counts: Option<u32>,
    pub read_count: Param,
    pub write_count: Param,
    pub free_ids: Option<u32>,
    pub id_to_index: Option<u32>,
    pub ub_global: [Option<u32>; 2],
    pub ub_system: [Option<u32>; 2],
    pub ub_owner: [Option<u32>; 2],
    pub ub_emitter: [Option<u32>; 2],
    pub ub_external: [Option<u32>; 2],
    pub ub_view: Option<u32>,
    pub sim_start: Param,
    pub tick_counter: Param,
    pub spawn_offsets: Param,
    pub spawn_params: Param,
    pub num_spawned: Param,
    pub update_start: Param,
    pub default_stage: Param,
    pub stage_index: Param,
    pub stage_iteration: Param,
    pub stage_norm_iteration: Param,
    pub thread_to_linear: Param,
    pub comp_size_read: Param,
    pub comp_size_write: Param,
    /// Per script data interface (same order): its frozen parameter bindings.
    pub dis: Vec<Option<DiParams>>,
}

struct Rd<'a> {
    b: &'a [u8],
    pos: usize,
}

impl Rd<'_> {
    fn u16(&mut self) -> Result<u16> {
        let v = u16::from_le_bytes(self.b.get(self.pos..self.pos + 2).context("frozen data overrun")?.try_into()?);
        self.pos += 2;
        Ok(v)
    }
    fn res(&mut self) -> Result<Option<u32>> {
        let base = self.u16()?;
        let n = self.u16()?;
        Ok(if n > 0 { Some(base as u32) } else { None })
    }
    fn rw(&mut self) -> Result<(Option<u32>, Option<u32>)> {
        Ok((self.res()?, self.res()?))
    }
    fn param(&mut self) -> Result<Param> {
        let buf = self.u16()? as u32;
        let base = self.u16()? as u32;
        let size = self.u16()? as u32;
        Ok(Param { buf, base, size })
    }
    fn ub(&mut self) -> Result<Option<u32>> {
        let v = self.u16()?;
        Ok(if v == 0xFFFF { None } else { Some(v as u32) })
    }
}

fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}
fn i64_at(b: &[u8], o: usize) -> Option<i64> {
    Some(i64::from_le_bytes(b.get(o..o + 8)?.try_into().ok()?))
}

/// The frozen per-data-interface parameter structs (raw bytes from the struct start, up to 64),
/// in script DI order; `None` where the DI has no parameter struct.
/// (struct offset in the native data, its first bytes).
pub type DiStruct = (usize, Vec<u8>);

pub fn di_structs(native: &[u8], num_instructions: u32, n_di: usize) -> Result<Vec<Option<DiStruct>>> {
    let anchor = (0..native.len().saturating_sub(16)).step_by(4).find(|&o| u32_at(native, o) == Some(5) && u32_at(native, o + 8) == Some(num_instructions)).context("FNiagaraShader not found")?;
    let start = (anchor + 16 + 186 + 7) & !7;
    let at = (start..native.len().saturating_sub(16))
        .step_by(8)
        .find(|&o| i64_at(native, o).is_some_and(|p| p & 1 == 1) && u32_at(native, o + 8) == Some(n_di as u32) && u32_at(native, o + 12) == Some(n_di as u32))
        .context("DataInterfaceParameters array not found")?;
    let arr = at as i64 + (i64_at(native, at).unwrap_or(0) >> 1);
    let mut out = vec![];
    for k in 0..n_di {
        let e = arr as usize + k * 16;
        let pp = i64_at(native, e + 8).unwrap_or(0);
        if pp & 1 == 0 || pp == 0 {
            out.push(None);
            continue;
        }
        let ps = (e as i64 + 8 + (pp >> 1)) as usize;
        out.push(Some((ps, native.get(ps..(ps + 256).min(native.len())).unwrap_or(&[]).to_vec())));
    }
    Ok(out)
}

/// Decodes the frozen `FNiagaraShader` bindings of the compute shader with `num_instructions`.
pub fn parse_bindings(native: &[u8], num_instructions: u32, script: &Script) -> Result<GpuBindings> {
    // Anchor: `u32 5 (compute) · i32 · u32 NumInstructions · u32 SortKey`.
    let anchor = (0..native.len().saturating_sub(16)).step_by(4).find(|&o| u32_at(native, o) == Some(5) && u32_at(native, o + 8) == Some(num_instructions)).context("FNiagaraShader not found in the frozen shader map")?;
    let s = anchor + 16;
    let mut r = Rd { b: native, pos: s };
    let mut g = GpuBindings { float_in: r.res()?, int_in: r.res()?, half_in: r.res()?, ..Default::default() };
    g.float_out = r.rw()?.1;
    g.int_out = r.rw()?.1;
    g.half_out = r.rw()?.1;
    g.counts = r.rw()?.1;
    g.read_count = r.param()?;
    g.write_count = r.param()?;
    g.free_ids = r.res()?;
    g.id_to_index = r.rw()?.1;
    for slot in [&mut g.ub_global, &mut g.ub_system, &mut g.ub_owner, &mut g.ub_emitter, &mut g.ub_external] {
        *slot = [r.ub()?, r.ub()?];
    }
    g.ub_view = r.ub()?;
    g.sim_start = r.param()?;
    g.tick_counter = r.param()?;
    g.spawn_offsets = r.param()?;
    g.spawn_params = r.param()?;
    let _events_per_particle = r.param()?;
    let _particles_per_event = r.param()?;
    let _copy_before_start = r.param()?;
    g.num_spawned = r.param()?;
    g.update_start = r.param()?;
    g.default_stage = r.param()?;
    g.stage_index = r.param()?;
    g.stage_iteration = r.param()?;
    g.stage_norm_iteration = r.param()?;
    g.thread_to_linear = r.param()?;
    g.comp_size_read = r.param()?;
    g.comp_size_write = r.param()?;
    ensure!(g.counts.is_some() && g.read_count.bound(), "implausible frozen bindings (no instance counts)");
    // DataInterfaceParameters: the first 8-aligned `{frozen ptr, num, max}` after the fixed
    // fields whose count matches the script's data interfaces.
    let n_di = script.params.data_interfaces.len();
    g.dis = vec![None; n_di];
    if n_di > 0 {
        let start = (r.pos + 7) & !7;
        let at = (start..native.len().saturating_sub(16))
            .step_by(8)
            .find(|&o| i64_at(native, o).is_some_and(|p| p & 1 == 1) && u32_at(native, o + 8) == Some(n_di as u32) && u32_at(native, o + 12) == Some(n_di as u32))
            .context("DataInterfaceParameters array not found")?;
        let arr = at as i64 + (i64_at(native, at).unwrap_or(0) >> 1);
        for (k, di) in script.params.data_interfaces.iter().enumerate() {
            let e = arr as usize + k * 16;
            let Some(pp) = i64_at(native, e + 8) else { continue };
            if pp & 1 == 0 || pp == 0 {
                continue;
            }
            let ps = (e as i64 + 8 + (pp >> 1)) as usize;
            let mut r = Rd { b: native, pos: ps + 8 };
            g.dis[k] = match &**di {
                DataInterface::Curve(_) => Some(DiParams::Curve(CurveParams { min_time: r.param()?, max_time: r.param()?, inv_range: r.param()?, num_minus_one: r.param()?, lut: r.res()? })),
                DataInterface::VectorField { .. } => {
                    let _sampler = r.res()?;
                    Some(DiParams::VectorField { tex: r.res()?, tiling: r.param()?, dims: r.param()?, min: r.param()?, max: r.param()? })
                }
                DataInterface::Texture(_) => {
                    let tex = r.res()?;
                    let _sampler = r.res()?;
                    Some(DiParams::Texture { tex, dims: r.param()? })
                }
                DataInterface::Other(class) if class.contains("SkeletalMesh") => {
                    let mut k = SkelParams::default();
                    for x in &mut k.res {
                        *x = r.res()?;
                    }
                    k.region_tris = r.param()?;
                    k.region_verts = r.param()?;
                    for x in &mut k.region_res {
                        *x = r.res()?;
                    }
                    for x in &mut k.counts {
                        *x = r.param()?;
                    }
                    k.filtered_bones = r.res()?;
                    for x in &mut k.sockets {
                        *x = r.param()?;
                    }
                    r.pos = ps + 2 * 99;
                    for x in &mut k.instance {
                        *x = r.param()?;
                    }
                    Some(DiParams::SkeletalMesh(Box::new(k)))
                }
                DataInterface::ParticleRead { .. } => {
                    let num_spawned = r.param()?;
                    let acquire_tag = r.param()?;
                    let count_offset = r.param()?;
                    let spawned_ids = r.res()?;
                    let id_to_index = r.res()?;
                    let float = r.res()?;
                    let int = r.res()?;
                    let _half = r.res()?;
                    let stride_float = r.param()?;
                    let _stride_half = r.param()?;
                    let stride_int = r.param()?;
                    let attr_indices = r.param()?;
                    let _unknown = r.param()?;
                    let acquire_reg = r.param()?;
                    // AttributeNames: {frozen ptr, num, max} at +88.
                    let at = ps + 88;
                    let attrs = match (i64_at(native, at), u32_at(native, at + 8)) {
                        (Some(ptr), Some(n)) if ptr & 1 == 1 && n > 0 && n < 256 => {
                            let data = (at as i64 + (ptr >> 1)) as usize;
                            frozen_names(native, &script.names, data, n as usize).unwrap_or_default()
                        }
                        _ => vec![],
                    };
                    Some(DiParams::ParticleRead(Box::new(ReadParams { num_spawned, acquire_tag, count_offset, spawned_ids, id_to_index, acquire_reg, float, int, stride_float, stride_int, attr_indices, attrs })))
                }
                DataInterface::Other(class) if class.contains("Wind") => {
                    let (t0, _) = (r.res()?, r.res()?);
                    let a = r.param()?;
                    let (t1, _) = (r.res()?, r.res()?);
                    let b = r.param()?;
                    Some(DiParams::WindMap { tex: [t0, t1, r.res()?], params: [a, b] })
                }
                _ => None,
            };
        }
    }
    Ok(g)
}

/// A GPU emitter ready to run.
pub struct GpuProgram {
    pub program: Program,
    pub bindings: GpuBindings,
    /// External constant buffer: (param name, type, padded byte offset), and its size.
    pub external: Vec<(String, VarType, usize)>,
    pub external_size: usize,
    /// The previous-frame (`PREV_`) external cbuffer.
    pub external_prev: Vec<(String, VarType, usize)>,
    pub external_prev_size: usize,
    pub script: Script,
    /// Every texture / SRV register (`t#`) the shader declares, and whether it returns floats.
    /// Those no binding fills are the scene textures HL's GBuffer and depth-collision data
    /// interfaces sample: [`tick`] binds them as a flat, upward-facing surface at
    /// [`GpuTick::scene_device_z`] (float textures: device Z in x/y — scene depth reads x —
    /// and 1 in z/w — an encoded GBuffer normal reads z as "up"), integer ones (custom
    /// stencil) as 0, the default stencil value HL's fire props test against.
    pub read_textures: Vec<(u32, bool)>,
    /// Per *sampled* texture register (`sample*` / `gather4`, not buffer `ld`s such as
    /// particle reads), the channels (bit per x/y/z/w) it reads: how a scene texture is told
    /// apart without reflection data. HL's
    /// depth-buffer collisions (`DICollisionQuery_PerformQuery`, `SceneDepth` queries) read the
    /// depth texture's `.x` only (`CalcSceneDepth`) and GBufferA's `.xyz` (the world normal).
    pub tex_channels: HashMap<u32, u8>,
    /// Some sampled float texture register is left for the scene (no particle buffer or data
    /// interface binds it): the shader samples depth / GBuffer.
    pub reads_scene: bool,
}

/// Every resource register the bindings fill (particle buffers and data interfaces).
pub fn bound_slots(b: &GpuBindings) -> Vec<u32> {
    let mut out: Vec<u32> = [b.float_in, b.int_in, b.half_in, b.free_ids].into_iter().flatten().collect();
    for d in b.dis.iter().flatten() {
        match d {
            DiParams::Curve(c) => out.extend(c.lut),
            DiParams::VectorField { tex, .. } | DiParams::Texture { tex, .. } => out.extend(*tex),
            DiParams::WindMap { tex, .. } => out.extend(tex.iter().flatten()),
            DiParams::SkeletalMesh(k) => out.extend(k.res.iter().chain(&k.region_res).chain(std::iter::once(&k.filtered_bones)).flatten()),
            DiParams::ParticleRead(k) => out.extend([k.float, k.int, k.id_to_index, k.spawned_ids].into_iter().flatten()),
        }
    }
    out
}

/// Channels (bit per component) each texture register's sample instructions read (buffer
/// loads are left out: they are never scene textures).
pub fn texture_channels(shader: &dxbc::Shader) -> HashMap<u32, u8> {
    use dxbc::op;
    let mut out: HashMap<u32, u8> = HashMap::new();
    for ins in &shader.instrs {
        if !matches!(ins.op, op::SAMPLE | op::SAMPLE_L | op::SAMPLE_B | op::GATHER4) {
            continue;
        }
        let (Some(dst), Some(res)) = (ins.ops.first(), ins.ops.get(2)) else { continue };
        if res.ty != dxbc::operand::RESOURCE {
            continue;
        }
        let Some(dxbc::Index::Imm(slot)) = res.index.first() else { continue };
        let mut bits = 0u8;
        for k in 0..4 {
            if dst.mask & (1 << k) != 0 {
                bits |= 1 << (res.swizzle[k] & 3);
            }
        }
        *out.entry(*slot).or_default() |= bits;
    }
    out
}

/// The scene a GPU emitter's depth / GBuffer reads see when the effect stands on a known floor
/// (`sim::Ground`): HL's real scene textures replaced by that floor plane as the camera sees it.
#[derive(Clone, Debug)]
pub struct SceneGround {
    /// Device Z (reversed, `near / view depth`) of the plane per screen UV: affine in screen
    /// space for a plane, so bilinear filtering of this grid reproduces it exactly away from the
    /// outermost half texel. Rays that miss the plane (above its horizon) hold ≤ 0: no surface.
    pub depth: dxvm::Tex,
    /// GBufferA texel: the plane's world normal encoded as UE 4.27's `EncodeNormal` (N × 0.5 + 0.5).
    pub normal: [f32; 4],
    /// Per-texel GBufferA over the same grid as [`SceneGround::depth`] when the scene is more
    /// than one plane (`sim::SceneQuery`: walls, props, bodies); `None`: [`SceneGround::normal`]
    /// everywhere.
    pub normal_tex: Option<dxvm::Tex>,
}

/// Whether a texture register reads like a depth texture (`.x` only) rather than a GBuffer
/// normal (`.xyz`).
fn depth_like(channels: Option<&u8>) -> bool {
    channels.is_some_and(|c| *c & !1 == 0)
}

/// The GPU script's parameter store as UE packs it into the external constant buffer
/// (`AddPaddedParamSize`): scalars 4 bytes apart, vectors 16-aligned and padded to whole rows.
/// Interpolated-spawn shaders read two external cbuffers: the current one (plain names) and the
/// previous frame's (`PREV_` names), each packed from offset 0; `prev` selects which.
pub fn pad_external(script: &Script, prev: bool) -> (Vec<(String, VarType, usize)>, usize) {
    let mut ps: Vec<&(String, VarType, usize)> = script.params.params.iter().filter(|(n, t, _)| !matches!(t, VarType::DataInterface(_)) && n.starts_with("PREV_") == prev).collect();
    ps.sort_by_key(|p| p.2);
    let mut out = vec![];
    let mut pos = 0usize;
    for (name, ty, _) in ps {
        let size = ty.byte_size();
        if size == 0 {
            continue;
        }
        // UE 4.27 `AddPaddedParamSize`: vector types start a new 16-byte row and are padded
        // to whole rows (a vec2 or vec3 takes a full row); scalars pack 4 bytes apart.
        // Verified on HL's prop fire, whose shader reads User.BoxSize (vec3) at row 1 and
        // User.SphereRadius right after User.SphereLocation (vec3) at the next row.
        let vector = matches!(ty, VarType::Vec2 | VarType::Vec3 | VarType::Vec4 | VarType::Color | VarType::Quat | VarType::Matrix);
        if vector || (pos % 16) + size > 16 {
            pos = (pos + 15) & !15;
        }
        out.push((name.clone(), ty.clone(), pos));
        pos += if vector { (size + 15) & !15 } else { size };
    }
    (out, (pos + 15) & !15)
}

impl std::fmt::Debug for GpuProgram {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "GpuProgram({} instrs, {})", self.program.shader.instrs.len(), self.script.name)
    }
}

impl GpuProgram {
    pub fn new(dxbc_bytes: &[u8], native: &[u8], script: Script) -> Result<GpuProgram> {
        let shader = dxbc::parse(dxbc_bytes)?;
        let bindings = parse_bindings(native, shader.instrs.len() as u32, &script)?;
        // dcl_resource (SM5.1): [operand, range id, lower bound, upper bound, return type, space];
        // return type 0x5555 = float.
        let mut read_textures: Vec<(u32, bool)> = shader.decls.iter().filter(|(o, t)| *o == dxbc::op::DCL_RESOURCE && t.len() >= 5).map(|(_, t)| (t[2], t[4] == 0x5555)).collect();
        read_textures.sort_unstable();
        read_textures.dedup();
        let tex_channels = texture_channels(&shader);
        let bound = bound_slots(&bindings);
        let reads_scene = read_textures.iter().any(|(s, float)| *float && !bound.contains(s) && tex_channels.contains_key(s));
        let program = Program::new(shader)?;
        let (external, external_size) = pad_external(&script, false);
        let (external_prev, external_prev_size) = pad_external(&script, true);
        Ok(GpuProgram { program, bindings, external, external_size, external_prev, external_prev_size, script, read_textures, tex_channels, reads_scene })
    }
}

/// Per-instance GPU emitter state (particle data stays in component-major buffers).
#[derive(Default, Clone)]
pub struct GpuState {
    pub floats: Vec<u32>,
    pub ints: Vec<u32>,
    pub count: u32,
    pub capacity: u32,
    pub tick: u32,
    /// Persistent particle IDs ([`persistent_ids_enabled`]): ID → row after the last tick
    /// (`u32::MAX` = free), the free list, the next new ID, and the IDs handed out last tick.
    pub id_to_index: Arc<Vec<u32>>,
    pub free_ids: Vec<u32>,
    pub id_next: u32,
    pub spawned_ids: Arc<Vec<u32>>,
}

/// `OPENHL_NIAGARA_GPU_IDS=0`: GPU emitters hand out IDs 0..spawned every tick and their ID →
/// row table starts zeroed (before 2026-10-28): IDs repeat between ticks and by-ID particle reads
/// (Ancient Magic / Diffindo-talent prep metaballs) find the wrong particle.
pub fn persistent_ids_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_NIAGARA_GPU_IDS").is_ok_and(|v| v.trim() == "0"))
}

/// Inputs for one dispatch.
pub struct GpuTick<'a> {
    pub float_components: usize,
    pub int_components: usize,
    /// (count, interp start dt, interval dt, spawn group) per spawn info.
    pub spawn: &'a [(i32, f32, f32, i32)],
    pub global: &'a [u8],
    pub system: &'a [u8],
    pub owner: &'a [u8],
    pub emitter: &'a [u8],
    /// Last tick's Global / System / Owner / Emitter blocks (the shader's previous-frame
    /// buffers, read by interpolated spawning).
    pub prev: [&'a [u8]; 4],
    pub external: &'a [u8],
    pub external_prev: &'a [u8],
    pub view: &'a [u8],
    /// Device Z (reversed, `near / depth`) of the flat "scene" HL's depth-sampling modules
    /// (`MoveToDepth_CullUnneeded`, depth-buffer collisions) see: the owner's view depth, so
    /// fire meant to cling to the visible surface of a burning object clings to a camera-facing
    /// plane through it. 0 = nothing (infinitely far).
    pub scene_device_z: f32,
    /// A floor under the effect (`sim::Instance::ground`): when set, scene reads see that plane
    /// instead of [`GpuTick::scene_device_z`] (depth-buffer collisions land on it).
    pub ground: Option<&'a SceneGround>,
    /// The body skeletal-mesh data interfaces sample (`None`: they stay unbound).
    pub skel: Option<SkelTick<'a>>,
    /// Particle-read sources, one per bound particle-read data interface.
    pub reads: &'a [ReadSource],
}

fn words(b: &[u8]) -> Vec<u32> {
    b.chunks(4).map(|c| {
        let mut w = [0u8; 4];
        w[..c.len()].copy_from_slice(c);
        u32::from_le_bytes(w)
    }).collect()
}

fn set(cb: &mut HashMap<u32, Vec<u32>>, p: &Param, vals: &[u32]) {
    if !p.bound() {
        return;
    }
    let v = cb.entry(p.buf).or_default();
    let base = p.base as usize / 4;
    let n = (p.size as usize / 4).min(vals.len().max(1));
    if v.len() < base + n {
        v.resize(base + n, 0);
    }
    for (k, x) in vals.iter().take(n).enumerate() {
        v[base + k] = *x;
    }
}

fn calm_air() -> Arc<Vec<[f32; 4]>> {
    static CALM: std::sync::OnceLock<Arc<Vec<[f32; 4]>>> = std::sync::OnceLock::new();
    CALM.get_or_init(|| Arc::new(vec![[1.0, 0.0, 0.0, 0.0]])).clone()
}

/// One simulation tick of a GPU emitter: update existing particles and spawn this tick's,
/// exactly as `FNiagaraEmitterInstanceBatcher` would dispatch HL's shader.
/// One split slice's result: (written rows, slice capacity, float columns, int columns, stats).
type Slice = (u32, u32, Vec<u32>, Vec<u32>, dxvm::Stats, Vec<u32>);

/// Dispatches of at least this many 64-thread groups are split over threads.
const PAR_MIN_GROUPS: u32 = 8;

pub fn tick(prog: &GpuProgram, st: &mut GpuState, t: &GpuTick) -> Result<dxvm::Stats> {
    let b = &prog.bindings;
    let spawned: u32 = t.spawn.iter().map(|s| s.0.max(0) as u32).sum::<u32>().min(4096);
    let total = st.count + spawned;
    // Output capacity: everything alive + new + one scratch instance for dead particles.
    let cap_write = total + 1;
    let mut bind = Bindings::default();
    if let Some(s) = b.float_in {
        bind.srv.insert(s, Buf::new(st.floats.clone()));
    }
    if let Some(s) = b.int_in {
        bind.srv.insert(s, Buf::new(st.ints.clone()));
    }
    if let Some(s) = b.float_out {
        bind.uav.insert(s, Buf::new(vec![0; t.float_components.max(1) * cap_write as usize]));
    }
    if let Some(s) = b.int_out {
        bind.uav.insert(s, Buf::new(vec![0; t.int_components.max(1) * cap_write as usize]));
    }
    // Instance counts: [read, write, -, -], then each particle-read source's count at
    // `4 + k` (the DI's `InstanceCountOffset`; HL's shaders read it from this same buffer).
    let counts_init: Vec<u32> = [st.count, 0, 0, 0].into_iter().chain(t.reads.iter().map(|r| r.count)).collect();
    if let Some(s) = b.counts {
        bind.uav.insert(s, Buf::new(counts_init.clone()));
    }
    // Persistent IDs (UE's `FreeIDList` / `IDToIndexTable`): this tick's spawns take free IDs
    // (new ones past the end when none are free); the table starts all-free and the shader
    // writes every surviving particle's row into it.
    let persist = persistent_ids_enabled();
    let ids_used: Vec<u32> = if persist {
        (0..spawned)
            .map(|_| {
                st.free_ids.pop().unwrap_or_else(|| {
                    st.id_next += 1;
                    st.id_next - 1
                })
            })
            .collect()
    } else {
        (0..spawned).collect()
    };
    let id_fill = if persist { u32::MAX } else { 0 };
    let id_len = (total.max(st.id_next) as usize + 64).max(64);
    if let Some(s) = b.free_ids {
        bind.srv.insert(s, Buf::new(if ids_used.is_empty() { vec![0] } else { ids_used.clone() }));
    }
    if let Some(s) = b.id_to_index {
        bind.uav.insert(s, Buf::new(vec![id_fill; id_len]));
    }
    let mut cb: HashMap<u32, Vec<u32>> = HashMap::new();
    for (slots, data, prev) in [(&b.ub_global, t.global, t.prev[0]), (&b.ub_system, t.system, t.prev[1]), (&b.ub_owner, t.owner, t.prev[2]), (&b.ub_emitter, t.emitter, t.prev[3])] {
        // Current and previous frame (interpolated spawn).
        if let Some(s) = slots[0] {
            cb.insert(s, words(data));
        }
        if let Some(s) = slots[1] {
            cb.insert(s, words(prev));
        }
    }
    for (s, data) in b.ub_external.iter().zip([t.external, t.external_prev]) {
        if let Some(s) = s {
            cb.insert(*s, words(data));
        }
    }
    if let Some(s) = b.ub_view {
        cb.insert(s, words(t.view));
    }
    set(&mut cb, &b.read_count, &[0]);
    set(&mut cb, &b.write_count, &[1]);
    set(&mut cb, &b.sim_start, &[u32::from(st.tick == 0)]);
    set(&mut cb, &b.tick_counter, &[st.tick]);
    set(&mut cb, &b.num_spawned, &[spawned]);
    set(&mut cb, &b.update_start, &[0]);
    set(&mut cb, &b.default_stage, &[0]);
    set(&mut cb, &b.stage_index, &[0]);
    set(&mut cb, &b.stage_iteration, &[u32::MAX, total, 0, 1]);
    set(&mut cb, &b.stage_norm_iteration, &[0]);
    set(&mut cb, &b.thread_to_linear, &[64]);
    set(&mut cb, &b.comp_size_read, &[st.capacity.max(1)]);
    set(&mut cb, &b.comp_size_write, &[cap_write]);
    // Spawn infos: offsets = start index of the next info (unused = i32::MAX), params =
    // (IntervalDt, InterpStartDt, Group, StartParticleIndex).
    const MAX_INFOS: usize = 8;
    let mut offsets = vec![i32::MAX as u32; MAX_INFOS];
    let mut params = vec![0u32; MAX_INFOS * 4];
    let mut start = 0u32;
    for (k, s) in t.spawn.iter().filter(|s| s.0 > 0).take(MAX_INFOS).enumerate() {
        if k > 0 {
            offsets[k - 1] = start;
        }
        params[k * 4] = s.2.to_bits();
        params[k * 4 + 1] = s.1.to_bits();
        params[k * 4 + 2] = s.3 as u32;
        params[k * 4 + 3] = start;
        start += s.0.max(0) as u32;
    }
    set(&mut cb, &b.spawn_offsets, &offsets);
    set(&mut cb, &b.spawn_params, &params);
    // Data interfaces: HL's cooked curve LUTs, vector fields and textures.
    let f3 = |v: [f32; 3]| [v[0].to_bits(), v[1].to_bits(), v[2].to_bits()];
    for (k, c) in b.dis.iter().enumerate() {
        let (Some(c), Some(di)) = (c, prog.script.params.data_interfaces.get(k)) else { continue };
        match (c, &**di) {
            (DiParams::Curve(c), DataInterface::Curve(lut)) => {
                set(&mut cb, &c.min_time, &[lut.min_time.to_bits()]);
                let max = if lut.inv_range != 0.0 { lut.min_time + 1.0 / lut.inv_range } else { 1.0 };
                set(&mut cb, &c.max_time, &[max.to_bits()]);
                set(&mut cb, &c.inv_range, &[lut.inv_range.to_bits()]);
                set(&mut cb, &c.num_minus_one, &[lut.samples_minus_one.to_bits()]);
                if let Some(s) = c.lut {
                    bind.srv.insert(s, Buf::new(lut.lut.iter().map(|x| x.to_bits()).collect()));
                }
            }
            (DiParams::VectorField { tex, tiling, dims, min: pmin, max: pmax }, DataInterface::VectorField { grid, min, max, tile }) => {
                set(&mut cb, tiling, &f3(tile.map(|t| if t { 1.0 } else { 0.0 })));
                set(&mut cb, dims, &f3(grid.size.map(|n| n as f32)));
                set(&mut cb, pmin, &f3(*min));
                set(&mut cb, pmax, &f3(*max));
                if let Some(s) = tex {
                    bind.tex.insert(*s, dxvm::Tex { w: grid.size[0], h: grid.size[1], d: grid.size[2], texels: grid.texels.clone(), wrap: *tile });
                }
            }
            (DiParams::Texture { tex, dims }, DataInterface::Texture(grid)) => {
                set(&mut cb, dims, &[(grid.size[0] as f32).to_bits(), (grid.size[1] as f32).to_bits()]);
                if let Some(s) = tex {
                    bind.tex.insert(*s, dxvm::Tex { w: grid.size[0], h: grid.size[1], d: 1, texels: grid.texels.clone(), wrap: [true; 3] });
                }
            }
            (DiParams::SkeletalMesh(k), _) => {
                let Some(sk) = &t.skel else { continue };
                let m = sk.mesh;
                for (slot, (data, comps)) in k.res.iter().zip(&m.res).chain(k.region_res.iter().zip(&m.region_res)) {
                    if let Some(s) = slot {
                        bind.srv.insert(*s, Buf { data: data.clone(), comps: *comps });
                    }
                }
                if let Some(s) = k.filtered_bones {
                    bind.srv.insert(s, Buf { data: m.filtered_bones.clone(), comps: 1 });
                }
                set(&mut cb, &k.region_tris, &[m.triangles]);
                set(&mut cb, &k.region_verts, &[m.vertices]);
                // Triangle / vertex counts, weight stride (u32s), index size (bytes), texcoords,
                // weights, bones, filtered / unfiltered bones, random max bone, excluded bone.
                let counts = [m.triangles, m.vertices, 2, 1, 1, 4, m.bones, m.bones, m.bones, m.bones.saturating_sub(1), u32::MAX];
                for (p, v) in k.counts.iter().zip(counts) {
                    set(&mut cb, p, &[v]);
                }
                set(&mut cb, &k.sockets[0], &[0]);
                set(&mut cb, &k.sockets[1], &[m.bones]);
                let fm = |x: &[f32]| x.iter().map(|v| v.to_bits()).collect::<Vec<u32>>();
                set(&mut cb, &k.instance[0], &fm(&sk.transform));
                set(&mut cb, &k.instance[1], &fm(&sk.prev_transform));
                set(&mut cb, &k.instance[2], &fm(&sk.rotation));
                set(&mut cb, &k.instance[3], &fm(&sk.rotation));
                set(&mut cb, &k.instance[4], &[sk.inv_dt.to_bits()]);
                // Uniform triangle sampling (every triangle's probability 1, alias itself).
                set(&mut cb, &k.instance[5], &[1]);
            }
            (DiParams::ParticleRead(rp), _) => {
                let Some((slot, src)) = t.reads.iter().enumerate().find(|(_, r)| r.di == k) else {
                    set(&mut cb, &rp.num_spawned, &[0]);
                    // No source: no particles (count 0), every attribute missing.
                    set(&mut cb, &rp.count_offset, &[u32::MAX]);
                    set(&mut cb, &rp.attr_indices, &vec![u32::MAX; rp.attrs.len().max(1) * 4]);
                    continue;
                };
                set(&mut cb, &rp.count_offset, &[4 + slot as u32]);
                set(&mut cb, &rp.stride_float, &[src.stride]);
                set(&mut cb, &rp.stride_int, &[src.stride]);
                set(&mut cb, &rp.attr_indices, &src.attr_index);
                set(&mut cb, &rp.num_spawned, &[src.spawned.len() as u32]);
                set(&mut cb, &rp.acquire_tag, &[src.spawn_tag]);
                set(&mut cb, &rp.acquire_reg, &[src.acquire_reg]);
                if let Some(s) = rp.id_to_index {
                    bind.srv.insert(s, Buf { data: if src.id_to_index.is_empty() { Arc::new(vec![u32::MAX]) } else { src.id_to_index.clone() }, comps: 1 });
                }
                if let Some(s) = rp.spawned_ids {
                    bind.srv.insert(s, Buf { data: if src.spawned.is_empty() { Arc::new(vec![0]) } else { src.spawned.clone() }, comps: 1 });
                }
                if let Some(s) = rp.float {
                    bind.srv.insert(s, Buf { data: src.floats.clone(), comps: 1 });
                }
                if let Some(s) = rp.int {
                    bind.srv.insert(s, Buf { data: src.ints.clone(), comps: 1 });
                }
            }
            (DiParams::WindMap { tex, params }, _) => {
                for p in params {
                    set(&mut cb, p, &[1f32.to_bits(); 4]);
                }
                for s in tex.iter().flatten() {
                    bind.tex.insert(*s, dxvm::Tex { w: 1, h: 1, d: 1, texels: calm_air(), wrap: [true; 3] });
                }
            }
            _ => {}
        }
    }
    // Scene textures (depth / GBuffer) no data interface binds: the floor plane under the
    // effect when there is one, else a flat surface at the owner.
    for &(slot, float) in &prog.read_textures {
        if !bind.srv.contains_key(&slot) && !bind.tex.contains_key(&slot) {
            if let (Some(g), true) = (t.ground, float && prog.tex_channels.contains_key(&slot)) {
                let (tex, centre) = if depth_like(prog.tex_channels.get(&slot)) {
                    let n = g.depth.texels.len();
                    (g.depth.clone(), g.depth.texels.get(n / 2).copied().unwrap_or([0.0; 4]))
                } else {
                    (g.normal_tex.clone().unwrap_or_else(|| dxvm::Tex { w: 1, h: 1, d: 1, texels: Arc::new(vec![g.normal]), wrap: [true; 3] }), g.normal)
                };
                bind.tex.insert(slot, tex);
                bind.srv.insert(slot, Buf::new(centre.iter().map(|x| x.to_bits()).collect()));
                continue;
            }
            let z = t.scene_device_z;
            let texel = if float { [z, z, 1.0, 1.0] } else { [0.0; 4] };
            bind.tex.insert(slot, dxvm::Tex { w: 1, h: 1, d: 1, texels: std::sync::Arc::new(vec![texel]), wrap: [true; 3] });
            bind.srv.insert(slot, Buf::new(if float { vec![z.to_bits(), z.to_bits(), 1f32.to_bits(), 1f32.to_bits()] } else { vec![0; 4] }));
        }
    }
    bind.cb = cb;
    let groups = total.div_ceil(64).max(if total > 0 { 1 } else { 0 });
    let mut stats = dxvm::Stats::default();
    // Big dispatches split over the simulation threads: waves only meet through the
    // output allocator (an atomic add on the write count), so each slice gets its own
    // outputs and count, and the slices are concatenated in order afterwards.
    let only_outputs = bind.uav.keys().all(|k| [b.float_out, b.int_out, b.counts, b.id_to_index].contains(&Some(*k)));
    static SPLIT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let split = *SPLIT.get_or_init(|| !std::env::var("OPENHL_SPELLVFX_GPU_SPLIT").is_ok_and(|v| v == "0"));
    let slices = if split && groups >= PAR_MIN_GROUPS && only_outputs && b.counts.is_some() && b.comp_size_write.bound() {
        (rayon::current_num_threads().max(1) as u32).min(groups / (PAR_MIN_GROUPS / 2)).max(1)
    } else {
        1
    };
    if slices > 1 {
        let per = groups.div_ceil(slices);
        let ranges: Vec<std::ops::Range<u32>> = (0..slices).map(|k| k * per..((k + 1) * per).min(groups)).filter(|r| !r.is_empty()).collect();
        let outs: Vec<Result<Slice>> = {
            use rayon::prelude::*;
            ranges
                .par_iter()
                .map(|r| {
                    // At most one output per thread, plus the scratch row for dead particles.
                    let cap = (r.end - r.start) * 64 + 1;
                    let mut sb = bind.clone();
                    if let Some(s) = b.float_out {
                        sb.uav.insert(s, Buf::new(vec![0; t.float_components.max(1) * cap as usize]));
                    }
                    if let Some(s) = b.int_out {
                        sb.uav.insert(s, Buf::new(vec![0; t.int_components.max(1) * cap as usize]));
                    }
                    if let Some(s) = b.counts {
                        sb.uav.insert(s, Buf::new(counts_init.clone()));
                    }
                    set(&mut sb.cb, &b.comp_size_write, &[cap]);
                    let stats = dxvm::dispatch_x(&prog.program, &mut sb, [groups, 1, 1], r.clone())?;
                    let n = b.counts.and_then(|s| sb.uav.get(&s)).map_or(0, |u| u.data[1]).min(cap - 1);
                    let f = b.float_out.and_then(|s| sb.uav.remove(&s)).map(Buf::into_vec).unwrap_or_default();
                    let i = b.int_out.and_then(|s| sb.uav.remove(&s)).map(Buf::into_vec).unwrap_or_default();
                    let ids = b.id_to_index.and_then(|s| sb.uav.remove(&s)).map(Buf::into_vec).unwrap_or_default();
                    Ok((n, cap, f, i, stats, ids))
                })
                .collect()
        };
        let outs = outs.into_iter().collect::<Result<Vec<_>>>()?;
        let new_count: u32 = outs.iter().map(|o| o.0).sum::<u32>().min(total);
        let mut floats = vec![0u32; t.float_components * cap_write as usize];
        let mut ints = vec![0u32; t.int_components * cap_write as usize];
        let mut base = 0usize;
        // Each slice's rows start at 0: its ID table entries move by the rows before it.
        let mut table = vec![id_fill; id_len];
        for (n, cap, f, i, s, ids) in &outs {
            if persist {
                for (id, row) in ids.iter().enumerate() {
                    if *row != u32::MAX && (*row as usize) < *n as usize && id < table.len() {
                        table[id] = *row + base as u32;
                    }
                }
            }
            let (n, cap) = (*n as usize, *cap as usize);
            let n = n.min(cap_write as usize - base);
            for c in 0..t.float_components {
                floats[c * cap_write as usize + base..][..n].copy_from_slice(&f[c * cap..][..n]);
            }
            for c in 0..t.int_components {
                ints[c * cap_write as usize + base..][..n].copy_from_slice(&i[c * cap..][..n]);
            }
            base += n;
            stats.threads += s.threads;
            stats.instructions += s.instructions;
        }
        st.floats = floats;
        st.ints = ints;
        st.capacity = cap_write;
        st.count = new_count;
        st.tick += 1;
        if persist {
            settle_ids(st, table, ids_used);
        }
        return Ok(stats);
    }
    if groups > 0 {
        stats = dxvm::dispatch(&prog.program, &mut bind, [groups, 1, 1])?;
    }
    let new_count = b.counts.and_then(|s| bind.uav.get(&s)).map_or(0, |u| u.data[1]).min(total);
    st.floats = b.float_out.and_then(|s| bind.uav.remove(&s)).map(Buf::into_vec).unwrap_or_default();
    st.ints = b.int_out.and_then(|s| bind.uav.remove(&s)).map(Buf::into_vec).unwrap_or_default();
    st.capacity = cap_write;
    st.count = new_count;
    st.tick += 1;
    if persist {
        let table = b.id_to_index.and_then(|s| bind.uav.remove(&s)).map(Buf::into_vec).unwrap_or_default();
        settle_ids(st, table, ids_used);
    }
    Ok(stats)
}

/// After a dispatch: keep the ID → row table, and free every ID no live particle holds (UE's
/// `ComputeFreeIDs` pass). Rows past the live count (the dead-particle scratch row) are free.
fn settle_ids(st: &mut GpuState, mut table: Vec<u32>, used: Vec<u32>) {
    table.resize(st.id_next as usize, u32::MAX);
    for row in table.iter_mut() {
        if *row != u32::MAX && *row >= st.count {
            *row = u32::MAX;
        }
    }
    st.free_ids = (0..st.id_next).rev().filter(|&id| table[id as usize] == u32::MAX).collect();
    st.id_to_index = Arc::new(table);
    st.spawned_ids = Arc::new(used);
}

/// Copies the GPU state into a CPU particle buffer (row-major columns) for the renderers.
pub fn read_back(st: &GpuState, float_components: usize, int_components: usize, out: &mut crate::niagara::vm::DataBuffer) {
    let n = st.count as usize;
    let cap = st.capacity as usize;
    out.floats.resize(float_components, vec![]);
    out.ints.resize(int_components, vec![]);
    for (c, col) in out.floats.iter_mut().enumerate() {
        col.clear();
        col.extend((0..n).map(|i| st.floats.get(c * cap + i).map_or(0.0, |x| f32::from_bits(*x))));
    }
    for (c, col) in out.ints.iter_mut().enumerate() {
        col.clear();
        col.extend((0..n).map(|i| st.ints.get(c * cap + i).map_or(0, |x| *x as i32)));
    }
    out.count = n;
}

/// Where extracted GPU emitter shaders are cached (per game build): one file per shader map.
pub fn cache_path(cache_root: &std::path::Path, native: &[u8], archive: &crate::shaderlib::Archive, map: usize) -> std::path::PathBuf {
    let _ = native;
    let h: String = archive.map_hashes[map].iter().map(|b| format!("{b:02x}")).collect();
    cache_root.join(format!("{h}.dxbc"))
}

/// A GPU emitter's program, parsed when the emitter first runs. A parsed program is ~15x its
/// shader's bytes (the spell library's 783 were ~200 MiB of the client's heap at startup, most of
/// them for effects a session never plays); the bytes wait here instead, and the first tick of the
/// first instance pays the parse on its simulation thread (never the frame's).
pub struct LazyProgram {
    dxbc: Vec<u8>,
    script: Script,
    cell: std::sync::OnceLock<Option<Arc<GpuProgram>>>,
}

impl std::fmt::Debug for LazyProgram {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "LazyProgram({}, {} B, parsed {})", self.script.name, self.dxbc.len(), self.parsed())
    }
}

impl LazyProgram {
    pub fn new(dxbc: Vec<u8>, script: Script) -> LazyProgram {
        LazyProgram { dxbc, script, cell: std::sync::OnceLock::new() }
    }

    /// The program (parsed now if this is its first use). `None`: its shader does not parse; the
    /// emitter then never runs, as one whose program failed to build.
    pub fn get(&self) -> Option<Arc<GpuProgram>> {
        self.cell
            .get_or_init(|| {
                let t = std::time::Instant::now();
                let r = GpuProgram::new(&self.dxbc, &self.script.native, self.script.clone());
                PARSED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                PARSE_US.fetch_add(t.elapsed().as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
                PARSE_MAX_US.fetch_max(t.elapsed().as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
                match r {
                    Ok(p) => Some(Arc::new(p)),
                    Err(e) => {
                        eprintln!("GPU emitter {}: {e:#}", self.script.name);
                        None
                    }
                }
            })
            .clone()
    }

    pub fn parsed(&self) -> bool {
        self.cell.get().is_some()
    }
}

static PARSED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static PARSE_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static PARSE_MAX_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// [`LazyProgram`]s parsed so far, the time that took in total and the longest one (ms).
pub fn lazy_stats() -> (u64, f32, f32) {
    use std::sync::atomic::Ordering::Relaxed;
    (PARSED.load(Relaxed), PARSE_US.load(Relaxed) as f32 / 1000.0, PARSE_MAX_US.load(Relaxed) as f32 / 1000.0)
}

/// Builds GPU programs for many GPU scripts at once: shader maps found in the archives (or the
/// cache), every needed compute shader extracted in one streaming pass per archive.
pub fn build_programs(p: &crate::provider::Provider, scripts: &[Script], cache_root: Option<&std::path::Path>) -> Vec<Result<Arc<GpuProgram>>> {
    build_programs_with(p, scripts, cache_root, |dxbc, s| GpuProgram::new(dxbc, &s.native, s.clone()).map(Arc::new))
}

/// [`build_programs`] without parsing: each shader is found (and cached) as there, and parsed
/// when its emitter first runs ([`LazyProgram`]).
pub fn build_programs_lazy(p: &crate::provider::Provider, scripts: &[Script], cache_root: Option<&std::path::Path>) -> Vec<Result<Arc<LazyProgram>>> {
    build_programs_with(p, scripts, cache_root, |dxbc, s| {
        ensure!(dxbc.len() >= 32 && &dxbc[..4] == b"DXBC", "not a DXBC container");
        Ok(Arc::new(LazyProgram::new(dxbc.to_vec(), s.clone())))
    })
}

fn build_programs_with<T>(p: &crate::provider::Provider, scripts: &[Script], cache_root: Option<&std::path::Path>, make: impl Fn(&[u8], &Script) -> Result<T>) -> Vec<Result<T>> {
    use crate::shaderlib;
    let mut out: Vec<Option<Result<T>>> = (0..scripts.len()).map(|_| None).collect();
    // Cached shaders: keyed by the shader-map hash found in the native data. The hash index
    // itself needs the archive headers (small, streamed).
    let archives: Vec<shaderlib::Archive> = match shaderlib::archive_files(p) {
        Ok(files) => files.iter().filter_map(|f| shaderlib::open_archive(p, f).ok()).collect(),
        Err(e) => {
            return scripts.iter().map(|_| Err(anyhow::anyhow!("shader archives: {e:#}"))).collect();
        }
    };
    let mut wanted: HashMap<usize, Vec<(usize, usize, usize)>> = HashMap::new(); // archive -> (script, map, shader)
    for (k, s) in scripts.iter().enumerate() {
        let hit = archives.iter().enumerate().find_map(|(ai, a)| shaderlib::find_map(a, &s.native).map(|m| (ai, m)));
        let Some((ai, m)) = hit else {
            out[k] = Some(Err(anyhow::anyhow!("{}: shader map not in any archive", s.name)));
            continue;
        };
        if let Some(root) = cache_root {
            let path = cache_path(root, &s.native, &archives[ai], m);
            if let Ok(bytes) = std::fs::read(&path) {
                out[k] = Some(make(&bytes, s));
                continue;
            }
        }
        let Some((si, _)) = archives[ai].map_shaders(m).into_iter().find(|(_, e)| e.frequency == shaderlib::SF_COMPUTE) else {
            out[k] = Some(Err(anyhow::anyhow!("{}: no compute shader in its map", s.name)));
            continue;
        };
        wanted.entry(ai).or_default().push((k, m, si));
    }
    for (ai, list) in wanted {
        let idx: Vec<usize> = list.iter().map(|x| x.2).collect();
        match shaderlib::read_shaders(p, &archives[ai], &idx) {
            Ok(code) => {
                for (k, m, si) in list {
                    let r = code.get(&si).and_then(|c| shaderlib::dxbc(c)).context("no DXBC in the shader code").and_then(|d| {
                        if let Some(root) = cache_root {
                            let _ = std::fs::create_dir_all(root);
                            let _ = std::fs::write(cache_path(root, &scripts[k].native, &archives[ai], m), d);
                        }
                        make(d, &scripts[k])
                    });
                    out[k] = Some(r);
                }
            }
            Err(e) => {
                let msg = format!("{e:#}");
                for (k, ..) in list {
                    out[k] = Some(Err(anyhow::anyhow!("shader extraction: {msg}")));
                }
            }
        }
    }
    out.into_iter().map(|o| o.unwrap_or_else(|| bail!("not built"))).collect()
}

#[cfg(test)]
mod lazy_tests {
    use super::*;

    /// A lazily attached program is parsed once, on first use, and one that does not parse is
    /// remembered as such (its emitter never runs; it is not parsed again on every tick).
    #[test]
    fn a_lazy_program_is_parsed_once_on_first_use() {
        let script = Script {
            name: "test".into(),
            usage: String::new(),
            bytecode: vec![],
            num_temp_registers: 0,
            literals: vec![],
            num_user_ptrs: 0,
            attributes: vec![],
            params: Default::default(),
            functions: vec![],
            di_names: vec![],
            compile_tags: vec![],
            native: vec![],
            names: Arc::new(vec![]),
        };
        let mut junk = b"DXBC".to_vec();
        junk.resize(64, 0);
        let lazy = LazyProgram::new(junk, script);
        assert!(!lazy.parsed(), "nothing is parsed when it is built");
        let before = lazy_stats().0;
        assert!(lazy.get().is_none(), "an empty container is no program");
        assert!(lazy.parsed());
        assert!(lazy.get().is_none());
        // (Other tests may parse programs of their own meanwhile: at least ours was counted.)
        assert!(lazy_stats().0 > before);
    }
}

#[cfg(test)]
mod body_surface_tests {
    use super::*;

    /// Stream C: a real surface becomes the DI's mesh (its triangles and per-vertex frames); a
    /// topology that doesn't fit the points falls back to the strung synthetic mesh.
    #[test]
    fn surface_mesh_uses_real_triangles() {
        let pts = [[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [0.0, 10.0, 0.0], [0.0, 0.0, 10.0]];
        let topo = BodyTopo { normals: vec![[0.0, 0.0, 1.0]; 4], tris: vec![[0, 1, 2], [0, 2, 3], [1, 3, 2]] };
        assert!(topo.fits(4));
        let m = SkelMesh::from_surface(&pts, &topo);
        assert_eq!((m.triangles, m.vertices, m.bones), (3, 4, 4));
        assert_eq!(*m.res[0].0, vec![0, 1, 2, 0, 2, 3, 1, 3, 2]);
        // Tangent frame: the normal in Z (words 4..7 of each 8), X perpendicular to it.
        let tan: Vec<f32> = m.res[8].0.iter().map(|w| f32::from_bits(*w)).collect();
        assert_eq!(&tan[4..7], &[0.0, 0.0, 1.0]);
        let x = &tan[0..3];
        assert!((x[0] * x[0] + x[1] * x[1] + x[2] * x[2] - 1.0).abs() < 1e-5 && x[2].abs() < 1e-6);
        // Bad topologies: out-of-range index, normal count mismatch, no triangles.
        for bad in [BodyTopo { normals: vec![[0.0; 3]; 4], tris: vec![[0, 1, 9]] }, BodyTopo { normals: vec![[0.0; 3]; 3], tris: vec![[0, 1, 2]] }, BodyTopo { normals: vec![[0.0; 3]; 4], tris: vec![] }] {
            assert!(!bad.fits(4));
            let f = SkelMesh::from_surface(&pts, &bad);
            assert_eq!(f.triangles, 2, "strung: n - 2");
        }
    }
}

#[cfg(test)]
mod particle_read_tests {
    use super::*;

    /// The frozen `AttributeNames` slots resolve through the shader map's script-name table:
    /// each name's patched offset (relative to the frozen content) lands on one 8-byte slot.
    #[test]
    fn frozen_names_follow_the_script_name_table() {
        let names: Vec<String> = ["None", "Position", "Velocity", "Age"].iter().map(|s| s.to_string()).collect();
        // Frozen content starts at native 32; the names array at native 64 (frozen 32), 3 slots.
        let mut native = vec![0u8; 96];
        // Table: 3 names, written out of slot order, plus an unrelated name elsewhere.
        let mut t = vec![];
        let w = |t: &mut Vec<u8>, v: u32| t.extend_from_slice(&v.to_le_bytes());
        w(&mut t, 4);
        for (name, off) in [(2u32, 40u32), (1, 32), (3, 48), (0, 8)] {
            w(&mut t, name);
            w(&mut t, 0);
            w(&mut t, 1);
            w(&mut t, off);
        }
        native.extend_from_slice(&[7, 7]);
        native.extend_from_slice(&t);
        native.extend_from_slice(&[0; 9]);
        let got = frozen_names(&native, &names, 64, 3).expect("resolved");
        assert_eq!(got, ["Position", "Velocity", "Age"]);
        // Unpatched slots (`None` names) come back empty.
        assert_eq!(frozen_names(&native, &names, 56, 3).expect("partial"), ["", "Position", "Velocity"]);
        assert!(frozen_names(&native, &names, 200, 2).is_none(), "nothing patched there");
    }
}
