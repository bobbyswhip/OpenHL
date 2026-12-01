//! Skeletal meshes, skeletons and animations → the glb + sidecar forms hlconv writes
//! (tools/hlconv/README.md "Coordinate conventions", "Skeleton and joint naming",
//! "Sidecar JSON"), produced from the native decoders:
//!
//! - mesh glb: an `Armature` node holding the reference-skeleton hierarchy (bind TRS), one
//!   skinned mesh node at the scene root, one primitive per section named after its material
//!   object, POSITION / NORMAL / TANGENT / TEXCOORD_0..1 / JOINTS_0 (u16) / WEIGHTS_0 (top 4
//!   influences, normalised), morph targets as sparse POSITION + NORMAL deltas over a shared
//!   zero view (`extras.targetNames`). Joints are every reference bone, in bone order.
//! - animation glb: the skeleton's hierarchy under `Armature` (bind TRS as node defaults) and
//!   one clip with linear T/R/S channels per animated bone, one key per source frame.
//! - skeleton glb: the hierarchy only.
//!
//! glTF = (x, z, y) * 0.01 m; rotations (x, z, y, −w); scale (x, z, y).
//!
//! Bone scales are kept as UE authors them (mesh bind, skeleton and every animation key),
//! so glTF's parent-scaled child translations reproduce UE's `FTransform` composition. hlconv
//! (upstream CUE4Parse) instead drops the root scale and multiplies child translations by
//! their ancestors' bind scale, in the mesh and in the clips: HL creature roots (hippogriff
//! 1.2) and scaled prop bones (moving-stair corbels 0.01) come out 1/1.2 or 1/100 off there.
//! `verify_skel` reports those bones as convention differences.

use serde_json::{Value, json};

use crate::decode::acl::Xform;
use crate::decode::anim::{AnimSequence, Clip};
use crate::decode::skeletalmesh::{SkLod, SkeletalMesh};
use crate::decode::skeleton::{RefSkeleton, Skeleton};

pub const ARMATURE: &str = "Armature";

/// Sidecar stamp of the native skeletal forms (`hlassets_skel`); bump when their output changes.
/// 2: `skeleton_glb` also bakes `USkeletalMeshSocket`s (e.g. `HeadSocket`) as extra child
/// nodes of their bone, so the rig carries hair/prop attachment points the bone list alone
/// doesn't have.
pub const SKEL_FORMAT: u32 = 2;

pub const COORDS: &str = "glTF right-handed Y-up, metres. From UE (left-handed Z-up, cm): gltf = (ue.x, ue.z, ue.y) * 0.01; rotations q_gltf = (q.x, q.z, q.y, -q.w); scale = (s.x, s.z, s.y). Front faces CCW. UE +X forward -> glTF +X.";

fn pad4(v: &mut Vec<u8>, byte: u8) {
    while !v.len().is_multiple_of(4) {
        v.push(byte);
    }
}

/// A morph delta in glTF space: (vertex, position delta, normal delta).
type MorphVertex = (u32, [f32; 3], [f32; 3]);

/// Minimal glTF assembler: one binary buffer, views, accessors.
#[derive(Default)]
struct Builder {
    bin: Vec<u8>,
    views: Vec<Value>,
    accessors: Vec<Value>,
}

impl Builder {
    fn view(&mut self, data: &[u8], target: Option<u32>, stride: Option<usize>) -> usize {
        pad4(&mut self.bin, 0);
        let off = self.bin.len();
        self.bin.extend_from_slice(data);
        let mut v = json!({"buffer": 0, "byteOffset": off, "byteLength": data.len()});
        if let Some(t) = target {
            v["target"] = json!(t);
        }
        if let Some(s) = stride {
            v["byteStride"] = json!(s);
        }
        self.views.push(v);
        self.views.len() - 1
    }
    fn accessor(&mut self, a: Value) -> usize {
        self.accessors.push(a);
        self.accessors.len() - 1
    }
    fn floats(&mut self, data: &[f32], ty: &str, minmax: bool) -> usize {
        let comps = match ty {
            "SCALAR" => 1,
            "VEC2" => 2,
            "VEC3" => 3,
            "VEC4" => 4,
            _ => 16,
        };
        let bytes: Vec<u8> = data.iter().flat_map(|f| f.to_le_bytes()).collect();
        let v = self.view(&bytes, None, None);
        let mut a = json!({"bufferView": v, "componentType": 5126, "count": data.len() / comps, "type": ty});
        if minmax && !data.is_empty() {
            let (mut mn, mut mx) = (vec![f32::MAX; comps], vec![f32::MIN; comps]);
            for c in data.chunks(comps) {
                for k in 0..comps {
                    mn[k] = mn[k].min(c[k]);
                    mx[k] = mx[k].max(c[k]);
                }
            }
            a["min"] = json!(mn);
            a["max"] = json!(mx);
        }
        self.accessor(a)
    }
    fn finish(mut self, mut doc: Value) -> Vec<u8> {
        pad4(&mut self.bin, 0);
        doc["accessors"] = json!(self.accessors);
        doc["bufferViews"] = json!(self.views);
        doc["buffers"] = json!([{"byteLength": self.bin.len()}]);
        let mut js = serde_json::to_vec(&doc).unwrap_or_default();
        pad4(&mut js, b' ');
        let total = 12 + 8 + js.len() + 8 + self.bin.len();
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(b"glTF");
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&(total as u32).to_le_bytes());
        out.extend_from_slice(&(js.len() as u32).to_le_bytes());
        out.extend_from_slice(b"JSON");
        out.extend_from_slice(&js);
        out.extend_from_slice(&(self.bin.len() as u32).to_le_bytes());
        out.extend_from_slice(b"BIN\0");
        out.extend_from_slice(&self.bin);
        out
    }
}

