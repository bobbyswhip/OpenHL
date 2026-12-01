//! `UStaticMesh` (UE4.27 cooked, HL build) → every LOD's render data, material
//! slots, bounds, screen sizes and the BodySetup reference.
//!
//! Native layout after the tagged properties (CUE4Parse `UStaticMesh`,
//! `FStaticMeshRenderData`, `FStaticMeshLODResources`, reimplemented):
//! strip flags · bCooked · BodySetup · NavCollision · LightingGuid · Sockets ·
//! render data (LODs, inlined count, distance fields, bounds, screen sizes —
//! HL adds 8 bytes after each) · occluder data · speedtree flag · StaticMaterials.

use anyhow::{Context, Result, bail, ensure};

use super::bulk;
use crate::props::Value;
use crate::provider::Provider;
use crate::reader::Reader;
use crate::zen::{ObjRef, Object, PackageHeader};

#[derive(Clone, Debug, Default)]
pub struct Section {
    pub material_index: i32,
    pub first_index: u32,
    pub num_triangles: u32,
    pub min_vertex: u32,
    pub max_vertex: u32,
    pub enable_collision: bool,
    pub cast_shadow: bool,
}

#[derive(Clone, Debug, Default)]
pub struct MeshLod {
    /// Source LOD index in the asset.
    pub index: u32,
    pub sections: Vec<Section>,
    pub positions: Vec<[f32; 3]>,
    /// Tangent X (xyz, w) and tangent Z = normal (xyz, w = binormal sign), UE space, decoded.
    pub tangent_x: Vec<[f32; 4]>,
    pub tangent_z: Vec<[f32; 4]>,
    /// Packed 8-bit tangents as CUE4Parse sees them (dedup emulation for verification).
    pub packed_x: Vec<u32>,
    pub packed_z: Vec<u32>,
    pub uvs: Vec<Vec<[f32; 2]>>,
    pub colors: Option<Vec<[u8; 4]>>,
    pub indices: Vec<u32>,
    pub high_precision_tangents: bool,
    pub full_precision_uvs: bool,
    /// Where the buffers came from ("inline", "bulk", "optional", ...).
    pub source: &'static str,
}

impl MeshLod {
    pub fn triangles(&self) -> usize {
        self.indices.len() / 3
    }
}

#[derive(Clone, Debug)]
pub struct StaticMaterial {
    pub slot_name: String,
    pub material: ObjRef,
    /// Object name of the material (glTF material name / sidecar slot name), "" if none.
    pub material_name: String,
    pub material_path: Option<String>,
}

#[derive(Clone, Debug)]
pub struct StaticMesh {
    pub path: String,
    pub name: String,
    pub lods: Vec<MeshLod>,
    /// Render bounds (UE cm, mesh local).
    pub origin: [f32; 3],
    pub extent: [f32; 3],
    pub radius: f32,
    pub screen_sizes: Vec<f32>,
    pub materials: Vec<StaticMaterial>,
    pub body_setup: ObjRef,
    /// LODs whose data could not be read (index, reason); `lods` holds the rest.
    pub skipped_lods: Vec<(u32, String)>,
}

/// Decodes the main `StaticMesh` export of a package (all LODs).
pub fn decode(p: &Provider, path: &str) -> Result<StaticMesh> {
    let h = p.header_by_path(path)?;
    let idx = h.main_export().context("no exports")?;
    let class = p.class_name(&h, idx);
    ensure!(class == "StaticMesh", "{path}: main export is a {class}, not a StaticMesh");
    let o = Object::load(p, h.clone(), idx)?;
    decode_object(p, &o)
}

pub fn decode_object(p: &Provider, o: &Object) -> Result<StaticMesh> {
    decode_with(p, o, true)
}

/// Bounds, slots, screen sizes and BodySetup only: streamed (bulk) LOD buffers
/// are not fetched (their LODs come back with empty buffers).
pub fn decode_summary(p: &Provider, path: &str) -> Result<StaticMesh> {
    let h = p.header_by_path(path)?;
    let idx = h.main_export().context("no exports")?;
    let class = p.class_name(&h, idx);
    ensure!(class == "StaticMesh", "{path}: main export is a {class}, not a StaticMesh");
    let o = Object::load(p, h, idx)?;
    decode_with(p, &o, false)
}

