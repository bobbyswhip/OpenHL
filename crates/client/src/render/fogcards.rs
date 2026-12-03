//! HL's local mood layers (audit item #4, docs/research/missed-details.md): light-shaft cards
//! (`BP_Godrays` → `VFX_MM_Godrays`), fog sheets (`BP_FogSheet` → `VFX_MM_FogSheet`) and sky cards
//! (`BP_SkyCard` → `MM_SkyCard`).
//!
//! The exporter already places these blueprints' meshes as tier instances with their material
//! instance (`VFX_MI_Godrays1` on `VFX_SM_FlatPlane_01`, …), but nothing drew them as HL does:
//! - the godray plane is a 1 cm quad that `VFX_MM_Godrays` stretches with world-position offset
//!   (`SplineThicken` across the view, `Length` along the card's bitangent): drawn as a mesh it
//!   has no area;
//! - the generic material path has no port of either master's opacity graph.
//!
//! Each blueprint's construction script makes a dynamic material instance and sets its
//! parameters from the actor's variables (`BP_Godrays`: `CreateDynamicMaterialInstance` +
//! `Set{Scalar,Vector,Texture}ParameterValue` for width, Length, color, Brightness, fadedistance,
//! speed, random, …). Those per-actor variables are extracted with every placement
//! (`look/moodcards.json`, [`DATA_VERSION`]) and matched to the spawned parts by position.
//!
//! Runtime: parts whose material's master is one of the ported ones get a [`FogCardMaterial`]
//! (`fogcards.wgsl`, a node-for-node port of the kit graphs; see the shader header) in place of
//! their generic `StandardMaterial`. Sky cards (unlit opaque HDR texture × Brightness) keep a
//! `StandardMaterial` with HL's values. `OPENHL_FOGCARDS=0` = off.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use bevy::{
    asset::uuid_handle,
    camera::visibility::{NoFrustumCulling, VisibilityRange},
    gltf::GltfMaterialName,
    mesh::MeshVertexBufferLayoutRef,
    pbr::{MaterialPipeline, MaterialPipelineKey},
    prelude::*,
    render::render_resource::{AsBindGroup, RenderPipelineDescriptor, ShaderType, SpecializedMeshPipelineError},
    shader::ShaderRef,
};
use serde::{Deserialize, Serialize};

use super::ppv::PpVal;

pub const DATA_FILE: &str = "moodcards.json";
/// v3: struct / map variables flattened (`Var.Field`, `Var[Key].Field`; BP struct field names
/// without their `_N_<GUID>` suffix), plus HL's ground-fog time-of-day curves.
pub const DATA_VERSION: u32 = 3;

/// HL's `D_EnvironmentalGlobals_Vars` curves the ground fog reads (x = hour of day; the vars'
/// `NormalizedTime` is hours, cf. `C_NormalizedTOD` 0..24 → 0..1):
/// - `Surface Fog IntensityTOD` = `C_SurfaceFogIntensity`, clamped 0..1 (`ClampMinMax`);
/// - `FogVolExtinctionScaleMOD` = `C_FogVolExtinctionScale_MOD` ("extinction scale over TOD").
pub const FOG_CURVES: &[(&str, &str)] = &[
    ("surface_fog_tod", "/GlobalLightRig/FogVolumes/C_SurfaceFogIntensity"),
    ("fog_vol_extinction_mod", "/GlobalLightRig/FogVolumes/C_FogVolExtinctionScale_MOD"),
];

/// Blueprint classes whose per-actor variables are extracted.
pub const CARD_CLASSES: &[&str] = &["BP_Godrays_C", "BP_FogSheet_C", "BP_AnteFogSheet_C", "BP_SkyCard_C", "BP_FakeFog_A_C", "BP_GroundFog_C", "BP_NoiseFogSimple_C"];

/// One placed mood blueprint.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Card {
    pub class: String,
    pub level: String,
    pub name: String,
    /// UE world location of the actor's root (cm).
    pub pos_ue: [f64; 3],
    /// The actor's variables (CDO defaults overlaid by the instance), objects as paths.
    pub vars: BTreeMap<String, PpVal>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CardData {
    pub version: u32,
    pub build: String,
    pub cards: Vec<Card>,
    /// [`FOG_CURVES`] by role.
    #[serde(default)]
    pub curves: BTreeMap<String, crate::daynight::curves::Curve>,
}

/// A BP struct field's display name: `FogDensity_13_9F57…` → `FogDensity`.
pub fn bp_field_name(n: &str) -> &str {
    let mut parts = n.rsplitn(3, '_');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(guid), Some(idx), Some(base)) if guid.len() == 32 && guid.bytes().all(|b| b.is_ascii_hexdigit()) && !idx.is_empty() && idx.bytes().all(|b| b.is_ascii_digit()) => base,
        _ => n,
    }
}

// ---------------------------------------------------------------------------
// Extraction
// ---------------------------------------------------------------------------

#[cfg(not(target_arch = "wasm32"))]
mod extract_impl {
    use std::collections::{BTreeMap, BTreeSet};

    use anyhow::Result;
    use hlassets::{
        decode::{
            level::{Gatherer, Options},
            math::{D3, Xf},
        },
        locate,
        props::Value,
        provider::Provider,
        zen::ObjRef,
    };

    use super::{CARD_CLASSES, Card, CardData, DATA_VERSION, PpVal};

    fn var_val(p: &Provider, o: &hlassets::zen::Object, v: &Value) -> Option<PpVal> {
        Some(match v {
            Value::Float(x) => PpVal::F(*x),
            Value::Double(x) => PpVal::F(*x as f32),
            Value::Int(x) => PpVal::F(*x as f32),
            Value::Byte(x) => PpVal::F(*x as f32),
            Value::Bool(b) => PpVal::F(*b as u8 as f32),
            Value::Vector4(v) | Value::LinearColor(v) => PpVal::V(*v),
            Value::Vector(v) => PpVal::V([v[0], v[1], v[2], 0.0]),
            Value::Name(n) => PpVal::S(n.clone()),
            Value::Object(i) => match o.resolve(p, *i) {
                ObjRef::Null => return None,
                r => PpVal::S(p.obj_package_path(r).or_else(|| p.obj_name(r)).unwrap_or_default()),
            },
            Value::SoftObject { path, .. } => PpVal::S(path.clone()),
            Value::Struct { props, .. } if props.get("InitialSeed").is_some() => PpVal::F(props.i32("InitialSeed").unwrap_or(0) as f32),
            _ => return None,
        })
    }

    /// One level of a struct variable's scalar fields as `<at>.<Field>`.
    fn flatten(p: &Provider, o: &hlassets::zen::Object, at: &str, props: &hlassets::props::Properties, vars: &mut BTreeMap<String, PpVal>) {
        for f in &props.0 {
            if let Some(v) = var_val(p, o, &f.value) {
                vars.insert(format!("{at}.{}", super::bp_field_name(&f.name)), v);
            }
        }
    }

    /// A `CurveFloat` package's rich-curve keys.
    fn read_curve(p: &Provider, pkg: &str) -> Result<crate::daynight::curves::Curve> {
        use crate::daynight::curves::{Curve, Interp, Key};
        use anyhow::Context;
        let h = p.header_by_path(pkg).with_context(|| pkg.to_owned())?;
        let leaf = pkg.rsplit('/').next().unwrap_or(pkg);
        let i = (0..h.exports.len()).find(|&i| h.exports[i].name.eq_ignore_ascii_case(leaf)).unwrap_or(0);
        let o = hlassets::zen::Object::load(p, h.clone(), i)?;
        let keys = o
            .props
            .strukt("FloatCurve")
            .and_then(|c| c.array("Keys"))
            .unwrap_or(&[])
            .iter()
            .filter_map(Value::as_struct)
            .map(|k| {
                let f = |n: &str| k.f32(n).unwrap_or(0.0);
                let interp = match k.name("InterpMode").unwrap_or("RCIM_Cubic").rsplit("::").next().unwrap_or("") {
                    "RCIM_Linear" => Interp::Linear,
                    "RCIM_Constant" => Interp::Constant,
                    _ => Interp::Cubic,
                };
                Key(f("Time"), f("Value"), f("ArriveTangent"), f("LeaveTangent"), interp)
            })
            .collect::<Vec<_>>();
        anyhow::ensure!(!keys.is_empty(), "{pkg}: no curve keys");
        Ok(Curve { asset: pkg.to_owned(), keys })
    }