/// UE position (cm) → glTF (m).
pub fn gl_pos(p: [f32; 3]) -> [f32; 3] {
    [p[0] * 0.01, p[2] * 0.01, p[1] * 0.01]
}
/// UE direction / scale → glTF.
pub fn gl_dir(p: [f32; 3]) -> [f32; 3] {
    [p[0], p[2], p[1]]
}
/// UE quaternion → glTF (upstream's `SwapYZ`: (x, z, y, −w), normalised).
pub fn gl_quat(q: [f32; 4]) -> [f32; 4] {
    crate::decode::anim::qnorm([q[0], q[2], q[1], -q[3]])
}

/// glTF local TRS of a bone.
pub fn gl_trs(x: &Xform, _root: bool) -> ([f32; 3], [f32; 4], [f32; 3]) {
    (gl_pos(x.trans), gl_quat(x.rot), gl_dir(x.scale))
}

/// Column-major 4x4 of a TRS (f64).
fn mat_trs(t: [f32; 3], q: [f32; 4], s: [f32; 3]) -> [f64; 16] {
    let (x, y, z, w) = (q[0] as f64, q[1] as f64, q[2] as f64, q[3] as f64);
    let (sx, sy, sz) = (s[0] as f64, s[1] as f64, s[2] as f64);
    [
        (1.0 - 2.0 * (y * y + z * z)) * sx,
        (2.0 * (x * y + z * w)) * sx,
        (2.0 * (x * z - y * w)) * sx,
        0.0,
        (2.0 * (x * y - z * w)) * sy,
        (1.0 - 2.0 * (x * x + z * z)) * sy,
        (2.0 * (y * z + x * w)) * sy,
        0.0,
        (2.0 * (x * z + y * w)) * sz,
        (2.0 * (y * z - x * w)) * sz,
        (1.0 - 2.0 * (x * x + y * y)) * sz,
        0.0,
        t[0] as f64,
        t[1] as f64,
        t[2] as f64,
        1.0,
    ]
}

fn mat_mul(a: &[f64; 16], b: &[f64; 16]) -> [f64; 16] {
    let mut o = [0f64; 16];
    for c in 0..4 {
        for r in 0..4 {
            o[c * 4 + r] = (0..4).map(|k| a[k * 4 + r] * b[c * 4 + k]).sum();
        }
    }
    o
}

