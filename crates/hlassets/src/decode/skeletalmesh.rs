//! `USkeletalMesh` (UE4.27 cooked, HL build) → reference skeleton, material slots, every
//! LOD's render data (sections, positions, tangents, UVs, colours, indices, skin weights),
//! sockets and morph targets.
//!
//! Native layout after the tagged properties (UE4.27 `USkeletalMesh::Serialize`,
//! `FSkeletalMeshLODRenderData`, CUE4Parse's readers — reimplemented, checked on the bytes):
//! strip flags · ImportedBounds · `FSkeletalMaterial[]` (material, slot name, imported-name
//! flag, UV channel data) · `FReferenceSkeleton` · bCooked · LODs · NumInlinedLODs ·
//! NumNonOptionalLODs. Per LOD: strip flags, bIsLODCookedOut, bInlined, RequiredBones,
//! `FSkelMeshRenderSection[]` (HL: an extra bool after bCastShadow), ActiveBoneIndices,
//! BuffersSize, then the streamed buffers inline or as bulk data (+ availability metadata).
//! Streamed buffers: indices, positions, tangents/UVs (as static meshes), skin weights
//! (+ lookup), colours (when HasVertexColors), adjacency,
//! cloth, skin-weight profiles.

use anyhow::{Context, Result, bail, ensure};

use super::acl::Xform;
use super::bulk;
use super::skeleton::{RefSkeleton, Socket, read_ref_skeleton, read_sockets};
use super::staticmesh::{MeshLod, read_positions, read_vertex_buffer};
use crate::props::Value;
use crate::provider::Provider;
use crate::reader::Reader;
use crate::zen::{ObjRef, Object, PackageHeader};

#[derive(Clone, Debug, Default)]
pub struct SkSection {
    pub material_index: u16,
    pub base_index: u32,
    pub num_triangles: u32,
    pub base_vertex: u32,
    pub num_vertices: u32,
    /// Section-local bone index → mesh (reference skeleton) bone index.
    pub bone_map: Vec<u16>,
    pub max_influences: u32,
    pub cast_shadow: bool,
    pub disabled: bool,
    pub cloth: bool,
    /// `ClothMappingData`: per render vertex (times influences), where it sits on the cloth asset's
    /// simulation mesh (`decode::cloth` runs it). Empty for sections without cloth.
    pub cloth_mapping: Vec<MeshToMeshVert>,
    /// `CorrespondClothAssetIndex` (-1 = none): which `ClothingAssetCommon` of the mesh drives it.
    pub cloth_asset: i16,
}

/// `FMeshToMeshVertData` (UE4.27, 64 bytes): a render vertex as barycentric coordinates plus a
/// distance along the interpolated normal over one simulation-mesh triangle.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MeshToMeshVert {
    pub position: [f32; 4],
    pub normal: [f32; 4],
    pub tangent: [f32; 4],
    /// Simulation-mesh vertex indices (the triangle; the fourth is unused).
    pub source: [u16; 4],
    pub weight: f32,
}

#[derive(Clone, Debug, Default)]
pub struct SkLod {
    pub index: u32,
    pub sections: Vec<SkSection>,
    /// Geometry (positions, tangents, UVs, colours, indices) in the static-mesh layout.
    pub mesh: MeshLod,
    /// Influences per vertex in `bones` / `weights`.
    pub influences: usize,
    /// Mesh bone index per influence (`nv * influences`, section bone maps applied).
    pub bones: Vec<u16>,
    /// Weight per influence, 0..=255 (`nv * influences`).
    pub weights: Vec<u8>,
    pub required_bones: Vec<u16>,
    /// `LODInfo[lod].LODMaterialMap`: section index → material slot override (−1 = keep).
    pub material_map: Vec<i32>,
    pub active_bones: Vec<u16>,
}

