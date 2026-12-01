//! Static merge at cache-materialisation time (docs/design/render-performance.md).
//!
//! Every render entity costs the client per-entity CPU work every frame (visibility, transform
//! propagation, extraction, per-view instance buffers), no matter how few triangles it has. HL's
//! far foliage alone is ~37k one-card entities around the castle. This pass bakes the instances
//! whose drawing has no per-instance semantics into a few meshes per (cell, material):
//!
//! - **single-LOD meshes with no HL cull distance** — the client spawns those as
//!   `LodSpawn::Always` (always drawn while the tier is shown), so a merged mesh draws exactly
//!   the same pixels, only frustum-culled per cell instead of per instance;
//! - **not claimed by the objects layer** (doors, gates, clock hands: those must move);
//! - **opaque or masked materials** without per-object shading: no translucent / invisible
//!   ones (the client fades / skips those per instance), no special surface families the
//!   client swaps onto custom shaders (decals, glass, windows, water), and no wind sway that
//!   depends on the mesh pivot (grass) or a per-instance seed (cloth);
//! - **small meshes** (≤ [`MAX_INSTANCE_VERTS`] vertices), so vertex data duplicated by baking
//!   stays small (HL's far-foliage cards are 16 vertices).
//!
//! Output (all inside the tier dir, written by the caller's atomic writer):
//! - `merged/m<N>.glb`: one primitive (one material), positions relative to the cell centre;
//!   HL vertex colours (`COLOR_0`, WP-A's layer / moss masks) are carried along;
//! - level.json: each merged glb as a synthetic mesh (`<prefix>_m<N>`, no sidecar) with one
//!   instance record at the cell centre (`source` = `Merged:…`, `collision: false`, `shadow`
//!   as the parts it holds), and every merged transform moved into a record with
//!   `"render": false` — still read for collision, never drawn. A client with merging off
//!   (`OPENHL_MERGED=0`) draws those records and skips the `Merged:` ones.
//!
//! Shadows: a part casts in the merged mesh exactly when it would have alone (HL's
//! `CastShadow && bCastDynamicShadow`, minus the client's small-foliage rule), so groups are
//! split by that flag.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

/// Bump when the merge rules or the merged file format change.
/// 2: pool glbs missing from the cache are regenerated before merging (v1 skipped them).
/// 3: seasonal instances (HL `SeasonSelectorComponent`: `seasons_only` / `season_materials`,
/// written since this version) are never merged; tiers are redone to pick the fields up.
/// 4: seasonal meshes other than the placed one (`SeasonMeshes`) exported as their own records.
/// 5: HL vertex colours (`COLOR_0`, the layer / moss masks of WP-A's layered masters) are carried
/// into merged meshes (parts without colours get UE's white); meshes with colours are mergeable.
/// 6: merged meshes carry mikktspace tangents computed on the merged geometry, flagged
/// `openhl_tangents` like [`super::glb::write_lod`]'s, so the client skips regenerating them.
pub const MERGE_VERSION: u32 = 6;

/// Merge cell (m): frustum culling of merged parts happens per cell.
pub const CELL_M: f32 = 64.0;
/// Far foliage (beyond the detail tiles, never near the camera): bigger cells.
pub const FAR_CELL_M: f32 = 128.0;
/// Meshes with more vertices than this per instance are left instanced.
pub const MAX_INSTANCE_VERTS: usize = 4096;
/// A merged mesh is split beyond this many vertices.
pub const MAX_MESH_VERTS: usize = 1 << 20;
/// Instance-record `source` prefix of merged meshes (the client's A/B switch keys on it).
pub const SOURCE_PREFIX: &str = "Merged:";
/// The client's small-foliage shadow rule (`world/tier.rs` `SMALL_FOLIAGE_RADIUS_M`).
const SMALL_FOLIAGE_RADIUS_M: f32 = 2.0;
/// Claimed (objects-layer) transforms within this distance (m) are never merged.
const CLAIM_EPS_M: f32 = 0.02;

/// Material masters whose look the client builds per object, or that it never draws as plain
/// opaque/masked `StandardMaterial` (hlmaterial's surface families, decals, water, VFX).
const DENY_PREFIXES: &[&str] = &["M_P_Decal", "MM_Glass", "MM_Window", "MM_water", "MM_Water", "MM_River", "MM_CavDungeon_OptimisedWater", "VFX_", "MM_Invisible"];

