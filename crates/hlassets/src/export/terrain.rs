//! Terrain layer (docs/design/M2.5-terrain-format.md), a port of hlconv's
//! `LandscapeExport`: an Overland tile's UE4 landscape → `terrain.json` +
//! `terrain_heights.bin` + `terrain_weights.bin` + layer textures
//! (`<Texture>__tl1024_{d,n}.ktx2`, re-encoded to one size for texture arrays).
//!
//! Per `LandscapeComponent`: the heightmap (16-bit in R/G of a BGRA8 texture; B/A = normal
//! x/y) and every weightmap allocation, read at vertex resolution (the textures store the
//! vertex shared by two subsections twice; the duplicate is dropped). Paint layers are
//! matched to textures by name exactly like hlconv (alias table, `match` notes).

use std::collections::{BTreeMap, HashMap};

use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use serde_json::{Value as J, json};

use super::ktx2::{self, VkFormat};
use super::texture as tex_export;
use crate::decode::bcn::{self, Kind, Rgba};
use crate::decode::level::{Gatherer, Options};
use crate::decode::math::{D3, Xf, gl};
use crate::decode::texture::{self, Texture};
use crate::props::{Properties, Value};
use crate::provider::Provider;
use crate::zen::{ObjRef, Object};

/// Side of every re-encoded layer texture (px).
pub const LAYER_TEX_SIZE: u32 = 1024;

/// Side of the packed-mask layer textures (`m`): roughness / AO / height read at a fraction of
/// the colour detail, and every resident terrain holds its own arrays (VRAM).
pub const MASK_TEX_SIZE: u32 = 512;

fn tex_size(kind: &str) -> u32 {
    if kind == "m" { MASK_TEX_SIZE } else { LAYER_TEX_SIZE }
}

pub fn layer_tex_file(stem: &str, kind: &str) -> String {
    format!("{stem}__tl{}_{kind}.ktx2", tex_size(kind))
}

struct Alloc {
    layer_name: String,
    layer_path: String,
    weights: Vec<u8>,
    max: u8,
    palette: usize,
}

struct Comp {
    name: String,
    proxy: String,
    base: (i32, i32),
    quads: usize,
    sub: usize,
    nsub: usize,
    world: Xf,
    heights: Vec<u16>,
    normals: Vec<u8>,
    allocs: Vec<Alloc>,
    dec_min_z: f64,
    dec_max_z: f64,
    material: Option<String>,
    holes: bool,
    collision: Option<J>,
}

impl Comp {
    fn v(&self) -> usize {
        self.quads + 1
    }
}

struct Layer {
    name: String,
    path: String,
    key: String,
    kind: &'static str,
    material: Option<String>,
    diffuse: Option<TexPick>,
    normal: Option<TexPick>,
    tile: f64,
    normal_intensity: f64,
    tint: Option<[f64; 3]>,
    notes: Vec<String>,
}

#[derive(Clone)]
struct TexPick {
    name: String,
    path: String,
    via: String,
    r: ObjRef,
}

/// One layer texture the terrain needs: written as `layer_tex_file(<stem>, kind)`.
#[derive(Clone, Debug)]
pub struct LayerTexJob {
    pub name: String,
    pub r: ObjRef,
    /// `d` (BC1 sRGB), `n` (BC5) or `m` (BC3 linear packed mask).
    pub kind: &'static str,
}

/// An exported terrain layer, in memory.
pub struct Terrain {
    /// terrain.json with `layers_dir` and texture file names still to be set by the caller
    /// through `finish` (the pool location and stems depend on where it is written).
    json: J,
    pub heights: Vec<u8>,
    pub weights: Vec<u8>,
    pub jobs: Vec<LayerTexJob>,
    pub components: usize,
}

impl Terrain {
    /// Final terrain.json: `layers_dir` and each layer's texture files (`stem` maps a job to its file stem).
    pub fn json(&self, layers_dir: &str, stem: impl Fn(&LayerTexJob) -> String) -> J {
        let mut j = self.json.clone();
        j["layers_dir"] = json!(layers_dir);
        let files: HashMap<(String, &str), String> = self.jobs.iter().map(|jb| ((jb.name.clone(), jb.kind), layer_tex_file(&stem(jb), jb.kind))).collect();
        if let Some(ls) = j["layers"].as_array_mut() {
            for l in ls {
                for (field, kind) in [("diffuse", "d"), ("normal", "n")] {
                    if let Some(n) = l[field].as_str().map(str::to_owned) {
                        l[field] = files.get(&(n, kind)).map_or(J::Null, |f| json!(f));
                    }
                }
            }
        }
        j
    }
}

fn num(p: &Properties, name: &str) -> Option<f64> {
    Some(match p.get(name)? {
        Value::Int(i) => *i as f64,
        Value::UInt(u) => *u as f64,
        Value::Byte(b) => *b as f64,
        Value::Float(f) => *f as f64,
        Value::Double(d) => *d,
        Value::Name(n) => n.rsplit("::").next()?.parse().ok()?,
        _ => return None,
    })
}

fn vec4(p: &Properties, name: &str) -> [f64; 4] {
    match p.get(name) {
        Some(Value::Vector4(v)) => [v[0] as f64, v[1] as f64, v[2] as f64, v[3] as f64],
        Some(Value::Struct { props, .. }) => ["X", "Y", "Z", "W"].map(|k| num(props, k).unwrap_or(0.0)),
        _ => [0.0; 4],
    }
}

/// Texture texels with UE channel indexing (0 R, 1 G, 2 B, 3 A).
struct Texels {
    w: usize,
    h: usize,
    d: Vec<u8>,
    map: [usize; 4],
}

impl Texels {
    fn of(t: &Texture) -> Result<Texels> {
        if let Ok(raw) = tex_export::raw_mips(t) {
            let (w, h) = (raw.w as usize, raw.h as usize);
            match raw.format {
                VkFormat::B8G8R8A8Unorm | VkFormat::B8G8R8A8Srgb => return Ok(Texels { w, h, d: raw.levels[0].clone(), map: [2, 1, 0, 3] }),
                VkFormat::R8G8B8A8Unorm | VkFormat::R8G8B8A8Srgb => return Ok(Texels { w, h, d: raw.levels[0].clone(), map: [0, 1, 2, 3] }),
                _ => {}
            }
        }
        let px = tex_export::decode_rgba(t)?;
        Ok(Texels { w: px.w as usize, h: px.h as usize, d: px.d, map: [0, 1, 2, 3] })
    }
    fn ch(&self, x: i64, y: i64, ch: usize) -> u8 {
        let x = x.clamp(0, self.w as i64 - 1) as usize;
        let y = y.clamp(0, self.h as i64 - 1) as usize;
        self.d[(y * self.w + x) * 4 + self.map[ch]]
    }
}

fn texel_of(sub_quads: usize, num_sub: usize, v: usize) -> usize {
    let s = (v / sub_quads).min(num_sub - 1);
    s * (sub_quads + 1) + (v - s * sub_quads)
}

/// C# `Math.Round` (banker's) to an integer.
fn round_even(x: f64) -> i64 {
    x.round_ties_even() as i64
}

/// `ML_OL_Grass_Dark_A_COAST_LayerInfo` → `Grass_Dark_A`.
pub fn layer_key(layer_info: &str) -> String {
    let mut s = layer_info;
    if s.len() >= 10 && s[s.len() - 10..].eq_ignore_ascii_case("_LayerInfo") {
        s = &s[..s.len() - 10];
    }
    for p in ["ML_OL_", "ML_", "LI_"] {
        if s.len() >= p.len() && s[..p.len()].eq_ignore_ascii_case(p) {
            s = &s[p.len()..];
            break;
        }
    }
    let mut toks: Vec<&str> = s.split('_').collect();
    while toks.len() > 1 && toks.last().is_some_and(|t| t.len() >= 3 && t.chars().all(|c| c.is_uppercase())) {
        toks.pop();
    }
    toks.join("_")
}

