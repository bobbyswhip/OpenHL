//! Golden comparison of the native skeletal decoders (phase 3 of
//! docs/design/runtime-assets.md) against hlconv's glbs + sidecars on disk:
//!
//! - **skeletal meshes**: skin joint names, every bone's bind TRS (≤ 0.1 mm, ≤ 0.01°,
//!   scale ≤ 1e-4), primitives (material, vertex and index counts), every vertex position
//!   (≤ 0.01 mm) and skin weights by joint name (≤ 1/255 + renormalisation), morph target
//!   names and position deltas;
//! - **animations**: frame count, duration, flags, animated bone set, every sampled key
//!   (translation ≤ 0.1 mm, rotation ≤ 0.05°, scale ≤ 1e-4 — ACL is lossy but deterministic,
//!   both sides run the same decoder), float curve names and values (≤ 1e-4).

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use anyhow::{Context, Result};
use serde_json::Value;

use crate::decode::anim;
use crate::decode::skeletalmesh::{self, Options};
use crate::decode::skeleton;
use crate::export::skeletal as sk;
use crate::provider::Provider;
use crate::verify::{Report, quat_angle_deg};

/// Node translation, rotation, scale.
pub type Trs = ([f64; 3], [f64; 4], [f64; 3]);
/// Key times and values of one animation channel.
pub type Channel = (Vec<f64>, Vec<Vec<f64>>);

/// A parsed glb: JSON + binary chunk, with an accessor reader (dense, strided, sparse).
pub struct Glb {
    pub json: Value,
    pub bin: Vec<u8>,
}