pub fn decode_with(p: &Provider, o: &Object, buffers: bool) -> Result<StaticMesh> {
    let h = &o.header;
    let bytes = &o.bytes[..];
    let mut r = Reader::at(bytes, o.native_pos);
    let (_global_strip, _class_strip) = (r.u8()?, r.u8()?);
    let cooked = r.bool32()?;
    ensure!(cooked, "static mesh is not cooked");
    let body_setup = o.resolve(p, r.i32()?);
    let _nav = r.i32()?;
    r.skip(16)?; // LightingGuid
    let sockets = r.count(4)?;
    r.skip(sockets * 4)?;

    // --- FStaticMeshRenderData
    let nlods = r.count(8)?;
    let mut lods = vec![];
    let mut skipped_lods = vec![];
    for i in 0..nlods {
        match read_lod(p, h, bytes, &mut r, buffers).with_context(|| format!("LOD{i}"))? {
            LodRead::Ok(mut l) => {
                l.index = i as u32;
                lods.push(*l);
            }
            LodRead::Skipped(why) => skipped_lods.push((i as u32, why)),
        }
    }
    let _num_inlined = r.u8()?;
    let (g, c) = (r.u8()?, r.u8()?);
    let df_stripped = g & 2 != 0 || c & 1 != 0;
    if !df_stripped {
        for _ in 0..nlods {
            if r.bool32()? {
                skip_distance_field(&mut r)?;
            }
        }
    }
    let origin = r.vec3()?;
    let extent = r.vec3()?;
    let radius = r.f32()?;
    ensure!(extent.iter().all(|e| e.is_finite() && *e >= 0.0) && radius.is_finite(), "implausible bounds {extent:?}/{radius}");
    let _share_lighting = r.bool32()?;
    let mut screen_sizes = Vec::with_capacity(8);
    for _ in 0..8 {
        let cooked = r.bool32()?;
        screen_sizes.push(r.f32()?);
        if !cooked {
            let n = r.count(12)?;
            r.skip(n * 12)?;
        }
        r.skip(8)?; // HL-specific
    }
    // Occluder data (UE4.20..5.0, cooked).
    if r.bool32()? {
        let n = r.count(12)?;
        r.skip(n * 12)?;
        let n = r.count(2)?;
        r.skip(n * 2)?;
    }
    let speedtree = r.bool32()?;
    // StaticMaterials: native array (what CUE4Parse / hlconv use), else the tagged one.
    let mut materials = vec![];
    if !speedtree && let Ok(n) = r.count(4 + 8 + 24) {
        for _ in 0..n {
            let mi = r.i32()?;
            let slot = crate::props::read_fname(&mut r, &h.names)?;
            r.skip(24)?; // FMeshUVChannelInfo
            materials.push((slot, o.resolve(p, mi)));
        }
    }
    if materials.is_empty()
        && let Some(arr) = o.props.array("StaticMaterials")
    {
        for v in arr {
            if let Value::Struct { props, .. } = v {
                let slot = props.name("MaterialSlotName").unwrap_or("None").to_owned();
                let mi = props.object("MaterialInterface").map_or(ObjRef::Null, |i| o.resolve(p, i));
                materials.push((slot, mi));
            }
        }
    }
    let materials = materials
        .into_iter()
        .map(|(slot_name, material)| {
            let material_name = p.obj_name(material).unwrap_or_default();
            let material_path = p.obj_package_path(material);
            StaticMaterial { slot_name, material, material_name, material_path }
        })
        .collect();
    Ok(StaticMesh {
        path: h.path.clone(),
        name: o.name().to_owned(),
        lods,
        origin,
        extent,
        radius,
        screen_sizes,
        materials,
        body_setup,
        skipped_lods,
    })
}

enum LodRead {
    Ok(Box<MeshLod>),
    Skipped(String),
}

fn read_lod(p: &Provider, h: &PackageHeader, bytes: &[u8], r: &mut Reader, buffers: bool) -> Result<LodRead> {
    let (g, _c) = (r.u8()?, r.u8()?);
    let n = r.count(28)?;
    let mut sections = Vec::with_capacity(n);
    for _ in 0..n {
        sections.push(Section {
            material_index: r.i32()?,
            first_index: r.u32()?,
            num_triangles: r.u32()?,
            min_vertex: r.u32()?,
            max_vertex: r.u32()?,
            enable_collision: r.bool32()?,
            cast_shadow: r.bool32()?,
        });
        let _force_opaque = r.bool32()?;
        let _visible_in_rt = r.bool32()?;
    }
    let _max_deviation = r.f32()?;
    let cooked_out = r.bool32()?;
    let inlined = r.bool32()?;
    let mut out = MeshLod { sections, ..Default::default() };
    let mut result = None;
    if g & 2 == 0 && !cooked_out {
        if inlined {
            read_buffers(r, &mut out)?;
            out.source = "inline";
            result = Some(Ok(()));
        } else {
            let b = bulk::read_header(r, h)?;
            out.source = b.where_();
            result = Some(if !buffers {
                Ok(())
            } else {
                match bulk::read_payload(p, h, &b, bytes) {
                    Ok(data) if !data.is_empty() => read_buffers(&mut Reader::new(&data), &mut out),
                    Ok(_) => Err(anyhow::anyhow!("empty LOD bulk data")),
                    Err(e) => Err(e),
                }
            });
            // DepthOnlyNumTriangles + packed flags, then buffer size metadata.
            r.skip(8 + 4 * 4 + 2 * 4 + 2 * 4 + 5 * 2 * 4 + 2 * 4)?;
        }
        r.skip(12)?; // FStaticMeshBuffersSize
    }
    Ok(match result {
        None => LodRead::Skipped(if cooked_out { "cooked out".into() } else { "stripped".into() }),
        Some(Ok(())) => LodRead::Ok(Box::new(out)),
        Some(Err(e)) => LodRead::Skipped(format!("{e:#}")),
    })
}