const NOISE: [&str; 7] = ["t", "ol", "hm", "hw", "coast", "spring", "summer"];

fn is_variant(t: &str) -> bool {
    let b = t.as_bytes();
    (!b.is_empty() && b.iter().all(u8::is_ascii_digit)) || (b.len() == 1 && b[0].is_ascii_uppercase()) || (b.len() == 2 && b[0].is_ascii_uppercase() && b[1].is_ascii_digit())
}

/// Base name for matching: noise tokens and trailing variant letters dropped, lowercase letters only.
pub fn base_of<'a>(tokens: impl IntoIterator<Item = &'a str>) -> String {
    let mut t: Vec<&str> = tokens.into_iter().filter(|x| !x.is_empty() && !NOISE.contains(&x.to_lowercase().as_str())).collect();
    while t.len() > 1 && t.last().is_some_and(|x| is_variant(x)) {
        t.pop();
    }
    t.concat().chars().filter(|c| c.is_alphabetic()).flat_map(char::to_lowercase).collect()
}

fn tokens(s: &str) -> Vec<&str> {
    s.split(['_', ' ', '-']).filter(|x| !x.is_empty()).collect()
}

fn tex_kind(name: &str) -> String {
    tokens(name).last().map(|t| t.to_uppercase()).unwrap_or_default()
}

fn aliases(base: &str) -> Option<&'static [&'static str]> {
    Some(match base {
        "grassdark" => &["grassdark", "grass"],
        "grassyellow" => &["heather", "grassyellow", "grass"],
        "grasstundra" => &["grasstundra", "grass"],
        "gorse" => &["heather", "grass"],
        "heather" => &["heather", "grass"],
        "bushes" | "roundup" | "all" => &["grass"],
        "hogscobble" => &["cobblestreet", "flagstonesquare", "cobblegrass"],
        "grassroad" => &["cobblegrass", "grass"],
        "path" => &["path", "packeddirt", "dirt"],
        "packeddirt" => &["packeddirt", "dirt"],
        "seaweed" => &["riverrockwetmoss", "riverrockwet"],
        "wetness" => &["riverrockwet", "dirt"],
        "mud" => &["mud", "mudsmallrocks", "rivermud", "dirt"],
        "rock" => &["rockslide", "toprock"],
        _ => return None,
    })
}

fn candidates(base: &str) -> Vec<String> {
    let mut l: Vec<String> = match aliases(base) {
        Some(a) => a.iter().map(|s| s.to_string()).collect(),
        None => vec![base.to_owned()],
    };
    for (kw, fb) in [("grass", "grass"), ("rock", "rockslide"), ("sand", "coastsand"), ("dirt", "dirt"), ("mud", "dirt"), ("path", "dirt"), ("cobble", "cobblestreet"), ("stone", "cobblestreet")] {
        if base.contains(kw) {
            l.push(fb.into());
        }
    }
    l.push("grass".into());
    let mut seen = std::collections::HashSet::new();
    l.retain(|x| seen.insert(x.clone()));
    l
}

struct ScanTex {
    assoc: String,
    qual: String,
    via: String,
    r: Option<ObjRef>,
    tex: String,
}

/// Textures and parameters of one landscape material (hlconv `MatScan`).
#[derive(Default)]
struct MatScan {
    textures: Vec<ScanTex>,
    scalars: Vec<(String, f64)>,
    vectors: Vec<(String, [f64; 3])>,
}

fn param_name(p: &Properties) -> Option<String> {
    p.strukt("ParameterInfo").and_then(|pi| pi.name("Name")).or_else(|| p.name("ParameterName")).map(str::to_owned)
}

impl MatScan {
    fn of(p: &Provider, r: ObjRef) -> MatScan {
        let mut s = MatScan::default();
        let mut cur = Object::load_ref(p, r).ok();
        for _ in 0..8 {
            let Some(o) = cur.take() else { break };
            let chain = p.class_chain(&o.header, o.index);
            let native = chain.last().cloned().unwrap_or_default();
            let mname = o.name().to_owned();
            if native.starts_with("MaterialInstance") || native == "LandscapeMaterialInstanceConstant" {
                for v in o.props.array("TextureParameterValues").unwrap_or(&[]) {
                    let Value::Struct { props: pv, .. } = v else { continue };
                    let Some(name) = param_name(pv) else { continue };
                    let tr = pv.object("ParameterValue").map_or(ObjRef::Null, |i| o.resolve(p, i));
                    if tr == ObjRef::Null {
                        continue;
                    }
                    let tex = p.obj_name(tr).unwrap_or_default();
                    let toks = tokens(&name);
                    let k = toks.iter().position(|t| matches!(*t, "D" | "N" | "SRO" | "MRO" | "MROH" | "SROH"));
                    let assoc = base_of(match k {
                        Some(k) if k > 0 => toks[..k].to_vec(),
                        _ => toks.clone(),
                    });
                    let qual = k.map(|k| toks[k + 1..].join(" ").to_lowercase()).unwrap_or_default();
                    s.textures.push(ScanTex { assoc, qual, via: format!("param '{name}' of {mname}"), r: Some(tr), tex });
                }
                for v in o.props.array("ScalarParameterValues").unwrap_or(&[]) {
                    let Value::Struct { props: pv, .. } = v else { continue };
                    if let (Some(n), Some(x)) = (param_name(pv), pv.f32("ParameterValue"))
                        && !s.scalars.iter().any(|(k, _)| k.eq_ignore_ascii_case(&n))
                    {
                        s.scalars.push((n, x as f64));
                    }
                }
                for v in o.props.array("VectorParameterValues").unwrap_or(&[]) {
                    let Value::Struct { props: pv, .. } = v else { continue };
                    if let (Some(n), Some(c)) = (param_name(pv), pv.get("ParameterValue").and_then(Value::as_linear_color))
                        && !s.vectors.iter().any(|(k, _)| k.eq_ignore_ascii_case(&n))
                    {
                        s.vectors.push((n, [c[0] as f64, c[1] as f64, c[2] as f64]));
                    }
                }
                for v in o.props.array("CachedReferencedTextures").unwrap_or(&[]) {
                    let Some(i) = v.as_object() else { continue };
                    let tr = o.resolve(p, i);
                    s.add_ref(p, tr, &format!("referenced by {mname}"));
                }
                let parent = o.props.object("Parent").map_or(ObjRef::Null, |i| o.resolve(p, i));
                cur = Object::load_ref(p, parent).ok();
            } else if native == "Material" {
                let refs = o.props.array("ReferencedTextures").or_else(|| o.props.strukt("CachedExpressionData").and_then(|c| c.array("ReferencedTextures"))).unwrap_or(&[]);
                for v in refs {
                    let Some(i) = v.as_object() else { continue };
                    let tr = o.resolve(p, i);
                    let Some(name) = p.obj_name(tr) else { continue };
                    let toks = tokens(&name);
                    if toks.is_empty() {
                        continue;
                    }
                    s.textures.push(ScanTex { assoc: base_of(toks[..toks.len() - 1].to_vec()), qual: String::new(), via: format!("referenced by {mname}"), r: Some(tr), tex: name });
                }
            }
        }
        s
    }