#[derive(Default, Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MergeReport {
    pub merged_instances: usize,
    pub merged_meshes: usize,
    pub vertices: usize,
    pub bytes: u64,
    pub skipped_lods: usize,
    pub skipped_cull: usize,
    pub skipped_material: usize,
    pub skipped_claimed: usize,
    pub skipped_large: usize,
    pub skipped_glb: usize,
    #[serde(default)]
    pub skipped_seasonal: usize,
}

/// One primitive of a pool glb (glTF space, mesh-local).
#[derive(Clone, Default)]
struct Prim {
    material: String,
    pos: Vec<[f32; 3]>,
    nrm: Vec<[f32; 3]>,
    tan: Vec<[f32; 4]>,
    uv0: Vec<[f32; 2]>,
    uv1: Vec<[f32; 2]>,
    /// HL vertex colours (RGBA8, as stored), empty when the mesh has none.
    col: Vec<[u8; 4]>,
    idx: Vec<u32>,
}

struct MeshData {
    prims: Vec<Prim>,
    slots: Vec<String>,
    /// Bounding-sphere radius (m) as the client computes it (sidecar bounds half-diagonal).
    radius: f32,
    lods: usize,
    verts: usize,
}

/// Merged geometry of one (cell, material, shadow, layout) group.
#[derive(Default)]
struct Acc {
    pos: Vec<[f32; 3]>,
    nrm: Vec<[f32; 3]>,
    tan: Vec<[f32; 4]>,
    uv0: Vec<[f32; 2]>,
    uv1: Vec<[f32; 2]>,
    /// Vertex colours; once any part had them, every vertex has one (white for parts without).
    col: Vec<[u8; 4]>,
    idx: Vec<u32>,
    instances: usize,
}

#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct GroupKey {
    cell: [i32; 3],
    material: String,
    shadow: bool,
    uv1: bool,
}