fn mat_inv(m: &[f64; 16]) -> [f64; 16] {
    let mut inv = [0f64; 16];
    let a = m;
    inv[0] = a[5] * a[10] * a[15] - a[5] * a[11] * a[14] - a[9] * a[6] * a[15] + a[9] * a[7] * a[14] + a[13] * a[6] * a[11] - a[13] * a[7] * a[10];
    inv[4] = -a[4] * a[10] * a[15] + a[4] * a[11] * a[14] + a[8] * a[6] * a[15] - a[8] * a[7] * a[14] - a[12] * a[6] * a[11] + a[12] * a[7] * a[10];
    inv[8] = a[4] * a[9] * a[15] - a[4] * a[11] * a[13] - a[8] * a[5] * a[15] + a[8] * a[7] * a[13] + a[12] * a[5] * a[11] - a[12] * a[7] * a[9];
    inv[12] = -a[4] * a[9] * a[14] + a[4] * a[10] * a[13] + a[8] * a[5] * a[14] - a[8] * a[6] * a[13] - a[12] * a[5] * a[10] + a[12] * a[6] * a[9];
    inv[1] = -a[1] * a[10] * a[15] + a[1] * a[11] * a[14] + a[9] * a[2] * a[15] - a[9] * a[3] * a[14] - a[13] * a[2] * a[11] + a[13] * a[3] * a[10];
    inv[5] = a[0] * a[10] * a[15] - a[0] * a[11] * a[14] - a[8] * a[2] * a[15] + a[8] * a[3] * a[14] + a[12] * a[2] * a[11] - a[12] * a[3] * a[10];
    inv[9] = -a[0] * a[9] * a[15] + a[0] * a[11] * a[13] + a[8] * a[1] * a[15] - a[8] * a[3] * a[13] - a[12] * a[1] * a[11] + a[12] * a[3] * a[9];
    inv[13] = a[0] * a[9] * a[14] - a[0] * a[10] * a[13] - a[8] * a[1] * a[14] + a[8] * a[2] * a[13] + a[12] * a[1] * a[10] - a[12] * a[2] * a[9];
    inv[2] = a[1] * a[6] * a[15] - a[1] * a[7] * a[14] - a[5] * a[2] * a[15] + a[5] * a[3] * a[14] + a[13] * a[2] * a[7] - a[13] * a[3] * a[6];
    inv[6] = -a[0] * a[6] * a[15] + a[0] * a[7] * a[14] + a[4] * a[2] * a[15] - a[4] * a[3] * a[14] - a[12] * a[2] * a[7] + a[12] * a[3] * a[6];
    inv[10] = a[0] * a[5] * a[15] - a[0] * a[7] * a[13] - a[4] * a[1] * a[15] + a[4] * a[3] * a[13] + a[12] * a[1] * a[7] - a[12] * a[3] * a[5];
    inv[14] = -a[0] * a[5] * a[14] + a[0] * a[6] * a[13] + a[4] * a[1] * a[14] - a[4] * a[2] * a[13] - a[12] * a[1] * a[6] + a[12] * a[2] * a[5];
    inv[3] = -a[1] * a[6] * a[11] + a[1] * a[7] * a[10] + a[5] * a[2] * a[11] - a[5] * a[3] * a[10] - a[9] * a[2] * a[7] + a[9] * a[3] * a[6];
    inv[7] = a[0] * a[6] * a[11] - a[0] * a[7] * a[10] - a[4] * a[2] * a[11] + a[4] * a[3] * a[10] + a[8] * a[2] * a[7] - a[8] * a[3] * a[6];
    inv[11] = -a[0] * a[5] * a[11] + a[0] * a[7] * a[9] + a[4] * a[1] * a[11] - a[4] * a[3] * a[9] - a[8] * a[1] * a[7] + a[8] * a[3] * a[5];
    inv[15] = a[0] * a[5] * a[10] - a[0] * a[6] * a[9] - a[4] * a[1] * a[10] + a[4] * a[2] * a[9] + a[8] * a[1] * a[6] - a[8] * a[2] * a[5];
    let det = a[0] * inv[0] + a[1] * inv[4] + a[2] * inv[8] + a[3] * inv[12];
    if det.abs() < 1e-30 {
        let mut id = [0f64; 16];
        id[0] = 1.0;
        id[5] = 1.0;
        id[10] = 1.0;
        id[15] = 1.0;
        return id;
    }
    inv.map(|v| v / det)
}

/// Bone nodes (indices `first..first + n`, in bone order) under an `Armature` node at
/// `first - 1`, with bind TRS. Returns the node list (Armature first).
fn skeleton_nodes(refs: &RefSkeleton, first: usize) -> Vec<Value> {
    let n = refs.len();
    let mut children: Vec<Vec<usize>> = vec![vec![]; n];
    let mut roots = vec![];
    for (i, b) in refs.bones.iter().enumerate() {
        if b.parent < 0 {
            roots.push(first + i);
        } else {
            children[b.parent as usize].push(first + i);
        }
    }
    let mut nodes = vec![json!({"name": ARMATURE, "children": roots})];
    for (i, b) in refs.bones.iter().enumerate() {
        let (t, r, s) = gl_trs(&refs.pose[i], b.parent < 0);
        let mut nd = json!({"name": b.name});
        if !children[i].is_empty() {
            nd["children"] = json!(children[i]);
        }
        if t != [0.0; 3] {
            nd["translation"] = json!(t);
        }
        if r != [0.0, 0.0, 0.0, 1.0] {
            nd["rotation"] = json!(r);
        }
        if s != [1.0; 3] {
            nd["scale"] = json!(s);
        }
        nodes.push(nd);
    }
    nodes
}

