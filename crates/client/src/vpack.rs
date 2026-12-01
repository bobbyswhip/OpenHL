//! Packed vertex formats (docs/design/hl-pipeline-parity.md §5 item 3, §7.1).
//!
//! UE cooks a static-mesh vertex as a 12 B position, an 8 B packed tangent frame (two 8-bit
//! `FPackedNormal`s) and 4 B per half-precision UV set: 24–28 B. Bevy's glTF loader decodes all of
//! it to f32 (56–60 B with our unified UV1), which made the mesh slabs ~1 GB larger than HL's for
//! the same meshes.
//!
//! This module re-encodes a mesh's attributes in place, keeping the attribute *ids* (so Bevy's
//! pipelines, shader defs and our own specialisations still find `ATTRIBUTE_NORMAL` etc.) and
//! changing only their formats. The GPU's vertex fetch converts normalised / half formats to
//! `f32` for free, and WebGPU / wgpu only require the shader input's scalar kind to match the
//! format (`vec3<f32>` may read a 4-component `snorm16x4`), so **no shader decodes anything**:
//! every pipeline — Bevy's PBR, prepass and shadow passes, our layers / surfaces / wind / terrain
//! / grass / spell-VFX ones — reads the same `vec3<f32>` / `vec4<f32>` / `vec2<f32>` as before.
//!
//! - normal: `snorm16x4` (8 B, w = 0) — or `snorm8x4` (4 B) with `OPENHL_PACKED_VERTICES=ue8`
//!   (UE's own precision: HL's source normals *are* 8-bit `FPackedNormal`s, see
//!   `hlassets::decode::staticmesh::unpack_normal`);
//! - tangent: `snorm16x4` (8 B; w = ±1 is exact) — or `snorm8x4` with `ue8`;
//! - UV0 / UV1: `float16x2` (4 B) only when **every** value of both sets round-trips exactly
//!   through f16. HL cooks half UVs unless a mesh asked for full precision
//!   (`bUseFullPrecisionUVs`), so the exporter's f32 UVs are almost always exact halves (434
//!   sampled world primitives: 431 UV0 and 434 UV1 sets exact); the full-precision ones (large
//!   tiling ranges, lightmap-style UVs) keep f32. Lossless by construction: no UV swimming.
//! - positions stay f32: a per-mesh quantisation would need a decode (and a per-mesh scale) in
//!   every vertex shader, and big castle meshes span hundreds of metres.
//! - vertex colours are already `unorm8x4` (`layers::ATTRIBUTE_HL_VC`).
//!
//! Main-world readers of these attributes (texture-streaming UV density, the translucent merge,
//! grass, paths, the UV1 unification) go through [`read_f2`] / [`read_f3`] / [`read_f4`], which
//! accept both encodings.
//!
//! Switches: `OPENHL_PACKED_VERTICES` unset/`ue8` (default since RC30: snorm8 frame + exact half
//! UVs, UE's 28 B vertex), `=1` (snorm16 frame), `=0` (f32 as before); `OPENHL_PACKED_UV=0` keeps
//! f32 UVs.

use bevy::{
    mesh::{MeshVertexAttribute, VertexAttributeValues as V, VertexFormat},
    prelude::*,
};

/// Normal frame encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Frame {
    /// f32 as Bevy loads it (packing off).
    F32,
    /// `snorm16x4` normal and tangent.
    Snorm16,
    /// `snorm8x4` normal and tangent (UE's `FPackedNormal` precision).
    Snorm8,
}

/// `OPENHL_PACKED_VERTICES`: `0`/`off` → [`Frame::F32`], `1` → [`Frame::Snorm16`], else
/// [`Frame::Snorm8`] (default since RC30; validated in docs/design/hl-pipeline-parity.md §7.5–7.7).
pub fn frame() -> Frame {
    static F: std::sync::OnceLock<Frame> = std::sync::OnceLock::new();
    *F.get_or_init(|| frame_from(std::env::var("OPENHL_PACKED_VERTICES").ok().as_deref()))
}

fn frame_from(v: Option<&str>) -> Frame {
    match v.map(str::trim) {
        Some("0" | "off" | "f32") => Frame::F32,
        Some("1" | "on" | "16" | "snorm16") => Frame::Snorm16,
        // Default (and `ue8`): UE's own precision, −706 MiB of vertex slabs in the per-switch A/B.
        _ => Frame::Snorm8,
    }
}

/// `OPENHL_PACKED_UV=0` keeps f32 UVs (only meaningful while packing is on).
pub fn half_uvs() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_PACKED_UV").map_or(true, |v| v != "0")) && frame() != Frame::F32
}

const fn with_format(a: MeshVertexAttribute, format: VertexFormat) -> MeshVertexAttribute {
    MeshVertexAttribute { format, ..a }
}