    fn add_ref(&mut self, p: &Provider, r: ObjRef, via: &str) {
        let Some(name) = p.obj_name(r) else { return };
        if let ObjRef::Export { pkg, index } = r
            && let Ok(h) = p.header(pkg)
            && p.class_name(&h, index as usize) != "Texture2D"
        {
            return;
        }
        let toks = tokens(&name);
        if toks.len() < 2 {
            return;
        }
        self.textures.push(ScanTex { assoc: base_of(toks[..toks.len() - 1].to_vec()), qual: String::new(), via: via.to_owned(), r: Some(r), tex: name });
    }
}

fn param(scalars: &[(String, f64)], layer_base: &str, what: &str) -> Option<f64> {
    for (k, v) in scalars {
        let norm: String = k.chars().filter(|c| c.is_alphabetic()).flat_map(char::to_lowercase).collect();
        if !norm.ends_with(what) {
            continue;
        }
        let head = &norm[..norm.len() - what.len()];
        let toks = tokens(k);
        let take = toks.len().saturating_sub(if what == "tile" { 1 } else { 2 });
        let base_tok = base_of(toks[..take].to_vec());
        if base_tok == layer_base || head == layer_base {
            return Some(*v);
        }
    }
    None
}

struct Ctx<'p> {
    g: Gatherer<'p>,
    origin: D3,
}

fn obj_path_of(p: &Provider, r: ObjRef) -> String {
    p.obj_package_path(r).unwrap_or_default()
}

/// Exports the landscape of a tile umap. `Ok(None)` when the level has no landscape.
pub fn export(p: &Provider, umap: &str, origin: D3) -> Result<Option<Terrain>> {
    export_placed(p, umap, origin, Xf::IDENTITY)
}

/// [`export`] for a level HL streams in with a transform (`placement`, e.g. the castle sublevels'
/// rotated `SVS_HWLevels_Rotated` placement): every component is moved by it, as the level
/// decoder moves the level's meshes.
pub fn export_placed(p: &Provider, umap: &str, origin: D3, placement: Xf) -> Result<Option<Terrain>> {
    export_levels(p, &[(umap.to_owned(), placement)], origin)
}

