//! Water layer (docs/design/M2.5-water-format.md), a port of hlconv's `WaterExport`:
//! HL's "Flow" lakes (`BP_WaterVolume_C` + `WaterTileMeshComponent`) and swim volumes
//! → `water.json` + one RGBA8 data texture per lake (sqrt depth, signed coast distance,
//! flow) + the detail normal texture (pass-through KTX2).

use anyhow::{Context, Result};
use serde_json::{Map, Value as J, json};

use super::ktx2::{self, VkFormat};
use super::texture as tex_export;
use crate::decode::bcn::{self, Rgba};
use crate::decode::level::{Gatherer, Options};
use crate::decode::math::{D3, Xf, gl};
use crate::decode::texture;
use crate::props::{Properties, Value};
use crate::provider::Provider;
use crate::zen::{ObjRef, Object};

const DEPTH_SCALE_M: f64 = 32.0;
const COAST_RANGE_M: f64 = 64.0;

/// A file the layer needs in the texture pool.
pub struct PoolFile {
    pub name: String,
    pub bytes: Vec<u8>,
}

pub struct Water {
    pub json: J,
    pub files: Vec<PoolFile>,
    pub bodies: usize,
    pub swim_volumes: usize,
}

fn f(p: &Properties, name: &str) -> Option<f64> {
    Some(match p.get(name)? {
        Value::Float(x) => sh(*x),
        Value::Double(x) => *x,
        Value::Int(i) => *i as f64,
        _ => return None,
    })
}

/// X/Y of a Vector / Vector2D / struct value.
fn xy(v: Option<&Value>) -> Option<(f64, f64)> {
    Some(match v? {
        Value::Vector(a) => (sh(a[0]), sh(a[1])),
        Value::Vector2D(a) => (sh(a[0]), sh(a[1])),
        Value::Vector4(a) => (sh(a[0]), sh(a[1])),
        Value::Struct { props, .. } => (f(props, "X")?, f(props, "Y")?),
        _ => return None,
    })
}

fn v4(v: Option<&Value>) -> Option<[f64; 4]> {
    Some(match v? {
        Value::Vector4(a) => a.map(sh),
        Value::LinearColor(a) => a.map(sh),
        Value::Struct { props, .. } => [f(props, "X")?, f(props, "Y")?, f(props, "Z")?, f(props, "W")?],
        _ => return None,
    })
}

/// f32 → f64 through its shortest decimal form (as CUE4Parse's JSON, which hlconv reads).
fn sh(x: f32) -> f64 {
    format!("{x}").parse().unwrap_or(x as f64)
}

/// `lake` / `pond` / `swamp` / `ocean`, from the body's `LakeParametersPreset` name
/// (`DA_DefaultLakeLargeHogwarts`, `DA_DefaultPond`, `DA_DefaultSwamp_01/02`,
/// `DA_CoastalOceanDefault_01`, `DA_SancCoastalOceanDefault`, `DA_IntroOceanStormLargeWaves`;
/// docs/research/world-rendering.md §5). Unknown/missing preset defaults to `lake`.
fn kind_of(preset: Option<&str>) -> &'static str {
    let p = preset.unwrap_or_default().to_ascii_lowercase();
    if p.contains("ocean") {
        "ocean"
    } else if p.contains("swamp") {
        "swamp"
    } else if p.contains("pond") {
        "pond"
    } else {
        "lake"
    }
}

fn sanitize(s: &str) -> String {
    s.chars().map(|c| if c.is_alphanumeric() || c == '_' { c } else { '_' }).collect()
}

fn r(v: f64, d: i32) -> f64 {
    gl::r(v, d)
}

#[derive(Default)]
struct Params {
    chain: Vec<String>,
    scalars: Vec<(String, f64)>,
    vectors: Vec<(String, [f64; 4])>,
    textures: Vec<(String, Option<String>)>,
    switches: Vec<(String, bool)>,
}

impl Params {
    fn s(&self, k: &str, d: f64) -> f64 {
        self.scalars.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map_or(d, |x| x.1)
    }
    fn v(&self, k: &str, d: [f64; 4]) -> [f64; 4] {
        self.vectors.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map_or(d, |x| x.1)
    }
    fn sw(&self, k: &str) -> Option<bool> {
        self.switches.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|x| x.1)
    }
    fn tex(&self, k: &str) -> Option<&str> {
        self.textures.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).and_then(|x| x.1.as_deref())
    }
}