/// Appends `skel`'s `USkeletalMeshSocket`s as extra child nodes of their bone (after every
/// bone node built by [`skeleton_nodes`]). Sockets are attachment points HL authors
/// separately from the bone hierarchy (an offset + rotation off a named bone, e.g.
/// `HeadSocket` off `Head`) and are otherwise invisible to a reader that only walks
/// `RefSkeleton`'s bones — needed for parts whose own mesh has no bone matching the rig's
/// (a hair piece's single `Head` joint attaches at the rig's `HeadSocket`, not its
/// anatomical `Head` bone; see `appearance::mod::rig_joint_named` on the client).
fn add_socket_nodes(skel: &Skeleton, nodes: &mut Vec<Value>, first: usize) {
    for s in &skel.sockets {
        let Some(bi) = skel.refs.index_of(&s.bone) else { continue };
        let parent = first + bi;
        if parent >= nodes.len() {
            continue;
        }
        let q = crate::decode::math::DQ::from_rotator(s.rotation[0] as f64, s.rotation[1] as f64, s.rotation[2] as f64);
        let xf = Xform { rot: [q.x as f32, q.y as f32, q.z as f32, q.w as f32], trans: s.location, scale: s.scale };
        let (t, r, sc) = gl_trs(&xf, false);
        let idx = nodes.len();
        let mut nd = json!({"name": s.name});
        if t != [0.0; 3] {
            nd["translation"] = json!(t);
        }
        if r != [0.0, 0.0, 0.0, 1.0] {
            nd["rotation"] = json!(r);
        }
        if sc != [1.0; 3] {
            nd["scale"] = json!(sc);
        }
        nodes.push(nd);
        let mut children: Vec<usize> =
            nodes[parent].get("children").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_u64).map(|v| v as usize).collect()).unwrap_or_default();
        children.push(idx);
        nodes[parent]["children"] = json!(children);
    }
}

/// glTF model-space bind matrices of every bone.
fn bind_matrices(refs: &RefSkeleton) -> Vec<[f64; 16]> {
    let mut out: Vec<[f64; 16]> = Vec::with_capacity(refs.len());
    for (i, b) in refs.bones.iter().enumerate() {
        let (t, r, s) = gl_trs(&refs.pose[i], b.parent < 0);
        let local = mat_trs(t, r, s);
        out.push(if b.parent < 0 { local } else { mat_mul(&out[b.parent as usize], &local) });
    }
    out
}

fn norm3(v: [f32; 3]) -> [f32; 3] {
    let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if l > 1e-12 { [v[0] / l, v[1] / l, v[2] / l] } else { [0.0, 1.0, 0.0] }
}

/// Material name of section material slot `i` (object name, else slot name).
pub fn material_name(mesh: &SkeletalMesh, i: usize) -> String {
    match mesh.materials.get(i) {
        Some(m) if !m.material_name.is_empty() => m.material_name.clone(),
        Some(m) => m.slot_name.clone(),
        None => format!("MaterialSlot_{i}"),
    }
}

/// Material slot of section `si` (the LOD's `LODMaterialMap` wins, as in UE).
pub fn section_material(lod: &SkLod, si: usize) -> usize {
    match lod.material_map.get(si) {
        Some(&m) if m >= 0 => m as usize,
        _ => lod.sections[si].material_index as usize,
    }
}

/// Top-4 influences of vertex `v` (joint = mesh bone index), weights normalised.
pub fn top4(lod: &SkLod, v: usize) -> ([u16; 4], [f32; 4]) {
    let n = lod.influences;
    let mut inf: Vec<(u16, u8)> = (0..n).map(|k| (lod.bones[v * n + k], lod.weights[v * n + k])).filter(|x| x.1 > 0).collect();
    inf.sort_by_key(|x| std::cmp::Reverse(x.1));
    inf.truncate(4);
    let sum: f32 = inf.iter().map(|x| x.1 as f32).sum();
    let (mut j, mut w) = ([0u16; 4], [0f32; 4]);
    for (k, (b, wt)) in inf.iter().enumerate() {
        j[k] = *b;
        w[k] = if sum > 0.0 { *wt as f32 / sum } else { 0.0 };
    }
    if sum <= 0.0 {
        w[0] = 1.0;
    }
    (j, w)
}