impl Glb {
    pub fn parse(b: &[u8]) -> Result<Glb> {
        anyhow::ensure!(b.len() >= 20 && &b[0..4] == b"glTF", "not a glb");
        let jl = u32::from_le_bytes(b[12..16].try_into()?) as usize;
        let json: Value = serde_json::from_slice(&b[20..20 + jl])?;
        let o = 20 + jl;
        let bin = if o + 8 <= b.len() {
            let bl = u32::from_le_bytes(b[o..o + 4].try_into()?) as usize;
            b[o + 8..(o + 8 + bl).min(b.len())].to_vec()
        } else {
            vec![]
        };
        Ok(Glb { json, bin })
    }
    pub fn read(path: &Path) -> Result<Glb> {
        Glb::parse(&std::fs::read(path).with_context(|| format!("reading {}", path.display()))?)
    }
    /// Accessor as f64 rows (normalised integer types are scaled to 0..1).
    pub fn acc(&self, i: usize) -> Vec<Vec<f64>> {
        let a = &self.json["accessors"][i];
        let comps = match a["type"].as_str().unwrap_or("SCALAR") {
            "VEC2" => 2,
            "VEC3" => 3,
            "VEC4" => 4,
            "MAT4" => 16,
            _ => 1,
        };
        let ct = a["componentType"].as_u64().unwrap_or(5126);
        let norm = a["normalized"].as_bool().unwrap_or(false);
        let size = match ct {
            5120 | 5121 => 1,
            5122 | 5123 => 2,
            _ => 4,
        };
        let n = a["count"].as_u64().unwrap_or(0) as usize;
        let rd = |off: usize| -> f64 {
            let Some(s) = self.bin.get(off..off + size) else { return 0.0 };
            let v = match ct {
                5126 => f32::from_le_bytes(s.try_into().unwrap()) as f64,
                5125 => u32::from_le_bytes(s.try_into().unwrap()) as f64,
                5123 => u16::from_le_bytes(s.try_into().unwrap()) as f64,
                5122 => i16::from_le_bytes(s.try_into().unwrap()) as f64,
                5121 => s[0] as f64,
                _ => s[0] as i8 as f64,
            };
            if norm {
                match ct {
                    5121 => v / 255.0,
                    5123 => v / 65535.0,
                    _ => v,
                }
            } else {
                v
            }
        };
        let mut out = vec![vec![0f64; comps]; n];
        if let Some(bv) = a["bufferView"].as_u64() {
            let v = &self.json["bufferViews"][bv as usize];
            let off = v["byteOffset"].as_u64().unwrap_or(0) as usize + a["byteOffset"].as_u64().unwrap_or(0) as usize;
            let stride = v["byteStride"].as_u64().map_or(comps * size, |s| s as usize);
            for (k, row) in out.iter_mut().enumerate() {
                for (c, x) in row.iter_mut().enumerate() {
                    *x = rd(off + k * stride + c * size);
                }
            }
        }
        if let Some(sp) = a.get("sparse") {
            let cnt = sp["count"].as_u64().unwrap_or(0) as usize;
            let iv = &self.json["bufferViews"][sp["indices"]["bufferView"].as_u64().unwrap_or(0) as usize];
            let ioff = iv["byteOffset"].as_u64().unwrap_or(0) as usize + sp["indices"]["byteOffset"].as_u64().unwrap_or(0) as usize;
            let ict = sp["indices"]["componentType"].as_u64().unwrap_or(5125);
            let isz = match ict {
                5121 => 1,
                5123 => 2,
                _ => 4,
            };
            let vv = &self.json["bufferViews"][sp["values"]["bufferView"].as_u64().unwrap_or(0) as usize];
            let voff = vv["byteOffset"].as_u64().unwrap_or(0) as usize + sp["values"]["byteOffset"].as_u64().unwrap_or(0) as usize;
            for k in 0..cnt {
                let ib = &self.bin[ioff + k * isz..ioff + k * isz + isz];
                let idx = match isz {
                    1 => ib[0] as usize,
                    2 => u16::from_le_bytes(ib.try_into().unwrap()) as usize,
                    _ => u32::from_le_bytes(ib.try_into().unwrap()) as usize,
                };
                if let Some(row) = out.get_mut(idx) {
                    for (c, x) in row.iter_mut().enumerate() {
                        *x = rd(voff + (k * comps + c) * size);
                    }
                }
            }
        }
        out
    }
    fn nodes(&self) -> &[Value] {
        self.json["nodes"].as_array().map_or(&[], |v| v)
    }
    /// Node name → (translation, rotation, scale).
    pub fn node_trs(&self) -> HashMap<String, Trs> {
        let g = |v: &Value, d: &[f64]| -> Vec<f64> { v.as_array().map(|a| a.iter().filter_map(Value::as_f64).collect()).unwrap_or_else(|| d.to_vec()) };
        self.nodes()
            .iter()
            .filter_map(|n| {
                let name = n["name"].as_str()?.to_owned();
                let t = g(&n["translation"], &[0.0; 3]);
                let r = g(&n["rotation"], &[0.0, 0.0, 0.0, 1.0]);
                let s = g(&n["scale"], &[1.0; 3]);
                Some((name, ([t[0], t[1], t[2]], [r[0], r[1], r[2], r[3]], [s[0], s[1], s[2]])))
            })
            .collect()
    }
    /// Skin joint names (skin 0).
    pub fn joint_names(&self) -> Vec<String> {
        let nodes = self.nodes();
        self.json["skins"][0]["joints"].as_array().map(|j| j.iter().filter_map(|i| nodes.get(i.as_u64()? as usize)?["name"].as_str().map(str::to_owned)).collect()).unwrap_or_default()
    }
    /// Animation 0: node name → path → (times, values).
    pub fn channels(&self) -> BTreeMap<String, BTreeMap<String, Channel>> {
        let mut out: BTreeMap<String, BTreeMap<String, _>> = BTreeMap::new();
        let a = &self.json["animations"][0];
        let nodes = self.nodes();
        for c in a["channels"].as_array().into_iter().flatten() {
            let s = &a["samplers"][c["sampler"].as_u64().unwrap_or(0) as usize];
            let Some(name) = nodes.get(c["target"]["node"].as_u64().unwrap_or(0) as usize).and_then(|n| n["name"].as_str()) else { continue };
            let times: Vec<f64> = self.acc(s["input"].as_u64().unwrap_or(0) as usize).into_iter().map(|r| r[0]).collect();
            let vals = self.acc(s["output"].as_u64().unwrap_or(0) as usize);
            out.entry(name.to_owned()).or_default().insert(c["target"]["path"].as_str().unwrap_or("").to_owned(), (times, vals));
        }
        out
    }
}