    pub fn extract(p: &Provider, build_id: &str) -> Result<CardData> {
        let rt = hlassets::export::world::rt_dir(&locate::cache_dir(build_id)?)?;
        let (ix, _) = hlassets::worldindex::load_or_build(p, build_id, &rt.join("index.json"), false)?;
        let mut levels = BTreeSet::new();
        for r in &ix.regions {
            for l in r.detail.iter().chain(&r.proxy).chain(&r.objects_only).chain(r.seasonal.values().flatten()) {
                levels.insert(l.trim_end_matches(".umap").to_owned());
            }
        }
        let hints = ix.hints().into_iter().map(|(k, v)| (k.to_ascii_lowercase(), v)).collect();
        let cards = extract_levels(p, &levels, hints);
        let mut curves = BTreeMap::new();
        for (role, pkg) in super::FOG_CURVES {
            match read_curve(p, pkg) {
                Ok(c) => {
                    curves.insert((*role).to_owned(), c);
                }
                Err(e) => eprintln!("fogcards: {e:#}"),
            }
        }
        Ok(CardData { version: DATA_VERSION, build: build_id.to_owned(), cards, curves })
    }

    /// The mood-card placements (with their actor variables) of `levels`.
    pub fn extract_levels(p: &Provider, levels: &BTreeSet<String>, hints: std::collections::HashMap<String, String>) -> Vec<Card> {
        let mut g = Gatherer::new(p, Options { world_mode: true, radius_cm: None, origin: D3::new(0.0, 0.0, 0.0), no_placement: false });
        g.streamer_hints = hints;
        let mut cards = vec![];
        let mut seen = BTreeSet::new();
        for level in levels {
            if !seen.insert(level.to_ascii_lowercase()) {
                continue;
            }
            let Ok(h) = p.header_by_path(level) else { continue };
            let hits: Vec<(usize, String)> = (0..h.exports.len())
                .filter(|&i| !h.exports[i].is_template() && h.exports[i].data_offset != u64::MAX)
                .map(|i| (i, p.class_name(&h, i)))
                .filter(|(_, c)| CARD_CLASSES.contains(&c.as_str()))
                .collect();
            if hits.is_empty() {
                continue;
            }
            let placement = g.resolve_placement(&h.path, 0);
            for (i, class) in hits {
                let r = ObjRef::Export { pkg: h.id, index: i as u32 };
                let Some(root) = g.prop_obj(r, "RootComponent").filter(|r| matches!(r, ObjRef::Export { .. })) else { continue };
                let w = Xf::compose(g.component_level_xf(root, 0), placement);
                let mut vars = BTreeMap::new();
                // Archetype first, instance last: struct fields are delta-serialized per field.
                for o in g.chain(r).iter().rev() {
                    for pr in &o.props.0 {
                        if let Some(v) = var_val(p, o, &pr.value) {
                            vars.insert(pr.name.clone(), v);
                            continue;
                        }
                        match &pr.value {
                            Value::Struct { props, .. } => flatten(p, o, &pr.name, props, &mut vars),
                            Value::Map(entries) => {
                                for (k, v) in entries {
                                    let key = match k {
                                        Value::Name(n) | Value::Str(n) => n.clone(),
                                        Value::Int(i) => i.to_string(),
                                        Value::Byte(b) => b.to_string(),
                                        _ => continue,
                                    };
                                    let at = format!("{}[{key}]", pr.name);
                                    match v {
                                        Value::Struct { props, .. } => flatten(p, o, &at, props, &mut vars),
                                        v => {
                                            if let Some(v) = var_val(p, o, v) {
                                                vars.insert(at, v);
                                            }
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                let name = g.obj(r).map(|o| o.name().to_owned()).unwrap_or_default();
                cards.push(Card { class, level: h.path.clone(), name, pos_ue: w.t.arr(), vars });
            }
        }
        cards
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use extract_impl::{extract, extract_levels};

/// `OPENHL_DUNGEON_MOODCARDS=0`: a separate world's (a dungeon's) mood cards keep their material
/// instance values only (pre-RC45-fix: `moodcards.json` holds the Overland's placements, so no
/// dungeon card ever matched its blueprint and every fog sheet drew with the MI's defaults).
fn dungeon_cards_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_DUNGEON_MOODCARDS").is_ok_and(|v| v.trim() == "0" || v.trim().eq_ignore_ascii_case("off")))
}

/// The detail levels a separate world's `index.json` lists (its regions' `detail`).
pub fn world_levels(index_json: &[u8]) -> std::collections::BTreeSet<String> {
    let v: serde_json::Value = serde_json::from_slice(index_json).unwrap_or_default();
    v["regions"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|r| r["detail"].as_array().into_iter().flatten())
        .filter_map(|l| l.as_str())
        .map(|l| l.trim_end_matches(".umap").to_owned())
        .collect()
}

/// Opens the install, extracts and writes [`DATA_FILE`]; returns its path.
#[cfg(not(target_arch = "wasm32"))]
pub fn run() -> Result<PathBuf> {
    run_data().map(|(f, _)| f)
}

/// [`run`], also handing back the placements it wrote.
#[cfg(not(target_arch = "wasm32"))]
fn run_data() -> Result<(PathBuf, CardData)> {
    use anyhow::Context;
    let install = hlassets::locate::find_install()?;
    let p = crate::world::direct::shared_provider()?; // one provider for every first-run extractor (one install index, one bounded header cache)
    let data = extract(&p, &install.build_id)?;
    let dir = hlassets::locate::cache_dir(&install.build_id)?.join("look");
    std::fs::create_dir_all(&dir).context("look cache dir")?;
    // HL's ground-fog noise volume (render::groundfog), next to the placements it serves.
    if let Err(e) = super::groundfog::export_noise(&p, &dir) {
        eprintln!("fogcards: ground fog noise: {e:#}");
    }
    // Written whole then renamed: `ppv::run` (the look extraction) writes the same file on a
    // fresh cache, and a reader must never see half of either.
    let f = dir.join(DATA_FILE);
    let tmp = dir.join(format!("{DATA_FILE}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec_pretty(&data)?)?;
    std::fs::rename(&tmp, &f)?;
    Ok((f, data))
}

/// Placements extracted during this run (a fresh cache), taken up by [`FogCardsPlugin`] and
/// `render::groundfog` as soon as they land ([`hotswap`]).
static FRESH: std::sync::OnceLock<Arc<CardData>> = std::sync::OnceLock::new();

/// The placements this run extracted, once written (`None` before, or with [`hotswap`] off).
pub fn fresh() -> Option<Arc<CardData>> {
    FRESH.get().cloned()
}

/// `OPENHL_MOODCARDS_HOTSWAP=0`: a fresh cache's mood-card placements (godray / fog-sheet / sky-card
/// blueprint variables, the ground-fog placements and noise) are used from the next launch only,
/// as rc88. Default: swapped in the moment the background extraction writes them, so a new
/// player's first session has HL's light shafts, fog sheets and ground fog.
pub fn hotswap() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_MOODCARDS_HOTSWAP").is_ok_and(|v| v.trim() == "0" || v.eq_ignore_ascii_case("off")))
}

pub fn load_cached() -> Option<CardData> {
    let root = crate::world::default_root()?.join("cache");
    let f = std::fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|e| e.path().join("look").join(DATA_FILE))
        .filter_map(|f| Some((f.metadata().ok()?.modified().ok()?, f)))
        .max_by_key(|(t, _)| *t)
        .map(|(_, f)| f)?;
    let d: CardData = serde_json::from_slice(&std::fs::read(&f).ok()?).ok()?;
    (d.version == DATA_VERSION).then_some(d)
}

fn load_or_spawn_extract() -> Option<CardData> {
    if let Some(d) = load_cached() {
        return Some(d);
    }
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::Builder::new()
        .name("moodcards-extract".into())
        .spawn(|| {
            let t0 = std::time::Instant::now();
            match run_data() {
                Ok((f, d)) if hotswap() => {
                    info!("fogcards: extracted {} mood-card placements to {} in {:.1} s (swapping them in now)", d.cards.len(), f.display(), t0.elapsed().as_secs_f32());
                    let _ = FRESH.set(Arc::new(d));
                }
                Ok((f, _)) => info!("fogcards: extracted HL's mood-card placements to {} (used from the next launch)", f.display()),
                Err(e) => info!("fogcards: no mood-card placements ({e:#}); material instance values only"),
            }
        })
        .ok();
    None
}

pub fn enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_FOGCARDS").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off")))
}

// ---------------------------------------------------------------------------
// Material
// ---------------------------------------------------------------------------

const SHADER: Handle<Shader> = uuid_handle!("6f1c2d7e-41a9-4b0e-9d3f-2c8a5e7b1f64");

pub const KIND_GODRAY: u32 = 0;
pub const KIND_FOGSHEET: u32 = 1;
/// `M_FakeVolumeFog` (see `fogcards.wgsl`).
pub const KIND_FAKEFOG: u32 = 2;

/// `OPENHL_FAKEFOG=0`: HL's `M_FakeVolumeFog` spheres (`BP_FakeFog_A`: Cairn_Dungeon_8's 16 pit
/// fogs) stay on the generic material path, as before RC45-fix: a flat, unshaded additive shell,
/// two-sided, so standing inside one washed the whole view.
fn fakefog_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_FAKEFOG").is_ok_and(|v| v.trim() == "0" || v.trim().eq_ignore_ascii_case("off")))
}

pub const FLAG_ANIMATED: u32 = 1;
pub const FLAG_TEXTURE_PROFILE: u32 = 2;
pub const FLAG_TEXCOORDS: u32 = 4;
/// VFX_MM_AnteFogSheet: opacity × clamp((HeightMask − world Z) / HeightBlendDist, 0, 1).
pub const FLAG_HEIGHT_MASK: u32 = 8;
/// `OPENHL_GODRAY_DEBUG=1` (dev, RC45 night pass): godray cards draw as flat additive magenta over
/// their whole quad (no profile, fades or noise), to tell "not drawn" from "drawn too faint".
pub const FLAG_DEBUG: u32 = 16;

/// Godray `B` is UE's tangent-space Y (+dP/dV, DirectX convention), the negation of Bevy's /
/// glTF's bitangent `cross(N, T)·w` (−dP/dV). Every HL card's root sits on the forest floor with +V
/// pointing up toward the sun (`VFX_SM_FlatPlane_01`, `HN_AR_Lighting` BP_Godrays10-12: +V y
/// 0.78-0.89), so the unflipped stretch drove each card 37-45 m into the ground (RC45: none showed).
pub const FLAG_UE_BITANGENT: u32 = 32;

/// `OPENHL_GODRAY_UE_BITANGENT=0`: the godray stretch follows Bevy's bitangent as before RC45-light
/// (the cards hang below their roots, inside the terrain).
fn godray_ue_bitangent() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_GODRAY_UE_BITANGENT").is_ok_and(|v| v.trim() == "0" || v.trim().eq_ignore_ascii_case("off")))
}

/// UE `B` (+dP/dV) from a Bevy tangent frame: `−cross(N, T)·w` (the shader's flip, for tests and logs).
pub fn ue_bitangent(n: Vec3, t: Vec4) -> Vec3 {
    -(n.cross(t.truncate()) * t.w).normalize_or_zero()
}

fn godray_debug() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_GODRAY_DEBUG").is_ok_and(|v| v.trim() == "1"))
}

/// HL units: cm, as in the graphs; the shader converts.
#[derive(Clone, Copy, Debug, Default, PartialEq, ShaderType)]
pub struct CardParams {
    pub kind: u32,
    pub flags: u32,
    /// The display-referred eye-adaptation factor's f32 bits (`render::emissive_adapt`); 0 = 1.
    pub pad0: u32,
    pub pad1: u32,
    /// rgb = color, w = Brightness.
    pub color: Vec4,
    /// Godray: Length, width, fadedistance, Depth fade. FogSheet: fadedistance, DepthFadeDistance, NoiseSize, TilingMaskProjectionDistance.
    pub a: Vec4,
    /// Godray: Top Blend, Length fallof, Width_Fallof, Opacity Clamp Max. FogSheet: MaxOpacity, Mask Falloff, Horizontal / Vertical Mask Amount.
    pub b: Vec4,
    /// Godray: U-Tiling, V-Tiling, Speed, random. FogSheet: X / Y Noise Tiling, B, B_1.
    pub c: Vec4,
    /// FogSheet: X Panning, X Panning Variance, Y Panning, Y Panning Variance.
    pub d: Vec4,
    /// FogSheet: PanningSpeed, contrast.
    pub e: Vec4,
    /// AnteFogSheet: HeightMask (UE world cm), HeightBlendDist (cm), the world's UE origin z (cm).
    pub f: Vec4,
}

#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
pub struct FogCardMaterial {
    #[uniform(0)]
    pub params: CardParams,
    /// Godray `TilingNoiseMask` / FogSheet `Fog texture`.
    #[texture(1)]
    #[sampler(2)]
    pub noise: Handle<Image>,
    /// Godray `Light Profile`.
    #[texture(3)]
    #[sampler(4)]
    pub profile: Handle<Image>,
}

impl Material for FogCardMaterial {
    fn vertex_shader() -> ShaderRef {
        ShaderRef::Handle(SHADER)
    }
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Handle(SHADER)
    }
    /// Both masters are `BLEND_Additive`, unlit, two-sided.
    fn alpha_mode(&self) -> AlphaMode {
        AlphaMode::Add
    }
    fn specialize(_: &MaterialPipeline, descriptor: &mut RenderPipelineDescriptor, layout: &MeshVertexBufferLayoutRef, _: MaterialPipelineKey<Self>) -> Result<(), SpecializedMeshPipelineError> {
        let vertex_layout = layout.0.get_layout(&[
            Mesh::ATTRIBUTE_POSITION.at_shader_location(0),
            Mesh::ATTRIBUTE_NORMAL.at_shader_location(1),
            Mesh::ATTRIBUTE_UV_0.at_shader_location(2),
            Mesh::ATTRIBUTE_TANGENT.at_shader_location(3),
        ])?;
        descriptor.vertex.buffers = vec![vertex_layout];
        descriptor.primitive.cull_mode = None;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Runtime
// ---------------------------------------------------------------------------

/// The master families this module draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Family {
    Godray,
    FogSheet,
    SkyCard,
    /// `M_FakeVolumeFog` (`BP_FakeFog_A`'s sphere): additive, unlit, one-sided.
    FakeFog,
}

fn family_of(master: &str) -> Option<Family> {
    Some(match master {
        "VFX_MM_Godrays" => Family::Godray,
        "VFX_MM_FogSheet" | "VFX_MM_AnteFogSheet" => Family::FogSheet,
        "MM_SkyCard" => Family::SkyCard,
        "M_FakeVolumeFog" if fakefog_enabled() => Family::FakeFog,
        _ => return None,
    })
}

/// A material JSON's resolved parameters (the cache's `materials/<name>.json`).
#[derive(Clone, Debug, Default)]
pub(crate) struct MiParams {
    pub(crate) master: String,
    /// Lower-case parameter name → value.
    pub(crate) scalars: HashMap<String, f32>,
    pub(crate) vectors: HashMap<String, [f32; 4]>,
    pub(crate) textures: HashMap<String, String>,
    pub(crate) switches: HashMap<String, bool>,
}

pub(crate) fn read_mi(dir: &Path, name: &str) -> Option<MiParams> {
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join(format!("{name}.json"))).ok()?).ok()?;
    let master = v["chain"].as_array()?.last()?["name"].as_str()?.to_owned();
    let mut m = MiParams { master, ..default() };
    for (k, x) in v["scalars"].as_object().into_iter().flatten() {
        if let Some(f) = x["value"].as_f64() {
            m.scalars.insert(k.to_ascii_lowercase(), f as f32);
        }
    }
    for (k, x) in v["vectors"].as_object().into_iter().flatten() {
        if let Some(a) = x["value"].as_array() {
            let g = |i: usize| a.get(i).and_then(|y| y.as_f64()).unwrap_or(1.0) as f32;
            m.vectors.insert(k.to_ascii_lowercase(), [g(0), g(1), g(2), g(3)]);
        }
    }
    for (k, x) in v["textures"].as_object().into_iter().flatten() {
        if let Some(t) = x["texture"].as_str() {
            m.textures.insert(k.to_ascii_lowercase(), t.to_owned());
        }
    }
    for (k, x) in v["static_switches"].as_object().into_iter().flatten() {
        if let Some(b) = x["value"].as_bool() {
            m.switches.insert(k.to_ascii_lowercase(), b);
        }
    }
    Some(m)
}