/// rc139: [`export_placed`] over several levels into one terrain: every level's landscape components (one palette,
/// one grid). A separate world can hold its landscape in several sublevels (Sanctum_Dungeon_Cavern2: 371 components
/// in 7 of them); only the first used to be exported, and the rest of its floors had no ground. Levels without a
/// landscape are skipped; components of another grid size than the first level's are left out (counted in
/// `skipped_other_grid`). `Ok(None)` when no level has a landscape.
pub fn export_levels(p: &Provider, levels: &[(String, Xf)], origin: D3) -> Result<Option<Terrain>> {
    let mut cx = Ctx { g: Gatherer::new(p, Options { world_mode: true, radius_cm: None, origin, no_placement: false }), origin };
    let mut proxies = vec![];
    let mut mats: Vec<(String, ObjRef)> = vec![];
    let mut comps: Vec<Comp> = vec![];
    let mut source: Option<String> = None;
    for (umap, placement) in levels {
        let placement = *placement;
        // One unreadable level of several leaves the others' landscapes (as the per-level export did).
        let h = match p.header_by_path(umap) {
            Ok(h) => h,
            Err(e) if levels.len() > 1 => {
                eprintln!("terrain: {umap}: {e:#}");
                continue;
            }
            Err(e) => return Err(e),
        };
        let level_path = h.path.clone();
        let classes: Vec<(usize, String)> = (0..h.exports.len()).filter(|&i| !h.exports[i].is_template() && h.exports[i].data_offset != u64::MAX).map(|i| (i, p.class_name(&h, i))).collect();
        let mut own_mats: Vec<String> = vec![];
        let mut collisions: HashMap<(i32, i32), J> = HashMap::new();
        for (i, cls) in &classes {
            let r = ObjRef::Export { pkg: h.id, index: *i as u32 };
            if matches!(cls.as_str(), "LandscapeStreamingProxy" | "Landscape" | "LandscapeProxy") {
                let Some(o) = cx.g.obj(r) else { continue };
                proxies.push(o.name().to_owned());
                for prop in ["LandscapeMaterial", "LandscapeHoleMaterial"] {
                    if let Some(mr) = o.props.object(prop).map(|x| o.resolve(p, x))
                        && mr != ObjRef::Null
                    {
                        let path = obj_path_of(p, mr);
                        if !path.is_empty() && !own_mats.iter().any(|k| k.eq_ignore_ascii_case(&path)) {
                            own_mats.push(path.clone());
                        }
                        if !path.is_empty() && !mats.iter().any(|(k, _)| k.eq_ignore_ascii_case(&path)) {
                            mats.push((path, mr));
                        }
                    }
                }
            } else if cls == "LandscapeHeightfieldCollisionComponent" {
                let Some(o) = cx.g.obj(r) else { continue };
                let pr = &o.props;
                let pm: Vec<J> = pr.array("CookedPhysicalMaterials").unwrap_or(&[]).iter().map(|v| v.as_object().and_then(|x| p.obj_name(o.resolve(p, x))).map_or(J::Null, |n| json!(n))).collect();
                collisions.insert(
                    (num(pr, "SectionBaseX").unwrap_or(0.0) as i32, num(pr, "SectionBaseY").unwrap_or(0.0) as i32),
                    json!({
                        "source": "heights",
                        "collision_size_quads": num(pr, "CollisionSizeQuads").unwrap_or(0.0) as i64,
                        "collision_scale": num(pr, "CollisionScale").unwrap_or(1.0),
                        "simple_collision_size_quads": num(pr, "SimpleCollisionSizeQuads").unwrap_or(0.0) as i64,
                        "physical_materials": if pr.get("CookedPhysicalMaterials").is_some() { json!(pm) } else { J::Null },
                    }),
                );
            }
        }
        let landscape_mat = own_mats.iter().find(|k| !k.to_lowercase().contains("_hole")).cloned();
        let comp_idx: Vec<usize> = classes.iter().filter(|(_, c)| c == "LandscapeComponent").map(|(i, _)| *i).collect();
        if comp_idx.is_empty() {
            continue;
        }
        // Component transforms (sequential: the gatherer caches), then texture decodes in parallel.
        let mut pre = vec![];
        for &i in &comp_idx {
            let r = ObjRef::Export { pkg: h.id, index: i as u32 };
            let Some(o) = cx.g.obj(r) else { continue };
            let world = Xf::compose(cx.g.component_level_xf(r, 0), placement);
            let proxy = p.obj_name(p.resolve(&h, h.exports[i].outer)).unwrap_or_else(|| "?".into());
            pre.push((o, world, proxy));
        }
        let mut level_comps: Vec<Comp> = pre
            .into_par_iter()
            .filter_map(|(o, world, proxy)| match read_comp(p, &o, world, proxy) {
                Ok(Some(c)) => Some(c),
                Ok(None) => None,
                Err(e) => {
                    eprintln!("terrain: {} {}: {e:#}", level_path, o.name());
                    None
                }
            })
            .collect();
        for c in &mut level_comps {
            c.material = landscape_mat.clone();
            c.collision = collisions.get(&c.base).cloned();
        }
        level_comps.sort_by_key(|c| (c.base.1, c.base.0));
        if level_comps.is_empty() {
            if levels.len() > 1 {
                eprintln!("terrain: {level_path}: landscape components present but none decoded");
                continue;
            }
            bail!("{level_path}: landscape components present but none decoded");
        }
        source.get_or_insert(level_path);
        comps.extend(level_comps);
    }
    let Some(level_path) = source else { return Ok(None) };
    let grid = (comps[0].quads, comps[0].sub, comps[0].nsub);
    let all = comps.len();
    comps.retain(|c| (c.quads, c.sub, c.nsub) == grid);
    let skipped_other_grid = all - comps.len();
    // Palette.
    let mut layers: Vec<Layer> = vec![];
    let mut by_key: HashMap<String, usize> = HashMap::new();
    for c in &mut comps {
        for a in &mut c.allocs {
            let key = format!("{}:{}", a.layer_path, a.layer_name).to_lowercase();
            let idx = *by_key.entry(key).or_insert_with(|| {
                let vis = a.layer_name.eq_ignore_ascii_case("DataLayer") || a.layer_path.to_lowercase().contains("editorlandscaperesources");
                let mut l = Layer {
                    name: a.layer_name.clone(),
                    path: a.layer_path.clone(),
                    key: layer_key(&a.layer_name),
                    kind: if vis { "visibility" } else { "blend" },
                    material: c.material.clone(),
                    diffuse: None,
                    normal: None,
                    tile: 0.25,
                    normal_intensity: 1.0,
                    tint: None,
                    notes: vec![],
                };
                if !vis {
                    match p.header_by_path(&a.layer_path).ok().and_then(|lh| lh.main_export().map(|i| (lh.id, i))) {
                        Some((pkg, i)) => {
                            if Object::load_ref(p, ObjRef::Export { pkg, index: i as u32 }).ok().and_then(|o| o.props.bool("bNoWeightBlend")).unwrap_or(false) {
                                l.kind = "noblend";
                            }
                        }
                        None => l.notes.push("layer info not loaded: package not found".into()),
                    }
                }
                layers.push(l);
                layers.len() - 1
            });
            a.palette = idx;
            if layers[idx].kind == "visibility" && a.weights.iter().any(|w| *w > 127) {
                c.holes = true;
            }
        }
    }
    // Surfaces.
    let scans: Vec<(String, MatScan)> = mats.iter().map(|(k, r)| (k.clone(), MatScan::of(p, *r))).collect();
    for l in layers.iter_mut().filter(|l| l.kind != "visibility") {
        let scan = l.material.as_ref().and_then(|m| scans.iter().find(|(k, _)| k.eq_ignore_ascii_case(m))).or(scans.first()).map(|(_, s)| s);
        let Some(scan) = scan else {
            l.notes.push("no landscape material".into());
            continue;
        };
        let lb = base_of(tokens(&l.key));
        l.diffuse = pick_texture(p, scan, &lb, "D", &mut l.notes);
        l.normal = pick_texture(p, scan, &lb, "N", &mut l.notes);
        for cand in candidates(&lb) {
            if let Some(t) = param(&scan.scalars, &cand, "tile") {
                l.tile = t;
                l.notes.push(format!("tile from '{cand} Tile'"));
                break;
            }
        }
        if let Some(ni) = param(&scan.scalars, &lb, "normalintensity") {
            l.normal_intensity = ni;
        }
        for (k, v) in &scan.vectors {
            let toks = tokens(k);
            if toks.len() >= 2 && toks.last().is_some_and(|t| t.eq_ignore_ascii_case("Adjustment")) && base_of(toks[..toks.len() - 1].to_vec()) == lb {
                l.tint = Some(*v);
                l.notes.push(format!("tint from '{k}'"));
            }
        }
    }
    // Jobs (unique per texture + kind).
    let mut jobs: Vec<LayerTexJob> = vec![];
    for l in &layers {
        for (pick, kind) in [(&l.diffuse, "d"), (&l.normal, "n")] {
            if let Some(t) = pick
                && !jobs.iter().any(|j| j.name.eq_ignore_ascii_case(&t.name) && j.kind == kind)
            {
                jobs.push(LayerTexJob { name: t.name.clone(), r: t.r, kind });
            }
        }
    }
    // Data files + JSON.
    let (mut heights, mut weights) = (vec![], vec![]);
    let mut comp_json = vec![];
    for c in &comps {
        let v = c.v();
        let h_off = heights.len();
        for x in &c.heights {
            heights.extend_from_slice(&x.to_le_bytes());
        }
        let n_off = heights.len();
        heights.extend_from_slice(&c.normals);
        let w_off = weights.len();
        let stored: Vec<&Alloc> = c.allocs.iter().filter(|a| a.max > 0).collect();
        for a in &stored {
            weights.extend_from_slice(&a.weights);
        }
        let w = c.world;
        let p0 = gl::pos(w.apply(D3::ZERO).sub(cx.origin));
        let step = |l: D3| gl::dir(w.r.rotate(w.s.mul(l))).scale(0.01);
        let (lo, hi) = comp_bounds(&cx, c);
        comp_json.push(json!({
            "name": c.name,
            "proxy": c.proxy,
            "section_base": [c.base.0, c.base.1],
            "origin_m": gl::arr(p0, 4),
            "step_x_m": gl::arr(step(D3::new(1.0, 0.0, 0.0)), 6),
            "step_y_m": gl::arr(step(D3::new(0.0, 1.0, 0.0)), 6),
            "up_m": gl::arr(step(D3::new(0.0, 0.0, 1.0)), 6),
            "bounds": {"min": gl::arr(lo, 3), "max": gl::arr(hi, 3)},
            "heights": {"offset": h_off, "bytes": v * v * 2},
            "normals": {"offset": n_off, "bytes": v * v * 2},
            "weights": {"offset": w_off, "bytes": stored.len() * v * v, "layers": stored.iter().map(|a| a.palette).collect::<Vec<_>>()},
            "holes": c.holes,
            "collision": c.collision.clone().unwrap_or(J::Null),
        }));
    }
    let layer_json: Vec<J> = layers
        .iter()
        .map(|l| {
            json!({
                "name": l.name, "key": l.key, "path": l.path, "kind": l.kind,
                "diffuse": l.diffuse.as_ref().map(|d| d.name.clone()),
                "normal": l.normal.as_ref().map(|n| n.name.clone()),
                "tile_per_m": l.tile, "normal_intensity": l.normal_intensity, "roughness": 0.85,
                "tint": l.tint,
                "match": {
                    "diffuse": l.diffuse.as_ref().map(|d| json!({"texture": d.path, "via": d.via})),
                    "normal": l.normal.as_ref().map(|n| json!({"texture": n.path, "via": n.via})),
                    "notes": l.notes,
                },
            })
        })
        .collect();
    let c0 = &comps[0];
    let json = json!({
        "format": 1,
        "source": level_path,
        "origin_ue_cm": gl::arr(cx.origin, 3),
        "frame": "Bevy/glTF: Y up, metres; position = origin_m + x*step_x_m + y*step_y_m + ((h - 32768) / 128) * up_m",
        "grid": {"quads": c0.quads, "verts": c0.v(), "subsection_quads": c0.sub, "subsections": c0.nsub},
        "heights_file": "terrain_heights.bin",
        "weights_file": "terrain_weights.bin",
        "layers_dir": "terrain_layers",
        "layer_texture_size": LAYER_TEX_SIZE,
        "proxies": proxies,
        "materials": mats.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>(),
        "layers": layer_json,
        "components": comp_json,
        "bounds": bounds_json(&cx, &comps),
        "direct": true,
    });
    let mut json = json;
    if skipped_other_grid > 0 {
        json["skipped_other_grid"] = json!(skipped_other_grid);
    }
    Ok(Some(Terrain { json, heights, weights, jobs, components: comps.len() }))
}