#[derive(Clone, Debug)]
pub struct SkMaterial {
    pub slot_name: String,
    pub material: ObjRef,
    /// Material object name ("" if none).
    pub material_name: String,
    /// `/Game/...Package.Object` (hlconv sidecar `material`).
    pub material_path: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MorphDelta {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub vertex: u32,
}

#[derive(Clone, Debug, Default)]
pub struct MorphTarget {
    pub name: String,
    /// Deltas per LOD (vertex index into that LOD's vertex buffer).
    pub lods: Vec<Vec<MorphDelta>>,
}

#[derive(Clone, Debug)]
pub struct SkeletalMesh {
    pub path: String,
    pub name: String,
    pub skeleton: ObjRef,
    /// `<package>.<object>` of the skeleton.
    pub skeleton_path: Option<String>,
    pub origin: [f32; 3],
    pub extent: [f32; 3],
    pub radius: f32,
    pub materials: Vec<SkMaterial>,
    pub refs: RefSkeleton,
    pub lods: Vec<SkLod>,
    pub skipped_lods: Vec<(u32, String)>,
    pub screen_sizes: Vec<f32>,
    pub sockets: Vec<Socket>,
    pub morphs: Vec<MorphTarget>,
    pub has_vertex_colors: bool,
}

/// What to decode.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Only the first LOD with data (hlconv `--lod0`).
    pub lod0_only: bool,
    pub morphs: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options { lod0_only: true, morphs: true }
    }
}

/// Keep the readable LODs of a mesh whose later LOD fails to parse (`OPENHL_SK_LOD_TOLERANT=0`: off).
fn lod_tolerant() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("OPENHL_SK_LOD_TOLERANT").map_or(true, |v| v != "0"))
}

/// Decodes the main `SkeletalMesh` export of a package.
pub fn decode(p: &Provider, path: &str, opt: Options) -> Result<SkeletalMesh> {
    let h = p.header_by_path(path)?;
    let idx = h.main_export().context("no exports")?;
    let class = p.class_name(&h, idx);
    ensure!(class == "SkeletalMesh", "{path}: main export is a {class}, not a SkeletalMesh");
    let o = Object::load(p, h, idx)?;
    decode_object(p, &o, opt)
}

pub fn decode_object(p: &Provider, o: &Object, opt: Options) -> Result<SkeletalMesh> {
    let h = &o.header;
    let bytes = &o.bytes[..];
    let mut r = Reader::at(bytes, o.native_pos);
    let (_g, _c) = (r.u8()?, r.u8()?);
    let origin = r.vec3()?;
    let extent = r.vec3()?;
    let radius = r.f32()?;
    let nm = r.count(40)?;
    let mut mats = Vec::with_capacity(nm);
    for _ in 0..nm {
        let mi = r.i32()?;
        let slot = crate::props::read_fname(&mut r, &h.names)?;
        if r.bool32()? {
            crate::props::read_fname(&mut r, &h.names)?; // ImportedMaterialSlotName
        }
        r.skip(24)?; // FMeshUVChannelInfo
        mats.push((slot, o.resolve(p, mi)));
    }
    let materials = mats
        .into_iter()
        .map(|(slot_name, material)| {
            let material_name = p.obj_name(material).unwrap_or_default();
            let material_path = p.obj_package_path(material).map(|pk| format!("{pk}.{material_name}"));
            SkMaterial { slot_name, material, material_name, material_path }
        })
        .collect();
    let refs = read_ref_skeleton(&mut r, &h.names).context("reference skeleton")?;
    ensure!(r.bool32()?, "skeletal mesh is not cooked");
    let has_vertex_colors = o.props.bool("bHasVertexColors").unwrap_or(false);
    let nlods = r.count(8)?;
    let mut lods = vec![];
    let mut skipped_lods = vec![];
    for i in 0..nlods {
        let want = !opt.lod0_only || lods.is_empty();
        match read_lod(p, h, bytes, &mut r, has_vertex_colors, want).with_context(|| format!("{}: LOD{i}", h.path)) {
            Ok(LodRead::Ok(mut l)) => {
                l.index = i as u32;
                lods.push(*l);
            }
            Ok(LodRead::Skipped(why)) => skipped_lods.push((i as u32, why)),
            // A later LOD the reader can't parse (HL's cosmetic brooms `SK_AeromancerBroom` /
            // `SK_MoonTrimmerBroom`: "LOD2: bad bool value 65536") no longer throws the mesh away:
            // the LODs before it are kept and the rest are listed as skipped (nothing after the LOD
            // array is read from the native stream). `OPENHL_SK_LOD_TOLERANT=0`: fail as before.
            Err(e) if !lods.is_empty() && lod_tolerant() => {
                for j in i..nlods {
                    skipped_lods.push((j as u32, if j == i { format!("unreadable: {e:#}") } else { "after an unreadable LOD".to_owned() }));
                }
                break;
            }
            Err(e) => return Err(e),
        }
    }
    let mut screen_sizes = vec![];
    let mut material_maps = vec![];
    for info in o.props.array("LODInfo").unwrap_or(&[]) {
        let s = info.as_struct();
        screen_sizes.push(s.and_then(|s| s.f32("ScreenSize")).unwrap_or(0.0));
        material_maps.push(s.and_then(|s| s.array("LODMaterialMap")).map(|a| a.iter().map(|v| v.as_i32().unwrap_or(-1)).collect::<Vec<_>>()).unwrap_or_default());
    }
    for l in &mut lods {
        l.material_map = material_maps.get(l.index as usize).cloned().unwrap_or_default();
    }
    let skeleton = o.props.object("Skeleton").map_or(ObjRef::Null, |i| o.resolve(p, i));
    let skeleton_path = p.obj_package_path(skeleton).and_then(|pk| Some(format!("{pk}.{}", p.obj_name(skeleton)?)));
    let morphs = if opt.morphs { read_morphs(p, o) } else { vec![] };
    Ok(SkeletalMesh {
        path: h.path.clone(),
        name: o.name().to_owned(),
        skeleton,
        skeleton_path,
        origin,
        extent,
        radius,
        materials,
        refs,
        lods,
        skipped_lods,
        screen_sizes,
        sockets: read_sockets(p, o),
        morphs,
        has_vertex_colors,
    })
}

