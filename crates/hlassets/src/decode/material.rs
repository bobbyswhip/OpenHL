//! Material / material-instance parameter chains (hlconv `MaterialExport`):
//! walk child → base `Material`, first definition of a parameter wins, record
//! where each value was defined; base material render state and referenced
//! textures. Everything comes from tagged properties.

use anyhow::{Context, Result};

use crate::props::{Properties, Value};
use crate::provider::Provider;
use crate::zen::{ObjRef, Object};

#[derive(Clone, Debug, Default)]
pub struct ChainEntry {
    pub path: String,
    pub name: String,
    pub class: String,
    /// Parent path (instances only; `None` for base materials or a missing parent).
    pub parent: Option<String>,
    pub is_instance: bool,
    /// `BasePropertyOverrides` present (hlconv writes it as `{}`).
    pub has_overrides: bool,
    /// Actual `bOverride_<Key>` properties from `BasePropertyOverrides`
    /// (instances only; e.g. an instance switching its parent's opaque
    /// `BlendMode` to `BLEND_Translucent` for a decal variant). Previously
    /// dropped — only `has_overrides` (a bare presence flag) was kept, so a
    /// material whose translucency/masking was set this way instead of on
    /// the base `Material` classified as opaque downstream.
    pub overrides: Vec<(String, String)>,
    /// Base material render state: (property, value as hlconv prints it).
    pub render: Vec<(String, String)>,
    pub referenced_textures: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Material {
    pub path: String,
    pub name: String,
    pub class: String,
    pub chain: Vec<ChainEntry>,
    /// (parameter, texture package path, defined in)
    pub textures: Vec<(String, Option<String>, String)>,
    pub scalars: Vec<(String, f32, String)>,
    pub vectors: Vec<(String, [f32; 4], String)>,
    pub switches: Vec<(String, bool, String)>,
    pub dropped_placeholders: Vec<String>,
    /// Texture objects the parameters point at (export once each).
    pub texture_refs: Vec<ObjRef>,
}

const RENDER_PROPS: [&str; 5] = ["BlendMode", "ShadingModel", "TwoSided", "OpacityMaskClipValue", "MaterialDomain"];

fn param_name(props: &Properties) -> Option<String> {
    props
        .strukt("ParameterInfo")
        .and_then(|pi| pi.name("Name"))
        .or_else(|| props.name("ParameterName"))
        .map(str::to_owned)
}

/// hlconv prints `GetOrDefault<object>(prop).ToString()`.
fn render_value(v: &Value) -> Option<String> {
    Some(match v {
        Value::Name(s) => s.clone(),
        Value::Bool(b) => if *b { "True".into() } else { "False".into() },
        Value::Float(f) => format!("{f}"),
        Value::Byte(b) => b.to_string(),
        Value::Int(i) => i.to_string(),
        Value::Struct { ty, .. } => ty.clone(),
        _ => return None,
    })
}

/// Decodes a material / instance by object reference.
pub fn decode(p: &Provider, r: ObjRef) -> Result<Material> {
    let first = Object::load_ref(p, r)?;
    let mut m = Material { name: first.name().to_owned(), path: first.header.path.clone(), class: p.class_name(&first.header, first.index), ..Default::default() };
    let mut seen = std::collections::HashSet::new();
    let mut cur = Some(first);
    let mut depth = 0;
    while let Some(o) = cur.take() {
        depth += 1;
        if depth > 32 {
            break;
        }
        let chain_classes = p.class_chain(&o.header, o.index);
        let class = chain_classes.first().cloned().unwrap_or_default();
        let native = chain_classes.last().cloned().unwrap_or_default();
        let is_instance = native.starts_with("MaterialInstance") || native == "LandscapeMaterialInstanceConstant";
        let is_base = native == "Material";
        if !is_instance && !is_base {
            break; // not a UMaterialInterface we understand
        }
        let path = o.header.path.clone();
        if !seen.insert(path.clone()) {
            break;
        }
        let mut e = ChainEntry { path, name: o.name().to_owned(), class: class.clone(), is_instance, ..Default::default() };
        let props = o.props.clone();
        if is_instance {
            // A level's saved `MaterialInstanceDynamic` (a Blueprint construction script's, see
            // [`mid_signature`]) keeps its parameter values like a constant instance.
            let is_mic = native == "MaterialInstanceConstant" || native == "LandscapeMaterialInstanceConstant" || native == "MaterialInstanceDynamic";
            if is_mic {
                for v in props.array("TextureParameterValues").unwrap_or(&[]) {
                    let Value::Struct { props: pv, .. } = v else { continue };
                    let Some(name) = param_name(pv) else { continue };
                    if m.textures.iter().any(|t| t.0 == name) {
                        continue;
                    }
                    let tref = pv.object("ParameterValue").map_or(ObjRef::Null, |i| o.resolve(p, i));
                    let tpath = p.obj_package_path(tref);
                    if tpath.as_deref().is_some_and(|t| t.rsplit('/').next().unwrap_or("").to_ascii_lowercase().starts_with("t_error_")) {
                        m.dropped_placeholders.push(name);
                        continue;
                    }
                    m.textures.push((name, tpath, e.name.clone()));
                    if matches!(tref, ObjRef::Export { .. }) && !m.texture_refs.contains(&tref) {
                        m.texture_refs.push(tref);
                    }
                }
                for v in props.array("ScalarParameterValues").unwrap_or(&[]) {
                    let Value::Struct { props: pv, .. } = v else { continue };
                    let Some(name) = param_name(pv) else { continue };
                    if m.scalars.iter().any(|t| t.0 == name) || (native == "MaterialInstanceDynamic" && is_runtime_light_state(&name)) {
                        continue;
                    }
                    if let Some(val) = pv.f32("ParameterValue") {
                        m.scalars.push((name, val, e.name.clone()));
                    }
                }
                for v in props.array("VectorParameterValues").unwrap_or(&[]) {
                    let Value::Struct { props: pv, .. } = v else { continue };
                    let Some(name) = param_name(pv) else { continue };
                    if m.vectors.iter().any(|t| t.0 == name) {
                        continue;
                    }
                    if let Some(c) = pv.get("ParameterValue").and_then(Value::as_linear_color) {
                        m.vectors.push((name, c, e.name.clone()));
                    }
                }
            }
            let sp = props.strukt("StaticParameters").or_else(|| props.strukt("StaticParametersRuntime"));
            if let Some(sw) = sp.and_then(|s| s.array("StaticSwitchParameters")) {
                for v in sw {
                    let Value::Struct { props: pv, .. } = v else { continue };
                    let Some(name) = param_name(pv) else { continue };
                    if m.switches.iter().any(|t| t.0 == name) {
                        continue;
                    }
                    m.switches.push((name, pv.bool("Value").unwrap_or(false), e.name.clone()));
                }
            }
            e.has_overrides = props.get("BasePropertyOverrides").is_some();
            if let Some(bpo) = props.strukt("BasePropertyOverrides") {
                // FMaterialInstanceBasePropertyOverrides: each field is gated by its own
                // `bOverride_<Key>` bool (MaterialDomain isn't part of this struct).
                for key in RENDER_PROPS.into_iter().filter(|k| *k != "MaterialDomain") {
                    if bpo.bool(&format!("bOverride_{key}")).unwrap_or(false)
                        && let Some(v) = bpo.get(key).and_then(render_value)
                    {
                        e.overrides.push((key.to_owned(), v));
                    }
                }
            }
            let parent = props.object("Parent").map_or(ObjRef::Null, |i| o.resolve(p, i));
            e.parent = p.obj_package_path(parent).filter(|_| matches!(parent, ObjRef::Export { .. }));
            cur = match parent {
                ObjRef::Export { .. } => Object::load_ref(p, parent).ok(),
                _ => None,
            };
        } else {
            for key in RENDER_PROPS {
                if let Some(v) = props.get(key).and_then(render_value) {
                    e.render.push((key.to_owned(), v));
                }
            }
            let refs = props
                .array("ReferencedTextures")
                .or_else(|| props.strukt("CachedExpressionData").and_then(|c| c.array("ReferencedTextures")))
                .unwrap_or(&[]);
            for v in refs {
                if let Some(i) = v.as_object()
                    && let Some(tp) = p.obj_package_path(o.resolve(p, i))
                {
                    e.referenced_textures.push(tp);
                }
            }
        }
        m.chain.push(e);
    }
    anyhow::ensure!(!m.chain.is_empty(), "{} is not a material", m.name);
    Ok(m)
}

/// Light-fixture state a level MID saves in its "off" construction state and HL's runtime light
/// rig drives (`MM_LampInterior` lamps / lanterns: `Emissive Brightness` 0, `Emissive Multiplier` 0,
/// `AnimatedFlicker` 0 in every saved fixture MID). Taken as saved, every lamp glass went dark day
/// and night; they keep the instance's own values instead (lit, as before v29).
fn is_runtime_light_state(name: &str) -> bool {
    matches!(name, "Emissive Brightness" | "Emissive Multiplier" | "AnimatedFlicker")
}

/// A `MaterialInstanceDynamic` saved in a level: a Blueprint's construction script made it and
/// set its parameters (render lead v29: the castle window sets `BP_HW_*_WindowSet_*` switch their
/// `MM_Glass_Textured_OpaqueCubeMap` panes to the night window branch, Int Ext / LockSwitch -1,
/// Night Intensity ON / OFF 5 / 5..20, UseFakeInt + NightMask, a warm NightTimeColor). Returns its
/// parent (a constant instance or material) and a stable signature of the MID's own values, or
/// `None` when `r` is no MID, its parent is another MID, or it sets nothing (then it draws exactly
/// as its parent).
pub fn mid_signature(p: &Provider, r: ObjRef) -> Option<(ObjRef, String)> {
    let o = Object::load_ref(p, r).ok()?;
    if p.class_name(&o.header, o.index) != "MaterialInstanceDynamic" {
        return None;
    }
    let parent = o.props.object("Parent").map_or(ObjRef::Null, |i| o.resolve(p, i));
    if !matches!(parent, ObjRef::Export { .. }) {
        return None;
    }
    let pobj = Object::load_ref(p, parent).ok()?;
    if p.class_name(&pobj.header, pobj.index) == "MaterialInstanceDynamic" {
        return None;
    }
    let mut sig = String::new();
    for v in o.props.array("ScalarParameterValues").unwrap_or(&[]) {
        if let Value::Struct { props: pv, .. } = v
            && let (Some(n), Some(x)) = (param_name(pv), pv.f32("ParameterValue"))
            && !is_runtime_light_state(&n)
        {
            sig += &format!("s:{n}={x};");
        }
    }
    for v in o.props.array("VectorParameterValues").unwrap_or(&[]) {
        if let Value::Struct { props: pv, .. } = v
            && let (Some(n), Some(c)) = (param_name(pv), pv.get("ParameterValue").and_then(Value::as_linear_color))
        {
            sig += &format!("v:{n}={c:?};");
        }
    }
    for v in o.props.array("TextureParameterValues").unwrap_or(&[]) {
        if let Value::Struct { props: pv, .. } = v
            && let Some(n) = param_name(pv)
        {
            let t = pv.object("ParameterValue").map_or(ObjRef::Null, |i| o.resolve(p, i));
            sig += &format!("t:{n}={};", p.obj_package_path(t).unwrap_or_default());
        }
    }
    (!sig.is_empty()).then_some((parent, sig))
}

/// Decodes the main export of a material package.
pub fn decode_path(p: &Provider, path: &str) -> Result<Material> {
    let h = p.header_by_path(path)?;
    let idx = h.main_export().context("no exports")?;
    decode(p, ObjRef::Export { pkg: h.id, index: idx as u32 })
}
