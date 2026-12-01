//! Drawing HL's Niagara renderers for [`super::Effect`]s.
//!
//! - **Sprites** (`NiagaraSpriteRendererProperties`): camera-facing (or velocity / custom
//!   aligned) quads from `Position`, `SpriteSize`, `SpriteRotation`, `Color`, `SubImageIndex`
//!   (HL's `SubImageSize` grid), `DynamicMaterialParameter`, pivot.
//! - **Ribbons**: particles grouped by `RibbonID`, ordered by `RibbonLinkOrder` (else age),
//!   built as screen-facing strips or HL's tube shape (`TubeSubdivisions`) with `RibbonWidth`
//!   and the renderer's UV distribution (`TiledOverRibbonLength` / scaled).
//! - **Mesh particles**: the renderer's static mesh per particle (`MeshOrientation`, `Scale`).
//! - **Lights**: a small pool of shadowless point lights (`Color`, `LightRadius` × `RadiusScale`).
//!
//! Everything is rebuilt on the CPU each frame into one mesh per HL material, drawn with
//! [`SpellVfxMaterial`] whose shader families mirror HL's particle master materials
//! (VFX_MM_Main, the ribbon/wispy masters, glow, flash/flare, lit smoke), parameterised by each
//! material instance's own retail parameters and textures. Screen-space distortion masters
//! (refraction / radial blur) are not drawn.

use std::collections::HashMap;
use std::sync::Arc;

use bevy::{
    asset::{RenderAssetUsages, uuid_handle},
    camera::visibility::NoFrustumCulling,
    light::NotShadowCaster,
    math::Affine3A,
    mesh::{Indices, MeshVertexAttribute, MeshVertexBufferLayoutRef, PrimitiveTopology},
    pbr::{MaterialPipeline, MaterialPipelineKey, MeshPipelineKey},
    prelude::*,
    render::{
        render_resource::{AsBindGroup, BlendState, RenderPipelineDescriptor, ShaderType, SpecializedMeshPipelineError, VertexFormat},
        storage::ShaderBuffer,
    },
    shader::ShaderRef,
};

use crate::render::vfx_instances::{self as vi, ATTRIBUTE_VFX_SLOT, VfxInstance};
use hlassets::niagara::asset::Renderer;
use hlassets::provider::Provider;

use super::{Effect, from_ue};

const SHADER: Handle<Shader> = uuid_handle!("3f6a1c28-8d4e-4b7a-9e15-c2a7b9d40e61");
/// `openhl::spellvfx_nodes` (nodes.wgsl): the UE / HL material nodes the ports share.
const NODES_SHADER: Handle<Shader> = uuid_handle!("9b7e2d41-5c3a-4f86-a1e0-6d2c8b47f915");
/// The spell VFX shader: the families and first ports (spellvfx.wgsl) + the later master ports
/// (ports.wgsl), one module.
pub const SHADER_SRC: &str = concat!(include_str!("spellvfx.wgsl"), "
", include_str!("ports.wgsl"), "
", include_str!("ports3.wgsl"));
pub const NODES_SRC: &str = include_str!("nodes.wgsl");
/// `VfxParams::g` slots (the graph ports' parameters).
pub const G_SLOTS: usize = 16;

#[path = "masters.rs"]
pub mod masters;
#[path = "ports.rs"]
pub mod ports;
#[path = "ports3.rs"]
pub mod ports3;

/// Per-vertex dynamic material parameter (HL `DynamicMaterialParameter`).
pub const ATTRIBUTE_DYN: MeshVertexAttribute = MeshVertexAttribute::new("SpellVfx_Dyn", 988_540_917, VertexFormat::Float32x4);
/// Per-vertex sub-image blend (HL sprite renderers' `bSubImageBlend`): frame B's UV, lerp.
pub const ATTRIBUTE_SUB: MeshVertexAttribute = MeshVertexAttribute::new("SpellVfx_SubUV", 988_540_918, VertexFormat::Float32x4);
/// Per-vertex second dynamic vector: the master's picks from `DynamicMaterialParameter1..3`
/// ([`masters::Master::dyn_pick`]; `OPENHL_SPELLMAT_DYN=0`: always 1).
pub const ATTRIBUTE_DYNB: MeshVertexAttribute = MeshVertexAttribute::new("SpellVfx_DynB", 988_540_919, VertexFormat::Float32x4);
/// Per-vertex UE `VertexColor`: the particle colour on sprites / ribbons, the mesh's own vertex
/// colour on CPU-built mesh particles (before 2026-10-19 they read the particle colour there).
pub const ATTRIBUTE_VCOL: MeshVertexAttribute = MeshVertexAttribute::new("SpellVfx_VertexColor", 988_540_920, VertexFormat::Float32x4);
/// A mesh particle's third UV set (UE TexCoord[2]; `VFX_MESH_UV2`, read as `sub.zw`):
/// `VFX_MM_AncMag_GooSwirl`'s swirl offset vector is (TexCoord[1].rg, TexCoord[2].r).
pub const ATTRIBUTE_MESH_UV2: MeshVertexAttribute = MeshVertexAttribute::new("SpellVfx_MeshUv2", 988_540_921, VertexFormat::Float32x2);

pub(super) fn build(app: &mut App) {
    if let Err(e) = app.world_mut().resource_mut::<Assets<Shader>>().insert(&NODES_SHADER, Shader::from_wgsl(NODES_SRC, "openhl/spellvfx/nodes.wgsl")) {
        error!("spellvfx: could not register the node library: {e}");
    }
    if let Err(e) = app.world_mut().resource_mut::<Assets<Shader>>().insert(&SHADER, Shader::from_wgsl(SHADER_SRC, "openhl/spellvfx/spellvfx.wgsl")) {
        error!("spellvfx: could not register the shader: {e}");
    }
    app.add_plugins((MaterialPlugin::<SpellVfxMaterial>::default(), MaterialPlugin::<SpellVfxInstMaterial>::default(), MaterialPlugin::<SpellVfxPullMaterial>::default()))
        .init_resource::<PullQueue>()
        .init_resource::<GpuLibrary>()
        .init_resource::<Batches>()
        .add_systems(PostUpdate, (draw_effects, prewarm).chain().after(TransformSystems::Propagate))
        .init_resource::<SpellAdapt>()
        .add_systems(Update, adapt_gain);
    if soft_particles() {
        info!("spellvfx: soft particles on (OPENHL_SPELLVFX_SOFT=1): depth prepass on every 3D camera");
        app.add_systems(Update, soft_prepass);
    }
    if let Some(render_app) = app.get_sub_app_mut(bevy::render::RenderApp) {
        render_app
            .init_resource::<PullWrites>()
            .add_systems(bevy::render::ExtractSchedule, extract_pull)
            .add_systems(bevy::render::Render, write_pull.in_set(bevy::render::RenderSystems::PrepareResources));
    }
}

/// `OPENHL_SPELLVFX_SOFT=1`: a depth prepass on the 3D cameras so HL's `DepthFade` (soft
/// particles: every spell master fades where it meets the floor / a wall, 5-200 cm) runs. Off by
/// default because it is only needed on Low / VeryLow: the shader fades whenever the view has a
/// prepass, and Medium / High / Ultra already have one (SSAO / TAA require it; also
/// `OPENHL_OCCLUSION=1`). On Low it would cost ~0.6-1.2 ms GPU + ~0.3 ms CPU (RC49b, env-escapes.md).
pub fn soft_particles() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_SPELLVFX_SOFT").is_ok_and(|v| v.trim() == "1"))
}

fn soft_prepass(mut commands: Commands, cams: Query<Entity, (With<Camera3d>, Without<bevy::core_pipeline::prepass::DepthPrepass>)>) {
    for c in &cams {
        commands.entity(c).insert(bevy::core_pipeline::prepass::DepthPrepass);
    }
}

// ---------------------------------------------------------------------------------------------
// Persistent sprite buffers (`OPENHL_SPELLVFX_SPRITE_BUFFERS`)
// ---------------------------------------------------------------------------------------------

/// `OPENHL_SPELLVFX_SPRITE_BUFFERS` (default on; `0`: a new `Mesh` per batch per frame, as
/// before). On: each sprite / ribbon / CPU mesh-particle batch draws a fixed template mesh (one
/// vertex per index slot) with [`SpellVfxPullMaterial`], whose storage buffer holds the batch's
/// indices and vertex attributes and is written in place each frame by [`write_pull`] (only the
/// bytes used). No `Mesh` asset is created per frame, so the render world's mesh allocation and
/// upload and the re-specialisation of each swapped mesh are gone (perf41: 35-43 new meshes,
/// 9-11.5 MiB, 10-14 ms of PrepareAssets per combat frame).
pub fn sprite_buffers() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_SPELLVFX_SPRITE_BUFFERS").is_ok_and(|v| v.trim() == "0"))
}

/// Words in a pull buffer for `ni` indices and `nv` vertices: a 4-word header (index count,
/// vertex count), the indices, then the vertex planes (positions 3, uv0 2, uv1 2, colour 4,
/// dynamic 4, normal 3, sub-UV 4, second dynamic 4, vertex colour 4 = 30 words per vertex). Matches `VFX_PULL` in spellvfx.wgsl.
pub const fn pull_words(ni: usize, nv: usize) -> usize {
    4 + ni + PULL_VERTEX_WORDS * nv
}
const PULL_VERTEX_WORDS: usize = 30;
/// Smallest pull buffer (bytes) and template (index slots); both grow by powers of two.
const PULL_MIN_BYTES: usize = 64 * 1024;
const PULL_MIN_SLOTS: usize = 1024;
/// Largest pull buffer (bytes): within wgpu's default 128 MiB storage binding. A bigger batch
/// draws through a per-frame mesh that frame.
const PULL_MAX_BYTES: usize = 64 * 1024 * 1024;
/// Frames a batch must stay under a quarter of its capacity before the buffer / template shrink.
const PULL_SHRINK_FRAMES: u32 = 300;

/// Perf-2 (allocator churn, ~100-125 MiB/s in fights): the render world hands each written
/// upload's emptied vectors back here and the next frame's batches swap them in, so the per-frame
/// geometry reuses its capacity instead of regrowing ten vectors per batch from empty every frame.
/// `OPENHL_SPELLVFX_PULL_RECYCLE=0` = the old move-out (fresh vectors each frame).
static PULL_SPARE: std::sync::Mutex<Vec<PullUpload>> = std::sync::Mutex::new(Vec::new());
/// Spare sets kept at most (one per batch drawn in a busy fight is plenty).
const PULL_SPARE_MAX: usize = 128;

fn pull_recycle() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_SPELLVFX_PULL_RECYCLE").map_or(true, |v| v.trim() != "0"))
}

/// One batch's geometry for this frame, moved to the render world and written into its buffer.
#[derive(Default)]
pub struct PullUpload {
    buffer: AssetId<ShaderBuffer>,
    idx: Vec<u32>,
    pos: Vec<[f32; 3]>,
    uv0: Vec<[f32; 2]>,
    uv1: Vec<[f32; 2]>,
    col: Vec<[f32; 4]>,
    dyn_: Vec<[f32; 4]>,
    nrm: Vec<[f32; 3]>,
    sub: Vec<[f32; 4]>,
    dynb: Vec<[f32; 4]>,
    vcol: Vec<[f32; 4]>,
}

impl PullUpload {
    /// Swaps this frame's geometry out of `b` for the spare's emptied (capacity-holding) vectors.
    fn take_from(b: &mut Batch, buffer: AssetId<ShaderBuffer>) -> Self {
        let mut u = if pull_recycle() { PULL_SPARE.lock().unwrap_or_else(std::sync::PoisonError::into_inner).pop().unwrap_or_default() } else { PullUpload::default() };
        u.buffer = buffer;
        std::mem::swap(&mut u.idx, &mut b.idx);
        std::mem::swap(&mut u.pos, &mut b.pos);
        std::mem::swap(&mut u.uv0, &mut b.uv0);
        std::mem::swap(&mut u.uv1, &mut b.uv1);
        std::mem::swap(&mut u.col, &mut b.col);
        std::mem::swap(&mut u.dyn_, &mut b.dyn_);
        std::mem::swap(&mut u.nrm, &mut b.nrm);
        std::mem::swap(&mut u.sub, &mut b.sub);
        std::mem::swap(&mut u.dynb, &mut b.dynb);
        std::mem::swap(&mut u.vcol, &mut b.vcol);
        u
    }

    /// Empties the vectors (keeping their capacity) and offers them for reuse.
    fn recycle(mut self) {
        if !pull_recycle() {
            return;
        }
        self.idx.clear();
        self.pos.clear();
        self.uv0.clear();
        self.uv1.clear();
        self.col.clear();
        self.dyn_.clear();
        self.nrm.clear();
        self.sub.clear();
        self.dynb.clear();
        self.vcol.clear();
        let mut spare = PULL_SPARE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if spare.len() < PULL_SPARE_MAX {
            spare.push(self);
        }
    }

    fn bytes(&self) -> usize {
        pull_words(self.idx.len(), self.pos.len()) * 4
    }

    /// Copies into `out` (at least [`Self::bytes`] long; a staging view, written once, never
    /// read) in the `VFX_PULL` layout: one slice copy per plane.
    fn fill(&self, mut out: wgpu::WriteOnly<'_, [u8]>) {
        // Every plane is exactly `nv` long (a short one would shift the next): pad with defaults.
        fn plane<const N: usize>(v: &[[f32; N]], nv: usize, d: [f32; N]) -> std::borrow::Cow<'_, [[f32; N]]> {
            if v.len() == nv { std::borrow::Cow::Borrowed(v) } else { std::borrow::Cow::Owned((0..nv).map(|i| v.get(i).copied().unwrap_or(d)).collect()) }
        }
        let mut at = 0;
        let mut put = |b: &[u8]| {
            out.slice(at..at + b.len()).copy_from_slice(b);
            at += b.len();
        };
        let nv = self.pos.len();
        put(u32_bytes(&[self.idx.len() as u32, nv as u32, 0, 0]));
        put(u32_bytes(&self.idx));
        put(f32_bytes(&self.pos));
        put(f32_bytes(&plane(&self.uv0, nv, [0.0; 2])));
        put(f32_bytes(&plane(&self.uv1, nv, [0.0; 2])));
        put(f32_bytes(&plane(&self.col, nv, [0.0; 4])));
        put(f32_bytes(&plane(&self.dyn_, nv, [0.0; 4])));
        put(f32_bytes(&plane(&self.nrm, nv, [0.0, 1.0, 0.0])));
        put(f32_bytes(&plane(&self.sub, nv, [0.0; 4])));
        put(f32_bytes(&plane(&self.dynb, nv, [1.0; 4])));
        put(f32_bytes(&plane(&self.vcol, nv, [1.0; 4])));
    }
}

/// The bytes of an `f32` array slice (native endian, as the GPU reads them).
fn f32_bytes<const N: usize>(s: &[[f32; N]]) -> &[u8] {
    // SAFETY: `[f32; N]` has no padding and every bit pattern is a valid `u8`; the length is the
    // slice's size in bytes and the lifetime is the input's.
    unsafe { std::slice::from_raw_parts(s.as_ptr().cast::<u8>(), std::mem::size_of_val(s)) }
}

fn u32_bytes(s: &[u32]) -> &[u8] {
    // SAFETY: as `f32_bytes`.
    unsafe { std::slice::from_raw_parts(s.as_ptr().cast::<u8>(), std::mem::size_of_val(s)) }
}

/// Main world: this frame's uploads (taken by [`extract_pull`]).
#[derive(Resource, Default)]
pub(super) struct PullQueue(Vec<PullUpload>);

/// Render world: the uploads of the frame being rendered.
#[derive(Resource, Default)]
struct PullWrites(Vec<PullUpload>);

/// Moves the frame's uploads into the render world with the rest of its extraction, so the
/// geometry matches the batch entities' extracted transforms (pipelined rendering).
fn extract_pull(mut main: ResMut<bevy::render::MainWorld>, mut out: ResMut<PullWrites>) {
    match main.get_resource_mut::<PullQueue>() {
        Some(mut q) => out.0 = std::mem::take(&mut q.0),
        None => out.0.clear(),
    }
}

/// Render-world ms of [`write_pull`] (sum, frames, bytes) for the spellvfx log.
static PULL_MS: std::sync::Mutex<(f32, u32, usize)> = std::sync::Mutex::new((0.0, 0, 0));

/// Mean render-world ms writing pull buffers, and mean KiB written, per frame since the last call.
pub fn take_pull_ms() -> (f32, f32) {
    let mut d = PULL_MS.lock().unwrap_or_else(|e| e.into_inner());
    let r = (d.0 / d.1.max(1) as f32, d.2 as f32 / 1024.0 / d.1.max(1) as f32);
    *d = (0.0, 0, 0);
    r
}

/// Writes each batch's geometry into its persistent buffer, in place and only the bytes used
/// (after PrepareAssets made the buffer, before the bind groups and the draw).
fn write_pull(mut w: ResMut<PullWrites>, bufs: Res<bevy::render::render_asset::RenderAssets<bevy::render::storage::GpuShaderBuffer>>, queue: Res<bevy::render::renderer::RenderQueue>) {
    let t = std::time::Instant::now();
    let mut bytes = 0;
    for u in w.0.drain(..) {
        let Some(g) = bufs.get(u.buffer) else {
            u.recycle();
            continue;
        };
        let n = u.bytes();
        if n as u64 > g.buffer.size() {
            u.recycle();
            continue;
        }
        let Some(size) = std::num::NonZeroU64::new(n as u64) else {
            u.recycle();
            continue;
        };
        if let Some(mut view) = queue.write_buffer_with(&g.buffer, 0, size) {
            u.fill(view.slice(..));
            bytes += n;
        }
        u.recycle();
    }
    let mut d = PULL_MS.lock().unwrap_or_else(|e| e.into_inner());
    d.0 += t.elapsed().as_secs_f32() * 1000.0;
    d.1 += 1;
    d.2 += bytes;
}

/// The template for `slots` index slots: one vertex per slot tagged with its slot, no indices.
/// Built once per capacity, shared by every batch, never modified.
fn pull_template(slots: usize) -> Mesh {
    let mut m = Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::RENDER_WORLD);
    m.insert_attribute(ATTRIBUTE_VFX_SLOT, bevy::mesh::VertexAttributeValues::Uint32((0..slots as u32).collect()));
    m
}

/// Power-of-two capacity for `need`, at least `min`.
fn pull_cap(need: usize, min: usize) -> usize {
    need.max(min).next_power_of_two()
}

/// A batch's persistent draw: entity, buffer, material and template capacity.
struct PullDraw {
    entity: Entity,
    buffer: Handle<ShaderBuffer>,
    material: Handle<SpellVfxPullMaterial>,
    bytes: usize,
    slots: usize,
    /// Consecutive frames under a quarter of the capacity.
    small: u32,
    /// Frames left before a new buffer / material / template draws (the mesh path draws meanwhile).
    warm: u32,
}

/// Frames a new pull draw waits for its material's bind group (prepared up to a frame after its buffer).
const PULL_WARM_FRAMES: u32 = 3;

// ---------------------------------------------------------------------------------------------
// Materials
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, ShaderType)]
pub struct VfxParams {
    /// family, flags, blend (0 additive, 1 translucent, 2 masked, 3 modulate), lit
    pub info: Vec4,
    pub channel: Vec4,
    pub remap_min: Vec4,
    pub remap_max: Vec4,
    /// remap exp, sphere-mask power, erosion min, erosion softness
    pub s0: Vec4,
    /// gain, opacity, emissive multiplier, erosion multiplier
    pub s1: Vec4,
    /// tiling U/V, speed U/V (texture 1)
    pub uv0: Vec4,
    /// tiling U/V, speed U/V (texture 2)
    pub uv1: Vec4,
    /// rotation (0–1 turns), radius, unused, unused
    pub uv2: Vec4,
    /// emissive gain (HL's emissive adaptation), lit-albedo gain, unused ×2
    pub exposure: Vec4,
    /// near-camera fade start (cm), fade distance (cm), enabled, soft-particle depth fade (cm, 0 = off)
    pub fade: Vec4,
    /// The graph ports' parameters (families 14+; [`masters::graph_mat`]); zero otherwise.
    pub g: [Vec4; G_SLOTS],
}

pub mod flag {
    pub const TEX0: u32 = 1;
    pub const TEX1: u32 = 2;
    pub const SPHERE: u32 = 4;
    pub const EROSION: u32 = 8;
    pub const TEX_COLOR: u32 = 16;
    pub const MUL_TEX1: u32 = 32;
    pub const USE_ALPHA: u32 = 64;
    pub const TWO_SIDED: u32 = 128;
    /// VFX_MM_UltraFlare: lerp(FlareColorEdge, FlareColorCenter, radial).
    pub const TWO_COLOR: u32 = 256;
    /// VFX_MM_GlowSharp: min(0.01 / r, 1)^1.6 × (1 − r), a hot point with a short halo.
    pub const GLOW_SHARP: u32 = 512;
    /// VFX_MM_UltraFlare: edge mask × texture shape a ring / torus; colour edge → centre.
    pub const ULTRA: u32 = 1024;
    /// VFX_MM_Shockwave: a band (Width) around the wipe position across V, panned noise mask,
    /// edge glow.
    pub const SHOCK: u32 = 2048;
    /// Third / fourth textures bound (the Protego masters sample up to four).
    pub const TEX2: u32 = 4096;
    pub const TEX3: u32 = 8192;
    /// `VFX_MM_AOE_Blast_01`'s `Invert Fresnel (B)` (the intersection term's fresnel).
    pub const INVERT: u32 = 16384;
    /// `VFX_PM_Ray_2Sided`: no texture; opacity = particle alpha x `VFX_MF_RayMaskForQuad` (a UV
    /// trapezoid per axis raised to Softness), emissive = particle colour (attack indicators' glint).
    pub const RAY: u32 = 32768;
    /// `VFX_MM_CandleFlame`: colour = Emissive Scale x tex.rgb + tex.a x HaloColor (`remap_min`).
    pub const HALO: u32 = 65536;
    /// `VFX_MM_LensFlare_Master(_v02)` *Use Dirt Mask*: emissive × lerp(1, dirt.rgb × dirt.a,
    /// *Dirt Mask Intensity*), the dirt map (`tex1`) sampled in **screen** space (`ScreenPosition`
    /// × *Dirt Mask Tiling*), as the Creator Kit graph does. Every muzzle / bolt lens flare has a
    /// `DirtMask` element (17 instances); without this it drew its anamorphic map untextured at
    /// ×3 boost: a bright clean streak instead of HL's faint smudge.
    pub const DIRT: u32 = 131_072;
    /// `VFX_MM_LitRain` (HL's snowflakes, `VFX_MI_LitSnow`): BaseColor = the `BaseColor` parameter
    /// (`remap_max`; the particle's colour is unused), opacity = particle alpha × the SubUV mask's R ×
    /// CameraDepthFade × max(dot(view dir, light dir)^`Sunlight falloff exponent` (s0.x),
    /// `Minimum opacity` (s0.y)).
    pub const LITRAIN: u32 = 262_144;
    /// HL's lens-flare masters with `MF_LensFlare`'s occlusion draw without the depth test (their
    /// light-source occlusion is the CPU's [`super::ports::flare_occlusion`]).
    pub const NO_DEPTH_TEST: u32 = 524_288;
    /// `VFX_MM_Main` *UseFlipbookAtlas* (Protego's impact blast, 8 x 8): the texture through
    /// `VFX_MF_FlipbookAtlas`; `g[0]` = (FlipbookSpeed, Rows, Columns, ParticleRelativeTime).
    pub const ATLAS: u32 = 1_048_576;
    /// `OPENHL_SPELLMAT_RADIAL_LEGACY=1`: Warp / PanningMesh draw their radial mask inverted, as
    /// before 2026-10-28 (Bombarda's caustic flash as a hollow ring).
    pub const RADIAL_LEGACY: u32 = 2_097_152;
}

/// Pipeline key of the sprite materials: [`flag::NO_DEPTH_TEST`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct SpellVfxKey {
    no_depth_test: bool,
}

fn no_depth_test(p: &VfxParams) -> bool {
    p.info.y as u32 & flag::NO_DEPTH_TEST != 0
}

impl From<&SpellVfxMaterial> for SpellVfxKey {
    fn from(m: &SpellVfxMaterial) -> Self {
        SpellVfxKey { no_depth_test: no_depth_test(&m.params) }
    }
}

impl From<&SpellVfxPullMaterial> for SpellVfxKey {
    fn from(m: &SpellVfxPullMaterial) -> Self {
        SpellVfxKey { no_depth_test: no_depth_test(&m.params) }
    }
}

/// HL's flares (`bDisableDepthTest`): the depth compare always passes.
fn apply_depth_key(descriptor: &mut RenderPipelineDescriptor, key: SpellVfxKey) {
    if key.no_depth_test
        && let Some(ds) = descriptor.depth_stencil.as_mut()
    {
        ds.depth_compare = Some(bevy::render::render_resource::CompareFunction::Always);
    }
}

/// Shader families (see spellvfx.wgsl).
pub mod family {
    pub const MAIN: u32 = 0;
    pub const RIBBON: u32 = 1;
    pub const GLOW: u32 = 2;
    pub const FLASH: u32 = 3;
    /// HL's `PM_WispyVapor_*` ribbon masters (tex.r × particle alpha, view-angle fade).
    pub const WISPY: u32 = 4;
    pub const LIT: u32 = 5;
    /// Screen-space distortion masters (`Refraction`, `RadialBlur*`, `Warp`,
    /// `TangentSpaceBlur`, `MotionBlur`): the opaque scene behind, offset by a normal map
    /// (Bevy's transmissive pass; `OPENHL_SPELLVFX_DISTORTION=0` hides them).
    pub const DISTORT: u32 = 6;
    /// Fresnel shells on mesh particles (HL's `VFX_MM_Bubble`, `VFX_MM_Radial_Blur_Refract_Glow`,
    /// `VFX_MM_AOE_Blast_01`, shockwave rings, `VFX_M_ProtegoShield_WaveLines`): colour ×
    /// particle colour, opacity from the view angle (edges bright, centre thin).
    pub const FRESNEL: u32 = 7;
    /// Solid mesh debris / chunks (`VFX_MM_BasicMRO*`, `VFX_MM_Debris`, `VFX_MM_IceChunks`,
    /// `VFX_MM_SolidMesh`, plain world masters): a lit albedo, alpha from the particle.
    pub const SOLID: u32 = 8;
    /// HL's `VFX_MM_Bubble` (Protego's shell, `VFX_MI_Protego_ColoredBubble_Avatar`), as its
    /// graph: two iridescence gradients looked up by the camera vector (offset by a panned
    /// iridescence normal map), lerped by one fresnel and masked by two more, × the master's
    /// diffuse gradient; emissive = Color × particle colour × (A + B).
    pub const BUBBLE: u32 = 9;
    /// HL's `VFX_M_ProtegoShield_WaveLines`, as its graph: the ring texture panned up the
    /// sphere and warped by two panned noise lookups, opacity × a rim fresnel (and HL's
    /// 200 cm depth fade).
    pub const WAVES: u32 = 10;
    /// HL's `VFX_MM_AOE_Blast_01` (Protego's intersection sphere, `VFX_MI_ProtegoOn` /
    /// `VFX_MI_ProtegoIntersection_V2`), as its graph: max(rim^Exp, intersection) × the
    /// inverted-fresnel cheap-contrast term × (1 − noise^Exp_8), wisps-modulated.
    pub const AOE: u32 = 11;
    /// HL's `VFX_MM_Radial_Blur_Refract_Glow` (Protego's glow sphere, shock spheres), as its
    /// emissive graph: a view-angle falloff peaking at *Emissive Falloff Bias* (center opacity →
    /// 1 → 0 at the silhouette with the center / edge softness exponents) × HL's fake-3D noise ×
    /// particle colour × the dynamic parameter's *Emissive*. (Its refraction isn't drawn.)
    pub const RGLOW: u32 = 12;
    /// HL's `VFX_MM_LightShaft_AngleFade` (the world / map beacons' light pillar,
    /// `VFX_SM_LightPillar`'s `VFX_MM_Cursor_*`), as its Creator Kit graph: S = Texture (default
    /// `VFX_T_FlareVertical02_D`, Mask tile/pan) × (Light Noise × mult + Light Noise B × mult B
    /// when *Use Light Noise*); emissive = Color × S × particle colour; opacity =
    /// S.r × Brightness mod × particle alpha × saturate(N·V) (the angle-biased fade that softens
    /// the shaft's sides), × DepthFade(FadeDistance) × the camera depth fade. Before v25 it fell to
    /// the flash family, which drew the noise texture as a flat hard-edged pale sheet (render-117 L4).
    pub const LIGHTSHAFT: u32 = 13;
    /// HL's `VFX_MM_UltraFlare`, its Creator Kit graph (spellvfx.wgsl `ultra_flare`): the polar
    /// noise flare (Stupefy / Flipendo / Petrificus flashes) with its colour bias / colour power,
    /// mask texture, edge mask x wipe erosion, alpha erosion, angle fade and depth fade.
    pub const ULTRA: u32 = 14;
    /// HL's `VFX_MM_Ribbon_Unlit`, its Creator Kit graph (`ribbon_unlit`): dynamic UV offsets /
    /// custom tiling / ModUV strength, ModUV distortion, second texture lerp / multiply, ribbon /
    /// advanced / middle-band masks, colour from the masked texture, fresnel and U masks.
    pub const RIBBON_UNLIT: u32 = 15;
    /// HL's `VFX_MM_PanningMesh`, its Creator Kit graph (`panning_mesh`): its own opacity
    /// (channel x mask x fresnel x the mesh's vertex colour through the sharp contrast curve),
    /// not the ribbon family's V edge mask.
    pub const PANMESH: u32 = 16;
    /// HL's `VFX_MM_Warp`, its Creator Kit graph (`warp_sprite`): a colour sprite with
    /// UV-distorted panning (before: hidden, no family drew it).
    pub const WARP: u32 = 17;
    // --- Later master ports (ports.rs / ports.wgsl), by duel-spell usage ---
    /// `VFX_MM_LensFlare_Master`, `_v02` and `VFX_MM_FlashAndGlow_Master` (`lens_flare`): colour map
    /// with chromatic aberration / sphere mask (+ chroma wheel) / procedural ring and rays, dirt
    /// mask, SoftenAndFade; `MF_LensFlare(_v02)`'s opacity and offset on the CPU ([`ports::Flare`]).
    pub const LENSFLARE: u32 = 18;
    /// `VFX_M_BasicGlow` and `VFX_M_radial_ramp` (`glow_port`).
    pub const GLOWPORT: u32 = 19;
    /// `VFX_MM_Flash_Soften` (`flash_soften`).
    pub const FLASHSOFT: u32 = 20;
    /// `VFX_MM_GlowSharp` (`glow_sharp`): hot point, chroma wheel or advanced rays.
    pub const GLOWSHARP2: u32 = 21;
    /// `VFX_MM_Specks_Cheap` (`specks`).
    pub const SPECKS: u32 = 22;
    /// `VFX_MM_Refraction` and `VFX_MM_RadialBlur_Distortion`'s refraction (`refraction_port`):
    /// UE's index-of-refraction offset of the scene behind (transmissive phase).
    pub const REFRACT: u32 = 23;
    /// `VFX_MM_SplineThicken_Pan` (`spline_thicken`): its `SplineThicken` width on the CPU ribbon
    /// builder, the tube normal's fresnel, the ray edge mask, panned texture colour / alpha.
    pub const SPLINE: u32 = 24;
    /// `PM_WispyVapor_Ribbon_darin_Niagara` / `PM_WispyVapor_Ribbon_Flippendo_A` (`wispy_vapor`):
    /// emissive = particle colour (or Color), opacity = texture.r x alpha x VertexColor.r x fades,
    /// plus their world-noise offset (vertex stage).
    pub const WISPY2: u32 = 25;
    /// `VFX_MM_FlameModUVBasic` (`flame_mod_uv`): Incendio / Confringo / Descendo fire meshes.
    pub const FLAME: u32 = 26;
    /// `VFX_MM_Shockwave` (`shockwave`): the wipe band through two distorted noise masks, edge glow,
    /// fresnel, and its index-of-refraction offset (drawn in the transmissive phase).
    pub const SHOCKWAVE: u32 = 27;
    /// `VFX_MM_Ribbon_Zap_Adv` (`ribbon_zap`): Bombarda / Diffindo lightning ribbons.
    pub const ZAP: u32 = 28;
    /// `VFX_MM_Ice_Deep` (`ice_deep`): Glacius' opaque subsurface ice (lit).
    pub const ICEDEEP: u32 = 29;
    /// `VFX_MM_Smoke_FakeLitBloomEA` (`smoke_fake_lit`): Incendio / Confringo / Glacius smoke, lit,
    /// with its CloudGrad fake shadow (curve atlas row) on the sphere + detail normal.
    pub const SMOKEFAKE: u32 = 30;
    /// `VFX_MM_RadialBlurShockwave` (`rb_shockwave`): the gradient-wipe band, colourised glow and
    /// refraction (transmissive phase); its HL velocity motion blur is not ported.
    pub const RBSHOCK: u32 = 31;
    /// `VFX_MM_lit`, `VFX_MM_ambient_lit`, `VFX_MM_lit_LowDirectionalIntensity` (`lit_port`): lit
    /// translucent smoke / dust (SubUV or flipbook-atlas texture, normal map, MF_Emissive, alpha
    /// erosion), its directional term x the master's TranslucencyDirectionalLightingIntensity.
    pub const LITPORT: u32 = 32;
    /// `VFX_MM_Panning` (`panning_port`): Descendo slashes, Expelliarmus debris glow.
    pub const PANNING: u32 = 33;
    /// `VFX_MM_FireFlipbook_CIN_Dragon_` (`fire_flipbook`): Incendio's orange fire rings.
    pub const FIREFB: u32 = 34;
    /// `VFX_MM_RibbonBolt` (`ribbon_bolt`): Transformation's swirl ribbons.
    pub const BOLT: u32 = 35;
    /// `VFX_MM_IceChunks` (`ice_chunks`): Glacius' ice meshes (Medium quality = its DefaultLit path).
    pub const ICECHUNK: u32 = 36;
    // --- Third pass (2026-10-20, ports3.rs / ports3.wgsl): the last 25 approximation masters ---
    /// `VFX_MM_SmokeAndFire_Lit` (`smoke_fire`): Incendio's lit fire blast (SubUV, alpha clip,
    /// MF_ColorPower glow, camera offset).
    pub const SMOKEFIRE: u32 = 37;
    /// `VFX_MM_AncMag_GooSwirl` (`goo_swirl`): the Ancient Magic goo spirals (curve-atlas profile,
    /// metallic lit, swirl WPO from TexCoord[1] / [2]).
    pub const GOO: u32 = 38;
    /// `VFX_MM_SnowLit_Masked` (`snow_lit`): Glacius' snow (two-sided foliage).
    pub const SNOWLIT: u32 = 39;
    /// `VFX_MM_BasicMRO_Masked`, `_DitherDissolve`, `_Masked_EmisAdapt` (`mro`): lit debris / ice
    /// meshes with MRO map, normal map, erosion, fresnel emissive.
    pub const MRO: u32 = 40;
    /// `VFX_MM_Debris` (`debris`): Diffindo's rock sprites (BiasPower4 tint, unlitness).
    pub const DEBRIS: u32 = 41;
    /// `VFX_MM_VertColorOnly` (`vert_color`): Glacius' terrain meshes.
    pub const VERTCOL: u32 = 42;
    /// `VFX_M_Lensflare_TB_Soft` (`lensflare_tb`): Diffindo's blade ring (DeriveHDRfromLDR).
    pub const LFTB: u32 = 43;
    /// `VFX_MM_Metaball` (`metaball`): Ancient Magic metaball streams.
    pub const METABALL: u32 = 44;
    /// `VFX_MM_Ribbon_Lit` (`ribbon_lit`): Confringo's lit trails.
    pub const RIBBONLIT: u32 = 45;
    /// `VFX_MM_Swipe` (`swipe`): Protego's impact swipe.
    pub const SWIPE: u32 = 46;
    /// `VFX_MM_Ribbon_Refraction` (`ribbon_refraction`): Disillusionment's wand trail.
    pub const RIBBONREFR: u32 = 47;
    /// `VFX_MM_RadialBlur3D` (`radial_blur_3d`): Bombarda / Transfiguration refraction spheres.
    pub const RB3D: u32 = 48;
    /// `VFX_MM_TangentSpaceBlur` (`tangent_blur`): Depulso / Descendo refraction meshes.
    pub const TSBLUR: u32 = 49;
    /// `VFX_MM_Radial_Blur_Refract_Depth_Glow` (`rb_depth_glow`): Glacius / Avada shock orb rings.
    pub const RBDGLOW: u32 = 50;
    /// `VFX_MM_GroundMist` (`ground_mist`): Protego's ground ring.
    pub const GROUNDMIST: u32 = 51;
    /// `VFX_MM_VolumetricRadialGradient` (`vol_gradient`): Imperio's flash.
    pub const VOLGRAD: u32 = 52;
    /// `VFX_MM_SubUV_Masked_Geo` (`subuv_geo`): Crucio's corruption goo ring.
    pub const SUBUVGEO: u32 = 53;
    /// `VFX_M_Spark_VelocityLerp` (`spark`): Avada Kedavra's spark shower.
    pub const SPARK: u32 = 54;
    /// `PM_Darkener_01` (`darkener`): Levioso's modulate darkener.
    pub const DARKENER: u32 = 55;
    /// `VFX_MM_AncMag_ShockRingA` (`shock_ring`): Ancient Magic Protego's shock ring (refraction).
    pub const SHOCKRING: u32 = 56;
    /// `VFX_MM_AshParticle` (`ash`): finisher / Protego / Expelliarmus embers and ash.
    pub const ASH: u32 = 57;
    /// The last port family (`masters::is_graph_family`).
    pub const LAST: u32 = 57;
}