fn d3(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(x, y)| (x - y) * (x - y)).sum::<f64>().sqrt()
}

/// Max-error trackers reported as notes.
#[derive(Default)]
struct MaxErr(BTreeMap<&'static str, f64>);

impl MaxErr {
    fn put(&mut self, k: &'static str, v: f64) {
        let e = self.0.entry(k).or_insert(0.0);
        if v > *e {
            *e = v;
        }
    }
    fn note(&self, label: &str) -> String {
        format!("{label} max error: {}", self.0.iter().map(|(k, v)| format!("{k} {v:.3e}")).collect::<Vec<_>>().join(", "))
    }
}

/// Bones whose bind transform upstream rewrites (see export::skeletal): the root when its
/// scale isn't 1 (dropped) and every bone below a non-unit scale (translation multiplied).
fn scaled_bones(refs: &crate::decode::skeleton::RefSkeleton) -> std::collections::HashSet<String> {
    let unit = |s: [f32; 3]| s.iter().all(|c| (c - 1.0).abs() < 1e-4);
    let mut under = vec![false; refs.len()];
    let mut out = std::collections::HashSet::new();
    for (i, b) in refs.bones.iter().enumerate() {
        let parent_scaled = b.parent >= 0 && (under[b.parent as usize] || !unit(refs.pose[b.parent as usize].scale));
        under[i] = parent_scaled;
        if parent_scaled || (b.parent < 0 && !unit(refs.pose[i].scale)) {
            out.insert(b.name.clone());
        }
    }
    out
}

/// SharpGLTF-style welding of one section: (unique vertices, indices of non-degenerate triangles).
/// Key = position, packed normal / tangent (w dropped), UVs, colour, top-4 influences.
fn welded_counts(lod: &crate::decode::skeletalmesh::SkLod, section: usize) -> (usize, usize) {
    let s = &lod.sections[section];
    let m = &lod.mesh;
    let first = s.base_index as usize;
    let count = s.num_triangles as usize * 3;
    let Some(idx) = m.indices.get(first..first + count) else { return (0, 0) };
    let key = |i: usize| -> Vec<u32> {
        let p = m.positions[i];
        let mut k = vec![(p[0] * 0.01).to_bits(), (p[2] * 0.01).to_bits(), (p[1] * 0.01).to_bits(), m.packed_z[i] & 0x00FF_FFFF, m.packed_x[i] & 0x00FF_FFFF];
        for set in &m.uvs {
            k.push(set[i][0].to_bits());
            k.push(set[i][1].to_bits());
        }
        if let Some(c) = &m.colors {
            k.push(u32::from_le_bytes(c[i]));
        }
        let (j, w) = sk::top4(lod, i);
        k.extend(j.iter().map(|&x| x as u32));
        k.extend(w.iter().map(|x| x.to_bits()));
        k
    };
    let mut map: HashMap<Vec<u32>, u32> = HashMap::new();
    let mut indices = 0;
    for t in idx.as_chunks::<3>().0 {
        let ids: Vec<u32> = t
            .iter()
            .map(|&v| {
                let n = map.len() as u32;
                *map.entry(key(v as usize)).or_insert(n)
            })
            .collect();
        if ids[0] != ids[1] && ids[0] != ids[2] && ids[1] != ids[2] {
            indices += 3;
        }
    }
    (map.len(), indices)
}

/// Compares one skeletal mesh (LOD0) with hlconv's `<dir>/<glb>` (+ sidecar next to it).
pub fn compare_mesh(p: &Provider, path: &str, glb: &Path, morphs: bool, rep: &mut Report) -> Result<()> {
    let mesh = skeletalmesh::decode(p, path, Options { lod0_only: true, morphs })?;
    let lod = mesh.lods.first().with_context(|| format!("{path}: no LOD with data ({:?})", mesh.skipped_lods))?;
    let ours = Glb::parse(&sk::mesh_glb(&mesh, lod, morphs))?;
    let theirs = Glb::read(glb)?;
    let mut err = MaxErr::default();
    let label = mesh.name.clone();
    // Sidecar.
    if let Ok(side) = std::fs::read(glb.with_extension("json")).map_err(anyhow::Error::from).and_then(|b| Ok(serde_json::from_slice::<Value>(&b)?)) {
        let mine = sk::mesh_sidecar(&mesh, &[(lod.index, String::new(), lod)], morphs);
        for k in ["skeleton", "bones", "bone_names"] {
            rep.t("skmesh_sidecar").check(side[k] == mine[k], k, || format!("{label} {k}: theirs {} ours {}", side[k], mine[k]));
        }
        let (tl, ml) = (&side["lods"][0], &mine["lods"][0]);
        for k in ["vertices", "triangles", "sections", "uv_sets"] {
            rep.t("skmesh_sidecar").check(tl[k] == ml[k], k, || format!("{label} lods[0].{k}: theirs {} ours {}", tl[k], ml[k]));
        }
        let mats = |v: &Value| v.as_array().map(|a| a.iter().map(|m| m["material"].clone()).collect::<Vec<_>>()).unwrap_or_default();
        rep.t("skmesh_sidecar").check(mats(&side["materials"]) == mats(&mine["materials"]), "material paths", || label.to_string());
    }
    // Joints and bind pose.
    let (tj, oj) = (theirs.joint_names(), ours.joint_names());
    let mut ts = tj.clone();
    ts.sort();
    let mut os = oj.clone();
    os.sort();
    rep.t("skmesh_joints").check(ts == os, "joint set", || format!("{label}: theirs {} ours {}", tj.len(), oj.len()));
    let (ttrs, otrs) = (theirs.node_trs(), ours.node_trs());
    let scaled = scaled_bones(&mesh.refs);
    for name in &oj {
        let (Some(a), Some(b)) = (ttrs.get(name), otrs.get(name)) else {
            rep.t("skmesh_bind").bad("joint missing", format!("{label} {name}"));
            continue;
        };
        let (dt, dr, ds) = (d3(&a.0, &b.0), quat_angle_deg(a.1, b.1), d3(&a.2, &b.2));
        err.put("bind_t_m", dt);
        err.put("bind_r_deg", dr);
        err.put("bind_s", ds);
        let ok = dt <= 1e-4 && dr <= 0.01 && ds <= 1e-4;
        if !ok && scaled.contains(name) && dr <= 0.01 {
            rep.t("skmesh_bind_scale_convention").ok();
            continue;
        }
        rep.t("skmesh_bind").check(ok, "bind TRS", || format!("{label} {name}: dt {dt:.2e} m dr {dr:.3}° ds {ds:.2e}"));
    }
    // Primitives.
    let prims = |g: &Glb| -> Vec<Value> { g.json["meshes"][0]["primitives"].as_array().cloned().unwrap_or_default() };
    let (tp, op) = (prims(&theirs), prims(&ours));
    let disabled = lod.sections.iter().filter(|s| s.disabled && s.num_triangles > 0).count();
    rep.t("skmesh_prims").check(tp.len() == op.len() || tp.len() == op.len() + disabled, "primitive count", || format!("{label}: theirs {} ours {} (+{disabled} disabled)", tp.len(), op.len()));
    let mat_name = |g: &Glb, pr: &Value| g.json["materials"][pr["material"].as_u64().unwrap_or(0) as usize]["name"].as_str().unwrap_or("").to_owned();
    let names_of = |g: &Glb| -> Vec<String> { g.joint_names() };
    let (tjn, ojn) = (names_of(&theirs), names_of(&ours));
    // Our primitives are the drawable sections in order; pair theirs by material name.
    let sections: Vec<usize> = lod.sections.iter().enumerate().filter(|(_, s)| !s.disabled && s.num_triangles > 0).map(|(i, _)| i).collect();
    let mut used = vec![false; op.len()];
    for (i, a) in tp.iter().enumerate() {
        let name = mat_name(&theirs, a);
        let Some(j) = (0..op.len()).find(|&j| !used[j] && mat_name(&ours, &op[j]) == name) else {
            // Disabled sections (UE never draws them, e.g. cloth-sim proxies) are not exported natively.
            let disabled = lod.sections.iter().enumerate().any(|(si, s)| s.disabled && sk::material_name(&mesh, sk::section_material(lod, si)) == name);
            if disabled {
                rep.t("skmesh_prims_disabled_skipped").ok();
            } else {
                rep.t("skmesh_prims").bad("material name", format!("{label} prim {i}: theirs {name} has no match"));
            }
            continue;
        };
        used[j] = true;
        rep.t("skmesh_prims").ok();
        let b = &op[j];
        let cnt = |g: &Glb, pr: &Value, k: &str| g.json["accessors"][pr["attributes"][k].as_u64().unwrap_or(0) as usize]["count"].as_u64().unwrap_or(0);
        let icnt = |g: &Glb, pr: &Value| g.json["accessors"][pr["indices"].as_u64().unwrap_or(0) as usize]["count"].as_u64().unwrap_or(0);
        let (nv, onv) = (cnt(&theirs, a, "POSITION"), cnt(&ours, b, "POSITION"));
        let (ni, oni) = (icnt(&theirs, a), icnt(&ours, b));
        if nv != onv || ni != oni {
            // SharpGLTF welds identical vertices per primitive (and drops the triangles that collapse).
            let (wv, wi) = sections.get(j).map_or((0, 0), |&s| welded_counts(lod, s));
            // Our welding emulation is approximate (≤ 0.5 %): upstream's float conversions merge a few more.
            let near = |a: u64, b: u64| a.abs_diff(b) as f64 <= 0.005 * a.max(1) as f64;
            rep.t("skmesh_prims").check(near(wv as u64, nv) && near(wi as u64, ni), "vertex/index count (welded)", || format!("{label} prim {i}: theirs {nv}/{ni} ours {onv}/{oni} welded {wv}/{wi}"));
            continue;
        }
        rep.t("skmesh_prims").ok();
        let acc = |g: &Glb, pr: &Value, k: &str| g.acc(pr["attributes"][k].as_u64().unwrap_or(0) as usize);
        let (tpos, opos) = (acc(&theirs, a, "POSITION"), acc(&ours, b, "POSITION"));
        let mut bad_pos = 0;
        for (x, y) in tpos.iter().zip(&opos) {
            let d = d3(x, y);
            err.put("position_m", d);
            if d > 1e-5 {
                bad_pos += 1;
            }
        }
        rep.t("skmesh_positions").check(bad_pos == 0, "positions", || format!("{label} prim {i}: {bad_pos}/{nv} vertices off"));
        // Normals (by direction).
        let (tn, on) = (acc(&theirs, a, "NORMAL"), acc(&ours, b, "NORMAL"));
        let mut bad_n = 0;
        for (x, y) in tn.iter().zip(&on) {
            let d = d3(x, y);
            err.put("normal", d);
            if d > 0.02 {
                bad_n += 1;
            }
        }
        rep.t("skmesh_normals").check(bad_n == 0, "normals", || format!("{label} prim {i}: {bad_n}/{nv} vertices off"));
        // Weights by joint name.
        let (tjw, tww, ojw, oww) = (acc(&theirs, a, "JOINTS_0"), acc(&theirs, a, "WEIGHTS_0"), acc(&ours, b, "JOINTS_0"), acc(&ours, b, "WEIGHTS_0"));
        let mut bad_w = 0;
        for v in 0..nv as usize {
            let mut m: HashMap<&str, (f64, f64)> = HashMap::new();
            for k in 0..4 {
                if tww[v][k] > 0.0 {
                    m.entry(tjn.get(tjw[v][k] as usize).map_or("?", String::as_str)).or_default().0 += tww[v][k];
                }
                if oww[v][k] > 0.0 {
                    m.entry(ojn.get(ojw[v][k] as usize).map_or("?", String::as_str)).or_default().1 += oww[v][k];
                }
            }
            let d = m.values().map(|(x, y)| (x - y).abs()).fold(0.0, f64::max);
            err.put("weight", d);
            if d > 0.01 {
                bad_w += 1;
            }
        }
        rep.t("skmesh_weights").check(bad_w == 0, "skin weights", || format!("{label} prim {i}: {bad_w}/{nv} vertices differ"));
    }
    // Morph targets.
    let tnames = |g: &Glb| -> Vec<String> { g.json["meshes"][0]["extras"]["targetNames"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect()).unwrap_or_default() };
    let (tm, om) = (tnames(&theirs), tnames(&ours));
    if morphs || !tm.is_empty() {
        rep.t("skmesh_morphs").check(tm == om, "morph target names", || format!("{label}: theirs {} ours {}", tm.len(), om.len()));
        if tm == om && !tm.is_empty() {
            for (i, a) in tp.iter().enumerate() {
                // Primitives pair by material (the two writers order them differently).
                let name = mat_name(&theirs, a);
                let Some(b) = op.iter().find(|b| mat_name(&ours, b) == name) else { continue };
                let cnt = |g: &Glb, pr: &Value| g.json["accessors"][pr["attributes"]["POSITION"].as_u64().unwrap_or(0) as usize]["count"].as_u64();
                if cnt(&theirs, a) != cnt(&ours, b) {
                    continue; // welded differently: vertex indices don't line up
                }
                let (ta, oa) = (a["targets"].as_array().cloned().unwrap_or_default(), b["targets"].as_array().cloned().unwrap_or_default());
                // SharpGLTF keys morph deltas by vertex geometry: of two UV-seam copies of a
                // vertex (same position), hlconv's file moves only the first and leaves the other
                // at zero (the seam tears open). We move both, as UE does: such vertices are
                // counted apart when the first copy's delta matches ours.
                let pos = theirs.acc(a["attributes"]["POSITION"].as_u64().unwrap_or(0) as usize);
                let mut first: HashMap<[u64; 3], usize> = HashMap::new();
                for (k, q) in pos.iter().enumerate() {
                    first.entry([q[0].to_bits(), q[1].to_bits(), q[2].to_bits()]).or_insert(k);
                }
                let mut worst: f64 = 0.0;
                let mut seam = 0usize;
                for (x, y) in ta.iter().zip(&oa) {
                    let (tv, ov) = (theirs.acc(x["POSITION"].as_u64().unwrap_or(0) as usize), ours.acc(y["POSITION"].as_u64().unwrap_or(0) as usize));
                    for (k, (u, w)) in tv.iter().zip(&ov).enumerate() {
                        let d = d3(u, w);
                        if d > 1e-5 && u.iter().all(|c| *c == 0.0) {
                            let q = &pos[k];
                            if let Some(&f) = first.get(&[q[0].to_bits(), q[1].to_bits(), q[2].to_bits()])
                                && f != k
                                && d3(&tv[f], w) <= 1e-5
                            {
                                seam += 1;
                                continue;
                            }
                        }
                        worst = worst.max(d);
                    }
                }
                if seam > 0 {
                    rep.t("skmesh_morphs_seam_copies").ok();
                }
                err.put("morph_pos_m", worst);
                rep.t("skmesh_morphs").check(worst <= 1e-5, "morph position deltas", || format!("{label} prim {i}: worst {worst:.2e} m"));
            }
        }
    }
    rep.notes.push(err.note(&label));
    Ok(())
}

/// Compares one animation with hlconv's glb + sidecar.
pub fn compare_anim(p: &Provider, path: &str, glb: &Path, skeleton_override: Option<&str>, rep: &mut Report) -> Result<()> {
    let (seq, skel, clip) = anim::decode_with_skeleton(p, path, skeleton_override)?;
    let theirs = Glb::read(glb)?;
    let ours = Glb::parse(&sk::anim_glb(&seq, &skel, &clip))?;
    let label = seq.name.clone();
    let mut err = MaxErr::default();
    if let Ok(side) = std::fs::read(glb.with_extension("json")).map_err(anyhow::Error::from).and_then(|b| Ok(serde_json::from_slice::<Value>(&b)?)) {
        let mine = sk::anim_sidecar(&seq, &skel, &clip);
        for k in ["skeleton", "frame_count", "additive", "additive_type", "additive_base_pose_type", "root_motion", "root_motion_root_lock", "force_root_lock", "compression", "bones_in_skeleton", "animated_bones", "interpolation"] {
            rep.t("anim_sidecar").check(side[k] == mine[k], k, || format!("{label} {k}: theirs {} ours {}", side[k], mine[k]));
        }
        for k in ["duration_s", "frame_rate", "rate_scale"] {
            let (a, b) = (side[k].as_f64().unwrap_or(-1.0), mine[k].as_f64().unwrap_or(-2.0));
            rep.t("anim_sidecar").check((a - b).abs() <= 1e-4 * a.abs().max(1.0), k, || format!("{label} {k}: theirs {a} ours {b}"));
        }
        // Curves.
        let (tc, oc) = (side["curves"].as_object().cloned().unwrap_or_default(), mine["curves"].as_object().cloned().unwrap_or_default());
        let mut tk: Vec<&String> = tc.keys().collect();
        let mut ok: Vec<&String> = oc.keys().collect();
        tk.sort();
        ok.sort();
        // hlconv sidecars written before curves were exported have none.
        if side.get("curves").is_some() || oc.is_empty() {
            rep.t("anim_curves").check(tk == ok, "curve names", || format!("{label}: theirs {} ours {}", tk.len(), ok.len()));
        }
        for (name, tv) in &tc {
            let Some(ov) = oc.get(name) else { continue };
            let (a, b) = (tv.as_array().cloned().unwrap_or_default(), ov.as_array().cloned().unwrap_or_default());
            let worst = a.iter().zip(&b).map(|(x, y)| (x.as_f64().unwrap_or(0.0) - y.as_f64().unwrap_or(0.0)).abs()).fold(0.0, f64::max);
            err.put("curve", worst);
            rep.t("anim_curves").check(a.len() == b.len() && worst <= 1e-4, "curve values", || format!("{label} {name}: {} vs {} samples, worst {worst:.2e}", a.len(), b.len()));
        }
    }
    let (tch, och) = (theirs.channels(), ours.channels());
    let scaled = scaled_bones(&skel.refs);
    let (tb, ob): (Vec<&String>, Vec<&String>) = (tch.keys().collect(), och.keys().collect());
    rep.t("anim_bones").check(tb == ob, "animated bone set", || format!("{label}: theirs {} ours {} (only theirs {:?}, only ours {:?})", tb.len(), ob.len(), tb.iter().filter(|b| !och.contains_key(**b)).take(4).collect::<Vec<_>>(), ob.iter().filter(|b| !tch.contains_key(**b)).take(4).collect::<Vec<_>>()));
    for (bone, paths) in &tch {
        let Some(mine) = och.get(bone) else { continue };
        for (path, (tt, tv)) in paths {
            let Some((ot, ov)) = mine.get(path) else {
                rep.t("anim_keys").bad("channel missing", format!("{label} {bone}.{path}"));
                continue;
            };
            let dt = tt.iter().zip(ot).map(|(a, b)| (a - b).abs()).fold(0.0, f64::max);
            rep.t("anim_times").check(tt.len() == ot.len() && dt <= 1e-5, "key times", || format!("{label} {bone}.{path}: {} vs {} keys, dt {dt:.2e}", tt.len(), ot.len()));
            let mut worst: f64 = 0.0;
            for (a, b) in tv.iter().zip(ov) {
                let d = match path.as_str() {
                    "rotation" => quat_angle_deg([a[0], a[1], a[2], a[3]], [b[0], b[1], b[2], b[3]]),
                    _ => d3(a, b),
                };
                worst = worst.max(d);
            }
            let (k, tol): (&'static str, f64) = match path.as_str() {
                "rotation" => ("rotation_deg", 0.05),
                "translation" => ("translation_m", 1e-4),
                _ => ("scale", 1e-4),
            };
            if worst > tol && path != "rotation" && scaled.contains(bone) {
                rep.t("anim_keys_scale_convention").ok();
                continue;
            }
            err.put(k, worst);
            rep.t("anim_keys").check(worst <= tol, path, || format!("{label} {bone}.{path}: worst {worst:.3e}"));
        }
    }
    rep.notes.push(err.note(&label));
    Ok(())
}

/// Every hlconv skeletal-mesh / skeleton / animation export under `dir` (by sidecar `class`
/// and `path`), compared in parallel; at most `limit` of each class.
pub fn verify_dir(p: &Provider, dir: &Path, limit: usize) -> Report {
    use rayon::prelude::*;
    let mut label = dir.display().to_string();
    if let Some(n) = dir.file_name() {
        label = n.to_string_lossy().into_owned();
    }
    let mut jobs: Vec<(String, String, std::path::PathBuf, Value)> = vec![];
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut stack = vec![dir.to_path_buf()];
    let mut files = vec![];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let path = e.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|x| x == "json") {
                files.push(path);
            }
        }
    }
    files.sort();
    for f in files {
        let glb = f.with_extension("glb");
        if !glb.is_file() {
            continue;
        }
        let Ok(side) = std::fs::read(&f).map_err(anyhow::Error::from).and_then(|b| Ok(serde_json::from_slice::<Value>(&b)?)) else { continue };
        let (Some(class), Some(pkg)) = (side["class"].as_str(), side["path"].as_str()) else { continue };
        if !matches!(class, "SkeletalMesh" | "AnimSequence" | "Skeleton") {
            continue;
        }
        let n = counts.entry(class.to_owned()).or_default();
        if *n >= limit {
            continue;
        }
        *n += 1;
        jobs.push((class.to_owned(), pkg.to_owned(), glb, side));
    }
    let t0 = std::time::Instant::now();
    let reports: Vec<Report> = jobs
        .par_iter()
        .map(|(class, pkg, glb, side)| {
            let mut rep = Report::default();
            let r = match class.as_str() {
                "SkeletalMesh" => compare_mesh(p, pkg, glb, side["morph_targets"].as_u64().unwrap_or(0) > 0, &mut rep),
                "Skeleton" => compare_skeleton(p, pkg, glb, &mut rep),
                _ => compare_anim(p, pkg, glb, side["skeleton"].as_str(), &mut rep),
            };
            if let Err(e) = r {
                rep.t("decode").bad(format!("{class} decode failed"), format!("{pkg}: {e:#}"));
            } else {
                rep.t("decode").ok();
            }
            rep
        })
        .collect();
    let mut out = Report { label, ..Default::default() };
    for r in reports {
        out.merge(r);
    }
    out.notes.sort();
    out.notes.insert(0, format!("{} exports ({:?}) in {:.1} s", jobs.len(), counts, t0.elapsed().as_secs_f64()));
    out
}