fn param_name(p: &Properties) -> Option<String> {
    p.strukt("ParameterInfo").and_then(|pi| pi.name("Name")).or_else(|| p.name("ParameterName")).map(str::to_owned)
}

/// Child-first merge of a material instance chain (hlconv `WaterExport.Merge`).
fn merge(p: &Provider, r: ObjRef) -> Params {
    let mut out = Params::default();
    let mut cur = Object::load_ref(p, r).ok();
    for _ in 0..32 {
        let Some(o) = cur.take() else { break };
        out.chain.push(o.name().to_owned());
        let native = p.class_chain(&o.header, o.index).last().cloned().unwrap_or_default();
        if !native.starts_with("MaterialInstance") {
            break;
        }
        fn add<T>(list: &mut Vec<(String, T)>, n: String, v: T) {
            if !list.iter().any(|(k, _)| k.eq_ignore_ascii_case(&n)) {
                list.push((n, v));
            }
        }
        if native == "MaterialInstanceConstant" {
            for v in o.props.array("ScalarParameterValues").unwrap_or(&[]).iter().filter_map(Value::as_struct) {
                if let (Some(n), Some(x)) = (param_name(v), v.f32("ParameterValue")) {
                    add(&mut out.scalars, n, x as f64);
                }
            }
            for v in o.props.array("VectorParameterValues").unwrap_or(&[]).iter().filter_map(Value::as_struct) {
                if let (Some(n), Some(c)) = (param_name(v), v.get("ParameterValue").and_then(Value::as_linear_color)) {
                    add(&mut out.vectors, n, c.map(|x| x as f64));
                }
            }
            for v in o.props.array("TextureParameterValues").unwrap_or(&[]).iter().filter_map(Value::as_struct) {
                if let Some(n) = param_name(v)
                    && !out.textures.iter().any(|(k, _)| k.eq_ignore_ascii_case(&n))
                {
                    let t = v.object("ParameterValue").map_or(ObjRef::Null, |i| o.resolve(p, i));
                    out.textures.push((n, p.obj_package_path(t)));
                }
            }
        }
        let sp = o.props.strukt("StaticParameters").or_else(|| o.props.strukt("StaticParametersRuntime"));
        for v in sp.and_then(|s| s.array("StaticSwitchParameters")).unwrap_or(&[]).iter().filter_map(Value::as_struct) {
            if let Some(n) = param_name(v)
                && !out.switches.iter().any(|(k, _)| k.eq_ignore_ascii_case(&n))
            {
                out.switches.push((n, v.bool("Value").unwrap_or(false)));
            }
        }
        let parent = o.props.object("Parent").map_or(ObjRef::Null, |i| o.resolve(p, i));
        cur = Object::load_ref(p, parent).ok();
    }
    out
}

struct Exp {
    r: ObjRef,
    class: String,
    name: String,
    actor: Option<String>,
    obj: Option<std::sync::Arc<Object>>,
}

/// Squared Euclidean distance transform (Felzenszwalb & Huttenlocher), hlconv `Edt`.
fn edt(mask: &[bool], w: usize, h: usize, inside: bool) -> Vec<f64> {
    const INF: f64 = 1e20;
    let mut f: Vec<f64> = mask.iter().map(|m| if *m == inside { INF } else { 0.0 }).collect();
    let n = w.max(h);
    let (mut line, mut outp, mut v, mut z) = (vec![0.0; n], vec![0.0; n], vec![0usize; n], vec![0.0; n + 1]);
    let mut dt = |line: &Vec<f64>, outp: &mut Vec<f64>, n: usize| {
        let mut k = 0usize;
        v[0] = 0;
        z[0] = -INF;
        z[1] = INF;
        for q in 1..n {
            let s = |k: usize| (line[q] + (q * q) as f64 - (line[v[k]] + (v[k] * v[k]) as f64)) / (2.0 * q as f64 - 2.0 * v[k] as f64);
            let mut sv = s(k);
            while sv <= z[k] {
                k -= 1;
                sv = s(k);
            }
            k += 1;
            v[k] = q;
            z[k] = sv;
            z[k + 1] = INF;
        }
        k = 0;
        for (q, o) in outp.iter_mut().enumerate().take(n) {
            while z[k + 1] < q as f64 {
                k += 1;
            }
            let d = q as f64 - v[k] as f64;
            *o = d * d + line[v[k]];
        }
    };
    for x in 0..w {
        for y in 0..h {
            line[y] = f[y * w + x];
        }
        dt(&line, &mut outp, h);
        for y in 0..h {
            f[y * w + x] = outp[y];
        }
    }
    for y in 0..h {
        line[..w].copy_from_slice(&f[y * w..y * w + w]);
        dt(&line, &mut outp, w);
        f[y * w..y * w + w].copy_from_slice(&outp[..w]);
    }
    f
}