fn read_comp(p: &Provider, o: &Object, world: Xf, proxy: String) -> Result<Option<Comp>> {
    let pr = &o.props;
    let quads = num(pr, "ComponentSizeQuads").unwrap_or(126.0) as usize;
    let sub = num(pr, "SubsectionSizeQuads").unwrap_or(63.0) as usize;
    let nsub = num(pr, "NumSubsections").unwrap_or(2.0) as usize;
    if sub == 0 || quads != sub * nsub {
        return Ok(None);
    }
    let v = quads + 1;
    let load_tex = |i: i32| -> Result<Texture> {
        let r = o.resolve(p, i);
        let t = Object::load_ref(p, r)?;
        texture::decode_object(p, &t)
    };
    // Heights.
    let ht = load_tex(pr.object("HeightmapTexture").context("no HeightmapTexture")?)?;
    let t = Texels::of(&ht)?;
    let sb = vec4(pr, "HeightmapScaleBias");
    let (ox, oy) = (round_even(sb[2] * t.w as f64), round_even(sb[3] * t.h as f64));
    let mut heights = vec![0u16; v * v];
    let mut normals = vec![0u8; v * v * 2];
    let (mut mn, mut mx) = (i32::MAX, i32::MIN);
    for y in 0..v {
        let ty = oy + texel_of(sub, nsub, y) as i64;
        for x in 0..v {
            let tx = ox + texel_of(sub, nsub, x) as i64;
            let hv = ((t.ch(tx, ty, 0) as i32) << 8) | t.ch(tx, ty, 1) as i32;
            heights[y * v + x] = hv as u16;
            normals[(y * v + x) * 2] = t.ch(tx, ty, 2);
            normals[(y * v + x) * 2 + 1] = t.ch(tx, ty, 3);
            mn = mn.min(hv);
            mx = mx.max(hv);
        }
    }
    // Weights.
    let wtex: Vec<i32> = pr.array("WeightmapTextures").unwrap_or(&[]).iter().filter_map(Value::as_object).collect();
    let wsb = vec4(pr, "WeightmapScaleBias");
    let mut texels: BTreeMap<usize, Texels> = BTreeMap::new();
    let mut allocs = vec![];
    for a in pr.array("WeightmapLayerAllocations").unwrap_or(&[]).iter().filter_map(Value::as_struct) {
        let li = a.object("LayerInfo").map_or(ObjRef::Null, |i| o.resolve(p, i));
        let layer_name = p.obj_name(li).unwrap_or_else(|| "?".into());
        let layer_path = obj_path_of(p, li);
        let ti = num(a, "WeightmapTextureIndex").unwrap_or(0.0) as usize;
        let ch = num(a, "WeightmapTextureChannel").unwrap_or(0.0) as usize;
        if ti >= wtex.len() {
            continue;
        }
        if let std::collections::btree_map::Entry::Vacant(e) = texels.entry(ti) {
            e.insert(Texels::of(&load_tex(wtex[ti]).with_context(|| format!("weightmap {ti}"))?)?);
        }
        let t = &texels[&ti];
        let (ox, oy) = (round_even(wsb[2] * t.w as f64 - 0.5), round_even(wsb[3] * t.h as f64 - 0.5));
        let mut w = vec![0u8; v * v];
        let mut max = 0;
        for y in 0..v {
            let ty = oy + texel_of(sub, nsub, y) as i64;
            for x in 0..v {
                let val = t.ch(ox + texel_of(sub, nsub, x) as i64, ty, ch.min(3));
                w[y * v + x] = val;
                max = max.max(val);
            }
        }
        allocs.push(Alloc { layer_name, layer_path, weights: w, max, palette: 0 });
    }
    Ok(Some(Comp {
        name: o.name().to_owned(),
        proxy,
        base: (num(pr, "SectionBaseX").unwrap_or(0.0) as i32, num(pr, "SectionBaseY").unwrap_or(0.0) as i32),
        quads,
        sub,
        nsub,
        world,
        heights,
        normals,
        allocs,
        dec_min_z: (mn as f64 - 32768.0) / 128.0,
        dec_max_z: (mx as f64 - 32768.0) / 128.0,
        material: None,
        holes: false,
        collision: None,
    }))
}

fn pick_texture(p: &Provider, scan: &MatScan, layer_base: &str, kind: &str, notes: &mut Vec<String>) -> Option<TexPick> {
    for cand in candidates(layer_base) {
        let mut hits: Vec<&ScanTex> = scan.textures.iter().filter(|t| t.assoc == cand && tex_kind(&t.tex) == kind).collect();
        if hits.is_empty() {
            hits = scan
                .textures
                .iter()
                .filter(|t| {
                    let toks = tokens(&t.tex);
                    tex_kind(&t.tex) == kind && !toks.is_empty() && base_of(toks[..toks.len() - 1].to_vec()) == cand
                })
                .collect();
        }
        if hits.is_empty() {
            continue;
        }
        let rank = |t: &&ScanTex| (if t.qual.is_empty() { 0 } else if t.qual.contains("near") { 1 } else { 2 }, if t.via.starts_with("param") { 0 } else { 1 });
        hits.sort_by_key(rank); // stable, like LINQ OrderBy/ThenBy
        let best = hits[0];
        let Some(r) = best.r.filter(|r| matches!(r, ObjRef::Export { .. })) else { continue };
        let Some(name) = p.obj_name(r) else { continue };
        if cand != layer_base {
            notes.push(format!("{kind}: '{layer_base}' has no own texture; using '{cand}'"));
        }
        return Some(TexPick { name, path: obj_path_of(p, r), via: best.via.clone(), r });
    }
    notes.push(format!("{kind}: no texture found"));
    None
}

fn comp_bounds(cx: &Ctx, c: &Comp) -> (D3, D3) {
    let (mut lo, mut hi) = (D3::new(f64::MAX, f64::MAX, f64::MAX), D3::new(f64::MIN, f64::MIN, f64::MIN));
    for x in [0.0, c.quads as f64] {
        for y in [0.0, c.quads as f64] {
            for z in [c.dec_min_z, c.dec_max_z] {
                let q = gl::pos(c.world.apply(D3::new(x, y, z)).sub(cx.origin));
                lo = lo.min(q);
                hi = hi.max(q);
            }
        }
    }
    (lo, hi)
}

fn bounds_json(cx: &Ctx, comps: &[Comp]) -> J {
    let (mut lo, mut hi) = (D3::new(f64::MAX, f64::MAX, f64::MAX), D3::new(f64::MIN, f64::MIN, f64::MIN));
    let (mut ulo, mut uhi) = (lo, hi);
    for c in comps {
        let (a, b) = comp_bounds(cx, c);
        lo = lo.min(a);
        hi = hi.max(b);
        for q in [c.world.apply(D3::new(0.0, 0.0, c.dec_min_z)), c.world.apply(D3::new(c.quads as f64, c.quads as f64, c.dec_max_z))] {
            ulo = ulo.min(q);
            uhi = uhi.max(q);
        }
    }
    json!({"min": gl::arr(lo, 3), "max": gl::arr(hi, 3), "ue_cm": {"min": gl::arr(ulo, 0), "max": gl::arr(uhi, 0)}})
}