pub const NORMAL_S16: MeshVertexAttribute = with_format(Mesh::ATTRIBUTE_NORMAL, VertexFormat::Snorm16x4);
pub const NORMAL_S8: MeshVertexAttribute = with_format(Mesh::ATTRIBUTE_NORMAL, VertexFormat::Snorm8x4);
pub const TANGENT_S16: MeshVertexAttribute = with_format(Mesh::ATTRIBUTE_TANGENT, VertexFormat::Snorm16x4);
pub const TANGENT_S8: MeshVertexAttribute = with_format(Mesh::ATTRIBUTE_TANGENT, VertexFormat::Snorm8x4);
pub const UV0_F16: MeshVertexAttribute = with_format(Mesh::ATTRIBUTE_UV_0, VertexFormat::Float16x2);
pub const UV1_F16: MeshVertexAttribute = with_format(Mesh::ATTRIBUTE_UV_1, VertexFormat::Float16x2);

fn s16(x: f32) -> i16 {
    (x.clamp(-1.0, 1.0) * 32767.0).round() as i16
}
fn s8(x: f32) -> i8 {
    (x.clamp(-1.0, 1.0) * 127.0).round() as i8
}
fn un16(x: i16) -> f32 {
    (x as f32 / 32767.0).max(-1.0)
}
fn un8(x: i8) -> f32 {
    (x as f32 / 127.0).max(-1.0)
}

/// An attribute's values as `[f32; 2]` (f32 or half encodings).
pub fn read_f2(m: &Mesh, a: MeshVertexAttribute) -> Option<Vec<[f32; 2]>> {
    decode_f2(m.attribute(a.id)?)
}

pub fn decode_f2(v: &V) -> Option<Vec<[f32; 2]>> {
    match v {
        V::Float32x2(v) => Some(v.clone()),
        V::Float16x2(v) => Some(v.iter().map(|h| [h[0].to_f32(), h[1].to_f32()]).collect()),
        _ => None,
    }
}

/// An attribute's values as `[f32; 3]` (f32 or snorm encodings; the w of a 4-wide snorm dropped).
pub fn read_f3(m: &Mesh, a: MeshVertexAttribute) -> Option<Vec<[f32; 3]>> {
    match m.attribute(a.id)? {
        V::Float32x3(v) => Some(v.clone()),
        V::Snorm16x4(v) => Some(v.iter().map(|n| [un16(n[0]), un16(n[1]), un16(n[2])]).collect()),
        V::Snorm8x4(v) => Some(v.iter().map(|n| [un8(n[0]), un8(n[1]), un8(n[2])]).collect()),
        _ => None,
    }
}

/// An attribute's values as `[f32; 4]` (f32 or snorm encodings).
pub fn read_f4(m: &Mesh, a: MeshVertexAttribute) -> Option<Vec<[f32; 4]>> {
    match m.attribute(a.id)? {
        V::Float32x4(v) => Some(v.clone()),
        V::Snorm16x4(v) => Some(v.iter().map(|n| [un16(n[0]), un16(n[1]), un16(n[2]), un16(n[3])]).collect()),
        V::Snorm8x4(v) => Some(v.iter().map(|n| [un8(n[0]), un8(n[1]), un8(n[2]), un8(n[3])]).collect()),
        _ => None,
    }
}

/// The f16 encoding of `uv` if every component round-trips exactly (else `None`).
pub fn exact_half(uv: &[[f32; 2]]) -> Option<Vec<[half::f16; 2]>> {
    let mut out = Vec::with_capacity(uv.len());
    for p in uv {
        let h = [half::f16::from_f32(p[0]), half::f16::from_f32(p[1])];
        // (`==`: NaN never matches, so a NaN keeps f32; ±0 round-trip with their sign.)
        if h[0].to_f32() != p[0] || h[1].to_f32() != p[1] {
            return None;
        }
        out.push(h);
    }
    Some(out)
}

/// Bytes per vertex of a mesh's interleaved vertex buffer.
pub fn stride(m: &Mesh) -> u64 {
    m.attributes().map(|(a, _)| a.format.size()).sum()
}

/// Re-encodes `m` with the switch's formats (no-op when packing is off). Returns the vertex
/// stride before and after.
pub fn pack(m: &mut Mesh) -> (u64, u64) {
    pack_with(m, frame(), half_uvs())
}

