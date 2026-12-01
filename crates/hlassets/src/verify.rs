//! Golden comparison of the runtime asset core against hlconv's output on disk
//! (docs/design/runtime-assets.md "Validation").
//!
//! For a world tier (`<world>/regions/<key>/<tier>/level.json`) or an M2 level
//! dir, everything is decoded straight from the game files and compared:
//! - **instances** (matched by `source`): transform count, each transform
//!   (≤ 1 mm, ≤ 0.01°, scale ≤ 1e-4), collision flag, per-slot materials, cull;
//!   lights (matched by `source`);
//! - **meshes**: sidecar (bounds, material slots, LOD indices / screen sizes /
//!   triangle counts, collision shapes) and every LOD glb (vertex count after
//!   SharpGLTF's per-primitive vertex welding, index count, POSITION bounds);
//! - **materials**: chain, texture / scalar / vector / switch parameters;
//! - **textures**: every KTX2 (and `__orm` / `__ao` / `__alpha` variant) level,
//!   byte for byte, plus sidecar fields.
//!
//! Failures are grouped by class with a few examples each.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result};
use rayon::prelude::*;
use serde_json::Value;

use crate::decode::level::{self, Gathered};
use crate::decode::material;
use crate::decode::math::D3;
use crate::decode::staticmesh::{self, MeshLod, StaticMesh};
use crate::decode::texture;
use crate::export::{self, foliage, glb, ktx2, mesh as mesh_export, texture as tex_export};
use crate::provider::Provider;
use crate::zen::ObjRef;

/// Pass/fail tallies for one check kind, with example failures per class.
#[derive(Default, Debug, Clone)]
pub struct Tally {
    pub pass: usize,
    pub fail: usize,
    /// class → (count, examples)
    pub classes: BTreeMap<String, (usize, Vec<String>)>,
}

impl Tally {
    pub(crate) fn ok(&mut self) {
        self.pass += 1;
    }
    pub(crate) fn bad(&mut self, class: impl Into<String>, example: impl Into<String>) {
        self.fail += 1;
        let e = self.classes.entry(class.into()).or_default();
        e.0 += 1;
        if e.1.len() < 4 {
            e.1.push(example.into());
        }
    }
    pub(crate) fn check(&mut self, ok: bool, class: &str, example: impl FnOnce() -> String) {
        if ok { self.ok() } else { self.bad(class, example()) }
    }
    pub fn rate(&self) -> f64 {
        let n = self.pass + self.fail;
        if n == 0 { 1.0 } else { self.pass as f64 / n as f64 }
    }
    fn merge(&mut self, o: Tally) {
        self.pass += o.pass;
        self.fail += o.fail;
        for (k, (n, ex)) in o.classes {
            let e = self.classes.entry(k).or_default();
            e.0 += n;
            for x in ex {
                if e.1.len() < 4 {
                    e.1.push(x);
                }
            }
        }
    }
}

#[derive(Default, Debug, Clone)]
pub struct Report {
    pub label: String,
    /// check kind → tally
    pub tallies: BTreeMap<&'static str, Tally>,
    pub notes: Vec<String>,
    pub timings_ms: BTreeMap<&'static str, f64>,
}

impl Report {
    pub(crate) fn t(&mut self, k: &'static str) -> &mut Tally {
        self.tallies.entry(k).or_default()
    }
    pub fn merge(&mut self, o: Report) {
        for (k, t) in o.tallies {
            self.tallies.entry(k).or_default().merge(t);
        }
        self.notes.extend(o.notes);
        for (k, v) in o.timings_ms {
            *self.timings_ms.entry(k).or_default() += v;
        }
    }
    pub fn overall(&self) -> (usize, usize) {
        self.tallies.values().fold((0, 0), |a, t| (a.0 + t.pass, a.1 + t.fail))
    }
}

impl std::fmt::Display for Report {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(f, "== {} ==", self.label)?;
        for (k, t) in &self.tallies {
            writeln!(f, "  {k:<22} {:>7} pass {:>6} fail  {:>7.3}%", t.pass, t.fail, t.rate() * 100.0)?;
            for (c, (n, ex)) in &t.classes {
                writeln!(f, "      - {c}: {n}")?;
                for e in ex {
                    writeln!(f, "          e.g. {e}")?;
                }
            }
        }
        let (p, x) = self.overall();
        writeln!(f, "  overall {p} pass / {x} fail = {:.3}%", if p + x == 0 { 100.0 } else { p as f64 * 100.0 / (p + x) as f64 })?;
        for (k, v) in &self.timings_ms {
            writeln!(f, "  time {k}: {:.1} s", v / 1000.0)?;
        }
        for n in &self.notes {
            writeln!(f, "  note: {n}")?;
        }
        Ok(())
    }
}

/// What to verify.
pub struct Target {
    pub label: String,
    /// Tier dir holding hlconv's level.json.
    pub tier_dir: PathBuf,
    /// Where `meshes/` and `materials/` live.
    pub asset_dir: PathBuf,
    pub world_mode: bool,
    pub origin: D3,
    pub radius_m: Option<f64>,
    /// M2 `--lod0` export (only LOD0 glbs on disk).
    pub lod0_only: bool,
    pub streamer_hints: HashMap<String, String>,
    pub check_textures: bool,
}