/// Exports the water of `umaps` (e.g. HN_Lake_A + HN_Water). `data_stem` names each lake's
/// data texture (default `water_<actor>_data`).
pub fn export(p: &Provider, umaps: &[String], origin: D3) -> Result<Water> {
    export_placed(p, umaps, origin, None)
}

/// [`export`] for levels instanced at `placement` (a vault template's levels at one vault, index
/// v20): its swim volumes (`BP_Dungeon_WaterVolume` pools) are placed there. Lakes keep their own frame.
pub fn export_placed(p: &Provider, umaps: &[String], origin: D3, placement: Option<Xf>) -> Result<Water> {
    let t0 = std::time::Instant::now();
    let mut g = Gatherer::new(p, Options { world_mode: true, radius_cm: None, origin, no_placement: false });
    let lut = bcn::srgb::to_linear();
    let (mut bodies, mut volumes, mut sources, mut notes, mut files) = (vec![], vec![], vec![], vec![], vec![]);
    let mut normal_files: Vec<(String, String)> = vec![];
    for umap in umaps {
        let h = p.header_by_path(umap).with_context(|| umap.clone())?;
        let level = h.path.clone();
        sources.push(level.clone());
        let mut exps = vec![];
        for i in 0..h.exports.len() {
            let e = &h.exports[i];
            if e.is_template() || e.data_offset == u64::MAX {
                continue;
            }
            let r = ObjRef::Export { pkg: h.id, index: i as u32 };
            // Actor = the ancestor directly under the level (PersistentLevel); None for actors.
            let is_level = |r: ObjRef| matches!(r, ObjRef::Export { index, .. } if p.class_name(&h, index as usize) == "Level");
            let mut cur = p.resolve(&h, e.outer);
            let mut actor = None;
            for _ in 0..8 {
                if is_level(cur) || cur == ObjRef::Null {
                    break;
                }
                actor = p.obj_name(cur);
                let ObjRef::Export { index, .. } = cur else { break };
                cur = p.resolve(&h, h.exports[index as usize].outer);
            }
            exps.push(Exp { r, class: p.class_name(&h, i), name: e.name.clone(), actor, obj: g.obj(r) });
        }
        let n0 = bodies.len();
        for tile in exps.iter().filter(|e| e.class == "WaterTileMeshComponent") {
            let actor = tile.actor.clone().unwrap_or_default();
            match body(p, &mut g, &exps, tile, &actor, &level, origin, lut, &mut notes, &mut files, &mut normal_files) {
                Ok(b) => bodies.push(b),
                Err(e) => notes.push(format!("{level}: {actor}: skipped ({e:#})")),
            }
        }
        // Swim volumes.
        for a in exps.iter().filter(|e| e.class.ends_with("Volume_C") && e.actor.is_none()) {
            let Some(ao) = &a.obj else { continue };
            let Some(bref) = ao.props.object("WaterBox").map(|i| ao.resolve(p, i)) else { continue };
            let Some(bname) = p.obj_name(bref) else { continue };
            let Some(bx) = exps.iter().find(|e| e.name == bname && e.actor.as_deref() == Some(&a.name) && e.class.ends_with("BoxComponent")) else { continue };
            let ext = bx.obj.as_ref().and_then(|o| o.props.vector("BoxExtent")).map_or(D3::new(32.0, 32.0, 32.0), D3::from_f32);
            let xf = match placement {
                Some(pl) => Xf::compose(g.component_level_xf(bx.r, 0), pl),
                None => g.component_level_xf(bx.r, 0),
            };
            let he = gl::dir(ext.mul(xf.s)).scale(0.01);
            let kind = if a.class.to_lowercase().contains("river") {
                "river"
            } else if a.class.to_lowercase().contains("dungeon") {
                "pool"
            } else {
                "lake"
            };
            volumes.push(json!({
                "name": a.name, "kind": kind, "class": a.class, "source": level,
                "center": gl::arr(gl::pos(xf.t.sub(origin)), 3),
                "half_extents": gl::arr(D3::new(he.x.abs(), he.y.abs(), he.z.abs()), 3),
                "rotation": gl::qarr(gl::rot(xf.r)),
            }));
        }
        if bodies.len() == n0 {
            notes.push(format!("{level}: no lake (WaterTileMeshComponent) found"));
        }
    }
    let (mut lo, mut hi) = (D3::new(f64::MAX, f64::MAX, f64::MAX), D3::new(f64::MIN, f64::MIN, f64::MIN));
    for b in &bodies {
        let (c, hh, y) = (&b["center_xz"], &b["half_extents_xz"], b["surface_y"].as_f64().unwrap_or(0.0));
        let g2 = |v: &J, i: usize| v[i].as_f64().unwrap_or(0.0);
        lo = lo.min(D3::new(g2(c, 0) - g2(hh, 0), y - 1.0, g2(c, 1) - g2(hh, 1)));
        hi = hi.max(D3::new(g2(c, 0) + g2(hh, 0), y + 1.0, g2(c, 1) + g2(hh, 1)));
    }
    for v in &volumes {
        let g3 = |k: &str, i: usize| v[k][i].as_f64().unwrap_or(0.0);
        let rr = (g3("half_extents", 0).powi(2) + g3("half_extents", 2).powi(2)).sqrt();
        lo = lo.min(D3::new(g3("center", 0) - rr, g3("center", 1) - g3("half_extents", 1), g3("center", 2) - rr));
        hi = hi.max(D3::new(g3("center", 0) + rr, g3("center", 1) + g3("half_extents", 1), g3("center", 2) + rr));
    }
    let bounds = if bodies.len() + volumes.len() > 0 { json!({"min": gl::arr(lo, 3), "max": gl::arr(hi, 3)}) } else { J::Null };
    let (nb, nv) = (bodies.len(), volumes.len());
    let json = json!({
        "format": 1,
        "sources": sources,
        "origin_ue_cm": gl::arr(origin, 3),
        "frame": "Bevy/glTF: Y up, metres; x = UE X, y = UE Z, z = UE Y (cm * 0.01, relative to origin_ue_cm)",
        "textures_dir": "../../../materials/water",
        "bodies": bodies,
        "swim_volumes": volumes,
        "bounds": bounds,
        "notes": notes,
        "export_seconds": r(t0.elapsed().as_secs_f64(), 2),
        "direct": true,
    });
    Ok(Water { json, files, bodies: nb, swim_volumes: nv })
}