#[derive(Clone, Debug)]
pub struct MatInfo {
    pub params: VfxParams,
    pub textures: [Option<String>; 4],
    pub alpha: AlphaMode,
    pub hidden: bool,
    /// HL's "Scale Particle by Camera Distance" (`MF_Particle_Camera_Scale` world-position
    /// offset): sprites grow by 1 + min(distance, max) / 512 cm. `Some(max)` when on.
    pub cam_scale_max: Option<f32>,
    /// `VFX_MM_GlowSharp`: largest on-screen size (fraction of the view height).
    pub max_screen: Option<f32>,
    /// Reads the scene behind it (distortion family).
    pub distort: bool,
    /// The master's `DynamicMaterialParameter1..3` picks for the second dynamic vector.
    pub dyn_pick: [u8; 4],
    /// Lens-flare masters: `MF_LensFlare(_v02)`'s per-particle terms ([`ports::Flare`]).
    pub flare: Option<ports::Flare>,
    /// `VFX_MM_SplineThicken_Pan`: the ribbon's thickening ([`ports::thicken_width`]).
    pub thicken: Option<[f32; 3]>,
    /// `VFX_MM_UltraFlare`'s camera offset ([`masters::GraphMat::cam_offset`]).
    pub cam_offset: Option<f32>,
    /// The third-pass ports' CPU sprite terms ([`ports3::CpuExtra`]).
    pub cpu: ports3::CpuExtra,
    /// What each `DynamicParameter` slot (0-3) reads when the emitter doesn't write it: the
    /// master's expression default ([`masters::dyn_defaults`]; UE's material default, not 1).
    pub dyn_default: [[f32; 4]; 4],
}

#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
#[bind_group_data(SpellVfxKey)]
pub struct SpellVfxMaterial {
    #[uniform(0)]
    pub params: VfxParams,
    #[texture(1)]
    #[sampler(2)]
    pub tex0: Handle<Image>,
    #[texture(3)]
    #[sampler(4)]
    pub tex1: Handle<Image>,
    #[texture(5)]
    #[sampler(6)]
    pub tex2: Handle<Image>,
    #[texture(7)]
    #[sampler(8)]
    pub tex3: Handle<Image>,
    pub alpha: AlphaMode,
    /// Distortion: drawn in the transmissive pass, reading the opaque scene.
    pub distort: bool,
}

impl Material for SpellVfxMaterial {
    fn vertex_shader() -> ShaderRef {
        ShaderRef::Handle(SHADER)
    }
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Handle(SHADER)
    }
    fn alpha_mode(&self) -> AlphaMode {
        distort_alpha_mode(self.alpha, self.distort)
    }
    fn reads_view_transmission_texture(&self) -> bool {
        self.distort
    }
    fn enable_prepass() -> bool {
        false
    }
    fn enable_shadows() -> bool {
        false
    }
    fn specialize(_pipeline: &MaterialPipeline, descriptor: &mut RenderPipelineDescriptor, layout: &MeshVertexBufferLayoutRef, _key: MaterialPipelineKey<Self>) -> Result<(), SpecializedMeshPipelineError> {
        let mut attrs = vec![
            Mesh::ATTRIBUTE_POSITION.at_shader_location(0),
            Mesh::ATTRIBUTE_UV_0.at_shader_location(1),
            Mesh::ATTRIBUTE_UV_1.at_shader_location(2),
            Mesh::ATTRIBUTE_COLOR.at_shader_location(3),
            ATTRIBUTE_DYN.at_shader_location(4),
            Mesh::ATTRIBUTE_NORMAL.at_shader_location(5),
            ATTRIBUTE_SUB.at_shader_location(7),
        ];
        // The second dynamic vector is optional: a mesh built without it (another module's
        // mesh, an older placeholder) reads 1 (`VFX_NO_DYNB`) instead of failing the pipeline.
        if layout.0.contains(ATTRIBUTE_DYNB) {
            attrs.push(ATTRIBUTE_DYNB.at_shader_location(8));
        } else {
            descriptor.vertex.shader_defs.push("VFX_NO_DYNB".into());
        }
        if layout.0.contains(ATTRIBUTE_VCOL) {
            attrs.push(ATTRIBUTE_VCOL.at_shader_location(9));
        } else {
            descriptor.vertex.shader_defs.push("VFX_NO_VCOL".into());
        }
        descriptor.vertex.buffers = vec![layout.0.get_layout(&attrs)?];
        // Particles never back-face cull; translucent particles don't write depth.
        descriptor.primitive.cull_mode = None;
        if let Some(ds) = descriptor.depth_stencil.as_mut() {
            ds.depth_write_enabled = Some(false);
        }
        apply_depth_key(descriptor, _key.bind_group_data);
        distort_blend(descriptor, _key.mesh_key);
        Ok(())
    }
}

/// Distortion materials read the scene copy Bevy takes for its transmissive phase. Blended
/// materials are drawn in the transparent phase, where that copy only exists when something else
/// happens to be transmissive (else Bevy binds a black fallback) and would paint the opaque-only
/// scene over the smoke and shields drawn before them. So they report a non-blended mode, which
/// Bevy routes into the transmissive phase (always copied, drawn before every translucent effect),
/// and [`distort_blend`] puts the straight-alpha blend back on the pipeline.
/// `OPENHL_SPELLVFX_DISTORT_TRANSMISSIVE=0`: keep them blended in the transparent phase.
pub fn distort_transmissive() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_SPELLVFX_DISTORT_TRANSMISSIVE").is_ok_and(|v| v.trim() == "0"))
}

fn distort_alpha_mode(alpha: AlphaMode, distort: bool) -> AlphaMode {
    if distort && distort_transmissive() { AlphaMode::Opaque } else { alpha }
}

/// A distortion pipeline in the transmissive phase (opaque key, so Bevy left blending off):
/// straight alpha over the scene, no depth write.
fn distort_blend(descriptor: &mut RenderPipelineDescriptor, key: MeshPipelineKey) {
    if !key.contains(MeshPipelineKey::READS_VIEW_TRANSMISSION_TEXTURE) || key.intersection(MeshPipelineKey::BLEND_RESERVED_BITS) != MeshPipelineKey::BLEND_OPAQUE {
        return;
    }
    if let Some(f) = descriptor.fragment.as_mut() {
        for t in f.targets.iter_mut().flatten() {
            t.blend = Some(BlendState::ALPHA_BLENDING);
        }
    }
}

/// [`SpellVfxMaterial`] for instanced mesh particles (`render::vfx_instances`): the same parameters
/// and textures, plus the batch's instance storage buffer (binding 9) and `VFX_INSTANCED` in the
/// shader (vertex layout POSITION, UV_0, NORMAL, VFX_SLOT).
#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
pub struct SpellVfxInstMaterial {
    #[uniform(0)]
    pub params: VfxParams,
    #[texture(1)]
    #[sampler(2)]
    pub tex0: Handle<Image>,
    #[texture(3)]
    #[sampler(4)]
    pub tex1: Handle<Image>,
    #[texture(5)]
    #[sampler(6)]
    pub tex2: Handle<Image>,
    #[texture(7)]
    #[sampler(8)]
    pub tex3: Handle<Image>,
    #[storage(9, read_only)]
    pub instances: Handle<ShaderBuffer>,
    pub alpha: AlphaMode,
    pub distort: bool,
}

impl Material for SpellVfxInstMaterial {
    fn vertex_shader() -> ShaderRef {
        ShaderRef::Handle(SHADER)
    }
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Handle(SHADER)
    }
    fn alpha_mode(&self) -> AlphaMode {
        distort_alpha_mode(self.alpha, self.distort)
    }
    fn reads_view_transmission_texture(&self) -> bool {
        self.distort
    }
    fn enable_prepass() -> bool {
        false
    }
    fn enable_shadows() -> bool {
        false
    }
    fn specialize(_pipeline: &MaterialPipeline, descriptor: &mut RenderPipelineDescriptor, layout: &MeshVertexBufferLayoutRef, _key: MaterialPipelineKey<Self>) -> Result<(), SpecializedMeshPipelineError> {
        let mut attrs = vec![Mesh::ATTRIBUTE_POSITION.at_shader_location(0), Mesh::ATTRIBUTE_UV_0.at_shader_location(1), Mesh::ATTRIBUTE_NORMAL.at_shader_location(5), ATTRIBUTE_VFX_SLOT.at_shader_location(6)];
        // The mesh's vertex colour (`inst_ensure` adds it); a template without it reads white.
        if layout.0.contains(Mesh::ATTRIBUTE_COLOR) {
            attrs.push(Mesh::ATTRIBUTE_COLOR.at_shader_location(3));
        } else {
            descriptor.vertex.shader_defs.push("VFX_NO_MESH_COLOR".into());
        }
        if layout.0.contains(Mesh::ATTRIBUTE_UV_1) {
            attrs.push(Mesh::ATTRIBUTE_UV_1.at_shader_location(2));
            descriptor.vertex.shader_defs.push("VFX_MESH_UV1".into());
        }
        if layout.0.contains(ATTRIBUTE_MESH_UV2) {
            attrs.push(ATTRIBUTE_MESH_UV2.at_shader_location(4));
            descriptor.vertex.shader_defs.push("VFX_MESH_UV2".into());
        }
        descriptor.vertex.buffers = vec![layout.0.get_layout(&attrs)?];
        descriptor.vertex.shader_defs.push("VFX_INSTANCED".into());
        if let Some(f) = descriptor.fragment.as_mut() {
            f.shader_defs.push("VFX_INSTANCED".into());
        }
        descriptor.primitive.cull_mode = None;
        if let Some(ds) = descriptor.depth_stencil.as_mut() {
            ds.depth_write_enabled = Some(false);
        }
        distort_blend(descriptor, _key.mesh_key);
        Ok(())
    }
}

/// [`SpellVfxMaterial`] for the persistent sprite buffers ([`sprite_buffers`]): the same
/// parameters and textures, plus the batch's pull buffer (binding 9) and `VFX_PULL` in the shader
/// (vertex layout: the template's slot only).
#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
#[bind_group_data(SpellVfxKey)]
pub struct SpellVfxPullMaterial {
    #[uniform(0)]
    pub params: VfxParams,
    #[texture(1)]
    #[sampler(2)]
    pub tex0: Handle<Image>,
    #[texture(3)]
    #[sampler(4)]
    pub tex1: Handle<Image>,
    #[texture(5)]
    #[sampler(6)]
    pub tex2: Handle<Image>,
    #[texture(7)]
    #[sampler(8)]
    pub tex3: Handle<Image>,
    #[storage(9, read_only)]
    pub geometry: Handle<ShaderBuffer>,
    pub alpha: AlphaMode,
    pub distort: bool,
}

impl SpellVfxPullMaterial {
    fn from_base(base: &SpellVfxMaterial, geometry: Handle<ShaderBuffer>) -> Self {
        Self { params: base.params, tex0: base.tex0.clone(), tex1: base.tex1.clone(), tex2: base.tex2.clone(), tex3: base.tex3.clone(), geometry, alpha: base.alpha, distort: base.distort }
    }
}

impl Material for SpellVfxPullMaterial {
    fn vertex_shader() -> ShaderRef {
        ShaderRef::Handle(SHADER)
    }
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Handle(SHADER)
    }
    fn alpha_mode(&self) -> AlphaMode {
        distort_alpha_mode(self.alpha, self.distort)
    }
    fn reads_view_transmission_texture(&self) -> bool {
        self.distort
    }
    fn enable_prepass() -> bool {
        false
    }
    fn enable_shadows() -> bool {
        false
    }
    fn specialize(_pipeline: &MaterialPipeline, descriptor: &mut RenderPipelineDescriptor, layout: &MeshVertexBufferLayoutRef, _key: MaterialPipelineKey<Self>) -> Result<(), SpecializedMeshPipelineError> {
        descriptor.vertex.buffers = vec![layout.0.get_layout(&[ATTRIBUTE_VFX_SLOT.at_shader_location(6)])?];
        descriptor.vertex.shader_defs.push("VFX_PULL".into());
        if let Some(f) = descriptor.fragment.as_mut() {
            f.shader_defs.push("VFX_PULL".into());
        }
        descriptor.primitive.cull_mode = None;
        if let Some(ds) = descriptor.depth_stencil.as_mut() {
            ds.depth_write_enabled = Some(false);
        }
        apply_depth_key(descriptor, _key.bind_group_data);
        distort_blend(descriptor, _key.mesh_key);
        Ok(())
    }
}

/// HL's VFX masters don't show emissive at the scene's exposure: they route it through
/// `MF_BloomAdaptation` / `MF_AutoExposureAdaptation` (`MP_EmissiveAdaptation`, driven by
/// `D_EmissiveAdaptationSettings`), which divides the current eye adaptation back out so a spell
/// reads the same by day and by night. The net effect is a constant display gain on HL's
/// emissive values (`OPENHL_SPELLVFX_GAIN`, default 0.25, tuned on daylight runs; scaled down at night by `adapt_gain`).
fn exposure_vec() -> Vec4 {
    let gain = std::env::var("OPENHL_SPELLVFX_GAIN").ok().and_then(|x| x.trim().parse::<f32>().ok()).filter(|g| g.is_finite() && *g > 0.0).unwrap_or(0.25);
    let lit = std::env::var("OPENHL_SPELLVFX_LIT").ok().and_then(|x| x.trim().parse::<f32>().ok()).filter(|g| g.is_finite() && *g > 0.0).unwrap_or(1.0);
    // Lit VFX normals face the viewer (UE's TwoSidedSign), see `finish` in spellvfx.wgsl; Cascade
    // emitters only ([`view_face_for`]). `OPENHL_SPELLVFX_LIT_VIEWFACE=0` restores the front-face flip.
    let view_face = if std::env::var("OPENHL_SPELLVFX_LIT_VIEWFACE").is_ok_and(|v| v.trim() == "0") { 0.0 } else { 1.0 };
    // w: `OPENHL_SPELLMAT=legacy` (the graph ports' MF_Near_Camera_Fade measures the distance, as
    // before 2026-10-19, instead of UE's PixelDepth).
    Vec4::new(gain, lit, view_face, if masters::legacy() { 1.0 } else { 0.0 })
}

/// The view-facing lit normal is for Cascade emitters only (the waterfall spray it was found on).
/// Niagara lit sprites in spells (Incendio / Bombarda / Confringo smoke) were tuned with the
/// `front` flip and turned near-black under view-facing normals (spelllit A/B, 2026-10-15), so a
/// material keeps the flip unless a Cascade emitter draws with it. `first`: the material was just
/// read (a Niagara emitter clears the flag); a later Cascade user sets it back.
pub fn view_face_for(m: &mut MatInfo, cascade: bool, first: bool) {
    if cascade {
        m.params.exposure.z = exposure_vec().z;
    } else if first {
        m.params.exposure.z = 0.0;
    }
}

/// The scene EV100 the display gain was tuned at (daylight courtyard, `daynight` estimate).
const GAIN_REF_EV: f32 = 14.8;
/// `AppliedExposure` stops at that daylight reference (render-55: about +0.7 in Hogsmeade's noon sun).
const APPLIED_REF_STOPS: f32 = 0.7;
/// `VFX_MM_CandleFlame`'s `Emissive Scale` default in the cooked master (`CachedExpressionData` scalar 20.0; the material
/// reader does not decode master defaults), times particle colour (4, 2.6, 2.5): HL's flame is far brighter than a plain sprite.
const CANDLE_FLAME_EMISSIVE: f32 = 20.0;

/// HL's emissive adaptation cancels the eye adaptation; ours happens after the material, in
/// Bevy's auto exposure (tonemapping), so a fixed gain gets brightened by every stop the eye
/// opens at night. Follow the day/night rig's scene EV instead: the gain drops by one stop per
/// stop the scene darkens (at most 8). Materials are only touched when it changes by > 3 %.
/// The current adaptation factor (1 by day), shared with the particle lights.
#[derive(Resource)]
pub struct SpellAdapt(pub f32);

impl Default for SpellAdapt {
    fn default() -> Self {
        SpellAdapt(1.0)
    }
}

#[allow(clippy::too_many_arguments)]
fn adapt_gain(dn: Option<Res<crate::daynight::DayNight>>, lib: Res<GpuLibrary>, mut mats: ResMut<Assets<SpellVfxMaterial>>, mut imats: ResMut<Assets<SpellVfxInstMaterial>>, mut pmats: ResMut<Assets<SpellVfxPullMaterial>>, batches: Res<Batches>, mut adapt: ResMut<SpellAdapt>, mut last: Local<(f32, f32)>, applied: Option<Res<crate::render::postfx::AppliedExposure>>, time: Res<Time>, mut smooth: Local<Option<f32>>, indoors: Option<Res<crate::render::meter::IndoorExposure>>) {
    if lib.materials.is_empty() {
        return;
    }
    // MP_EmissiveAdaptation's OutdoorsDayTime boost: D_EmissiveAdaptationSettings'
    // DefaultOutdoorsDaytimeBoost (1 EV) x outdoors-by-day (the day rig's weight, 0 enclosed).
    let odt = outdoors_daytime_ev(dn.as_deref().map(|d| d.dayness), indoors.as_deref().is_some_and(|i| i.indoors));
    OUTDOORS_DAYTIME.store(odt);
    // The eye HL's emissive adaptation cancels is the exposure actually APPLIED (auto exposure after the PPV
    // clamps: +0.7 stops in noon sun, +11 in a dark interior): the gain falls by one stop per stop of it above the
    // daylight reference. Before the first readback / with fixed exposure: the day/night rig's scene EV.
    let target = match applied.as_deref().and_then(|a| a.stops).filter(|s| s.is_finite()) {
        Some(stops) => -(stops - APPLIED_REF_STOPS),
        None => {
            let Some(dn) = dn.filter(|d| d.scene_ev.is_finite() && d.scene_ev != 0.0) else { return };
            dn.scene_ev - GAIN_REF_EV
        }
    }
    .clamp(-12.0, 3.0);
    // The readback steps every ~2 s: ease (log2 domain, ~1 s time constant).
    let e = smooth.get_or_insert(target);
    *e += (target - *e) * (time.delta_secs() * 1.0).clamp(0.0, 1.0);
    let k = 2f32.powf(*e);
    adapt.0 = k;
    if last.0 > 0.0 && (k / last.0 - 1.0).abs() < 0.03 && (odt - last.1).abs() < 0.03 {
        return;
    }
    *last = (k, odt);
    let base = exposure_vec().x;
    // The graph ports' fade.w (their depth fades are in the graph; `finish` reads fade.w for
    // families below 14 only).
    let set = |p: &mut VfxParams| {
        p.exposure.x = base * k;
        if masters::is_graph_family(p.info.x as u32) {
            p.fade.w = odt;
        }
    };
    for (h, ..) in lib.materials.values() {
        if let Some(mut m) = mats.get_mut(h) {
            set(&mut m.params);
        }
    }
    for g in batches.inst.values().flatten() {
        for ch in &g.chunks {
            if let Some(mut m) = imats.get_mut(&ch.material) {
                set(&mut m.params);
            }
        }
    }
    for pd in batches.batches.values().filter_map(|b| b.pull.as_ref()) {
        if let Some(mut m) = pmats.get_mut(&pd.material) {
            set(&mut m.params);
        }
    }
}

/// D_EmissiveAdaptationSettings' `DefaultOutdoorsDaytimeBoost` (EV; its "Physical Defaults" bloom
/// boost expression, `GlobalExposureConstant` DefaultOutdoorsDaytimeBoost = 1.0).
pub const OUTDOORS_DAYTIME_BOOST_EV: f32 = 1.0;

/// MP_EmissiveAdaptation's outdoor daytime boost in EV: `OUTDOORS_DAYTIME_BOOST_EV` x OutdoorsDayTime
/// (the day rig's weight outdoors, 0 enclosed or with no day/night). A port's emissive is x
/// lerp(1, 2^this, its "Daytime Boost" input) (`ports3.wgsl` `daytime_boost`).
/// `OPENHL_SPELLMAT_DAYTIME_BOOST=0` turns it off.
pub fn outdoors_daytime_ev(dayness: Option<f32>, indoors: bool) -> f32 {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *OFF.get_or_init(|| std::env::var("OPENHL_SPELLMAT_DAYTIME_BOOST").is_ok_and(|v| v.trim() == "0")) || indoors {
        return 0.0;
    }
    OUTDOORS_DAYTIME_BOOST_EV * dayness.unwrap_or(0.0).clamp(0.0, 1.0)
}

/// The current [`outdoors_daytime_ev`] (new materials start from it).
struct AtomicF32(std::sync::atomic::AtomicU32);
impl AtomicF32 {
    fn load(&self) -> f32 {
        f32::from_bits(self.0.load(std::sync::atomic::Ordering::Relaxed))
    }
    fn store(&self, v: f32) {
        self.0.store(v.to_bits(), std::sync::atomic::Ordering::Relaxed);
    }
}
static OUTDOORS_DAYTIME: AtomicF32 = AtomicF32(std::sync::atomic::AtomicU32::new(0));

/// `OPENHL_SNOW_MATERIAL=0`: HL's `VFX_MM_LitRain` sprites (the snowfall's `VFX_MI_LitSnow`) draw as
/// before RC45-fix: classified as VFX_MM_Main with no texture, i.e. solid square chips.
fn litrain_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_SNOW_MATERIAL").is_ok_and(|v| v.trim() == "0" || v.trim().eq_ignore_ascii_case("off")))
}

/// Masters whose opacity goes through `MF_Near_Camera_Fade` (saturate((depth − start) / distance)).
fn has_near_camera_fade(master: &str) -> bool {
    matches!(
        master,
        "vfx_mm_main" | "vfx_mm_panningmesh" | "vfx_mm_ribbon_lit" | "vfx_mm_ribbon_unlit" | "vfx_mm_ribbon_refraction" | "vfx_mm_smokeandfire_lit" | "vfx_mm_lit" | "vfx_mm_ambient_lit" | "vfx_m_basicglow" | "vfx_mm_warp" | "vfx_mm_tangentspaceblur" | "vfx_mm_refraction"
    ) || master.starts_with("vfx_mm_main")
}

/// The pre-2026-10-19 classifier: a master's family from substrings of its (lower-case) name.
/// Only the fallback for masters outside the census ([`masters::MASTERS`]) and the
/// `OPENHL_SPELLMAT=legacy` escape.
pub fn legacy_family(ml: &str, litrain: bool) -> u32 {
    if ml == "vfx_mm_bubble" {
        family::BUBBLE
    } else if litrain {
        family::LIT
    } else if ml.contains("wavelines") {
        family::WAVES
    } else if ml.contains("aoe_blast") {
        family::AOE
    } else if ml.contains("radial_blur_refract") {
        family::RGLOW
    } else if ml.contains("bubble") || ml.contains("shockring") || ml.contains("wavelines") || ml.contains("ice_deep") || ml.contains("goo") {
        family::FRESNEL
    } else if ml.contains("refraction") || ml.contains("radialblur") || ml.contains("distortion") || ml.contains("warp") || ml.contains("motionblur") || ml.contains("tangentspaceblur") {
        family::DISTORT
    } else if ml.contains("basicmro") || ml.contains("basicsro") || ml.contains("debris") || ml.contains("icechunks") || ml.contains("solidmesh") || ml.contains("vertcoloronly") || ml.contains("blockout") || ml.contains("detaillayer") || ml.contains("worldgrid") || ml.contains("ashparticle") {
        family::SOLID
    } else if ml.contains("wispy") {
        family::WISPY
    } else if ml.contains("ribbon") || ml.contains("panning") || ml.contains("splinethicken") || ml.contains("swipe") || ml.contains("_zap") {
        family::RIBBON
    } else if ml.contains("basicglow") || ml.contains("radial_ramp") || ml.contains("metaball") || ml.contains("glowsharp") || ml.contains("specks") {
        family::GLOW
    } else if ml.contains("candleflame") || ml == "vfx_pm_ray_2sided" {
        family::FLASH
    } else if ml.contains("lightshaft_anglefade") {
        family::LIGHTSHAFT
    } else if ml.contains("flash") || ml.contains("flare") || ml.contains("lightshaft") || ml.contains("vfx_mm_shockwave") {
        family::FLASH
    } else if ml.ends_with("_lit") || ml.contains("lit_") || ml.contains("smoke") || ml.contains("snow") || ml.contains("ambient_lit") || ml == "vfx_mm_lit" {
        family::LIT
    } else {
        family::MAIN
    }
}

/// HL material instance → shader family + parameters (decoded from the retail material chain).
pub fn mat_info(p: &Provider, path: &str, renderer_kind: &str) -> MatInfo {
    mat_info_bound(p, path, renderer_kind, &[])
}