fn read_json(p: &Path) -> Result<Value> {
    serde_json::from_slice(&std::fs::read(p).with_context(|| format!("reading {}", p.display()))?).with_context(|| format!("parsing {}", p.display()))
}

/// Angle between two rotations. Both are normalised first: the files round
/// components to 6 decimals, and acos near 1 would turn that 1e-7 into ~0.05°.
/// Uses atan2 of the difference rotation for accuracy at small angles.
pub(crate) fn quat_angle_deg(a: [f64; 4], b: [f64; 4]) -> f64 {
    let n = |q: [f64; 4]| {
        let l = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt().max(1e-12);
        [q[0] / l, q[1] / l, q[2] / l, q[3] / l]
    };
    let (a, b) = (n(a), n(b));
    let dot = (a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3]).abs();
    // |a - ±b| is the chord; the half-angle sine is sqrt(1 - dot²).
    let s = (1.0 - dot * dot).max(0.0).sqrt();
    2.0 * s.atan2(dot).to_degrees()
}

fn arr_f64(v: &Value) -> Vec<f64> {
    v.as_array().map(|a| a.iter().filter_map(Value::as_f64).collect()).unwrap_or_default()
}

fn close(a: f64, b: f64, tol: f64) -> bool {
    (a - b).abs() <= tol * (1.0 + a.abs().max(b.abs()) * 1e-6)
}

/// Verifies one tier / level against hlconv's files.
pub fn verify_target(p: &Provider, t: &Target) -> Result<Report> {
    let mut rep = Report { label: t.label.clone(), ..Default::default() };
    let lj = read_json(&t.tier_dir.join("level.json"))?;
    let sources: Vec<String> = lj["sources"].as_array().into_iter().flatten().filter_map(Value::as_str).map(|s| s.trim_end_matches(".umap").to_owned()).collect();
    // --- gather
    let t0 = std::time::Instant::now();
    let opts = level::Options { world_mode: t.world_mode, radius_cm: t.radius_m.map(|r| r * 100.0), origin: t.origin, no_placement: false };
    let g = level::gather_tier(p, &sources, opts, t.streamer_hints.clone())?;
    rep.timings_ms.insert("gather", t0.elapsed().as_secs_f64() * 1000.0);
    rep.notes.push(format!("{}: ours skipped {:?}; missing sources {:?}", t.label, g.skipped, g.missing));
    compare_instances(&lj, &g, t, &mut rep);
    compare_lights(&lj, &g, t, &mut rep);

    // --- meshes (as hlconv keyed them)
    let t1 = std::time::Instant::now();
    let mesh_list: Vec<(String, String, String)> = lj["meshes"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| Some((k.clone(), v["path"].as_str()?.to_owned(), v["sidecar"].as_str().unwrap_or("").to_owned())))
        .collect();
    let mesh_reports: Vec<(Report, Vec<String>)> = mesh_list
        .par_iter()
        .map(|(key, path, sidecar)| {
            let mut r = Report::default();
            let mats = compare_mesh(p, key, path, &t.asset_dir.join(sidecar), &t.asset_dir.join("meshes"), t.lod0_only, &mut r);
            (r, mats)
        })
        .collect();
    let mut material_names: HashSet<String> = HashSet::new();
    let mut material_refs: HashMap<String, ObjRef> = HashMap::new();
    for (r, mats) in mesh_reports {
        rep.merge(r);
        material_names.extend(mats);
    }
    rep.timings_ms.insert("meshes", t1.elapsed().as_secs_f64() * 1000.0);
    // Materials referenced: mesh slots + instance overrides, resolved through our own gather.
    for m in g.meshes.values().filter(|m| m.used) {
        for (n, r) in m.slot_names.iter().zip(&m.slot_refs) {
            if !n.is_empty() {
                material_refs.entry(n.clone()).or_insert(*r);
            }
        }
    }
    for i in g.instances.iter().filter(|i| !i.world.is_empty()) {
        for o in i.overrides.iter().flatten() {
            if let Some(n) = p.obj_name(*o) {
                material_refs.entry(n).or_insert(*o);
            }
        }
    }
    for n in &material_names {
        if !material_refs.contains_key(n) {
            rep.t("materials").bad("material not reached by our gather", n.clone());
        }
    }
    // --- materials + textures
    let t2 = std::time::Instant::now();
    let mat_dir = t.asset_dir.join("materials");
    let textures: Mutex<HashMap<String, ObjRef>> = Mutex::new(HashMap::new());
    let mat_reports: Vec<Report> = material_refs
        .par_iter()
        .map(|(name, r)| {
            let mut rr = Report::default();
            compare_material(p, name, *r, &mat_dir, &mut rr, &textures);
            rr
        })
        .collect();
    for r in mat_reports {
        rep.merge(r);
    }
    rep.timings_ms.insert("materials", t2.elapsed().as_secs_f64() * 1000.0);
    if t.check_textures {
        let t3 = std::time::Instant::now();
        let texs: Vec<(String, ObjRef)> = textures.into_inner().unwrap().into_iter().collect();
        let tex_reports: Vec<Report> = texs
            .par_iter()
            .with_max_len(1)
            .map(|(name, r)| {
                let mut rr = Report::default();
                compare_texture(p, name, *r, &mat_dir, &mut rr);
                rr
            })
            .collect();
        for r in tex_reports {
            rep.merge(r);
        }
        rep.timings_ms.insert("textures", t3.elapsed().as_secs_f64() * 1000.0);
    }
    Ok(rep)
}