/// Master parameter defaults (kit graphs, `DefaultValue`s) for parameters the MI doesn't set.
fn master_default(f: Family, param: &str) -> f32 {
    match (f, param) {
        (Family::Godray, "brightness") => 1.0,
        (Family::Godray, "length") => 512.0,
        (Family::Godray, "width") => 512.0,
        (Family::Godray, "fadedistance") => 1024.0,
        (Family::Godray, "speed") => 0.1,
        (Family::Godray, "top blend") => 2.0,
        (Family::Godray, "opacity clamp max") => 0.1,
        (Family::Godray, "width_fallof" | "length fallof") => 4.80952,
        (Family::Godray, "u-tiling" | "v-tiling") => 1.0,
        (Family::FogSheet, "x panning" | "brightness") => 1.0,
        (Family::FogSheet, "x panning variance") => 0.38095,
        (Family::FogSheet, "y panning variance") => 0.6,
        (Family::FogSheet, "fadedistance") => 1024.0,
        (Family::FogSheet, "x noise tiling" | "y noise tiling" | "b_1" | "mask falloff" | "horizontal mask amount" | "vertical mask amount") => 1.0,
        (Family::FogSheet, "b") => 1.82611,
        (Family::FogSheet, "noisesize" | "tilingmaskprojectiondistance") => 2048.0,
        (Family::FogSheet, "panningspeed") => 0.01,
        (Family::FogSheet, "depthfadedistance") => 400.0,
        (Family::FogSheet, "heightmask") => 100000.0,
        (Family::FogSheet, "heightblenddist") => 30.0,
        (Family::FogSheet, "maxopacity") => 0.5,
        (Family::SkyCard, "brightness" | "switch" | "tiling") => 1.0,
        (Family::FakeFog, "distance") => 0.2,
        (Family::FakeFog, "depthfade") => 2000.0,
        (Family::FakeFog, "fresnel exponent") => 1.173,
        (Family::FakeFog, "sv_gradient_power" | "emissive multiplier") => 1.0,
        (Family::FakeFog, "day density max") => 10.0,
        _ => 0.0,
    }
}