/// Bilinear resample (clamped), hlconv `Resample`.
fn resample(s: &Rgba, w: u32, h: u32) -> Rgba {
    let mut o = Rgba::new(w, h);
    let (sw, sh) = (s.w as usize, s.h as usize);
    o.d.par_chunks_mut(w as usize * 4).enumerate().for_each(|(y, row)| {
        let fy = ((y as f64 + 0.5) * sh as f64 / h as f64 - 0.5).max(0.0);
        let y0 = (fy as usize).min(sh - 1);
        let y1 = (y0 + 1).min(sh - 1);
        let ty = fy - y0 as f64;
        for x in 0..w as usize {
            let fx = ((x as f64 + 0.5) * sw as f64 / w as f64 - 0.5).max(0.0);
            let x0 = (fx as usize).min(sw - 1);
            let x1 = (x0 + 1).min(sw - 1);
            let tx = fx - x0 as f64;
            for c in 0..4 {
                let px = |xx: usize, yy: usize| s.d[(yy * sw + xx) * 4 + c] as f64;
                let v = (px(x0, y0) * (1.0 - tx) + px(x1, y0) * tx) * (1.0 - ty) + (px(x0, y1) * (1.0 - tx) + px(x1, y1) * tx) * ty;
                row[x * 4 + c] = (v + 0.5).clamp(0.0, 255.0) as u8;
            }
        }
    });
    o
}

/// Decode → fit to LAYER_TEX_SIZE² → mips → BC1 sRGB (`d`), BC5 (`n`) or BC3 linear RGBA (`m`,
/// packed masks: G roughness, B AO, A height). Returns KTX2 bytes.
pub fn layer_texture(p: &Provider, job: &LayerTexJob) -> Result<Vec<u8>> {
    let t = texture::decode_object(p, &Object::load_ref(p, job.r)?)?;
    let srgb = job.kind == "d";
    let size = tex_size(job.kind);
    let mut img = tex_export::decode_rgba(&t)?;
    while img.w > size && img.h > size && img.w / 2 >= size && img.h / 2 >= size {
        img = bcn::half(&img, srgb);
    }
    if img.w != size || img.h != size {
        img = resample(&img, size, size);
    }
    let mut chain = bcn::mips(img, srgb);
    if job.kind == "m" {
        let levels: Vec<Vec<u8>> = chain.iter().map(|l| bcn::encode(l, Kind::Bc3)).collect();
        return ktx2::write(VkFormat::Bc3Unorm, size, size, &levels);
    }
    let (fmt, levels) = if srgb {
        for l in &mut chain {
            for a in l.d.iter_mut().skip(3).step_by(4) {
                *a = 255;
            }
        }
        (VkFormat::Bc1RgbaSrgb, chain.iter().map(|l| bcn::encode(l, Kind::Bc1)).collect::<Vec<_>>())
    } else {
        let levels = chain
            .iter()
            .map(|l| {
                let r = bcn::encode(l, Kind::Bc4R);
                let mut g_img = Rgba::new(l.w, l.h);
                for i in 0..(l.w * l.h) as usize {
                    g_img.d[i * 4] = l.d[i * 4 + 1];
                }
                let g = bcn::encode(&g_img, Kind::Bc4R);
                let mut o = vec![0u8; r.len() * 2];
                for b in 0..r.len() / 8 {
                    o[b * 16..b * 16 + 8].copy_from_slice(&r[b * 8..b * 8 + 8]);
                    o[b * 16 + 8..b * 16 + 16].copy_from_slice(&g[b * 8..b * 8 + 8]);
                }
                o
            })
            .collect();
        (VkFormat::Bc5Unorm, levels)
    };
    ktx2::write(fmt, size, size, &levels)
}

// ---------------------------------------------------------------------------
// Layer shading (WP-C, docs/research/render-gap-analysis.md §2.6)
// ---------------------------------------------------------------------------

/// The shading sidecar next to `terrain.json`, written lazily for tiers that already have one
/// (`RtWorld::ensure_terrain_shading`), so no cache format bump is needed.
pub const SHADING_FILE: &str = "terrain_shading.json";
/// Bump when [`shading`]'s output changes: older sidecars are rewritten.
/// 4 (RC32): blend functions (`blend_b` / `blend_mask`), `MF_OL_FF_Moss_A` for the forest floor.
pub const SHADING_VERSION: u64 = 4;

/// Kit-derived layer table (see its `_doc`).
const LAYER_TABLE: &str = include_str!("terrain_layers.json");

/// A layer function's roles: role → (parameter name, kit default).
type FnRoles = HashMap<String, (String, J)>;

#[derive(serde::Deserialize)]
struct LayerTable {
    masters: HashMap<String, Vec<(String, String, String)>>,
    functions: HashMap<String, FnRoles>,
}

/// A blend function's input (`blend_a` / `blend_b`): the layer function feeding it, when the
/// table knows that function.
fn blend_input<'t>(table: &'t LayerTable, f: &FnRoles, role: &str) -> Option<(&'t str, &'t FnRoles)> {
    let (_, d) = f.get(role)?;
    let (name, roles) = table.functions.get_key_value(d.as_str()?)?;
    Some((name.as_str(), roles))
}

fn layer_table() -> &'static LayerTable {
    static T: std::sync::OnceLock<LayerTable> = std::sync::OnceLock::new();
    T.get_or_init(|| serde_json::from_str(LAYER_TABLE).expect("terrain_layers.json"))
}

/// A landscape material instance chain: its master and every override (child first wins), keys
/// lowercased and trimmed (HL's names carry stray spaces: `Dirt SRO `).
#[derive(Default)]
struct Overrides {
    master: String,
    scalars: HashMap<String, f64>,
    vectors: HashMap<String, [f64; 3]>,
    textures: HashMap<String, ObjRef>,
    /// Textures the chain references, by object name (the defaults' source).
    referenced: HashMap<String, ObjRef>,
}

fn pkey(s: &str) -> String {
    s.trim().to_lowercase()
}

fn overrides(p: &Provider, r: ObjRef) -> Overrides {
    let mut o = Overrides::default();
    let mut cur = Object::load_ref(p, r).ok();
    let refs = |o: &mut Overrides, ob: &Object, list: &[Value]| {
        for v in list {
            if let Some(i) = v.as_object() {
                let tr = ob.resolve(p, i);
                if let Some(n) = p.obj_name(tr) {
                    o.referenced.entry(pkey(&n)).or_insert(tr);
                }
            }
        }
    };
    for _ in 0..8 {
        let Some(ob) = cur.take() else { break };
        let chain = p.class_chain(&ob.header, ob.index);
        let native = chain.last().cloned().unwrap_or_default();
        if native.starts_with("MaterialInstance") || native == "LandscapeMaterialInstanceConstant" {
            for v in ob.props.array("ScalarParameterValues").unwrap_or(&[]) {
                let Value::Struct { props: pv, .. } = v else { continue };
                if let (Some(n), Some(x)) = (param_name(pv), pv.f32("ParameterValue")) {
                    o.scalars.entry(pkey(&n)).or_insert(x as f64);
                }
            }
            for v in ob.props.array("VectorParameterValues").unwrap_or(&[]) {
                let Value::Struct { props: pv, .. } = v else { continue };
                if let (Some(n), Some(c)) = (param_name(pv), pv.get("ParameterValue").and_then(Value::as_linear_color)) {
                    o.vectors.entry(pkey(&n)).or_insert([c[0] as f64, c[1] as f64, c[2] as f64]);
                }
            }
            for v in ob.props.array("TextureParameterValues").unwrap_or(&[]) {
                let Value::Struct { props: pv, .. } = v else { continue };
                let Some(n) = param_name(pv) else { continue };
                let tr = pv.object("ParameterValue").map_or(ObjRef::Null, |i| ob.resolve(p, i));
                if tr != ObjRef::Null {
                    o.textures.entry(pkey(&n)).or_insert(tr);
                }
            }
            refs(&mut o, &ob, ob.props.array("CachedReferencedTextures").unwrap_or(&[]));
            let parent = ob.props.object("Parent").map_or(ObjRef::Null, |i| ob.resolve(p, i));
            cur = Object::load_ref(p, parent).ok();
        } else if native == "Material" {
            o.master = ob.name().to_owned();
            let list = ob.props.array("ReferencedTextures").or_else(|| ob.props.strukt("CachedExpressionData").and_then(|c| c.array("ReferencedTextures"))).unwrap_or(&[]);
            refs(&mut o, &ob, list);
        }
    }
    o
}