fn compare_instances(lj: &Value, g: &Gathered, t: &Target, rep: &mut Report) {
    let theirs: Vec<&Value> = lj["instances"].as_array().map(|a| a.iter().collect()).unwrap_or_default();
    let key_of_theirs: HashMap<&str, &str> = lj["meshes"].as_object().into_iter().flatten().filter_map(|(k, v)| Some((k.as_str(), v["path"].as_str()?))).collect();
    let ours: Vec<&level::Instance> = g.instances.iter().filter(|i| !i.world.is_empty() && g.meshes.get(&i.mesh).is_some_and(|m| m.error.is_none())).collect();
    let mut by_source: HashMap<String, Vec<&level::Instance>> = HashMap::new();
    for i in &ours {
        by_source.entry(i.source.clone()).or_default().push(i);
    }
    let mut matched = HashSet::new();
    let (mut max_dt, mut max_da, mut max_ds) = (0f64, 0f64, 0f64);
    for rec in theirs {
        let src = rec["source"].as_str().unwrap_or("");
        let mesh_path = key_of_theirs.get(rec["mesh"].as_str().unwrap_or("")).copied().unwrap_or("");
        let Some(cands) = by_source.get(src) else {
            rep.t("instance_records").bad("missing in ours", format!("{src} ({mesh_path})"));
            continue;
        };
        let Some(ours) = cands.iter().find(|i| g.meshes.get(&i.mesh).is_some_and(|m| m.path.eq_ignore_ascii_case(mesh_path))) else {
            rep.t("instance_records").bad("different mesh", format!("{src}: theirs {mesh_path}"));
            continue;
        };
        matched.insert(ours.source.clone());
        let tt: Vec<Vec<f64>> = rec["transforms"].as_array().into_iter().flatten().map(arr_f64).collect();
        if tt.len() != ours.world.len() {
            rep.t("instance_records").bad("transform count", format!("{src}: theirs {} ours {}", tt.len(), ours.world.len()));
            continue;
        }
        rep.t("instance_records").ok();
        for (a, w) in tt.iter().zip(&ours.world) {
            let b = export::to_gl(w, t.origin);
            if a.len() < 10 {
                rep.t("transforms").bad("malformed", src.to_owned());
                continue;
            }
            let dt = ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt();
            let da = quat_angle_deg([a[3], a[4], a[5], a[6]], [b[3], b[4], b[5], b[6]]);
            let ds = (0..3).map(|k| (a[7 + k] - b[7 + k]).abs() / a[7 + k].abs().max(1e-3)).fold(0f64, f64::max);
            max_dt = max_dt.max(dt);
            max_da = max_da.max(da);
            max_ds = max_ds.max(ds);
            let ok = dt <= 0.001 && da <= 0.01 && ds <= 1e-4;
            rep.t("transforms").check(ok, if dt > 0.001 { "position > 1 mm" } else if da > 0.01 { "rotation > 0.01°" } else { "scale" }, || {
                format!("{src}: dt {dt:.4} m, da {da:.4}°, ds {ds:.2e}; theirs {a:?} ours {b:?}")
            });
        }
        rep.t("instance_flags").check(rec["collision"].as_bool() == Some(ours.collision), "collision flag", || {
            format!("{src}: theirs {:?} ours {}", rec["collision"], ours.collision)
        });
        let tm: Vec<Option<String>> = rec["materials"].as_array().into_iter().flatten().map(|v| v.as_str().map(str::to_owned)).collect();
        rep.t("instance_flags").check(tm == ours.materials, "material overrides", || format!("{src}: theirs {tm:?} ours {:?}", ours.materials));
        if t.world_mode {
            let tc = rec.get("cull").map(|c| (c["start_m"].as_f64().unwrap_or(0.0), c["end_m"].as_f64().unwrap_or(0.0)));
            let oc = (ours.cull_end > 0.0).then_some((ours.cull_start * 0.01, ours.cull_end * 0.01));
            let ok = match (tc, oc) {
                (None, None) => true,
                (Some(a), Some(b)) => close(a.0, b.0, 0.01) && close(a.1, b.1, 0.01),
                _ => false,
            };
            rep.t("instance_flags").check(ok, "cull distance", || format!("{src}: theirs {tc:?} ours {oc:?}"));
        }
    }
    for i in ours {
        if !matched.contains(&i.source) {
            rep.t("instance_records").bad("extra in ours", format!("{} ({})", i.source, g.meshes.get(&i.mesh).map_or("", |m| m.path.as_str())));
        }
    }
    rep.notes.push(format!("{}: max transform error {max_dt:.5} m, {max_da:.5}°, scale {max_ds:.2e}", t.label));
}