/// Blueprint variable → material parameter (the construction scripts' `Set*ParameterValue`
/// calls, names from the BP packages' name tables).
fn bp_param(f: Family, var: &str) -> Option<&'static str> {
    Some(match (f, var) {
        (Family::Godray, "Width") => "width",
        (Family::Godray, "Length") => "length",
        (Family::Godray, "Color") => "color",
        (Family::Godray, "Brightness") => "brightness",
        (Family::Godray, "FadeDistance") => "fadedistance",
        (Family::Godray, "U-Tiling Noise") => "u-tiling",
        (Family::Godray, "V-Tiling Noise") => "v-tiling",
        (Family::Godray, "Animated Noise Speed") => "speed",
        (Family::Godray, "Top Blend") => "top blend",
        (Family::Godray, "Depth Fade") => "depth fade",
        (Family::FogSheet, "Brightness") => "brightness",
        (Family::FogSheet, "Color") => "color",
        (Family::FogSheet, "Opacity") => "maxopacity",
        (Family::FogSheet, "Contrast") => "contrast",
        (Family::FogSheet, "NearFadeDistance") => "fadedistance",
        (Family::FogSheet, "PanningSpeed") => "panningspeed",
        (Family::FogSheet, "NoiseSize") => "noisesize",
        (Family::FogSheet, "NoiseProjectionDistance") => "tilingmaskprojectiondistance",
        (Family::FogSheet, "DepthFadeDistance") => "depthfadedistance",
        (Family::SkyCard, "Brightness") => "brightness",
        (Family::SkyCard, "Tint Color") => "tint color",
        (Family::SkyCard, "Tiling") => "tiling",
        // BP_FakeFog_A's `Base Fog Parameters` (kit graph, every Set*ParameterValue traced).
        (Family::FakeFog, "Fog Color") => "colour",
        (Family::FakeFog, "Emissive Multiplier") => "emissive multiplier",
        (Family::FakeFog, "Fog Density Day Max") => "day density max",
        (Family::FakeFog, "Fresnel") => "fresnel exponent",
        (Family::FakeFog, "Gradiant") => "sv_gradient_power",
        (Family::FakeFog, "Depth Fade") => "depthfade",
        (Family::FakeFog, "Fade Distance") => "distance",
        _ => return None,
    })
}

static MAT_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
static IS_CARD: std::sync::Mutex<Option<HashMap<String, bool>>> = std::sync::Mutex::new(None);

/// Whether a part with HL material `name` is drawn by this module (world::tier keeps such parts
/// out of its translucent merge, so each keeps its blueprint's own parameters).
pub fn is_card_material(name: &str) -> bool {
    if !enabled() {
        return false;
    }
    let Some(dir) = MAT_DIR.get() else { return false };
    let key = name.to_ascii_lowercase();
    let mut g = IS_CARD.lock().unwrap_or_else(|e| e.into_inner());
    let m = g.get_or_insert_with(HashMap::new);
    if let Some(v) = m.get(&key) {
        return *v;
    }
    let v = read_mi(dir, name).is_some_and(|mi| matches!(family_of(&mi.master), Some(Family::Godray | Family::FogSheet | Family::FakeFog)));
    m.insert(key, v);
    v
}

#[derive(Resource, Default)]
struct Cards {
    data: Option<Arc<CardData>>,
    /// Bevy-space positions, built once the world origin is known.
    index: Option<HashMap<(i32, i32, i32), Vec<usize>>>,
    origin: Option<[f32; 3]>,
    mis: HashMap<String, Option<Arc<MiParams>>>,
    textures: HashMap<String, Handle<Image>>,
    adopted: usize,
    matched: usize,
    /// Parts waiting for a texture being exported (retried every second).
    pending: Vec<Entity>,
    retry_at: f32,
    /// Parts adopted before a fresh cache's placements landed ([`fresh`]): matched again then.
    unmatched: Vec<Entity>,
    /// A separate world's own placements (dungeon levels aren't in `moodcards.json`): its tier dir
    /// and the cards once extracted in the background.
    world: Option<(PathBuf, Arc<std::sync::Mutex<Option<Vec<Card>>>>)>,
}

const CELL_M: f32 = 4.0;

impl Cards {
    fn bevy_pos(c: &Card, o: [f32; 3]) -> Vec3 {
        Vec3::new((c.pos_ue[0] as f32 - o[0]) * 0.01, (c.pos_ue[2] as f32 - o[2]) * 0.01, (c.pos_ue[1] as f32 - o[1]) * 0.01)
    }