/// Reads one of our pool glbs ([`super::glb::write_lod`]'s layout: one node without a
/// transform, float attributes (+ unsigned-byte `COLOR_0`), u32/u16 indices). Anything else is refused.
fn read_glb(bytes: &[u8]) -> Result<Vec<Prim>> {
    anyhow::ensure!(bytes.len() >= 20 && &bytes[0..4] == b"glTF", "not a glb");
    let jlen = u32::from_le_bytes(bytes[12..16].try_into()?) as usize;
    anyhow::ensure!(&bytes[16..20] == b"JSON" && 20 + jlen + 8 <= bytes.len(), "bad JSON chunk");
    let doc: Value = serde_json::from_slice(&bytes[20..20 + jlen])?;
    let bin_off = 20 + jlen;
    let blen = u32::from_le_bytes(bytes[bin_off..bin_off + 4].try_into()?) as usize;
    anyhow::ensure!(&bytes[bin_off + 4..bin_off + 8] == b"BIN\0" && bin_off + 8 + blen <= bytes.len(), "bad BIN chunk");
    let bin = &bytes[bin_off + 8..bin_off + 8 + blen];
    let nodes = doc["nodes"].as_array().context("no nodes")?;
    if nodes.len() != 1 || ["matrix", "translation", "rotation", "scale", "children"].iter().any(|k| nodes[0].get(*k).is_some()) {
        bail!("node layout not mergeable");
    }
    let acc = doc["accessors"].as_array().context("no accessors")?;
    let views = doc["bufferViews"].as_array().context("no views")?;
    let mats = doc["materials"].as_array().cloned().unwrap_or_default();
    let read_f = |ai: u64, comps: usize| -> Result<Vec<f32>> {
        let a = acc.get(ai as usize).context("accessor")?;
        anyhow::ensure!(a["componentType"].as_u64() == Some(5126), "non-float attribute");
        let v = views.get(a["bufferView"].as_u64().context("view")? as usize).context("view")?;
        let count = a["count"].as_u64().unwrap_or(0) as usize;
        let base = v["byteOffset"].as_u64().unwrap_or(0) as usize + a["byteOffset"].as_u64().unwrap_or(0) as usize;
        let stride = v["byteStride"].as_u64().map_or(comps * 4, |s| s as usize);
        let mut out = Vec::with_capacity(count * comps);
        for i in 0..count {
            for c in 0..comps {
                let o = base + i * stride + c * 4;
                out.push(f32::from_le_bytes(bin.get(o..o + 4).context("attribute out of range")?.try_into()?));
            }
        }
        Ok(out)
    };
    let mut prims = vec![];
    for m in doc["meshes"].as_array().into_iter().flatten() {
        for p in m["primitives"].as_array().into_iter().flatten() {
            if p["mode"].as_u64().unwrap_or(4) != 4 {
                bail!("non-triangle primitive");
            }
            let at = &p["attributes"];
            let get = |k: &str, comps: usize| -> Result<Option<Vec<f32>>> { at[k].as_u64().map(|i| read_f(i, comps)).transpose() };
            let pos = get("POSITION", 3)?.context("no POSITION")?;
            let n = pos.len() / 3;
            let nrm = get("NORMAL", 3)?.context("no NORMAL")?;
            let tan = get("TANGENT", 4)?.context("no TANGENT")?;
            let uv0 = get("TEXCOORD_0", 2)?.context("no TEXCOORD_0")?;
            let uv1 = get("TEXCOORD_1", 2)?;
            // TEXCOORD_2 (river surfaces' foam band, `glb::write_lod`) is left out of a merge; the
            // client falls back to the vertex-colour foam mask without it.
            if at.get("COLOR_1").is_some() {
                bail!("extra attributes");
            }
            let col = match at["COLOR_0"].as_u64() {
                Some(ai) => read_colors(acc, views, bin, ai)?,
                None => vec![],
            };
            anyhow::ensure!(col.is_empty() || col.len() == n, "colour count");
            let ia = acc.get(p["indices"].as_u64().context("unindexed")? as usize).context("indices")?;
            let iv = views.get(ia["bufferView"].as_u64().context("view")? as usize).context("view")?;
            let ibase = iv["byteOffset"].as_u64().unwrap_or(0) as usize + ia["byteOffset"].as_u64().unwrap_or(0) as usize;
            let icount = ia["count"].as_u64().unwrap_or(0) as usize;
            let idx: Vec<u32> = match ia["componentType"].as_u64() {
                Some(5125) => (0..icount).map(|i| bin.get(ibase + i * 4..ibase + i * 4 + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap_or_default()))).collect::<Option<_>>(),
                Some(5123) => (0..icount).map(|i| bin.get(ibase + i * 2..ibase + i * 2 + 2).map(|b| u16::from_le_bytes(b.try_into().unwrap_or_default()) as u32)).collect::<Option<_>>(),
                _ => None,
            }
            .context("bad indices")?;
            anyhow::ensure!(idx.iter().all(|&i| (i as usize) < n) && idx.len().is_multiple_of(3), "index out of range");
            let material = p["material"].as_u64().and_then(|i| mats.get(i as usize)).and_then(|m| m["name"].as_str()).unwrap_or("").to_owned();
            let chunk3 = |v: &[f32]| v.as_chunks::<3>().0.to_vec();
            let chunk2 = |v: &[f32]| v.as_chunks::<2>().0.to_vec();
            prims.push(Prim {
                material,
                pos: chunk3(&pos),
                nrm: chunk3(&nrm),
                tan: tan.as_chunks::<4>().0.to_vec(),
                uv0: chunk2(&uv0),
                uv1: uv1.as_deref().map(chunk2).unwrap_or_default(),
                col,
                idx,
            });
        }
    }
    Ok(prims)
}

/// glTF `COLOR_0` as RGBA8: unsigned-byte normalized (what [`super::glb::write_lod`] writes) or
/// float VEC3 / VEC4.
fn read_colors(acc: &[Value], views: &[Value], bin: &[u8], ai: u64) -> Result<Vec<[u8; 4]>> {
    let a = acc.get(ai as usize).context("accessor")?;
    let v = views.get(a["bufferView"].as_u64().context("view")? as usize).context("view")?;
    let count = a["count"].as_u64().unwrap_or(0) as usize;
    let base = v["byteOffset"].as_u64().unwrap_or(0) as usize + a["byteOffset"].as_u64().unwrap_or(0) as usize;
    let comps = match a["type"].as_str() {
        Some("VEC4") => 4,
        Some("VEC3") => 3,
        _ => bail!("colour accessor type"),
    };
    let (csize, float) = match a["componentType"].as_u64() {
        Some(5121) => (1, false),
        Some(5126) => (4, true),
        _ => bail!("colour component type"),
    };
    let stride = v["byteStride"].as_u64().map_or(comps * csize, |s| s as usize);
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let mut c = [255u8; 4];
        for (k, ck) in c.iter_mut().enumerate().take(comps) {
            let o = base + i * stride + k * csize;
            *ck = if float {
                let f = f32::from_le_bytes(bin.get(o..o + 4).context("colour out of range")?.try_into()?);
                (f.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
            } else {
                *bin.get(o).context("colour out of range")?
            };
        }
        out.push(c);
    }
    Ok(out)
}

fn pad4(v: &mut Vec<u8>, byte: u8) {
    while !v.len().is_multiple_of(4) {
        v.push(byte);
    }
}