/// One LOD of a skeletal mesh as a skinned glb.
pub fn mesh_glb(mesh: &SkeletalMesh, lod: &SkLod, morphs: bool) -> Vec<u8> {
    let m = &lod.mesh;
    let nv = m.positions.len();
    let uv_sets = m.uvs.len().min(2);
    let mut b = Builder::default();
    let mut gl_pos_all = Vec::with_capacity(nv);
    let mut pos = Vec::with_capacity(nv * 12);
    for p in &m.positions {
        let g = gl_pos(*p);
        gl_pos_all.push(g);
        pos.extend(g.iter().flat_map(|c| c.to_le_bytes()));
    }
    let mut nrm = Vec::with_capacity(nv * 12);
    let mut tan = Vec::with_capacity(nv * 16);
    for i in 0..nv {
        let z = m.tangent_z.get(i).copied().unwrap_or([0.0, 0.0, 1.0, 1.0]);
        let x = m.tangent_x.get(i).copied().unwrap_or([1.0, 0.0, 0.0, 0.0]);
        let n = norm3([z[0], z[2], z[1]]);
        let t = norm3([x[0], x[2], x[1]]);
        let w = if z[3] < 0.0 { 1.0f32 } else { -1.0 };
        nrm.extend(n.iter().flat_map(|c| c.to_le_bytes()));
        tan.extend([t[0], t[1], t[2], w].iter().flat_map(|c| c.to_le_bytes()));
    }
    let mut joints = Vec::with_capacity(nv * 8);
    let mut weights = Vec::with_capacity(nv * 16);
    for v in 0..nv {
        let (j, w) = top4(lod, v);
        joints.extend(j.iter().flat_map(|c| c.to_le_bytes()));
        weights.extend(w.iter().flat_map(|c| c.to_le_bytes()));
    }
    let v_pos = b.view(&pos, Some(34962), Some(12));
    let v_nrm = b.view(&nrm, Some(34962), Some(12));
    let v_tan = b.view(&tan, Some(34962), Some(16));
    let v_uv: Vec<usize> = m
        .uvs
        .iter()
        .take(uv_sets)
        .map(|set| {
            let bytes: Vec<u8> = set.iter().flat_map(|uv| uv.iter().flat_map(|c| c.to_le_bytes())).collect();
            b.view(&bytes, Some(34962), Some(8))
        })
        .collect();
    let v_j = b.view(&joints, Some(34962), Some(8));
    let v_w = b.view(&weights, Some(34962), Some(16));

    // Morph targets (LOD's own deltas), per vertex, glTF space.
    let morph_list: Vec<(&str, Vec<MorphVertex>)> = if morphs {
        let li = lod.index as usize;
        mesh.morphs
            .iter()
            .map(|t| {
                let d = t.lods.get(li).map(|d| d.iter().filter(|d| (d.vertex as usize) < nv).map(|d| (d.vertex, gl_pos(d.position), gl_dir(d.normal))).collect()).unwrap_or_default();
                (t.name.as_str(), d)
            })
            .collect()
    } else {
        vec![]
    };
    let max_section = lod.sections.iter().map(|s| s.num_vertices as usize).max().unwrap_or(0);
    let zero_view = if morph_list.is_empty() { None } else { Some(b.view(&vec![0u8; max_section * 12], None, None)) };

    let mut primitives = vec![];
    let mut materials: Vec<Value> = vec![];
    for (si, s) in lod.sections.iter().enumerate() {
        if s.disabled || s.num_triangles == 0 {
            continue;
        }
        let first = s.base_index as usize;
        let count = s.num_triangles as usize * 3;
        let Some(idx) = m.indices.get(first..first + count) else { continue };
        let lo = s.base_vertex as usize;
        let n = (s.num_vertices as usize).min(nv.saturating_sub(lo));
        if n == 0 || idx.iter().any(|&i| (i as usize) < lo || (i as usize) >= lo + n) {
            continue;
        }
        let (mut mn, mut mx) = ([f32::MAX; 3], [f32::MIN; 3]);
        for p in &gl_pos_all[lo..lo + n] {
            for k in 0..3 {
                mn[k] = mn[k].min(p[k]);
                mx[k] = mx[k].max(p[k]);
            }
        }
        let mut attrs = serde_json::Map::new();
        let acc = |b: &mut Builder, view: usize, elem: usize, ty: &str, ct: u32| -> usize { b.accessor(json!({"bufferView": view, "byteOffset": lo * elem, "componentType": ct, "count": n, "type": ty})) };
        let pa = acc(&mut b, v_pos, 12, "VEC3", 5126);
        b.accessors[pa]["min"] = json!(mn);
        b.accessors[pa]["max"] = json!(mx);
        attrs.insert("POSITION".into(), json!(pa));
        attrs.insert("NORMAL".into(), json!(acc(&mut b, v_nrm, 12, "VEC3", 5126)));
        attrs.insert("TANGENT".into(), json!(acc(&mut b, v_tan, 16, "VEC4", 5126)));
        for (k, v) in v_uv.iter().enumerate() {
            attrs.insert(format!("TEXCOORD_{k}"), json!(acc(&mut b, *v, 8, "VEC2", 5126)));
        }
        attrs.insert("JOINTS_0".into(), json!(acc(&mut b, v_j, 8, "VEC4", 5123)));
        attrs.insert("WEIGHTS_0".into(), json!(acc(&mut b, v_w, 16, "VEC4", 5126)));
        let rebased: Vec<u8> = idx.iter().flat_map(|&i| (i - lo as u32).to_le_bytes()).collect();
        let vi = b.view(&rebased, Some(34963), None);
        let ia = b.accessor(json!({"bufferView": vi, "componentType": 5125, "count": count, "type": "SCALAR"}));
        let mat_name = material_name(mesh, section_material(lod, si));
        let mi = match materials.iter().position(|m| m["name"] == json!(mat_name)) {
            Some(i) => i,
            None => {
                materials.push(json!({"name": mat_name, "pbrMetallicRoughness": {"baseColorFactor": [1.0, 1.0, 1.0, 1.0]}}));
                materials.len() - 1
            }
        };
        let mut prim = json!({"attributes": attrs, "indices": ia, "material": mi, "mode": 4});
        if let Some(zv) = zero_view {
            let mut targets = vec![];
            for (_, deltas) in &morph_list {
                let local: Vec<&(u32, [f32; 3], [f32; 3])> = deltas.iter().filter(|d| (d.0 as usize) >= lo && (d.0 as usize) < lo + n).collect();
                let mut t = serde_json::Map::new();
                for (attr, pick) in [("POSITION", 0usize), ("NORMAL", 1)] {
                    let mut a = json!({"bufferView": zv, "componentType": 5126, "count": n, "type": "VEC3"});
                    if !local.is_empty() {
                        let ib: Vec<u8> = local.iter().flat_map(|d| (d.0 - lo as u32).to_le_bytes()).collect();
                        let vals: Vec<[f32; 3]> = local.iter().map(|d| if pick == 0 { d.1 } else { d.2 }).collect();
                        let vb: Vec<u8> = vals.iter().flat_map(|v| v.iter().flat_map(|c| c.to_le_bytes())).collect();
                        let iv = b.view(&ib, None, None);
                        let vv = b.view(&vb, None, None);
                        a["sparse"] = json!({"count": local.len(), "indices": {"bufferView": iv, "componentType": 5125}, "values": {"bufferView": vv}});
                        if pick == 0 {
                            let (mut mn, mut mx) = ([0f32; 3], [0f32; 3]);
                            for v in &vals {
                                for k in 0..3 {
                                    mn[k] = mn[k].min(v[k]);
                                    mx[k] = mx[k].max(v[k]);
                                }
                            }
                            a["min"] = json!(mn);
                            a["max"] = json!(mx);
                        }
                    } else if pick == 0 {
                        a["min"] = json!([0.0, 0.0, 0.0]);
                        a["max"] = json!([0.0, 0.0, 0.0]);
                    }
                    t.insert(attr.into(), json!(b.accessor(a)));
                }
                targets.push(Value::Object(t));
            }
            prim["targets"] = json!(targets);
        }
        primitives.push(prim);
    }

    // Skeleton + skin.
    let refs = &mesh.refs;
    let mut nodes = skeleton_nodes(refs, 1);
    let binds = bind_matrices(refs);
    let ibm: Vec<f32> = binds.iter().flat_map(|m| mat_inv(m).map(|v| v as f32)).collect();
    let ibm_acc = b.floats(&ibm, "MAT4", false);
    let mesh_node = nodes.len();
    nodes.push(json!({"mesh": 0, "skin": 0}));
    let mut mesh_json = json!({"name": mesh.name, "primitives": primitives});
    if !morph_list.is_empty() {
        mesh_json["extras"] = json!({"targetNames": morph_list.iter().map(|m| m.0).collect::<Vec<_>>()});
        mesh_json["weights"] = json!(vec![0.0f32; morph_list.len()]);
    }
    let doc = json!({
        "asset": {"version": "2.0", "generator": "openhl hlassets"},
        "scene": 0,
        "scenes": [{"nodes": [0, mesh_node]}],
        "nodes": nodes,
        "meshes": [mesh_json],
        "materials": materials,
        "skins": [{"inverseBindMatrices": ibm_acc, "joints": (1..=refs.len()).collect::<Vec<_>>()}],
    });
    b.finish(doc)
}