    fn ensure_index(&mut self, origin: Option<[f32; 3]>) {
        if self.index.is_some() || origin.is_none() {
            return;
        }
        let (Some(d), Some(o)) = (self.data.as_ref(), origin) else { return };
        let mut ix: HashMap<(i32, i32, i32), Vec<usize>> = HashMap::new();
        for (i, c) in d.cards.iter().enumerate() {
            let p = Self::bevy_pos(c, o);
            ix.entry(((p.x / CELL_M).floor() as i32, (p.y / CELL_M).floor() as i32, (p.z / CELL_M).floor() as i32)).or_default().push(i);
        }
        self.index = Some(ix);
        self.origin = Some(o);
    }

    /// A separate world's card placed at `p` (within 5 cm); `None` while still extracting.
    fn world_at(&self, p: Vec3, origin: [f32; 3]) -> Option<Option<Card>> {
        let (_, slot) = self.world.as_ref()?;
        let g = slot.lock().unwrap_or_else(|e| e.into_inner());
        let cards = g.as_ref()?;
        Some(cards.iter().map(|c| (Self::bevy_pos(c, origin).distance(p), c)).filter(|(d, _)| *d < 0.05).min_by(|a, b| a.0.total_cmp(&b.0)).map(|(_, c)| c.clone()))
    }

    /// Starts extracting the separate world at `dir`'s own cards (once per world).
    fn ensure_world(&mut self, dir: &Path) {
        if self.world.as_ref().is_some_and(|(d, _)| d == dir) {
            return;
        }
        let slot: Arc<std::sync::Mutex<Option<Vec<Card>>>> = Arc::default();
        self.world = Some((dir.to_path_buf(), slot.clone()));
        #[cfg(not(target_arch = "wasm32"))]
        {
            let index = dir.join("index.json");
            let _ = std::thread::Builder::new().name("moodcards-world".into()).spawn(move || {
                let cards = std::fs::read(&index)
                    .ok()
                    .map(|b| world_levels(&b))
                    .filter(|l| !l.is_empty())
                    .and_then(|levels| crate::world::direct::shared_provider().ok().map(|p| extract_levels(&p, &levels, Default::default())))
                    .unwrap_or_default();
                info!("fogcards: {} mood-card placements in {}", cards.len(), index.display());
                *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(cards);
            });
        }
        #[cfg(target_arch = "wasm32")]
        {
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(vec![]);
        }
    }

    /// The card placed at `p` (within 5 cm).
    fn at(&self, p: Vec3) -> Option<&Card> {
        let (d, ix, o) = (self.data.as_ref()?, self.index.as_ref()?, self.origin?);
        let k = ((p.x / CELL_M).floor() as i32, (p.y / CELL_M).floor() as i32, (p.z / CELL_M).floor() as i32);
        let mut best: Option<(f32, &Card)> = None;
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    for &i in ix.get(&(k.0 + dx, k.1 + dy, k.2 + dz)).into_iter().flatten() {
                        let c = &d.cards[i];
                        let dd = Self::bevy_pos(c, o).distance(p);
                        if dd < 0.05 && best.is_none_or(|b| dd < b.0) {
                            best = Some((dd, c));
                        }
                    }
                }
            }
        }
        best.map(|b| b.1)
    }
}

pub struct FogCardsPlugin;

impl Plugin for FogCardsPlugin {
    fn build(&self, app: &mut App) {
        if !enabled() {
            return;
        }
        let shader = Shader::from_wgsl(include_str!("fogcards.wgsl"), "openhl/render/fogcards.wgsl");
        if let Err(e) = app.world_mut().resource_mut::<Assets<Shader>>().insert(&SHADER, shader) {
            error!("fogcards: could not register the shader: {e}");
            return;
        }
        let data = load_or_spawn_extract();
        if let Some(d) = &data {
            info!("fogcards: {} mood-card placements", d.cards.len());
        }
        app.add_plugins(MaterialPlugin::<FogCardMaterial>::default())
            .insert_resource(Cards { data: data.map(Arc::new), ..default() })
            .add_systems(Update, adopt_cards);
        if godray_debug() {
            app.add_systems(Last, debug_godray_state);
        }
    }
}

/// Parameter lookup: BP variable (matched card) > material instance > master default.
struct Params<'a> {
    f: Family,
    mi: &'a MiParams,
    card: Option<&'a Card>,
}

impl Params<'_> {
    fn bp(&self, param: &str) -> Option<&PpVal> {
        let c = self.card?;
        c.vars.iter().find(|(k, _)| bp_param(self.f, k) == Some(param)).map(|(_, v)| v)
    }
    fn s(&self, param: &str) -> f32 {
        match self.bp(param) {
            Some(PpVal::F(x)) => *x,
            _ => self.mi.scalars.get(param).copied().unwrap_or_else(|| master_default(self.f, param)),
        }
    }
    fn v(&self, param: &str) -> [f32; 4] {
        match self.bp(param) {
            Some(PpVal::V(x)) => *x,
            _ => self.mi.vectors.get(param).copied().unwrap_or([1.0; 4]),
        }
    }
    fn sw(&self, param: &str) -> bool {
        self.mi.switches.get(param).copied().unwrap_or(false)
    }
}

/// Godray `random`: the construction script draws it from the actor's `RandomTime` stream
/// (`RandomFloatInRangeFromStream`; its range isn't readable from the cooked bytecode [I]: a
/// [0, 1) phase in the panner's time).
fn random_of(card: Option<&Card>) -> f32 {
    let seed = match card.and_then(|c| c.vars.get("RandomTime")) {
        Some(PpVal::F(s)) => *s as i32,
        _ => 0,
    };
    // UE FRandomStream: seed = seed * 196314165 + 907633515; fraction of the mantissa.
    let s = (seed as u32).wrapping_mul(196_314_165).wrapping_add(907_633_515);
    f32::from_bits(0x3F80_0000 | (s >> 9)) - 1.0
}

