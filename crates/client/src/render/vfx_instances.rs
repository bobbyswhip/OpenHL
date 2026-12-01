//! Instanced mesh particles for the HL Niagara runtime (`crate::spellvfx`, owned by the polish
//! lead): the render-side half.
//!
//! The central hall's floating candles (and every other mesh-particle emitter) were rebuilt as a
//! fresh `Mesh` every frame with each particle's vertices transformed on the CPU: 31–41 ms of
//! main thread at ~3.2k particles (render-52 H, polish-11). Instead:
//! - a **template mesh** per (mesh section, capacity), built once: [`CAPACITY`] copies of the
//!   section's vertices, each vertex tagged with its copy's slot ([`ATTRIBUTE_VFX_SLOT`]);
//! - a fixed-size **instance storage buffer** per batch ([`instance_buffer`]): one
//!   [`VfxInstance`] per slot (Bevy-space model rows, colour, dynamic params, age / random),
//!   rewritten each frame with [`write_instances`]. The size never changes, so the render world
//!   writes it in place (`GpuShaderBuffer` reuses a same-size COPY_DST buffer) and the
//!   material's bind group stays valid; unused slots are zero (their copies collapse to a point
//!   and rasterize nothing).
//!
//! The per-frame CPU work drops from per vertex to per particle, no `Mesh` asset is created or
//! modified (so `mark_3d_meshes_as_changed_if_their_assets_changed` never walks every Mesh3d),
//! and the GPU transforms the vertices (`openhl::vfx_instance`, vfx_instances.wgsl).
//!
//! The spell material side (a `#[storage(9, read_only)]` binding of the batch's buffer, the
//! slot at vertex location 6 under `VFX_INSTANCED`, the transform in spellvfx.wgsl) is the
//! spellvfx owner's; this module only fixes the data contract.

use bevy::{
    asset::{RenderAssetUsages, uuid_handle},
    math::Affine3A,
    mesh::{Indices, MeshVertexAttribute, PrimitiveTopology, VertexAttributeValues},
    prelude::*,
    render::{render_resource::VertexFormat, storage::ShaderBuffer},
};

/// `openhl::vfx_instance` (vfx_instances.wgsl): the instance struct and its transform helpers.
pub const SHADER: Handle<Shader> = uuid_handle!("7e3c1b52-0d94-4a6f-b8e1-3f5a2c9d6e07");

/// Per-vertex slot index (which instance a template vertex belongs to).
pub const ATTRIBUTE_VFX_SLOT: MeshVertexAttribute = MeshVertexAttribute::new("OpenhlVfxSlot", 3_640_027_311, VertexFormat::Uint32);

/// Instances per template mesh / buffer. Larger batches split into several draws of the same
/// template. 256 copies of a ~200-vertex candle is ~51k vertices per draw, all but the used
/// slots degenerate.
pub const CAPACITY: u32 = 256;

/// One particle, as the vertex shader reads it (std430: 96 bytes, matches `VfxInstance` in
/// vfx_instances.wgsl). `model_*` are the rows of the Bevy-space affine model matrix:
/// `world = (row_x · (p, 1), row_y · (p, 1), row_z · (p, 1))`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VfxInstance {
    pub model_x: [f32; 4],
    pub model_y: [f32; 4],
    pub model_z: [f32; 4],
    /// Linear particle colour (`Color`).
    pub color: [f32; 4],
    /// `DynamicMaterial` parameters (was the per-vertex `ATTRIBUTE_DYN`).
    pub dynp: [f32; 4],
    /// `[NormalizedAge, per-particle random]` (was the per-vertex `ATTRIBUTE_UV_1`).
    pub uv1: [f32; 2],
    /// Two picked `DynamicMaterial1..3` channels (spellvfx stream A; the struct's former padding,
    /// zero unless set with [`VfxInstance::with_dynq`]).
    pub dynq: [f32; 2],
}

/// Bytes per instance in the storage buffer.
pub const INSTANCE_BYTES: usize = 96;