#[allow(clippy::too_many_arguments)]
fn body(
    p: &Provider,
    g: &mut Gatherer,
    exps: &[Exp],
    tile: &Exp,
    actor: &str,
    level: &str,
    origin: D3,
    lut: &[f32; 256],
    notes: &mut Vec<String>,
    files: &mut Vec<PoolFile>,
    normal_files: &mut Vec<(String, String)>,
) -> Result<J> {
    let tp = &tile.obj.as_ref().context("tile component unreadable")?.props;
    let actor_exp = exps.iter().find(|e| e.name == actor && e.actor.is_none()).context("no actor")?;
    let root_ref = actor_exp.obj.as_ref().and_then(|o| o.props.object("RootComponent").map(|i| o.resolve(p, i))).unwrap_or(tile.r);
    let mut root: Xf = g.component_level_xf(root_ref, 0);
    root.t = D3::new(sh(root.t.x as f32), sh(root.t.y as f32), sh(root.t.z as f32));
    let comp = |cls: &str| exps.iter().find(|e| e.class == cls && e.actor.as_deref() == Some(actor)).and_then(|e| e.obj.clone());
    let lake = comp("LakeComponent");
    let lp = lake.as_ref().map(|o| &o.props);
    let par = lp.and_then(|l| l.strukt("Parameters"));
    let accel = tp.strukt("AccelerationStructure");
    let lake_size = f(tp, "LakeSize").or_else(|| lp.and_then(|l| f(l, "LakeSize"))).context("no LakeSize")?;
    let center = match accel.and_then(|a| xy(a.get("LakeLocation"))) {
        Some((x, y)) => D3::new(x, y, root.t.z),
        None => root.t,
    };
    let half = accel.and_then(|a| f(a, "Extents")).unwrap_or(lake_size / 2.0);
    if root.r.x.abs() + root.r.y.abs() + root.r.z.abs() > 1e-4 {
        notes.push(format!("{actor}: root is rotated; the lake textures are treated as axis-aligned"));
    }
    let oe = v4(tp.get("LakeRelativeOffsetAndExtents"));
    let rect_c = center.add(D3::new(oe.map_or(0.0, |o| o[0]), oe.map_or(0.0, |o| o[1]), 0.0));
    let rect_h = D3::new(oe.map_or(half, |o| o[2]), oe.map_or(half, |o| o[3]), 0.0);
    let surface_y = (root.t.z - origin.z) * 0.01;
    let cb = gl::pos(rect_c.sub(origin));
    // Data texture.
    let tex_ref = |k: &str| tp.object(k).map(|i| tile.obj.as_ref().unwrap().resolve(p, i)).or_else(|| lake.as_ref().and_then(|l| l.props.object(k).map(|i| l.resolve(p, i))));
    let depth_ref = tex_ref("TextureFlowAndWaterDepth").context("no depth texture")?;
    let coast_ref = tex_ref("TextureDirAndDistToCoast");
    let depth_tex = texture::decode_object(p, &Object::load_ref(p, depth_ref)?)?;
    let src = tex_export::decode_rgba(&depth_tex)?;
    let samples: Vec<(f64, f64, f64)> = comp("LakeAudioComponent")
        .map(|a| {
            a.props
                .array("SamplePoints")
                .unwrap_or(&[])
                .iter()
                .filter_map(Value::as_struct)
                .map(|s| {
                    let (x, y) = xy(s.get("Location")).unwrap_or((0.0, 0.0));
                    (x, y, f(s, "WaterDepth").unwrap_or(0.0))
                })
                .collect()
        })
        .unwrap_or_default();
    let data_file = format!("water_{}_data.ktx2", sanitize(actor));
    let (w, hgt) = (src.w as usize, src.h as usize);
    if w != hgt {
        notes.push(format!("{}: not square ({w}x{hgt})", depth_tex.name));
    }
    let size = 2.0 * half;
    let at = |x: usize, y: usize, c: usize| src.d[(y.min(hgt - 1) * w + x.min(w - 1)) * 4 + c];
    let (mut num, mut den) = (0.0, 0.0);
    let mut pts = vec![];
    for (lx, ly, wd) in &samples {
        let u = (lx + half) / size;
        let v = 1.0 - (ly + half) / size;
        if !(0.0..1.0).contains(&u) || !(0.0..1.0).contains(&v) {
            continue;
        }
        let lin = lut[at((u * w as f64) as usize, (v * hgt as f64) as usize, 0) as usize] as f64;
        pts.push((lin, *wd));
        num += lin * wd;
        den += lin * lin;
    }
    const DEFAULT_K: f64 = 3000.0;
    let k = if pts.len() >= 8 && den > 0.0 { num / den } else { DEFAULT_K };
    let (mut rms, mut corr) = (0.0, 0.0);
    if pts.len() >= 8 {
        let n = pts.len() as f64;
        rms = (pts.iter().map(|(l, d)| (l * k - d).powi(2)).sum::<f64>() / n).sqrt();
        let (ma, mb) = (pts.iter().map(|x| x.0).sum::<f64>() / n, pts.iter().map(|x| x.1).sum::<f64>() / n);
        let cov: f64 = pts.iter().map(|(a, b)| (a - ma) * (b - mb)).sum();
        let va = pts.iter().map(|(a, _)| (a - ma).powi(2)).sum::<f64>().sqrt();
        let vb = pts.iter().map(|(_, b)| (b - mb).powi(2)).sum::<f64>().sqrt();
        corr = if va * vb > 0.0 { cov / (va * vb) } else { 0.0 };
    } else {
        notes.push(format!("{}: {} audio samples, depth scale defaults to {DEFAULT_K} cm", depth_tex.name, pts.len()));
    }
    if pts.len() >= 8 && corr < 0.9 {
        notes.push(format!("{}: depth calibration is weak (r = {corr:.3}); check the encoding", depth_tex.name));
    }
    let mut depth = vec![0.0; w * hgt];
    let mut water = vec![false; w * hgt];
    let (mut n_water, mut max_d) = (0usize, 0.0f64);
    for j in 0..hgt {
        for i in 0..w {
            let rv = at(i, hgt - 1 - j, 0);
            let d = lut[rv as usize] as f64 * k * 0.01;
            depth[j * w + i] = d;
            if rv > 0 {
                water[j * w + i] = true;
                n_water += 1;
            }
            max_d = max_d.max(d);
        }
    }
    let texel_m = size * 0.01 / w as f64;
    let d_in = edt(&water, w, hgt, true);
    let d_out = edt(&water, w, hgt, false);
    let mut o = Rgba::new(w as u32, hgt as u32);
    let q = |x: f64| (x * 255.0).round_ties_even().clamp(0.0, 255.0) as u8;
    for j in 0..hgt {
        for i in 0..w {
            let idx = j * w + i;
            let (gg, bb) = (at(i, hgt - 1 - j, 1), at(i, hgt - 1 - j, 2));
            let sd = if water[idx] { (d_in[idx].sqrt() - 0.5) * texel_m } else { -(d_out[idx].sqrt() - 0.5) * texel_m };
            let fx = lut[gg as usize] as f64 * 2.0 - 1.0;
            let fy = lut[bb as usize] as f64 * 2.0 - 1.0;
            o.d[idx * 4..idx * 4 + 4].copy_from_slice(&[
                q((depth[idx] / DEPTH_SCALE_M).clamp(0.0, 1.0).sqrt()),
                q(0.5 + sd / (2.0 * COAST_RANGE_M)),
                q(fx * 0.5 + 0.5),
                q(fy * 0.5 + 0.5),
            ]);
        }
    }
    let chain = bcn::mips(o, false);
    let levels: Vec<Vec<u8>> = chain.into_iter().map(|l| l.d).collect();
    files.push(PoolFile { name: data_file.clone(), bytes: ktx2::write(VkFormat::R8G8B8A8Unorm, w as u32, hgt as u32, &levels)? });
    let min_b = gl::pos(D3::new(center.x - half, center.y - half, root.t.z).sub(origin));
    // Materials.
    let mat_refs: Vec<ObjRef> = par.and_then(|pp| pp.array("WaterMaterials")).unwrap_or(&[]).iter().map(|v| v.as_object().map_or(ObjRef::Null, |i| lake.as_ref().unwrap().resolve(p, i))).collect();
    let mat_names: Vec<J> = mat_refs.iter().map(|r| p.obj_name(*r).map_or(J::Null, |n| json!(n))).collect();
    let params: Vec<Option<Params>> = mat_refs.iter().map(|r| (*r != ObjRef::Null).then(|| merge(p, *r))).collect();
    let empty = Params::default();
    let p0 = params.iter().flatten().next().unwrap_or(&empty);
    // Detail normal texture (pooled pass-through).
    let mut normal_file: Option<String> = None;
    if let Some(np) = p0.tex("Detail Normal Texture").map(str::to_owned) {
        if let Some((_, f)) = normal_files.iter().find(|(k, _)| k.eq_ignore_ascii_case(&np)) {
            normal_file = Some(f.clone());
        } else if let Ok(h) = p.header_by_path(&np)
            && let Some(mi) = h.main_export()
            && let Ok(t) = Object::load_ref(p, ObjRef::Export { pkg: h.id, index: mi as u32 }).and_then(|o| texture::decode_object(p, &o))
            && let Ok(out) = tex_export::export(&t)
        {
            normal_file = out.files.iter().map(|(n, _)| n.clone()).find(|n| n.to_lowercase().ends_with(".ktx2"));
            for (n, b) in out.files {
                files.push(PoolFile { name: n, bytes: b });
            }
            files.push(PoolFile { name: format!("{}.json", t.name), bytes: serde_json::to_vec_pretty(&out.sidecar)? });
            if let Some(f) = &normal_file {
                normal_files.push((np, f.clone()));
            }
        } else {
            notes.push(format!("texture {np}: not exported"));
        }
    }
    let preset = comp("LakeParameterPresetGenerator").and_then(|o| o.props.object("Preset").and_then(|i| p.obj_name(o.resolve(p, i))));
    let sorted = |mut v: Vec<(String, J)>| {
        v.sort_by(|a, b| a.0.cmp(&b.0));
        J::Object(v.into_iter().collect::<Map<_, _>>())
    };
    let lods: Vec<J> = params
        .iter()
        .enumerate()
        .map(|(i, pp)| {
            pp.as_ref().map_or(J::Null, |pp| {
                json!({
                    "material": mat_names[i],
                    "detail_normals": pp.sw("Detail Normals").unwrap_or(true),
                    "large_detail_normals": pp.sw("Large Detail Normals").unwrap_or(false),
                    "caustics": pp.sw("caustics").unwrap_or(false),
                    "foam_depth_fade": !pp.sw("Lodding - Turn off foam depth fade").unwrap_or(false),
                })
            })
        })
        .collect();
    Ok(json!({
        "name": actor,
        "kind": kind_of(preset.as_deref()),
        "source": level,
        "preset": preset,
        "materials": mat_names,
        "surface_y": r(surface_y, 3),
        "center_xz": [r(cb.x, 3), r(cb.z, 3)],
        "half_extents_xz": [r(rect_h.x * 0.01, 3), r(rect_h.y * 0.01, 3)],
        "ue": {
            "root": gl::arr(root.t, 2),
            "lake_location": [r(center.x, 2), r(center.y, 2)],
            "lake_size_cm": r(lake_size, 2),
            "surface_offset_and_extents": oe.map_or(json!([null, null, null, null]), |o| json!(o)),
        },
        "data": {
            "file": data_file,
            "min_xz": [r(min_b.x, 3), r(min_b.z, 3)],
            "size_m": r(half * 2.0 * 0.01, 3),
            "texels": w,
            "depth_scale_m": DEPTH_SCALE_M,
            "coast_range_m": COAST_RANGE_M,
            "encoding": "RGBA8 unorm, u = (x - min_x) / size, v = (z - min_z) / size; R = sqrt(depth_m / depth_scale_m); G = 0.5 + signed_coast_m / (2 * coast_range_m) (inside water positive); B, A = HL flow * 0.5 + 0.5 (axes unverified)",
            "max_depth_m": r(max_d, 2),
            "water_fraction": r(n_water as f64 / (w * hgt) as f64, 4),
            "hl_depth_texture": p.obj_name(depth_ref),
            "hl_coast_texture": coast_ref.and_then(|c| p.obj_name(c)),
            "depth_calibration": {
                "method": "depth_cm = k * srgb_to_linear(R), k least-squares fitted to LakeAudioComponent.SamplePoints[].WaterDepth",
                "k_cm": r(k, 2), "samples": pts.len(), "rms_cm": r(rms, 2), "correlation": r(corr, 4),
            },
        },
        "shading": shading(p0, normal_file),
        "lods": lods,
        "waves": waves(par),
        "hl_parameters": {
            "scalars": sorted(p0.scalars.iter().map(|(k, v)| (k.clone(), json!(r(*v, 6)))).collect()),
            "vectors": sorted(p0.vectors.iter().map(|(k, v)| (k.clone(), json!(v.map(|x| r(x, 6))))).collect()),
            "textures": sorted(p0.textures.iter().map(|(k, v)| (k.clone(), json!(v))).collect()),
            "static_switches": sorted(p0.switches.iter().map(|(k, v)| (k.clone(), json!(v))).collect()),
            "chain": p0.chain,
        },
    }))
}