/// [`mat_info`] with a renderer's `MaterialParameterBindings` applied: each (scalar parameter,
/// value) overrides the instance's own value, as Niagara's renderer does on its material
/// instance (e.g. HL's lens-flare v03 core binds `FadeDistance` to the emitter's 100 cm).
pub fn mat_info_bound(p: &Provider, path: &str, renderer_kind: &str, binds: &[(String, f32)]) -> MatInfo {
    let mut m = hlassets::decode::material::decode_path(p, path).ok();
    if let Some(m) = m.as_mut() {
        for (n, v) in binds.iter().rev() {
            m.scalars.insert(0, (n.clone(), *v, "Niagara MaterialParameterBindings".into()));
        }
    }
    let master = m.as_ref().and_then(|m| m.chain.last().map(|c| c.name.clone())).unwrap_or_default();
    let ml = master.to_ascii_lowercase();
    let scalar = |n: &str| m.as_ref().and_then(|m| m.scalars.iter().find(|s| s.0.eq_ignore_ascii_case(n)).map(|s| s.1));
    let vector = |n: &str| m.as_ref().and_then(|m| m.vectors.iter().find(|s| s.0.eq_ignore_ascii_case(n)).map(|s| Vec4::from(s.1)));
    let switch = |n: &str| m.as_ref().and_then(|m| m.switches.iter().find(|s| s.0.eq_ignore_ascii_case(n)).map(|s| s.1));
    let texture = |n: &str| m.as_ref().and_then(|m| m.textures.iter().find(|s| s.0.eq_ignore_ascii_case(n)).and_then(|s| s.1.clone()));
    // Texture parameters only; screen-space dirt masks are never a sprite's own texture.
    let first_tex = || m.as_ref().and_then(|m| m.textures.iter().filter(|s| !s.0.to_ascii_lowercase().contains("dirt")).find_map(|s| s.1.clone()));
    // Textures the master itself samples (its defaults), e.g. a flare master's built-in map.
    let referenced = |want: &str| m.as_ref().and_then(|m| m.chain.iter().flat_map(|c| c.referenced_textures.iter()).find(|t| want.is_empty() || t.to_ascii_lowercase().contains(want)).cloned());
    // Blend mode: the instance's override, else the base material's.
    let blend = m
        .as_ref()
        .and_then(|m| m.chain.iter().find_map(|c| c.overrides.iter().find(|o| o.0 == "BlendMode").map(|o| o.1.clone())).or_else(|| m.chain.last().and_then(|c| c.render.iter().find(|r| r.0 == "BlendMode").map(|r| r.1.clone()))))
        .unwrap_or_else(|| "BLEND_Translucent".into());
    let two_sided = m.as_ref().and_then(|m| m.chain.last().and_then(|c| c.render.iter().find(|r| r.0 == "TwoSided").map(|r| r.1 == "True"))).unwrap_or(true);
    // VFX_MM_LitRain's sprite path (not `IsSheet`, whose rain-sheet branch is not ported):
    // `OPENHL_SNOW_MATERIAL=0` draws it as before (an untextured VFX_MM_Main quad: square chips).
    let litrain = ml == "vfx_mm_litrain" && !switch("IsSheet").unwrap_or(false) && litrain_enabled();
    // The census master (exact package path), else the name classifier (world / ambient masters).
    let master_path = m.as_ref().and_then(|m| m.chain.last().map(|c| c.path.clone())).unwrap_or_default();
    let spec = if masters::legacy() { None } else { masters::lookup(&master_path) };
    let fam = match spec {
        Some(sp) => sp.family,
        _ => legacy_family(&ml, litrain),
    };
    let dyn_pick = spec.map_or(masters::NO_PICK, |sp| sp.dyn_pick);
    let census_hidden = spec.is_some_and(|sp| sp.port == masters::Port::Hidden);
    let unlit_nofade = spec.is_some() && ml == "vfx_mm_unlit_nofade";
    if masters::is_graph_family(fam)
        && let Some(md) = m.as_ref()
    {
        let mut mi = graph_mat_info(p, md, fam, &blend, two_sided, dyn_pick, &master_path);
        mi.dyn_default = masters::dyn_defaults(&master_path);
        return mi;
    }
    // VFX_MM_Main's flipbook-atlas parameters (`flag::ATLAS`), into `g[0]`.
    let mut atlas: Option<Vec4> = None;
    let mut flags = 0u32;
    let mut textures: [Option<String>; 4] = [None, None, None, None];
    match fam {
        family::LIT if litrain => {
            // VFX_MM_LitRain (Creator Kit graph): `UseSubUV` picks `SubUVTexture` (the master's
            // `VFX_T_SnowFlakeTile_D` flipbook) over `MaskTexture`; only its R is read.
            textures[0] = if switch("UseSubUV").unwrap_or(false) { texture("SubUVTexture").or_else(|| referenced("snowflake")) } else { texture("MaskTexture") };
            flags |= flag::USE_ALPHA | flag::LITRAIN;
        }
        family::MAIN | family::LIT => {
            let sub = switch("Use SubUV Texture").unwrap_or(false);
            if fam == family::MAIN && switch("UseFlipbookAtlas").unwrap_or(false) && main_atlas() {
                flags |= flag::ATLAS;
                atlas = Some(Vec4::new(scalar("FlipbookSpeed").unwrap_or(0.5), scalar("Rows").unwrap_or(8.0), scalar("Columns").unwrap_or(8.0), if switch("ParticleRelativeTime").unwrap_or(false) { 1.0 } else { 0.0 }));
            }
            textures[0] = if sub { texture("Texture SubUV") } else { None }.or_else(|| texture("Texture")).or_else(|| texture("Texture SubUV")).or_else(first_tex);
            if switch("Use SphereMask").unwrap_or(false) {
                flags |= flag::SPHERE;
            }
            if switch("Use Alpha Erosion").unwrap_or(false) {
                flags |= flag::EROSION;
            }
            if switch("Use Texture For Emissive Color").unwrap_or(true) {
                flags |= flag::TEX_COLOR;
            }
            if switch("Use Alpha").unwrap_or(true) {
                flags |= flag::USE_ALPHA;
            }
            if ml.contains("flamemoduv") {
                // VFX_MM_FlameModUV*: colour = particle × Emissive Color; opacity = the master's
                // flame mask (its own `VFX_T_FlameBasic_D` unless overridden) × particle alpha.
                textures[0] = texture("Texture").or_else(|| texture("Mask Texture")).or_else(|| referenced("flamebasic")).or_else(|| referenced("flame"));
                flags &= !flag::TEX_COLOR;
            }
            if ml.contains("smoke_fakelit") {
                // VFX_MM_Smoke_FakeLit*: opacity = the `Opacity Mask Texture`'s colour through its
                // `Alpha Channel` mask (R by default; the mask's own alpha is a constant 1) x particle
                // alpha; base = particle colour x the CloudGrad fake shadow, never the texture's colour.
                // Reading the alpha drew every Incendio smoke ring as a dark lit rectangle (trailer d5).
                textures[0] = texture("Opacity Mask Texture").or_else(|| referenced("smokecloud")).or_else(first_tex);
                flags &= !flag::TEX_COLOR;
            }
            if ml.contains("smokeandfire") {
                // VFX_MM_SmokeAndFire_Lit: base = Smoke Color × dot((.3,.4,.3), 1 − tex.rgb),
                // opacity = ParticleTexture.a × particle alpha (its normal map is not the colour).
                textures[0] = texture("ParticleTexture").or_else(|| referenced("smoke_8x4_d"));
                flags |= flag::TEX_COLOR;
            }
            if ml.contains("fireflipbook") {
                // VFX_MM_FireFlipbook_CIN_Dragon_: lerp(Dark, Param, mask^Exp_1) × mask × alpha,
                // mask = the texture's green; the master's own flipbook when not overridden.
                textures[0] = texture("Texture").or_else(|| referenced("flame"));
            }
        }
        family::WISPY => {
            textures[0] = texture("Texture").or_else(first_tex);
        }
        family::LIGHTSHAFT => {
            // The master's default Texture (Creator Kit) when the instance doesn't set one.
            textures[0] = texture("Texture").or_else(|| referenced("flarevertical")).or_else(|| Some(LIGHTSHAFT_DEFAULT_TEXTURE.to_owned()));
            if switch("Use Light Noise").unwrap_or(false) {
                textures[1] = texture("Light Noise").or_else(|| referenced("wisp"));
                textures[2] = texture("Light Noise B").or_else(|| referenced("wisp"));
            }
        }
        family::RIBBON => {
            textures[0] = texture("RibbonTexture 1").or_else(|| texture("Texture")).or_else(first_tex);
            textures[1] = texture("RibbonTexture 2").filter(|_| switch("Use Second Texture").unwrap_or(true));
            if switch("MultiplySecondTexture").unwrap_or(false) {
                flags |= flag::MUL_TEX1;
            }
            if switch("Use Texture For Color").unwrap_or(true) {
                flags |= flag::TEX_COLOR;
            }
        }
        family::FLASH if ml.contains("candleflame") => {
            // VFX_MM_CandleFlame (floating candles' flame sprite). Its Emissive Texture `VFX_T_CandleFlame_E` holds a
            // small orange flame in rgb (core ~20x24 of 64x64) and a broad soft halo in alpha. The master's graph
            // (Creator Kit): emissive = (Emissive Scale x Emissive Color x tex.rgb + tex.a x HaloColor) x particle
            // colour, opacity = particle alpha, additive. The core is NOT multiplied by the halo alpha (mapping #3
            // did, dimming it). Drawn as flag::HALO (halo colour in remap_min, below). The ModUV wobble
            // (strength 0.04) is not modelled.
            textures[0] = texture("Emissive Texture").or_else(|| referenced("candleflame"));
            flags |= flag::TEX_COLOR | flag::HALO;
        }
        family::FLASH if ml == "vfx_pm_ray_2sided" => {
            // Procedural: the mask is computed in the shader from the Center/Width/Softness scalars (below).
            flags |= flag::RAY;
        }
        family::FLASH => {
            // VFX_MM_LensFlare_Master(_v02): "Color and Alpha Map" (rgb × a); Flash_Soften: "Alpha Mask" (r).
            if ml.contains("vfx_mm_shockwave") {
                textures[0] = texture("Main Mask Texture").or_else(|| texture("UV1 Mask Texture"));
                flags |= flag::SHOCK;
            } else if ml.contains("ultraflare") {
                // Edge mask × shape texture (or the mask texture when the instance uses it).
                // No edge mask: the master's radial fallback shapes it.
                textures[0] = texture("Edge Mask");
                textures[1] = if switch("Use Mask Texture").unwrap_or(true) { texture("Mask Texture") } else { None }.or_else(|| texture("Texture"));
                flags |= flag::ULTRA;
            } else if ml.contains("lensflare_tb_soft") {
                // (sphere mask × 0.05 + the master's own flare map) × particle colour.
                textures[0] = referenced("");
                flags |= flag::TEX_COLOR;
            } else if ml.contains("lensflare_master") {
                // The flare's colour-and-alpha map (the master's default when not overridden),
                // unless the instance switches to the sphere mask / procedural ring.
                if !switch("Use Sphere Mask").unwrap_or(false) && !switch("Use Procedural Ring").unwrap_or(false) {
                    textures[0] = texture("Color and Alpha Map").or_else(|| referenced("flare"));
                    flags |= flag::TEX_COLOR;
                }
                if switch("Use Dirt Mask").unwrap_or(false) {
                    // Screen-space lens dirt over the element (the master's own map by default).
                    textures[1] = texture("Dirt Mask Texture").or_else(|| referenced("dirtmask"));
                    if textures[1].is_some() {
                        flags |= flag::DIRT;
                    }
                }
            } else {
                textures[0] = texture("Color and Alpha Map").or_else(|| texture("Alpha Mask")).or_else(|| texture("Texture")).or_else(first_tex);
                if switch("Use Texture For Alpha Mask") == Some(false) {
                    textures[0] = None;
                }
                if texture("Color and Alpha Map").is_some() {
                    flags |= flag::TEX_COLOR;
                }
            }
            if switch("Use Procedural Ring").unwrap_or(false) && textures[0].is_none() {
                flags |= flag::SPHERE;
            }
            if switch("Use Sphere Mask").unwrap_or(false) {
                flags |= flag::SPHERE;
            }
        }
        family::FRESNEL => {
            textures[0] = texture("Iridescence Texture A").or_else(|| texture("EmissiveTexture")).filter(|_| ml.contains("bubble") || switch("Use Emissive Texture").unwrap_or(false)).or_else(|| texture("Texture").or_else(|| texture("Mask")));
            flags |= flag::TEX_COLOR;
        }
        family::BUBBLE => {
            // The master's own defaults where the instance doesn't override (T_FX_Rainbow_D,
            // VFX_T_Wavy_N).
            textures[0] = texture("Iridescence Texture A").or_else(|| referenced("rainbow"));
            textures[1] = texture("Iridescence Texture B").or_else(|| referenced("rainbow"));
            textures[2] = texture("Iridescence NormalMap").or_else(|| referenced("wavy_n"));
            textures[3] = texture("Diffuse Texture").or_else(|| referenced("rainbow"));
        }
        family::WAVES => {
            textures[0] = referenced("ring01");
            textures[1] = referenced("noisegreypack");
        }
        family::RGLOW => {
            textures[0] = referenced("good64x64").or_else(|| referenced("noise"));
        }
        family::AOE => {
            textures[0] = referenced("wisps_2");
            textures[1] = referenced("noise04");
            if switch("Invert Fresnel (B)").unwrap_or(true) {
                flags |= flag::INVERT;
            }
        }
        family::SOLID => {
            textures[0] = texture("Diffuse Map").or_else(|| texture("Diffuse")).or_else(|| texture("BaseColor")).or_else(|| texture("Base Color")).or_else(|| texture("Texture")).or_else(first_tex);
            flags |= flag::TEX_COLOR;
        }
        family::DISTORT => {
            let normal = m.as_ref().and_then(|m| m.textures.iter().find(|t| t.1.as_ref().is_some_and(|p| p.to_ascii_lowercase().ends_with("_n"))).and_then(|t| t.1.clone()));
            textures[0] = texture("Normal Map").or_else(|| texture("Distortion Normal")).or(normal).or_else(|| referenced("_n"));
        }
        _ => {
            textures[0] = texture("RayTexture").filter(|_| switch("Use Advanced Rays").unwrap_or(false)).or_else(|| texture("Texture"));
        }
    }
    if textures[0].is_some() {
        flags |= flag::TEX0;
    }
    if textures[1].is_some() {
        flags |= flag::TEX1;
    }
    if textures[2].is_some() {
        flags |= flag::TEX2;
    }
    if textures[3].is_some() {
        flags |= flag::TEX3;
    }
    if two_sided {
        flags |= flag::TWO_SIDED;
    }
    // Channel mask (VFX_MM_Main's ChannelMask params, the ribbon master's `TextureChannel`).
    // Channel mask: VFX_MM_Main's `AlphaChannel` defaults to the texture's alpha.
    let default_channel = if ml.contains("ribbon_unlit") || ml.contains("fireflipbook") {
        Vec4::new(0.0, 1.0, 0.0, 0.0)
    } else if ml.contains("flamemoduv") || ml.contains("smoke_fakelit") {
        Vec4::new(1.0, 0.0, 0.0, 0.0)
    } else if fam == family::LIT && switch("Use Color as Alpha").unwrap_or(false) {
        // VFX_MM_lit / ambient_lit: "Use Color as Alpha" takes the texture's colour.
        Vec4::new(1.0, 0.0, 0.0, 0.0)
    } else if fam == family::MAIN || fam == family::LIT {
        Vec4::new(0.0, 0.0, 0.0, 1.0)
    } else {
        Vec4::new(1.0, 0.0, 0.0, 0.0)
    };
    let channel = vector("AlphaChannel").or_else(|| vector("Alpha Channel")).or_else(|| vector("TextureChannel")).or_else(|| vector("Channel")).or_else(|| vector("Texture Channel")).unwrap_or(default_channel);
    let (blend_id, alpha) = match blend.as_str() {
        "BLEND_Additive" => (0.0, AlphaMode::Add),
        "BLEND_Masked" => (2.0, AlphaMode::Blend),
        "BLEND_Modulate" => (3.0, AlphaMode::Multiply),
        "BLEND_Opaque" => (2.0, AlphaMode::Blend),
        _ => (1.0, AlphaMode::Blend),
    };
    // Lit masters (incl. VFX_MM_Ribbon_Lit's smoke trails) take the scene's light.
    let lit = if fam == family::LIT || fam == family::SOLID || ml.contains("ribbon_lit") { 1.0 } else { 0.0 };
    // Family-specific colours: UltraFlare's edge/centre, the fresnel shells' tint.
    let (fam_min, fam_max) = match fam {
        family::FLASH if ml.contains("vfx_mm_shockwave") => (vector("Edge Glow Color"), vector("Emissive Color")),
        family::FLASH => (vector("FlareColorEdge"), vector("FlareColorCenter")),
        family::FRESNEL => (None, vector("Color").or_else(|| vector("Emissive Color")).or_else(|| vector("Base Color")).or_else(|| vector("Tint"))),
        family::SOLID => (None, vector("Base Color").or_else(|| vector("Color")).or_else(|| vector("Diffuse Tint"))),
        _ => (None, None),
    };
    if fam == family::FLASH && fam_max.is_some() && !ml.contains("ultraflare") && !ml.contains("vfx_mm_shockwave") {
        flags |= flag::TWO_COLOR;
    }
    let mut params = VfxParams {
        info: Vec4::new(fam as f32, flags as f32, blend_id, lit),
        channel,
        remap_min: fam_min.or_else(|| ml.contains("smokeandfire").then(|| vector("Smoke Color").unwrap_or(Vec4::splat(0.05)))).or_else(|| vector("Remap BaseColor Min")).or_else(|| vector("Dark")).unwrap_or(if ml.contains("fireflipbook") { Vec4::new(0.442_708, 0.130_491_6, 0.002_305_8, 1.0) } else { Vec4::ZERO }),
        remap_max: fam_max.or_else(|| ml.contains("smokeandfire").then_some(Vec4::ZERO)).or_else(|| vector("Remap BaseColor Max")).or_else(|| vector("Param")).or_else(|| vector("Emissive Color").filter(|_| ml.contains("flamemoduv"))).unwrap_or(if ml.contains("fireflipbook") { Vec4::new(5.0, 0.987_522_3, 0.187_714_1, 1.0) } else { Vec4::ONE }),
        s0: Vec4::new(
            scalar("Remap Exp").or_else(|| scalar("Exp_1")).unwrap_or(if ml.contains("fireflipbook") { 4.0 } else { 1.0 }),
            scalar("SphereMask Power").or_else(|| scalar("Mask Power")).or_else(|| scalar("ExponentIn")).or_else(|| scalar("Expo")).or_else(|| scalar("Fresnel Exponent")).or_else(|| scalar("Emissive Falloff Edge Softness")).or_else(|| scalar("Edge Falloff Softness1 (S)")).unwrap_or(if fam == family::FRESNEL {
                3.0
            } else if ml.contains("radial_ramp") {
                4.0
            } else {
                1.0
            }),
            scalar("Alpha Erosion Min").unwrap_or(0.0),
            scalar("Alpha Erosion Softness").unwrap_or(1.0),
        ),
        s1: Vec4::new(
            scalar("Gain Amount").unwrap_or(1.0),
            scalar("Opacity").or_else(|| scalar("Mid Band Opacity")).unwrap_or(1.0),
            scalar("Emissive Strength").or_else(|| scalar("Emissive Amount")).or_else(|| scalar("Emissive Scale")).or_else(|| scalar("Emissive Boost").filter(|_| switch("Use Soften and Fade").unwrap_or(false))).unwrap_or(if ml.contains("candleflame") { CANDLE_FLAME_EMISSIVE } else { 1.0 }),
            scalar("Alpha Erosion Multiplier").unwrap_or(1.0),
        ),
        uv0: Vec4::new(
            scalar("RibbonTiling U").or_else(|| scalar("Tiling U (S)_3")).or_else(|| scalar("Tiling U (S)")).or_else(|| scalar("Tiling U")).unwrap_or(1.0),
            scalar("RibbonTiling V").or_else(|| scalar("Tiling V (S)_3")).or_else(|| scalar("Tiling V (S)")).or_else(|| scalar("Tiling V")).unwrap_or(1.0),
            scalar("RibbonSpeed U").or_else(|| scalar("Speed U (S)_3")).or_else(|| scalar("Speed U (S)")).or_else(|| scalar("Speed U")).unwrap_or(0.0),
            scalar("RibbonSpeed V").or_else(|| scalar("Speed V (S)_3")).or_else(|| scalar("Speed V (S)")).or_else(|| scalar("Speed V")).unwrap_or(0.0),
        ),
        // Ribbons: their second texture's tiling / pan. Glows and flares: HL's
        // VFX_MF_SoftenAndFade curve (strength, exponent) and the emissive boost.
        uv1: if matches!(fam, family::GLOW | family::FLASH) {
            Vec4::new(
                scalar("Soften Strength (S)").or_else(|| scalar("Soften Strength")).unwrap_or(0.0),
                scalar("Soften Exponent (S)").or_else(|| scalar("Soften Exponent")).unwrap_or(1.314_286),
                scalar("Emissive Boost").unwrap_or(1.0),
                0.0,
            )
        } else {
            Vec4::new(
                scalar("RibbonTiling U 2").unwrap_or(1.0),
                scalar("RibbonTiling V 2").unwrap_or(1.0),
                scalar("RibbonSpeed U 2").unwrap_or(0.0),
                scalar("RibbonSpeed V 2").unwrap_or(0.0),
            )
        },
        // Shockwave: (width, edge glow tighten, edge emissive, emissive strength).
        uv2: if ml.contains("vfx_mm_shockwave") {
            Vec4::new(
                scalar("Width").unwrap_or(0.4),
                scalar("Edge Glow Tighten").unwrap_or(0.25),
                scalar("Edge Emissive Strength").unwrap_or(10.0),
                scalar("Emissive Strength").unwrap_or(1.0),
            )
        } else {
            Vec4::new(
                scalar("Rotation Angle (0-1) (S)").unwrap_or(0.0),
                scalar("Radius (S)").unwrap_or(0.5),
                scalar("Angle Baised Fade Amount").unwrap_or(1.0),
                if switch("Angle Baised Fade").unwrap_or(fam == family::WISPY) { 1.0 } else { 0.0 },
            )
        },
        exposure: exposure_vec(),
        fade: Vec4::new(
            scalar("Near Camera Fade Start Offset").unwrap_or(32.0),
            scalar("Near Camera Fade Distance").unwrap_or(256.0).max(1.0),
            if has_near_camera_fade(&ml) { 1.0 } else { 0.0 },
            // HL's DepthFade (soft particles): the instance's fade distance, else the master's.
            scalar("FadeDistance").or_else(|| scalar("Fade Distance")).or_else(|| scalar("Depth Fade Distance")).unwrap_or(match fam {
                family::MAIN | family::LIT | family::RIBBON | family::WISPY | family::GLOW | family::FLASH => 50.0,
                family::FRESNEL => 30.0,
                _ => 0.0,
            }),
        ),
        g: {
            let mut g = [Vec4::ZERO; G_SLOTS];
            g[0] = atlas.unwrap_or(Vec4::ZERO);
            g
        },
    };
    // The Protego masters' own parameters (defaults: the master's, read from the Creator Kit
    // graph, where the retail instance doesn't override them).
    let s = |n: &str, d: f32| scalar(n).unwrap_or(d);
    match fam {
        family::BUBBLE => {
            params.remap_max = vector("Color").unwrap_or(Vec4::new(0.647_522, 0.888_556, 1.0, 1.0));
            // (iridescence lerp exponent, colour fresnel exponent, mask fresnel exponent, alpha strength)
            params.s0 = Vec4::new(s("Lerp_ExponentIn", 3.0), s("ExponentIn", 5.0), s("Expo", 2.0), s("Alpha Mask Strenght", 1.0));
            // (their base reflect fractions, Use Fresnel)
            params.s1 = Vec4::new(s("Lerp_BaseReflectFractionIn", 0.01), s("BaseReflectFractionIn", 0.04), s("BaseReflectFractionIn 2", 0.04), if switch("Use Fresnel").unwrap_or(true) { 1.0 } else { 0.0 });
            // Iridescence normal map pan (MF_TextureCoord_TileAndPan, tiling 1).
            params.uv0 = Vec4::new(1.0, 1.0, s("I Speed U (S)", 0.0), s("I Speed V (S)", 0.0));
            params.fade.w = 0.0;
        }
        family::WAVES => {
            // (noise size, noise strength, lighting panner, rim exponent)
            params.s0 = Vec4::new(s("NoiseSizeMultiplyer", 2.0), s("NoiseStrenght", 0.75), s("LightingPanner", 1.0), s("ExponentIn", 2.0));
            // (noise 1 horizontal / vertical speed, noise 2 horizontal / vertical speed)
            params.uv0 = Vec4::new(s("Noise1_Horo_Speed", 0.05), s("Noise1_Vert_Speed", 0.05), s("Noise2_Horo_Speed", -0.05), s("Noise2_Vert_Speed", -0.05));
            params.fade.w = 200.0;
        }
        family::RGLOW => {
            // (falloff bias, center softness, edge softness, center opacity)
            params.s0 = Vec4::new(s("Emissive Falloff Bias", 0.561_906), s("Emissive Falloff Center Softness", 1.646_244), s("Emissive Falloff Edge Softness", 3.0), s("Emissive Falloff Center Opacity", 0.0));
            // (noise brightness, noise size (cm), fake 3D noise on, unused)
            params.s1 = Vec4::new(s("Noise 1 Brightness", 1.0), s("Noise 1 Size", 300.0), if switch("Use Fake 3D Noise").unwrap_or(true) { 1.0 } else { 0.0 }, 0.0);
            params.fade.w = s("Fade Distance", 30.0);
        }
        family::AOE => {
            params.remap_max = vector("Color").unwrap_or(Vec4::ONE);
            // (Exp, Exp_1, Exp_4, Exp_5)
            params.s0 = Vec4::new(s("Exp", 8.054_376), s("Exp_1", 14.030_757), s("Exp_4", 1.0), s("Exp_5", 2.437_317));
            // (rim cheap contrast dark / bright, B (wisps → bright), B_1 (wisps → fade distance))
            params.s1 = Vec4::new(s("Cheap contrast dark (S)", 0.0), s("Cheap contrast bright (S)", 1.0), s("B", 0.462_554), s("B_1", 401.821_96));
            // Wisps tile and pan.
            params.uv0 = Vec4::new(s("Tiling U (S)_1", 1.0), s("Tiling V (S)_1", 1.0), s("Speed U (S)_1", 0.085_714), s("Speed V (S)_1", 0.104_761));
            // (intersection cheap contrast dark / bright, noise exponent, rim fade distance (cm))
            params.uv1 = Vec4::new(s("Cheap contrast dark (S)_2", -0.757_143), s("Cheap contrast bright (S)_2", 3.978_697), s("Exp_8", 7.283_742), s("FadeDistance", 51.746_624));
            // (intersection fade distance (cm), unused ×3)
            params.uv2 = Vec4::new(s("FadeDistance_2", 16.526_932), 0.0, 0.0, 0.0);
            // Its depth fades are part of the graph (shader), not the generic soft-particle fade.
            params.fade.w = 0.0;
        }
        family::LIGHTSHAFT => {
            // Defaults: the master's own (Creator Kit graph).
            params.remap_max = vector("Color").unwrap_or(Vec4::ONE);
            params.uv0 = Vec4::new(s("Mask Tiling U", 1.0), s("Mask Tiling V", 1.0), s("Mask Speed U", 0.0), s("Mask Speed V", 0.0));
            params.uv1 = Vec4::new(s("Tiling U (S)", 1.0), s("Tiling V (S)", 1.0), s("Speed U (S)", 0.0), s("Speed V (S)", 0.0));
            params.uv2 = Vec4::new(s("Tiling U B", 1.0), s("Tiling V B", 1.0), s("Speed U B", 0.0), s("Speed V B", 0.0));
            // (noise multiplier, noise B multiplier, Brightness mod, unused)
            params.s1 = Vec4::new(s("Light Beam Noise texture Multiplyer", 20.0), s("Light Beam Noise texture Multiplyer B", 20.0), s("Brightness mod", 1.0), 0.0);
            // VFX_MF_CameraDepthFade (Fade Offset, Fade Length; length 0 = off) and DepthFade.
            let len = s("Fade Length (S)", 0.0);
            params.fade = Vec4::new(s("Fade Offset (S)", 0.0), len.max(1.0), if len > 0.0 { 1.0 } else { 0.0 }, s("FadeDistance", 0.0));
        }
        family::LIT if litrain => {
            // VFX_MM_LitRain's defaults (Creator Kit graph) where the instance doesn't override:
            // BaseColor (0.234375 grey; LitSnow 0.85), Sunlight falloff exponent 10, Minimum opacity
            // 0.15 (LitSnow 0.672), CameraDepthFade Fade Offset 160.6 cm / Fade Length 72.6 cm. No
            // DepthFade (soft particle) in its graph.
            params.channel = Vec4::new(1.0, 0.0, 0.0, 0.0);
            params.remap_max = vector("BaseColor").unwrap_or(Vec4::new(0.234_375, 0.234_375, 0.234_375, 1.0));
            params.s0.x = s("Sunlight falloff exponent", 10.0);
            params.s0.y = s("Minimum opacity", 0.15);
            params.fade = Vec4::new(s("Fade Offset (S)", 160.587_69), s("Fade Length (S)", 72.562_805).max(1.0), 1.0, 0.0);
        }
        family::FLASH if ml.contains("candleflame") => {
            // The master's HaloColor default (Creator Kit graph) unless the instance overrides it.
            params.remap_min = vector("HaloColor").unwrap_or(Vec4::new(0.003, 0.000_319, 0.0, 1.0));
        }
        family::FLASH if ml == "vfx_pm_ray_2sided" => {
            // VFX_PM_Ray_2Sided (Creator Kit graph; defaults are the master's own parameter defaults):
            // (Center U, Center V, Width U, Width V) and Softness for VFX_MF_RayMaskForQuad.
            params.uv2 = Vec4::new(s("Center U (S)", 0.5), s("Center V (S)", 0.899_506), s("Width U (S)", 0.133_333), s("Width V (S)", 0.0));
            params.s0.y = s("Softness (S)", 3.0);
            // VFX_MF_CameraDepthFade (Fade Offset, Fade Length) and DepthFade (FadeDistance).
            params.fade = Vec4::new(s("Fade Offset (S)", 20.0), s("Fade Length (S)", 100.0).max(1.0), 1.0, s("FadeDistance", 100.0));
            params.s1.z = 1.0;
        }
        _ => {}
    }
    let _ = renderer_kind;
    if unlit_nofade {
        // VFX_MM_Unlit_NoFade (Creator Kit graph): emissive = particle colour x Emisive_Mult;
        // opacity = DepthFade(particle alpha x Texture.r x Opacity_Mult, FadeDistance 20). No gain
        // curve, no near-camera fade, the texture never tints the colour.
        // (TEX_COLOR with RemapMin = RemapMax = Emisive_Mult: colour = particle x the multiplier.)
        flags |= flag::USE_ALPHA | flag::TEX_COLOR;
        flags &= !(flag::SPHERE | flag::EROSION);
        params.info = Vec4::new(family::MAIN as f32, flags as f32, params.info.z, 0.0);
        params.channel = Vec4::new(1.0, 0.0, 0.0, 0.0);
        let e = scalar("Emisive_Mult").unwrap_or(1.0);
        params.remap_min = Vec4::new(e, e, e, 1.0);
        params.remap_max = params.remap_min;
        params.s0.x = 1.0;
        params.s1 = Vec4::new(1.0, scalar("Opacity_Mult").unwrap_or(1.0), 1.0, 1.0);
        params.fade = Vec4::new(32.0, 256.0, 0.0, scalar("FadeDistance").unwrap_or(20.0));
    }
    if flags & flag::DIRT != 0 {
        // (dirt mask intensity, dirt mask tiling) in the erosion slots, which flares don't use.
        params.s0.z = scalar("Dirt Mask Intensity").unwrap_or(1.0).clamp(0.0, 1.0);
        params.s0.w = scalar("Dirt Mask Tiling U (S)").unwrap_or(1.0).max(0.01);
    }
    if ml.contains("glowsharp") {
        flags |= flag::GLOW_SHARP;
        params.info.y = flags as f32;
    }
    // VFX_MM_GlowSharp's world-position offset shrinks the sprite to at most MaxScreenSize of
    // the screen.
    let max_screen = ml.contains("glowsharp").then(|| scalar("MaxScreenSize").unwrap_or(0.1));
    let cam_scale_max = switch("Scale Particle by Camera Distance").unwrap_or(false).then(|| scalar("Max Scaling Distance").unwrap_or(1024.0));
    let distort_off = std::env::var("OPENHL_SPELLVFX_DISTORTION").is_ok_and(|v| v == "0");
    if fam == family::DISTORT {
        // Strength (UV offset scale) in s1.z.
        params.s1.z = scalar("Distortion Strength").or_else(|| scalar("Main Distortion Strength")).or_else(|| scalar("Refraction Strength")).or_else(|| scalar("Blur Strength")).unwrap_or(0.1).abs().min(1.0);
    }
    let distort = fam == family::DISTORT;
    // HL's `VFX_MM_Warp` (turbulence smoke, dust, Stupefy lightning, Expulso's caustic flash, the
    // fizzle ring) is a colour sprite whose UVs a distortion texture warps, not a scene refraction:
    // drawn by the distortion arm it would be a lens blob in place of the smoke. It drew nothing
    // while that arm was unreachable (before 2026-10-15) and stays undrawn until it has its own.
    let warp_sprite = distort && ml.contains("warp") && !(ml.contains("refraction") || ml.contains("radialblur") || ml.contains("distortion"));
    MatInfo { params, textures, alpha: if distort { AlphaMode::Blend } else { alpha }, hidden: census_hidden || (distort && (distort_off || warp_sprite)), cam_scale_max, max_screen, distort, dyn_pick, flare: None, thicken: None, cam_offset: None, cpu: Default::default(), dyn_default: masters::dyn_defaults(&master_path) }
}

