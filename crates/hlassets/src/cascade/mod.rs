//! Cascade (UE4 `UParticleSystem`, HL's `P_*` / `VFX_P_*` systems: waterfalls, mist, drips,
//! steam, fountains, potion smoke, torches) on the spell-VFX runtime.
//!
//! - [`asset`]: the cooked system → a [`asset::Plan`] (emitters, LOD levels, modules with their
//!   cooked distributions, [`dist`]).
//! - [`sim`]: a CPU simulation of the modules (UE4.27 `FParticleEmitterInstance` order).
//! - [`load_system`]: the plan wrapped as a Niagara-shaped [`crate::niagara::asset::System`]
//!   (script-less emitters with synthesised sprite / mesh / light renderers over [`layout`]), so
//!   the client's renderers, materials, batching, scalability and level-VFX driver draw Cascade
//!   unchanged; `niagara::sim::Instance` hands its tick to [`sim::Sim`].
//!
//! Format checks: the distribution tables were compared with the Creator Kit's editor curves
//! (`P_Waterfall_Base`, `P_Waterfall_LargeMist`). CPU emitters' tables match them; GPU emitters'
//! over-life tables do not (stale bakes), so GPU emitters draw from HL's GPU resource data.
//!
//! `OPENHL_CASCADE=0` turns the runtime off (Cascade systems fail to load and the level layer
//! lists them as before).

pub mod asset;
pub mod dist;
pub mod sim;

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::Result;

use crate::niagara::asset::{DataSetLayout, Emitter, LayoutVar, ParamStore, Renderer, System, Var, VarType};
use crate::props::{Properties, Property, Value};
use crate::provider::Provider;

/// `OPENHL_CASCADE=0` (or `off`) disables the Cascade runtime.
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_CASCADE").is_ok_and(|v| v.trim() == "0" || v.trim().eq_ignore_ascii_case("off")))
}

/// Float columns of a Cascade emitter's particle rows (the Niagara attribute names the renderers
/// read by default).
pub mod layout {
    pub const POSITION: usize = 0;
    pub const VELOCITY: usize = 3;
    pub const COLOR: usize = 6;
    pub const SPRITE_SIZE: usize = 10;
    pub const SPRITE_ROTATION: usize = 12;
    pub const SUB_IMAGE: usize = 13;
    pub const AGE: usize = 14;
    pub const SCALE: usize = 15;
    pub const ORIENTATION: usize = 18;
    pub const DYNAMIC: usize = 22;
    pub const PIVOT: usize = 26;
    pub const CAMERA_OFFSET: usize = 28;
    pub const FACING: usize = 29;
    pub const ALIGNMENT: usize = 32;
    pub const LIGHT_COLOR: usize = 35;
    pub const LIGHT_RADIUS: usize = 39;
    pub const RIBBON_WIDTH: usize = 40;
    pub const RIBBON_LINK: usize = 41;
    pub const FLOATS: usize = 42;
}

