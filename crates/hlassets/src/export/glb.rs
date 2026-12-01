//! Static mesh LOD → glTF binary in the hlconv/M2 convention (glTF Y-up,
//! metres: `(x, z, y) * 0.01`; the Y/Z mirror turns UE's clockwise front faces
//! into glTF counter-clockwise ones, so indices are kept).
//!
//! One node, one mesh, one primitive per section named after the slot's
//! material object (what the client's material lookup keys on). Each section
//! gets accessors over its own vertex range (`MinVertexIndex..=MaxVertexIndex`),
//! so no vertex data is duplicated in the file or in the loaded meshes.
//! Attributes: POSITION, NORMAL, TANGENT (UE's own basis; w flipped for the
//! mirror), TEXCOORD_0/1, and COLOR_0 (HL's vertex colours as stored, RGBA8 normalized) when
//! the LOD has a colour buffer (WP-A: the layer / moss masks of HL's layered masters; the
//! client keeps them as `ATTRIBUTE_HL_VC`, never as a tint). UV sets ≥ 2 are not written, except
//! TEXCOORD_2 on river surfaces (`MI_River*`, the foam band).

use serde_json::{Value, json};

use crate::decode::staticmesh::{MeshLod, StaticMesh};

fn pad4(v: &mut Vec<u8>, byte: u8) {
    while !v.len().is_multiple_of(4) {
        v.push(byte);
    }
}

fn norm3(v: [f32; 3]) -> [f32; 3] {
    let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if l > 1e-12 { [v[0] / l, v[1] / l, v[2] / l] } else { [0.0, 1.0, 0.0] }
}

/// Per-primitive glTF `extras` key: the primitive's TANGENT is mikktspace, computed exactly as
/// Bevy's `Mesh::generate_tangents` computes it on load (same crate, same inputs, same w flip), so
/// the client may skip regenerating it (`hlmaterial::retangent`). Absent = UE's own basis (the
/// client regenerates as before).
pub const TANGENTS_KEY: &str = "openhl_tangents";
pub const TANGENTS_MIKK: &str = "mikk1";

/// Bevy's `MikktspaceGeometryHelper` (bevy_mesh 0.19 `mikktspace.rs`) over one primitive's
/// rebased vertex range.
struct Mikk<'a> {
    idx: &'a [u32],
    pos: &'a [[f32; 3]],
    nrm: &'a [[f32; 3]],
    uv: &'a [[f32; 2]],
    out: Vec<[f32; 4]>,
}

impl bevy_mikktspace::Geometry for Mikk<'_> {
    fn num_faces(&self) -> usize {
        self.idx.len() / 3
    }
    fn num_vertices_of_face(&self, _: usize) -> usize {
        3
    }
    fn position(&self, face: usize, vert: usize) -> [f32; 3] {
        self.pos[self.idx[face * 3 + vert] as usize]
    }
    fn normal(&self, face: usize, vert: usize) -> [f32; 3] {
        self.nrm[self.idx[face * 3 + vert] as usize]
    }
    fn tex_coord(&self, face: usize, vert: usize) -> [f32; 2] {
        self.uv[self.idx[face * 3 + vert] as usize]
    }
    fn set_tangent(&mut self, ts: Option<bevy_mikktspace::TangentSpace>, face: usize, vert: usize) {
        let i = self.idx[face * 3 + vert] as usize;
        self.out[i] = ts.unwrap_or_default().tangent_encoded();
    }
}

/// mikktspace tangents for one primitive (rebased indices into `pos`/`nrm`/`uv`), with Bevy's
/// handedness flip; None if generation fails.
pub fn mikk_tangents(idx: &[u32], pos: &[[f32; 3]], nrm: &[[f32; 3]], uv: &[[f32; 2]]) -> Option<Vec<[f32; 4]>> {
    let mut m = Mikk { idx, pos, nrm, uv, out: vec![[0.0; 4]; pos.len()] };
    bevy_mikktspace::generate_tangents(&mut m).ok()?;
    for t in &mut m.out {
        t[3] = -t[3];
    }
    Some(m.out)
}