fn compare_lights(lj: &Value, g: &Gathered, t: &Target, rep: &mut Report) {
    let theirs: Vec<&Value> = lj["lights"].as_array().map(|a| a.iter().collect()).unwrap_or_default();
    let by_src: HashMap<&str, &level::Light> = g.lights.iter().map(|l| (l.source.as_str(), l)).collect();
    for l in &theirs {
        let src = l["source"].as_str().unwrap_or("");
        let Some(o) = by_src.get(src) else {
            rep.t("lights").bad("missing in ours", src.to_owned());
            continue;
        };
        let a = arr_f64(&l["t"]);
        let b = export::to_gl(&o.world, t.origin);
        let ok = l["type"].as_str() == Some(o.ty)
            && a.len() == 7
            && (0..3).all(|k| (a[k] - b[k]).abs() <= 0.001)
            && quat_angle_deg([a[3], a[4], a[5], a[6]], [b[3], b[4], b[5], b[6]]) <= 0.01
            && close(l["intensity"].as_f64().unwrap_or(-1.0), o.intensity, 1e-3)
            && close(l["radius"].as_f64().unwrap_or(-1.0), o.radius, 1e-3)
            && arr_f64(&l["color"]).iter().zip(o.color).all(|(x, y)| (x - y).abs() < 1e-3)
            && l["shadows"].as_bool() == Some(o.shadows);
        rep.t("lights").check(ok, "light differs", || format!("{src}: theirs {l} ours {o:?}"));
    }
    if g.lights.len() != theirs.len() {
        rep.t("lights").bad("light count", format!("theirs {} ours {}", theirs.len(), g.lights.len()));
    }
}

