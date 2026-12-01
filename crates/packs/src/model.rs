// SPDX-License-Identifier: AGPL-3.0-or-later
//! `model`: binary glTF 2.0 (`.glb`), static props (§1.3).
//!
//! The GLB container is parsed with explicit bounds checks (header length = file size, one JSON
//! chunk then one BIN chunk, tiling the file exactly). The JSON chunk is read into this module's
//! own serde structs (serde_json's recursion limit of 128 stops nesting bombs); every bufferView
//! and accessor is range-checked, every index and float checked, the node tree walked
//! iteratively with a depth cap, and the result flattened into model space as [`Model`]: plain
//! triangle lists, materials as factors plus texture slots, images as canonical image records.
//!
//! Canonical payload (`OHLM`, little-endian):
//! ```text
//! "OHLM", bounds min f32x3, max f32x3, u32 primitive count,
//!   per primitive: u32 material (u32::MAX = none), u32 vertices, u32 indices,
//!                  positions f32x3, normals f32x3, uv0 f32x2 (zero when absent), u32 indices
//! u32 material count,
//!   per material: base colour f32x4, metallic f32, roughness f32, emissive f32x3,
//!                 emissive strength f32, normal scale f32, occlusion strength f32,
//!                 u8 alpha mode (0 opaque, 1 mask, 2 blend), f32 alpha cutoff,
//!                 u8 double-sided, u8 unlit, then 5 texture slots (base colour,
//!                 metallic-roughness, normal, occlusion, emissive), each
//!                 u32 image (u32::MAX = none), u8 mag filter, u8 min filter, u8 wrap s, u8 wrap t
//! u32 image count, per image: u64 length, then a canonical image record (header + PNG)
//! ```

use std::collections::BTreeMap;

use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::{Map, Value};

use crate::bytes::{Cur, Put, json_depth_ok};
use crate::image::{self, Rgba8};
use crate::{Deadline, Info, Kind, Limits, Reject, Rule, canon, reject};

/// Extensions a model may require. Anything else in `extensionsRequired` rejects the model;
/// anything else in `extensionsUsed` is ignored (and reported).
pub const ALLOWED_EXTENSIONS: [&str; 3] = ["KHR_mesh_quantization", "KHR_materials_unlit", "KHR_materials_emissive_strength"];

const NONE: u32 = u32::MAX;
/// Real glTF nests about 6 levels; serde_json's own limit is 128.
const JSON_DEPTH_MAX: u32 = 32;

// ---------------------------------------------------------------------------------------------
// Canonical model (what the client builds meshes and materials from)

/// A disarmed model in model space (glTF axes: +Y up, right-handed, metres).
#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    pub bounds: [[f32; 3]; 2],
    pub primitives: Vec<Primitive>,
    pub materials: Vec<Material>,
    pub images: Vec<Rgba8>,
}