/// glTF material name for a section (sidecar `material_slots` uses the same rule).
pub fn section_material_name(mesh: &StaticMesh, material_index: i32, section: usize) -> String {
    match mesh.materials.get(usize::try_from(material_index).unwrap_or(usize::MAX)) {
        Some(m) if !m.material_name.is_empty() => m.material_name.clone(),
        Some(m) => m.slot_name.clone(),
        None => format!("MaterialSlot_{section}"),
    }
}

/// Writes one LOD as a `.glb`. `name` is the mesh/node name.
pub fn write_lod(mesh: &StaticMesh, lod: &MeshLod, name: &str) -> Vec<u8> {
    let nv = lod.positions.len();
    // HL's river surfaces also get UV set 2 (MM_RiverDefault's MF_FoamMask reads TEXCOORD_2.y, a
    // cross-river band; the client loads it in place of UV 1, `hlmaterial::river_uv2`).
    let river = mesh.materials.iter().any(|m| m.material_name.starts_with("MI_River"));
    let uv_sets = lod.uvs.len().min(if river { 3 } else { 2 });
    // Vertex streams (whole LOD, converted once), then per-section accessors into them.
    let mut bin: Vec<u8> = Vec::with_capacity(nv * (12 + 12 + 16 + 8 * uv_sets) + lod.indices.len() * 4);
    let mut views = vec![];
    let mut add_view = |bin: &mut Vec<u8>, data: &[u8], target: u32, stride: Option<usize>| -> usize {
        pad4(bin, 0);
        let off = bin.len();
        bin.extend_from_slice(data);
        let mut v = json!({"buffer": 0, "byteOffset": off, "byteLength": data.len(), "target": target});
        if let Some(s) = stride {
            v["byteStride"] = json!(s);
        }
        views.push(v);
        views.len() - 1
    };
    let mut pos = Vec::with_capacity(nv * 12);
    let mut gl_pos = Vec::with_capacity(nv);
    for p in &lod.positions {
        let g = [p[0] * 0.01, p[2] * 0.01, p[1] * 0.01];
        gl_pos.push(g);
        for c in g {
            pos.extend_from_slice(&c.to_le_bytes());
        }
    }
    let mut nrm = Vec::with_capacity(nv * 12);
    let mut gl_nrm = Vec::with_capacity(nv);
    let mut tan = Vec::with_capacity(nv * 16);
    for i in 0..nv {
        let z = lod.tangent_z.get(i).copied().unwrap_or([0.0, 0.0, 1.0, 1.0]);
        let x = lod.tangent_x.get(i).copied().unwrap_or([1.0, 0.0, 0.0, 0.0]);
        let n = norm3([z[0], z[2], z[1]]);
        let t = norm3([x[0], x[2], x[1]]);
        // UE: binormal = cross(N, T) * sign(TangentZ.w). The Y/Z swap is a mirror, which flips the cross product.
        let w = if z[3] < 0.0 { 1.0f32 } else { -1.0 };
        gl_nrm.push(n);
        for c in n {
            nrm.extend_from_slice(&c.to_le_bytes());
        }
        for c in [t[0], t[1], t[2], w] {
            tan.extend_from_slice(&c.to_le_bytes());
        }
    }
    let mut uv_bytes = vec![];
    for set in lod.uvs.iter().take(uv_sets) {
        let mut b = Vec::with_capacity(nv * 8);
        for uv in set {
            b.extend_from_slice(&uv[0].to_le_bytes());
            b.extend_from_slice(&uv[1].to_le_bytes());
        }
        uv_bytes.push(b);
    }
    let v_pos = add_view(&mut bin, &pos, 34962, Some(12));
    let v_nrm = add_view(&mut bin, &nrm, 34962, Some(12));
    let v_tan = add_view(&mut bin, &tan, 34962, Some(16));
    let v_uv: Vec<usize> = uv_bytes.iter().map(|b| add_view(&mut bin, b, 34962, Some(8))).collect();
    // HL vertex colours (any colour buffer, even all white: UE's no-buffer default is white too,
    // but the client's fallback for a missing attribute is per master).
    let v_col = lod.colors.as_ref().filter(|c| c.len() == nv).map(|c| {
        let b: Vec<u8> = c.iter().flatten().copied().collect();
        add_view(&mut bin, &b, 34962, Some(4))
    });

    let mut accessors: Vec<Value> = vec![];
    let mut primitives = vec![];
    let mut materials: Vec<Value> = vec![];
    for (si, s) in lod.sections.iter().enumerate() {
        if s.num_triangles == 0 {
            continue;
        }
        let first = s.first_index as usize;
        let count = s.num_triangles as usize * 3;
        let Some(idx) = lod.indices.get(first..first + count) else { continue };
        // Vertex range actually used (UE's Min/MaxVertexIndex, tightened to be safe).
        let lo = idx.iter().copied().min().unwrap_or(0).min(s.min_vertex) as usize;
        let hi = idx.iter().copied().max().unwrap_or(0).max(s.max_vertex.min(nv.saturating_sub(1) as u32)) as usize;
        let n = hi - lo + 1;
        let (mut mn, mut mx) = ([f32::MAX; 3], [f32::MIN; 3]);
        for p in &gl_pos[lo..=hi] {
            for k in 0..3 {
                mn[k] = mn[k].min(p[k]);
                mx[k] = mx[k].max(p[k]);
            }
        }
        // mikktspace per primitive (what the client would compute on load), else UE's basis.
        let rebased_idx: Vec<u32> = idx.iter().map(|&i| i - lo as u32).collect();
        let mikk_view = lod
            .uvs
            .first()
            .filter(|u| u.len() > hi)
            .and_then(|uv| mikk_tangents(&rebased_idx, &gl_pos[lo..=hi], &gl_nrm[lo..=hi], &uv[lo..=hi]))
            .map(|t| {
                let b: Vec<u8> = t.iter().flatten().flat_map(|c| c.to_le_bytes()).collect();
                add_view(&mut bin, &b, 34962, Some(16))
            });
        let mut attrs = serde_json::Map::new();
        let mut acc = |view: usize, elem: usize, ty: &str, extra: Option<(Value, Value)>| -> usize {
            let mut a = json!({"bufferView": view, "byteOffset": lo * elem, "componentType": 5126, "count": n, "type": ty});
            if let Some((mn, mx)) = extra {
                a["min"] = mn;
                a["max"] = mx;
            }
            accessors.push(a);
            accessors.len() - 1
        };
        attrs.insert("POSITION".into(), json!(acc(v_pos, 12, "VEC3", Some((json!(mn), json!(mx))))));
        attrs.insert("NORMAL".into(), json!(acc(v_nrm, 12, "VEC3", None)));
        if mikk_view.is_none() {
            attrs.insert("TANGENT".into(), json!(acc(v_tan, 16, "VEC4", None)));
        }
        for (k, v) in v_uv.iter().enumerate() {
            attrs.insert(format!("TEXCOORD_{k}"), json!(acc(*v, 8, "VEC2", None)));
        }
        if let Some(v) = mikk_view {
            accessors.push(json!({"bufferView": v, "byteOffset": 0, "componentType": 5126, "count": n, "type": "VEC4"}));
            attrs.insert("TANGENT".into(), json!(accessors.len() - 1));
        }
        if let Some(v) = v_col {
            accessors.push(json!({"bufferView": v, "byteOffset": lo * 4, "componentType": 5121, "normalized": true, "count": n, "type": "VEC4"}));
            attrs.insert("COLOR_0".into(), json!(accessors.len() - 1));
        }
        let rebased: Vec<u8> = rebased_idx.iter().flat_map(|i| i.to_le_bytes()).collect();
        let vi = add_view(&mut bin, &rebased, 34963, None);
        accessors.push(json!({"bufferView": vi, "componentType": 5125, "count": count, "type": "SCALAR"}));
        let ia = accessors.len() - 1;
        let mat_name = section_material_name(mesh, s.material_index, si);
        let mi = match materials.iter().position(|m| m["name"] == json!(mat_name)) {
            Some(i) => i,
            None => {
                materials.push(json!({"name": mat_name, "pbrMetallicRoughness": {"baseColorFactor": [1.0, 1.0, 1.0, 1.0]}}));
                materials.len() - 1
            }
        };
        let mut prim = json!({"attributes": attrs, "indices": ia, "material": mi, "mode": 4});
        if mikk_view.is_some() {
            prim["extras"] = json!({ TANGENTS_KEY: TANGENTS_MIKK });
        }
        primitives.push(prim);
    }
    pad4(&mut bin, 0);
    let doc = json!({
        "asset": {"version": "2.0", "generator": "openhl hlassets"},
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": [{"name": name, "mesh": 0}],
        "meshes": [{"name": name, "primitives": primitives}],
        "materials": materials,
        "accessors": accessors,
        "bufferViews": views,
        "buffers": [{"byteLength": bin.len()}],
    });
    let mut js = serde_json::to_vec(&doc).unwrap_or_default();
    pad4(&mut js, b' ');
    let total = 12 + 8 + js.len() + 8 + bin.len();
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(b"glTF");
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&(js.len() as u32).to_le_bytes());
    out.extend_from_slice(b"JSON");
    out.extend_from_slice(&js);
    out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    out.extend_from_slice(b"BIN\0");
    out.extend_from_slice(&bin);
    out
}