/// An exported terrain's layer shading, in memory.
pub struct Shading {
    json: J,
    pub jobs: Vec<LayerTexJob>,
}

impl Shading {
    /// The sidecar JSON: `layers_dir` and texture file names by `stem` (as [`Terrain::json`]).
    pub fn json(&self, layers_dir: &str, stem: impl Fn(&LayerTexJob) -> String) -> J {
        let mut j = self.json.clone();
        j["layers_dir"] = json!(layers_dir);
        let files: HashMap<(String, &str), String> = self.jobs.iter().map(|jb| ((jb.name.clone(), jb.kind), layer_tex_file(&stem(jb), jb.kind))).collect();
        if let Some(ls) = j["layers"].as_object_mut() {
            for l in ls.values_mut() {
                rewrite_layer_files(l, &files);
            }
        }
        j
    }
}

/// Texture object names → pool file names in one sidecar layer entry, its nested `blend_b`
/// (RC32 blend functions) and its `blend_mask.texture` (kind `m`).
fn rewrite_layer_files(l: &mut J, files: &HashMap<(String, &str), String>) {
    for (field, kind) in [("diffuse", "d"), ("normal", "n"), ("mask", "m"), ("far_diffuse", "d"), ("far_normal", "n"), ("far_mask", "m")] {
        if let Some(n) = l[field].as_str().map(str::to_owned) {
            l[field] = files.get(&(n, kind)).map_or(J::Null, |f| json!(f));
        }
    }
    if l["blend_b"].is_object() {
        rewrite_layer_files(&mut l["blend_b"], files);
    }
    if let Some(n) = l["blend_mask"]["texture"].as_str().map(str::to_owned) {
        l["blend_mask"]["texture"] = files.get(&(n, "m")).map_or(J::Null, |f| json!(f));
    }
}