/// A graph-port master's `MatInfo` ([`masters::graph_mat`]): its parameters in `VfxParams::g`,
/// textures per the port's slots, blend from the chain, its own depth / near-camera fades.
fn graph_mat_info(p: &Provider, md: &hlassets::decode::material::Material, fam: u32, blend: &str, two_sided: bool, dyn_pick: [u8; 4], master: &str) -> MatInfo {
    let mut gm = masters::graph_mat(fam, md);
    if let Some((atlas, row)) = gm.curve_row {
        match ports::atlas_row_samples(p, atlas, row) {
            Some(c) => gm.g[8..8 + ports::CURVE_SLOTS].copy_from_slice(&c),
            None => warn!("spellvfx: {}: curve atlas {atlas} row {row} unreadable (flat 1)", md.path),
        }
    }
    let mut flags = 0u32;
    for (i, bit) in [flag::TEX0, flag::TEX1, flag::TEX2, flag::TEX3].into_iter().enumerate() {
        if gm.textures[i].is_some() {
            flags |= bit;
        }
    }
    if two_sided {
        flags |= flag::TWO_SIDED;
    }
    if gm.flare.is_some_and(|f| f.occl.is_some()) && flare_occlusion_enabled() {
        flags |= flag::NO_DEPTH_TEST;
    }
    let blend = gm.blend.unwrap_or(blend);
    let (blend_id, alpha) = match blend {
        "BLEND_Additive" => (0.0, AlphaMode::Add),
        "BLEND_Modulate" => (3.0, AlphaMode::Multiply),
        // Masked / opaque particle masters draw blended with their opacity (as the families do).
        "BLEND_Masked" | "BLEND_Opaque" => (2.0, AlphaMode::Blend),
        _ => (1.0, AlphaMode::Blend),
    };
    let (start, dist, on) = gm.near_cam.map_or((32.0, 256.0, 0.0), |(s, d)| (s, d, 1.0));
    let params = VfxParams {
        info: Vec4::new(fam as f32, flags as f32, blend_id, if gm.lit { 1.0 } else { 0.0 }),
        channel: Vec4::new(1.0, 0.0, 0.0, 0.0),
        remap_min: gm.remap_min,
        remap_max: gm.remap_max,
        s0: Vec4::ONE,
        s1: Vec4::new(1.0, 1.0, 1.0, 1.0),
        exposure: exposure_vec(),
        // The graph applies its own near-camera fade (fade.z) and depth fades; fade.w is
        // MP_EmissiveAdaptation's outdoor daytime boost (EV, `adapt_gain`).
        fade: Vec4::new(start, dist.max(1.0), on, OUTDOORS_DAYTIME.load()),
        g: gm.g,
        ..Default::default()
    };
    debug!("spellvfx: {} -> graph family {fam} ({master}, {:?})", md.path, masters::lookup(master).map(|m| m.port));
    let distort_off = std::env::var("OPENHL_SPELLVFX_DISTORTION").is_ok_and(|v| v == "0");
    MatInfo {
        params,
        textures: gm.textures,
        alpha: if gm.distort { AlphaMode::Blend } else { alpha },
        hidden: gm.distort && distort_off,
        cam_scale_max: None,
        max_screen: gm.max_screen,
        distort: gm.distort,
        dyn_pick,
        flare: gm.flare,
        thicken: gm.thicken,
        cam_offset: gm.cam_offset,
        cpu: ports3::CpuExtra { size_wpo: gm.size_wpo, speed_dynb: gm.speed_dynb },
        dyn_default: [masters::DYN_ONE; 4],
    }
}

/// `OPENHL_SPELLMAT_FLARE_OCCLUSION=0`: HL's v1 lens flares keep our depth test instead of
/// `MF_LensFlare`'s five-tap light-source occlusion (CPU ray casts) without one.
pub fn flare_occlusion_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_SPELLMAT_FLARE_OCCLUSION").is_ok_and(|v| v.trim() == "0"))
}

/// `VFX_MM_LightShaft_AngleFade`'s default *Texture* (Creator Kit graph).
const LIGHTSHAFT_DEFAULT_TEXTURE: &str = "/Game/VFX/Textures/Flares/VFX_T_FlareVertical02_D";

/// A mesh-particle mesh (UE space, cm), LOD 0.
pub struct MeshData {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    /// (material slot, first index, count)
    pub sections: Vec<(usize, u32, u32)>,
    pub indices: Vec<u32>,
    pub materials: Vec<Option<String>>,
    /// The mesh's vertex colours (linear 0-1; `None`: the mesh has none, UE reads white).
    pub colors: Option<Vec<[f32; 4]>>,
    /// Its second UV set (UE's TexCoord[1] on a mesh particle), when it has one.
    pub uvs1: Option<Vec<[f32; 2]>>,
    /// Its third UV set (TexCoord[2]), when it has one.
    pub uvs2: Option<Vec<[f32; 2]>>,
}

pub fn load_mesh(p: &Provider, path: &str) -> Option<MeshData> {
    let m = hlassets::decode::staticmesh::decode(p, path).ok()?;
    let lod = m.lods.first()?;
    let normals = lod.tangent_z.iter().map(|t| [t[0], t[1], t[2]]).collect();
    let uvs = lod.uvs.first().cloned().unwrap_or_else(|| vec![[0.0, 0.0]; lod.positions.len()]);
    let materials: Vec<Option<String>> = m.materials.iter().map(|s| s.material_path.clone()).collect();
    let sections = lod.sections.iter().map(|s| (s.material_index.max(0) as usize, s.first_index, s.num_triangles * 3)).collect();
    // UE's VertexColor reads the colour stream as stored (FColor / 255, no sRGB decode).
    let colors = lod.colors.as_ref().map(|c| c.iter().map(|c| [c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0, c[3] as f32 / 255.0]).collect());
    let uvs1 = lod.uvs.get(1).cloned();
    let uvs2 = lod.uvs.get(2).cloned();
    Some(MeshData { positions: lod.positions.clone(), normals, uvs, sections, indices: lod.indices.clone(), materials, colors, uvs1, uvs2 })
}

/// GPU-side library: one material handle per HL material.
#[derive(Resource, Default)]
pub struct GpuLibrary {
    /// HL material → (handle, hidden, camera-distance scaling max (cm), max screen size, lens-flare
    /// terms, ribbon thickening).
    pub materials: HashMap<String, (Handle<SpellVfxMaterial>, bool, Option<f32>, Option<f32>, Option<ports::Flare>, Option<[f32; 3]>, Option<f32>, ports3::CpuExtra)>,
    /// HL material → its master's dynamic-parameter picks ([`masters::Master::dyn_pick`]); absent = none.
    pub dyn_pick: HashMap<String, [u8; 4]>,
    /// HL material → its master's unwritten-slot defaults ([`MatInfo::dyn_default`]); absent = all 1.
    pub dyn_default: HashMap<String, [[f32; 4]; 4]>,
    pub meshes: HashMap<String, Arc<MeshData>>,
    fallback: Option<Handle<Image>>,
    prewarm: Vec<Entity>,
    prewarm_frames: u32,
}

impl GpuLibrary {
    pub fn build(&mut self, mats: &HashMap<String, MatInfo>, tex: &HashMap<String, Handle<Image>>, images: &mut Assets<Image>, materials: &mut Assets<SpellVfxMaterial>) {
        let fallback = self.fallback.get_or_insert_with(|| images.add(Image::default())).clone();
        for (k, m) in mats {
            let t = |i: usize| m.textures[i].as_ref().and_then(|p| tex.get(p)).cloned();
            let mut params = m.params;
            let mut flags = params.info.y as u32;
            // A VFX_MM_Main / lit sprite whose mask texture didn't load would draw its whole quad
            // (mask 1): a hard-edged square. Skip it instead of drawing an opaque stand-in.
            let fam = params.info.x as u32;
            let mut hidden = m.hidden;
            if t(0).is_none() && flags & flag::TEX0 != 0 && flags & flag::SPHERE == 0 && matches!(fam, family::MAIN | family::LIT) {
                info!("spellvfx: {k}: mask texture {:?} not loaded; material skipped", m.textures[0]);
                hidden = true;
            }
            if t(0).is_none() {
                flags &= !flag::TEX0;
            }
            if t(1).is_none() {
                flags &= !flag::TEX1;
            }
            if t(2).is_none() {
                flags &= !flag::TEX2;
            }
            if t(3).is_none() {
                flags &= !flag::TEX3;
            }
            if radial_legacy() {
                flags |= flag::RADIAL_LEGACY;
            }
            params.info.y = flags as f32;
            let tex = |i: usize| t(i).unwrap_or_else(|| fallback.clone());
            let h = materials.add(SpellVfxMaterial { params, tex0: tex(0), tex1: tex(1), tex2: tex(2), tex3: tex(3), alpha: m.alpha, distort: m.distort });
            self.materials.insert(k.clone(), (h, hidden, m.cam_scale_max, m.max_screen, m.flare, m.thicken, m.cam_offset, m.cpu));
            if m.dyn_pick != masters::NO_PICK && dyn_b_enabled() {
                self.dyn_pick.insert(k.clone(), m.dyn_pick);
            }
            if m.dyn_default != [masters::DYN_ONE; 4] {
                self.dyn_default.insert(k.clone(), m.dyn_default);
            }
        }
        // Every material gets a pipeline warm-up proxy (render::warmup) so each pipeline variant
        // compiles before the first cast.
        self.prewarm_frames = PREWARM_FRAMES;
    }
}

// ---------------------------------------------------------------------------------------------
// Batches
// ---------------------------------------------------------------------------------------------

#[derive(Default)]
struct Batch {
    entity: Option<Entity>,
    mesh: Handle<Mesh>,
    pos: Vec<[f32; 3]>,
    uv0: Vec<[f32; 2]>,
    uv1: Vec<[f32; 2]>,
    col: Vec<[f32; 4]>,
    dyn_: Vec<[f32; 4]>,
    nrm: Vec<[f32; 3]>,
    /// Sub-image blend: frame B's UV and the A → B lerp (`bSubImageBlend`; 0 = frame A only).
    sub: Vec<[f32; 4]>,
    /// The second dynamic vector (`ATTRIBUTE_DYNB`).
    dynb: Vec<[f32; 4]>,
    /// UE's VertexColor (`ATTRIBUTE_VCOL`).
    vcol: Vec<[f32; 4]>,
    idx: Vec<u32>,
    used: bool,
    /// The persistent-buffer draw ([`sprite_buffers`]); `entity` / `mesh` are the per-frame mesh draw.
    pull: Option<PullDraw>,
    /// [`system_order`]: the HL material this batch draws (its map key carries the effect too),
    /// the sort point (the system's origin) and its draw rank in the system (HL's renderer order).
    mat: String,
    sort_at: Option<(Vec3, u32)>,
    /// Frames this batch has been empty (per-effect batches are dropped after [`IDLE_DROP_FRAMES`]).
    idle: u32,
}

impl Batch {
    fn clear(&mut self) {
        self.pos.clear();
        self.uv0.clear();
        self.uv1.clear();
        self.col.clear();
        self.dyn_.clear();
        self.nrm.clear();
        self.sub.clear();
        self.dynb.clear();
        self.vcol.clear();
        self.idx.clear();
        self.used = false;
        self.sort_at = None;
    }
    fn vert(&mut self, p: Vec3, uv: [f32; 2], uv1: [f32; 2], c: [f32; 4], d: [f32; 4], n: Vec3, db: [f32; 4]) -> u32 {
        self.dynb.push(db);
        self.vcol.push(c);
        self.pos.push(p.to_array());
        self.uv0.push(uv);
        self.uv1.push(uv1);
        self.col.push(c);
        self.dyn_.push(d);
        self.nrm.push(n.to_array());
        // w: the CPU per-vertex opacity (lens flares' `MF_LensFlare`), 1 elsewhere.
        self.sub.push([uv[0], uv[1], 0.0, 1.0]);
        (self.pos.len() - 1) as u32
    }
}

/// (HL material key, mesh key, section first index, low-res variant).
type InstKey = (String, String, u32, bool);

/// One chunk (`CAPACITY`-sized template draw) of an instanced group.
struct InstChunk {
    entity: Entity,
    buffer: Handle<ShaderBuffer>,
    material: Handle<SpellVfxInstMaterial>,
    last_n: usize,
}

/// All particles of one (material, mesh section, resolution): one template mesh, N chunks.
struct InstGroup {
    mat_key: String,
    template: Handle<Mesh>,
    cap: usize,
    /// Largest vertex distance from the mesh origin (cm), for culling.
    radius: f32,
    instances: Vec<VfxInstance>,
    chunks: Vec<InstChunk>,
}

#[derive(Resource, Default)]
pub struct Batches {
    batches: HashMap<String, Batch>,
    /// Instanced mesh-particle groups (`None`: too heavy to template, drawn by the CPU path).
    inst: HashMap<InstKey, Option<InstGroup>>,
    lights: Vec<Entity>,
    /// Pull templates by slot capacity (shared by every batch).
    templates: HashMap<usize, Handle<Mesh>>,
    /// CPU mesh-particle section reductions ([`PrepCache`]).
    preps: PrepCache,
    pub quads: usize,
    pub effects: usize,
}

/// Column accessor for one emitter's particles.
/// `system`: a `SourceMode = Emitter` renderer — one row read from the system data set,
/// names tried as bound and as `<emitter>.<name>` (the default bindings).
struct Cols<'a> {
    fx: &'a Effect,
    em: usize,
    n: usize,
    system: Option<&'a str>,
}

impl Cols<'_> {
    fn f(&self, name: &str) -> Option<Vec<&[f32]>> {
        if name.is_empty() {
            return None;
        }
        let cs = &self.fx.sys.compiled;
        match self.system {
            Some(em) => self.fx.view.system_float(cs, name).or_else(|| self.fx.view.system_float(cs, &format!("{em}.{name}"))),
            None => self.fx.view.float(cs, self.em, name),
        }
        .filter(|v| !v.is_empty() && v.iter().all(|c| c.len() >= self.n))
    }
    fn i(&self, name: &str) -> Option<&[i32]> {
        if name.is_empty() {
            return None;
        }
        let cs = &self.fx.sys.compiled;
        match self.system {
            Some(em) => self.fx.view.system_int(cs, name).or_else(|| self.fx.view.system_int(cs, &format!("{em}.{name}"))),
            None => self.fx.view.int(cs, self.em, name),
        }
        .filter(|c| c.len() >= self.n)
    }
}

fn get3(c: &Option<Vec<&[f32]>>, i: usize, d: [f32; 3]) -> [f32; 3] {
    match c {
        Some(v) if v.len() >= 3 => [v[0][i], v[1][i], v[2][i]],
        _ => d,
    }
}
fn get4(c: &Option<Vec<&[f32]>>, i: usize, d: [f32; 4]) -> [f32; 4] {
    match c {
        Some(v) if v.len() >= 4 => [v[0][i], v[1][i], v[2][i], v[3][i]],
        _ => d,
    }
}
fn get2(c: &Option<Vec<&[f32]>>, i: usize, d: [f32; 2]) -> [f32; 2] {
    match c {
        Some(v) if v.len() >= 2 => [v[0][i], v[1][i]],
        Some(v) if v.len() == 1 => [v[0][i], v[0][i]],
        _ => d,
    }
}
fn get1(c: &Option<Vec<&[f32]>>, i: usize, d: f32) -> f32 {
    match c {
        Some(v) if !v.is_empty() => v[0][i],
        _ => d,
    }
}

/// `OPENHL_SPELLMAT_DYN=0`: no `DynamicMaterialParameter1..3` reads (the second dynamic vector
/// stays 1, as before 2026-10-19).
pub fn dyn_b_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_SPELLMAT_DYN").is_ok_and(|v| v.trim() == "0"))
}

/// A renderer's `DynamicMaterial1..3` columns, read only when its material's master picks from
/// them ([`masters::pick`]).
struct DynB<'a> {
    pick: Option<[u8; 4]>,
    slots: [Option<Vec<&'a [f32]>>; 3],
    /// The master's unwritten-slot defaults ([`MatInfo::dyn_default`]).
    dd: [[f32; 4]; 4],
}

impl<'a> DynB<'a> {
    fn new(c: &'a Cols, r: &Renderer, pick: Option<[u8; 4]>, dd: [[f32; 4]; 4]) -> Self {
        let slots = match pick {
            Some(_) => [c.f(&r.binding("DynamicMaterial1")), c.f(&r.binding("DynamicMaterial2")), c.f(&r.binding("DynamicMaterial3"))],
            None => [None, None, None],
        };
        Self { pick, slots, dd }
    }
    fn at(&self, i: usize) -> [f32; 4] {
        let Some(pk) = &self.pick else { return [1.0; 4] };
        let row = |k: usize| self.slots[k].as_ref().filter(|v| v.len() >= 4).map(|v| [v[0][i], v[1][i], v[2][i], v[3][i]]);
        masters::pick_or(pk, &[row(0), row(1), row(2)], &self.dd)
    }
    fn lerp(&self, ia: usize, ib: usize, t: f32) -> [f32; 4] {
        if self.pick.is_none() {
            return [1.0; 4];
        }
        let (a, b) = (self.at(ia), self.at(ib));
        [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t, a[3] + (b[3] - a[3]) * t]
    }
}

fn rotate_ue(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let q = Quat::from_xyzw(q[0], q[1], q[2], q[3]);
    (q * Vec3::from(v)).to_array()
}

/// Particle position (UE) → Bevy world, honouring local-space emitters.
fn world_pos(fx: &Effect, local: bool, p: [f32; 3]) -> Vec3 {
    if local {
        let o = &fx.view.owner;
        let r = rotate_ue(o.rotation, [p[0] * o.scale[0], p[1] * o.scale[1], p[2] * o.scale[2]]);
        from_ue([r[0] + o.position[0], r[1] + o.position[1], r[2] + o.position[2]])
    } else {
        from_ue(p)
    }
}

fn world_dir(fx: &Effect, local: bool, v: [f32; 3]) -> Vec3 {
    let v = if local { rotate_ue(fx.view.owner.rotation, v) } else { v };
    Vec3::new(v[0], v[2], v[1])
}

struct LightReq {
    pos: Vec3,
    color: Vec3,
    radius: f32,
    /// UE `bUseInverseSquaredFalloff` (default true); false: `pow(1 - d²/R², exponent)`.
    inverse_squared: bool,
    /// The particle's `LightExponent` (or the renderer's `DefaultExponent`, 1); unused when inverse-squared.
    exponent: f32,
    /// `OPENHL_SPELLVFX_LIGHT_LOG=1` only: system / emitter.
    label: Option<String>,
}

/// `OPENHL_SPELLVFX_MAX_LIGHTS=<n>` (default 16, 1-64; 6 before 2026-10-28): particle lights drawn
/// per frame, brightest at the camera first. HL's impacts stack 2-5 lights each (UE draws every one).
pub fn max_lights() -> usize {
    static V: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_SPELLVFX_MAX_LIGHTS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(16).clamp(1, 64))
}

/// `OPENHL_SPELLVFX_LIGHT_MERGE=0`: no merging. Default: lights of the same falloff closer together
/// than a quarter of the smaller radius become one light (colours summed, colour-weighted
/// position, larger radius), so a stacked impact takes one slot of [`max_lights`] and keeps its
/// whole energy instead of crowding out the bolt's and the wand's lights.
pub fn light_merge() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_SPELLVFX_LIGHT_MERGE").is_ok_and(|v| v.trim() == "0" || v.trim().eq_ignore_ascii_case("off")))
}

/// Greedy merge of co-located particle lights ([`light_merge`]).
fn merge_lights(reqs: Vec<LightReq>) -> Vec<LightReq> {
    let mut out: Vec<LightReq> = Vec::with_capacity(reqs.len());
    for r in reqs {
        let w = r.color.max_element().max(1e-6);
        let hit = out.iter_mut().find(|o| {
            o.inverse_squared == r.inverse_squared
                && (o.inverse_squared || (o.exponent - r.exponent).abs() < 0.5)
                && o.pos.distance(r.pos) < 0.25 * o.radius.min(r.radius)
                && o.radius.max(r.radius) < 1.5 * o.radius.min(r.radius)
        });
        match hit {
            Some(o) => {
                let wo = o.color.max_element().max(1e-6);
                o.pos = (o.pos * wo + r.pos * w) / (wo + w);
                o.color += r.color;
                o.radius = o.radius.max(r.radius);
            }
            None => out.push(r),
        }
    }
    out
}

/// `OPENHL_SPELLVFX_LIGHT_UE=0`: the RC45 particle-light math (colour read as UE legacy *unitless*
/// intensity, x `OPENHL_SPELLVFX_LIGHT` (default 10) x the emissive adaptation, inverse-square always).
fn particle_light_ue() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_SPELLVFX_LIGHT_UE").is_ok_and(|v| v.trim() == "0" || v.trim().eq_ignore_ascii_case("off")))
}

/// `OPENHL_SPELLVFX_LIGHT_LOG=1`: once a second, every pooled particle light (system / emitter,
/// colour, falloff, radius, Bevy lumens).
fn particle_light_log() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_SPELLVFX_LIGHT_LOG").is_ok_and(|v| v.trim() == "1"))
}

/// UE 4.27 simple (particle) light colour per candela. A particle light's colour goes straight to the
/// deferred light's `LightColor` (`SetSimpleDeferredLightParameters`), with no
/// `ComputeLightBrightness` (where a point light's candelas are scaled x 100², its legacy unitless
/// x 16); the inverse-square shader term is `1 / (d² + 1)` with d in cm. So colour c lights as
/// c / 10⁴ cd (HL's inverse-square spell lights carry colours of ~10⁴-10⁵, the world beacon 3·10⁷).
pub const PARTICLE_COLOR_PER_CANDELA: f32 = 10_000.0;

/// Bevy lumens of one Niagara particle light: `mag` the brightest channel of its colour (after
/// `ColorAdd`), `radius_m` its radius x `RadiusScale`. HL math: inverse-square → `mag / 10⁴` cd;
/// non-inverse → `mag x pow(1 - d²/R², exponent)` like a placed UE light without inverse-square
/// falloff ([`crate::world::light_units::non_inverse_lumens`]). No eye adaptation: a light is
/// scene-referred in UE (only emissive materials carry `MF_AutoExposureAdaptation`); scaling it by
/// the exposure fed back into the exposure (the RC45 RoR corridor). `scale` = `OPENHL_SPELLVFX_LIGHT`.
/// `legacy`: the RC45 math (`mag x scale x adapt` as unitless, inverse-square always).
pub fn particle_light_lumens(mag: f32, inverse_squared: bool, radius_m: f32, exponent: f32, scale: f32, adapt: f32, legacy: bool) -> f32 {
    use crate::world::light_units as lu;
    if legacy {
        return lu::local_lumens(mag * scale * adapt, "unitless", None);
    }
    if inverse_squared {
        lu::local_lumens(mag * scale / PARTICLE_COLOR_PER_CANDELA, "candela", None)
    } else {
        lu::non_inverse_lumens(mag * scale, radius_m, exponent)
    }
}

/// `OPENHL_FRAME_LOG` numbers: main-thread ms of [`draw_effects`] (sum, max, frames).
static DRAW_MS: std::sync::Mutex<(f32, f32, u32, f32)> = std::sync::Mutex::new((0.0, 0.0, 0, 0.0));

/// Mean and max main-thread ms of [`draw_effects`] since the last call, and the brightest
/// particle light colour seen.
pub fn take_draw_ms() -> (f32, f32, f32) {
    let mut d = DRAW_MS.lock().unwrap_or_else(|e| e.into_inner());
    let r = (d.0 / d.2.max(1) as f32, d.1, d.3);
    *d = (0.0, 0.0, 0, 0.0);
    r
}

/// `OPENHL_SPELLVFX_IDLE_SKIP=0`: [`draw_effects`] runs its full pass even with no live effect.
fn idle_skip() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_SPELLVFX_IDLE_SKIP").map_or(true, |v| v.trim() != "0"))
}