/// The data-set layout every Cascade emitter writes. `PivotOffset` is listed only for emitters
/// with a pivot module (the renderer otherwise keeps its own centred pivot).
pub fn data_layout(pivot: bool) -> DataSetLayout {
    use layout::*;
    let mut vars: Vec<(&str, VarType, usize, usize)> = vec![
        ("Position", VarType::Vec3, POSITION, 3),
        ("Velocity", VarType::Vec3, VELOCITY, 3),
        ("Color", VarType::Color, COLOR, 4),
        ("SpriteSize", VarType::Vec2, SPRITE_SIZE, 2),
        ("SpriteRotation", VarType::Float, SPRITE_ROTATION, 1),
        ("SubImageIndex", VarType::Float, SUB_IMAGE, 1),
        ("NormalizedAge", VarType::Float, AGE, 1),
        ("Scale", VarType::Vec3, SCALE, 3),
        ("MeshOrientation", VarType::Quat, ORIENTATION, 4),
        ("DynamicMaterialParameter", VarType::Vec4, DYNAMIC, 4),
        ("CameraOffset", VarType::Float, CAMERA_OFFSET, 1),
        ("SpriteFacing", VarType::Vec3, FACING, 3),
        ("SpriteAlignment", VarType::Vec3, ALIGNMENT, 3),
        ("LightColor", VarType::Color, LIGHT_COLOR, 4),
        ("LightRadius", VarType::Float, LIGHT_RADIUS, 1),
        ("RibbonWidth", VarType::Float, RIBBON_WIDTH, 1),
        ("RibbonLinkOrder", VarType::Float, RIBBON_LINK, 1),
    ];
    if pivot {
        vars.push(("PivotOffset", VarType::Vec2, PIVOT, 2));
    }
    DataSetLayout {
        vars: vars.into_iter().map(|(name, ty, at, n)| LayoutVar { var: Var { name: name.to_owned(), ty, data: vec![] }, floats: (at as u32..(at + n) as u32).collect(), ints: vec![] }).collect(),
        float_components: FLOATS as u32,
        int_components: 0,
    }
}

fn prop(name: &str, value: Value) -> Property {
    Property { name: name.to_owned(), array_index: 0, value }
}

/// The renderers a Cascade emitter draws with (sprite or mesh, plus a light renderer when it has a
/// Light module), from its first LOD level.
fn renderers(e: &asset::EmitterPlan) -> Vec<Renderer> {
    use asset::{Align, Module, Sort};
    let Some(lod) = e.lods.first() else { return vec![] };
    let req = &lod.req;
    let lock = lod.modules.iter().find_map(|m| if let Module::AxisLock(a) = m { Some(*a) } else { None }).unwrap_or(0);
    let mut out = vec![];
    if let Some(rb) = &lod.ribbon {
        // `ParticleModuleTypeDataRibbon` -> the spell-VFX ribbon renderer: a camera-facing strip
        // through the trail's particles (newest at the source), `TilingDistance` cm per repeat.
        let (mode, tiling) = if rb.tiling_distance > 0.0 { ("TiledOverRibbonLength", rb.tiling_distance) } else { ("ScaledUsingRibbonSegmentLength", 100.0) };
        let uv = Properties(vec![prop("DistributionMode", Value::Name(format!("ENiagaraRibbonUVDistributionMode::{mode}"))), prop("TilingLength", Value::Float(tiling))]);
        let props = Properties(vec![
            prop("FacingMode", Value::Name("ENiagaraRibbonFacingMode::Screen".into())),
            prop("UV0Settings", Value::Struct { ty: "NiagaraRibbonUVSettings".into(), props: uv }),
        ]);
        out.push(Renderer { kind: "ribbon".into(), class: "CascadeRibbonEmitter".into(), props, material: req.material.clone(), ..Default::default() });
        if e.lights() {
            let bindings = HashMap::from([("Color".to_owned(), "LightColor".to_owned()), ("LightRadius".to_owned(), "LightRadius".to_owned())]);
            out.push(Renderer { kind: "light".into(), class: "CascadeLight".into(), props: Properties(vec![prop("RadiusScale", Value::Float(1.0))]), bindings, ..Default::default() });
        }
        return out;
    }
    match &lod.mesh {
        Some(m) => {
            let facing = match req.align {
                Align::Velocity => "Velocity",
                Align::TypeSpecific if m.face_camera => "CameraPosition",
                _ => "Default",
            };
            let props = Properties(vec![prop("FacingMode", Value::Name(format!("ENiagaraMeshFacingMode::{facing}")))]);
            let material = if m.override_material { req.material.clone() } else { None };
            out.push(Renderer {
                kind: "mesh".into(),
                class: "CascadeMeshEmitter".into(),
                props,
                material,
                meshes: m.mesh.iter().cloned().collect(),
                override_materials: if m.override_material { vec![] } else { m.materials.clone() },
                ..Default::default()
            });
        }
        None => {
            let (alignment, facing) = match (req.align, lock) {
                (_, 1..=6) => ("Unaligned", "CustomFacingVector"),
                (_, 7..=9) => ("CustomAlignment", "FaceCamera"),
                (Align::Velocity, _) => ("VelocityAligned", "FaceCamera"),
                (Align::FacingCameraPosition, _) => ("Unaligned", "FaceCameraPosition"),
                _ => ("Unaligned", "FaceCamera"),
            };
            let sub_blend = req.sub_blend && !req.sub_none;
            let mut props = vec![
                prop("Alignment", Value::Name(format!("ENiagaraSpriteAlignment::{alignment}"))),
                prop("FacingMode", Value::Name(format!("ENiagaraSpriteFacingMode::{facing}"))),
                prop("SubImageSize", Value::Vector2D([req.sub_images[0] as f32, req.sub_images[1] as f32])),
                prop("bSubImageBlend", Value::Bool(sub_blend)),
            ];
            match req.sort {
                Sort::ViewDepth => props.push(prop("SortMode", Value::Name("ENiagaraSortMode::ViewDepth".into()))),
                Sort::Distance => props.push(prop("SortMode", Value::Name("ENiagaraSortMode::ViewDistance".into()))),
                Sort::None => {}
            }
            // GPU sprites: UE's pivot offset (−0.5 = centred) → UV pivot.
            if let Some(pv) = lod.gpu.as_ref().and_then(|g| g.pivot) {
                props.push(prop("PivotInUVSpace", Value::Vector2D([-pv[0], -pv[1]])));
            }
            out.push(Renderer { kind: "sprite".into(), class: "CascadeSpriteEmitter".into(), props: Properties(props), material: req.material.clone(), ..Default::default() });
        }
    }
    if e.lights() {
        let bindings = HashMap::from([("Color".to_owned(), "LightColor".to_owned()), ("LightRadius".to_owned(), "LightRadius".to_owned())]);
        out.push(Renderer { kind: "light".into(), class: "CascadeLight".into(), props: Properties(vec![prop("RadiusScale", Value::Float(1.0))]), bindings, ..Default::default() });
    }
    out
}