/// SharpGLTF-style vertex welding count of one section: (unique vertices, indices after dropping degenerate triangles).
fn welded_counts(lod: &MeshLod, first: usize, count: usize) -> (usize, usize) {
    let mut map: HashMap<Vec<u32>, u32> = HashMap::new();
    let mut indices = 0;
    let key = |i: usize| -> Vec<u32> {
        let p = lod.positions[i];
        // Normal = TangentZ.xyz (its w is dropped); tangent = TangentX (w sanitised by SharpGLTF).
        let mut k = vec![(p[0] * 0.01).to_bits(), (p[2] * 0.01).to_bits(), (p[1] * 0.01).to_bits(), lod.packed_z[i] & 0x00FF_FFFF, lod.packed_x[i] & 0x00FF_FFFF];
        for set in &lod.uvs {
            k.push(set[i][0].to_bits());
            k.push(set[i][1].to_bits());
        }
        if let Some(c) = &lod.colors {
            k.push(u32::from_le_bytes(c[i]));
        }
        k
    };
    for t in lod.indices[first..first + count].as_chunks::<3>().0 {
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

/// Returns the material slot names of the mesh (for the material checks).
fn compare_mesh(p: &Provider, key: &str, path: &str, sidecar: &Path, mesh_dir: &Path, lod0_only: bool, rep: &mut Report) -> Vec<String> {
    let mesh: StaticMesh = match staticmesh::decode(p, path) {
        Ok(m) => m,
        Err(e) => {
            rep.t("meshes").bad("decode error", format!("{path}: {e:#}"));
            return vec![];
        }
    };
    let side = match read_json(sidecar) {
        Ok(s) => s,
        Err(e) => {
            rep.t("meshes").bad("hlconv sidecar unreadable", format!("{key}: {e:#}"));
            return vec![];
        }
    };
    let slots = mesh_export::material_slots(&mesh);
    let theirs_slots: Vec<String> = side["material_slots"].as_array().into_iter().flatten().map(|v| v.as_str().unwrap_or("").to_owned()).collect();
    rep.t("mesh_slots").check(slots == theirs_slots, "material slots", || format!("{key}: theirs {theirs_slots:?} ours {slots:?}"));
    // bounds
    let o = D3::from_f32(mesh.origin);
    let e = D3::from_f32(mesh.extent);
    use crate::decode::math::gl;
    let (mn, mx) = (gl::pos(o.sub(e)), gl::pos(o.add(e)));
    let (tmn, tmx) = (arr_f64(&side["bounds"]["min"]), arr_f64(&side["bounds"]["max"]));
    let ok = tmn.len() == 3 && tmx.len() == 3 && [mn.x, mn.y, mn.z].iter().zip(&tmn).chain([mx.x, mx.y, mx.z].iter().zip(&tmx)).all(|(a, b)| (a - b).abs() <= 1e-4);
    rep.t("mesh_bounds").check(ok, "render bounds", || format!("{key}: theirs {tmn:?}..{tmx:?} ours {:?}..{:?}", mn, mx));
    // collision
    let mut cs = mesh_export::CollisionStats::default();
    let (shapes, trimesh, _) = mesh_export::collision(p, &mesh, &mut cs);
    let tshapes = side["collision"]["shapes"].as_array().cloned().unwrap_or_default();
    let shapes_ok = side["collision"]["use_trimesh"].as_bool() == Some(trimesh)
        && tshapes.len() == shapes.len()
        && tshapes.iter().zip(&shapes).all(|(a, b)| json_close(a, b, 2e-3));
    rep.t("mesh_collision").check(shapes_ok, "collision shapes", || format!("{key}: theirs {} shapes trimesh {:?}, ours {} trimesh {trimesh}", tshapes.len(), side["collision"]["use_trimesh"], shapes.len()));
    // LODs
    let with_data: Vec<&MeshLod> = mesh.lods.iter().filter(|l| !l.positions.is_empty() && !l.indices.is_empty()).collect();
    for (idx, sk) in &mesh.skipped_lods {
        rep.t("mesh_lods").bad("LOD not decoded", format!("{key} LOD{idx}: {sk}"));
    }
    let tlods: Vec<Value> = side["lods"].as_array().cloned().unwrap_or_default();
    let world_style = tlods.first().is_some_and(Value::is_object);
    let want: Vec<&MeshLod> = if lod0_only { with_data.iter().take(1).copied().collect() } else { with_data.clone() };
    if world_style {
        rep.t("mesh_lods").check(tlods.len() == with_data.len(), "LOD count", || format!("{key}: theirs {} ours {}", tlods.len(), with_data.len()));
        for (tl, l) in tlods.iter().zip(&with_data) {
            let ss = mesh.screen_sizes.get(l.index as usize).copied().unwrap_or(0.0) as f64;
            let ok = tl["index"].as_u64() == Some(l.index as u64) && close(tl["screen_size"].as_f64().unwrap_or(-1.0), ss, 1e-4) && tl["tris"].as_u64() == Some(l.triangles() as u64);
            rep.t("mesh_lods").check(ok, "LOD index/screen size/tris", || {
                format!("{key}: theirs {tl} ours index {} ss {ss} tris {}", l.index, l.triangles())
            });
        }
    }
    // glbs
    for (i, l) in want.iter().enumerate() {
        let file = if i == 0 { mesh_dir.join(format!("{key}.glb")) } else { mesh_dir.join(format!("{key}_LOD{}.glb", l.index)) };
        let Ok(bytes) = std::fs::read(&file) else {
            rep.t("mesh_glb").bad("hlconv glb missing", file.display().to_string());
            continue;
        };
        let Ok(s) = glb::summarize(&bytes) else {
            rep.t("mesh_glb").bad("hlconv glb unreadable", file.display().to_string());
            continue;
        };
        // Per section, SharpGLTF welds identical vertices and drops degenerate triangles.
        let (mut v, mut n) = (0, 0);
        let mut ours_prims = 0;
        for sec in &l.sections {
            if sec.num_triangles == 0 {
                continue;
            }
            let (a, b) = welded_counts(l, sec.first_index as usize, sec.num_triangles as usize * 3);
            if b > 0 {
                ours_prims += 1;
            }
            v += a;
            n += b;
        }
        let our_bounds = {
            let (mut lo, mut hi) = ([f64::MAX; 3], [f64::MIN; 3]);
            for sec in &l.sections {
                for &ix in &l.indices[sec.first_index as usize..(sec.first_index + sec.num_triangles * 3) as usize] {
                    let q = l.positions[ix as usize];
                    let g = [(q[0] * 0.01) as f64, (q[2] * 0.01) as f64, (q[1] * 0.01) as f64];
                    for k in 0..3 {
                        lo[k] = lo[k].min(g[k]);
                        hi[k] = hi[k].max(g[k]);
                    }
                }
            }
            (lo, hi)
        };
        rep.t("mesh_glb_indices").check(s.indices() == n, "index count", || format!("{} LOD{}: theirs {} ours {n}", key, l.index, s.indices()));
        rep.t("mesh_glb_vertices").check(s.vertices() == v, "welded vertex count", || {
            format!("{} LOD{}: theirs {} ours {v} ({} prims theirs, {ours_prims} ours, raw {})", key, l.index, s.vertices(), s.primitives.len(), l.positions.len())
        });
        let bok = s.bounds().is_some_and(|(a, b)| (0..3).all(|k| (a[k] - our_bounds.0[k]).abs() <= 1e-5 && (b[k] - our_bounds.1[k]).abs() <= 1e-5));
        rep.t("mesh_glb_bounds").check(bok, "POSITION bounds", || format!("{} LOD{}: theirs {:?} ours {:?}", key, l.index, s.bounds(), our_bounds));
        // Our own glb must round-trip the same counts / bounds as the decode.
        let mine = glb::summarize(&glb::write_lod(&mesh, l, key)).unwrap_or_default();
        let mine_ok = mine.indices() == l.sections.iter().map(|s| s.num_triangles as usize * 3).sum::<usize>();
        rep.t("mesh_glb_ours").check(mine_ok, "our glb", || format!("{key} LOD{}", l.index));
    }
    rep.t("meshes").ok();
    slots.into_iter().filter(|s| !s.is_empty()).collect()
}

fn json_close(a: &Value, b: &Value, tol: f64) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => (x.as_f64().unwrap_or(0.0) - y.as_f64().unwrap_or(0.0)).abs() <= tol,
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(a, b)| json_close(a, b, tol)),
        (Value::Object(x), Value::Object(y)) => x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| json_close(v, w, tol))),
        _ => a == b,
    }
}