pub(super) fn draw_effects(
    mut commands: Commands,
    lib: Res<GpuLibrary>,
    effects: Query<(Entity, &Effect, Has<crate::render::rainocc::RainOccluded>)>,
    cams: Query<(&GlobalTransform, &Camera, Option<&Projection>), With<Camera3d>>,
    mut batches: ResMut<Batches>,
    mut meshes: ResMut<Assets<Mesh>>,
    base_mats: Res<Assets<SpellVfxMaterial>>,
    mut inst_mats: ResMut<Assets<SpellVfxInstMaterial>>,
    mut buffers: ResMut<Assets<ShaderBuffer>>,
    (mut pull_mats, mut pull_queue): (ResMut<Assets<SpellVfxPullMaterial>>, ResMut<PullQueue>),
    mut vis: Query<(&mut Visibility, &mut Transform, &mut GlobalTransform, &mut Mesh3d), (Without<PointLight>, Without<Camera3d>)>,
    mut lights: Query<(&mut PointLight, &mut Transform, &mut GlobalTransform, &mut Visibility), (Without<Mesh3d>, Without<Camera3d>)>,
    adapt: Res<SpellAdapt>,
    rain_occ: Option<Res<crate::render::rainocc::RainOcclusion>>,
    (spatial, sensors, bodies): (avian3d::prelude::SpatialQuery, Query<(), With<avian3d::prelude::Sensor>>, Query<&avian3d::prelude::RigidBody>),
) {
    memlog(&batches);
    // Main-thread pass (2026-10-31): nothing live now and nothing drawn by the last full pass (it
    // already hid every batch and light): no work. `OPENHL_SPELLVFX_IDLE_SKIP=0` = always run.
    if idle_skip() && batches.effects == 0 && batches.quads == 0 && effects.iter().all(|(_, fx, _)| fx.culled) {
        return;
    }
    let Some((cam, _, proj)) = cams.iter().find(|(_, c, _)| c.is_active) else { return };
    let tan_half_fov = match proj {
        Some(Projection::Perspective(pp)) => (pp.fov * 0.5).tan(),
        _ => 0.5,
    };
    let started = std::time::Instant::now();
    let (cam_pos, cam_right, cam_up) = (cam.translation(), cam.right().as_vec3(), cam.up().as_vec3());
    let aspect = cams.iter().find(|(_, c, _)| c.is_active).and_then(|(_, c, _)| c.logical_viewport_size()).map_or(16.0 / 9.0, |s| s.x / s.y.max(1.0));
    let frustum = Frustum::new(cam_pos, cam.forward().as_vec3(), cam_right, cam_up, tan_half_fov, aspect);
    // MF_LensFlare's scene-depth taps: rays against the world's static colliders (no blockers, no
    // sensors, not the bodies near the camera).
    let cast = |o: Vec3, d: Vec3, max: f32| -> Option<f32> {
        let dir = Dir3::new(d).ok()?;
        let filter = avian3d::prelude::SpatialQueryFilter::from_mask(crate::world::colliders::WITHOUT_BLOCKERS);
        spatial.cast_ray_predicate(o, dir, max, true, &filter, &|e| !sensors.contains(e) && bodies.get(e).is_ok_and(|b| *b == avian3d::prelude::RigidBody::Static)).map(|h| h.distance)
    };
    let flare_vis = FlareVis::default();
    let flare_occ = flare_occlusion_enabled().then(|| ports::SceneDepth::new(ports::FlareView { cam_pos, right: cam_right, up: cam_up, fwd: cam.forward().as_vec3(), tan_half_fov, aspect }, &cast));
    let b = &mut *batches;
    for batch in b.batches.values_mut() {
        batch.clear();
    }
    for g in b.inst.values_mut().flatten() {
        g.instances.clear();
    }
    b.quads = 0;
    b.effects = 0;
    let mut light_reqs: Vec<LightReq> = vec![];
    let sys_order = system_order();
    for (fx_entity, fx, occluded) in &effects {
        // HL's renderer draw order inside this system: SortOrderHint, then emitter, then renderer.
        let ranks = sys_order.then(|| renderer_ranks(fx));
        let origin = world_pos(fx, true, [0.0; 3]);
        if fx.culled {
            continue;
        }
        // Weather effects (rain, snow) skip particles under cover (render::rainocc, atmos agent).
        let occ = rain_occ.as_deref().filter(|_| occluded);
        b.effects += 1;
        for (em, ce) in fx.sys.compiled.emitters.iter().enumerate() {
            if !ce.runnable() {
                continue;
            }
            let particles = fx.view.count(em);
            let local = ce.emitter.local_space;
            // An emitter-sourced renderer draws while its emitter runs (HL's "spriteless" flames).
            // Only emitter-sourced renderers need this (a format! + lookup per emitter per frame otherwise).
            let emitter_alive = ce.emitter.renderers.iter().any(|r| r.source_emitter)
                && fx.view.system.count > 0
                && fx.view.system_int(&fx.sys.compiled, &format!("{}.ExecutionState", ce.emitter.name)).is_none_or(|s| s.first().is_none_or(|v| *v == 0));
            for (ri, r) in ce.emitter.renderers.iter().enumerate() {
                let rank = ranks.as_ref().and_then(|rk| rk.get(&(em, ri)).copied());
                if r.props.bool("bIsEnabled") == Some(false) {
                    continue;
                }
                // The renderer's own platform set (e.g. Confringo / Bombarda prep lights are High+
                // only, `QualityLevelMask` -4).
                if !hlassets::niagara::scalability::platform_active(r.props.strukt("Platforms"), fx.tier as u32) {
                    continue;
                }
                let (n, system) = if r.source_emitter { (usize::from(emitter_alive), Some(ce.emitter.name.as_str())) } else { (particles, None) };
                if n == 0 {
                    continue;
                }
                let cols = Cols { fx, em, n, system };
                if first_frames_match(&fx.sys.path) && fx.age < 0.3 {
                    trace_first_frame(fx, &ce.emitter.name, r, &cols, local, cam_pos);
                }
                if r.kind == "light" {
                    let pos = cols.f(&r.binding("Position"));
                    let col = cols.f(&r.binding("Color"));
                    let rad = cols.f(&r.binding("LightRadius"));
                    let scale = r.props.f32("RadiusScale").unwrap_or(1.0);
                    // UE 4.27 `NiagaraRendererLights`: colour = Color.rgb × (Color.a when
                    // `bAlphaScalesBrightness`, default off) + `ColorAdd` (HL: 100 on
                    // Expelliarmus' lights, 2 on Petrificus' impact). We scaled by alpha always
                    // and dropped ColorAdd.
                    let alpha_scales = r.props.bool("bAlphaScalesBrightness").unwrap_or(false);
                    let add = match r.props.get("ColorAdd") {
                        Some(hlassets::props::Value::Vector(v)) => Vec3::from(*v),
                        _ => Vec3::ZERO,
                    };
                    let vis_tag = cols.i(&r.binding("RendererVisibilityTag"));
                    let want_tag = r.props.i32("RendererVisibility").unwrap_or(0);
                    // UE 4.27 `LightRenderingEnabledBinding`: a particle with it false casts no light
                    // (Disillusionment's wand trail). Bool attributes are int32 data (`OPENHL_SPELLVFX_VISTAG=0`: ignored).
                    let enabled = cols.i(&r.binding("LightRenderingEnabled")).filter(|_| vistag_all());
                    // UE 4.27: `Exponent = bUseInverseSquaredFalloff ? 0 : LightExponent (DefaultExponent)`;
                    // HL sets the falloff off on 148 of its 645 light renderers (DefaultExponent 1.6-4).
                    let inverse_squared = r.props.bool("bUseInverseSquaredFalloff").unwrap_or(true);
                    let exp_col = if inverse_squared { None } else { cols.f(&r.binding("LightExponent")) };
                    let default_exp = r.props.f32("DefaultExponent").unwrap_or(1.0);
                    let label = particle_light_log().then(|| format!("{}/{}", fx.sys.path.rsplit('/').next().unwrap_or(""), ce.emitter.name));
                    for i in 0..n {
                        if vis_tag.is_some_and(|t| t[i] != want_tag) || enabled.is_some_and(|e| e[i] == 0) {
                            continue;
                        }
                        let c = get4(&col, i, [1.0, 1.0, 1.0, 1.0]);
                        let rgb = Vec3::new(c[0], c[1], c[2]) * if alpha_scales { c[3].max(0.0) } else { 1.0 } + add;
                        let lp = world_pos(fx, local, get3(&pos, i, [0.0; 3]));
                        let radius = get1(&rad, i, 100.0) * scale * 0.01;
                        if !rgb.is_finite() || rgb.max_element() <= 1e-4 || !lp.is_finite() || !radius.is_finite() {
                            continue;
                        }
                        let exponent = get1(&exp_col, i, default_exp);
                        light_reqs.push(LightReq { pos: lp, color: rgb, radius, inverse_squared, exponent, label: label.clone() });
                    }
                    continue;
                }
                let Some(key) = fx.sys.materials.get(em).and_then(|v| v.get(ri)).cloned().flatten() else { continue };
                let mesh_key = r.meshes.first().map(|m| format!("mesh:{m}"));
                let mat_key = if key.starts_with("mesh:") { None } else { Some(key.clone()) };
                match r.kind.as_str() {
                    "sprite" => {
                        let Some(mk) = mat_key else { continue };
                        let Some(&(_, hidden, cam_scale, max_screen, flare, _, cam_offset, cpu)) = lib.materials.get(&mk) else { continue };
                        if hidden {
                            continue;
                        }
                        let view = SpriteView { cam_pos, cam_right, cam_up, tan_half_fov, aspect, cam_scale, max_screen, flare, cam_offset, occ, cpu, flare_occ: flare_occ.as_ref() };
                        let pick = lib.dyn_pick.get(&mk).copied();
                        let dd = lib.dyn_default.get(&mk).copied().unwrap_or([masters::DYN_ONE; 4]);
                        let batch = batch_for(&mut b.batches, mk, sys_order.then_some((fx_entity, origin, rank.unwrap_or(0))));
                        let occl = flare_occl_di(&ce.emitter).then(|| (ce.emitter.layout.vars.iter().find(|v| v.var.name.contains("Pos_OcclusionTest")).map(|v| v.var.name.as_str()), &flare_vis));
                        b.quads += sprites(batch, &cols, r, local, &view, pick, occl, dd);
                    }
                    "ribbon" => {
                        let Some(mk) = mat_key else { continue };
                        let Some(&(_, hidden, _, _, _, thicken, _, _)) = lib.materials.get(&mk) else { continue };
                        if hidden {
                            continue;
                        }
                        let pick = lib.dyn_pick.get(&mk).copied();
                        let dd = lib.dyn_default.get(&mk).copied().unwrap_or([masters::DYN_ONE; 4]);
                        let batch = batch_for(&mut b.batches, mk, sys_order.then_some((fx_entity, origin, rank.unwrap_or(0))));
                        b.quads += ribbons(batch, &cols, r, local, cam_pos, pick, thicken, dd);
                    }
                    "mesh" => {
                        let Some(md) = mesh_key.as_ref().and_then(|k| lib.meshes.get(k)) else { continue };
                        // HL lists a low-res twin of the mesh (floating candles: `VFX_SM_Candle_3DParticle_LowRes`); particles past
                        // LOW_RES_M use it (the high-res candle at 40 m is wasted vertices).
                        let lo_md = (r.meshes.len() > 1).then(|| r.meshes.last()).flatten().and_then(|k| lib.meshes.get(&format!("mesh:{k}")));
                        for (slot, first, count) in &md.sections {
                            // HL's renderer override for this slot, else the mesh's own material.
                            let mk = r.override_materials.get(*slot).cloned().flatten().or_else(|| mat_key.clone()).or_else(|| md.materials.get(*slot).cloned().flatten());
                            let Some(mk) = mk else { continue };
                            if lib.materials.get(&mk).is_none_or(|m| m.1) {
                                continue;
                            }
                            let pick = lib.dyn_pick.get(&mk).copied();
                            let dd = lib.dyn_default.get(&mk).copied().unwrap_or([masters::DYN_ONE; 4]);
                            // GPU-instanced (render::vfx_instances) unless the section is too heavy to template.
                            let mesh_key = mesh_key.clone().unwrap_or_default();
                            let hi_key: InstKey = (mk.clone(), mesh_key.clone(), *first, false);
                            let lo_sec = lo_md.and_then(|l| l.sections.iter().find(|s| s.0 == *slot).map(|s| (l, s.1, s.2)));
                            let hi_ok = inst_ensure(&mut b.inst, &mut meshes, &hi_key, md, *first, *count);
                            let lo_key: InstKey = (mk.clone(), format!("{mesh_key}#lo"), lo_sec.map_or(0, |l| l.1), true);
                            let lo_ok = lo_sec.is_some_and(|(l, f, c)| inst_ensure(&mut b.inst, &mut meshes, &lo_key, l, f, c));
                            if hi_ok {
                                let mut hi_v = b.inst.get_mut(&hi_key).and_then(|g| g.as_mut()).map(|g| (std::mem::take(&mut g.instances), g.radius)).unwrap_or_default();
                                let mut lo_v = if lo_ok { b.inst.get_mut(&lo_key).and_then(|g| g.as_mut()).map(|g| (std::mem::take(&mut g.instances), g.radius)) } else { None };
                                let before = hi_v.0.len() + lo_v.as_ref().map_or(0, |l| l.0.len());
                                mesh_instances(&mut hi_v, lo_v.as_mut(), &cols, r, local, &frustum, pick, dd);
                                b.quads += hi_v.0.len() + lo_v.as_ref().map_or(0, |l| l.0.len()) - before;
                                if let Some(g) = b.inst.get_mut(&hi_key).and_then(|g| g.as_mut()) {
                                    g.instances = hi_v.0;
                                }
                                if let Some(l) = lo_v
                                    && let Some(g) = b.inst.get_mut(&lo_key).and_then(|g| g.as_mut())
                                {
                                    g.instances = l.0;
                                }
                                continue;
                            }
                            let hi = MeshPrep::cached(&mut b.preps, md, *first, *count);
                            let lo = lo_sec.map(|(l, f, c)| MeshPrep::cached(&mut b.preps, l, f, c));
                            let batch = batch_for(&mut b.batches, mk, sys_order.then_some((fx_entity, origin, rank.unwrap_or(0))));
                            b.quads += mesh_particles(batch, &cols, r, local, &hi, lo.as_ref(), &frustum, pick, dd);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    // Upload batches (centred so transparency sorting has a meaningful origin).
    let pull_on = sprite_buffers();
    pull_queue.0.clear();
    // Per-effect batches ([`system_order`]) that stayed empty long enough are dropped.
    b.batches.retain(|_, batch| {
        let keep = !idle_expired(batch);
        if !keep {
            for e in batch.entity.iter().chain(batch.pull.as_ref().map(|p| &p.entity)) {
                commands.entity(*e).try_despawn();
            }
        }
        keep
    });
    for (bkey, batch) in b.batches.iter_mut() {
        let key_owned = if batch.mat.is_empty() { bkey.clone() } else { batch.mat.clone() };
        let key = &key_owned;
        let empty = batch.idx.is_empty();
        // Persistent buffer (`OPENHL_SPELLVFX_SPRITE_BUFFERS`): sized by powers of two, rebuilt
        // only on growth or after a long stretch at under a quarter of its capacity.
        let mut use_pull = false;
        if pull_on {
            let need = pull_words(batch.idx.len(), batch.pos.len()) * 4;
            let ni = batch.idx.len();
            if need <= PULL_MAX_BYTES
                && let Some(base) = lib.materials.get(key).and_then(|m| base_mats.get(&m.0))
            {
                let refit = match batch.pull.as_mut() {
                    None => true,
                    Some(pd) => {
                        let small = (need * 4 < pd.bytes && pd.bytes > PULL_MIN_BYTES) || (ni * 4 < pd.slots && pd.slots > PULL_MIN_SLOTS);
                        pd.small = if small { pd.small + 1 } else { 0 };
                        need > pd.bytes || ni > pd.slots || pd.small >= PULL_SHRINK_FRAMES
                    }
                };
                if refit {
                    let (bytes, slots) = (pull_cap(need, PULL_MIN_BYTES), pull_cap(ni, PULL_MIN_SLOTS));
                    let template = b.templates.entry(slots).or_insert_with(|| meshes.add(pull_template(slots))).clone();
                    let (buffer, material) = match batch.pull.as_ref() {
                        Some(pd) if pd.bytes == bytes => (pd.buffer.clone(), pd.material.clone()),
                        _ => {
                            let buffer = buffers.add(ShaderBuffer::with_size(bytes, RenderAssetUsages::RENDER_WORLD));
                            (buffer.clone(), pull_mats.add(SpellVfxPullMaterial::from_base(base, buffer)))
                        }
                    };
                    match batch.pull.as_mut() {
                        Some(pd) => {
                            commands.entity(pd.entity).insert((Mesh3d(template), MeshMaterial3d(material.clone()), Visibility::Hidden));
                            *pd = PullDraw { entity: pd.entity, buffer, material, bytes, slots, small: 0, warm: PULL_WARM_FRAMES };
                        }
                        None => {
                            let entity = commands
                                .spawn((Name::new(format!("spellvfx buffers {}", key.rsplit('/').next().unwrap_or(""))), Mesh3d(template), MeshMaterial3d(material.clone()), Transform::IDENTITY, Visibility::Hidden, NoFrustumCulling, NotShadowCaster))
                                .id();
                            batch.pull = Some(PullDraw { entity, buffer, material, bytes, slots, small: 0, warm: PULL_WARM_FRAMES });
                        }
                    }
                }
                // A new buffer / material / template draws from the next frames on: its bind
                // group can lag the buffer's preparation by a frame. Meanwhile the mesh path draws.
                if let Some(pd) = batch.pull.as_mut() {
                    if pd.warm > 0 {
                        pd.warm -= 1;
                    } else {
                        use_pull = !empty;
                    }
                }
            }
        }
        let use_mesh = !empty && !use_pull;
        if batch.entity.is_none() && use_mesh {
            let Some((mat, ..)) = lib.materials.get(key) else { continue };
            // Replaced below this frame; never attribute-less (a 0-byte vertex buffer trips
            // Bevy's mesh allocator: "Use-after-free ... unallocated key", travel-1).
            batch.mesh = meshes.add(placeholder_mesh());
            batch.entity = Some(
                commands
                    .spawn((Name::new(format!("spellvfx {}", key.rsplit('/').next().unwrap_or(""))), Mesh3d(batch.mesh.clone()), MeshMaterial3d(mat.clone()), Transform::IDENTITY, Visibility::Hidden, NoFrustumCulling, NotShadowCaster))
                    .id(),
            );
        }
        let centre = (!empty).then(|| {
            // HL sorts a system's translucents as one primitive (its bounds), then draws its
            // renderers in order: the sort point is the system's origin, nudged toward the camera
            // by the renderer's rank (0.5 mm a step) so a later renderer draws over an earlier one.
            let c = match batch.sort_at {
                Some((o, k)) => o + (cam_pos - o).normalize_or_zero() * (k as f32 * 0.0005),
                None => batch.pos.iter().fold(Vec3::ZERO, |a, p| a + Vec3::from(*p)) / batch.pos.len() as f32,
            };
            for p in &mut batch.pos {
                *p = (Vec3::from(*p) - c).to_array();
            }
            c
        });
        // The pull entity is hidden whenever it doesn't draw (empty, warming up, or too big).
        if let Some(pd) = batch.pull.as_ref()
            && let Ok((mut v, mut tf, mut gtf, _)) = vis.get_mut(pd.entity)
        {
            let want = if use_pull { Visibility::Visible } else { Visibility::Hidden };
            if *v != want {
                *v = want;
            }
            if use_pull && let Some(c) = centre {
                tf.translation = c;
                *gtf = GlobalTransform::from_translation(c);
            }
        }
        if use_pull {
            if let Some(e) = batch.entity
                && let Ok((mut v, ..)) = vis.get_mut(e)
                && *v != Visibility::Hidden
            {
                *v = Visibility::Hidden;
            }
            let Some(pd) = batch.pull.as_ref() else { continue };
            let buffer = pd.buffer.id();
            pull_queue.0.push(PullUpload::take_from(batch, buffer));
            continue;
        }
        let Some(e) = batch.entity else { continue };
        let Ok((mut v, mut tf, mut gtf, mut mesh3d)) = vis.get_mut(e) else { continue };
        {
            let want = if use_mesh { Visibility::Visible } else { Visibility::Hidden };
            if *v != want {
                *v = want;
            }
            if let Some(c) = centre {
                tf.translation = c;
                // This runs after transform propagation: the vertices below are relative to this
                // frame's centroid, so the render transform must be too. Setting only `Transform`
                // drew each batch one frame at the previous centroid (render-127: a new Stupefy
                // impact ring flashed where the material was last used, at the caster's wand).
                *gtf = GlobalTransform::from_translation(c);
            }
        }
        if !use_mesh {
            continue;
        }
        // A new mesh asset per frame, not `get_mut` on the old one: a `Modified` mesh event makes
        // Bevy's `mark_3d_meshes_as_changed_if_their_assets_changed` walk every `Mesh3d` in the
        // world (~200k, ~2 ms per frame in the perf-1 trace); an added asset + this entity's
        // handle swap touch only this batch (docs/design/render-fidelity-plan.md §2.10).
        // `OPENHL_SPELLVFX_SPRITE_BUFFERS=0` only (and a persistent buffer's first frames).
        let mut m = Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::default());
        m.insert_attribute(Mesh::ATTRIBUTE_POSITION, std::mem::take(&mut batch.pos));
        m.insert_attribute(Mesh::ATTRIBUTE_UV_0, std::mem::take(&mut batch.uv0));
        m.insert_attribute(Mesh::ATTRIBUTE_UV_1, std::mem::take(&mut batch.uv1));
        m.insert_attribute(Mesh::ATTRIBUTE_COLOR, std::mem::take(&mut batch.col));
        m.insert_attribute(ATTRIBUTE_DYN, std::mem::take(&mut batch.dyn_));
        m.insert_attribute(Mesh::ATTRIBUTE_NORMAL, std::mem::take(&mut batch.nrm));
        m.insert_attribute(ATTRIBUTE_SUB, std::mem::take(&mut batch.sub));
        m.insert_attribute(ATTRIBUTE_DYNB, std::mem::take(&mut batch.dynb));
        m.insert_attribute(ATTRIBUTE_VCOL, std::mem::take(&mut batch.vcol));
        m.insert_indices(Indices::U32(std::mem::take(&mut batch.idx)));
        batch.mesh = meshes.add(m);
        mesh3d.0 = batch.mesh.clone();
    }
    // Instanced mesh particles: write each chunk's storage buffer in place (no Mesh asset per frame).
    for g in b.inst.values_mut().flatten() {
        let n = g.instances.len();
        let need = n.div_ceil(g.cap);
        while g.chunks.len() < need {
            let Some(base) = lib.materials.get(&g.mat_key).and_then(|m| base_mats.get(&m.0)) else { break };
            let buffer = buffers.add(vi::instance_buffer(g.cap as u32));
            let material = inst_mats.add(SpellVfxInstMaterial { params: base.params, tex0: base.tex0.clone(), tex1: base.tex1.clone(), tex2: base.tex2.clone(), tex3: base.tex3.clone(), instances: buffer.clone(), alpha: base.alpha, distort: base.distort });
            let entity = commands
                .spawn((Name::new("spellvfx instanced"), Mesh3d(g.template.clone()), MeshMaterial3d(material.clone()), Transform::IDENTITY, Visibility::Visible, NoFrustumCulling, NotShadowCaster))
                .id();
            g.chunks.push(InstChunk { entity, buffer, material, last_n: 0 });
        }
        for (k, ch) in g.chunks.iter_mut().enumerate() {
            let lo = (k * g.cap).min(n);
            let slice = &g.instances[lo..((k + 1) * g.cap).min(n)];
            if (!slice.is_empty() || ch.last_n > 0)
                && let Some(mut buf) = buffers.get_mut(&ch.buffer)
            {
                vi::write_instances(&mut buf, slice);
            }
            ch.last_n = slice.len();
            if let Ok((mut v, ..)) = vis.get_mut(ch.entity) {
                let want = if slice.is_empty() { Visibility::Hidden } else { Visibility::Visible };
                if *v != want {
                    *v = want;
                }
            }
        }
    }
    // Lights: co-located lights merged, then the brightest [`max_lights`] near the camera.
    let max_lights = max_lights();
    fn placeholder_mesh() -> Mesh {
        let mut m = Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::default());
        m.insert_attribute(Mesh::ATTRIBUTE_POSITION, vec![[0.0f32; 3]; 3]);
        m.insert_attribute(Mesh::ATTRIBUTE_UV_0, vec![[0.0f32; 2]; 3]);
        m.insert_attribute(Mesh::ATTRIBUTE_UV_1, vec![[0.0f32; 2]; 3]);
        m.insert_attribute(Mesh::ATTRIBUTE_COLOR, vec![[0.0f32; 4]; 3]);
        m.insert_attribute(ATTRIBUTE_DYN, vec![[0.0f32; 4]; 3]);
        m.insert_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0f32, 1.0, 0.0]; 3]);
        m.insert_attribute(ATTRIBUTE_SUB, vec![[0.0f32; 4]; 3]);
        m.insert_attribute(ATTRIBUTE_DYNB, vec![[1.0f32; 4]; 3]);
        m.insert_attribute(ATTRIBUTE_VCOL, vec![[1.0f32; 4]; 3]);
        m.insert_indices(Indices::U32(vec![0, 1, 2]));
        m
    }
    // Niagara light colour → Bevy lumens (`particle_light_lumens`): HL's UE math by default,
    // `OPENHL_SPELLVFX_LIGHT_UE=0` the RC45 unitless x 10 x adaptation.
    let legacy = !particle_light_ue();
    static SCALE: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
    let scale = SCALE.get_or_init(|| std::env::var("OPENHL_SPELLVFX_LIGHT").ok().and_then(|v| v.trim().parse().ok()).filter(|v: &f32| v.is_finite() && *v >= 0.0)).unwrap_or(if legacy { 10.0 } else { 1.0 });
    let light_reqs = if light_merge() { merge_lights(light_reqs) } else { light_reqs };
    let lumens: Vec<f32> = light_reqs.iter().map(|r| particle_light_lumens(r.color.max_element(), r.inverse_squared, r.radius.max(0.5), r.exponent, scale, adapt.0, legacy)).collect();
    let mut order: Vec<usize> = (0..light_reqs.len()).collect();
    // Brightest at the camera first (UE's inverse-square and exponent lights now differ in colour scale).
    let key = |k: usize| lumens[k] / (1.0 + light_reqs[k].pos.distance(cam_pos)).powi(2);
    order.sort_by(|a, b| key(*b).total_cmp(&key(*a)));
    order.truncate(max_lights);
    let picked: Vec<(LightReq, f32)> = {
        let mut slots: Vec<Option<LightReq>> = light_reqs.into_iter().map(Some).collect();
        order.iter().filter_map(|k| slots[*k].take().map(|r| (r, lumens[*k]))).collect()
    };
    let light_reqs = picked;
    if particle_light_log() {
        static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_none_or(|t| t.elapsed().as_secs_f32() >= 1.0) {
            *last = Some(std::time::Instant::now());
            for (r, lm) in &light_reqs {
                info!(
                    "spellvfx light: {} colour {:.1} ({}) radius {:.1} m {lm:.0} lm at {:.1} m from the camera (adapt {:.4}, {})",
                    r.label.as_deref().unwrap_or("?"),
                    r.color,
                    if r.inverse_squared { "inverse-square".to_owned() } else { format!("exponent {:.2}", r.exponent) },
                    r.radius,
                    r.pos.distance(cam_pos),
                    adapt.0,
                    if legacy { "legacy" } else { "UE" }
                );
            }
        }
    }
    while b.lights.len() < light_reqs.len() {
        let e = commands.spawn((Name::new("spellvfx light"), PointLight { shadow_maps_enabled: false, intensity: 0.0, ..default() }, Transform::default(), Visibility::Hidden)).id();
        b.lights.push(e);
    }
    for (k, e) in b.lights.iter().enumerate() {
        let Ok((mut l, mut tf, mut gtf, mut v)) = lights.get_mut(*e) else { continue };
        match light_reqs.get(k) {
            Some((req, lm)) => {
                let mag = req.color.max_element();
                let c = req.color / mag;
                l.intensity = *lm;
                let mut d = DRAW_MS.lock().unwrap_or_else(|e| e.into_inner());
                d.3 = d.3.max(mag);
                l.color = Color::linear_rgb(c.x, c.y, c.z);
                l.range = req.radius.max(0.5);
                tf.translation = req.pos;
                // After propagation (see the batches): the light is lit where it is this frame.
                *gtf = GlobalTransform::from_translation(req.pos);
                if *v != Visibility::Visible {
                    *v = Visibility::Visible;
                }
            }
            None => {
                if *v != Visibility::Hidden {
                    *v = Visibility::Hidden;
                }
            }
        }
    }    let ms = started.elapsed().as_secs_f32() * 1000.0;
    let mut d = DRAW_MS.lock().unwrap_or_else(|e| e.into_inner());
    *d = (d.0 + ms, d.1.max(ms), d.2 + 1, d.3);
}

/// Dev: `OPENHL_SPELLVFX_FIRSTFRAMES=<substr>,<substr>`: for matching effects younger than 0.3 s,
/// one line per drawn renderer per frame (particles, first particle's world position, its size /
/// scale / width, the camera), to pin first-frame placement glitches.
fn first_frames_match(path: &str) -> bool {
    static PATS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    let pats = PATS.get_or_init(|| std::env::var("OPENHL_SPELLVFX_FIRSTFRAMES").map(|v| v.split(',').map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()).collect()).unwrap_or_default());
    !pats.is_empty() && {
        let l = path.to_ascii_lowercase();
        pats.iter().any(|p| l.contains(p.as_str()))
    }
}

fn trace_first_frame(fx: &Effect, emitter: &str, r: &Renderer, c: &Cols, local: bool, cam_pos: Vec3) {
    let pos = c.f(&r.binding("Position"));
    let p0 = world_pos(fx, local, get3(&pos, 0, [0.0; 3]));
    let size = match r.kind.as_str() {
        "sprite" => format!("size {:?}", get2(&c.f(&r.binding("SpriteSize")), 0, [50.0, 50.0])),
        "mesh" => format!("scale {:?} owner scale {:?}", get3(&c.f(&r.binding("Scale")), 0, [1.0; 3]), fx.view.owner.scale),
        "ribbon" => format!("width {:.1}", get1(&c.f(&r.binding("RibbonWidth")), 0, 1.0)),
        _ => String::new(),
    };
    // The first particle's colour / dynamic parameter (bound or UE's default) and the material.
    let col = get4(&c.f(&r.binding("Color")), 0, [1.0; 4]);
    let dynp = get4(&c.f(&r.binding("DynamicMaterial")), 0, [1.0; 4]);
    info!(
        "spellvfx firstframe: {} age {:.3} {emitter} {} n {} p0 {p0:.2} (pos bound {}) {size} owner {:.2} cam {cam_pos:.2} colour {col:.3?} dyn {dynp:.3?} mat {}",
        fx.sys.path.rsplit('/').next().unwrap_or(""),
        fx.age,
        r.kind,
        c.n,
        pos.is_some(),
        from_ue(fx.view.owner.position),
        r.material.as_deref().unwrap_or("-").rsplit('/').next().unwrap_or("")
    );
}

/// HL sprite renderer → quads. Returns quads added.
/// What a sprite batch needs to know about the view and its material.
struct SpriteView<'a> {
    cam_pos: Vec3,
    cam_right: Vec3,
    cam_up: Vec3,
    tan_half_fov: f32,
    /// The view's width / height.
    aspect: f32,
    cam_scale: Option<f32>,
    max_screen: Option<f32>,
    /// Lens-flare masters: `MF_LensFlare(_v02)`'s per-particle opacity and offset ([`ports::flare_eval`]).
    flare: Option<ports::Flare>,
    /// `VFX_MM_UltraFlare`'s camera offset (x ParticleSize.x).
    cam_offset: Option<f32>,
    /// Rain occlusion for weather effects: particles under cover aren't drawn.
    occ: Option<&'a crate::render::rainocc::RainOcclusion>,
    /// The third-pass ports' CPU terms (size offset, speed).
    cpu: ports3::CpuExtra,
    /// `MF_LensFlare`'s light-source occlusion: the scene depth (UE cm) at a screen UV.
    flare_occ: Option<&'a ports::SceneDepth<'a>>,
}