/// Skeleton-only glb (joint hierarchy in bind pose).
pub fn skeleton_glb(skel: &Skeleton) -> Vec<u8> {
    let b = Builder::default();
    let mut nodes = skeleton_nodes(&skel.refs, 1);
    add_socket_nodes(skel, &mut nodes, 1);
    let doc = json!({
        "asset": {"version": "2.0", "generator": "openhl hlassets"},
        "scene": 0,
        "scenes": [{"name": skel.name, "nodes": [0]}],
        "nodes": nodes,
    });
    b.finish(doc)
}

/// Animation glb: skeleton hierarchy + one clip named after the sequence.
pub fn anim_glb(seq: &AnimSequence, skel: &Skeleton, clip: &Clip) -> Vec<u8> {
    let mut b = Builder::default();
    let nodes = skeleton_nodes(&skel.refs, 1);
    let frames = clip.frames.max(1);
    let dt = seq.dt();
    let times: Vec<f32> = (0..frames).map(|f| f as f32 * dt).collect();
    let t_acc = b.floats(&times, "SCALAR", true);
    let mut samplers = vec![];
    let mut channels = vec![];
    for (bone, track) in clip.tracks.iter().enumerate() {
        let Some(track) = track else { continue };
        let root = skel.refs.bones[bone].parent < 0;
        let mut tr = Vec::with_capacity(frames * 3);
        let mut rt = Vec::with_capacity(frames * 4);
        let mut sc = Vec::with_capacity(frames * 3);
        let mut prev = [0f32, 0.0, 0.0, 1.0];
        for (f, x) in track.iter().enumerate() {
            let (t, mut q, s) = gl_trs(x, root);
            if f > 0 && q[0] * prev[0] + q[1] * prev[1] + q[2] * prev[2] + q[3] * prev[3] < 0.0 {
                q = [-q[0], -q[1], -q[2], -q[3]];
            }
            prev = q;
            tr.extend_from_slice(&t);
            rt.extend_from_slice(&q);
            sc.extend_from_slice(&s);
        }
        for (path, data, ty) in [("translation", &tr, "VEC3"), ("rotation", &rt, "VEC4"), ("scale", &sc, "VEC3")] {
            let out = b.floats(data, ty, false);
            samplers.push(json!({"input": t_acc, "output": out, "interpolation": "LINEAR"}));
            channels.push(json!({"sampler": samplers.len() - 1, "target": {"node": bone + 1, "path": path}}));
        }
    }
    let doc = json!({
        "asset": {"version": "2.0", "generator": "openhl hlassets"},
        "scene": 0,
        "scenes": [{"name": seq.name, "nodes": [0]}],
        "nodes": nodes,
        "animations": [{"name": seq.name, "samplers": samplers, "channels": channels}],
    });
    b.finish(doc)
}