fn shading(p: &Params, normal_file: Option<String>) -> J {
    let abs = p.v("Absorption", [100.0, 100.0, 110.0, 1.5]);
    let absorption: Vec<f64> = (0..3).map(|i| r(abs[3] / (abs[i] / 100.0).max(1e-3), 4)).collect();
    let sca = p.v("Scattering", [0.75, 1.0, 1.0, 0.12]);
    let scattering: Vec<f64> = (0..3).map(|i| r(sca[i] * sca[3], 4)).collect();
    let foam = p.v("Foam Color", [0.77, 1.0, 1.0, 1.0]);
    json!({
        "absorption_per_m": absorption,
        "scattering_per_m": scattering,
        "roughness": r(p.s("Water Roughness", 0.02), 4),
        "specular": r(p.s("Specular", 0.5), 4),
        "f0": r(0.08 * p.s("Specular", 0.5), 5),
        "anisotropy": r(p.s("Anisotropy", 0.0), 4),
        "foam_color": [r(foam[0], 4), r(foam[1], 4), r(foam[2], 4)],
        "shore_foam": p.sw("Use Shore Foam").unwrap_or(false),
        "detail_normal": {
            "texture": normal_file,
            "tile_m": r(p.s("Detail Normal Tiling", 700.0) * 0.01, 3),
            "intensity": r(p.s("Detail Normal Intensity", 0.4), 4),
            "speed": r(p.s("Detail Normal Flow Speed", 0.2), 4),
            "soften_start_m": r(p.s("Detail normal mask distance to soften waves", 8000.0) * 0.01, 2),
            "soften_width_m": r(p.s("Detail normal mask softness to to soften waves", 3500.0) * 0.01, 2),
            "flatten_start_m": r(p.s("Detail normal mask distance to flatten waves", 15000.0) * 0.01, 2),
            "flatten_width_m": r(p.s("Detail normal mask softness to to flatten waves", 5000.0) * 0.01, 2),
            "flatten_amount": r(p.s("Detail normal flatten amount over distance", 0.6), 4),
        },
        "large_normal": {
            "enabled": p.sw("Large Detail Normals").unwrap_or(false),
            "tile_m": r(p.s("Large Detail Normal Tiling", 150000.0) * 0.01, 2),
            "intensity": r(p.s("Large Detail Normal Intensity", 0.12), 4),
            "speed": r(p.s("Large Detail Normal Flow Speed", 0.025), 4),
        },
        "wave_normal": {
            "strength": r(p.s("Normal strength waves", 1.0), 4),
            "soften_start_m": r(p.s("Wave normal mask distance to soften waves", 6000.0) * 0.01, 2),
            "soften_width_m": r(p.s("Wave normal mask softness to soften waves", 8000.0) * 0.01, 2),
            "flatten_start_m": r(p.s("Wave normal mask distance  to flatten waves", 25000.0) * 0.01, 2),
            "flatten_width_m": r(p.s("Wave normal mask softness  to flatten waves", 15000.0) * 0.01, 2),
            "flatten_amount": r(p.s("Wave normal flatten amount over distance", 0.1), 4),
        },
        "speed_scale": r(p.s("Global_SpeedScale", 1.0), 4),
    })
}