/// A [`asset::Plan`] as a Niagara-shaped system the spell-VFX runtime draws.
pub fn system_of(plan: Arc<asset::Plan>) -> System {
    let emitters = plan
        .emitters
        .iter()
        .map(|e| {
            let pivot = e.lods.first().is_some_and(|l| l.modules.iter().any(|m| matches!(m, asset::Module::PivotOffset(_))));
            Emitter {
                name: e.name.clone(),
                enabled: true,
                gpu: false,
                local_space: e.lods.first().is_some_and(|l| l.req.local_space),
                interpolated_spawn: false,
                spawn: None,
                update: None,
                gpu_script: None,
                renderers: renderers(e),
                layout: data_layout(pivot),
                spawn_attributes: vec![],
                props: Properties::default(),
                requires_ids: false,
                handle_id: [0; 16],
                event_generators: vec![],
                event_handlers: vec![],
            }
        })
        .collect();
    System {
        path: plan.path.clone(),
        name: plan.name.clone(),
        emitters,
        spawn: None,
        update: None,
        layout: DataSetLayout::default(),
        spawn_instance_params: DataSetLayout::default(),
        update_instance_params: DataSetLayout::default(),
        user: ParamStore::default(),
        warmup_time: 0.0,
        warmup_ticks: 0,
        warmup_delta: 0.0,
        fixed_bounds: None,
        effect_type: None,
        props: Properties::default(),
        cascade: Some(plan),
    }
}