// ------------------------------------------------------------------ sidecars

pub fn mesh_sidecar(mesh: &SkeletalMesh, files: &[(u32, String, &SkLod)], morphs: bool) -> Value {
    let lods: Vec<Value> = files
        .iter()
        .map(|(i, file, l)| {
            json!({
                "lod": i,
                "file": file,
                "vertices": l.mesh.positions.len(),
                "triangles": l.mesh.indices.len() / 3,
                "sections": l.sections.len(),
                "uv_sets": l.mesh.uvs.len(),
                "screen_size": mesh.screen_sizes.get(*i as usize).copied().unwrap_or(0.0),
            })
        })
        .collect();
    json!({
        "path": mesh.path,
        "class": "SkeletalMesh",
        "skeleton": mesh.skeleton_path,
        "bones": mesh.refs.len(),
        "bone_names": mesh.refs.bones.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(),
        "materials": mesh.materials.iter().enumerate().map(|(i, _)| json!({"slot": i, "name": material_name(mesh, i), "material": mesh.materials[i].material_path})).collect::<Vec<_>>(),
        "morph_targets": if morphs { mesh.morphs.len() } else { 0 },
        "morph_target_names": if morphs { mesh.morphs.iter().map(|m| m.name.as_str()).collect::<Vec<_>>() } else { vec![] },
        "sockets": mesh.sockets.iter().map(|s| json!({"name": s.name, "bone": s.bone, "location": s.location, "rotation": s.rotation, "scale": s.scale})).collect::<Vec<_>>(),
        "lods": lods,
        "coords": COORDS,
        "generator": "hlassets",
        "hlassets_skel": SKEL_FORMAT,
    })
}