fn sprites(batch: &mut Batch, c: &Cols, r: &Renderer, local: bool, v: &SpriteView, pick: Option<[u8; 4]>, occl: Option<(Option<&str>, &FlareVis)>, dd: [[f32; 4]; 4]) -> usize {
    let dynb = DynB::new(c, r, pick, dd);
    let (cam_pos, cam_right, cam_up) = (v.cam_pos, v.cam_right, v.cam_up);
    let n = c.n;
    let pos = c.f(&r.binding("Position"));
    // An emitter-sourced sprite whose emitter never writes a position (the brazier's
    // spriteless flame) sits at the system's origin, as HL's zero-defaulted parameter does.
    let at_origin = pos.is_none() && c.system.is_some();
    if pos.is_none() && r.bindings.contains_key("Position") && !at_origin {
        // Bound to something that isn't a particle attribute (e.g. a lens flare's occlusion
        // test position, an emitter value): HL draws it there, we can't place it.
        return 0;
    }
    let col = c.f(&r.binding("Color"));
    let size = c.f(&r.binding("SpriteSize"));
    let rot = c.f(&r.binding("SpriteRotation"));
    let sub = c.f(&r.binding("SubImageIndex"));
    let vel = c.f(&r.binding("Velocity"));
    let dynp = c.f(&r.binding("DynamicMaterial"));
    let age = c.f(&r.binding("NormalizedAge"));
    let align_c = c.f(&r.binding("SpriteAlignment"));
    let facing_c = c.f(&r.binding("SpriteFacing"));
    let cam_off = c.f(&r.binding("CameraOffset"));
    let vis_tag = c.i(&r.binding("RendererVisibilityTag"));
    let want_tag = r.props.i32("RendererVisibility").unwrap_or(0);
    let pivot_c = c.f(&r.binding("PivotOffset"));
    let uv_scale_c = c.f(&r.binding("UVScale"));
    let sort_c = c.f(&r.binding("CustomSorting"));
    let mrand = c.f(&r.binding("MaterialRandom"));
    let alignment = r.enum_prop("Alignment");
    let facing = r.enum_prop("FacingMode");
    let grid = match r.props.get("SubImageSize") {
        Some(hlassets::props::Value::Vector2D(v)) => [v[0].max(1.0), v[1].max(1.0)],
        _ => [1.0, 1.0],
    };
    let pivot = match r.props.get("PivotInUVSpace") {
        Some(hlassets::props::Value::Vector2D(v)) => *v,
        _ => [0.5, 0.5],
    };
    // `bSubImageBlend`: the material's SubUV lerps frame A → A + 1 by the index's fraction.
    let sub_blend = r.props.bool("bSubImageBlend").unwrap_or(false);
    // FaceCameraDistanceBlend: (1 / (max² − min²), min² / (max² − min²)) in UE cm².
    let blend_k = {
        let lo = r.props.f32("MinFacingCameraBlendDistance").unwrap_or(0.0);
        let hi = r.props.f32("MaxFacingCameraBlendDistance").unwrap_or(0.0);
        let d = (hi * hi - lo * lo).max(1e-3);
        (1.0 / d, lo * lo / d)
    };
    let frames = (grid[0] * grid[1]) as u32;
    // HL's `SortMode` (back to front for its translucent masters): ViewDepth / ViewDistance /
    // CustomAscending / CustomDecending (`CustomSorting`, NormalizedAge by default).
    let sort_mode = r.enum_prop("SortMode");
    let raw_pos = |i: usize| world_pos(c.fx, local || at_origin, get3(&pos, i, [0.0; 3]));
    let mut order: Vec<usize> = (0..n).collect();
    let cam_fwd = cam_up.cross(cam_right);
    match sort_mode.as_str() {
        "ViewDepth" => order.sort_by(|&a, &b| (raw_pos(b) - cam_pos).dot(cam_fwd).total_cmp(&(raw_pos(a) - cam_pos).dot(cam_fwd))),
        "ViewDistance" => order.sort_by(|&a, &b| raw_pos(b).distance_squared(cam_pos).total_cmp(&raw_pos(a).distance_squared(cam_pos))),
        "CustomAscending" => order.sort_by(|&a, &b| get1(&sort_c, a, 0.0).total_cmp(&get1(&sort_c, b, 0.0))),
        "CustomDecending" => order.sort_by(|&a, &b| get1(&sort_c, b, 0.0).total_cmp(&get1(&sort_c, a, 0.0))),
        _ => {}
    }
    // UE's `cross` on vectors mapped into Bevy space (the axis swap mirrors, so the sign flips).
    let ue_cross = |a: Vec3, b: Vec3| -a.cross(b);
    let mut added = 0;
    // The occlusion-test position column (`VFX_NMS_LensFlare_v02.Pos_OcclusionTest`), read once.
    let mut occl_test: Option<Option<Vec<&[f32]>>> = None;
    for i in order {
        if let Some(t) = vis_tag
            && t[i] != want_tag
        {
            continue;
        }
        let p = raw_pos(i);
        if v.occ.is_some_and(|o| o.sheltered(p)) {
            continue;
        }
        let mut cl = get4(&col, i, [1.0, 1.0, 1.0, 1.0]);
        // HL's `NiagaraDataInterfaceOcclusion` (the lens-flare modules' occlusion test): the
        // simulation reads "visible"; the renderer fades the particle by what the scene hides.
        if let (Some((test, vis)), Some(sd)) = (occl, v.flare_occ) {
            let at = match test {
                Some(t) => match occl_test.get_or_insert_with(|| c.f(t)) {
                    col @ Some(_) => world_pos(c.fx, local, get3(col, i, [0.0; 3])),
                    None => p,
                },
                None => p,
            };
            let k = vis.at(sd, at);
            if k <= 0.001 {
                continue;
            }
            cl = [cl[0] * k, cl[1] * k, cl[2] * k, cl[3] * k];
        }
        if cl[3] <= 0.0005 && cl[0].max(cl[1]).max(cl[2]) <= 0.0005 {
            continue;
        }
        // UE's DefaultSize is 50 × 50 cm when nothing writes SpriteSize.
        let s = get2(&size, i, [50.0, 50.0]);
        let (mut w, mut h) = (s[0].abs() * 0.01, s[1].abs() * 0.01);
        if let Some(max) = v.cam_scale {
            let k = 1.0 + (p.distance(cam_pos) * 100.0).min(max) / 512.0;
            w *= k;
            h *= k;
        }
        if let Some(frac) = v.max_screen {
            if masters::legacy() {
                // At most `frac` of the view height at this distance (the pre-port clamp).
                let limit = frac * 2.0 * p.distance(cam_pos) * v.tan_half_fov;
                let big = w.max(h);
                if big > limit && big > 0.0 {
                    w *= limit / big;
                    h *= limit / big;
                }
            } else {
                // VFX_MM_GlowSharp's WPO (Creator Kit graph): (PP - WP) x max(1 - MaxScreenSize / L, 0),
                // L = the screen-UV length of the camera-space size vector (w, h): the sprite is
                // scaled by min(MaxScreenSize / L, 1).
                let z = (p - cam_pos).dot(cam_fwd).max(1e-3);
                let l = ((w / (2.0 * z * v.tan_half_fov * v.aspect)).powi(2) + (h / (2.0 * z * v.tan_half_fov)).powi(2)).sqrt();
                if l > frac && l > 0.0 {
                    w *= frac / l;
                    h *= frac / l;
                }
            }
        }
        let d = get4(&dynp, i, dd[0]);
        // The lens flares' vertex-shader terms (`MF_LensFlare(_v02)`): opacity (written per vertex,
        // `sub.w`), the size by distance and the axis offset. Opacity <= 0 collapses the sprite.
        let mut p = p;
        let mut flare_op = 1.0;
        if let Some(f) = v.flare.as_ref() {
            let fv = ports::FlareView { cam_pos, right: cam_right, up: cam_up, fwd: cam_fwd, tan_half_fov: v.tan_half_fov, aspect: v.aspect };
            let obj = world_pos(c.fx, true, [0.0; 3]);
            let (mut o, k, shift) = ports::flare_eval(f, &fv, obj, p, d);
            if let Some(sd) = v.flare_occ {
                o *= ports::flare_occlusion(f, sd, obj, d);
            }
            if f.opacity && o <= 0.0 {
                continue;
            }
            w *= k;
            h *= k;
            p += shift;
            flare_op = if f.opacity { o } else { 1.0 };
        }
        // Non-finite simulation output (unbound inputs) is never drawn.
        if !(w * h).is_finite() || w * h <= 1e-8 || !p.is_finite() || !cl.iter().all(|x| x.is_finite()) {
            continue;
        }
        let cam_vec = cam_pos - p;
        let to_cam = cam_vec.normalize_or(Vec3::Z);
        let p = p + to_cam * get1(&cam_off, i, 0.0) * 0.01;
        // VFX_MM_UltraFlare's WPO: ParticleSize.x x k toward the camera (cm).
        let p = p + to_cam * v.cam_offset.map_or(0.0, |k| s[0].abs() * k * 0.01);
        // VFX_MM_Debris' WPO: ParticleSize.x x (0, 0, -0.25) UE cm.
        let p = p + v.cpu.size_wpo.map_or(Vec3::ZERO, |o| super::from_ue(o.map(|c| c * s[0].abs())));
        // UE's GetTangents (NiagaraSpriteVertexFactory.ush, HL's Creator Kit engine), in UE's
        // convention: `up_ue` is the texture's +V direction (screen-down for FaceCamera).
        let custom_face = facing == "CustomFacingVector";
        let face = if custom_face { world_dir(c.fx, local, get3(&facing_c, i, [1.0, 0.0, 0.0])).normalize_or_zero() } else { to_cam };
        let (mut right, mut up_ue) = match alignment.as_str() {
            "VelocityAligned" | "CustomAlignment" => {
                let dir = if alignment == "VelocityAligned" {
                    // SafeNormalizeWithFallback(velocity, UE +Z).
                    world_dir(c.fx, local, get3(&vel, i, [0.0; 3])).normalize_or(Vec3::Y)
                } else {
                    world_dir(c.fx, local, get3(&align_c, i, [0.0, 0.0, 1.0])).normalize_or_zero()
                };
                let r = ue_cross(face, dir).normalize_or_zero();
                (r, if custom_face { ue_cross(face, r) } else { -dir })
            }
            _ => match facing.as_str() {
                "FaceCameraPlane" => {
                    let r = ue_cross(-cam_fwd, cam_up).normalize_or(cam_right);
                    (r, ue_cross(-cam_fwd, r))
                }
                "CustomFacingVector" => {
                    let r = ue_cross(face, cam_up).normalize_or(cam_right);
                    (r, ue_cross(face, r))
                }
                "FaceCameraPosition" => {
                    let r = ue_cross(to_cam, Vec3::Y).normalize_or(cam_right);
                    (r, ue_cross(to_cam, r))
                }
                "FaceCameraDistanceBlend" => {
                    let d2 = cam_vec.length_squared() * 1.0e4;
                    let k = (d2 * blend_k.0 - blend_k.1).clamp(0.0, 1.0);
                    let r = ue_cross(to_cam, Vec3::Y);
                    let u = ue_cross(to_cam, r);
                    (r.lerp(cam_right, k), u.lerp(-cam_up, k))
                }
                _ => (cam_right, -cam_up),
            },
        };
        // SpriteRotation applies in every alignment mode (the shader rotates after aligning).
        let ang = get1(&rot, i, 0.0).to_radians();
        if ang != 0.0 {
            let (s, co) = ang.sin_cos();
            let (r0, u0) = (right, up_ue);
            right = u0 * s + r0 * co;
            up_ue = u0 * co - r0 * s;
        }
        if right.length_squared() < 1e-10 || up_ue.length_squared() < 1e-10 {
            continue;
        }
        let pv = get2(&pivot_c, i, pivot);
        let uvs_k = get2(&uv_scale_c, i, [1.0, 1.0]);
        // Negative sizes flip the texture (UVFlip), not the quad.
        let flip = [s[0] < 0.0, s[1] < 0.0];
        let idx = get1(&sub, i, 0.0).max(0.0);
        let frame_of = |f: u32| if frames > 1 { f % frames } else { 0 };
        let fa = frame_of(idx as u32);
        let fb = frame_of(idx as u32 + 1);
        let lerp_t = if sub_blend && frames > 1 { idx.fract() } else { 0.0 };
        let (gw, gh) = (1.0 / grid[0], 1.0 / grid[1]);
        let cell = |f: u32| ((f % grid[0] as u32) as f32, (f / grid[0] as u32) as f32);
        let (ca, cb) = (cell(fa), cell(fb));
        let mut db = dynb.at(i);
        if v.cpu.speed_dynb {
            // VFX_M_Spark_VelocityLerp's ParticleSpeed (UE cm/s).
            db[0] = Vec3::from(get3(&vel, i, [0.0; 3])).length();
        }
        let a = [get1(&age, i, 0.0), particle_random(&mrand, i, (i as f32 * 0.618_034).fract())];
        let corner = |u: f32, v: f32| p + right * (u - pv[0]) * w + up_ue * (v - pv[1]) * h;
        let tex_uv = |u: f32, v: f32| {
            let (u, v) = (if flip[0] { 1.0 - u } else { u }, if flip[1] { 1.0 - v } else { v });
            (0.5 + (u - 0.5) * uvs_k[0], 0.5 + (v - 0.5) * uvs_k[1])
        };
        let nrm = ue_cross(right, up_ue).normalize_or(to_cam);
        let i0 = batch.pos.len() as u32;
        for (u, v) in [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)] {
            let (tu, tv) = tex_uv(u, v);
            batch.vert(corner(u, v), [(ca.0 + tu) * gw, (ca.1 + tv) * gh], a, cl, d, nrm, db);
            if let Some(last) = batch.sub.last_mut() {
                *last = [(cb.0 + tu) * gw, (cb.1 + tv) * gh, lerp_t, flare_op];
            }
        }
        batch.idx.extend([i0, i0 + 1, i0 + 2, i0, i0 + 2, i0 + 3]);
        added += 1;
    }
    added
}

/// `OPENHL_SPELLVFX_RIBBON_UE=0`: the pre-2026-10-28 ribbon layout (particles oldest first, so U = 0
/// at the tail; `UVnSettings` defaulting to ScaledUniformly; no Leading / Trailing edge
/// transition). Default: UE 4.27's (`NiagaraRendererRibbons` sorts youngest first, by
/// `RibbonLinkOrder` descending else `NormalizedAge` ascending; `FNiagaraRibbonUVSettings`
/// defaults to ScaledUsingRibbonSegmentLength / Locked; `CalculateUVScaleAndOffsets`).
pub fn ribbon_ue() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_SPELLVFX_RIBBON_UE").is_ok_and(|v| v.trim() == "0" || v.trim().eq_ignore_ascii_case("off")))
}

/// `OPENHL_SPELLVFX_MATRANDOM=0`: the material's ParticleRandom from the particle's index (the
/// pre-2026-10-28 hash, which jumps whenever Niagara compacts dead particles). Default: UE 4.27's
/// vertex factories (`GetNiagaraParticleRandom`): the renderer's `MaterialRandom` binding, 0 when
/// the emitter doesn't write it.
pub fn mat_random_ue() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_SPELLVFX_MATRANDOM").is_ok_and(|v| v.trim() == "0" || v.trim().eq_ignore_ascii_case("off")))
}

/// `OPENHL_SPELLVFX_VISTAG=0`: mesh and ribbon renderers ignore `RendererVisibilityTag` (as before
/// 2026-10-28; sprites and lights always honoured it). Default: UE 4.27, a particle draws only when
/// its tag equals the renderer's `RendererVisibility` (Glacius' impacts hide their
/// `VFX_SM_ArrowXAxis_Debug` trace arrows this way; Petrificus' debris picks one of two renderers).
pub fn vistag_all() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_SPELLVFX_VISTAG").is_ok_and(|v| v.trim() == "0" || v.trim().eq_ignore_ascii_case("off")))
}

/// A renderer's per-particle visibility tags and the value that draws: `None` = all visible.
fn vis_filter<'a>(c: &'a Cols, r: &Renderer) -> Option<(&'a [i32], i32)> {
    let t = c.i(&r.binding("RendererVisibilityTag"))?;
    Some((t, r.props.i32("RendererVisibility").unwrap_or(0)))
}

/// The particle's ParticleRandom ([`mat_random_ue`]); `legacy` = the pre-pass value.
fn particle_random(c: &Option<Vec<&[f32]>>, i: usize, legacy: f32) -> f32 {
    if mat_random_ue() { get1(c, i, 0.0) } else { legacy }
}

/// `OPENHL_SPELLVFX_SYSTEM_ORDER=0`: one batch per HL material across every effect, sorted by its
/// centroid (before 2026-10-28: the order of an impact's smoke and flares flipped with where their
/// particles happened to sit). Default: UE's order: each effect's materials batch per effect,
/// sorted by the system's origin (one primitive per system, as UE sorts a Niagara component), and
/// inside a system the renderers draw in `SortOrderHint` / emitter / renderer order.
pub fn system_order() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_SPELLVFX_SYSTEM_ORDER").is_ok_and(|v| v.trim() == "0" || v.trim().eq_ignore_ascii_case("off")))
}

/// Frames an empty per-effect batch is kept (its entity and buffer reused by the next frames).
const IDLE_DROP_FRAMES: u32 = 120;

/// One frame of a batch's idle count; true once a per-effect batch has been empty for
/// [`IDLE_DROP_FRAMES`] (it is then dropped with its entities, mesh and buffer). A per-effect
/// batch is the one [`batch_for`] keyed by material AND effect: its `mat` is set (the map key
/// carries the `#effect`); shared material batches (`mat` empty) stay. rc118: the rule tested
/// `mat.contains('#')`, never true, so every effect ever drawn kept its batch, entity, last mesh
/// and buffer for the whole session (the client's live heap and VRAM grew with travel).
/// `OPENHL_SPELLVFX_BATCH_DROP=0` keeps them (the old behaviour).
fn idle_expired(batch: &mut Batch) -> bool {
    batch.idle = if batch.idx.is_empty() { batch.idle + 1 } else { 0 };
    !batch.mat.is_empty() && batch.idle >= IDLE_DROP_FRAMES && batch_drop()
}

/// `OPENHL_SPELLVFX_BATCH_DROP=0`: idle per-effect batches are never dropped (before rc118).
fn batch_drop() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_SPELLVFX_BATCH_DROP").map_or(true, |v| v.trim() != "0"))
}

/// `OPENHL_SPELLVFX_MEMLOG=<s>` (diagnostic, off): every `s` seconds a `spellvfx mem:` line with
/// what [`Batches`] holds (rc118 client-memory tour).
fn memlog(b: &Batches) {
    static EVERY: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
    static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    let Some(every) = *EVERY.get_or_init(|| std::env::var("OPENHL_SPELLVFX_MEMLOG").ok().and_then(|v| v.trim().parse::<f32>().ok()).filter(|s| *s > 0.0)) else { return };
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.is_some_and(|t| t.elapsed().as_secs_f32() < every) {
        return;
    }
    *last = Some(std::time::Instant::now());
    let per_effect = b.batches.values().filter(|x| !x.mat.is_empty()).count();
    let idle = b.batches.values().filter(|x| !x.mat.is_empty() && x.idle >= IDLE_DROP_FRAMES).count();
    let entities = b.batches.values().map(|x| usize::from(x.entity.is_some()) + usize::from(x.pull.is_some())).sum::<usize>();
    let pull_mb = b.batches.values().filter_map(|x| x.pull.as_ref()).map(|p| p.bytes).sum::<usize>() as f32 / 1048576.0;
    let groups = b.inst.values().flatten().count();
    let chunks = b.inst.values().flatten().map(|g| g.chunks.len()).sum::<usize>();
    info!(
        "spellvfx mem: batches {} ({per_effect} per effect, {idle} idle past {IDLE_DROP_FRAMES} frames), {entities} batch entities, pull buffers {pull_mb:.1} MiB | inst keys {} ({groups} groups, {chunks} chunks) | templates {} | preps {}",
        b.batches.len(),
        b.inst.len(),
        b.templates.len(),
        b.preps.len()
    );
}

/// Each renderer's rank in its system's draw order (UE 4.27: renderers sorted by `SortOrderHint`,
/// stable over emitter then renderer order).
fn renderer_ranks(fx: &Effect) -> HashMap<(usize, usize), u32> {
    renderer_order(fx.sys.compiled.emitters.iter().enumerate().flat_map(|(em, ce)| ce.emitter.renderers.iter().enumerate().map(move |(ri, r)| ((em, ri), r.props.i32("SortOrderHint").unwrap_or(0)))))
}

/// [`renderer_ranks`] over ((emitter, renderer), hint) in system order.
fn renderer_order(items: impl Iterator<Item = ((usize, usize), i32)>) -> HashMap<(usize, usize), u32> {
    let mut v: Vec<((usize, usize), i32)> = items.collect();
    v.sort_by_key(|(k, h)| (*h, *k));
    v.into_iter().enumerate().map(|(i, (k, _))| (k, i as u32)).collect()
}

/// The batch a renderer draws into: per material, or per (material, effect) with the effect's
/// sort point and the renderer's rank ([`system_order`]; a material shared by two renderers of one
/// system draws at the lower rank).
fn batch_for(batches: &mut HashMap<String, Batch>, mk: String, sys: Option<(Entity, Vec3, u32)>) -> &mut Batch {
    match sys {
        None => batches.entry(mk).or_default(),
        Some((e, origin, rank)) => {
            let b = batches.entry(format!("{mk}#{}", e.to_bits())).or_default();
            if b.mat.is_empty() {
                b.mat = mk;
            }
            b.sort_at = Some((origin, b.sort_at.map_or(rank, |(_, k)| k.min(rank))));
            b
        }
    }
}

/// `OPENHL_SPELLMAT_RADIAL_LEGACY=1` ([`flag::RADIAL_LEGACY`]).
pub fn radial_legacy() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_SPELLMAT_RADIAL_LEGACY").is_ok_and(|v| v.trim() == "1"))
}

/// `OPENHL_SPELLMAT_MAIN_ATLAS=0`: VFX_MM_Main ignores *UseFlipbookAtlas* (draws the whole atlas
/// as one image, as before 2026-10-28; the Protego impact blast).
pub fn main_atlas() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_SPELLMAT_MAIN_ATLAS").is_ok_and(|v| v.trim() == "0"))
}

/// `OPENHL_SPELLVFX_FLARE_OCCLUSION=0`: sprites of emitters that query HL's
/// `NiagaraDataInterfaceOcclusion` draw at full strength through walls (as before 2026-10-28; the
/// runtime returns "visible" for that data interface). Default: they fade by the fraction of five
/// rays (the test point and four points on a 25 cm circle round it, UE's
/// `QueryOcclusionFactorCircle`) the static world does not block. Needs
/// `OPENHL_SPELLMAT_FLARE_OCCLUSION` (the scene-depth ray source) on, its default.
pub fn flare_occlusion_di() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_SPELLVFX_FLARE_OCCLUSION").is_ok_and(|v| v.trim() == "0" || v.trim().eq_ignore_ascii_case("off")))
}

/// Does any of this emitter's scripts bind HL's occlusion data interface ([`flare_occlusion_di`])?
fn flare_occl_di(e: &hlassets::niagara::asset::Emitter) -> bool {
    flare_occlusion_di()
        && [&e.spawn, &e.update, &e.gpu_script].into_iter().flatten().chain(e.event_handlers.iter().filter_map(|h| h.script.as_ref())).any(|s| {
            s.params.data_interfaces.iter().any(|d| matches!(&**d, hlassets::niagara::asset::DataInterface::Other(c) if c.contains("Occlusion")))
        })
}

/// Per-frame cache of occlusion-test visibilities (world point → 0..1).
#[derive(Default)]
struct FlareVis(std::cell::RefCell<Vec<([u32; 3], f32)>>);

impl FlareVis {
    /// The fraction of five camera rays (centre + a 25 cm circle) that reach `at` unblocked.
    fn at(&self, sd: &ports::SceneDepth, at: Vec3) -> f32 {
        let key = [at.x.to_bits(), at.y.to_bits(), at.z.to_bits()];
        if let Some(k) = self.0.borrow().iter().find(|c| c.0 == key).map(|c| c.1) {
            return k;
        }
        let v = &sd.view;
        let mut seen = 0.0;
        for (a, b) in [(0.0, 0.0), (1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0)] {
            let q = at + (v.right * a + v.up * b) * 0.25;
            let d = q - v.cam_pos;
            let len = d.length();
            if len < 1e-3 {
                seen += 1.0;
                continue;
            }
            // Blocked when the world is hit more than 5 cm before the point.
            if (sd.cast)(v.cam_pos, d / len, (len - 0.05).max(0.0)).is_none() {
                seen += 1.0;
            }
        }
        let k = seen / 5.0;
        self.0.borrow_mut().push((key, k));
        k
    }
}

/// One ribbon `UVnSettings` (UE 4.27 `FNiagaraRibbonUVSettings`).
struct RibbonUv {
    mode: String,
    tiling: f32,
    scale: [f32; 2],
    offset: [f32; 2],
    /// `LeadingEdgeMode` / `TrailingEdgeMode` = SmoothTransition (UE default Locked).
    lead_smooth: bool,
    trail_smooth: bool,
}

impl RibbonUv {
    fn read(r: &Renderer, name: &str) -> Self {
        let s = r.props.strukt(name);
        let v2 = |k: &str, d: [f32; 2]| match s.and_then(|u| u.get(k)) {
            Some(hlassets::props::Value::Vector2D(v)) => *v,
            _ => d,
        };
        let ue = ribbon_ue();
        let smooth = |k: &str| ue && s.and_then(|u| u.name(k)).is_some_and(|m| m.ends_with("SmoothTransition"));
        RibbonUv {
            // Tagged properties are only cooked when they differ from the default: HL cooks
            // `ScaledUniformly` explicitly on 58 of its 125 spell ribbons, so it is not the default.
            mode: s
                .and_then(|u| u.name("DistributionMode"))
                .map(|m| m.rsplit("::").next().unwrap_or(m).to_owned())
                .unwrap_or_else(|| if ue { "ScaledUsingRibbonSegmentLength" } else { "ScaledUniformly" }.into()),
            tiling: s.and_then(|u| u.f32("TilingLength")).unwrap_or(100.0).max(1.0),
            scale: v2("Scale", [1.0, 1.0]),
            offset: v2("Offset", [0.0, 0.0]),
            lead_smooth: smooth("LeadingEdgeMode"),
            trail_smooth: smooth("TrailingEdgeMode"),
        }
    }
    /// UE 4.27 `CalculateUVScaleAndOffsets`: this ribbon's U scale and offset (the settings' Scale /
    /// Offset folded in). `ages` = NormalizedAge of the first two and the last two particles (head =
    /// youngest first), `d1` the distance (cm) to the second particle, `d_tail` the last segment's
    /// length, `segments` = particles - 1.
    fn fit(&self, ages: [f32; 4], d1: f32, d_tail: f32, total: f32, segments: f32) -> (f32, f32) {
        let lead = if self.lead_smooth {
            let step = ages[1] - ages[0];
            let off = if ages[0] < step { step - ages[0] } else { 0.0 };
            if step > 0.0 { off / step } else { 0.0 }
        } else {
            0.0
        };
        let trail = if self.trail_smooth {
            let step = ages[3] - ages[2];
            let off = if 1.0 - ages[3] < step { step - (1.0 - ages[3]) } else { 0.0 };
            if step > 0.0 { off / step } else { 0.0 }
        } else {
            0.0
        };
        let (s, o) = match self.mode.as_str() {
            "ScaledUniformly" => {
                let avail = segments - (lead + trail);
                let s = if avail > 1e-3 { segments / avail } else { 1.0 };
                (s, -(lead / segments.max(1.0)) * s)
            }
            "TiledOverRibbonLength" => (1.0, -(d1 * lead) / self.tiling),
            "TiledFromStartOverRibbonLength" => (1.0, 0.0),
            _ => {
                let (lo, to) = (d1 * lead, d_tail * trail);
                let avail = total - (lo + to);
                let s = if avail > 1e-3 { total / avail } else { 1.0 };
                (s, -(lo / total.max(1e-3)) * s)
            }
        };
        (s * self.scale[0], o * self.scale[0] + self.offset[0])
    }
    /// U with a [`RibbonUv::fit`] (UE: `UV0ForSegment x UV0Scale + UV0Offset`).
    fn u_fit(&self, k: f32, last: f32, dist: f32, total: f32, from_start: Option<f32>, fit: (f32, f32)) -> f32 {
        if !ribbon_ue() {
            return self.u(k, last, dist, total, from_start);
        }
        let raw = match self.mode.as_str() {
            "ScaledUniformly" => k / last.max(1.0),
            "TiledOverRibbonLength" => dist / self.tiling,
            "TiledFromStartOverRibbonLength" => from_start.unwrap_or(dist) / self.tiling,
            _ => dist / total.max(1e-3),
        };
        raw * fit.0 + fit.1
    }
    /// U along the ribbon (before scale / offset), as `GetNiagaraParticleTextureCoords`:
    /// `k` = interpolated particle index from the start, `dist` = distance along the ribbon
    /// (cm), `total` = its length (cm), `from_start` = `RibbonUVDistance` (cm) when written.
    fn u(&self, k: f32, last: f32, dist: f32, total: f32, from_start: Option<f32>) -> f32 {
        let u = match self.mode.as_str() {
            "ScaledUsingRibbonSegmentLength" => dist / total.max(1e-3),
            "TiledOverRibbonLength" => dist / self.tiling,
            "TiledFromStartOverRibbonLength" => from_start.unwrap_or(dist) / self.tiling,
            // ScaledUniformly: by particle index, not by distance.
            _ => k / last.max(1.0),
        };
        u * self.scale[0] + self.offset[0]
    }
}

/// UE's `CubicInterp` (Hermite) with tangents scaled by the segment length.
fn hermite(p0: Vec3, t0: Vec3, p1: Vec3, t1: Vec3, a: f32) -> Vec3 {
    let (a2, a3) = (a * a, a * a * a);
    p0 * (2.0 * a3 - 3.0 * a2 + 1.0) + t0 * (a3 - 2.0 * a2 + a) + p1 * (-2.0 * a3 + 3.0 * a2) + t1 * (a3 - a2)
}

/// HL ribbon renderer → strips / tubes / crossed planes, as UE 4.27's
/// `NiagaraRibbonVertexFactory` builds them: particles grouped by `RibbonID`, ordered by
/// `RibbonLinkOrder` (else oldest first), cubic-interpolated between particles (tessellation:
/// `TessellationMode` / `TessellationFactor` / `TessellationAngle` / `CurveTension`), width
/// `RibbonWidth` (default 1 cm), facing `Screen` / `Custom` (`RibbonFacing`) /
/// `CustomSideVector`, `RibbonTwist`, and the `UV0Settings` distribution modes. Returns segments
/// added.
fn ribbons(batch: &mut Batch, c: &Cols, r: &Renderer, local: bool, cam_pos: Vec3, pick: Option<[u8; 4]>, thicken: Option<[f32; 3]>, dd: [[f32; 4]; 4]) -> usize {
    let dynb = DynB::new(c, r, pick, dd);
    let n = c.n;
    let pos = c.f(&r.binding("Position"));
    let col = c.f(&r.binding("Color"));
    let width = c.f(&r.binding("RibbonWidth"));
    let age = c.f("Age");
    let norm_age = c.f(&r.binding("NormalizedAge"));
    let link = c.f(&r.binding("RibbonLinkOrder"));
    let dynp = c.f(&r.binding("DynamicMaterial"));
    let facing_c = c.f(&r.binding("RibbonFacing"));
    let twist_c = c.f(&r.binding("RibbonTwist"));
    let uvdist_c = c.f(&r.binding("RibbonUVDistance"));
    let id = c.i(&r.binding("RibbonId")).or_else(|| c.i("RibbonID"));
    let mrand = c.f(&r.binding("MaterialRandom"));
    let vis = vis_filter(c, r).filter(|_| vistag_all());
    let ue = ribbon_ue();
    let shape = r.enum_prop("Shape");
    let tube = shape == "Tube";
    let multi = shape == "MultiPlane";
    let subdiv = r.props.i32("TubeSubdivisions").unwrap_or(3).clamp(2, 16) as usize;
    let planes = r.props.i32("MultiPlaneCount").unwrap_or(2).clamp(1, 16) as usize;
    let facing_mode = r.enum_prop("FacingMode");
    let custom_side = facing_mode == "CustomSideVector";
    let custom_facing = facing_mode == "Custom" || custom_side;
    let uv0 = RibbonUv::read(r, "UV0Settings");
    // UE's ribbon TexCoord[1] (`UV1Settings`), carried in the `sub` plane's xy (sprites keep their
    // sub-image B there; ribbons never blend sub-images). `OPENHL_SPELLMAT=legacy`: not built.
    let uv1 = (!masters::legacy()).then(|| RibbonUv::read(r, "UV1Settings"));
    let tess_mode = r.enum_prop("TessellationMode");
    let tess_max = match tess_mode.as_str() {
        "Disabled" => 1,
        _ => r.props.i32("TessellationFactor").unwrap_or(16).clamp(1, 16) as usize,
    };
    let tess_const = tess_mode == "Custom" && r.props.bool("bUseConstantFactor").unwrap_or(false);
    let tess_angle = r.props.f32("TessellationAngle").unwrap_or(15.0).max(1.0);
    let tension = r.props.f32("CurveTension").unwrap_or(0.0).clamp(0.0, 0.99);
    // UE's `cross` on vectors mapped into Bevy space (the axis swap mirrors, so the sign flips).
    let ue_cross = |a: Vec3, b: Vec3| -a.cross(b);
    // Group by ribbon id, then UE 4.27's order: youngest first (`RibbonLinkOrder` descending, else
    // NormalizedAge ascending), so U = 0 at the head. `OPENHL_SPELLVFX_RIBBON_UE=0`: oldest first.
    let mut order: Vec<usize> = (0..n).filter(|&i| vis.is_none_or(|(t, w)| t[i] == w)).collect();
    let age_key = |i: usize| if norm_age.is_some() { get1(&norm_age, i, 0.0) } else { get1(&age, i, 0.0) };
    order.sort_by(|&a, &b| {
        let ka = id.map_or(0, |v| v[a]);
        let kb = id.map_or(0, |v| v[b]);
        ka.cmp(&kb).then_with(|| match (&link, ue) {
            (Some(l), true) => l[0][b].total_cmp(&l[0][a]),
            (Some(l), false) => l[0][a].total_cmp(&l[0][b]),
            (None, true) => age_key(a).total_cmp(&age_key(b)),
            (None, false) => get1(&age, b, 0.0).total_cmp(&get1(&age, a, 0.0)),
        })
    });
    let mut added = 0;
    let mut start = 0;
    while start < order.len() {
        let rid = id.map_or(0, |v| v[order[start]]);
        let mut end = start;
        while end < order.len() && id.map_or(0, |v| v[order[end]]) == rid {
            end += 1;
        }
        let seg = &order[start..end];
        start = end;
        if seg.len() < 2 {
            continue;
        }
        let pts: Vec<Vec3> = seg.iter().map(|&i| world_pos(c.fx, local, get3(&pos, i, [0.0; 3]))).collect();
        if !pts.iter().all(|p| p.is_finite()) {
            continue;
        }
        let m = pts.len();
        // Cumulative distance (cm) and unit tangents (central differences, one-sided at the ends).
        let mut dist = vec![0f32; m];
        for k in 1..m {
            dist[k] = dist[k - 1] + pts[k].distance(pts[k - 1]) * 100.0;
        }
        let total = dist[m - 1].max(1e-3);
        let tan: Vec<Vec3> = (0..m)
            .map(|k| {
                let (a, b) = (pts[k.saturating_sub(1)], pts[(k + 1).min(m - 1)]);
                (b - a).normalize_or(Vec3::X)
            })
            .collect();
        let last = (m - 1) as f32;
        let ages = [get1(&norm_age, seg[0], 0.0), get1(&norm_age, seg[1], 0.0), get1(&norm_age, seg[m - 2], 0.0), get1(&norm_age, seg[m - 1], 0.0)];
        let (d1, d_tail) = (dist[1], dist[m - 1] - dist[m - 2]);
        let fit0 = uv0.fit(ages, d1, d_tail, total, last);
        let fit1 = uv1.as_ref().map(|s| s.fit(ages, d1, d_tail, total, last));
        // Interpolated samples along the ribbon: (position, direction, particle a, particle b, t, k).
        let mut samples: Vec<(Vec3, Vec3, usize, usize, f32, f32)> = Vec::with_capacity(m * 2);
        for k in 0..m - 1 {
            let (p0, p1) = (pts[k], pts[k + 1]);
            let len = p0.distance(p1);
            let steps = if tess_max <= 1 {
                1
            } else if tess_const {
                tess_max
            } else {
                let ang = tan[k].dot(tan[k + 1]).clamp(-1.0, 1.0).acos().to_degrees();
                ((ang / tess_angle).ceil() as usize).clamp(1, tess_max)
            };
            let (t0, t1) = (tan[k] * len * (1.0 - tension), tan[k + 1] * len * (1.0 - tension));
            for s in 0..steps {
                let a = s as f32 / steps as f32;
                let p = if steps == 1 || len < 1e-5 { p0 } else { hermite(p0, t0, p1, t1, a) };
                samples.push((p, tan[k].lerp(tan[k + 1], a).normalize_or(tan[k]), seg[k], seg[k + 1], a, k as f32 + a));
            }
        }
        samples.push((pts[m - 1], tan[m - 1], seg[m - 1], seg[m - 1], 0.0, last));
        let mut prev_ring: Option<Vec<u32>> = None;
        for &(p, dir, ia, ib, t, kf) in &samples {
            let lerp1 = |c: &Option<Vec<&[f32]>>, d: f32| get1(c, ia, d) + (get1(c, ib, d) - get1(c, ia, d)) * t;
            let lerp4 = |c: &Option<Vec<&[f32]>>, d: [f32; 4]| {
                let (x, y) = (get4(c, ia, d), get4(c, ib, d));
                [x[0] + (y[0] - x[0]) * t, x[1] + (y[1] - x[1]) * t, x[2] + (y[2] - x[2]) * t, x[3] + (y[3] - x[3]) * t]
            };
            // Distance along the ribbon at this sample (linear between the particles, as UE).
            let k0 = kf.floor().min(last) as usize;
            let d = dist[k0] + (dist[(k0 + 1).min(m - 1)] - dist[k0]) * (kf - k0 as f32);
            let w = lerp1(&width, 1.0) * 0.01;
            let cl = lerp4(&col, [1.0, 1.0, 1.0, 1.0]);
            let dp = lerp4(&dynp, dd[0]);
            let db = dynb.lerp(ia, ib, t);
            let ring_start = batch.sub.len();
            let rnd = if mat_random_ue() { lerp1(&mrand, 0.0) } else { (rid as f32 * 0.618_034).fract() };
            let a = [lerp1(&norm_age, 0.0), rnd];
            let from_start = uvdist_c.as_ref().map(|_| lerp1(&uvdist_c, 0.0));
            let u = uv0.u_fit(kf, last, d, total, from_start, fit0);
            let u1 = uv1.as_ref().map(|s| (s.u_fit(kf, last, d, total, from_start, fit1.unwrap_or((1.0, 0.0))), s.scale[1], s.offset[1]));
            // SplineThicken (VFX_MM_SplineThicken_Pan): the width it adds across the ribbon (m).
            let thick = thicken.map_or(0.0, |t| ports::thicken_width(t, cl[1], dp[2]) * 0.01);
            let to_cam = (cam_pos - p).normalize_or(Vec3::Y);
            let mut face = if custom_facing && facing_c.is_some() {
                let v = get3(&facing_c, ia, [0.0, 0.0, 1.0]);
                let w2 = get3(&facing_c, ib, [0.0, 0.0, 1.0]);
                world_dir(c.fx, local, [v[0] + (w2[0] - v[0]) * t, v[1] + (w2[1] - v[1]) * t, v[2] + (w2[2] - v[2]) * t]).normalize_or(to_cam)
            } else {
                to_cam
            };
            let mut right = ue_cross(face, dir).normalize_or(Vec3::Y);
            if custom_side {
                let tmp = right;
                right = -face;
                face = tmp;
            }
            if twist_c.is_some() {
                let (s, co) = lerp1(&twist_c, 0.0).sin_cos();
                let r0 = right;
                right = r0 * co + face * s;
                face = -r0 * s + face * co;
            }
            let geo_up = ue_cross(dir, right).normalize_or(face);
            let mut ring = vec![];
            if tube {
                for s in 0..=subdiv {
                    let ang = s as f32 / subdiv as f32 * std::f32::consts::TAU;
                    let nrm = right * ang.cos() + geo_up * ang.sin();
                    ring.push(batch.vert(p + nrm * w * 0.5, [u, s as f32 / subdiv as f32 * uv0.scale[1] + uv0.offset[1]], a, cl, dp, nrm, db));
                }
            } else if multi {
                // Crossed planes about the ribbon's axis, each its own strip (V 0 → 1 across).
                for q in 0..planes {
                    let ang = q as f32 / planes as f32 * std::f32::consts::PI;
                    let side = right * ang.cos() + geo_up * ang.sin();
                    let nrm = ue_cross(side, dir).normalize_or(face);
                    ring.push(batch.vert(p - side * w * 0.5, [u, uv0.offset[1]], a, cl, dp, nrm, db));
                    ring.push(batch.vert(p + side * w * 0.5, [u, uv0.scale[1] + uv0.offset[1]], a, cl, dp, nrm, db));
                }
            } else {
                // SplineThicken's offset: (V - 0.5) x width along cross(tangent, camera vector).
                let across = ue_cross(dir, to_cam).normalize_or(right) * thick * 0.5;
                let across = if across.dot(right) < 0.0 { -across } else { across };
                ring.push(batch.vert(p - right * w * 0.5 - across, [u, uv0.offset[1]], a, cl, dp, face, db));
                ring.push(batch.vert(p + right * w * 0.5 + across, [u, uv0.scale[1] + uv0.offset[1]], a, cl, dp, face, db));
            }
            if let Some((u1, sc, off)) = u1 {
                // V across the ribbon in the vertices' order: 0 then the scale (flat / multi-plane),
                // around the ring (tube).
                let n = batch.sub.len() - ring_start;
                for (k, sub) in batch.sub[ring_start..].iter_mut().enumerate() {
                    let v = if tube { k as f32 / subdiv as f32 } else { (k % 2) as f32 };
                    let _ = n;
                    *sub = [u1, v * sc + off, 0.0, 1.0];
                }
            }
            if let Some(prev) = &prev_ring {
                let pairs: Vec<(usize, usize)> = if multi { (0..planes).map(|q| (2 * q, 2 * q + 1)).collect() } else { (0..ring.len() - 1).map(|s| (s, s + 1)).collect() };
                for (s0, s1) in pairs {
                    let (a0, a1, b0, b1) = (prev[s0], prev[s1], ring[s0], ring[s1]);
                    batch.idx.extend([a0, b0, b1, a0, b1, a1]);
                }
                added += 1;
            }
            prev_ring = Some(ring);
        }
    }
    added
}