/// One merged primitive as a glb (same attribute layout as the pool glbs).
fn write_glb(a: &Acc, material: &str, name: &str) -> Vec<u8> {
    let mut bin = vec![];
    let mut views = vec![];
    let mut add_view = |bin: &mut Vec<u8>, data: Vec<u8>, target: u32, stride: Option<usize>| -> usize {
        pad4(bin, 0);
        let off = bin.len();
        let len = data.len();
        bin.extend_from_slice(&data);
        let mut v = json!({"buffer": 0, "byteOffset": off, "byteLength": len, "target": target});
        if let Some(s) = stride {
            v["byteStride"] = json!(s);
        }
        views.push(v);
        views.len() - 1
    };
    let f = |vals: &mut dyn Iterator<Item = f32>| -> Vec<u8> { vals.flat_map(f32::to_le_bytes).collect() };
    let (mut mn, mut mx) = ([f32::MAX; 3], [f32::MIN; 3]);
    for p in &a.pos {
        for k in 0..3 {
            mn[k] = mn[k].min(p[k]);
            mx[k] = mx[k].max(p[k]);
        }
    }
    let n = a.pos.len();
    let v_pos = add_view(&mut bin, f(&mut a.pos.iter().flatten().copied()), 34962, Some(12));
    let v_nrm = add_view(&mut bin, f(&mut a.nrm.iter().flatten().copied()), 34962, Some(12));
    // mikktspace on the merged geometry itself: exactly what the client would compute on load
    // (transforming each part's tangents can't match it bit for bit: scale, mirroring, welding).
    let mikk = super::glb::mikk_tangents(&a.idx, &a.pos, &a.nrm, &a.uv0);
    let tan = mikk.as_ref().unwrap_or(&a.tan);
    let v_tan = add_view(&mut bin, f(&mut tan.iter().flatten().copied()), 34962, Some(16));
    let v_uv0 = add_view(&mut bin, f(&mut a.uv0.iter().flatten().copied()), 34962, Some(8));
    let v_uv1 = (!a.uv1.is_empty()).then(|| add_view(&mut bin, f(&mut a.uv1.iter().flatten().copied()), 34962, Some(8)));
    let v_col = (!a.col.is_empty() && a.col.len() == n).then(|| add_view(&mut bin, a.col.iter().flatten().copied().collect(), 34962, Some(4)));
    let v_idx = add_view(&mut bin, a.idx.iter().flat_map(|i| i.to_le_bytes()).collect(), 34963, None);
    let mut accessors = vec![
        json!({"bufferView": v_pos, "componentType": 5126, "count": n, "type": "VEC3", "min": mn, "max": mx}),
        json!({"bufferView": v_nrm, "componentType": 5126, "count": n, "type": "VEC3"}),
        json!({"bufferView": v_tan, "componentType": 5126, "count": n, "type": "VEC4"}),
        json!({"bufferView": v_uv0, "componentType": 5126, "count": n, "type": "VEC2"}),
    ];
    let mut attrs = json!({"POSITION": 0, "NORMAL": 1, "TANGENT": 2, "TEXCOORD_0": 3});
    if let Some(v) = v_uv1 {
        accessors.push(json!({"bufferView": v, "componentType": 5126, "count": n, "type": "VEC2"}));
        attrs["TEXCOORD_1"] = json!(accessors.len() - 1);
    }
    if let Some(v) = v_col {
        accessors.push(json!({"bufferView": v, "componentType": 5121, "normalized": true, "count": n, "type": "VEC4"}));
        attrs["COLOR_0"] = json!(accessors.len() - 1);
    }
    accessors.push(json!({"bufferView": v_idx, "componentType": 5125, "count": a.idx.len(), "type": "SCALAR"}));
    let ia = accessors.len() - 1;
    pad4(&mut bin, 0);
    let mut prim = json!({"attributes": attrs, "indices": ia, "material": 0, "mode": 4});
    if mikk.is_some() {
        prim["extras"] = json!({ super::glb::TANGENTS_KEY: super::glb::TANGENTS_MIKK });
    }
    let doc = json!({
        "asset": {"version": "2.0", "generator": "openhl hlassets merge"},
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": [{"name": name, "mesh": 0}],
        "meshes": [{"name": name, "primitives": [prim]}],
        "materials": [{"name": material, "pbrMetallicRoughness": {"baseColorFactor": [1.0, 1.0, 1.0, 1.0]}}],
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

/// Quaternion rotation (x, y, z, w).
fn qrot(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let (x, y, z, w) = (q[0], q[1], q[2], q[3]);
    let tx = 2.0 * (y * v[2] - z * v[1]);
    let ty = 2.0 * (z * v[0] - x * v[2]);
    let tz = 2.0 * (x * v[1] - y * v[0]);
    [v[0] + w * tx + (y * tz - z * ty), v[1] + w * ty + (z * tx - x * tz), v[2] + w * tz + (x * ty - y * tx)]
}

fn norm(v: [f32; 3], fallback: [f32; 3]) -> [f32; 3] {
    let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if l > 1e-12 && l.is_finite() { [v[0] / l, v[1] / l, v[2] / l] } else { fallback }
}

/// Appends `p` placed by the level.json transform `tf` (glTF t, q, s) into `a`, relative to `origin`.
/// Same math as the client's mesh placement: mirrored transforms flip the winding and the
/// tangent handedness, normals use the inverse transpose.
fn bake(a: &mut Acc, p: &Prim, tf: &[f32], origin: [f32; 3]) {
    let t = [tf[0], tf[1], tf[2]];
    let ql = (tf[3] * tf[3] + tf[4] * tf[4] + tf[5] * tf[5] + tf[6] * tf[6]).sqrt().max(1e-12);
    let q = [tf[3] / ql, tf[4] / ql, tf[5] / ql, tf[6] / ql];
    let s = [tf[7], tf[8], tf[9]];
    let det = s[0] * s[1] * s[2];
    let inv = |c: f32| if c.abs() > 1e-12 { 1.0 / c } else { 1e12 };
    let base = a.pos.len() as u32;
    // Vertex colours: UE's white for parts (or earlier parts) without any.
    if !p.col.is_empty() && a.col.len() < a.pos.len() {
        a.col.resize(a.pos.len(), [255; 4]);
    }
    if !a.col.is_empty() || !p.col.is_empty() {
        a.col.extend((0..p.pos.len()).map(|i| p.col.get(i).copied().unwrap_or([255; 4])));
    }
    for (i, v) in p.pos.iter().enumerate() {
        let w = qrot(q, [v[0] * s[0], v[1] * s[1], v[2] * s[2]]);
        a.pos.push([w[0] + t[0] - origin[0], w[1] + t[1] - origin[1], w[2] + t[2] - origin[2]]);
        let n = p.nrm.get(i).copied().unwrap_or([0.0, 1.0, 0.0]);
        a.nrm.push(norm(qrot(q, [n[0] * inv(s[0]), n[1] * inv(s[1]), n[2] * inv(s[2])]), [0.0, 1.0, 0.0]));
        let tg = p.tan.get(i).copied().unwrap_or([1.0, 0.0, 0.0, 1.0]);
        let tv = norm(qrot(q, [tg[0] * s[0], tg[1] * s[1], tg[2] * s[2]]), [1.0, 0.0, 0.0]);
        a.tan.push([tv[0], tv[1], tv[2], if det < 0.0 { -tg[3] } else { tg[3] }]);
        a.uv0.push(p.uv0.get(i).copied().unwrap_or([0.0, 0.0]));
        if !p.uv1.is_empty() {
            a.uv1.push(p.uv1.get(i).copied().unwrap_or([0.0, 0.0]));
        }
    }
    for tri in p.idx.as_chunks::<3>().0 {
        if det < 0.0 {
            a.idx.extend([base + tri[0], base + tri[2], base + tri[1]]);
        } else {
            a.idx.extend([base + tri[0], base + tri[1], base + tri[2]]);
        }
    }
    a.instances += 1;
}

/// Can parts drawn with this material be baked (see the module docs)? Reads the pool's
/// material JSON (hlmaterial's own source of truth).
fn material_ok(mat_dir: &Path, name: &str) -> bool {
    let Some(j) = std::fs::read(mat_dir.join(format!("{name}.json"))).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else {
        return false;
    };
    let Some(chain) = j["chain"].as_array() else { return false };
    let names: Vec<&str> = chain.iter().filter_map(|c| c["name"].as_str()).collect();
    if names.iter().any(|n| DENY_PREFIXES.iter().any(|p| n.starts_with(p))) {
        return false;
    }
    let blend = chain.iter().find_map(|c| c.get("overrides").and_then(|o| o.get("BlendMode")).or_else(|| c.get("BlendMode")).and_then(Value::as_str));
    if matches!(blend, Some("BLEND_Translucent" | "BLEND_Additive" | "BLEND_Modulate")) {
        return false;
    }
    // Wind sway keyed on the mesh pivot (grass) or a per-instance seed (cloth) would change.
    let mut one = BTreeMap::new();
    one.insert(name.to_owned(), ());
    let wind = super::objects::scan_wind(mat_dir, &one);
    !matches!(wind[name]["kind"].as_str(), Some("grass" | "cloth"))
}

fn load_mesh(root: &Path, key: &str, ensure: &dyn Fn(&str) -> Result<()>) -> Result<MeshData> {
    let side: Value = serde_json::from_slice(&std::fs::read(root.join("meshes").join(format!("{key}.json")))?)?;
    let lods = side["lods"].as_array().map_or(1, |l| l.len().max(1));
    let slots: Vec<String> = side["material_slots"].as_array().into_iter().flatten().map(|s| s.as_str().unwrap_or("").to_owned()).collect();
    let radius = (|| {
        let b = &side["bounds"];
        let v = |k: &str| -> Option<[f32; 3]> {
            let a = b[k].as_array()?;
            Some([a.first()?.as_f64()? as f32, a.get(1)?.as_f64()? as f32, a.get(2)?.as_f64()? as f32])
        };
        let (lo, hi) = (v("min")?, v("max")?);
        Some(((hi[0] - lo[0]).powi(2) + (hi[1] - lo[1]).powi(2) + (hi[2] - lo[2]).powi(2)).sqrt() * 0.5)
    })()
    .unwrap_or(0.0);
    if lods > 1 {
        return Ok(MeshData { prims: vec![], slots, radius, lods, verts: 0 });
    }
    let glb = root.join("meshes").join(format!("{key}.glb"));
    if !glb.is_file() {
        ensure(key)?;
    }
    let prims = read_glb(&std::fs::read(&glb)?)?;
    let verts = prims.iter().map(|p| p.pos.len()).sum();
    Ok(MeshData { prims, slots, radius, lods, verts })
}

/// Merges `lj` (a tier's level.json, as [`super::level_json`] wrote it) in place. `root` is the
/// runtime world (pools), `tier_rel` the tier dir relative to it (glb paths in level.json are
/// relative to the world root), `prefix` makes the synthetic mesh keys unique. `claimed` holds
/// the glTF positions the objects layer takes over. `ensure_mesh(key)` regenerates a pool glb
/// the cache evicted. `write(rel_path_in_tier, bytes)` stores a file.
#[allow(clippy::too_many_arguments)]
pub fn apply(
    lj: &mut Value,
    root: &Path,
    tier_rel: &str,
    prefix: &str,
    far: bool,
    claimed: &[[f32; 3]],
    ensure_mesh: &dyn Fn(&str) -> Result<()>,
    mut write: impl FnMut(&str, &[u8]) -> Result<u64>,
) -> Result<MergeReport> {
    let mut rep = MergeReport::default();
    let cell_m = if far { FAR_CELL_M } else { CELL_M };
    let mat_dir = root.join("materials");
    let Some(instances) = lj.get_mut("instances").and_then(Value::as_array_mut) else { return Ok(rep) };
    let mut meshes: HashMap<String, Option<MeshData>> = HashMap::new();
    let mut mat_ok: HashMap<String, bool> = HashMap::new();
    let mut groups: BTreeMap<GroupKey, Vec<Acc>> = BTreeMap::new();
    let claim_cells: HashMap<[i32; 3], Vec<[f32; 3]>> = claimed.iter().fold(HashMap::new(), |mut m, p| {
        m.entry([p[0].floor() as i32, p[1].floor() as i32, p[2].floor() as i32]).or_default().push(*p);
        m
    });
    let is_claimed = |t: [f32; 3]| {
        let c = [t[0].floor() as i32, t[1].floor() as i32, t[2].floor() as i32];
        (-1..=1).any(|dx| {
            (-1..=1).any(|dy| {
                (-1..=1).any(|dz| {
                    claim_cells.get(&[c[0] + dx, c[1] + dy, c[2] + dz]).is_some_and(|v| v.iter().any(|p| (p[0] - t[0]).powi(2) + (p[1] - t[1]).powi(2) + (p[2] - t[2]).powi(2) < CLAIM_EPS_M * CLAIM_EPS_M))
                })
            })
        })
    };
    let mut new_records: Vec<Value> = vec![];
    for rec in instances.iter_mut() {
        let Some(key) = rec["mesh"].as_str().map(str::to_owned) else { continue };
        let ntf = rec["transforms"].as_array().map_or(0, Vec::len);
        if ntf == 0 {
            continue;
        }
        if rec.get("cull").is_some() {
            rep.skipped_cull += ntf;
            continue;
        }
        // Collision-only records (HL's invisible `_COL` meshes): never drawn, so never merged.
        if rec.get("render").and_then(Value::as_bool) == Some(false) {
            continue;
        }
        // Seasonal parts are drawn (and materialled) per the active season.
        if rec.get("seasons_only").is_some() || rec.get("season_materials").is_some() {
            rep.skipped_seasonal += ntf;
            continue;
        }
        let md = meshes.entry(key.clone()).or_insert_with(|| load_mesh(root, &key, ensure_mesh).ok());
        let Some(md) = md.as_ref() else {
            rep.skipped_glb += ntf;
            continue;
        };
        if md.lods > 1 {
            rep.skipped_lods += ntf;
            continue;
        }
        if md.verts == 0 || md.verts > MAX_INSTANCE_VERTS {
            rep.skipped_large += ntf;
            continue;
        }
        // Final material per primitive: the instance's slot override, else the mesh's own
        // (slot = the primitive's material name in the sidecar slots, else its index — the client's rule).
        let overrides: Vec<Option<String>> = rec["materials"].as_array().into_iter().flatten().map(|m| m.as_str().map(str::to_owned)).collect();
        let prim_mats: Vec<String> = md
            .prims
            .iter()
            .enumerate()
            .map(|(pi, p)| {
                let slot = md.slots.iter().position(|s| *s == p.material).unwrap_or(pi);
                overrides.get(slot).cloned().flatten().unwrap_or_else(|| p.material.clone())
            })
            .collect();
        if !prim_mats.iter().all(|m| !m.is_empty() && *mat_ok.entry(m.clone()).or_insert_with(|| material_ok(&mat_dir, m))) {
            rep.skipped_material += ntf;
            continue;
        }
        let foliage = rec["source"].as_str().is_some_and(|s| s.contains("Foliage"));
        let hl_shadow = rec["shadow"].as_bool().unwrap_or(true);
        let tfs: Vec<Vec<f32>> = rec["transforms"].as_array().into_iter().flatten().map(|t| t.as_array().into_iter().flatten().map(|x| x.as_f64().unwrap_or(0.0) as f32).collect()).collect();
        let (mut keep, mut merged) = (vec![], vec![]);
        for tf in tfs {
            if tf.len() < 10 {
                keep.push(tf);
                continue;
            }
            let t = [tf[0], tf[1], tf[2]];
            if is_claimed(t) {
                rep.skipped_claimed += 1;
                keep.push(tf);
                continue;
            }
            let scale = tf[7].abs().max(tf[8].abs()).max(tf[9].abs());
            let shadow = hl_shadow && !(foliage && md.radius * scale < SMALL_FOLIAGE_RADIUS_M);
            let cell = [(t[0] / cell_m).floor() as i32, (t[1] / cell_m).floor() as i32, (t[2] / cell_m).floor() as i32];
            let origin = [(cell[0] as f32 + 0.5) * cell_m, (cell[1] as f32 + 0.5) * cell_m, (cell[2] as f32 + 0.5) * cell_m];
            for (p, mat) in md.prims.iter().zip(&prim_mats) {
                let accs = groups.entry(GroupKey { cell, material: mat.clone(), shadow, uv1: !p.uv1.is_empty() }).or_default();
                if accs.last().is_none_or(|a| a.pos.len() + p.pos.len() > MAX_MESH_VERTS) {
                    accs.push(Acc::default());
                }
                bake(accs.last_mut().expect("pushed"), p, &tf, origin);
            }
            rep.merged_instances += 1;
            merged.push(tf);
        }
        if merged.is_empty() {
            continue;
        }
        // Merged transforms: collision only. The rest stays as it was.
        let mut m = rec.clone();
        m["transforms"] = json!(merged);
        m["render"] = json!(false);
        new_records.push(m);
        rec["transforms"] = json!(keep);
    }
    instances.retain(|r| r["transforms"].as_array().is_some_and(|t| !t.is_empty()));
    instances.extend(new_records);
    // Write the merged meshes and their instance records.
    let mut mesh_entries = vec![];
    let mut n = 0usize;
    for (k, accs) in groups {
        for a in accs.iter().filter(|a| !a.idx.is_empty()) {
            let name = format!("{prefix}_m{n}");
            let file = format!("merged/m{n}.glb");
            let bytes = write_glb(a, &k.material, &name);
            rep.bytes += write(&file, &bytes)?;
            rep.vertices += a.pos.len();
            let origin = [(k.cell[0] as f32 + 0.5) * cell_m, (k.cell[1] as f32 + 0.5) * cell_m, (k.cell[2] as f32 + 0.5) * cell_m];
            let mut r = json!({
                "mesh": name,
                "materials": [],
                "transforms": [[origin[0], origin[1], origin[2], 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0]],
                "collision": false,
                "source": format!("{SOURCE_PREFIX}{} instances", a.instances),
            });
            if !k.shadow {
                r["shadow"] = json!(false);
            }
            mesh_entries.push((name.clone(), json!({"path": "", "glb": format!("{tier_rel}/{file}")}), r));
            n += 1;
        }
    }
    rep.merged_meshes = n;
    if let Some(m) = lj.get_mut("meshes").and_then(Value::as_object_mut) {
        for (name, entry, _) in &mesh_entries {
            m.insert(name.clone(), entry.clone());
        }
    }
    if let Some(i) = lj.get_mut("instances").and_then(Value::as_array_mut) {
        i.extend(mesh_entries.into_iter().map(|e| e.2));
    }
    Ok(rep)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quad() -> Prim {
        Prim {
            material: "M".into(),
            pos: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            nrm: vec![[0.0, 0.0, 1.0]; 3],
            tan: vec![[1.0, 0.0, 0.0, 1.0]; 3],
            uv0: vec![[0.0, 0.0]; 3],
            uv1: vec![],
            col: vec![],
            idx: vec![0, 1, 2],
        }
    }

    #[test]
    fn bake_places_and_mirrors() {
        let mut a = Acc::default();
        // Translate (10, 0, 0), no rotation, mirrored in x.
        bake(&mut a, &quad(), &[10.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, -2.0, 1.0, 1.0], [8.0, 0.0, 0.0]);
        assert_eq!(a.pos[1], [0.0, 0.0, 0.0]); // 10 - 2 - 8
        assert_eq!(a.idx, vec![0, 2, 1]);
        assert_eq!(a.tan[0][3], -1.0);
        assert_eq!(a.tan[0][0], -1.0);
        assert_eq!(a.nrm[0], [0.0, 0.0, 1.0]);
    }

    #[test]
    fn merged_glb_has_flagged_mikk_tangents() {
        let mut a = Acc::default();
        bake(&mut a, &quad(), &[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0], [0.0; 3]);
        let g = write_glb(&a, "M", "m");
        let jlen = u32::from_le_bytes(g[12..16].try_into().unwrap()) as usize;
        let doc: Value = serde_json::from_slice(&g[20..20 + jlen]).unwrap();
        assert_eq!(doc["meshes"][0]["primitives"][0]["extras"][super::super::glb::TANGENTS_KEY], json!(super::super::glb::TANGENTS_MIKK));
        let want = super::super::glb::mikk_tangents(&a.idx, &a.pos, &a.nrm, &a.uv0).unwrap();
        assert_eq!(read_glb(&g).unwrap()[0].tan, want);
    }

    #[test]
    fn glb_round_trip() {
        let mut a = Acc::default();
        bake(&mut a, &quad(), &[0.0, 0.0, 0.0, 0.0, std::f32::consts::FRAC_1_SQRT_2, 0.0, std::f32::consts::FRAC_1_SQRT_2, 1.0, 1.0, 1.0], [0.0; 3]);
        let g = write_glb(&a, "M_Test", "t");
        let p = read_glb(&g).expect("read back");
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].material, "M_Test");
        assert_eq!(p[0].idx, vec![0, 1, 2]);
        // 90° about +Y: +X → −Z.
        assert!((p[0].pos[1][2] + 1.0).abs() < 1e-5 && p[0].pos[1][0].abs() < 1e-5);
        assert!(p[0].col.is_empty());
    }

    #[test]
    fn colours_survive_merges() {
        let mut a = Acc::default();
        let id = [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0];
        // A part without colours, then one with (the first gets white), then one without again.
        bake(&mut a, &quad(), &id, [0.0; 3]);
        let mut q = quad();
        q.col = vec![[10, 20, 30, 40], [50, 60, 70, 80], [90, 100, 110, 120]];
        bake(&mut a, &q, &id, [0.0; 3]);
        bake(&mut a, &quad(), &id, [0.0; 3]);
        assert_eq!(a.col.len(), 9);
        assert_eq!(a.col[0], [255; 4]);
        assert_eq!(a.col[4], [50, 60, 70, 80]);
        assert_eq!(a.col[8], [255; 4]);
        let p = read_glb(&write_glb(&a, "M", "t")).expect("read back");
        assert_eq!(p[0].col, a.col);
    }
}