/// A godray / fog-sheet / fake-fog part's shader parameters (BP variable > MI > master default).
fn card_params(p: &Params, gt: &GlobalTransform, origin: Option<[f32; 3]>) -> CardParams {
    let (f, mi) = (p.f, p.mi);
    let color = p.v("color");
    if f == Family::FakeFog {
        // M_FakeVolumeFog's parameters (BP_FakeFog_A sets them from the actor). Its
        // emissive is plain unlit (no MF_BloomAdaptation): scene-referred.
        let colour = p.v("colour");
        // ActorPositionWS / ObjectRadius: the sphere's centre and radius (UE's engine
        // Sphere is 50 cm in radius).
        let (scale, _, centre) = gt.to_scale_rotation_translation();
        CardParams {
            kind: KIND_FAKEFOG,
            flags: 0,
            color: Vec4::new(colour[0], colour[1], colour[2], p.s("emissive multiplier") * crate::world::light_units::EXPOSURE_GAIN),
            a: Vec4::new(p.s("distance"), p.s("depthfade"), p.s("fresnel exponent"), p.s("sv_gradient_power")),
            // `Fade Selection` > 0 or = 0 (UE's If takes A > B for A = B when that pin is unset) picks
            // the sphere-gradient branch; < 0 (the Cairn MIDs) the fresnel shell alone.
            b: Vec4::new(p.s("day density max"), p.s("disable distance fade"), 0.5 * scale.max_element(), if p.s("fade selection") >= 0.0 { 1.0 } else { 0.0 }),
            c: centre.extend(0.0),
            ..default()
        }
    } else if f == Family::Godray {
        let mut flags = 0;
        if p.sw("animated") {
            flags |= FLAG_ANIMATED;
        }
        if p.sw("use texture profile") {
            flags |= FLAG_TEXTURE_PROFILE;
        }
        if godray_debug() {
            flags |= FLAG_DEBUG;
        }
        if godray_ue_bitangent() {
            flags |= FLAG_UE_BITANGENT;
        }
        CardParams {
            kind: KIND_GODRAY,
            flags,
            color: Vec4::new(color[0], color[1], color[2], p.s("brightness")),
            a: Vec4::new(p.s("length"), p.s("width"), p.s("fadedistance"), p.s("depth fade")),
            b: Vec4::new(p.s("top blend"), p.s("length fallof"), p.s("width_fallof"), p.s("opacity clamp max")),
            // The panner's `random` (Time + random): the cooked MID's own value when it carries one
            // (BP_Godrays' construction script writes it), else drawn from the actor's stream.
            c: Vec4::new(p.s("u-tiling"), p.s("v-tiling"), p.s("speed"), mi.scalars.get("random").copied().unwrap_or_else(|| random_of(p.card))),
            ..default()
        }
    } else {
        let ante = mi.master == "VFX_MM_AnteFogSheet";
        CardParams {
            kind: KIND_FOGSHEET,
            flags: if p.sw("use texture coordinates") { FLAG_TEXCOORDS } else { 0 } | if ante { FLAG_HEIGHT_MASK } else { 0 },
            // BP_FogSheet: color = MakeColor(Color.rgb × Brightness) (MakeColor / Multiply in its script).
            color: Vec4::new(color[0], color[1], color[2], 1.0) * Vec4::new(p.s("brightness"), p.s("brightness"), p.s("brightness"), 1.0),
            a: Vec4::new(p.s("fadedistance"), p.s("depthfadedistance"), p.s("noisesize"), p.s("tilingmaskprojectiondistance")),
            b: Vec4::new(p.s("maxopacity"), p.s("mask falloff"), p.s("horizontal mask amount"), p.s("vertical mask amount")),
            c: Vec4::new(p.s("x noise tiling"), p.s("y noise tiling"), p.s("b"), p.s("b_1")),
            d: Vec4::new(p.s("x panning"), p.s("x panning variance"), p.s("y panning"), p.s("y panning variance")),
            e: Vec4::new(p.s("panningspeed"), p.s("contrast"), 0.0, 0.0),
            f: Vec4::new(p.s("heightmask"), p.s("heightblenddist"), origin.map_or(0.0, |o| o[2]), 0.0),
            ..default()
        }
    }
}

/// A fresh cache's placements just landed ([`fresh`]): match every part adopted without them.
/// Shader cards get their parameters rewritten in place; sky cards (still a `StandardMaterial`)
/// go back through the adopt path. One pass over the parts adopted so far, no reload.
#[allow(clippy::type_complexity)]
fn rematch(
    cards: &mut Cards,
    origin: Option<[f32; 3]>,
    shader_parts: &Query<(&GltfMaterialName, &GlobalTransform, &MeshMaterial3d<FogCardMaterial>)>,
    card_mats: &mut Assets<FogCardMaterial>,
) {
    cards.ensure_index(origin);
    let (mut n, mut matched) = (0usize, 0usize);
    for e in std::mem::take(&mut cards.unmatched) {
        let Ok((name, gt, h)) = shader_parts.get(e) else {
            // Not a shader card (a sky card) or gone: retry it through the adopt path.
            cards.pending.push(e);
            cards.adopted = cards.adopted.saturating_sub(1);
            continue;
        };
        let Some(Some(mi)) = cards.mis.get(&name.0.to_ascii_lowercase()).cloned() else { continue };
        let Some(f) = family_of(&mi.master) else { continue };
        let Some(card) = cards.at(gt.translation()).cloned() else { continue };
        let params = card_params(&Params { f, mi: &mi, card: Some(&card) }, gt, origin);
        if let Some(mut m) = card_mats.get_mut(&h.0) {
            m.params = CardParams { pad0: m.params.pad0, ..params };
            n += 1;
        }
        matched += 1;
    }
    cards.matched += matched;
    info!("fogcards: fresh placements swapped in: {n} adopted cards re-matched, {} sky cards re-queued", cards.pending.len());
}