/// HL mesh renderer → per-particle transformed copies of one mesh section.
/// Particles farther than this (m) from the camera use the renderer's low-res mesh when it lists one.
const LOW_RES_M: f32 = 8.0;

/// One material section of a mesh, reduced to the vertices it uses.
struct MeshPrep<'a> {
    md: &'a MeshData,
    used: Arc<[u32]>,
    lidx: Arc<[u32]>,
    radius: f32,
}

/// Perf-2 (allocator churn): the CPU mesh-particle path (sections too heavy to instance, >50k
/// vertices) rebuilt its section reduction every frame for every emitter: a remap table the size of
/// the mesh plus the index list, ~100+ MiB/s in fights. Kept per (mesh, section) while the mesh
/// lives. `OPENHL_SPELLVFX_PREP_CACHE=0` = rebuilt per frame (before).
type PrepCache = HashMap<(usize, u32, u32), (std::sync::Weak<MeshData>, Arc<[u32]>, Arc<[u32]>, f32)>;

fn prep_cache_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_SPELLVFX_PREP_CACHE").map_or(true, |v| v.trim() != "0"))
}

impl<'a> MeshPrep<'a> {
    /// [`Self::new`] through `cache` (see [`PrepCache`]).
    fn cached(cache: &mut PrepCache, md: &'a Arc<MeshData>, first: u32, count: u32) -> Self {
        if !prep_cache_enabled() {
            return Self::new(md, first, count);
        }
        let key = (Arc::as_ptr(md) as usize, first, count);
        if let Some((w, used, lidx, radius)) = cache.get(&key)
            && w.upgrade().is_some_and(|m| Arc::ptr_eq(&m, md))
        {
            return MeshPrep { md, used: used.clone(), lidx: lidx.clone(), radius: *radius };
        }
        let p = Self::new(md, first, count);
        if cache.len() >= 1024 {
            cache.retain(|_, v| v.0.strong_count() > 0);
        }
        cache.insert(key, (Arc::downgrade(md), p.used.clone(), p.lidx.clone(), p.radius));
        p
    }

    fn new(md: &'a MeshData, first: u32, count: u32) -> Self {
        let idx = &md.indices[(first as usize).min(md.indices.len())..(first + count).min(md.indices.len() as u32) as usize];
        let mut remap = vec![u32::MAX; md.positions.len()];
        let mut used: Vec<u32> = Vec::new();
        let mut lidx: Vec<u32> = Vec::with_capacity(idx.len());
        let mut radius = 0.0f32;
        for &i in idx {
            let Some(slot) = remap.get_mut(i as usize) else { continue };
            if *slot == u32::MAX {
                *slot = used.len() as u32;
                used.push(i);
                radius = radius.max(Vec3::from(md.positions[i as usize]).length());
            }
            lidx.push(*slot);
        }
        Self { md, used: used.into(), lidx: lidx.into(), radius }
    }
}

/// HL mesh renderers' `FacingMode` (UE 4.27 `NiagaraMeshVertexFactory::GetFacingMatrix`), in UE
/// (simulation) space: the matrix whose columns are the facing X / Y / Z axes, applied after the
/// particle's own `MeshOrientation`. Before this every mesh particle ignored it: HL's 9 velocity-
/// facing and 5 camera-facing spell meshes (Depulso's blur cone, wisps, shock fans) kept their
/// spawn orientation.
struct MeshFacing {
    /// 0 Default (none), 1 Velocity, 2 CameraPosition, 3 CameraPlane.
    mode: u8,
    /// `bLockedAxisEnable`: `LockedAxis` in simulation space (UE `GetFacingMatrix`).
    locked: Option<Vec3>,
    cam: Vec3,
    fwd: Vec3,
    up: Vec3,
    /// World → simulation space (the owner's inverse rotation for local-space emitters).
    to_sim: Quat,
    owner: (Quat, Vec3, Vec3),
    local: bool,
}

/// `OPENHL_SPELLVFX_MESH_LOCKED=0`: mesh renderers ignore `bLockedAxisEnable` (as before
/// 2026-10-28). Default: UE 4.27's locked-axis facing (Protego AOE shockwaves, Imperio's rings).
pub fn mesh_locked_axis() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_SPELLVFX_MESH_LOCKED").is_ok_and(|v| v.trim() == "0" || v.trim().eq_ignore_ascii_case("off")))
}

/// A particle's `MeshOrientation`, normalised as the shader does (identity when degenerate).
fn quat_of(q: [f32; 4]) -> Quat {
    let v = Vec4::from(q);
    if v.length_squared() > 1e-12 { Quat::from_vec4(v.normalize()) } else { Quat::IDENTITY }
}

/// Bevy direction → UE direction (swap Y / Z).
fn dir_ue(v: Vec3) -> Vec3 {
    Vec3::new(v.x, v.z, v.y)
}

impl MeshFacing {
    fn new(r: &Renderer, c: &Cols, local: bool, fr: &Frustum) -> Self {
        let mode = match r.enum_prop("FacingMode").as_str() {
            "Velocity" => 1,
            "CameraPosition" => 2,
            "CameraPlane" => 3,
            _ => 0,
        };
        let o = &c.fx.view.owner;
        let oq = Quat::from_xyzw(o.rotation[0], o.rotation[1], o.rotation[2], o.rotation[3]);
        // UE 4.27 `ENiagaraMeshLockedAxisSpace` (default Simulation: no transform); World on a
        // local-space emitter → into the owner's frame; Local on a world-space one → out of it.
        let locked = (mesh_locked_axis() && r.props.bool("bLockedAxisEnable") == Some(true)).then(|| {
            let a = Vec3::from(r.props.vector("LockedAxis").unwrap_or([0.0, 0.0, 1.0]));
            let space = r.enum_prop("LockedAxisSpace");
            let a = match (space.as_str(), local) {
                ("World", true) => oq.inverse() * a,
                ("Local", false) => oq * a,
                _ => a,
            };
            a.normalize_or(Vec3::Z)
        });
        MeshFacing { mode, locked, cam: Vec3::from(super::to_ue(fr.pos)), fwd: dir_ue(fr.fwd), up: dir_ue(fr.up), to_sim: if local { oq.inverse() } else { Quat::IDENTITY }, owner: (oq, Vec3::from(o.scale), Vec3::from(o.position)), local }
    }

    fn matrix(&self, p_sim: Vec3, vel_sim: Vec3) -> Option<Mat3> {
        let facing = match self.mode {
            1 => {
                if vel_sim.length_squared() > 0.0 {
                    vel_sim.normalize()
                } else {
                    self.to_sim * Vec3::Z
                }
            }
            2 => {
                let wp = if self.local { self.owner.0 * (p_sim * self.owner.1) + self.owner.2 } else { p_sim };
                self.to_sim * (self.cam - wp).normalize_or(Vec3::X)
            }
            3 => self.to_sim * -self.fwd,
            _ => return None,
        };
        if let Some(axis) = self.locked {
            // Z locked to the axis, X as close to the facing direction as it can be.
            let f = if facing.dot(axis).abs() > 0.99 { if axis.z.abs() > 0.99 { Vec3::X } else { Vec3::Z } } else { facing };
            let z = axis;
            let y = z.cross(f).normalize_or(Vec3::Y);
            let x = y.cross(z);
            return Some(Mat3::from_cols(x, y, z));
        }
        let refv = if self.mode == 3 {
            self.up
        } else {
            let dz = facing.dot(Vec3::Z);
            if dz.abs() > 0.99 { -dz.signum() * Vec3::X } else { Vec3::Z }
        };
        let refv = self.to_sim * refv;
        let x = facing;
        let y = refv.cross(facing).normalize_or(Vec3::Y);
        let z = x.cross(y);
        Some(Mat3::from_cols(x, y, z))
    }
}

fn mesh_particles(batch: &mut Batch, c: &Cols, r: &Renderer, local: bool, hi: &MeshPrep, lo: Option<&MeshPrep>, fr: &Frustum, pick: Option<[u8; 4]>, dd: [[f32; 4]; 4]) -> usize {
    let dynb = DynB::new(c, r, pick, dd);
    let n = c.n;
    let pos = c.f(&r.binding("Position"));
    let col = c.f(&r.binding("Color"));
    let ori = c.f(&r.binding("MeshOrientation"));
    let scale = c.f(&r.binding("Scale"));
    let dynp = c.f(&r.binding("DynamicMaterial"));
    let age = c.f(&r.binding("NormalizedAge"));
    let vel = c.f(&r.binding("Velocity"));
    let facing = MeshFacing::new(r, c, local, fr);
    let mrand = c.f(&r.binding("MaterialRandom"));
    let vis = vis_filter(c, r).filter(|_| vistag_all());
    let o = &c.fx.view.owner;
    let (oq, osc, opos) = (Quat::from_xyzw(o.rotation[0], o.rotation[1], o.rotation[2], o.rotation[3]), Vec3::from(o.scale), Vec3::from(o.position));
    let mut added = 0;
    for i in 0..n {
        if vis.is_some_and(|(t, w)| t[i] != w) {
            continue;
        }
        let p = get3(&pos, i, [0.0; 3]);
        let q = get4(&ori, i, [0.0, 0.0, 0.0, 1.0]);
        let s = get3(&scale, i, [1.0, 1.0, 1.0]);
        let cl = get4(&col, i, [1.0, 1.0, 1.0, 1.0]);
        let d = get4(&dynp, i, dd[0]);
        if !p.iter().chain(&q).chain(&s).chain(&cl).all(|x| x.is_finite()) {
            continue;
        }
        let pv = Vec3::from(p);
        let centre = if local { from_ue((oq * (pv * osc) + opos).to_array()) } else { from_ue(p) };
        // Off-screen / beyond the draw distance: no vertices at all (HL's significance culling).
        let prep = match lo {
            Some(l) if centre.distance_squared(fr.pos) > LOW_RES_M * LOW_RES_M => l,
            _ => hi,
        };
        if !fr.sees(centre, prep.radius * s[0].abs().max(s[1].abs()).max(s[2].abs()) * 0.01 * if local { osc.max_element() } else { 1.0 }) {
            continue;
        }
        let md = prep.md;
        let qq = quat_of(q);
        let rot = facing.matrix(pv, Vec3::from(get3(&vel, i, [0.0; 3]))).map_or(Mat3::from_quat(qq), |f| f * Mat3::from_quat(qq));
        let sv = Vec3::from(s);
        let db = dynb.at(i);
        let a = [get1(&age, i, 0.0), particle_random(&mrand, i, (i as f32 * 0.618_034).fract())];
        let base = batch.pos.len() as u32;
        for &vi in prep.used.iter() {
            let k = vi as usize;
            let lv = rot * (Vec3::from(md.positions[k]) * sv) + pv;
            let wp = if local { from_ue((oq * (lv * osc) + opos).to_array()) } else { from_ue(lv.to_array()) };
            let nn = Vec3::from(md.normals.get(k).copied().unwrap_or([0.0, 0.0, 1.0]));
            let rn = rot * nn;
            let rn = if local { oq * rn } else { rn };
            let wn = Vec3::new(rn.x, rn.z, rn.y).normalize_or(Vec3::Y);
            batch.vert(wp, md.uvs.get(k).copied().unwrap_or([0.0, 0.0]), a, cl, d, wn, db);
            // UE's VertexColor on a mesh particle is the mesh's own colour (white without one), as
            // the instanced path reads it; `OPENHL_SPELLMAT=legacy` keeps the particle colour.
            if !masters::legacy()
                && let Some(v) = batch.vcol.last_mut()
            {
                *v = md.colors.as_ref().and_then(|c| c.get(k).copied()).unwrap_or([1.0; 4]);
                // TexCoord[1] in `sub.xy` (the mesh's second UV set, else its first).
                if let (Some(u1), Some(s)) = (md.uvs1.as_ref().and_then(|u| u.get(k)), batch.sub.last_mut()) {
                    s[0] = u1[0];
                    s[1] = u1[1];
                }
                // TexCoord[2] in `sub.zw` (sub.w is only the lens flares' CPU opacity, on sprites).
                if let (Some(u2), Some(s)) = (md.uvs2.as_ref().and_then(|u| u.get(k)), batch.sub.last_mut()) {
                    s[2] = u2[0];
                    s[3] = u2[1];
                }
            }
        }
        batch.idx.extend(prep.lidx.iter().map(|x| base + x));
        added += 1;
    }
    added
}

/// Makes sure the instanced group `key` exists (template mesh built once). `false`: this section is too heavy to
/// template (drawn by the CPU path) or empty.
fn inst_ensure(inst: &mut HashMap<InstKey, Option<InstGroup>>, meshes: &mut Assets<Mesh>, key: &InstKey, md: &MeshData, first: u32, count: u32) -> bool {
    if let Some(g) = inst.get(key) {
        return g.is_some();
    }
    let prep = MeshPrep::new(md, first, count);
    let nv = prep.used.len();
    // Template vertex budget: `cap` copies of the section (at most 256, at least 8; 64k vertices total).
    let group = (nv > 0 && nv <= 50_000).then(|| {
        let cap = (65_536 / nv).clamp(8, vi::CAPACITY as usize);
        let positions: Vec<[f32; 3]> = prep.used.iter().map(|&i| md.positions[i as usize]).collect();
        let normals: Vec<[f32; 3]> = prep.used.iter().map(|&i| md.normals.get(i as usize).copied().unwrap_or([0.0, 0.0, 1.0])).collect();
        let uv0: Vec<[f32; 2]> = prep.used.iter().map(|&i| md.uvs.get(i as usize).copied().unwrap_or([0.0, 0.0])).collect();
        let mut template = vi::template_mesh(&vi::SectionGeometry { positions: &positions, normals: &normals, uv0: &uv0, indices: &prep.lidx }, cap as u32);
        // UE's VertexColor on a mesh particle: the mesh's own colours (white without a stream),
        // repeated per template copy (VFX_INSTANCED location 3).
        let colors: Vec<[f32; 4]> = prep.used.iter().map(|&i| md.colors.as_ref().and_then(|c| c.get(i as usize).copied()).unwrap_or([1.0; 4])).collect();
        template.insert_attribute(Mesh::ATTRIBUTE_COLOR, colors.iter().copied().cycle().take(colors.len() * cap).collect::<Vec<_>>());
        // TexCoord[1] (VFX_INSTANCED location 2, read as `sub.xy`): the mesh's second UV set.
        if let Some(u1) = md.uvs1.as_ref().filter(|_| !masters::legacy()) {
            let uv1: Vec<[f32; 2]> = prep.used.iter().map(|&i| u1.get(i as usize).copied().unwrap_or([0.0, 0.0])).collect();
            template.insert_attribute(Mesh::ATTRIBUTE_UV_1, uv1.iter().copied().cycle().take(uv1.len() * cap).collect::<Vec<_>>());
        }
        // TexCoord[2] (VFX_INSTANCED location 4, read as `sub.zw`).
        if let Some(u2) = md.uvs2.as_ref().filter(|_| !masters::legacy()) {
            let uv2: Vec<[f32; 2]> = prep.used.iter().map(|&i| u2.get(i as usize).copied().unwrap_or([0.0, 0.0])).collect();
            template.insert_attribute(ATTRIBUTE_MESH_UV2, uv2.iter().copied().cycle().take(uv2.len() * cap).collect::<Vec<_>>());
        }
        let template = meshes.add(template);
        InstGroup { mat_key: key.0.clone(), template, cap, radius: prep.radius, instances: vec![], chunks: vec![] }
    });
    let ok = group.is_some();
    inst.insert(key.clone(), group);
    ok
}

/// Mesh particles to instances (a full Bevy-space model matrix per particle). `lo`: the low-res variant's
/// instances and radius, used past [`LOW_RES_M`].
fn mesh_instances(hi: &mut (Vec<VfxInstance>, f32), mut lo: Option<&mut (Vec<VfxInstance>, f32)>, c: &Cols, r: &Renderer, local: bool, fr: &Frustum, pick: Option<[u8; 4]>, dd: [[f32; 4]; 4]) {
    let dynb = DynB::new(c, r, pick, dd);
    let n = c.n;
    let pos = c.f(&r.binding("Position"));
    let col = c.f(&r.binding("Color"));
    let ori = c.f(&r.binding("MeshOrientation"));
    let scale = c.f(&r.binding("Scale"));
    let dynp = c.f(&r.binding("DynamicMaterial"));
    let age = c.f(&r.binding("NormalizedAge"));
    let vel = c.f(&r.binding("Velocity"));
    let facing = MeshFacing::new(r, c, local, fr);
    let o = &c.fx.view.owner;
    let (oq, osc, opos) = (Quat::from_xyzw(o.rotation[0], o.rotation[1], o.rotation[2], o.rotation[3]), Vec3::from(o.scale), Vec3::from(o.position));
    let mrand = c.f(&r.binding("MaterialRandom"));
    let vis = vis_filter(c, r).filter(|_| vistag_all());
    // UE (x, y, z) cm to Bevy (x, z, y) m.
    let swz = Mat3::from_cols(Vec3::new(0.01, 0.0, 0.0), Vec3::new(0.0, 0.0, 0.01), Vec3::new(0.0, 0.01, 0.0));
    for i in 0..n {
        if vis.is_some_and(|(t, w)| t[i] != w) {
            continue;
        }
        let p = get3(&pos, i, [0.0; 3]);
        let q = get4(&ori, i, [0.0, 0.0, 0.0, 1.0]);
        let s = get3(&scale, i, [1.0, 1.0, 1.0]);
        let cl = get4(&col, i, [1.0, 1.0, 1.0, 1.0]);
        let d = get4(&dynp, i, dd[0]);
        if !p.iter().chain(&q).chain(&s).chain(&cl).all(|x| x.is_finite()) {
            continue;
        }
        let pv = Vec3::from(p);
        let (lin_ue, t_ue) = {
            let qm = Mat3::from_quat(quat_of(q));
            let qm = facing.matrix(pv, Vec3::from(get3(&vel, i, [0.0; 3]))).map_or(qm, |f| f * qm);
            let own = qm * Mat3::from_diagonal(Vec3::from(s));
            if local { (Mat3::from_quat(oq) * Mat3::from_diagonal(osc) * own, oq * (pv * osc) + opos) } else { (own, pv) }
        };
        let centre = from_ue(t_ue.to_array());
        let use_lo = lo.is_some() && centre.distance_squared(fr.pos) > LOW_RES_M * LOW_RES_M;
        let radius = if use_lo { lo.as_ref().map_or(hi.1, |l| l.1) } else { hi.1 };
        if !fr.sees(centre, radius * s[0].abs().max(s[1].abs()).max(s[2].abs()) * 0.01 * if local { osc.max_element() } else { 1.0 }) {
            continue;
        }
        let model = Affine3A::from_mat3_translation(swz * lin_ue, swz * t_ue);
        let db = dynb.at(i);
        let inst = VfxInstance::new(model, Vec4::from(cl), Vec4::from(d), Vec2::new(get1(&age, i, 0.0), particle_random(&mrand, i, (i as f32 * 0.618_034).fract()))).with_dynq([db[0], db[1]]);
        if use_lo && let Some(l) = lo.as_mut() {
            l.0.push(inst);
        } else {
            hi.0.push(inst);
        }
    }
}

/// The camera's view volume (generous), for skipping particles that cannot be seen.
pub(super) struct Frustum {
    pos: Vec3,
    fwd: Vec3,
    right: Vec3,
    up: Vec3,
    tan_h: f32,
    tan_v: f32,
    /// Beyond this (m) nothing is drawn (HL's own distance culls are far past it).
    max_dist: f32,
}

impl Frustum {
    fn new(pos: Vec3, fwd: Vec3, right: Vec3, up: Vec3, tan_half_fov: f32, aspect: f32) -> Self {
        // Generous: 1.35x the field of view each way, so reflections and fast turns never see a pop.
        Self { pos, fwd, right, up, tan_h: tan_half_fov * aspect.max(1.0) * 1.35, tan_v: tan_half_fov * 1.35, max_dist: 400.0 }
    }

    /// Could a sphere of `radius` m at `p` be in view?
    pub(super) fn sees(&self, p: Vec3, radius: f32) -> bool {
        let v = p - self.pos;
        let z = v.dot(self.fwd);
        if z < -radius - 0.5 || v.length_squared() > self.max_dist * self.max_dist {
            return false;
        }
        let zr = z.max(0.0) + radius;
        v.dot(self.right).abs() <= zr * self.tan_h + radius && v.dot(self.up).abs() <= zr * self.tan_v + radius
    }
}

/// Frames the warm-up proxies live (render::warmup's own proxy lifetime).
const PREWARM_FRAMES: u32 = 90;

/// One tiny, fully transparent triangle per material, registered as a `render::warmup` proxy
/// (kept in front of the camera, retired by the warm-up system), so every spell pipeline
/// variant compiles at load instead of on the first cast. Retired here too in case the
/// warm-up plugin is off (`OPENHL_PIPELINE_WARMUP=0`).
/// With [`sprite_buffers`], one more proxy per distinct pipeline of [`SpellVfxPullMaterial`] (alpha
/// mode x distortion; the parameters and textures don't key the pipeline): a 3-slot template over
/// a zeroed buffer (index count 0, nothing rasterised).
#[allow(clippy::too_many_arguments)]
fn prewarm(
    mut commands: Commands,
    mut lib: ResMut<GpuLibrary>,
    mut meshes: ResMut<Assets<Mesh>>,
    cams: Query<&GlobalTransform, (With<Camera3d>, With<Camera>)>,
    base_mats: Res<Assets<SpellVfxMaterial>>,
    mut pull_mats: ResMut<Assets<SpellVfxPullMaterial>>,
    mut buffers: ResMut<Assets<ShaderBuffer>>,
) {
    if lib.prewarm_frames == 0 {
        if !lib.prewarm.is_empty() {
            for e in std::mem::take(&mut lib.prewarm) {
                commands.entity(e).try_despawn();
            }
        }
        return;
    }
    lib.prewarm_frames -= 1;
    if !lib.prewarm.is_empty() {
        return;
    }
    let Some(cam) = cams.iter().next() else {
        lib.prewarm_frames += 1;
        return;
    };
    let at = cam.translation() + cam.forward().as_vec3() * 2.0;
    let mut m = Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::default());
    let z = [0.0f32; 4];
    m.insert_attribute(Mesh::ATTRIBUTE_POSITION, vec![[0.0, 0.0, 0.0], [0.001, 0.0, 0.0], [0.0, 0.001, 0.0]]);
    m.insert_attribute(Mesh::ATTRIBUTE_UV_0, vec![[0.0, 0.0]; 3]);
    m.insert_attribute(Mesh::ATTRIBUTE_UV_1, vec![[0.0, 0.0]; 3]);
    m.insert_attribute(Mesh::ATTRIBUTE_COLOR, vec![z; 3]);
    m.insert_attribute(ATTRIBUTE_DYN, vec![z; 3]);
    m.insert_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0, 1.0, 0.0]; 3]);
    m.insert_attribute(ATTRIBUTE_SUB, vec![z; 3]);
    m.insert_attribute(ATTRIBUTE_DYNB, vec![[1.0f32; 4]; 3]);
    m.insert_indices(Indices::U32(vec![0, 1, 2]));
    let mesh = meshes.add(m);
    // One per distinct alpha mode is enough (one pipeline per mode), but materials are cheap.
    let mats: Vec<Handle<SpellVfxMaterial>> = lib.materials.values().map(|m| m.0.clone()).collect();
    if sprite_buffers() {
        let template = meshes.add(pull_template(3));
        let buffer = buffers.add(ShaderBuffer::with_size(16, RenderAssetUsages::RENDER_WORLD));
        let mut seen: Vec<(AlphaMode, bool)> = vec![];
        for mat in &mats {
            let Some(base) = base_mats.get(mat) else { continue };
            let k = (distort_alpha_mode(base.alpha, base.distort), base.distort);
            if seen.contains(&k) {
                continue;
            }
            seen.push(k);
            let pm = pull_mats.add(SpellVfxPullMaterial::from_base(base, buffer.clone()));
            let e = commands.spawn((Name::new("spellvfx pipeline warm-up (buffers)"), Mesh3d(template.clone()), MeshMaterial3d(pm), Transform::from_translation(at), NoFrustumCulling, NotShadowCaster, crate::render::warmup::WarmProxy::external())).id();
            lib.prewarm.push(e);
        }
    }
    for mat in mats {
        let e = commands.spawn((Name::new("spellvfx pipeline warm-up"), Mesh3d(mesh.clone()), MeshMaterial3d(mat), Transform::from_translation(at), NoFrustumCulling, NotShadowCaster, crate::render::warmup::WarmProxy::external())).id();
        lib.prewarm.push(e);
    }
}

#[cfg(test)]
mod particle_light_tests {
    use super::*;
    use crate::world::light_units as lu;

    /// HL's yellow world beacon (`VFX_NE_Waypoint_Beacon_Light_Off`: colour 3.07e7, radius 10 m,
    /// inverse-square) is 3070 cd as UE draws it; RC45 read it as unitless x 10 x adaptation (4 in
    /// the RoR corridor): 1.78 M lm, ~640x over.
    #[test]
    fn beacon_light_is_ue_candela() {
        let mag = 3.065e7;
        let ue = particle_light_lumens(mag, true, 10.0, 1.0, 1.0, 4.0, false);
        assert!((ue - lu::local_lumens(3065.0, "candela", None)).abs() / ue < 1e-3, "{ue}");
        let legacy = particle_light_lumens(mag, true, 10.0, 1.0, 10.0, 4.0, true);
        assert!((legacy / ue - 640.0).abs() < 1.0, "{}", legacy / ue);
    }

    /// Adaptation no longer scales a light (it fed back: a brighter scene raised the adaptation).
    #[test]
    fn ue_light_ignores_adaptation() {
        let a = particle_light_lumens(1e5, true, 5.0, 1.0, 1.0, 1.0 / 2048.0, false);
        let b = particle_light_lumens(1e5, true, 5.0, 1.0, 1.0, 8.0, false);
        assert_eq!(a, b);
        // At night (adaptation 2^-11) the RC45 x 10 setting sat 12.8x under UE's (x 100, judged
        // too bright in run n1 before the bloom-veil fix, was 0.78 of it).
        let night_legacy = particle_light_lumens(1e5, true, 5.0, 1.0, 10.0, 1.0 / 2048.0, true);
        assert!((night_legacy / a - 0.078).abs() < 0.001, "{}", night_legacy / a);
    }