pub fn anim_sidecar(seq: &AnimSequence, skel: &Skeleton, clip: &Clip) -> Value {
    let frames = clip.frames.max(1);
    let dt = seq.dt();
    let mut v = json!({
        "path": seq.path,
        "class": "AnimSequence",
        "skeleton": skel.object_path(),
        "clip_name": seq.name,
        "frame_count": frames,
        "duration_s": seq.sequence_length,
        "frame_rate": if frames > 1 && seq.sequence_length > 0.0 { (frames - 1) as f32 / seq.sequence_length } else { 0.0 },
        "rate_scale": seq.rate_scale,
        "additive": seq.is_additive(),
        "additive_type": seq.additive_type,
        "additive_base_pose_type": seq.ref_pose_type,
        "additive_baked_onto_base": seq.is_additive(),
        "root_motion": seq.root_motion,
        "root_motion_root_lock": seq.root_lock,
        "force_root_lock": seq.force_root_lock,
        "interpolation": seq.interpolation,
        "compression": seq.compression,
        "bones_in_skeleton": skel.refs.len(),
        "animated_bones": clip.animated_bones(),
        "max_track_keys": frames,
        "coords": COORDS,
        "generator": "hlassets",
        "hlassets_skel": SKEL_FORMAT,
    });
    let mut curves = serde_json::Map::new();
    for c in &seq.curves {
        if c.name.is_empty() || c.name == "None" || c.keys.is_empty() {
            continue;
        }
        let vals: Vec<f32> = (0..frames).map(|f| c.sample(f as f32 * dt)).collect();
        curves.insert(c.name.clone(), json!(vals));
    }
    if !curves.is_empty() {
        v["curves"] = Value::Object(curves);
    }
    v
}

pub fn skeleton_sidecar(skel: &Skeleton) -> Value {
    json!({
        "path": skel.path,
        "class": "Skeleton",
        "bones": skel.refs.len(),
        "bone_names": skel.refs.bones.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(),
        "parents": skel.refs.bones.iter().map(|b| b.parent).collect::<Vec<_>>(),
        "sockets": skel.sockets.iter().map(|s| json!({"name": s.name, "bone": s.bone, "location": s.location, "rotation": s.rotation, "scale": s.scale})).collect::<Vec<_>>(),
        "coords": COORDS,
        "generator": "hlassets",
        "hlassets_skel": SKEL_FORMAT,
    })
}

/// Files for a skeletal mesh package: `<Name>.glb` (+ `<Name>_LOD<n>.glb`) and `<Name>.json`.
pub fn export_mesh(mesh: &SkeletalMesh, morphs: bool) -> anyhow::Result<super::Files> {
    anyhow::ensure!(!mesh.lods.is_empty(), "skeletal mesh has no LODs with data ({:?})", mesh.skipped_lods);
    let mut files = vec![];
    let mut recs = vec![];
    for (k, l) in mesh.lods.iter().enumerate() {
        let file = if k == 0 { format!("{}.glb", mesh.name) } else { format!("{}_LOD{}.glb", mesh.name, l.index) };
        files.push((file.clone(), mesh_glb(mesh, l, morphs && k == 0)));
        recs.push((l.index, file, l));
    }
    let side = mesh_sidecar(mesh, &recs, morphs);
    files.push((format!("{}.json", mesh.name), serde_json::to_vec_pretty(&side)?));
    Ok(files)
}

/// Files for an animation: `<Name>.glb` + `<Name>.json`.
pub fn export_anim(seq: &AnimSequence, skel: &Skeleton, clip: &Clip) -> anyhow::Result<super::Files> {
    Ok(vec![(format!("{}.glb", seq.name), anim_glb(seq, skel, clip)), (format!("{}.json", seq.name), serde_json::to_vec_pretty(&anim_sidecar(seq, skel, clip))?)])
}

/// Files for a skeleton: `<Name>.glb` + `<Name>.json`.
pub fn export_skeleton(skel: &Skeleton) -> anyhow::Result<super::Files> {
    Ok(vec![(format!("{}.glb", skel.name), skeleton_glb(skel)), (format!("{}.json", skel.name), serde_json::to_vec_pretty(&skeleton_sidecar(skel))?)])
}