fn waves(par: Option<&Properties>) -> J {
    let Some(par) = par else { return J::Null };
    let list: Vec<J> = par
        .array("GerstnerWaves")
        .unwrap_or(&[])
        .iter()
        .filter_map(Value::as_struct)
        .map(|w| {
            let (dx, dy) = xy(w.get("Direction")).unwrap_or((1.0, 0.0));
            json!({
                "amplitude_m": r(f(w, "Amplitude").unwrap_or(0.0) * 0.01, 6),
                "wavelength_m": r(f(w, "Wavelength").unwrap_or(0.0) * 0.01, 5),
                "dir_xz": [r(dx, 6), r(dy, 6)],
                "phase": r(f(w, "Phase").unwrap_or(0.0), 6),
                "gravity_multiplier": r(f(w, "GravityMultiplier").unwrap_or(1.0), 4),
            })
        })
        .collect();
    let wind = xy(par.get("FixedWindVelocity"));
    json!({
        "choppiness": f(par, "Choppiness"),
        "wave_gravity": f(par, "WaveGravity"),
        "wind_weight": f(par, "WindWeight"),
        "wind_dir_xz": wind.map(|(x, y)| json!([x, y])),
        "coast_falloff_m": f(par, "WindCoastFalloffDistance").unwrap_or(0.0) * 0.01,
        "gerstner": list,
    })
}