fn compare_material(p: &Provider, name: &str, r: ObjRef, mat_dir: &Path, rep: &mut Report, textures: &Mutex<HashMap<String, ObjRef>>) {
    let theirs = match read_json(&mat_dir.join(format!("{name}.json"))) {
        Ok(v) => v,
        Err(_) => {
            rep.t("materials").bad("hlconv material json missing", name.to_owned());
            return;
        }
    };
    let m = match material::decode(p, r) {
        Ok(m) => m,
        Err(e) => {
            rep.t("materials").bad("decode error", format!("{name}: {e:#}"));
            return;
        }
    };
    // Name collisions: hlconv writes one file per object name; compare only when it's the same asset.
    if !theirs["path"].as_str().unwrap_or("").eq_ignore_ascii_case(&m.path) {
        rep.t("materials").ok();
        rep.notes.push(format!("material name collision {name}: file is {} , ours {}", theirs["path"], m.path));
        return;
    }
    let ours = export::material_json(&m);
    let chain_names = |v: &Value| v["chain"].as_array().into_iter().flatten().map(|c| (c["name"].clone(), c["parent"].clone())).collect::<Vec<_>>();
    rep.t("material_chain").check(chain_names(&theirs) == chain_names(&ours), "chain", || format!("{name}: theirs {:?} ours {:?}", chain_names(&theirs), chain_names(&ours)));
    let base_render = |v: &Value| {
        v["chain"].as_array().and_then(|c| c.last()).map(|b| {
            ["BlendMode", "ShadingModel", "TwoSided", "MaterialDomain"].iter().map(|k| b[*k].as_str().map(str::to_owned)).collect::<Vec<_>>()
        })
    };
    rep.t("material_chain").check(base_render(&theirs) == base_render(&ours), "base render state", || format!("{name}: theirs {:?} ours {:?}", base_render(&theirs), base_render(&ours)));
    for kind in ["textures", "scalars", "vectors", "static_switches"] {
        let a = &theirs[kind];
        let b = &ours[kind];
        let ok = match kind {
            "textures" => a == b,
            _ => json_close(a, b, 1e-4),
        };
        rep.t("material_params").check(ok, kind, || {
            let (ao, bo) = (a.as_object().cloned().unwrap_or_default(), b.as_object().cloned().unwrap_or_default());
            let mut d = vec![];
            for (k, v) in &ao {
                match bo.get(k) {
                    None => d.push(format!("only theirs {k}={v}")),
                    Some(w) if !json_close(v, w, 1e-4) => d.push(format!("{k}: theirs {v} ours {w}")),
                    _ => {}
                }
            }
            for (k, v) in &bo {
                if !ao.contains_key(k) {
                    d.push(format!("only ours {k}={v}"));
                }
            }
            format!("{name}: {}", d.join("; "))
        });
    }
    let names: Vec<(String, ObjRef)> = m.texture_refs.iter().filter_map(|tr| Some((p.obj_name(*tr)?, *tr))).collect();
    // Per-material bakes (imposter cards): compare with hlconv's `<material>__<kind>.ktx2`.
    if export::bake::is_imposter(&m) {
        let load = |n: &str| -> Option<texture::Texture> {
            let (_, r) = names.iter().find(|(k, _)| k.eq_ignore_ascii_case(n))?;
            texture::decode_object(p, &crate::zen::Object::load_ref(p, *r).ok()?).ok()
        };
        match export::bake::run(&m, &load) {
            Ok(files) if files.is_empty() => rep.t("material_bakes").bad("bake produced nothing", name.to_owned()),
            Ok(files) => {
                for (f, bytes) in files.iter().filter(|(f, _)| f.ends_with(".ktx2")) {
                    match std::fs::read(mat_dir.join(f)) {
                        Ok(theirs) => {
                            let same = &theirs == bytes;
                            let detail = || match (ktx2::read_info(&theirs), ktx2::read_info(bytes)) {
                                (Ok(a), Ok(b)) => {
                                    let lv: Vec<usize> = a.levels.iter().zip(&b.levels).enumerate().filter(|(_, ((ao, al), (bo, bl)))| theirs[*ao..ao + al] != bytes[*bo..bo + bl]).map(|(i, _)| i).collect();
                                    format!("{f}: differing levels {lv:?} of {}", a.levels.len())
                                }
                                _ => format!("{f}: unreadable"),
                            };
                            rep.t("material_bakes").check(same, "imposter bytes differ", detail);
                        }
                        Err(_) => rep.t("material_bakes").bad("hlconv bake missing (not rebaked yet?)", f.clone()),
                    }
                }
            }
            Err(e) => rep.t("material_bakes").bad("bake error", format!("{name}: {e:#}")),
        }
    }
    // Foliage season tint (per-material sidecar, and the per-texel bake for mixed leaf/bark
    // sheets): compare with hlconv's `<material>__foliage.json` / `__season.ktx2`.
    if foliage::is_foliage(&m)
        && let Ok(theirs) = read_json(&mat_dir.join(format!("{name}__foliage.json")))
    {
        let load = |n: &str| -> Option<texture::Texture> {
            let (_, r) = names.iter().find(|(k, _)| k.eq_ignore_ascii_case(n))?;
            texture::decode_object(p, &crate::zen::Object::load_ref(p, *r).ok()?).ok()
        };
        match foliage::atlas(p) {
            Ok(atlas) => match foliage::run(&m, &atlas, foliage::DEFAULT_SEASON, &load) {
                Ok(files) if files.is_empty() => rep.t("material_foliage").bad("foliage produced nothing", name.to_owned()),
                Ok(files) => {
                    let ours = files
                        .iter()
                        .find(|(f, _)| f.ends_with("__foliage.json"))
                        .and_then(|(_, b)| serde_json::from_slice::<Value>(b).ok())
                        .unwrap_or(Value::Null);
                    rep.t("material_foliage").check(json_close(&theirs, &ours, 1e-3), "foliage sidecar", || format!("{name}: theirs {theirs} ours {ours}"));
                    for (f, bytes) in files.iter().filter(|(f, _)| f.ends_with(".ktx2")) {
                        match std::fs::read(mat_dir.join(f)) {
                            Ok(theirs_bytes) => rep.t("material_foliage").check(&theirs_bytes == bytes, "season bake bytes differ", || f.clone()),
                            Err(_) => rep.t("material_foliage").bad("hlconv season bake missing (not rebaked yet?)", f.clone()),
                        }
                    }
                }
                Err(e) => rep.t("material_foliage").bad("foliage error", format!("{name}: {e:#}")),
            },
            Err(e) => rep.t("material_foliage").bad("atlas load error", format!("{name}: {e:#}")),
        }
    }
    let mut tx = textures.lock().unwrap();
    for (n, tr) in names {
        tx.entry(n).or_insert(tr);
    }
}