pub fn pack_with(m: &mut Mesh, frame: Frame, half: bool) -> (u64, u64) {
    let before = stride(m);
    if frame != Frame::F32 {
        let nrm = match m.attribute(Mesh::ATTRIBUTE_NORMAL) {
            Some(V::Float32x3(v)) => Some(v.clone()),
            _ => None,
        };
        if let Some(n) = nrm {
            match frame {
                Frame::Snorm8 => m.insert_attribute(NORMAL_S8, V::Snorm8x4(n.iter().map(|n| [s8(n[0]), s8(n[1]), s8(n[2]), 0]).collect())),
                _ => m.insert_attribute(NORMAL_S16, V::Snorm16x4(n.iter().map(|n| [s16(n[0]), s16(n[1]), s16(n[2]), 0]).collect())),
            }
        }
        let tan = match m.attribute(Mesh::ATTRIBUTE_TANGENT) {
            Some(V::Float32x4(v)) => Some(v.clone()),
            _ => None,
        };
        if let Some(t) = tan {
            // w is the bitangent sign: exactly ±1 in both encodings.
            let w = |w: f32| if w < 0.0 { -1.0 } else { 1.0 };
            match frame {
                Frame::Snorm8 => m.insert_attribute(TANGENT_S8, V::Snorm8x4(t.iter().map(|t| [s8(t[0]), s8(t[1]), s8(t[2]), s8(w(t[3]))]).collect())),
                _ => m.insert_attribute(TANGENT_S16, V::Snorm16x4(t.iter().map(|t| [s16(t[0]), s16(t[1]), s16(t[2]), s16(w(t[3]))]).collect())),
            }
        }
    }
    if half {
        // Both sets or neither: one fewer vertex layout (pipelines, slabs) per mesh family.
        let uv0 = match m.attribute(Mesh::ATTRIBUTE_UV_0) {
            Some(V::Float32x2(v)) => Some(v.clone()),
            _ => None,
        };
        let uv1 = match m.attribute(Mesh::ATTRIBUTE_UV_1) {
            Some(V::Float32x2(v)) => Some(v.clone()),
            Some(_) => None,
            None => Some(vec![]),
        };
        if let (Some(u0), Some(u1)) = (uv0, uv1)
            && let (Some(h0), Some(h1)) = (exact_half(&u0), exact_half(&u1))
        {
            m.insert_attribute(UV0_F16, V::Float16x2(h0));
            if m.contains_attribute(Mesh::ATTRIBUTE_UV_1) {
                m.insert_attribute(UV1_F16, V::Float16x2(h1));
            }
        }
    }
    (before, stride(m))
}