/// Parsed summary of a glb: per primitive (material name, vertex count, index count, POSITION min/max).
#[derive(Debug, Clone, Default)]
pub struct GlbSummary {
    pub primitives: Vec<PrimitiveSummary>,
}

/// (material name, vertex count, index count, POSITION min/max).
pub type PrimitiveSummary = (String, usize, usize, Option<([f64; 3], [f64; 3])>);

impl GlbSummary {
    pub fn vertices(&self) -> usize {
        self.primitives.iter().map(|p| p.1).sum()
    }
    pub fn indices(&self) -> usize {
        self.primitives.iter().map(|p| p.2).sum()
    }
    pub fn bounds(&self) -> Option<([f64; 3], [f64; 3])> {
        let mut out: Option<([f64; 3], [f64; 3])> = None;
        for (_, _, _, b) in &self.primitives {
            let Some((a, z)) = b else { continue };
            out = Some(match out {
                None => (*a, *z),
                Some((lo, hi)) => ([lo[0].min(a[0]), lo[1].min(a[1]), lo[2].min(a[2])], [hi[0].max(z[0]), hi[1].max(z[1]), hi[2].max(z[2])]),
            });
        }
        out
    }
}

/// Reads the JSON chunk of a glb (either ours or hlconv's) and summarises it.
pub fn summarize(glb: &[u8]) -> anyhow::Result<GlbSummary> {
    anyhow::ensure!(glb.len() >= 20 && &glb[0..4] == b"glTF", "not a glb");
    let jlen = u32::from_le_bytes(glb[12..16].try_into()?) as usize;
    anyhow::ensure!(&glb[16..20] == b"JSON" && 20 + jlen <= glb.len(), "bad glb JSON chunk");
    let doc: Value = serde_json::from_slice(&glb[20..20 + jlen])?;
    let acc = doc["accessors"].as_array().cloned().unwrap_or_default();
    let mats = doc["materials"].as_array().cloned().unwrap_or_default();
    let mut s = GlbSummary::default();
    for m in doc["meshes"].as_array().into_iter().flatten() {
        for p in m["primitives"].as_array().into_iter().flatten() {
            let pa = p["attributes"]["POSITION"].as_u64().map(|i| &acc[i as usize]);
            let nv = pa.and_then(|a| a["count"].as_u64()).unwrap_or(0) as usize;
            let bounds = pa.and_then(|a| {
                let f = |k: &str| -> Option<[f64; 3]> {
                    let v = a[k].as_array()?;
                    Some([v.first()?.as_f64()?, v.get(1)?.as_f64()?, v.get(2)?.as_f64()?])
                };
                Some((f("min")?, f("max")?))
            });
            let ni = p["indices"].as_u64().map(|i| acc[i as usize]["count"].as_u64().unwrap_or(0)).unwrap_or(0) as usize;
            let mat = p["material"].as_u64().and_then(|i| mats.get(i as usize)).and_then(|m| m["name"].as_str()).unwrap_or("").to_owned();
            s.primitives.push((mat, nv, ni, bounds));
        }
    }
    Ok(s)
}