impl VfxInstance {
    /// From a Bevy-space model transform.
    pub fn new(model: Affine3A, color: Vec4, dynp: Vec4, uv1: Vec2) -> Self {
        let m = Mat4::from(model);
        let row = |r: Vec4| r.to_array();
        Self { model_x: row(m.row(0)), model_y: row(m.row(1)), model_z: row(m.row(2)), color: color.to_array(), dynp: dynp.to_array(), uv1: uv1.to_array(), dynq: [0.0; 2] }
    }

    /// Sets the two picked dynamic-parameter channels (the last 8 bytes of the 96-byte entry).
    pub fn with_dynq(mut self, dynq: [f32; 2]) -> Self {
        self.dynq = dynq;
        self
    }

    fn write(&self, out: &mut [u8]) {
        let mut f = [0f32; INSTANCE_BYTES / 4];
        f[0..4].copy_from_slice(&self.model_x);
        f[4..8].copy_from_slice(&self.model_y);
        f[8..12].copy_from_slice(&self.model_z);
        f[12..16].copy_from_slice(&self.color);
        f[16..20].copy_from_slice(&self.dynp);
        f[20..22].copy_from_slice(&self.uv1);
        f[22..24].copy_from_slice(&self.dynq);
        for (i, x) in f.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&x.to_le_bytes());
        }
    }
}

/// One mesh section's geometry (Bevy space, the batch mesh's local frame).
pub struct SectionGeometry<'a> {
    pub positions: &'a [[f32; 3]],
    pub normals: &'a [[f32; 3]],
    pub uv0: &'a [[f32; 2]],
    pub indices: &'a [u32],
}

/// The template mesh: `capacity` copies of the section, copy `k`'s vertices tagged with slot `k`.
/// Build once per (section, capacity) and keep the handle; never modify it.
pub fn template_mesh(g: &SectionGeometry, capacity: u32) -> Mesh {
    let nv = g.positions.len();
    let k = capacity as usize;
    let mut pos = Vec::with_capacity(nv * k);
    let mut nrm = Vec::with_capacity(nv * k);
    let mut uv = Vec::with_capacity(nv * k);
    let mut slot = Vec::with_capacity(nv * k);
    let mut idx = Vec::with_capacity(g.indices.len() * k);
    for s in 0..k {
        pos.extend_from_slice(g.positions);
        nrm.extend((0..nv).map(|i| g.normals.get(i).copied().unwrap_or([0.0, 1.0, 0.0])));
        uv.extend((0..nv).map(|i| g.uv0.get(i).copied().unwrap_or([0.0, 0.0])));
        slot.extend(std::iter::repeat_n(s as u32, nv));
        let base = (s * nv) as u32;
        idx.extend(g.indices.iter().map(|i| base + i));
    }
    let mut m = Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::RENDER_WORLD);
    m.insert_attribute(Mesh::ATTRIBUTE_POSITION, pos);
    m.insert_attribute(Mesh::ATTRIBUTE_NORMAL, nrm);
    m.insert_attribute(Mesh::ATTRIBUTE_UV_0, uv);
    m.insert_attribute(ATTRIBUTE_VFX_SLOT, VertexAttributeValues::Uint32(slot));
    m.insert_indices(Indices::U32(idx));
    m
}

/// A batch's instance buffer: `capacity` zeroed instances (STORAGE | COPY_DST, Bevy's default).
/// Keep it for the batch's lifetime; only [`write_instances`] into it. Main + render world: a
/// RENDER_WORLD-only asset leaves the main world after its first extraction, and `get_mut` would
/// find nothing to write into the next frame.
pub fn instance_buffer(capacity: u32) -> ShaderBuffer {
    ShaderBuffer::new(&vec![0u8; capacity as usize * INSTANCE_BYTES], RenderAssetUsages::default())
}