/// Decodes a Cascade system package for the spell-VFX runtime (see the module doc). What the
/// runtime leaves out is logged once per load.
pub fn load_system(p: &Provider, path: &str) -> Result<System> {
    anyhow::ensure!(enabled(), "Cascade runtime off (OPENHL_CASCADE=0)");
    let plan = asset::load_plan(p, path)?;
    if !plan.unsupported.is_empty() {
        eprintln!("cascade: {}: left out: {}", plan.name, plan.unsupported.join(", "));
    }
    Ok(system_of(Arc::new(plan)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The renderers read the Niagara attribute names they default to.
    #[test]
    fn layout_uses_renderer_default_names() {
        let l = data_layout(false);
        for slot in ["Position", "Color", "Velocity", "SpriteRotation", "SpriteSize", "SubImageIndex", "DynamicMaterial", "NormalizedAge", "MeshOrientation", "Scale", "CameraOffset"] {
            let name = crate::niagara::asset::default_binding(slot);
            assert!(l.find(name).is_some(), "{slot} -> {name}");
        }
        assert!(l.find("PivotOffset").is_none());
        assert!(data_layout(true).find("PivotOffset").is_some());
        let max = l.vars.iter().flat_map(|v| v.floats.iter()).max().copied().unwrap_or(0);
        assert!((max as usize) < layout::FLOATS);
    }

    /// The waterfall splash becomes one sprite renderer with HL's material and 5×5 blended SubUV.
    #[test]
    fn waterfall_system_shape() {
        let sys = system_of(Arc::new(sim::tests_support::waterfall_splash()));
        assert_eq!(sys.emitters.len(), 1);
        let r = &sys.emitters[0].renderers[0];
        assert_eq!(r.kind, "sprite");
        assert_eq!(r.material.as_deref(), Some("/Game/VFX/MasterMaterials/Particles/MaterialInstance/PMI_lit_Water_Splash_Large"));
        assert_eq!(r.enum_prop("Alignment"), "Unaligned");
        assert_eq!(r.props.get("SubImageSize"), Some(&Value::Vector2D([5.0, 5.0])));
        assert_eq!(r.props.bool("bSubImageBlend"), Some(true));
        let cs = crate::niagara::sim::CompiledSystem::new(sys).expect("compiles");
        assert!(cs.emitters[0].runnable(), "Cascade emitters run without scripts");
    }

    /// A ribbon emitter becomes one ribbon renderer reading the Cascade rows' width and link
    /// order, tiled over `TilingDistance`.
    #[test]
    fn ribbon_emitter_renders_as_ribbon() {
        let lod = asset::Lod { enabled: true, ribbon: Some(asset::RibbonType { tiling_distance: 813.5, ..Default::default() }), ..Default::default() };
        let sys = system_of(Arc::new(asset::Plan { emitters: vec![asset::EmitterPlan { name: "rIBBON2".into(), lods: vec![lod] }], ..Default::default() }));
        let r = &sys.emitters[0].renderers[0];
        assert_eq!(r.kind, "ribbon");
        let uv = r.props.strukt("UV0Settings").expect("uv");
        assert_eq!(uv.name("DistributionMode"), Some("ENiagaraRibbonUVDistributionMode::TiledOverRibbonLength"));
        assert_eq!(uv.f32("TilingLength"), Some(813.5));
        let l = &sys.emitters[0].layout;
        for slot in ["RibbonWidth", "RibbonLinkOrder"] {
            assert!(l.find(r.binding(slot)).is_some(), "{slot}");
        }
        // The decoder's defaults (UE's) where the cooker leaves properties out.
        let t = asset::ribbon_type(&Properties(vec![prop("MaxParticleInTrailCount", Value::Int(100)), prop("TilingDistance", Value::Float(813.5))]));
        assert_eq!((t.max_trails, t.max_in_trail, t.tiling_distance, t.dead_on_deactivate), (1, 100, 813.5, true));
        assert_eq!(asset::ribbon_type(&Properties::default()).max_in_trail, 500);
    }

    /// `VFX_P_Imperious_Ribbon_Eyes_L` (needs HL, `--ignored`): its ribbon emitter (`rIBBON2`) is
    /// disabled in HL (both LODs `bEnabled` false), but before ribbon support the type data refused
    /// the whole system, so the eye glows (`EyeGlow_Ball` / `_Star`, `core_Shimmer`) never drew.
    /// Now it builds, the ribbon stays dark as in HL, and the glows spawn.
    #[test]
    #[ignore]
    fn imperius_eye_ribbon_from_install() {
        let install = crate::locate::find_install().expect("install");
        let p = Provider::for_install(&install).expect("provider");
        let plan = asset::load_plan(&p, "/Game/VFX/Particles/Magic/Imperious/VFX_P_Imperious_Ribbon_Eyes_L").expect("plan");
        let ri = plan.emitters.iter().position(|e| e.lods[0].ribbon.is_some()).expect("ribbon emitter");
        assert!(!plan.emitters[ri].lods[0].enabled, "HL ships the eye ribbon disabled");
        let plan = Arc::new(plan);
        let sys = system_of(plan.clone());
        assert_eq!(sys.emitters[ri].renderers[0].kind, "ribbon");
        let mut sim = sim::Sim::new(plan.clone(), 3);
        let mut st: Vec<crate::niagara::sim::EmitterState> = (0..plan.emitters.len())
            .map(|_| {
                let mut s = crate::niagara::sim::EmitterState::default();
                s.spawn_count_scale = 1.0;
                s
            })
            .collect();
        for k in 0..30 {
            let ctx = sim::Ctx { owner: crate::niagara::sim::Owner { position: [10.0 * k as f32, 0.0, 150.0], ..Default::default() }, ground: None };
            sim.tick(1.0 / 30.0, &ctx, &mut st);
        }
        assert_eq!(st[ri].particles.count, 0);
        let glow = plan.emitters.iter().position(|e| e.name == "EyeGlow_Ball").expect("glow");
        assert!(st[glow].particles.count > 0);
    }

    /// `P_Waterfall_Base` from the install (needs HL): two emitters, HL's lit materials, the
    /// GPU data and the SplashWidth / SpawnScale parameters.
    #[test]
    #[ignore]
    fn decodes_waterfall_from_install() {
        let install = crate::locate::find_install().expect("install");
        let p = Provider::for_install(&install).expect("provider");
        let plan = asset::load_plan(&p, "/Game/VFX/Particles/Ambient/Outdoor/P_Waterfall_Base").expect("plan");
        assert_eq!(plan.emitters.len(), 2);
        let mats: Vec<_> = plan.emitters.iter().filter_map(|e| e.lods[0].req.material.clone()).collect();
        assert!(mats.iter().any(|m| m.ends_with("PMI_lit_Waterfall")) && mats.iter().any(|m| m.ends_with("PMI_lit_Water_Splash_Large")), "{mats:?}");
        let splash = plan.emitters.iter().find(|e| e.name == "Splash_Large").expect("splash");
        let g = splash.lods[0].gpu.as_ref().expect("gpu");
        assert_eq!(g.misc.len(), 32);
        assert_eq!(g.constant_acceleration, [0.0, 0.0, -900.0]);
        assert_eq!(splash.lods[0].req.sub_images, [5, 5]);
        let mut sim = sim::Sim::new(Arc::new(plan), 1);
        let mut st: Vec<crate::niagara::sim::EmitterState> = (0..2)
            .map(|_| {
                let mut s = crate::niagara::sim::EmitterState::default();
                s.spawn_count_scale = 1.0;
                s
            })
            .collect();
        let ctx = sim::Ctx { owner: Default::default(), ground: None };
        for _ in 0..90 {
            sim.tick(1.0 / 30.0, &ctx, &mut st);
        }
        assert!(st.iter().all(|s| s.particles.count > 0), "{:?}", st.iter().map(|s| s.particles.count).collect::<Vec<_>>());
    }
}