enum LodRead {
    Ok(Box<SkLod>),
    Skipped(String),
}

fn read_u16_array(r: &mut Reader) -> Result<Vec<u16>> {
    let n = r.count(2)?;
    (0..n).map(|_| r.u16()).collect()
}

fn read_sections(r: &mut Reader) -> Result<Vec<SkSection>> {
    let n = r.count(40)?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let _strip = r.u16()?;
        let mut s = SkSection { material_index: r.u16()?, base_index: r.u32()?, num_triangles: r.u32()?, ..Default::default() };
        let _recompute_tangent = r.bool32()?;
        let _recompute_mask = r.u8()?;
        s.cast_shadow = r.bool32()?;
        let _visible_in_ray_tracing = r.bool32()?; // HL
        s.base_vertex = r.u32()?;
        let cloth = r.count(64)?;
        s.cloth_mapping.reserve(cloth);
        for _ in 0..cloth {
            let position = r.vec4()?;
            let normal = r.vec4()?;
            let tangent = r.vec4()?;
            let source = [r.u16()?, r.u16()?, r.u16()?, r.u16()?];
            let weight = r.f32()?;
            r.skip(4)?; // padding
            s.cloth_mapping.push(MeshToMeshVert { position, normal, tangent, source, weight });
        }
        s.cloth = cloth > 0;
        s.bone_map = read_u16_array(r)?;
        s.num_vertices = r.u32()?;
        s.max_influences = r.u32()?;
        s.cloth_asset = r.i16()?;
        r.skip(16 + 4)?; // FClothingSectionData
        let n = r.count(4)?;
        r.skip(n * 4)?; // DupVertData
        let n = r.count(8)?;
        r.skip(n * 8)?; // DupVertIndexData
        s.disabled = r.bool32()?;
        out.push(s);
    }
    Ok(out)
}

fn read_lod(p: &Provider, h: &PackageHeader, bytes: &[u8], r: &mut Reader, colors: bool, want: bool) -> Result<LodRead> {
    let (g, c) = (r.u8()?, r.u8()?);
    let cooked_out = r.bool32()?;
    let inlined = r.bool32()?;
    let required_bones = read_u16_array(r)?;
    if g & 2 != 0 || cooked_out {
        return Ok(LodRead::Skipped(if cooked_out { "cooked out".into() } else { "stripped".into() }));
    }
    let sections = read_sections(r)?;
    let active_bones = read_u16_array(r)?;
    let _buffers_size = r.u32()?;
    let has_cloth = sections.iter().any(|s| s.cloth);
    let mut lod = SkLod { sections, required_bones, active_bones, ..Default::default() };
    let result: Result<()> = if inlined {
        let res = read_streamed(r, &mut lod, colors, has_cloth);
        lod.mesh.source = "inline";
        res
    } else {
        let b = bulk::read_header(r, h)?;
        lod.mesh.source = b.where_();
        skip_availability(r, c & 1 != 0, has_cloth)?;
        if !want {
            return Ok(LodRead::Skipped("not requested".into()));
        }
        match bulk::read_payload(p, h, &b, bytes) {
            Ok(data) if !data.is_empty() => read_streamed(&mut Reader::new(&data), &mut lod, colors, has_cloth),
            Ok(_) => Err(anyhow::anyhow!("empty LOD bulk data")),
            Err(e) => Err(e),
        }
    };
    if !want {
        return Ok(LodRead::Skipped("not requested".into()));
    }
    Ok(match result {
        Ok(()) => LodRead::Ok(Box::new(lod)),
        Err(e) => LodRead::Skipped(format!("{e:#}")),
    })
}