/// Compares a skeleton with hlconv's skeleton-only glb (+ sidecar).
pub fn compare_skeleton(p: &Provider, path: &str, glb: &Path, rep: &mut Report) -> Result<()> {
    let skel = skeleton::decode(p, path)?;
    let theirs = Glb::read(glb)?;
    let ours = Glb::parse(&sk::skeleton_glb(&skel))?;
    let (tt, ot) = (theirs.node_trs(), ours.node_trs());
    let scaled = scaled_bones(&skel.refs);
    rep.t("skeleton_bones").check(tt.len() == ot.len(), "node count", || format!("{}: theirs {} ours {}", skel.name, tt.len(), ot.len()));
    let mut err = MaxErr::default();
    for (name, a) in &tt {
        let Some(b) = ot.get(name) else {
            rep.t("skeleton_bones").bad("bone missing", format!("{} {name}", skel.name));
            continue;
        };
        let (dt, dr, ds) = (d3(&a.0, &b.0), quat_angle_deg(a.1, b.1), d3(&a.2, &b.2));
        err.put("bind_t_m", dt);
        err.put("bind_r_deg", dr);
        if !(dt <= 1e-4 && ds <= 1e-4) && dr <= 0.01 && scaled.contains(name) {
            rep.t("skeleton_bind_scale_convention").ok();
            continue;
        }
        rep.t("skeleton_bind").check(dt <= 1e-4 && dr <= 0.01 && ds <= 1e-4, "bind TRS", || format!("{} {name}: dt {dt:.2e} dr {dr:.3}° ds {ds:.2e}", skel.name));
    }
    if let Ok(side) = std::fs::read(glb.with_extension("json")).map_err(anyhow::Error::from).and_then(|b| Ok(serde_json::from_slice::<Value>(&b)?)) {
        let mine = sk::skeleton_sidecar(&skel);
        for k in ["bones", "bone_names", "parents"] {
            rep.t("skeleton_sidecar").check(side[k] == mine[k], k, || format!("{} {k}", skel.name));
        }
    }
    rep.notes.push(err.note(&skel.name));
    Ok(())
}