/// Inserts `values` (any encoding) under `a`'s id with the matching format: e.g. the UV1
/// unification copies UV0 whatever its encoding.
pub fn insert_as(m: &mut Mesh, a: MeshVertexAttribute, values: V) {
    let format = VertexFormat::from(&values);
    m.insert_attribute(with_format(a, format), values);
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::{asset::RenderAssetUsages, mesh::PrimitiveTopology};

    fn mesh(uv0: Vec<[f32; 2]>, uv1: Option<Vec<[f32; 2]>>) -> Mesh {
        let n = uv0.len();
        let mut m = Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::default());
        m.insert_attribute(Mesh::ATTRIBUTE_POSITION, vec![[1.0f32, 2.0, 3.0]; n]);
        let nrm: Vec<[f32; 3]> = (0..n).map(|i| Vec3::new(i as f32 * 0.37 - 0.5, 0.8, 0.31 * i as f32).normalize().to_array()).collect();
        m.insert_attribute(Mesh::ATTRIBUTE_NORMAL, nrm);
        m.insert_attribute(Mesh::ATTRIBUTE_TANGENT, (0..n).map(|i| [0.6, 0.0, -0.8, if i % 2 == 0 { 1.0 } else { -1.0 }]).collect::<Vec<[f32; 4]>>());
        m.insert_attribute(Mesh::ATTRIBUTE_UV_0, uv0);
        if let Some(u) = uv1 {
            m.insert_attribute(Mesh::ATTRIBUTE_UV_1, u);
        }
        m
    }

    #[test]
    fn switch_values() {
        assert_eq!(frame_from(None), Frame::Snorm8);
        assert_eq!(frame_from(Some("1")), Frame::Snorm16);
        assert_eq!(frame_from(Some("0")), Frame::F32);
        assert_eq!(frame_from(Some("ue8")), Frame::Snorm8);
    }

    #[test]
    fn stride_is_halved_and_layout_keeps_ids() {
        // HL's cooked UVs are halves: 0.25, 3.5, 0.0009765625 (2^-10) are all exact.
        let uv = vec![[0.25, 3.5], [0.0009765625, 1.0], [-2.0, 0.5]];
        let mut m = mesh(uv.clone(), Some(uv.clone()));
        let (before, after) = pack_with(&mut m, Frame::Snorm16, true);
        assert_eq!(before, 12 + 12 + 8 + 8 + 16);
        assert_eq!(after, 12 + 8 + 4 + 4 + 8);
        let mut u = mesh(uv.clone(), Some(uv.clone()));
        assert_eq!(pack_with(&mut u, Frame::Snorm8, true).1, 12 + 4 + 4 + 4 + 4, "UE's 28 B static vertex");
        // Same attribute ids: Bevy's pipelines still find them.
        for a in [Mesh::ATTRIBUTE_POSITION, Mesh::ATTRIBUTE_NORMAL, Mesh::ATTRIBUTE_TANGENT, Mesh::ATTRIBUTE_UV_0, Mesh::ATTRIBUTE_UV_1] {
            assert!(m.contains_attribute(a.id), "{}", a.name);
        }
        let layout = m.get_mesh_vertex_buffer_layout(&mut Default::default());
        let l = layout.0.get_layout(&[Mesh::ATTRIBUTE_NORMAL.at_shader_location(1), Mesh::ATTRIBUTE_UV_0.at_shader_location(2)]).unwrap();
        assert_eq!(l.attributes[0].format, VertexFormat::Snorm16x4);
        assert_eq!(l.attributes[1].format, VertexFormat::Float16x2);
        assert_eq!(l.array_stride, 36);
        // The offsets stay 4-byte aligned (WebGPU / Vulkan).
        assert!(l.attributes.iter().all(|a| a.offset % 4 == 0));
        // UVs are bit-exact.
        assert_eq!(read_f2(&m, Mesh::ATTRIBUTE_UV_0).unwrap(), uv);
        assert_eq!(read_f2(&m, Mesh::ATTRIBUTE_UV_1).unwrap(), uv);
    }

    #[test]
    fn frame_round_trips_within_quantisation() {
        let uv = vec![[0.5, 0.5]; 6];
        let src = mesh(uv.clone(), None);
        let n0 = read_f3(&src, Mesh::ATTRIBUTE_NORMAL).unwrap();
        let t0 = read_f4(&src, Mesh::ATTRIBUTE_TANGENT).unwrap();
        for (frame, tol) in [(Frame::Snorm16, 1.0 / 32767.0), (Frame::Snorm8, 1.0 / 127.0)] {
            let mut m = src.clone();
            pack_with(&mut m, frame, true);
            let n = read_f3(&m, Mesh::ATTRIBUTE_NORMAL).unwrap();
            let t = read_f4(&m, Mesh::ATTRIBUTE_TANGENT).unwrap();
            for (a, b) in n0.iter().zip(&n) {
                for k in 0..3 {
                    assert!((a[k] - b[k]).abs() <= tol * 0.51, "{frame:?} normal {a:?} vs {b:?}");
                }
            }
            for (a, b) in t0.iter().zip(&t) {
                assert_eq!(a[3], b[3], "bitangent sign exact");
            }
            // No UV1 on the source: none added.
            assert!(!m.contains_attribute(Mesh::ATTRIBUTE_UV_1));
            assert_eq!(read_f2(&m, Mesh::ATTRIBUTE_UV_0).unwrap(), uv);
        }
    }

    #[test]
    fn inexact_uvs_keep_f32() {
        // A full-precision UV (1/3 is not a half) keeps both sets f32 (one layout per mesh).
        let mut m = mesh(vec![[1.0 / 3.0, 0.0], [0.5, 0.5], [0.0, 1.0]], Some(vec![[0.5, 0.5]; 3]));
        pack_with(&mut m, Frame::Snorm16, true);
        assert!(matches!(m.attribute(Mesh::ATTRIBUTE_UV_0), Some(V::Float32x2(_))));
        assert!(matches!(m.attribute(Mesh::ATTRIBUTE_UV_1), Some(V::Float32x2(_))));
        // Large tiling ranges are fine when exact (HL cooks them as halves too).
        let mut big = mesh(vec![[30.984375, -12.0], [0.0, 1.0], [0.5, 0.25]], None);
        pack_with(&mut big, Frame::Snorm16, true);
        assert!(matches!(big.attribute(Mesh::ATTRIBUTE_UV_0), Some(V::Float16x2(_))));
        assert!(exact_half(&[[70000.0, 0.0]]).is_none(), "out of f16 range");
    }

    #[test]
    fn off_is_a_no_op_and_insert_as_follows_the_encoding() {
        let uv = vec![[0.25, 0.75]; 3];
        let mut m = mesh(uv.clone(), None);
        let (b, a) = pack_with(&mut m, Frame::F32, false);
        assert_eq!(a, b);
        pack_with(&mut m, Frame::Snorm16, true);
        let v = m.attribute(Mesh::ATTRIBUTE_UV_0).unwrap().clone();
        insert_as(&mut m, Mesh::ATTRIBUTE_UV_1, v);
        assert!(matches!(m.attribute(Mesh::ATTRIBUTE_UV_1), Some(V::Float16x2(_))));
        assert_eq!(read_f2(&m, Mesh::ATTRIBUTE_UV_1).unwrap(), uv);
    }
}