/// `SerializeAvailabilityInfo`: buffer metadata written after a streamed LOD's bulk header.
fn skip_availability(r: &mut Reader, adjacency_stripped: bool, cloth: bool) -> Result<()> {
    r.skip(1 + 4)?; // index container: data type size, index count
    if !adjacency_stripped {
        r.skip(1 + 4)?;
    }
    r.skip(4 * 4)?; // static mesh vertex buffer: uv sets, vertices, full-precision uvs, hp tangents
    r.skip(2 * 4)?; // positions: stride, vertices
    r.skip(2 * 4)?; // colours: stride, vertices
    r.skip(6 * 4)?; // skin weights: variable, max influences, bones, vertices, 16-bit, lookup vertices
    if cloth {
        let n = r.count(8)?; // cloth buffer: ClothIndexMapping, stride, vertices
        r.skip(n * 8 + 2 * 4)?;
    }
    let n = r.count(8)?; // skin weight profile names
    r.skip(n * 8)?;
    Ok(())
}

fn read_index_container(r: &mut Reader) -> Result<Vec<u32>> {
    let dts = r.u8()?;
    let (es, _n, data) = r.bulk_array()?;
    ensure!(es == dts as usize && (es == 2 || es == 4), "index container element size {es} / type size {dts}");
    Ok(if es == 4 { data.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect() } else { data.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c) as u32).collect() })
}