/// One triangle list (one draw). Counter-clockwise front faces.
#[derive(Clone, Debug, PartialEq)]
pub struct Primitive {
    pub material: Option<u32>,
    pub positions: Vec<[f32; 3]>,
    /// Unit length.
    pub normals: Vec<[f32; 3]>,
    /// Zero when the source had no `TEXCOORD_0`.
    pub uvs: Vec<[f32; 2]>,
    /// Length a multiple of 3, every value below `positions.len()`.
    pub indices: Vec<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlphaMode {
    Opaque,
    Mask,
    Blend,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MagFilter {
    Default,
    Nearest,
    Linear,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MinFilter {
    Default,
    Nearest,
    Linear,
    NearestMipmapNearest,
    LinearMipmapNearest,
    NearestMipmapLinear,
    LinearMipmapLinear,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Wrap {
    Repeat,
    ClampToEdge,
    MirroredRepeat,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Sampler {
    pub mag: MagFilter,
    pub min: MinFilter,
    pub wrap_s: Wrap,
    pub wrap_t: Wrap,
}

impl Default for Sampler {
    fn default() -> Sampler {
        Sampler { mag: MagFilter::Default, min: MinFilter::Default, wrap_s: Wrap::Repeat, wrap_t: Wrap::Repeat }
    }
}

/// A texture slot: an index into [`Model::images`] and how to sample it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextureRef {
    pub image: u32,
    pub sampler: Sampler,
}

/// PBR metallic-roughness parameters (maps to Bevy's `StandardMaterial`).
#[derive(Clone, Debug, PartialEq)]
pub struct Material {
    pub base_color: [f32; 4],
    pub metallic: f32,
    pub roughness: f32,
    pub emissive: [f32; 3],
    pub emissive_strength: f32,
    pub normal_scale: f32,
    pub occlusion_strength: f32,
    pub alpha_mode: AlphaMode,
    pub alpha_cutoff: f32,
    pub double_sided: bool,
    pub unlit: bool,
    pub base_color_texture: Option<TextureRef>,
    pub metallic_roughness_texture: Option<TextureRef>,
    pub normal_texture: Option<TextureRef>,
    pub occlusion_texture: Option<TextureRef>,
    pub emissive_texture: Option<TextureRef>,
}

impl Model {
    pub fn vertex_count(&self) -> u64 {
        self.primitives.iter().map(|p| p.positions.len() as u64).sum()
    }
    pub fn triangle_count(&self) -> u64 {
        self.primitives.iter().map(|p| p.indices.len() as u64 / 3).sum()
    }
}

// ---------------------------------------------------------------------------------------------
// glTF JSON subset (own structs: results never depend on another crate's cargo features)

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Gltf {
    asset: Asset,
    #[serde(default)]
    extensions_used: Vec<String>,
    #[serde(default)]
    extensions_required: Vec<String>,
    scene: Option<u32>,
    #[serde(default)]
    scenes: Vec<Scene>,
    #[serde(default)]
    nodes: Vec<Node>,
    #[serde(default)]
    meshes: Vec<Mesh>,
    #[serde(default)]
    accessors: Vec<Accessor>,
    #[serde(default)]
    buffer_views: Vec<BufferView>,
    #[serde(default)]
    buffers: Vec<Buffer>,
    #[serde(default)]
    materials: Vec<MaterialDef>,
    #[serde(default)]
    textures: Vec<TextureDef>,
    #[serde(default)]
    images: Vec<ImageDef>,
    #[serde(default)]
    samplers: Vec<SamplerDef>,
    #[serde(default)]
    skins: Vec<IgnoredAny>,
    #[serde(default)]
    animations: Vec<IgnoredAny>,
}

#[derive(Deserialize)]
struct Asset {
    version: String,
}

#[derive(Deserialize)]
struct Scene {
    #[serde(default)]
    nodes: Vec<u32>,
}

#[derive(Deserialize)]
struct Node {
    #[serde(default)]
    children: Vec<u32>,
    mesh: Option<u32>,
    skin: Option<u32>,
    matrix: Option<[f32; 16]>,
    translation: Option<[f32; 3]>,
    rotation: Option<[f32; 4]>,
    scale: Option<[f32; 3]>,
}

#[derive(Deserialize)]
struct Mesh {
    primitives: Vec<PrimitiveDef>,
}

#[derive(Deserialize)]
struct PrimitiveDef {
    attributes: BTreeMap<String, u32>,
    indices: Option<u32>,
    material: Option<u32>,
    mode: Option<u32>,
    #[serde(default)]
    targets: Vec<IgnoredAny>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Accessor {
    buffer_view: Option<u32>,
    #[serde(default)]
    byte_offset: u64,
    component_type: u32,
    #[serde(default)]
    normalized: bool,
    count: u64,
    #[serde(rename = "type")]
    ty: String,
    sparse: Option<IgnoredAny>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BufferView {
    buffer: u32,
    #[serde(default)]
    byte_offset: u64,
    byte_length: u64,
    byte_stride: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Buffer {
    byte_length: u64,
    uri: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImageDef {
    uri: Option<String>,
    buffer_view: Option<u32>,
    mime_type: Option<String>,
}

#[derive(Deserialize)]
struct TextureDef {
    source: Option<u32>,
    sampler: Option<u32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SamplerDef {
    mag_filter: Option<u32>,
    min_filter: Option<u32>,
    wrap_s: Option<u32>,
    wrap_t: Option<u32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MaterialDef {
    pbr_metallic_roughness: Option<Pbr>,
    normal_texture: Option<TexInfo>,
    occlusion_texture: Option<TexInfo>,
    emissive_texture: Option<TexInfo>,
    emissive_factor: Option<[f32; 3]>,
    alpha_mode: Option<String>,
    alpha_cutoff: Option<f32>,
    #[serde(default)]
    double_sided: bool,
    extensions: Option<Map<String, Value>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pbr {
    base_color_factor: Option<[f32; 4]>,
    base_color_texture: Option<TexInfo>,
    metallic_factor: Option<f32>,
    roughness_factor: Option<f32>,
    metallic_roughness_texture: Option<TexInfo>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TexInfo {
    index: u32,
    #[serde(default)]
    tex_coord: u32,
    /// `scale` (normal textures) or `strength` (occlusion textures).
    scale: Option<f32>,
    strength: Option<f32>,
}

// ---------------------------------------------------------------------------------------------
// Disarm

const GLB_MAGIC: u32 = 0x4654_6C67; // "glTF"
const CHUNK_JSON: u32 = 0x4E4F_534A; // "JSON"
const CHUNK_BIN: u32 = 0x004E_4942; // "BIN\0"

const I8: u32 = 5120;
const U8: u32 = 5121;
const I16: u32 = 5122;
const U16: u32 = 5123;
const U32: u32 = 5125;
const F32: u32 = 5126;

#[derive(Clone, Copy)]
struct Acc {
    /// Absolute offset of the first element inside the BIN chunk.
    start: usize,
    stride: usize,
    comps: usize,
    comp_type: u32,
    comp_size: usize,
    normalized: bool,
    count: usize,
    view_has_stride: bool,
}

pub(crate) fn disarm(bytes: &[u8], limits: &Limits, deadline: &Deadline) -> Result<(Vec<u8>, Info), Reject> {
    let (model, ignored) = parse(bytes, limits, deadline)?;
    let payload = encode(&model)?;
    let info = Info::Model {
        vertices: model.vertex_count() as u32,
        triangles: model.triangle_count() as u32,
        primitives: model.primitives.len() as u32,
        materials: model.materials.len() as u32,
        images: model.images.len() as u32,
        bounds: model.bounds,
        ignored_extensions: ignored,
    };
    Ok((payload, info))
}

fn glb_chunks<'a>(bytes: &'a [u8], limits: &Limits) -> Result<(&'a [u8], &'a [u8]), Reject> {
    let mut c = Cur::new(bytes, Rule::GlbHeader, "GLB");
    if c.u32le()? != GLB_MAGIC {
        return reject(Rule::GlbHeader, "not a binary glTF file (bad magic)");
    }
    let version = c.u32le()?;
    if version != 2 {
        return reject(Rule::GlbHeader, format!("GLB version {version}: only glTF 2.0"));
    }
    let length = c.u32le()?;
    if u64::from(length) != bytes.len() as u64 {
        return reject(Rule::GlbHeader, format!("GLB header says {length} bytes, the file has {}", bytes.len()));
    }
    let mut chunk = |want: u32, name: &str| -> Result<&[u8], Reject> {
        let len = c.u32le().map_err(|_| Reject::new(Rule::GlbChunk, format!("missing {name} chunk")))?;
        let ty = c.u32le().map_err(|_| Reject::new(Rule::GlbChunk, format!("missing {name} chunk")))?;
        if ty != want {
            return reject(Rule::GlbChunk, format!("chunk type {ty:#010x} where the {name} chunk must be"));
        }
        if len % 4 != 0 {
            return reject(Rule::GlbChunk, format!("{name} chunk length {len} is not a multiple of 4"));
        }
        c.take(len as usize).map_err(|_| Reject::new(Rule::GlbChunk, format!("{name} chunk runs past the end of the file")))
    };
    let json = chunk(CHUNK_JSON, "JSON")?;
    if json.len() as u64 > limits.model_json_max {
        return reject(Rule::GlbChunk, format!("JSON chunk of {} bytes: at most {}", json.len(), limits.model_json_max));
    }
    let bin = chunk(CHUNK_BIN, "BIN")?;
    if !c.is_empty() {
        return reject(Rule::GlbChunk, format!("{} bytes after the BIN chunk: exactly one JSON and one BIN chunk", c.remaining()));
    }
    Ok((json, bin))
}

fn parse(bytes: &[u8], limits: &Limits, deadline: &Deadline) -> Result<(Model, Vec<String>), Reject> {
    if bytes.len() as u64 > limits.model_file_max {
        return reject(Rule::FileTooLarge, format!("{} bytes: a model is at most {} bytes", bytes.len(), limits.model_file_max));
    }
    let (json, bin) = glb_chunks(bytes, limits)?;
    if !json_depth_ok(json, JSON_DEPTH_MAX) {
        return reject(Rule::GltfJson, format!("glTF JSON nests deeper than {JSON_DEPTH_MAX} levels"));
    }
    let g: Gltf = serde_json::from_slice(json).map_err(|e| Reject::new(Rule::GltfJson, format!("glTF JSON: {e}")))?;
    deadline.check()?;

    if !g.asset.version.starts_with("2.") {
        return reject(Rule::GltfJson, format!("asset.version {:?}: only glTF 2.x", g.asset.version));
    }
    for e in &g.extensions_required {
        if !ALLOWED_EXTENSIONS.contains(&e.as_str()) {
            return reject(Rule::GltfExtension, format!("requires extension {e}, which OpenHL does not support"));
        }
    }
    let mut ignored: Vec<String> =
        g.extensions_used.iter().filter(|e| !ALLOWED_EXTENSIONS.contains(&e.as_str())).cloned().collect();
    ignored.sort();
    ignored.dedup();
    ignored.truncate(64);
    let quantized = g.extensions_used.iter().any(|e| e == "KHR_mesh_quantization");
    if !g.skins.is_empty() {
        return reject(Rule::GltfUnsupported, "skins are not supported (static props only)");
    }
    if !g.animations.is_empty() {
        return reject(Rule::GltfUnsupported, "animations are not supported (static props only)");
    }
    let count = |what: &str, n: usize, max: u32| -> Result<(), Reject> {
        if n as u64 > u64::from(max) {
            return reject(Rule::GltfLimit, format!("{n} {what}: at most {max}"));
        }
        Ok(())
    };
    count("nodes", g.nodes.len(), limits.model_nodes_max)?;
    count("meshes", g.meshes.len(), limits.model_meshes_max)?;
    count("materials", g.materials.len(), limits.model_materials_max)?;
    count("textures", g.textures.len(), limits.model_textures_max)?;
    count("samplers", g.samplers.len(), limits.model_samplers_max)?;
    count("images", g.images.len(), limits.model_images_max)?;
    count("accessors", g.accessors.len(), limits.model_accessors_max)?;
    count("buffer views", g.buffer_views.len(), limits.model_buffer_views_max)?;
    count("scenes", g.scenes.len(), limits.model_nodes_max)?;

    // Buffers: exactly one, the BIN chunk.
    for (i, b) in g.buffers.iter().enumerate() {
        if let Some(uri) = &b.uri {
            return reject(Rule::GltfUri, format!("buffer {i} has a {}: the BIN chunk is the only byte source", uri_kind(uri)));
        }
    }
    if g.buffers.len() != 1 {
        return reject(Rule::GltfUnsupported, format!("{} buffers: exactly one (the BIN chunk)", g.buffers.len()));
    }
    let buf_len = g.buffers.first().map(|b| b.byte_length).unwrap_or(0);
    if buf_len > bin.len() as u64 || bin.len() as u64 - buf_len > 3 {
        return reject(Rule::GlbChunk, format!("buffer 0 declares {buf_len} bytes, the BIN chunk has {}", bin.len()));
    }

    // Buffer views.
    for (i, v) in g.buffer_views.iter().enumerate() {
        if v.buffer != 0 {
            return reject(Rule::GltfIndex, format!("buffer view {i} names buffer {}", v.buffer));
        }
        let end = v.byte_offset.checked_add(v.byte_length);
        if v.byte_length == 0 || end.is_none_or(|e| e > buf_len) {
            return reject(Rule::GltfBufferView, format!("buffer view {i} ({} bytes at {}) does not fit in the {buf_len}-byte buffer", v.byte_length, v.byte_offset));
        }
        if let Some(s) = v.byte_stride
            && (s % 4 != 0 || !(4..=252).contains(&s))
        {
            return reject(Rule::GltfBufferView, format!("buffer view {i} has byteStride {s}: a multiple of 4 in 4..=252"));
        }
    }

    // Accessors (all of them, used or not).
    let mut accs = Vec::with_capacity(g.accessors.len());
    for (i, a) in g.accessors.iter().enumerate() {
        accs.push(check_accessor(i, a, &g.buffer_views, limits)?);
    }
    deadline.check()?;

    // Images: PNG in a buffer view, each under the image rules.
    let mut images = Vec::with_capacity(g.images.len());
    let mut pixels = 0u64;
    for (i, im) in g.images.iter().enumerate() {
        if let Some(uri) = &im.uri {
            return reject(Rule::GltfUri, format!("image {i} has a {}: images must be PNG in a buffer view", uri_kind(uri)));
        }
        match im.mime_type.as_deref() {
            Some("image/png") => {}
            Some(m) => return reject(Rule::GltfImage, format!("image {i} is {m}: only image/png")),
            None => return reject(Rule::GltfImage, format!("image {i} has no mimeType: only image/png")),
        }
        let Some(vi) = im.buffer_view else { return reject(Rule::GltfImage, format!("image {i} has no buffer view")) };
        let v = g.buffer_views.get(vi as usize).ok_or_else(|| Reject::new(Rule::GltfIndex, format!("image {i} names buffer view {vi}")))?;
        let data = bin
            .get(v.byte_offset as usize..(v.byte_offset + v.byte_length) as usize)
            .ok_or_else(|| Reject::new(Rule::GltfBufferView, format!("image {i}: buffer view {vi} is outside the BIN chunk")))?;
        let img = image::decode(data, limits, deadline).map_err(|e| Reject::new(e.rule, format!("image {i}: {}", e.detail)))?;
        pixels += u64::from(img.width) * u64::from(img.height);
        if pixels > limits.model_image_pixels_max {
            return reject(Rule::GltfLimit, format!("embedded images exceed {} pixels together", limits.model_image_pixels_max));
        }
        images.push(img);
    }

    // Samplers and textures.
    let mut samplers = Vec::with_capacity(g.samplers.len());
    for (i, s) in g.samplers.iter().enumerate() {
        samplers.push(sampler(i, s)?);
    }
    let mut textures = Vec::with_capacity(g.textures.len());
    for (i, t) in g.textures.iter().enumerate() {
        let Some(src) = t.source else {
            return reject(Rule::GltfImage, format!("texture {i} has no PNG source (extension-only textures are not supported)"));
        };
        if src as usize >= images.len() {
            return reject(Rule::GltfIndex, format!("texture {i} names image {src}"));
        }
        let smp = match t.sampler {
            None => Sampler::default(),
            Some(s) => *samplers.get(s as usize).ok_or_else(|| Reject::new(Rule::GltfIndex, format!("texture {i} names sampler {s}")))?,
        };
        textures.push(TextureRef { image: src, sampler: smp });
    }

    // Materials.
    let mut materials = Vec::with_capacity(g.materials.len());
    for (i, m) in g.materials.iter().enumerate() {
        materials.push(material(i, m, &textures, limits)?);
    }

    // Meshes: primitive rules, before any data is read.
    for (mi, mesh) in g.meshes.iter().enumerate() {
        if mesh.primitives.len() as u64 > u64::from(limits.model_primitives_max) {
            return reject(Rule::GltfLimit, format!("mesh {mi} has {} primitives: at most {}", mesh.primitives.len(), limits.model_primitives_max));
        }
        for (pi, p) in mesh.primitives.iter().enumerate() {
            check_primitive(mi, pi, p, &accs, materials.len(), quantized)?;
        }
    }

    // Nodes: one parent each, no cycles, bounded depth; local transforms valid.
    let n = g.nodes.len();
    let mut parent: Vec<Option<u32>> = vec![None; n];
    let mut locals = Vec::with_capacity(n);
    for (i, node) in g.nodes.iter().enumerate() {
        if node.skin.is_some() {
            return reject(Rule::GltfUnsupported, format!("node {i} has a skin (static props only)"));
        }
        if let Some(m) = node.mesh
            && m as usize >= g.meshes.len()
        {
            return reject(Rule::GltfIndex, format!("node {i} names mesh {m}"));
        }
        for &ch in &node.children {
            let slot = parent.get_mut(ch as usize).ok_or_else(|| Reject::new(Rule::GltfIndex, format!("node {i} names child {ch}")))?;
            if ch as usize == i {
                return reject(Rule::GltfNode, format!("node {i} is its own child (cycle)"));
            }
            if slot.is_some() {
                return reject(Rule::GltfNode, format!("node {ch} has two parents (cycle or shared subtree)"));
            }
            *slot = Some(i as u32);
        }
        locals.push(local_transform(i, node, limits)?);
    }
    // Depth from every parentless node; anything unreached sits on a cycle.
    let mut depth: Vec<u32> = vec![0; n];
    let mut reached = vec![false; n];
    let mut stack: Vec<(usize, u32)> = (0..n).filter(|&i| parent.get(i).is_some_and(|p| p.is_none())).map(|i| (i, 1)).collect();
    while let Some((i, d)) = stack.pop() {
        if d > limits.model_depth_max {
            return reject(Rule::GltfNode, format!("node hierarchy is deeper than {}", limits.model_depth_max));
        }
        let (Some(r), Some(dp), Some(node)) = (reached.get_mut(i), depth.get_mut(i), g.nodes.get(i)) else { continue };
        if *r {
            return reject(Rule::GltfNode, format!("node {i} is reached twice (cycle)"));
        }
        *r = true;
        *dp = d;
        for &ch in &node.children {
            stack.push((ch as usize, d + 1));
        }
    }
    if let Some(i) = reached.iter().position(|r| !r) {
        return reject(Rule::GltfNode, format!("node {i} is part of a cycle"));
    }

    // Roots of the rendered scene.
    let roots: Vec<u32> = if g.scenes.is_empty() {
        (0..n as u32).filter(|&i| parent.get(i as usize).is_some_and(|p| p.is_none())).collect()
    } else {
        let si = g.scene.unwrap_or(0);
        let s = g.scenes.get(si as usize).ok_or_else(|| Reject::new(Rule::GltfIndex, format!("scene {si} does not exist")))?;
        let mut seen = vec![false; n];
        for &r in &s.nodes {
            match (parent.get(r as usize), seen.get_mut(r as usize)) {
                (Some(None), Some(sn)) if !*sn => *sn = true,
                (Some(Some(_)), _) => return reject(Rule::GltfNode, format!("scene root {r} has a parent")),
                (Some(None), Some(_)) => return reject(Rule::GltfNode, format!("scene lists node {r} twice")),
                _ => return reject(Rule::GltfIndex, format!("scene names node {r}")),
            }
        }
        s.nodes.clone()
    };

    // Instances in depth-first order, and the budget after instancing, before reading data.
    let mut instances: Vec<(u32, [f32; 16])> = Vec::new();
    let mut st: Vec<(u32, [f32; 16])> = roots.iter().rev().map(|&r| (r, IDENTITY)).collect();
    while let Some((i, parent_m)) = st.pop() {
        let (Some(node), Some(local)) = (g.nodes.get(i as usize), locals.get(i as usize)) else { continue };
        let world = mul(&parent_m, local);
        if !world.iter().all(|v| v.is_finite()) {
            return reject(Rule::GltfNode, format!("node {i}: the accumulated transform overflows"));
        }
        if let Some(m) = node.mesh {
            instances.push((m, world));
        }
        for &ch in node.children.iter().rev() {
            st.push((ch, world));
        }
    }
    let (mut prims, mut verts, mut tris) = (0u64, 0u64, 0u64);
    for &(m, _) in &instances {
        for p in g.meshes.get(m as usize).map(|m| &m.primitives[..]).unwrap_or(&[]) {
            let vc = p.attributes.get("POSITION").and_then(|&a| accs.get(a as usize)).map(|a| a.count as u64).unwrap_or(0);
            let ic = match p.indices {
                Some(ix) => accs.get(ix as usize).map(|a| a.count as u64).unwrap_or(0),
                None => vc,
            };
            prims += 1;
            verts += vc;
            tris += ic / 3;
        }
    }
    if prims > u64::from(limits.model_primitives_max) {
        return reject(Rule::GltfLimit, format!("{prims} primitives after node instancing: at most {}", limits.model_primitives_max));
    }
    if verts > limits.model_vertices_max {
        return reject(Rule::GltfLimit, format!("{verts} vertices after node instancing: at most {}", limits.model_vertices_max));
    }
    if tris > limits.model_triangles_max {
        return reject(Rule::GltfLimit, format!("{tris} triangles after node instancing: at most {}", limits.model_triangles_max));
    }
    if prims == 0 || tris == 0 {
        return reject(Rule::GltfUnsupported, "the model has no triangles in its scene");
    }

    // Read and flatten.
    let mut out_prims = Vec::with_capacity(prims as usize);
    for &(m, world) in &instances {
        for (pi, p) in g.meshes.get(m as usize).map(|m| &m.primitives[..]).unwrap_or(&[]).iter().enumerate() {
            deadline.check()?;
            out_prims.push(build_primitive(m as usize, pi, p, &accs, bin, &world, limits, deadline)?);
        }
    }
    let bounds = compute_bounds(&out_prims);
    Ok((Model { bounds, primitives: out_prims, materials, images }, ignored))
}

fn uri_kind(uri: &str) -> &'static str {
    if uri.trim_start().get(..5).is_some_and(|s| s.eq_ignore_ascii_case("data:")) { "data: URI" } else { "external URI" }
}

fn check_accessor(i: usize, a: &Accessor, views: &[BufferView], limits: &Limits) -> Result<Acc, Reject> {
    if a.sparse.is_some() {
        return reject(Rule::GltfUnsupported, format!("accessor {i} is sparse"));
    }
    let Some(vi) = a.buffer_view else { return reject(Rule::GltfAccessor, format!("accessor {i} has no buffer view")) };
    let v = views.get(vi as usize).ok_or_else(|| Reject::new(Rule::GltfIndex, format!("accessor {i} names buffer view {vi}")))?;
    let comp_size = match a.component_type {
        I8 | U8 => 1,
        I16 | U16 => 2,
        U32 | F32 => 4,
        t => return reject(Rule::GltfAccessor, format!("accessor {i} has component type {t}")),
    };
    let comps = match a.ty.as_str() {
        "SCALAR" => 1,
        "VEC2" => 2,
        "VEC3" => 3,
        "VEC4" => 4,
        t => return reject(Rule::GltfUnsupported, format!("accessor {i} has type {t} (matrices only appear in skins and animations)")),
    };
    if a.normalized && matches!(a.component_type, U32 | F32) {
        return reject(Rule::GltfAccessor, format!("accessor {i} is normalized with a 32-bit component type"));
    }
    if a.count == 0 || a.count > u64::from(limits.accessor_elements_max) {
        return reject(Rule::GltfLimit, format!("accessor {i} has {} elements: 1..={}", a.count, limits.accessor_elements_max));
    }
    let elem = (comp_size * comps) as u64;
    let stride = v.byte_stride.unwrap_or(elem);
    if stride < elem {
        return reject(Rule::GltfAccessor, format!("accessor {i}: element of {elem} bytes is wider than the {stride}-byte stride of buffer view {vi}"));
    }
    if !(v.byte_offset + a.byte_offset).is_multiple_of(comp_size as u64) {
        return reject(Rule::GltfAccessor, format!("accessor {i} is not aligned to its component size"));
    }
    let end = (a.count - 1).checked_mul(stride).and_then(|x| x.checked_add(a.byte_offset)).and_then(|x| x.checked_add(elem));
    if end.is_none_or(|e| e > v.byte_length) {
        return reject(Rule::GltfAccessor, format!("accessor {i} reads past the end of buffer view {vi}"));
    }
    Ok(Acc {
        start: (v.byte_offset + a.byte_offset) as usize,
        stride: stride as usize,
        comps,
        comp_type: a.component_type,
        comp_size,
        normalized: a.normalized,
        count: a.count as usize,
        view_has_stride: v.byte_stride.is_some(),
    })
}

fn check_primitive(mi: usize, pi: usize, p: &PrimitiveDef, accs: &[Acc], materials: usize, quantized: bool) -> Result<(), Reject> {
    let at = format!("mesh {mi} primitive {pi}");
    if p.mode.unwrap_or(4) != 4 {
        return reject(Rule::GltfUnsupported, format!("{at}: mode {} (triangle lists only)", p.mode.unwrap_or(4)));
    }
    if !p.targets.is_empty() {
        return reject(Rule::GltfUnsupported, format!("{at}: morph targets are not supported"));
    }
    if let Some(m) = p.material
        && m as usize >= materials
    {
        return reject(Rule::GltfIndex, format!("{at} names material {m}"));
    }
    for name in p.attributes.keys() {
        if name.starts_with("JOINTS_") || name.starts_with("WEIGHTS_") {
            return reject(Rule::GltfUnsupported, format!("{at}: {name} (skinning) is not supported"));
        }
    }
    let get = |name: &str| -> Result<Option<&Acc>, Reject> {
        match p.attributes.get(name) {
            None => Ok(None),
            Some(&a) => accs.get(a as usize).map(Some).ok_or_else(|| Reject::new(Rule::GltfIndex, format!("{at}: {name} names accessor {a}"))),
        }
    };
    let Some(pos) = get("POSITION")? else { return reject(Rule::GltfAttribute, format!("{at} has no POSITION")) };
    let Some(nrm) = get("NORMAL")? else { return reject(Rule::GltfAttribute, format!("{at} has no NORMAL (export with normals)")) };
    let uv = get("TEXCOORD_0")?;
    let int = |a: &Acc| matches!(a.comp_type, I8 | U8 | I16 | U16);
    let pos_ok = pos.comps == 3 && (pos.comp_type == F32 || (quantized && int(pos)));
    let nrm_ok = nrm.comps == 3 && (nrm.comp_type == F32 || (quantized && nrm.normalized && matches!(nrm.comp_type, I8 | I16)));
    if !pos_ok {
        return reject(Rule::GltfAttribute, format!("{at}: POSITION must be float VEC3 (or quantized with KHR_mesh_quantization)"));
    }
    if !nrm_ok {
        return reject(Rule::GltfAttribute, format!("{at}: NORMAL must be float VEC3 (or normalized byte/short with KHR_mesh_quantization)"));
    }
    if let Some(uv) = uv {
        let ok = uv.comps == 2
            && (uv.comp_type == F32 || (uv.normalized && matches!(uv.comp_type, U8 | U16)) || (quantized && int(uv)));
        if !ok {
            return reject(Rule::GltfAttribute, format!("{at}: TEXCOORD_0 must be float VEC2 or normalized ubyte/ushort"));
        }
        if uv.count != pos.count {
            return reject(Rule::GltfAttribute, format!("{at}: TEXCOORD_0 has {} elements, POSITION {}", uv.count, pos.count));
        }
    }
    if nrm.count != pos.count {
        return reject(Rule::GltfAttribute, format!("{at}: NORMAL has {} elements, POSITION {}", nrm.count, pos.count));
    }
    match p.indices {
        Some(ix) => {
            let a = accs.get(ix as usize).ok_or_else(|| Reject::new(Rule::GltfIndex, format!("{at}: indices name accessor {ix}")))?;
            if a.comps != 1 || a.normalized || !matches!(a.comp_type, U8 | U16 | U32) {
                return reject(Rule::GltfAccessor, format!("{at}: indices must be unsigned SCALAR"));
            }
            if a.view_has_stride && a.stride != a.comp_size {
                return reject(Rule::GltfBufferView, format!("{at}: the index buffer view has a byteStride"));
            }
            if a.count % 3 != 0 {
                return reject(Rule::GltfAccessor, format!("{at}: {} indices is not a multiple of 3", a.count));
            }
        }
        None => {
            if pos.count % 3 != 0 {
                return reject(Rule::GltfAccessor, format!("{at}: {} vertices without indices is not a multiple of 3", pos.count));
            }
        }
    }
    Ok(())
}

fn read_comp(bin: &[u8], at: usize, a: &Acc) -> Option<f32> {
    let b = bin.get(at..at.checked_add(a.comp_size)?)?;
    let v = match (a.comp_type, b) {
        (I8, &[x]) => {
            let x = x as i8 as f32;
            if a.normalized { (x / 127.0).max(-1.0) } else { x }
        }
        (U8, &[x]) => {
            let x = f32::from(x);
            if a.normalized { x / 255.0 } else { x }
        }
        (I16, &[x, y]) => {
            let x = f32::from(i16::from_le_bytes([x, y]));
            if a.normalized { (x / 32767.0).max(-1.0) } else { x }
        }
        (U16, &[x, y]) => {
            let x = f32::from(u16::from_le_bytes([x, y]));
            if a.normalized { x / 65535.0 } else { x }
        }
        (F32, &[p, q, r, s]) => f32::from_le_bytes([p, q, r, s]),
        _ => return None,
    };
    Some(v)
}

fn read_index(bin: &[u8], at: usize, a: &Acc) -> Option<u32> {
    let b = bin.get(at..at.checked_add(a.comp_size)?)?;
    match (a.comp_type, b) {
        (U8, &[x]) => Some(u32::from(x)),
        (U16, &[x, y]) => Some(u32::from(u16::from_le_bytes([x, y]))),
        (U32, &[p, q, r, s]) => Some(u32::from_le_bytes([p, q, r, s])),
        _ => None,
    }
}

fn read_vec<const N: usize>(bin: &[u8], a: &Acc, k: usize) -> Option<[f32; N]> {
    let base = a.start.checked_add(k.checked_mul(a.stride)?)?;
    let mut out = [0f32; N];
    for (c, o) in out.iter_mut().enumerate() {
        *o = read_comp(bin, base + c * a.comp_size, a)?;
    }
    Some(out)
}

#[allow(clippy::too_many_arguments)]
fn build_primitive(
    mi: usize,
    pi: usize,
    p: &PrimitiveDef,
    accs: &[Acc],
    bin: &[u8],
    world: &[f32; 16],
    limits: &Limits,
    deadline: &Deadline,
) -> Result<Primitive, Reject> {
    let at = format!("mesh {mi} primitive {pi}");
    let acc = |name: &str| p.attributes.get(name).and_then(|&a| accs.get(a as usize));
    let (Some(pos), Some(nrm)) = (acc("POSITION"), acc("NORMAL")) else {
        return reject(Rule::GltfAttribute, format!("{at}: missing POSITION or NORMAL"));
    };
    let uv = acc("TEXCOORD_0");
    let vcount = pos.count;
    let short = || Reject::new(Rule::GltfAccessor, format!("{at}: vertex data reads outside the BIN chunk"));
    let det = det3(world);
    let (a0, a1, a2) = (col(world, 0), col(world, 1), col(world, 2));
    let (c0, c1, c2) = (cross(a1, a2), cross(a2, a0), cross(a0, a1));
    let flip = det < 0.0;

    let mut positions = Vec::with_capacity(vcount);
    let mut normals = Vec::with_capacity(vcount);
    let mut uvs = Vec::with_capacity(vcount);
    for k in 0..vcount {
        if k % 16384 == 16383 {
            deadline.check()?;
        }
        let v: [f32; 3] = read_vec(bin, pos, k).ok_or_else(short)?;
        let nv: [f32; 3] = read_vec(bin, nrm, k).ok_or_else(short)?;
        if !v.iter().chain(nv.iter()).all(|x| x.is_finite()) {
            return reject(Rule::GltfValue, format!("{at}: vertex {k} has a NaN or infinite value"));
        }
        let wp = [
            world[0] * v[0] + world[4] * v[1] + world[8] * v[2] + world[12],
            world[1] * v[0] + world[5] * v[1] + world[9] * v[2] + world[13],
            world[2] * v[0] + world[6] * v[1] + world[10] * v[2] + world[14],
        ];
        if !wp.iter().all(|x| x.is_finite() && x.abs() <= limits.model_extent_m) {
            return reject(Rule::GltfValue, format!("{at}: vertex {k} lies outside +-{} m after node transforms", limits.model_extent_m));
        }
        if nv == [0.0, 0.0, 0.0] {
            return reject(Rule::GltfValue, format!("{at}: vertex {k} has a zero normal"));
        }
        let mut wn = [
            nv[0] * c0[0] + nv[1] * c1[0] + nv[2] * c2[0],
            nv[0] * c0[1] + nv[1] * c1[1] + nv[2] * c2[1],
            nv[0] * c0[2] + nv[1] * c1[2] + nv[2] * c2[2],
        ];
        if flip {
            wn = [-wn[0], -wn[1], -wn[2]];
        }
        let len = (wn[0] * wn[0] + wn[1] * wn[1] + wn[2] * wn[2]).sqrt();
        if !(len.is_finite() && len > 0.0) {
            return reject(Rule::GltfValue, format!("{at}: vertex {k} has a degenerate normal after transform"));
        }
        let wn = [wn[0] / len, wn[1] / len, wn[2] / len];
        let t = match uv {
            Some(u) => {
                let t: [f32; 2] = read_vec(bin, u, k).ok_or_else(short)?;
                if !t.iter().all(|x| x.is_finite() && x.abs() <= limits.model_uv_max) {
                    return reject(Rule::GltfValue, format!("{at}: vertex {k} has a texture coordinate outside +-{}", limits.model_uv_max));
                }
                t
            }
            None => [0.0, 0.0],
        };
        positions.push(wp);
        normals.push(wn);
        uvs.push(t);
    }

    let mut indices: Vec<u32> = match p.indices {
        Some(ix) => {
            let a = accs.get(ix as usize).ok_or_else(|| Reject::new(Rule::GltfIndex, format!("{at}: indices accessor {ix}")))?;
            let mut v = Vec::with_capacity(a.count);
            for k in 0..a.count {
                let idx = k.checked_mul(a.stride).and_then(|o| o.checked_add(a.start)).and_then(|o| read_index(bin, o, a)).ok_or_else(short)?;
                if idx as usize >= vcount {
                    return reject(Rule::GltfIndex, format!("{at}: index {k} is {idx}, the primitive has {vcount} vertices"));
                }
                v.push(idx);
            }
            v
        }
        None => (0..vcount as u32).collect(),
    };
    if flip {
        for t in indices.as_chunks_mut::<3>().0 {
            t.swap(1, 2);
        }
    }
    Ok(Primitive { material: p.material, positions, normals, uvs, indices })
}

fn compute_bounds(prims: &[Primitive]) -> [[f32; 3]; 2] {
    let mut lo = [f32::INFINITY; 3];
    let mut hi = [f32::NEG_INFINITY; 3];
    for p in prims {
        for v in &p.positions {
            for c in 0..3 {
                lo[c] = lo[c].min(v[c]);
                hi[c] = hi[c].max(v[c]);
            }
        }
    }
    if lo[0] > hi[0] {
        return [[0.0; 3]; 2];
    }
    [lo, hi]
}

fn sampler(i: usize, s: &SamplerDef) -> Result<Sampler, Reject> {
    let bad = |what: &str, v: u32| Reject::new(Rule::GltfValue, format!("sampler {i}: {what} {v} is not a glTF value"));
    let mag = match s.mag_filter {
        None => MagFilter::Default,
        Some(9728) => MagFilter::Nearest,
        Some(9729) => MagFilter::Linear,
        Some(v) => return Err(bad("magFilter", v)),
    };
    let min = match s.min_filter {
        None => MinFilter::Default,
        Some(9728) => MinFilter::Nearest,
        Some(9729) => MinFilter::Linear,
        Some(9984) => MinFilter::NearestMipmapNearest,
        Some(9985) => MinFilter::LinearMipmapNearest,
        Some(9986) => MinFilter::NearestMipmapLinear,
        Some(9987) => MinFilter::LinearMipmapLinear,
        Some(v) => return Err(bad("minFilter", v)),
    };
    let wrap = |w: Option<u32>, what: &str| match w {
        None | Some(10497) => Ok(Wrap::Repeat),
        Some(33071) => Ok(Wrap::ClampToEdge),
        Some(33648) => Ok(Wrap::MirroredRepeat),
        Some(v) => Err(bad(what, v)),
    };
    Ok(Sampler { mag, min, wrap_s: wrap(s.wrap_s, "wrapS")?, wrap_t: wrap(s.wrap_t, "wrapT")? })
}

fn material(i: usize, m: &MaterialDef, textures: &[TextureRef], limits: &Limits) -> Result<Material, Reject> {
    let unit = |v: f32, what: &str| -> Result<f32, Reject> {
        if v.is_finite() && (0.0..=1.0).contains(&v) {
            Ok(v)
        } else {
            reject(Rule::GltfMaterial, format!("material {i}: {what} {v} is outside 0..=1"))
        }
    };
    let tex = |t: &Option<TexInfo>, what: &str| -> Result<Option<TextureRef>, Reject> {
        let Some(t) = t else { return Ok(None) };
        if t.tex_coord != 0 {
            return reject(Rule::GltfMaterial, format!("material {i}: {what} uses TEXCOORD_{} (only TEXCOORD_0)", t.tex_coord));
        }
        textures
            .get(t.index as usize)
            .copied()
            .map(Some)
            .ok_or_else(|| Reject::new(Rule::GltfIndex, format!("material {i}: {what} names texture {}", t.index)))
    };
    let pbr = m.pbr_metallic_roughness.as_ref();
    let bc = pbr.and_then(|p| p.base_color_factor).unwrap_or([1.0; 4]);
    let base_color = [unit(bc[0], "baseColorFactor")?, unit(bc[1], "baseColorFactor")?, unit(bc[2], "baseColorFactor")?, unit(bc[3], "baseColorFactor")?];
    let metallic = unit(pbr.and_then(|p| p.metallic_factor).unwrap_or(1.0), "metallicFactor")?;
    let roughness = unit(pbr.and_then(|p| p.roughness_factor).unwrap_or(1.0), "roughnessFactor")?;
    let ef = m.emissive_factor.unwrap_or([0.0; 3]);
    let emissive = [unit(ef[0], "emissiveFactor")?, unit(ef[1], "emissiveFactor")?, unit(ef[2], "emissiveFactor")?];
    let normal_scale = m.normal_texture.as_ref().and_then(|t| t.scale).unwrap_or(1.0);
    if !(normal_scale.is_finite() && normal_scale.abs() <= 100.0) {
        return reject(Rule::GltfMaterial, format!("material {i}: normal scale {normal_scale} is out of range"));
    }
    let occlusion_strength = unit(m.occlusion_texture.as_ref().and_then(|t| t.strength).unwrap_or(1.0), "occlusion strength")?;
    let alpha_mode = match m.alpha_mode.as_deref() {
        None | Some("OPAQUE") => AlphaMode::Opaque,
        Some("MASK") => AlphaMode::Mask,
        Some("BLEND") => AlphaMode::Blend,
        Some(o) => return reject(Rule::GltfMaterial, format!("material {i}: alphaMode {o:?}")),
    };
    let alpha_cutoff = unit(m.alpha_cutoff.unwrap_or(0.5), "alphaCutoff")?;
    let ext = m.extensions.as_ref();
    let unlit = ext.is_some_and(|e| e.contains_key("KHR_materials_unlit"));
    let emissive_strength = match ext.and_then(|e| e.get("KHR_materials_emissive_strength")) {
        None => 1.0,
        Some(v) => {
            let s = v.get("emissiveStrength").map(|s| s.as_f64()).unwrap_or(Some(1.0));
            match s {
                Some(s) if s.is_finite() && (0.0..=f64::from(limits.emissive_strength_max)).contains(&s) => s as f32,
                _ => return reject(Rule::GltfMaterial, format!("material {i}: emissiveStrength must be 0..={}", limits.emissive_strength_max)),
            }
        }
    };
    Ok(Material {
        base_color,
        metallic,
        roughness,
        emissive,
        emissive_strength,
        normal_scale,
        occlusion_strength,
        alpha_mode,
        alpha_cutoff,
        double_sided: m.double_sided,
        unlit,
        base_color_texture: tex(&pbr.and_then(|p| p.base_color_texture.as_ref().map(clone_tex)), "baseColorTexture")?,
        metallic_roughness_texture: tex(&pbr.and_then(|p| p.metallic_roughness_texture.as_ref().map(clone_tex)), "metallicRoughnessTexture")?,
        normal_texture: tex(&m.normal_texture.as_ref().map(clone_tex), "normalTexture")?,
        occlusion_texture: tex(&m.occlusion_texture.as_ref().map(clone_tex), "occlusionTexture")?,
        emissive_texture: tex(&m.emissive_texture.as_ref().map(clone_tex), "emissiveTexture")?,
    })
}

fn clone_tex(t: &TexInfo) -> TexInfo {
    TexInfo { index: t.index, tex_coord: t.tex_coord, scale: t.scale, strength: t.strength }
}

// ---------------------------------------------------------------------------------------------
// Transforms (column-major 4x4, as glTF stores them). Plain IEEE mul/add/sqrt/div only, so the
// client and the server compute bit-identical bounds.

const IDENTITY: [f32; 16] = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0];

fn mul(a: &[f32; 16], b: &[f32; 16]) -> [f32; 16] {
    let mut r = [0f32; 16];
    for c in 0..4 {
        for row in 0..4 {
            r[c * 4 + row] = a[row] * b[c * 4] + a[4 + row] * b[c * 4 + 1] + a[8 + row] * b[c * 4 + 2] + a[12 + row] * b[c * 4 + 3];
        }
    }
    r
}

fn col(m: &[f32; 16], c: usize) -> [f32; 3] {
    [m[c * 4], m[c * 4 + 1], m[c * 4 + 2]]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn det3(m: &[f32; 16]) -> f32 {
    let (a0, a1, a2) = (col(m, 0), col(m, 1), col(m, 2));
    let c = cross(a1, a2);
    a0[0] * c[0] + a0[1] * c[1] + a0[2] * c[2]
}

fn len3(v: [f32; 3]) -> f32 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()
}

fn local_transform(i: usize, n: &Node, limits: &Limits) -> Result<[f32; 16], Reject> {
    let max = limits.node_scale_max;
    let bad = |what: String| Reject::new(Rule::GltfNode, format!("node {i}: {what}"));
    if let Some(m) = n.matrix {
        if n.translation.is_some() || n.rotation.is_some() || n.scale.is_some() {
            return Err(bad("has both a matrix and TRS".into()));
        }
        if !m.iter().all(|v| v.is_finite()) {
            return Err(bad("matrix has a NaN or infinite value".into()));
        }
        if m[3] != 0.0 || m[7] != 0.0 || m[11] != 0.0 || m[15] != 1.0 {
            return Err(bad("matrix is not affine".into()));
        }
        for c in 0..3 {
            let s = len3(col(&m, c));
            if !(s > 0.0 && s <= max) {
                return Err(bad(format!("matrix scale {s} is zero or over {max}")));
            }
        }
        if det3(&m) == 0.0 {
            return Err(bad("matrix is singular".into()));
        }
        return Ok(m);
    }
    let t = n.translation.unwrap_or([0.0; 3]);
    let q = n.rotation.unwrap_or([0.0, 0.0, 0.0, 1.0]);
    let s = n.scale.unwrap_or([1.0; 3]);
    if !t.iter().chain(q.iter()).chain(s.iter()).all(|v| v.is_finite()) {
        return Err(bad("TRS has a NaN or infinite value".into()));
    }
    if !s.iter().all(|v| *v != 0.0 && v.abs() <= max) {
        return Err(bad(format!("scale {s:?} is zero or over {max}")));
    }
    let ql = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if (ql - 1.0).abs() > 0.01 {
        return Err(bad(format!("rotation quaternion has length {ql}, not 1")));
    }
    let (x, y, z, w) = (q[0] / ql, q[1] / ql, q[2] / ql, q[3] / ql);
    let (xx, yy, zz) = (x * x, y * y, z * z);
    let (xy, xz, yz, wx, wy, wz) = (x * y, x * z, y * z, w * x, w * y, w * z);
    Ok([
        (1.0 - 2.0 * (yy + zz)) * s[0],
        (2.0 * (xy + wz)) * s[0],
        (2.0 * (xz - wy)) * s[0],
        0.0,
        (2.0 * (xy - wz)) * s[1],
        (1.0 - 2.0 * (xx + zz)) * s[1],
        (2.0 * (yz + wx)) * s[1],
        0.0,
        (2.0 * (xz + wy)) * s[2],
        (2.0 * (yz - wx)) * s[2],
        (1.0 - 2.0 * (xx + yy)) * s[2],
        0.0,
        t[0],
        t[1],
        t[2],
        1.0,
    ])
}

// ---------------------------------------------------------------------------------------------
// OHLM writer and strict reader

const OHLM: [u8; 4] = *b"OHLM";

fn alpha_code(a: AlphaMode) -> u8 {
    match a {
        AlphaMode::Opaque => 0,
        AlphaMode::Mask => 1,
        AlphaMode::Blend => 2,
    }
}

const MAGS: [MagFilter; 3] = [MagFilter::Default, MagFilter::Nearest, MagFilter::Linear];
const MINS: [MinFilter; 7] = [
    MinFilter::Default,
    MinFilter::Nearest,
    MinFilter::Linear,
    MinFilter::NearestMipmapNearest,
    MinFilter::LinearMipmapNearest,
    MinFilter::NearestMipmapLinear,
    MinFilter::LinearMipmapLinear,
];
const WRAPS: [Wrap; 3] = [Wrap::Repeat, Wrap::ClampToEdge, Wrap::MirroredRepeat];

fn code_of<T: PartialEq>(table: &[T], v: &T) -> u8 {
    table.iter().position(|x| x == v).unwrap_or(0) as u8
}

/// Writes the `OHLM` payload for a model.
pub fn encode(m: &Model) -> Result<Vec<u8>, Reject> {
    let mut o = Vec::new();
    o.extend_from_slice(&OHLM);
    for v in m.bounds.iter().flatten() {
        o.put_f32(*v);
    }
    o.put_u32(m.primitives.len() as u32);
    for p in &m.primitives {
        if p.normals.len() != p.positions.len() || p.uvs.len() != p.positions.len() {
            return reject(Rule::CanonicalHeader, "primitive attribute lengths differ");
        }
        o.put_u32(p.material.unwrap_or(NONE));
        o.put_u32(p.positions.len() as u32);
        o.put_u32(p.indices.len() as u32);
        for v in p.positions.iter().chain(&p.normals).flatten() {
            o.put_f32(*v);
        }
        for v in p.uvs.iter().flatten() {
            o.put_f32(*v);
        }
        for i in &p.indices {
            o.put_u32(*i);
        }
    }
    o.put_u32(m.materials.len() as u32);
    for mat in &m.materials {
        for v in mat.base_color {
            o.put_f32(v);
        }
        o.put_f32(mat.metallic);
        o.put_f32(mat.roughness);
        for v in mat.emissive {
            o.put_f32(v);
        }
        o.put_f32(mat.emissive_strength);
        o.put_f32(mat.normal_scale);
        o.put_f32(mat.occlusion_strength);
        o.put_u8(alpha_code(mat.alpha_mode));
        o.put_f32(mat.alpha_cutoff);
        o.put_u8(u8::from(mat.double_sided));
        o.put_u8(u8::from(mat.unlit));
        for t in [mat.base_color_texture, mat.metallic_roughness_texture, mat.normal_texture, mat.occlusion_texture, mat.emissive_texture] {
            match t {
                None => {
                    o.put_u32(NONE);
                    o.extend_from_slice(&[0, 0, 0, 0]);
                }
                Some(t) => {
                    o.put_u32(t.image);
                    o.put_u8(code_of(&MAGS, &t.sampler.mag));
                    o.put_u8(code_of(&MINS, &t.sampler.min));
                    o.put_u8(code_of(&WRAPS, &t.sampler.wrap_s));
                    o.put_u8(code_of(&WRAPS, &t.sampler.wrap_t));
                }
            }
        }
    }
    o.put_u32(m.images.len() as u32);
    for img in &m.images {
        let rec = canon::wrap(Kind::Image, &image::encode(img)?);
        o.put_u64(rec.len() as u64);
        o.extend_from_slice(&rec);
    }
    Ok(o)
}

/// The cache read path for `OHLM`: every count, float, index and enum re-checked; bounds must
/// equal the recomputed ones; embedded images re-validated.
pub(crate) fn load_canonical(payload: &[u8], limits: &Limits) -> Result<Model, Reject> {
    let r = Rule::CanonicalHeader;
    let bad = |what: String| Reject::new(r, format!("canonical model: {what}"));
    let mut c = Cur::new(payload, r, "canonical model");
    if c.arr::<4>()? != OHLM {
        return Err(bad("bad magic".into()));
    }
    let mut bounds = [[0f32; 3]; 2];
    for v in bounds.iter_mut().flatten() {
        *v = c.f32le()?;
    }
    let np = c.u32le()?;
    if np == 0 || np > limits.model_primitives_max {
        return Err(bad(format!("{np} primitives")));
    }
    let (mut verts, mut tris) = (0u64, 0u64);
    let mut primitives = Vec::with_capacity(np as usize);
    let mut materials_ref = Vec::with_capacity(np as usize);
    let ext = limits.model_extent_m;
    for _ in 0..np {
        let material = c.u32le()?;
        let vc = c.u32le()?;
        let ic = c.u32le()?;
        verts += u64::from(vc);
        tris += u64::from(ic / 3);
        if vc == 0 || ic == 0 || ic % 3 != 0 || verts > limits.model_vertices_max || tris > limits.model_triangles_max {
            return Err(bad("vertex or index counts out of range".into()));
        }
        // Counts are bounded above, so these reads (and the vectors) are bounded too.
        let read3 = |c: &mut Cur<'_>, unit: bool| -> Result<Vec<[f32; 3]>, Reject> {
            let mut v = Vec::with_capacity(vc as usize);
            for _ in 0..vc {
                let p = [c.f32le()?, c.f32le()?, c.f32le()?];
                let ok = if unit {
                    p.iter().all(|x| x.is_finite()) && (len3(p) - 1.0).abs() <= 1e-3
                } else {
                    p.iter().all(|x| x.is_finite() && x.abs() <= ext)
                };
                if !ok {
                    return Err(Reject::new(r, "canonical model: bad position or normal"));
                }
                v.push(p);
            }
            Ok(v)
        };
        let positions = read3(&mut c, false)?;
        let normals = read3(&mut c, true)?;
        let mut uvs = Vec::with_capacity(vc as usize);
        for _ in 0..vc {
            let t = [c.f32le()?, c.f32le()?];
            if !t.iter().all(|x| x.is_finite() && x.abs() <= limits.model_uv_max) {
                return Err(bad("bad texture coordinate".into()));
            }
            uvs.push(t);
        }
        let mut indices = Vec::with_capacity(ic as usize);
        for _ in 0..ic {
            let i = c.u32le()?;
            if i >= vc {
                return Err(bad("index out of range".into()));
            }
            indices.push(i);
        }
        materials_ref.push(material);
        primitives.push(Primitive { material: (material != NONE).then_some(material), positions, normals, uvs, indices });
    }
    let nm = c.u32le()?;
    if nm > limits.model_materials_max {
        return Err(bad(format!("{nm} materials")));
    }
    if materials_ref.iter().any(|&m| m != NONE && m >= nm) {
        return Err(bad("primitive names a missing material".into()));
    }
    let mut raw_mats = Vec::with_capacity(nm as usize);
    for _ in 0..nm {
        let f = |c: &mut Cur<'_>| c.f32le();
        let base_color = [f(&mut c)?, f(&mut c)?, f(&mut c)?, f(&mut c)?];
        let metallic = f(&mut c)?;
        let roughness = f(&mut c)?;
        let emissive = [f(&mut c)?, f(&mut c)?, f(&mut c)?];
        let emissive_strength = f(&mut c)?;
        let normal_scale = f(&mut c)?;
        let occlusion_strength = f(&mut c)?;
        let alpha = c.u8()?;
        let alpha_cutoff = f(&mut c)?;
        let double_sided = c.u8()?;
        let unlit = c.u8()?;
        let mut slots = [None; 5];
        for s in slots.iter_mut() {
            let image = c.u32le()?;
            let codes = c.arr::<4>()?;
            if image == NONE {
                if codes != [0; 4] {
                    return Err(bad("empty texture slot with sampler bytes".into()));
                }
                continue;
            }
            let (Some(mag), Some(min), Some(ws), Some(wt)) = (
                MAGS.get(usize::from(codes[0])),
                MINS.get(usize::from(codes[1])),
                WRAPS.get(usize::from(codes[2])),
                WRAPS.get(usize::from(codes[3])),
            ) else {
                return Err(bad("bad sampler code".into()));
            };
            *s = Some(TextureRef { image, sampler: Sampler { mag: *mag, min: *min, wrap_s: *ws, wrap_t: *wt } });
        }
        let units = base_color.iter().chain(&[metallic, roughness, occlusion_strength, alpha_cutoff]).chain(&emissive).all(|v| v.is_finite() && (0.0..=1.0).contains(v));
        let ok = units
            && emissive_strength.is_finite()
            && (0.0..=limits.emissive_strength_max).contains(&emissive_strength)
            && normal_scale.is_finite()
            && normal_scale.abs() <= 100.0
            && alpha <= 2
            && double_sided <= 1
            && unlit <= 1;
        if !ok {
            return Err(bad("material value out of range".into()));
        }
        raw_mats.push(Material {
            base_color,
            metallic,
            roughness,
            emissive,
            emissive_strength,
            normal_scale,
            occlusion_strength,
            alpha_mode: [AlphaMode::Opaque, AlphaMode::Mask, AlphaMode::Blend][usize::from(alpha.min(2))],
            alpha_cutoff,
            double_sided: double_sided == 1,
            unlit: unlit == 1,
            base_color_texture: slots[0],
            metallic_roughness_texture: slots[1],
            normal_texture: slots[2],
            occlusion_texture: slots[3],
            emissive_texture: slots[4],
        });
    }
    let ni = c.u32le()?;
    if ni > limits.model_images_max {
        return Err(bad(format!("{ni} images")));
    }
    let mut images = Vec::with_capacity(ni as usize);
    let mut pixels = 0u64;
    for _ in 0..ni {
        let len = c.u64le()?;
        let len = usize::try_from(len).map_err(|_| bad("image length".into()))?;
        let rec = c.take(len)?;
        let img = image::load_canonical_record(rec, limits)?;
        pixels += u64::from(img.width) * u64::from(img.height);
        if pixels > limits.model_image_pixels_max {
            return Err(bad("too many image pixels".into()));
        }
        images.push(img);
    }
    c.finish(r)?;
    let slots_ok = raw_mats.iter().all(|m| {
        [m.base_color_texture, m.metallic_roughness_texture, m.normal_texture, m.occlusion_texture, m.emissive_texture]
            .iter()
            .flatten()
            .all(|t| t.image < ni)
    });
    if !slots_ok {
        return Err(bad("texture slot names a missing image".into()));
    }
    let real = compute_bounds(&primitives);
    if real.iter().flatten().map(|v| v.to_bits()).ne(bounds.iter().flatten().map(|v| v.to_bits())) {
        return Err(bad("stored bounds do not match the geometry".into()));
    }
    Ok(Model { bounds, primitives, materials: raw_mats, images })
}