fn read_index_buffer(r: &mut Reader) -> Result<Vec<u32>> {
    let is32 = r.bool32()?;
    let (_esz, _n, data) = r.bulk_array()?;
    let _expand = r.bool32()?;
    Ok(if is32 {
        data.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect()
    } else {
        data.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c) as u32).collect()
    })
}

fn skip_index_buffer(r: &mut Reader) -> Result<()> {
    r.bool32()?;
    r.bulk_array()?;
    r.bool32()?;
    Ok(())
}

/// `FStaticMeshLODResources::SerializeBuffers` (4.27).
fn read_buffers(r: &mut Reader, out: &mut MeshLod) -> Result<()> {
    let (g, c) = (r.u8()?, r.u8()?);
    out.positions = read_positions(r)?;
    read_vertex_buffer(r, out)?;

    // Colours.
    let (cg, _cc) = (r.u8()?, r.u8()?);
    let _cstride = r.i32()?;
    let ncol = r.i32()? as usize;
    if cg & 2 == 0 && ncol > 0 {
        let (csz, cn, cdata) = r.bulk_array()?;
        ensure!(csz == 4 && cn == ncol, "colour buffer {csz}x{cn}");
        // FColor memory order is B, G, R, A.
        out.colors = Some(cdata.as_chunks::<4>().0.iter().map(|c| [c[2], c[1], c[0], c[3]]).collect());
    }

    out.indices = read_index_buffer(r)?;
    if c & 4 == 0 {
        skip_index_buffer(r)?; // reversed
    }
    skip_index_buffer(r)?; // depth only
    if c & 4 == 0 {
        skip_index_buffer(r)?; // reversed depth only
    }
    if g & 1 == 0 {
        skip_index_buffer(r)?; // wireframe
    }
    if c & 1 == 0 {
        skip_index_buffer(r)?; // adjacency
    }
    if c & 8 == 0 {
        r.bulk_array()?; // ray tracing geometry
    }
    for _ in 0..=out.sections.len() {
        // FWeightedRandomSampler: Prob[], Alias[], TotalWeight.
        let n = r.count(4)?;
        r.skip(n * 4)?;
        let n = r.count(4)?;
        r.skip(n * 4)?;
        r.f32()?;
    }
    // Index range sanity.
    let nv = out.positions.len() as u32;
    if let Some(bad) = out.indices.iter().find(|&&i| i >= nv) {
        bail!("index {bad} out of range ({nv} vertices)");
    }
    Ok(())
}

/// `FPositionVertexBuffer`: stride, count, bulk array of float3 (shared with skeletal meshes).
pub(crate) fn read_positions(r: &mut Reader) -> Result<Vec<[f32; 3]>> {
    let _stride = r.i32()?;
    let nverts = r.i32()? as usize;
    let (esz, n, data) = r.bulk_array()?;
    ensure!(esz == 12 && n == nverts, "position buffer {esz}x{n} (expected 12x{nverts})");
    Ok(data.as_chunks::<12>().0.iter().map(|c| [f(&c[0..4]), f(&c[4..8]), f(&c[8..12])]).collect())
}