/// `FSkeletalMeshLODRenderData::SerializeStreamedData`.
fn read_streamed(r: &mut Reader, lod: &mut SkLod, colors: bool, cloth: bool) -> Result<()> {
    let (_g, c) = (r.u8()?, r.u8()?);
    lod.mesh.indices = read_index_container(r)?;
    lod.mesh.positions = read_positions(r)?;
    read_vertex_buffer(r, &mut lod.mesh)?;
    let nv = lod.mesh.positions.len();
    // Skin weights (FSkinWeightVertexBuffer: data + lookup).
    let _strip = r.u16()?;
    let variable = r.bool32()?;
    let max_inf = r.u32()? as usize;
    let _num_bones = r.u32()?;
    let wnv = r.u32()? as usize;
    let use16 = r.bool32()?;
    let (_es, _n, wdata) = r.bulk_array()?;
    let _lstrip = r.u16()?;
    let _lnv = r.u32()?;
    let (_les, _ln, ldata) = r.bulk_array()?;
    ensure!(wnv == nv, "skin weights for {wnv} vertices, {nv} positions");
    ensure!((1..=12).contains(&max_inf), "{max_inf} bone influences");
    // Colours (only when the mesh has vertex colours).
    if colors {
        let _cstrip = r.u16()?;
        let _stride = r.u32()?;
        let ncol = r.u32()? as usize;
        if ncol > 0 {
            let (csz, cn, cdata) = r.bulk_array()?;
            ensure!(csz == 4 && cn == ncol, "colour buffer {csz}x{cn}");
            lod.mesh.colors = Some(cdata.as_chunks::<4>().0.iter().map(|c| [c[2], c[1], c[0], c[3]]).collect());
        }
    }
    if c & 1 == 0 {
        let dts = r.u8()?;
        let (es, _, _) = r.bulk_array()?;
        ensure!(es == dts as usize, "adjacency element size {es} / type size {dts}");
    }
    let _ = cloth; // cloth vertex buffer and skin weight profiles follow; nothing needed from them
    let idx = if use16 { 2 } else { 1 };
    // Per vertex: indices (section-local) then weights.
    let mut bones = vec![0u16; nv * max_inf];
    let mut weights = vec![0u8; nv * max_inf];
    let mut section_of = vec![u32::MAX; nv];
    for (si, s) in lod.sections.iter().enumerate() {
        let lo = s.base_vertex as usize;
        let hi = (lo + s.num_vertices as usize).min(nv);
        for x in section_of.iter_mut().take(hi).skip(lo) {
            *x = si as u32;
        }
    }
    for v in 0..nv {
        let (off, n) = if variable {
            let l = ldata.get(v * 4..v * 4 + 4).context("skin weight lookup short")?;
            let l = u32::from_le_bytes([l[0], l[1], l[2], l[3]]);
            ((l >> 8) as usize, (l & 0xFF) as usize)
        } else {
            (v * max_inf * (idx + 1), max_inf)
        };
        let n = n.min(max_inf);
        let rec = wdata.get(off..off + n * (idx + 1)).context("skin weight data short")?;
        let map = lod.sections.get(section_of[v] as usize).map(|s| &s.bone_map[..]).unwrap_or(&[]);
        for k in 0..n {
            let local = if use16 { u16::from_le_bytes([rec[2 * k], rec[2 * k + 1]]) } else { rec[k] as u16 };
            let w = rec[n * idx + k];
            bones[v * max_inf + k] = map.get(local as usize).copied().unwrap_or(0);
            weights[v * max_inf + k] = w;
        }
    }
    lod.influences = max_inf;
    lod.bones = bones;
    lod.weights = weights;
    let nvu = nv as u32;
    if let Some(bad) = lod.mesh.indices.iter().find(|&&i| i >= nvu) {
        bail!("index {bad} out of range ({nv} vertices)");
    }
    // Sections in the static-mesh shape too (first index / triangle count / vertex range).
    lod.mesh.sections = lod
        .sections
        .iter()
        .map(|s| super::staticmesh::Section {
            material_index: s.material_index as i32,
            first_index: s.base_index,
            num_triangles: if s.disabled { 0 } else { s.num_triangles },
            min_vertex: s.base_vertex,
            max_vertex: (s.base_vertex + s.num_vertices).saturating_sub(1),
            enable_collision: false,
            cast_shadow: s.cast_shadow,
        })
        .collect();
    Ok(())
}

/// The mesh's `MorphTargets` (UMorphTarget: strip flags, `FMorphTargetLODModel[]` of
/// {deltas (position, tangent-Z delta, vertex), i32, section indices, generated-by-engine}).
fn read_morphs(p: &Provider, o: &Object) -> Vec<MorphTarget> {
    let mut out = vec![];
    for v in o.props.array("MorphTargets").unwrap_or(&[]) {
        let Value::Object(i) = v else { continue };
        let Ok(m) = Object::load_ref(p, o.resolve(p, *i)) else { continue };
        let mut r = Reader::at(&m.bytes, m.native_pos);
        let parsed = (|| -> Result<Vec<Vec<MorphDelta>>> {
            let _strip = r.u16()?;
            let nl = r.count(16)?;
            let mut lods = Vec::with_capacity(nl);
            for _ in 0..nl {
                let n = r.count(28)?;
                let mut d = Vec::with_capacity(n);
                for _ in 0..n {
                    d.push(MorphDelta { position: r.vec3()?, normal: r.vec3()?, vertex: r.u32()? });
                }
                let _num = r.i32()?;
                let ns = r.count(4)?;
                r.skip(ns * 4)?;
                let _generated = r.bool32()?;
                lods.push(d);
            }
            Ok(lods)
        })();
        if let Ok(lods) = parsed {
            out.push(MorphTarget { name: m.name().to_owned(), lods });
        }
    }
    out
}

/// Bind pose of a reference skeleton in model (component) space, UE `child * parent`.
pub fn model_space(refs: &RefSkeleton) -> Vec<super::math::Xf> {
    use super::math::{D3, DQ, Xf};
    let mut out: Vec<Xf> = Vec::with_capacity(refs.len());
    for (i, b) in refs.bones.iter().enumerate() {
        let x: Xform = refs.pose[i];
        let local = Xf { t: D3::from_f32(x.trans), r: DQ::from_f32(x.rot), s: D3::from_f32(x.scale) };
        out.push(if b.parent < 0 { local } else { Xf::compose(local, out[b.parent as usize]) });
    }
    out
}