#[allow(clippy::type_complexity, clippy::too_many_arguments)]
fn adopt_cards(
    mut commands: Commands,
    mut cards: ResMut<Cards>,
    ws: Option<Res<crate::world::stream::WorldStream>>,
    added: Query<Entity, (Added<crate::hlmaterial::HlApplied>, With<MeshMaterial3d<StandardMaterial>>)>,
    parts: Query<(&GltfMaterialName, &GlobalTransform, &MeshMaterial3d<StandardMaterial>)>,
    time: Res<Time<Real>>,
    mut std_mats: ResMut<Assets<StandardMaterial>>,
    mut card_mats: ResMut<Assets<FogCardMaterial>>,
    mut images: ResMut<Assets<Image>>,
    mut logged: Local<(usize, usize)>,
    shader_parts: Query<(&GltfMaterialName, &GlobalTransform, &MeshMaterial3d<FogCardMaterial>)>,
) {
    let Some(ws) = ws else { return };
    if MAT_DIR.get().is_none() {
        let _ = MAT_DIR.set(ws.dir.join("materials"));
    }
    if cards.data.is_none()
        && let Some(d) = fresh()
    {
        cards.data = Some(d);
        cards.index = None;
        let origin = ws.world.origin_ue_cm.as_deref().and_then(|o| <[f32; 3]>::try_from(o).ok());
        rematch(&mut cards, origin, &shader_parts, &mut card_mats);
    }
    let now = time.elapsed_secs();
    let mut todo: Vec<Entity> = added.iter().collect();
    if !cards.pending.is_empty() && now >= cards.retry_at {
        todo.append(&mut cards.pending);
        cards.retry_at = now + 1.0;
    }
    if todo.is_empty() {
        return;
    }
    let origin = ws.world.origin_ue_cm.as_deref().and_then(|o| <[f32; 3]>::try_from(o).ok());
    cards.ensure_index(origin);
    let mat_dir = ws.dir.join("materials");
    let separate = crate::world::is_separate_world_dir(&ws.dir) && dungeon_cards_enabled();
    if separate {
        cards.ensure_world(&ws.dir);
    }
    for e in todo {
        let Ok((name, gt, std_mat)) = parts.get(e) else { continue };
        let key = name.0.to_ascii_lowercase();
        let mi = match cards.mis.get(&key) {
            Some(m) => m.clone(),
            None => {
                let m = read_mi(&mat_dir, &name.0).filter(|m| family_of(&m.master).is_some()).map(Arc::new);
                cards.mis.insert(key.clone(), m.clone());
                m
            }
        };
        let Some(mi) = mi else { continue };
        let Some(f) = family_of(&mi.master) else { continue };
        let card = if separate {
            match cards.world_at(gt.translation(), origin.unwrap_or([0.0; 3])) {
                Some(c) => c,
                None => {
                    // This world's placements are still being extracted: retry.
                    cards.pending.push(e);
                    continue;
                }
            }
        } else {
            cards.at(gt.translation()).cloned()
        };
        let p = Params { f, mi: &mi, card: card.as_ref() };
        match f {
            Family::SkyCard => {
                // MM_SkyCard: Emissive = If(Switch > 0: HDR.rgb, else HDR.rgb × Tint Color) × Brightness;
                // unlit opaque, no emissive adaptation (scene-referred: × the exposure gain).
                let tint = if p.s("switch") > 0.0 { [1.0; 4] } else { p.v("tint color") };
                // The construction script sets `HDR` from the actor's `Texture`; else the MI's, else the
                // master's default (T_SkyCard_E).
                let tex_path = match card.as_ref().and_then(|c| c.vars.get("Texture")) {
                    Some(PpVal::S(path)) if !path.is_empty() => path.clone(),
                    _ => mi.textures.get("hdr").cloned().unwrap_or_else(|| "/Game/Environment/Lighting/Universal/T_SkyCard_E".into()),
                };
                let Some(tex) = texture(&mut cards, &mut images, &mat_dir, &tex_path, false) else {
                    cards.pending.push(e);
                    continue;
                };
                let Some(mut m) = std_mats.get_mut(&std_mat.0) else { continue };
                let gain = crate::world::light_units::EXPOSURE_GAIN * p.s("brightness");
                m.base_color = Color::BLACK;
                m.reflectance = 0.0;
                m.perceptual_roughness = 1.0;
                m.unlit = false;
                m.emissive = LinearRgba::rgb(tint[0] * gain, tint[1] * gain, tint[2] * gain);
                m.emissive_exposure_weight = 1.0;
                m.uv_transform = bevy::math::Affine2::from_scale(Vec2::splat(p.s("tiling")));
                m.emissive_texture = Some(tex);
                cards.adopted += 1;
                cards.matched += card.is_some() as usize;
                if card.is_none() && cards.data.is_none() && !separate {
                    cards.unmatched.push(e);
                }
            }
            Family::Godray | Family::FogSheet | Family::FakeFog => {
                let noise_param = if f == Family::Godray { "tilingnoisemask" } else { "fog texture" };
                let noise_path = mi.textures.get(noise_param).cloned().unwrap_or_else(|| "/Game/VFX/Textures/Noises/VFX_T_Noise01_D".into());
                let profile_path = mi.textures.get("light profile").cloned().unwrap_or_else(|| "/Game/VFX/Textures/Gradients/VFX_T_Gradient_A_D".into());
                // RC45b: VFX_MM_Godrays samples TilingNoiseMask as authored: VFX_T_Noise01_D is sRGB
                // (cooked `srgb: true`), so UE reads it linearised. RC45 read the encoded values (mid
                // grey 0.5 instead of 0.21): ~2x the shafts' opacity. OPENHL_GODRAY_NOISE_SRGB=0: as RC45.
                let noise_srgb = f == Family::Godray && godray_noise_srgb() && texture_is_srgb(&mat_dir, &noise_path);
                let Some(noise) = texture(&mut cards, &mut images, &mat_dir, &noise_path, noise_srgb) else {
                    // Exporting in the background: retry this part.
                    cards.pending.push(e);
                    continue;
                };
                let profile = texture(&mut cards, &mut images, &mat_dir, &profile_path, true).unwrap_or_else(|| noise.clone());
                let params = card_params(&p, gt, origin);
                let godray_log = (f == Family::Godray).then(|| {
                    // `VFX_SM_FlatPlane_01`'s frame (N +Y, T +X, w 1; +V along local +Z): the far end
                    // of the stretched card, for framing checks.
                    let (_, rot, _) = gt.to_scale_rotation_translation();
                    let b = rot * ue_bitangent(Vec3::Y, Vec4::new(1.0, 0.0, 0.0, 1.0));
                    let b = if godray_ue_bitangent() { b } else { -b };
                    format!(
                        "fogcards: godray {} at {:.1} to {:.1} (length {:.0} cm, width {:.0} cm, fade {:.0} cm, brightness {:.2}, opacity clamp {:.2})",
                        card.as_ref().map_or("<unmatched>", |c| c.name.as_str()),
                        gt.translation(),
                        gt.translation() + b * params.a.x * 0.01,
                        params.a.x,
                        params.a.y,
                        params.a.z,
                        params.color.w,
                        params.b.w
                    )
                });
                let h = card_mats.add(FogCardMaterial { params, noise, profile });
                let mut ec = commands.entity(e);
                ec.try_remove::<MeshMaterial3d<StandardMaterial>>().try_insert((MeshMaterial3d(h), bevy::light::NotShadowCaster));
                cards.adopted += 1;
                cards.matched += card.is_some() as usize;
                if card.is_none() && cards.data.is_none() && !separate {
                    cards.unmatched.push(e);
                }
                if f == Family::Godray {
                    // RC45 night pass: where each godray card landed (the deep-forest sightline check).
                    if let Some(l) = &godray_log {
                        info!("{l}");
                    }
                    // The quad is 1 cm; the shader extends it by metres (UE: BoundsScale 4000), so it
                    // must not be culled by its own bounds or its tiny translucent LOD range.
                    ec.try_insert(NoFrustumCulling).try_remove::<VisibilityRange>();
                }
            }
        }
    }
    let now = (cards.adopted, cards.matched);
    if now != *logged {
        info!("fogcards: {} mood cards adopted ({} matched to their blueprint placement)", now.0, now.1);
        *logged = now;
    }
}

/// `OPENHL_GODRAY_DEBUG=1` (dev): every 10 s, each godray card's draw state (visibility chain,
/// whether a `StandardMaterial` came back, the active camera's distance and direction to it).
#[allow(clippy::type_complexity)]
fn debug_godray_state(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    cards: Query<(Entity, &GlobalTransform, &MeshMaterial3d<FogCardMaterial>, &Visibility, &InheritedVisibility, &ViewVisibility, Has<MeshMaterial3d<StandardMaterial>>, Has<NoFrustumCulling>, Has<Mesh3d>)>,
    mats: Res<Assets<FogCardMaterial>>,
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 10.0;
    let cam = cams.iter().find(|(_, c)| c.is_active).map(|(g, _)| (g.translation(), g.forward().as_vec3()));
    for (e, gt, m, v, iv, vv, std, nfc, mesh) in &cards {
        let Some(mat) = mats.get(&m.0).filter(|x| x.params.kind == KIND_GODRAY) else { continue };
        let p = gt.translation();
        let to = cam.map(|(c, f)| ((p - c).length(), (p - c).normalize_or_zero().dot(f)));
        info!(
            "fogcards debug: godray {e} at {p:.1} vis {v:?} inherited {} view {} std-material {std} no-frustum-cull {nfc} mesh {mesh} flags {} pad0 {:#x} | camera {:?} (distance, cos to forward) {to:?}",
            iv.get(),
            vv.get(),
            mat.params.flags,
            mat.params.pad0,
            cam.map(|c| c.0),
        );
    }
}

/// An HL texture from the cache's `materials` dir (exported on demand like `hlmaterial` does).
/// `OPENHL_GODRAY_NOISE_SRGB=0`: the godray noise is read as linear data (RC45).
fn godray_noise_srgb() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_GODRAY_NOISE_SRGB").is_ok_and(|v| v.trim() == "0"))
}

/// Whether the cache's export of `path` is an sRGB texture (its `<leaf>.json` `srgb`).
fn texture_is_srgb(dir: &Path, path: &str) -> bool {
    let leaf = path.rsplit('/').next().unwrap_or(path).split('.').next().unwrap_or(path);
    std::fs::read(dir.join(format!("{leaf}.json"))).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()).and_then(|v| v["srgb"].as_bool()).unwrap_or(false)
}