/// HL's per-layer shading for an exported `terrain.json`: for each paint layer, the parameters
/// and textures of the layer's material function in its landscape master (kit table), with the
/// instance chain's overrides. Layers the table doesn't know are left out (the client keeps the
/// plain splat for them).
pub fn shading(p: &Provider, terrain: &J) -> Result<Shading> {
    let table = layer_table();
    let mats: Vec<String> = terrain["materials"].as_array().into_iter().flatten().filter_map(|m| m.as_str().map(str::to_owned)).collect();
    let main = mats.iter().find(|m| !m.to_lowercase().contains("_hole")).or(mats.first()).context("terrain.json has no landscape material")?;
    let h = p.header_by_path(main)?;
    let idx = h.main_export().context("landscape material has no main export")?;
    let ov = overrides(p, ObjRef::Export { pkg: h.id, index: idx as u32 });
    let master = ov.master.trim_end_matches("_Hole").to_owned();
    // A master the table doesn't know: an empty sidecar (plain splat), not retried every load.
    let rows: &[(String, String, String)] = table.masters.get(&master).map_or(&[], Vec::as_slice);
    let mut jobs: Vec<LayerTexJob> = vec![];
    let mut layers = serde_json::Map::new();
    let mut unknown = vec![];
    for l in terrain["layers"].as_array().into_iter().flatten() {
        let (Some(name), Some(kind)) = (l["name"].as_str(), l["kind"].as_str()) else { continue };
        if kind == "visibility" {
            continue;
        }
        // The master's LayerName is the layer info object's `LayerName` (`ML_OL_Grass_COAST_LayerInfo`
        // → `Grass`); the derived `key` stands in when the package can't be read.
        let layer_name = l["path"]
            .as_str()
            .and_then(|path| p.header_by_path(path).ok())
            .and_then(|lh| lh.main_export().map(|i| (lh.id, i)))
            .and_then(|(pkg, i)| Object::load_ref(p, ObjRef::Export { pkg, index: i as u32 }).ok())
            .and_then(|o| o.props.name("LayerName").map(str::to_owned));
        let cands = [layer_name.as_deref(), l["key"].as_str(), Some(name)];
        let Some((_, blend, func)) = cands.iter().flatten().find_map(|c| rows.iter().find(|(n, _, _)| n.eq_ignore_ascii_case(c))) else {
            unknown.push(name.to_owned());
            continue;
        };
        let Some(f) = table.functions.get(func) else {
            unknown.push(name.to_owned());
            continue;
        };
        let scalar = |f: &FnRoles, role: &str| -> Option<f64> {
            let (n, d) = f.get(role)?;
            Some(ov.scalars.get(&pkey(n)).copied().unwrap_or_else(|| d.as_f64().unwrap_or(0.0)))
        };
        let mut texture = |f: &FnRoles, role: &str, kind: &'static str| -> Option<String> {
            let (n, d) = f.get(role)?;
            let r = ov.textures.get(&pkey(n)).copied().or_else(|| d.as_str().and_then(|d| ov.referenced.get(&pkey(d)).copied()))?;
            if !matches!(r, ObjRef::Export { .. }) {
                return None;
            }
            let tname = p.obj_name(r)?;
            if !jobs.iter().any(|j| j.name.eq_ignore_ascii_case(&tname) && j.kind == kind) {
                jobs.push(LayerTexJob { name: tname.clone(), r, kind });
            }
            Some(tname)
        };
        // One function's entry (its tiers, scalars and textures with the chain's overrides).
        let mut entry_for = |func: &str, f: &FnRoles| -> J {
            let tint = f.get("tint").map(|(n, d)| {
                ov.vectors.get(&pkey(n)).copied().unwrap_or_else(|| {
                    let a: Vec<f64> = d.as_array().into_iter().flatten().filter_map(J::as_f64).collect();
                    [a.first().copied().unwrap_or(1.0), a.get(1).copied().unwrap_or(1.0), a.get(2).copied().unwrap_or(1.0)]
                })
            });
            json!({
                "function": func,
                "blend": blend,
                "tile": scalar(f, "tile"),
                "tile_low": scalar(f, "tile_low"),
                "tile_lowest": scalar(f, "tile_lowest"),
                "mid_fade_cm": scalar(f, "mid_fade"),
                "far_fade_cm": scalar(f, "far_fade"),
                "normal_intensity": scalar(f, "ni"),
                "normal_intensity_low": scalar(f, "ni_low"),
                "normal_intensity_lowest": scalar(f, "ni_lowest"),
                "rough": scalar(f, "rough"),
                "height_strength": scalar(f, "height_strength"),
                "mid_low": f.contains_key("mid_low"),
                "mask_uv0": f.contains_key("mask_uv0"),
                "tint": tint,
                "diffuse": texture(f, "diffuse", "d"),
                "normal": texture(f, "normal", "n"),
                "mask": texture(f, "mask", "m"),
                "far_diffuse": texture(f, "far_diffuse", "d"),
                "far_normal": texture(f, "far_normal", "n"),
                "far_mask": texture(f, "far_mask", "m"),
            })
        };
        // RC32: a blend function (`MF_OL_MossLeavesBlend_A`) mixes two layer functions of the
        // master by a noise mask: its entry is the first function's, the second nested as
        // `blend_b`, the mask as `blend_mask` (the share of `blend_b`).
        let entry = match (blend_input(table, f, "blend_a"), blend_input(table, f, "blend_b")) {
            (Some((fa, ra)), Some((fb, rb))) => {
                let mut e = entry_for(fa, ra);
                e["blend_b"] = entry_for(fb, rb);
                e["blend_mask"] = json!({
                    "texture": texture(f, "blend_mask", "m"),
                    "tile": scalar(f, "blend_mask_tile").unwrap_or(0.1),
                    "contrast": scalar(f, "blend_mask_contrast").unwrap_or(0.0),
                    "offset": scalar(f, "blend_mask_offset").unwrap_or(0.0),
                });
                e["function"] = json!(func);
                e
            }
            _ => entry_for(func, f),
        };
        layers.insert(name.to_owned(), entry);
    }
    let global = |n: &str, d: f64| ov.scalars.get(&pkey(n)).copied().unwrap_or(d);
    let json = json!({
        "format": 1,
        "version": SHADING_VERSION,
        "source": terrain["source"],
        "master": master,
        "layers_dir": "terrain_layers",
        "global": {
            "blend_distance_cm": global("Global_Tiling_Ratio_Blend_Distance", 6144.0),
            "blend_power": global("Global_Tiling_Ratio_Blend_Power", 5.0),
        },
        "layers": layers,
        "unknown_layers": unknown,
    });
    Ok(Shading { json, jobs })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layer_table_parses() {
        let t = layer_table();
        let hw = &t.masters["M_OL_HW"];
        let dirt = hw.iter().find(|r| r.0 == "Dirt").expect("Dirt");
        assert_eq!(dirt.1, "height");
        let f = &t.functions[&dirt.2];
        assert_eq!(f["tile"].0, "Dirt Tile");
        assert!((f["tile_low"].1.as_f64().unwrap() - 0.1).abs() < 1e-6);
        assert_eq!(f["mask"].1.as_str(), Some("T_OL_Dirt_SRO"));
    }

    /// RC32 (Forbidden Forest floor): `M_OL_FF`'s Moss_A / Forest_Ivy are the moss-leaves blend
    /// of the kit's `MF_OL_FF_Moss_A` and `MF_OL_DeadGrassLeaves_A` by the `T_GlassNoise_D` mask;
    /// the noise is never an albedo.
    #[test]
    fn forest_moss_is_a_blend_of_moss_and_leaves() {
        let t = layer_table();
        let ff = &t.masters["M_OL_FF"];
        for layer in ["Moss_A", "Forest_Ivy"] {
            let row = ff.iter().find(|r| r.0 == layer).expect(layer);
            assert_eq!(row.2, "MF_OL_MossLeavesBlend_A");
        }
        let b = &t.functions["MF_OL_MossLeavesBlend_A"];
        assert!(b.get("diffuse").is_none(), "the blend mask must not stand in for an albedo");
        let (fa, ra) = blend_input(t, b, "blend_a").expect("Moss input");
        let (fb, _) = blend_input(t, b, "blend_b").expect("Leaves input");
        assert_eq!((fa, fb), ("MF_OL_FF_Moss_A", "MF_OL_DeadGrassLeaves_A"));
        assert_eq!(b["blend_mask"].1.as_str(), Some("T_GlassNoise_D"));
        assert!((b["blend_mask_tile"].1.as_f64().unwrap() - 0.1).abs() < 1e-6);
        assert_eq!(ra["diffuse"].1.as_str(), Some("Moss_Albedo"));
        assert_eq!(ra["normal"].1.as_str(), Some("T_HM_Moss_N"));
        assert_eq!(ra["mask"].1.as_str(), Some("T_Sanc_BIO_Moss_03_MROH"));
        assert!((ra["tile"].1.as_f64().unwrap() - 0.05).abs() < 1e-6);
        assert!(ra.contains_key("mid_low"));
        assert!(blend_input(t, ra, "blend_a").is_none());
    }

    /// The sidecar's object-name → pool-file rewrite reaches a blend's nested entry and its mask.
    #[test]
    fn sidecar_rewrite_reaches_blend_entries() {
        let mut l = json!({
            "diffuse": "Moss_Albedo", "normal": null, "mask": "T_Sanc_BIO_Moss_03_MROH",
            "blend_b": {"diffuse": "T_OL_DeadGrassLeaves_D", "far_diffuse": null},
            "blend_mask": {"texture": "T_GlassNoise_D", "tile": 0.1, "contrast": 0.0, "offset": -0.05}
        });
        let files: HashMap<(String, &str), String> = [
            (("Moss_Albedo".to_owned(), "d"), "moss_albedo__tl1024_d.ktx2".to_owned()),
            (("T_Sanc_BIO_Moss_03_MROH".to_owned(), "m"), "t_sanc__tl512_m.ktx2".to_owned()),
            (("T_OL_DeadGrassLeaves_D".to_owned(), "d"), "leaves__tl1024_d.ktx2".to_owned()),
            (("T_GlassNoise_D".to_owned(), "m"), "noise__tl512_m.ktx2".to_owned()),
        ]
        .into_iter()
        .collect();
        rewrite_layer_files(&mut l, &files);
        assert_eq!(l["diffuse"], json!("moss_albedo__tl1024_d.ktx2"));
        assert_eq!(l["mask"], json!("t_sanc__tl512_m.ktx2"));
        assert_eq!(l["blend_b"]["diffuse"], json!("leaves__tl1024_d.ktx2"));
        assert!(l["blend_b"]["far_diffuse"].is_null());
        assert_eq!(l["blend_mask"]["texture"], json!("noise__tl512_m.ktx2"));
        assert!((l["blend_mask"]["offset"].as_f64().unwrap() + 0.05).abs() < 1e-9);
    }

    #[test]
    fn keys_and_bases() {
        assert_eq!(layer_key("ML_OL_Grass_Dark_A_COAST_LayerInfo"), "Grass_Dark_A");
        assert_eq!(layer_key("ML_OL_Dirt_COAST_LayerInfo"), "Dirt");
        assert_eq!(base_of(tokens("Grass_Dark_A")), "grassdark");
        assert_eq!(base_of(tokens("T_OL_Dirt")), "dirt");
        // s = min(v / sub_quads, num_sub - 1), matching hlconv's TexelOf exactly: the
        // shared edge vertex (v = sub_quads) resolves to the *second* subsection's first
        // texel (64), not the first subsection's last texel (63).
        assert_eq!(texel_of(63, 2, 63), 64);
        assert_eq!(texel_of(63, 2, 64), 65);
        assert_eq!(texel_of(63, 2, 126), 127);
    }
}

/// The physical material a landscape layer info object carries (`PhysMaterial`), by short name
/// (`DA_Dirt_PPM` -> `Dirt`): what HL's footsteps/impacts pick their surface from. `path` is the
/// layer's `path` in terrain.json.
pub fn layer_physmat(p: &Provider, path: &str) -> Option<String> {
    let lh = p.header_by_path(path).ok()?;
    let i = lh.main_export()?;
    let o = Object::load_ref(p, ObjRef::Export { pkg: lh.id, index: i as u32 }).ok()?;
    let r = o.resolve(p, o.props.object("PhysMaterial")?);
    let n = p.obj_name(r)?;
    Some(n.strip_prefix("DA_").unwrap_or(&n).strip_suffix("_PPM").map(str::to_owned).unwrap_or(n))
}