fn compare_texture(p: &Provider, name: &str, r: ObjRef, mat_dir: &Path, rep: &mut Report) {
    let side_path = mat_dir.join(format!("{name}.json"));
    let Ok(side) = read_json(&side_path) else {
        rep.t("textures").bad("hlconv texture sidecar missing", name.to_owned());
        return;
    };
    let o = match crate::zen::Object::load_ref(p, r) {
        Ok(o) => o,
        Err(e) => {
            rep.t("textures").bad("load error", format!("{name}: {e:#}"));
            return;
        }
    };
    if !side["path"].as_str().unwrap_or("").eq_ignore_ascii_case(&o.header.path) {
        rep.notes.push(format!("texture name collision {name}"));
        return;
    }
    let t = match texture::decode_object(p, &o) {
        Ok(t) => t,
        Err(e) => {
            rep.t("textures").bad("decode error", format!("{name}: {e:#}"));
            return;
        }
    };
    let out = match tex_export::export(&t) {
        Ok(x) => x,
        Err(e) => {
            rep.t("textures").bad(format!("export error ({})", t.pixel_format), format!("{name}: {e:#}"));
            return;
        }
    };
    let fields = ["width", "height", "pixel_format", "srgb", "gpu_format", "mips", "passthrough", "compression_settings", "is_normal_map"];
    let bad: Vec<&str> = fields.iter().copied().filter(|k| side[*k] != out.sidecar[*k]).collect();
    rep.t("texture_sidecar").check(bad.is_empty(), "sidecar fields", || {
        format!("{name}: {}", bad.iter().map(|k| format!("{k}: theirs {} ours {}", side[*k], out.sidecar[*k])).collect::<Vec<_>>().join(", "))
    });
    for (file, bytes) in &out.files {
        let Ok(theirs) = std::fs::read(mat_dir.join(file)) else {
            rep.t("texture_mips").bad("hlconv file missing", file.clone());
            continue;
        };
        let (Ok(a), Ok(b)) = (ktx2::read_info(&theirs), ktx2::read_info(bytes)) else {
            rep.t("texture_mips").bad("ktx2 unreadable", file.clone());
            continue;
        };
        let kind = if file.contains("__") { "texture_variant_mips" } else { "texture_mips" };
        // hlconv sometimes could not read the top mips (optional bulk data) and started lower:
        // compare the levels both have.
        if a.format == b.format && a.levels.len() < b.levels.len() && let Some(k) = (1..b.levels.len()).find(|k| (b.width >> k).max(1) == a.width && (b.height >> k).max(1) == a.height) {
            let shared_ok = a.levels.iter().zip(&b.levels[k..]).all(|((ao, al), (bo, bl))| theirs[*ao..ao + al] == bytes[*bo..bo + bl]);
            rep.t("texture_mips_hlconv_partial").check(shared_ok, "shared levels differ", || file.clone());
            if shared_ok {
                rep.notes.push(format!("{file}: hlconv has only {}x{} ({} levels); ours has the full {}x{} chain, shared levels identical", a.width, a.height, a.levels.len(), b.width, b.height));
            }
            continue;
        }
        if a.levels.len() != b.levels.len() || a.format != b.format || (a.width, a.height) != (b.width, b.height) {
            rep.t(kind).bad("format/size/level count", format!("{file}: theirs fmt {} {}x{} {} levels, ours fmt {} {}x{} {}", a.format, a.width, a.height, a.levels.len(), b.format, b.width, b.height, b.levels.len()));
            continue;
        }
        let lossless = !file.contains("__") || out.sidecar["variants"].as_object().is_some_and(|v| v.values().any(|x| x["file"].as_str() == Some(file) && x["lossless"].as_bool() == Some(true)));
        for (i, ((ao, al), (bo, bl))) in a.levels.iter().zip(&b.levels).enumerate() {
            let same = theirs[*ao..ao + al] == bytes[*bo..bo + bl];
            let class = if lossless { "level bytes differ" } else { "level bytes differ (re-encoded variant)" };
            rep.t(kind).check(same, class, || format!("{file} level {i} ({} B)", al));
        }
        if &theirs == bytes {
            rep.t("texture_files_identical").ok();
        } else {
            rep.t("texture_files_identical").bad(if lossless { "file bytes differ" } else { "file bytes differ (re-encoded)" }, file.clone());
        }
    }
    for e in out.variant_errors {
        rep.t("textures").bad("variant error", format!("{name}: {e}"));
    }
    rep.t("textures").ok();
}