    /// Non-inverse lights follow the placed-light model (brightness B at R/3 x (8/9)^exp).
    #[test]
    fn exponent_light_matches_placed_light_model() {
        let lm = particle_light_lumens(20.0, false, 3.0, 4.0, 1.0, 1.0, false);
        assert_eq!(lm, lu::non_inverse_lumens(20.0, 3.0, 4.0));
        assert!(lm > particle_light_lumens(20.0, true, 3.0, 4.0, 1.0, 1.0, false));
        // The scale multiplies both models.
        assert!((particle_light_lumens(20.0, false, 3.0, 4.0, 2.0, 1.0, false) / lm - 2.0).abs() < 1e-5);
    }
}

#[cfg(test)]
mod frustum_tests {
    use super::*;

    /// Lit view-facing normals reach Cascade emitters only; a Niagara-first material that a
    /// Cascade emitter also draws with gets them, and a later Niagara user does not clear it.
    #[test]
    fn view_face_is_cascade_only() {
        let base = MatInfo { params: VfxParams { exposure: exposure_vec(), ..Default::default() }, textures: Default::default(), alpha: AlphaMode::Blend, hidden: false, cam_scale_max: None, max_screen: None, distort: false, dyn_pick: masters::NO_PICK, flare: None, thicken: None, cam_offset: None, cpu: Default::default(), dyn_default: [masters::DYN_ONE; 4] };
        let want = exposure_vec().z;
        let mut niagara = base.clone();
        view_face_for(&mut niagara, false, true);
        assert_eq!(niagara.params.exposure.z, 0.0, "Niagara keeps the front flip");
        let mut cascade = base.clone();
        view_face_for(&mut cascade, true, true);
        assert_eq!(cascade.params.exposure.z, want, "Cascade faces the viewer");
        view_face_for(&mut niagara, true, false);
        assert_eq!(niagara.params.exposure.z, want, "shared with a Cascade emitter");
        view_face_for(&mut niagara, false, false);
        assert_eq!(niagara.params.exposure.z, want, "a later Niagara user leaves it");
    }

    /// Distortion materials go to Bevy's transmissive phase (a non-blended mode + reading the
    /// transmission texture) with their alpha blend put back on the pipeline; the rest keep
    /// their own mode and blend.
    #[test]
    fn distortion_draws_in_the_transmissive_phase() {
        use bevy::render::render_resource::{ColorTargetState, ColorWrites, FragmentState, TextureFormat};
        let routed = distort_transmissive();
        assert_eq!(distort_alpha_mode(AlphaMode::Blend, false), AlphaMode::Blend);
        assert_eq!(distort_alpha_mode(AlphaMode::Add, false), AlphaMode::Add);
        assert_eq!(distort_alpha_mode(AlphaMode::Blend, true), if routed { AlphaMode::Opaque } else { AlphaMode::Blend });
        let desc = || RenderPipelineDescriptor {
            fragment: Some(FragmentState { targets: vec![Some(ColorTargetState { format: TextureFormat::Rgba16Float, blend: None, write_mask: ColorWrites::ALL })], ..Default::default() }),
            ..Default::default()
        };
        let mut d = desc();
        distort_blend(&mut d, MeshPipelineKey::READS_VIEW_TRANSMISSION_TEXTURE | MeshPipelineKey::BLEND_OPAQUE);
        assert_eq!(d.fragment.unwrap().targets[0].as_ref().unwrap().blend, Some(BlendState::ALPHA_BLENDING));
        let mut d = desc();
        distort_blend(&mut d, MeshPipelineKey::BLEND_OPAQUE);
        assert_eq!(d.fragment.unwrap().targets[0].as_ref().unwrap().blend, None, "not a distortion");
        let mut d = desc();
        distort_blend(&mut d, MeshPipelineKey::READS_VIEW_TRANSMISSION_TEXTURE | MeshPipelineKey::BLEND_ALPHA);
        assert_eq!(d.fragment.unwrap().targets[0].as_ref().unwrap().blend, None, "the transparent phase's own blend is left alone");
    }

    #[test]
    fn frustum_skips_behind_and_far_sides_but_keeps_near_and_ahead() {
        // Camera at the origin looking down -Z (Bevy forward), 60 degree vertical FOV, 16:9.
        let f = Frustum::new(Vec3::ZERO, Vec3::NEG_Z, Vec3::X, Vec3::Y, (30.0f32).to_radians().tan(), 16.0 / 9.0);
        assert!(f.sees(Vec3::new(0.0, 0.0, -10.0), 0.1), "straight ahead");
        assert!(f.sees(Vec3::new(0.0, 0.0, 0.5), 0.1), "just behind the lens (within slack)");
        assert!(!f.sees(Vec3::new(0.0, 0.0, 20.0), 0.1), "well behind");
        assert!(!f.sees(Vec3::new(100.0, 0.0, -10.0), 0.1), "far to the side");
        assert!(f.sees(Vec3::new(100.0, 0.0, -10.0), 200.0), "a big sphere reaching into view");
        assert!(!f.sees(Vec3::new(0.0, 0.0, -1000.0), 0.1), "past the draw distance");
    }

    /// UE's ribbon U distributions: ScaledUniformly by particle index, the length modes by
    /// distance (cm), tiled by `TilingLength`.
    #[test]
    fn ribbon_u_follows_the_distribution_mode() {
        let uv = |mode: &str| RibbonUv { mode: mode.into(), tiling: 200.0, scale: [1.0, 1.0], offset: [0.0, 0.0], lead_smooth: false, trail_smooth: false };
        // Particle 1 of 0..=4, 300 cm along a 1000 cm ribbon.
        assert!((uv("ScaledUniformly").u(1.0, 4.0, 300.0, 1000.0, None) - 0.25).abs() < 1e-6);
        assert!((uv("ScaledUsingRibbonSegmentLength").u(1.0, 4.0, 300.0, 1000.0, None) - 0.3).abs() < 1e-6);
        assert!((uv("TiledOverRibbonLength").u(1.0, 4.0, 300.0, 1000.0, None) - 1.5).abs() < 1e-6);
        assert!((uv("TiledFromStartOverRibbonLength").u(1.0, 4.0, 300.0, 1000.0, Some(500.0)) - 2.5).abs() < 1e-6);
    }

    /// UE 4.27 `CalculateUVScaleAndOffsets`: Locked edges change nothing; a SmoothTransition
    /// leading edge on a just-spawned head (NormalizedAge 0, spacing 0.1) pushes the first segment
    /// out of [0, 1] (U = 0 lands on the second particle) and stretches the rest to fill it.
    #[test]
    fn ribbon_edge_modes_match_ue() {
        let mut uv = RibbonUv { mode: "ScaledUniformly".into(), tiling: 100.0, scale: [1.0, 1.0], offset: [0.0, 0.0], lead_smooth: false, trail_smooth: false };
        assert_eq!(uv.fit([0.0, 0.1, 0.3, 0.4], 50.0, 50.0, 200.0, 4.0), (1.0, 0.0));
        uv.lead_smooth = true;
        let (s, o) = uv.fit([0.0, 0.1, 0.3, 0.4], 50.0, 50.0, 200.0, 4.0);
        assert!((1.0 / 4.0 * s + o).abs() < 1e-6, "U at particle 1 = 0: {s} {o}");
        assert!((s + o - 1.0).abs() < 1e-6, "U at the tail = 1: {s} {o}");
        // Segment-length mode: U = 0 at the second particle (50 cm in), 1 at the tail.
        uv.mode = "ScaledUsingRibbonSegmentLength".into();
        let (s, o) = uv.fit([0.0, 0.1, 0.3, 0.4], 50.0, 50.0, 200.0, 4.0);
        assert!((50.0 / 200.0 * s + o).abs() < 1e-6 && (s + o - 1.0).abs() < 1e-6, "{s} {o}");
        // A head older than the spacing: no offset.
        assert_eq!(uv.fit([0.2, 0.3, 0.5, 0.6], 50.0, 50.0, 200.0, 4.0), (1.0, 0.0));
    }

    /// The occlusion fade: a wall 1 m in front of the camera hides a flare 5 m away; nothing in the
    /// way leaves it whole; a wall covering only the circle's right edge hides 1 of 5 rays.
    #[test]
    fn flare_occlusion_counts_blocked_rays() {
        let view = ports::FlareView { cam_pos: Vec3::ZERO, right: Vec3::X, up: Vec3::Y, fwd: Vec3::NEG_Z, tan_half_fov: 0.5, aspect: 1.0 };
        let wall = |_o: Vec3, _d: Vec3, max: f32| (max > 1.0).then_some(1.0);
        let open = |_o: Vec3, _d: Vec3, _max: f32| None;
        let edge = |_o: Vec3, d: Vec3, max: f32| (d.x > 0.04 && max > 1.0).then_some(1.0);
        let at = Vec3::new(0.0, 0.0, -5.0);
        assert_eq!(FlareVis::default().at(&ports::SceneDepth::new(view, &wall), at), 0.0);
        assert_eq!(FlareVis::default().at(&ports::SceneDepth::new(view, &open), at), 1.0);
        assert!((FlareVis::default().at(&ports::SceneDepth::new(view, &edge), at) - 0.8).abs() < 1e-6);
    }

    /// UE's renderer order inside a system: SortOrderHint first, then emitter / renderer order.
    #[test]
    fn renderers_rank_by_hint_then_system_order() {
        let r = renderer_order([((0, 0), 0), ((0, 1), 500), ((1, 0), 0), ((2, 0), -1)].into_iter());
        assert_eq!(r[&(2, 0)], 0);
        assert_eq!(r[&(0, 0)], 1);
        assert_eq!(r[&(1, 0)], 2);
        assert_eq!(r[&(0, 1)], 3);
    }

    /// Co-located particle lights merge into one with the summed colour; distant or
    /// differently-falling-off ones stay apart.
    #[test]
    fn stacked_impact_lights_merge() {
        let l = |x: f32, c: f32, inv: bool| LightReq { pos: Vec3::new(x, 0.0, 0.0), color: Vec3::splat(c), radius: 4.0, inverse_squared: inv, exponent: 4.0, label: None };
        let out = merge_lights(vec![l(0.0, 100.0, false), l(0.2, 300.0, false), l(0.1, 50.0, true), l(5.0, 10.0, false)]);
        assert_eq!(out.len(), 3);
        assert!((out[0].color.x - 400.0).abs() < 1e-3);
        assert!((out[0].pos.x - 0.15).abs() < 1e-4, "{:?}", out[0].pos);
    }

    /// `draw_effects` writes `GlobalTransform` next to the camera query's reads: its queries must
    /// stay disjoint (a B0001 conflict panics at startup, which no other test runs into).
    #[test]
    fn draw_effects_initialises_in_a_world() {
        let mut app = App::new();
        // draw_effects reads avian's SpatialQuery (MF_LensFlare's occlusion rays).
        app.add_plugins((MinimalPlugins, bevy::asset::AssetPlugin::default(), bevy::transform::TransformPlugin, avian3d::prelude::PhysicsPlugins::default()))
            .init_resource::<GpuLibrary>()
            .init_resource::<Batches>()
            .init_resource::<SpellAdapt>()
            .init_asset::<Mesh>()
            .init_resource::<Assets<SpellVfxMaterial>>()
            .init_resource::<Assets<SpellVfxInstMaterial>>()
            .init_resource::<Assets<SpellVfxPullMaterial>>()
            .init_resource::<Assets<ShaderBuffer>>()
            .init_resource::<PullQueue>()
            .add_systems(Update, (draw_effects, prewarm).chain());
        app.update();
    }

    /// The pull buffer layout `VFX_PULL` reads: header (index count, vertex count), indices, then
    /// one plane per attribute, each `nv` long (a short plane is padded, never shifts the next).
    #[test]
    fn pull_upload_layout_matches_the_shader() {
        let u = PullUpload {
            buffer: AssetId::default(),
            idx: vec![0, 1, 2],
            pos: vec![[1.0, 2.0, 3.0], [4.0, 5.0, 6.0], [7.0, 8.0, 9.0]],
            uv0: vec![[0.5, 0.25]; 3],
            uv1: vec![[0.1, 0.2]; 3],
            col: vec![[1.0, 0.5, 0.25, 0.75]; 3],
            dyn_: vec![[9.0; 4]; 3],
            nrm: vec![[0.0, 0.0, 1.0]; 2],
            sub: vec![[0.3, 0.4, 0.5, 0.0]; 3],
            dynb: vec![[0.6, 0.7, 0.8, 0.9]; 1],
            vcol: vec![[0.2, 0.3, 0.4, 0.5]; 3],
        };
        assert_eq!(u.bytes(), pull_words(3, 3) * 4);
        assert_eq!(pull_words(3, 3), 4 + 3 + 90);
        let mut out = vec![0xAAu8; u.bytes() + 8];
        u.fill(wgpu::WriteOnly::from_mut(out.as_mut_slice()));
        let w = |k: usize| u32::from_ne_bytes(out[k * 4..k * 4 + 4].try_into().unwrap());
        let f = |k: usize| f32::from_bits(w(k));
        assert_eq!((w(0), w(1), w(4), w(6)), (3, 3, 0, 2));
        let (ni, nv) = (3, 3);
        let o_pos = 4 + ni;
        let o_uv0 = o_pos + 3 * nv;
        let o_uv1 = o_uv0 + 2 * nv;
        let o_col = o_uv1 + 2 * nv;
        let o_dyn = o_col + 4 * nv;
        let o_nrm = o_dyn + 4 * nv;
        let o_sub = o_nrm + 3 * nv;
        assert_eq!((f(o_pos + 3 * 2), f(o_pos + 3 * 2 + 2)), (7.0, 9.0));
        assert_eq!(f(o_uv0 + 2 * 1 + 1), 0.25);
        assert_eq!(f(o_uv1 + 2 * 2), 0.1);
        assert_eq!(f(o_col + 4 * 1 + 3), 0.75);
        assert_eq!(f(o_dyn + 4 * 2 + 3), 9.0);
        assert_eq!((f(o_nrm + 3 * 1 + 2), f(o_nrm + 3 * 2 + 1)), (1.0, 1.0), "the short normal plane is padded with +Y");
        assert_eq!((f(o_sub + 4 * 2), f(o_sub + 4 * 2 + 2)), (0.3, 0.5));
        let o_dynb = o_sub + 4 * nv;
        assert_eq!((f(o_dynb + 3), f(o_dynb + 4 * 2)), (0.9, 1.0), "the short second-dynamic plane is padded with 1 (UE's unbound value)");
        let o_vcol = o_dynb + 4 * nv;
        assert_eq!(f(o_vcol + 4 * 2 + 3), 0.5, "the vertex-colour plane follows");
        assert_eq!(o_vcol + 4 * nv, pull_words(ni, nv), "the planes end where the size says");
        assert_eq!(&out[u.bytes()..], &[0xAA; 8], "nothing written past the used bytes");
    }

    /// rc118: a per-effect batch left empty for [`IDLE_DROP_FRAMES`] frames expires (it used to be
    /// kept forever: the rule looked for '#' in the material); drawing resets its count; a shared
    /// material batch never expires.
    #[test]
    fn idle_per_effect_batches_expire() {
        let mut w = World::new();
        let fx = w.spawn_empty().id();
        let mut map: HashMap<String, Batch> = HashMap::new();
        batch_for(&mut map, "/Game/M".into(), Some((fx, Vec3::ZERO, 0)));
        batch_for(&mut map, "/Game/S".into(), None);
        let own = format!("/Game/M#{}", fx.to_bits());
        assert_eq!(map[&own].mat, "/Game/M", "the per-effect batch knows its material");
        for _ in 0..IDLE_DROP_FRAMES - 1 {
            assert!(!idle_expired(map.get_mut(&own).unwrap()));
        }
        // It draws one frame: the count starts over.
        map.get_mut(&own).unwrap().idx.push(0);
        assert!(!idle_expired(map.get_mut(&own).unwrap()));
        map.get_mut(&own).unwrap().clear();
        for _ in 0..IDLE_DROP_FRAMES - 1 {
            assert!(!idle_expired(map.get_mut(&own).unwrap()));
        }
        assert!(idle_expired(map.get_mut(&own).unwrap()), "empty for {IDLE_DROP_FRAMES} frames: dropped");
        let shared = map.get_mut("/Game/S").unwrap();
        assert!((0..IDLE_DROP_FRAMES * 3).all(|_| !idle_expired(shared)), "a shared material batch stays");
    }

    /// Perf-2: a cached section reduction equals a fresh one, is shared on the next frame, and is
    /// rebuilt for a new mesh (never served for a dead one).
    #[test]
    fn mesh_prep_cache_matches_and_reuses() {
        let md = Arc::new(MeshData {
            positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 2.0, 0.0], [5.0, 5.0, 5.0]],
            normals: vec![],
            uvs: vec![],
            sections: vec![(0, 0, 3)],
            indices: vec![2, 1, 0, 3, 3, 3],
            materials: vec![],
            colors: None,
            uvs1: None,
            uvs2: None,
        });
        let mut cache = PrepCache::default();
        let fresh = MeshPrep::new(&md, 0, 3);
        let a = MeshPrep::cached(&mut cache, &md, 0, 3);
        let b = MeshPrep::cached(&mut cache, &md, 0, 3);
        assert_eq!((&*a.used, &*a.lidx), (&*fresh.used, &*fresh.lidx));
        assert_eq!(a.radius, fresh.radius);
        if prep_cache_enabled() {
            assert!(Arc::ptr_eq(&a.used, &b.used), "second frame reuses the reduction");
        }
        assert_eq!(&*a.used, &[2, 1, 0]);
        let other = Arc::new(MeshData { positions: md.positions.clone(), normals: vec![], uvs: vec![], sections: vec![(0, 0, 3)], indices: vec![3, 3, 3], materials: vec![], colors: None, uvs1: None, uvs2: None });
        let c = MeshPrep::cached(&mut cache, &other, 0, 3);
        assert_eq!(&*c.used, &[3]);
    }

    #[test]
    fn pull_capacities_are_powers_of_two_with_floors() {
        assert_eq!(pull_cap(0, PULL_MIN_SLOTS), PULL_MIN_SLOTS);
        assert_eq!(pull_cap(1025, PULL_MIN_SLOTS), 2048);
        assert_eq!(pull_cap(PULL_MIN_BYTES + 4, PULL_MIN_BYTES), 2 * PULL_MIN_BYTES);
        let t = pull_template(5);
        assert_eq!(t.count_vertices(), 5);
        assert!(t.indices().is_none());
    }

    #[test]
    fn hermite_hits_its_end_points() {
        let (p0, p1) = (Vec3::ZERO, Vec3::new(1.0, 2.0, 0.0));
        let (t0, t1) = (Vec3::X, Vec3::Y);
        assert!(hermite(p0, t0, p1, t1, 0.0).distance(p0) < 1e-6);
        assert!(hermite(p0, t0, p1, t1, 1.0).distance(p1) < 1e-6);
    }

    /// UE's `GetFacingMatrix` for velocity facing: the mesh's +X follows the velocity, +Z stays
    /// up-ish (world Z reference).
    #[test]
    fn mesh_velocity_facing_points_x_along_velocity() {
        let f = MeshFacing { mode: 1, locked: None, cam: Vec3::ZERO, fwd: Vec3::X, up: Vec3::Z, to_sim: Quat::IDENTITY, owner: (Quat::IDENTITY, Vec3::ONE, Vec3::ZERO), local: false };
        let m = f.matrix(Vec3::ZERO, Vec3::new(0.0, 300.0, 0.0)).expect("velocity facing");
        assert!((m * Vec3::X).distance(Vec3::Y) < 1e-5, "{m:?}");
        assert!((m * Vec3::Z).dot(Vec3::Z) > 0.99, "{m:?}");
        // Default facing: none.
        let d = MeshFacing { mode: 0, ..f };
        assert!(d.matrix(Vec3::ZERO, Vec3::X).is_none());
        // Locked axis (UE `bLockedAxisEnable`): +Z is the axis, +X the facing projected off it.
        let k = MeshFacing { mode: 1, locked: Some(Vec3::Z), ..f };
        let m = k.matrix(Vec3::ZERO, Vec3::new(0.0, 300.0, 300.0)).expect("locked facing");
        assert!((m * Vec3::Z).distance(Vec3::Z) < 1e-5, "{m:?}");
        assert!((m * Vec3::X).distance(Vec3::Y) < 1e-5, "{m:?}");
    }

    /// Diagnostic (polish v7, Protego Fail shatter): what the Fail system's ray and mist materials
    /// resolve to. Prints only; skipped without an HL install. `--nocapture` to read.
    #[test]
    fn fail_shatter_materials_report() {
        let Ok(install) = hlassets::locate::find_install() else { return };
        let Ok(p) = Provider::for_install(&install) else { return };
        for path in ["/Game/VFX/MasterMaterials/MaterialInstance/VFX_MI_GradientRay_3DNoise", "/Game/VFX/MasterMaterials/Mesh/MaterialInstance/VFX_MI_GraphornDoorMist"] {
            let m = mat_info(&p, path, "mesh");
            println!("{path}: fam {} flags {:#x} blend {} lit {} channel {:?} textures {:?} s0 {:?} s1 {:?} remap {:?}..{:?} fade {:?} alpha {:?} hidden {}", m.params.info.x, m.params.info.y as u32, m.params.info.z, m.params.info.w, m.params.channel, m.textures, m.params.s0, m.params.s1, m.params.remap_min, m.params.remap_max, m.params.fade, m.alpha, m.hidden);
        }
    }

    /// RC45 fix: HL's snowfall material `VFX_MI_LitSnow` (`VFX_MM_LitRain`, UseSubUV) maps to the lit
    /// family with the master's snowflake flipbook (R), its BaseColor 0.85, sun falloff 10 / minimum
    /// opacity 0.672 and the camera depth fade, translucent (the MI's blend override). Before: an untextured VFX_MM_Main quad
    /// (square chips). Skipped without an HL install.
    #[test]
    fn lit_snow_maps_to_the_snowflake_flipbook() {
        let Ok(install) = hlassets::locate::find_install() else { return };
        let Ok(p) = Provider::for_install(&install) else { return };
        let m = mat_info(&p, "/Game/VFX/MasterMaterials/Base_Mat/VFX_MI_LitSnow", "sprite");
        let flags = m.params.info.y as u32;
        assert_eq!(m.params.info.x as u32, family::LIT);
        assert!(flags & flag::LITRAIN != 0 && flags & flag::TEX0 != 0, "flags {flags:#x}");
        assert!(m.textures[0].as_deref().is_some_and(|t| t.to_ascii_lowercase().contains("snowflaketile")), "{:?}", m.textures);
        assert_eq!(m.params.channel, Vec4::new(1.0, 0.0, 0.0, 0.0));
        // VFX_MI_LitSnow's BasePropertyOverrides: BLEND_Translucent (the master is additive).
        assert_eq!(m.params.info.z, 1.0, "translucent");
        assert!((m.params.remap_max.x - 0.85).abs() < 1e-3);
        assert!((m.params.s0.x - 10.0).abs() < 1e-3 && (m.params.s0.y - 0.672).abs() < 1e-3, "{:?}", m.params.s0);
        assert!((m.params.fade.x - 160.59).abs() < 0.1 && (m.params.fade.y - 72.56).abs() < 0.1 && m.params.fade.z == 1.0 && m.params.fade.w == 0.0);
    }

    /// The attack indicator's `VFX_MI_Ray_2Sided_Basic_B` (texture-less `VFX_PM_Ray_2Sided`) gets the
    /// procedural ray mask with the instance's scalars, additive. Skipped without an HL install.
    #[test]
    fn ray_2sided_maps_to_the_ray_mask() {
        let Ok(install) = hlassets::locate::find_install() else { return };
        let Ok(p) = Provider::for_install(&install) else { return };
        let m = mat_info(&p, "/Game/VFX/Niagara/Basic/Flash/VFX_MI_Ray_2Sided_Basic_B", "sprite");
        let flags = m.params.info.y as u32;
        assert_eq!(m.params.info.x as u32, family::FLASH);
        assert!(flags & flag::RAY != 0, "ray flag");
        assert!(flags & flag::TEX0 == 0, "no texture");
        assert_eq!(m.params.info.z, 0.0, "additive");
        let u = m.params.uv2;
        assert!((u.x - 0.512_698).abs() < 1e-3 && (u.y - 0.6).abs() < 1e-3, "centre {u:?}");
        assert!((u.z + 0.054_28).abs() < 1e-3 && (u.w + 0.076_19).abs() < 1e-3, "width {u:?}");
        assert!((m.params.s0.y - 4.423_437).abs() < 1e-3, "softness");
        assert!((m.params.fade.x - 151.996_78).abs() < 0.1 && (m.params.fade.y - 381.119_42).abs() < 0.1 && m.params.fade.z == 1.0);
    }

    /// v25 (render-117 L4): the beacon pillar's `VFX_MM_Cursor_Shaft` maps to the LightShaft
    /// family with the master's FlareVertical texture, the light noise, its gold Color and the
    /// 200 cm depth fade, additive. Skipped without an HL install.
    #[test]
    fn beacon_shaft_uses_the_lightshaft_graph() {
        let Ok(install) = hlassets::locate::find_install() else { return };
        let Ok(p) = Provider::for_install(&install) else { return };
        let m = mat_info(&p, "/Game/VFX/UI/Overland_Map/Cursor/VFX_MM_Cursor_Shaft", "mesh");
        let flags = m.params.info.y as u32;
        assert_eq!(m.params.info.x as u32, family::LIGHTSHAFT);
        assert_eq!(m.params.info.z, 0.0, "additive");
        assert!(m.textures[0].as_deref().is_some_and(|t| t.to_ascii_lowercase().contains("flarevertical")), "{:?}", m.textures);
        assert!(flags & flag::TEX0 != 0 && flags & flag::TEX1 != 0 && flags & flag::TEX2 != 0, "flags {flags:#x}");
        assert!((m.params.remap_max.x - 10.0).abs() < 1e-3 && (m.params.remap_max.z - 4.436).abs() < 1e-2, "gold Color {:?}", m.params.remap_max);
        assert_eq!((m.params.s1.x, m.params.s1.y, m.params.s1.z), (2.0, 1.25, 1.0));
        assert_eq!(m.params.uv1, Vec4::new(1.0, 0.5, 0.0, 0.1));
        assert_eq!(m.params.fade.w, 200.0);
        assert_eq!(m.params.fade.z, 0.0, "no camera depth fade (length 0)");
    }

    /// HL's floating-candle flame: textured, halo flag, Emissive Scale 20, HaloColor in remap_min.
    #[test]
    fn candle_flame_uses_the_master_graph() {
        let Ok(install) = hlassets::locate::find_install() else { return };
        let Ok(p) = Provider::for_install(&install) else { return };
        let path = "/Game/VFX/MasterMaterials/MaterialInstance/VFX_MI_HoveringCandleFlame";
        let m = mat_info(&p, path, "sprite");
        let flags = m.params.info.y as u32;
        assert!(flags & flag::HALO != 0 && flags & flag::TEX0 != 0, "{path}: flags {flags}");
        assert_eq!(m.params.s1.z, CANDLE_FLAME_EMISSIVE);
        assert!((m.params.remap_min.x - 0.003).abs() < 1e-4);
    }

    /// Spellvfx stream A: real HL instances land on their master's graph port (exact master path),
    /// with the master's default textures where the instance doesn't set one. Skipped without an
    /// HL install.
    #[test]
    fn graph_ports_map_real_instances() {
        let Ok(install) = hlassets::locate::find_install() else { return };
        let Ok(p) = Provider::for_install(&install) else { return };
        if masters::legacy() {
            return;
        }
        // Stupefy's impact flash: UltraFlare at its defaults (polar anisotropic noise, TwoColors).
        let m = mat_info(&p, "/Game/VFX/Particles/Magic/Stupify/Niagera/VFX_MI_Stupify_PopUp_UltraFlare", "sprite");
        assert_eq!(m.params.info.x as u32, family::ULTRA);
        let bits = m.params.g[9].z as u32;
        assert_eq!(bits, masters::sw::U_TWO_COLORS | masters::sw::U_USE_TEXTURE | masters::sw::U_TEX_POLAR, "{bits:#x}");
        assert!(m.textures[0].as_deref().is_some_and(|t| t.to_ascii_lowercase().ends_with("vfx_t_noise_anisotropic2_height_d")), "{:?}", m.textures);
        assert_eq!(m.params.remap_min.truncate(), Vec3::new(2.0, 0.0, 0.0));
        assert_eq!(m.dyn_pick, [4, 5, 7, masters::ONE]);
        assert!(!m.hidden && m.params.fade.w == 0.0);
        // Confringo's bolt ribbon: Ribbon_Unlit with ModUV + multiplied second texture.
        let m = mat_info(&p, "/Game/VFX/MasterMaterials/Particles/MaterialInstance/VFX_MI_Ribbon_Flame_Confringo", "ribbon");
        assert_eq!(m.params.info.x as u32, family::RIBBON_UNLIT);
        let bits = m.params.g[11].x as u32;
        assert!(bits & masters::sw::R_MOD_UV != 0 && bits & masters::sw::R_MUL_SECOND != 0 && bits & masters::sw::R_TEX_COLOR == 0, "{bits:#x}");
        assert!(m.textures[2].as_deref().is_some_and(|t| t.to_ascii_lowercase().ends_with("vfx_t_ribbonoffset_n")), "{:?}", m.textures);
        assert_eq!(m.params.fade.z, 1.0);
    }

    /// Spellvfx stream A: every renderer material of every spell system resolves to a census
    /// master (no spell master left to the name classifier), and no graph-port material is hidden
    /// or lost its main texture. Skipped without an HL install.
    #[test]
    fn every_spell_master_is_in_the_census() {
        use hlassets::niagara::{asset, spells};
        let Ok(install) = hlassets::locate::find_install() else { return };
        let Ok(p) = Provider::for_install(&install) else { return };
        let mut systems = std::collections::BTreeSet::new();
        for (_, tool) in spells::TOOLS {
            let Ok(chain) = spells::read_spell(&p, tool) else { continue };
            for st in chain.stages {
                systems.extend(st.systems.into_iter().map(|x| x.system));
            }
        }
        let mut mats = std::collections::BTreeSet::new();
        for path in &systems {
            let Ok(sys) = asset::load_system(&p, path) else { continue };
            for e in sys.emitters.iter().filter(|e| e.enabled) {
                for r in &e.renderers {
                    mats.extend(r.material.iter().cloned().chain(r.override_materials.iter().flatten().cloned()));
                }
            }
        }
        assert!(mats.len() > 100, "only {} spell materials found", mats.len());
        let mut missing = vec![];
        for mp in &mats {
            let Ok(d) = hlassets::decode::material::decode_path(&p, mp) else { continue };
            let master = d.chain.last().map(|c| c.path.clone()).unwrap_or_default();
            match masters::lookup(&master) {
                None => missing.push(master),
                Some(spec) if masters::is_graph_family(spec.family) && !masters::legacy() => {
                    let m = mat_info(&p, mp, "sprite");
                    assert!(!m.hidden, "{mp}");
                    // The first four ports always sample their main texture (UltraFlare unless its
                    // texture is off); the later ports' main texture is switch-dependent.
                    if spec.family <= family::WARP && (spec.family != family::ULTRA || m.params.g[9].z as u32 & masters::sw::U_USE_TEXTURE != 0) {
                        assert!(m.textures[0].is_some(), "{mp}: no main texture");
                    }
                }
                Some(_) => {}
            }
        }
        missing.sort();
        missing.dedup();
        assert!(missing.is_empty(), "spell masters outside the census: {missing:?}");
    }
}