/// Writes `instances` into the buffer's slots (at most its capacity) and zeroes the rest, keeping
/// the size. Returns how many were written.
pub fn write_instances(buf: &mut ShaderBuffer, instances: &[VfxInstance]) -> usize {
    let Some(data) = buf.data.as_mut() else { return 0 };
    let cap = data.len() / INSTANCE_BYTES;
    let n = instances.len().min(cap);
    for (i, inst) in instances[..n].iter().enumerate() {
        inst.write(&mut data[i * INSTANCE_BYTES..(i + 1) * INSTANCE_BYTES]);
    }
    data[n * INSTANCE_BYTES..].fill(0);
    n
}

pub struct VfxInstancesPlugin;

impl Plugin for VfxInstancesPlugin {
    fn build(&self, app: &mut App) {
        if let Some(mut shaders) = app.world_mut().get_resource_mut::<Assets<Shader>>()
            && let Err(e) = shaders.insert(&SHADER, Shader::from_wgsl(include_str!("vfx_instances.wgsl"), "openhl/render/vfx_instances.wgsl"))
        {
            error!("render: could not register vfx_instances.wgsl: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tri() -> ([[f32; 3]; 3], [[f32; 3]; 3], [[f32; 2]; 3], [u32; 3]) {
        ([[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]], [[0.0, 0.0, 1.0]; 3], [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]], [0, 1, 2])
    }

    #[test]
    fn template_copies_carry_their_slot() {
        let (p, n, uv, ix) = tri();
        let m = template_mesh(&SectionGeometry { positions: &p, normals: &n, uv0: &uv, indices: &ix }, 4);
        assert_eq!(m.count_vertices(), 12);
        let Some(VertexAttributeValues::Uint32(slot)) = m.attribute(ATTRIBUTE_VFX_SLOT) else { panic!("slot attribute") };
        assert_eq!(slot, &vec![0, 0, 0, 1, 1, 1, 2, 2, 2, 3, 3, 3]);
        let Some(Indices::U32(i)) = m.indices() else { panic!("indices") };
        assert_eq!(&i[9..], &[9, 10, 11], "copy 3 indexes its own vertices");
    }

    #[test]
    fn instances_write_in_place_and_zero_the_rest() {
        let mut buf = instance_buffer(4);
        let size = buf.data.as_ref().unwrap().len();
        assert_eq!(size, 4 * INSTANCE_BYTES);
        let a = VfxInstance::new(Affine3A::from_translation(Vec3::new(1.0, 2.0, 3.0)), Vec4::ONE, Vec4::splat(0.5), Vec2::new(0.25, 0.75));
        assert_eq!(write_instances(&mut buf, &[a, a, a, a, a]), 4, "capped at capacity");
        assert_eq!(write_instances(&mut buf, &[a]), 1);
        let d = buf.data.as_ref().unwrap();
        assert_eq!(d.len(), size, "the size never changes (in-place GPU writes)");
        let f = |o: usize| f32::from_le_bytes(d[o * 4..o * 4 + 4].try_into().unwrap());
        // Row x = (1, 0, 0, tx): translation in the 4th component of each row.
        assert_eq!((f(0), f(3), f(7), f(11)), (1.0, 1.0, 2.0, 3.0));
        assert_eq!((f(20), f(21)), (0.25, 0.75));
        assert!(d[INSTANCE_BYTES..].iter().all(|b| *b == 0), "unused slots are zero (degenerate)");
    }

    #[test]
    fn wgsl_struct_matches_the_rust_layout() {
        let src = include_str!("vfx_instances.wgsl");
        let module = naga::front::wgsl::parse_str(&src.replace("#define_import_path openhl::vfx_instance", "")).expect("vfx_instances.wgsl parses");
        let ty = module.types.iter().find(|(_, t)| t.name.as_deref() == Some("VfxInstance")).expect("VfxInstance struct").1;
        let naga::TypeInner::Struct { span, .. } = ty.inner else { panic!("struct") };
        assert_eq!(span as usize, INSTANCE_BYTES);
    }
}