/// Verifies every region tier matching `filter` in hlconv's world dir
/// (`*` globs; `kind:<kind>` matches a kind).
pub fn verify_world(p: &Provider, world_dir: &Path, filter: &[String], check_textures: bool, hints: &HashMap<String, String>) -> Result<Vec<Report>> {
    let w = read_json(&world_dir.join("world.json"))?;
    let origin = arr_f64(&w["origin_ue_cm"]);
    let origin = D3::new(origin[0], origin[1], origin[2]);
    let mut out = vec![];
    for r in w["regions"].as_array().into_iter().flatten() {
        let key = r["key"].as_str().unwrap_or("");
        let kind = r["kind"].as_str().unwrap_or("");
        if !filter.is_empty() && !filter.iter().any(|f| matches_filter(f, key, kind)) {
            continue;
        }
        for (tier, rel) in r["tiers"].as_object().into_iter().flatten() {
            let Some(rel) = rel.as_str() else { continue };
            let tier_dir = world_dir.join(rel);
            if !tier_dir.join("level.json").is_file() {
                continue;
            }
            let t = Target {
                label: format!("{key}/{tier}"),
                tier_dir,
                asset_dir: world_dir.to_path_buf(),
                world_mode: true,
                origin,
                radius_m: None,
                lod0_only: false,
                streamer_hints: hints.clone(),
                check_textures,
            };
            out.push(verify_target(p, &t)?);
        }
    }
    Ok(out)
}

fn matches_filter(f: &str, key: &str, kind: &str) -> bool {
    if let Some(k) = f.strip_prefix("kind:") {
        return k.eq_ignore_ascii_case(kind);
    }
    glob(&f.to_ascii_lowercase(), &key.to_ascii_lowercase())
}

fn glob(p: &str, s: &str) -> bool {
    match p.split_once('*') {
        None => p == s,
        Some((a, rest)) => s.starts_with(a) && (0..=s.len() - a.len()).any(|i| glob(rest, &s[a.len() + i..])),
    }
}

/// Verifies an M2 level dir (hlconv `level`, e.g. the courtyard: radius cull, LOD0 only).
pub fn verify_level(p: &Provider, level_dir: &Path, check_textures: bool) -> Result<Report> {
    let lj = read_json(&level_dir.join("level.json"))?;
    let rep = read_json(&level_dir.join("export_report.json")).ok();
    let o = arr_f64(&lj["origin_ue_cm"]);
    let radius = rep.as_ref().and_then(|r| r["radius_m"].as_f64());
    let t = Target {
        label: format!("level {}", level_dir.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()),
        tier_dir: level_dir.to_path_buf(),
        asset_dir: level_dir.to_path_buf(),
        world_mode: false,
        origin: D3::new(o[0], o[1], o[2]),
        radius_m: radius,
        lod0_only: true,
        streamer_hints: HashMap::new(),
        check_textures,
    };
    verify_target(p, &t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globbing() {
        assert!(glob("hw_*", "hw_clocktowercourtyard"));
        assert!(glob("*court*", "hw_clocktowercourtyard"));
        assert!(!glob("ol_*", "hw_x"));
        assert!(matches_filter("kind:overland_tile", "ol_co_aa", "overland_tile"));
    }

    #[test]
    fn quat_angles() {
        assert!(quat_angle_deg([0.0, 0.0, 0.0, 1.0], [0.0, 0.0, 0.0, -1.0]) < 1e-9);
        let h = (std::f64::consts::PI / 360.0).sin();
        assert!((quat_angle_deg([0.0, 0.0, 0.0, 1.0], [0.0, h, 0.0, (1.0 - h * h).sqrt()]) - 1.0).abs() < 1e-6);
    }
}