fn texture(cards: &mut Cards, images: &mut Assets<Image>, dir: &Path, path: &str, srgb: bool) -> Option<Handle<Image>> {
    let leaf = path.rsplit('/').next().unwrap_or(path).split('.').next().unwrap_or(path).to_owned();
    // The same file may be wanted as data (fog sheets) and as colour (godray noise): one handle each.
    let key = if srgb { format!("{leaf}#srgb") } else { leaf.clone() };
    if let Some(h) = cards.textures.get(&key) {
        return Some(h.clone());
    }
    let file = dir.join(format!("{leaf}.ktx2"));
    #[cfg(not(target_arch = "wasm32"))]
    if !file.exists() {
        let full = path.split('.').next().unwrap_or(path).to_owned();
        let (d, l) = (dir.to_path_buf(), leaf.clone());
        // Exported in the background; the card is retried when its tier reloads.
        std::thread::spawn(move || {
            if let Err(e) = export_texture(&full, &l, &d) {
                warn!("fogcards: texture {full}: {e:#}");
            }
        });
        return None;
    }
    let img = crate::texstream::load_capped(&file, srgb, u32::MAX).map_err(|e| warn!("fogcards: {}: {e}", file.display())).ok()?;
    let h = images.add(img);
    cards.textures.insert(key, h.clone());
    Some(h)
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn export_texture(path: &str, name: &str, dir: &Path) -> Result<()> {
    let p = crate::world::direct::shared_provider()?;
    let mut t = hlassets::decode::texture::decode(&p, path)?;
    t.name = name.to_owned();
    let out = hlassets::export::texture::export_with(&t, &hlassets::export::texture::cache_opts(false))?;
    // Unique temp + rename, and never over a file another writer finished meanwhile (texstream keeps
    // a file's level offsets: a replaced file with another layout fails every later read).
    for (f, b) in &out.files {
        let path = dir.join(f);
        if !path.is_file() {
            hlassets::export::world::write_atomic(&path, b)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RC45b: the godray noise follows the cooked texture's colour space (VFX_T_Noise01_D is sRGB).
    #[test]
    fn noise_colour_space_from_cache_json() {
        let d = std::env::temp_dir().join(format!("openhl-fogcards-srgb-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("VFX_T_Noise01_D.json"), br#"{"srgb": true}"#).unwrap();
        std::fs::write(d.join("VFX_T_Lin.json"), br#"{"srgb": false}"#).unwrap();
        assert!(texture_is_srgb(&d, "/Game/VFX/Textures/Noises/VFX_T_Noise01_D"));
        assert!(!texture_is_srgb(&d, "/Game/X/VFX_T_Lin.VFX_T_Lin"));
        assert!(!texture_is_srgb(&d, "/Game/X/Missing"));
        let _ = std::fs::remove_file(d.join("VFX_T_Noise01_D.json"));
        let _ = std::fs::remove_file(d.join("VFX_T_Lin.json"));
        let _ = std::fs::remove_dir(&d);
    }

    #[test]
    fn adopt_system_has_no_access_conflict() {
        let mut world = World::new();
        let mut s = IntoSystem::into_system(adopt_cards);
        s.initialize(&mut world);
        let mut d = IntoSystem::into_system(debug_godray_state);
        d.initialize(&mut world);
    }

    /// RC45 fix: HL's `M_FakeVolumeFog` is a card family; BP_FakeFog_A's actor variables map to its
    /// parameters (MID > master default); a separate world's index lists its own levels.
    #[test]
    fn fakefog_family_and_world_levels() {
        assert_eq!(family_of("M_FakeVolumeFog"), Some(Family::FakeFog));
        let mi = MiParams { master: "M_FakeVolumeFog".into(), scalars: HashMap::from([("day density max".into(), 0.5), ("fade selection".into(), -1.0)]), ..default() };
        let card = Card { class: "BP_FakeFog_A_C".into(), level: "l".into(), name: "n".into(), pos_ue: [0.0; 3], vars: BTreeMap::from([("Fog Color".into(), PpVal::V([0.2, 0.29, 0.34, 1.0])), ("Fade Distance".into(), PpVal::F(15.75))]) };
        let p = Params { f: Family::FakeFog, mi: &mi, card: Some(&card) };
        assert_eq!(p.v("colour"), [0.2, 0.29, 0.34, 1.0]);
        assert_eq!(p.s("distance"), 15.75);
        assert_eq!(p.s("day density max"), 0.5);
        assert_eq!(p.s("fade selection"), -1.0);
        assert_eq!(p.s("depthfade"), 2000.0);
        assert_eq!(p.s("fresnel exponent"), 1.173);
        let idx = br#"{"regions": [{"detail": ["/Game/A/L1", "/Game/A/L2.umap"]}, {"detail": ["/Game/A/L1"]}]}"#;
        let l = world_levels(idx);
        assert_eq!(l.into_iter().collect::<Vec<_>>(), vec!["/Game/A/L1".to_owned(), "/Game/A/L2".to_owned()]);
    }

    /// RC45-light: HL's godray cards rise from the forest floor along UE's +V. Bevy's bitangent of
    /// the exported plane (mikktspace N +Y, T +X, w 1) is −V; the UE flip points BP_Godrays10
    /// (`HN_AR_Lighting`, rotation (-0.440073, 0.404233, 0.103253, 0.795154)) up.
    #[test]
    fn godray_stretches_up_along_ue_v() {
        let (n, t) = (Vec3::Y, Vec4::new(1.0, 0.0, 0.0, 1.0));
        // The plane's +V runs along local +Z (uv (1,1) at z +0.5 cm, (1,0) at z −0.5 cm).
        assert!(ue_bitangent(n, t).distance(Vec3::Z) < 1e-6);
        assert!((n.cross(t.truncate()) * t.w).distance(-Vec3::Z) < 1e-6);
        let q = Quat::from_xyzw(-0.440073, 0.404233, 0.103253, 0.795154);
        let up = q * ue_bitangent(n, t);
        assert!(up.y > 0.7, "{up}");
    }

    /// rc89 atmos2: a fresh cache's placements landing mid-session re-match the godrays already
    /// adopted with MI values only (BP `Length` 800 over the MI's 2276), keeping the adaptation bits.
    #[test]
    fn fresh_placements_rematch_adopted_cards() {
        use bevy::ecs::system::RunSystemOnce;
        let mut world = World::new();
        world.init_resource::<Assets<FogCardMaterial>>();
        let mi = Arc::new(MiParams { master: "VFX_MM_Godrays".into(), scalars: HashMap::from([("length".into(), 2276.0)]), ..default() });
        let before = CardParams { pad0: 7, a: Vec4::new(2276.0, 0.0, 0.0, 0.0), ..default() };
        let h = world.resource_mut::<Assets<FogCardMaterial>>().add(FogCardMaterial { params: before, noise: Handle::default(), profile: Handle::default() });
        let e = world.spawn((GltfMaterialName("VFX_MI_Godrays1".into()), GlobalTransform::from_translation(Vec3::new(1.0, 2.0, 3.0)), MeshMaterial3d(h.clone()))).id();
        // UE (100, 300, 200) cm is Bevy (1, 2, 3) m at a zero origin.
        let card = Card { class: "BP_Godrays_C".into(), level: "l".into(), name: "n".into(), pos_ue: [100.0, 300.0, 200.0], vars: BTreeMap::from([("Length".into(), PpVal::F(800.0))]) };
        let mut cards = Cards { data: Some(Arc::new(CardData { version: DATA_VERSION, cards: vec![card], ..default() })), unmatched: vec![e], ..default() };
        cards.mis.insert("vfx_mi_godrays1".into(), Some(mi));
        world.insert_resource(cards);
        world
            .run_system_once(|mut cards: ResMut<Cards>, q: Query<(&GltfMaterialName, &GlobalTransform, &MeshMaterial3d<FogCardMaterial>)>, mut mats: ResMut<Assets<FogCardMaterial>>| {
                rematch(&mut cards, Some([0.0; 3]), &q, &mut mats)
            })
            .unwrap();
        let m = world.resource::<Assets<FogCardMaterial>>().get(&h).unwrap();
        assert_eq!(m.params.a.x, 800.0);
        assert_eq!(m.params.pad0, 7);
        let cards = world.resource::<Cards>();
        assert_eq!((cards.matched, cards.unmatched.len(), cards.pending.len()), (1, 0, 0));
    }

    #[test]
    fn bp_overrides_mi() {
        let mi = MiParams { master: "VFX_MM_Godrays".into(), scalars: HashMap::from([("length".into(), 2276.0)]), ..default() };
        let card = Card { class: "BP_Godrays_C".into(), level: "l".into(), name: "n".into(), pos_ue: [0.0; 3], vars: BTreeMap::from([("Length".into(), PpVal::F(800.0))]) };
        let p = Params { f: Family::Godray, mi: &mi, card: Some(&card) };
        assert_eq!(p.s("length"), 800.0);
        let p = Params { f: Family::Godray, mi: &mi, card: None };
        assert_eq!(p.s("length"), 2276.0);
        assert_eq!(p.s("top blend"), 2.0);
        assert!((0.0..1.0).contains(&random_of(Some(&card))));
    }
}