/// `FStaticMeshVertexBuffer` (tangents + texcoords) into `out`, whose `positions` are already set
/// (shared with skeletal meshes).
pub(crate) fn read_vertex_buffer(r: &mut Reader, out: &mut MeshLod) -> Result<()> {
    let nverts = out.positions.len();
    let (_vg, _vc) = (r.u8()?, r.u8()?);
    let num_uv = r.i32()? as usize;
    let nv = r.i32()? as usize;
    out.full_precision_uvs = r.bool32()?;
    out.high_precision_tangents = r.bool32()?;
    ensure!(nv == nverts && num_uv <= 8, "vertex buffer {nv} verts / {num_uv} uvs vs {nverts} positions");
    let (tsz, tn, tdata) = r.bulk_array()?;
    ensure!(tn == nv, "tangent count {tn} != {nv}");
    out.tangent_x.reserve(nv);
    out.tangent_z.reserve(nv);
    if out.high_precision_tangents {
        ensure!(tsz == 16, "high-precision tangent size {tsz}");
        for c in tdata.as_chunks::<16>().0 {
            let u = |o: usize| (u16::from_le_bytes([c[o], c[o + 1]]) ^ 0x8000) as f32;
            let d = |v: f32| (v - 32767.5) / 32767.5;
            let x = [d(u(0)), d(u(2)), d(u(4)), d(u(6))];
            let z = [d(u(8)), d(u(10)), d(u(12)), d(u(14))];
            out.packed_x.push(pack_like_cue4parse(x));
            out.packed_z.push(pack_like_cue4parse(z));
            out.tangent_x.push(x);
            out.tangent_z.push(z);
        }
    } else {
        ensure!(tsz == 8, "tangent size {tsz}");
        for c in tdata.as_chunks::<8>().0 {
            let x = u32::from_le_bytes([c[0], c[1], c[2], c[3]]) ^ 0x8080_8080;
            let z = u32::from_le_bytes([c[4], c[5], c[6], c[7]]) ^ 0x8080_8080;
            out.packed_x.push(x);
            out.packed_z.push(z);
            out.tangent_x.push(unpack_normal(x));
            out.tangent_z.push(unpack_normal(z));
        }
    }
    let (usz, un, udata) = r.bulk_array()?;
    let per = if out.full_precision_uvs { 8 } else { 4 };
    ensure!(num_uv == 0 || usz == per * num_uv || usz == per, "uv element size {usz} for {num_uv} sets");
    // Elements are single UVs (size = per) or whole vertices (size = per * num_uv): either way vertex-major.
    let total = un * usz / per;
    ensure!(total >= nv * num_uv, "uv count {total} < {nv}x{num_uv}");
    out.uvs = vec![Vec::with_capacity(nv); num_uv];
    for v in 0..nv {
        for (k, set) in out.uvs.iter_mut().enumerate() {
            let o = (v * num_uv + k) * per;
            let e = &udata[o..o + per];
            set.push(if out.full_precision_uvs {
                [f(&e[0..4]), f(&e[4..8])]
            } else {
                [half(u16::from_le_bytes([e[0], e[1]])), half(u16::from_le_bytes([e[2], e[3]]))]
            });
        }
    }
    Ok(())
}

fn f(b: &[u8]) -> f32 {
    f32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

/// IEEE half → f32.
pub fn half(h: u16) -> f32 {
    let s = ((h >> 15) & 1) as u32;
    let e = ((h >> 10) & 0x1F) as u32;
    let m = (h & 0x3FF) as u32;
    let bits = if e == 0 {
        if m == 0 {
            s << 31
        } else {
            // subnormal: normalise
            let mut e2 = 127 - 15 + 1;
            let mut m2 = m;
            while m2 & 0x400 == 0 {
                m2 <<= 1;
                e2 -= 1;
            }
            (s << 31) | ((e2 as u32) << 23) | ((m2 & 0x3FF) << 13)
        }
    } else if e == 31 {
        (s << 31) | (0xFF << 23) | (m << 13)
    } else {
        (s << 31) | ((e + 127 - 15) << 23) | (m << 13)
    };
    f32::from_bits(bits)
}

/// 8-bit packed normal (after the 0x80 xor) → floats, CUE4Parse's `x/127.5 − 1`.
pub fn unpack_normal(d: u32) -> [f32; 4] {
    let c = |s: u32| ((d >> s) & 0xFF) as f32 / 127.5 - 1.0;
    [c(0), c(8), c(16), c(24)]
}

/// CUE4Parse turns 16-bit tangents into 8-bit `FPackedNormal`s with w = 0
/// (`(FPackedNormal)(FVector)packed`): reproduce that packing.
fn pack_like_cue4parse(v: [f32; 4]) -> u32 {
    let pack = |x: f32| (((x + 1.0) * 127.5).round_ties_even() as i32).clamp(0, 255) as u32;
    pack(v[0]) | pack(v[1]) << 8 | pack(v[2]) << 16 | pack(0.0) << 24
}

fn skip_distance_field(r: &mut Reader) -> Result<()> {
    let n = r.count(1)?;
    r.skip(n)?; // compressed volume
    r.skip(12)?; // FIntVector size
    r.skip(25)?; // FBox
    r.skip(8)?; // FVector2D min/max
    r.skip(12)?; // bMeshWasClosed, bBuiltAsIfTwoSided, bMeshWasPlane
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn halves() {
        assert_eq!(half(0x3C00), 1.0);
        assert_eq!(half(0xC000), -2.0);
        assert_eq!(half(0x3800), 0.5);
        assert_eq!(half(0x0001), 5.960_464_5e-8);
    }

    #[test]
    fn packed_normal_decode() {
        let n = unpack_normal(0xFF80_80FF);
        assert!((n[0] - 1.0).abs() < 1e-6 && n[1].abs() < 0.01 && (n[3] - 1.0).abs() < 1e-6);
    }
}
