//! Dev-only: the material coverage ledger (docs/research/material-coverage.md).
//!
//! Counts, per area (castle, Hogsmeade, Overland), how many drawn instance × material pairs
//! every master material accounts for in the cached world tiers, and classifies each master by
//! how the client renders it ([`STATUS`], kept by the materials owner next to the ports). Usage:
//!
//! ```text
//! cargo run -p hlassets --example material_coverage [-- <rt_vN\world dir>] > docs/research/material-coverage.md
//! ```
//!
//! "Partial" counts as not done: the master has a port, but some of its parameters, switches or
//! texture slots are still ignored (listed in the gaps column). Seasonal / holiday overlays are
//! left out of the headline (they only draw during their event).
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use serde_json::Value;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum St {
    /// Ported from the kit graph: every parameter/switch/slot HL uses at High is honoured.
    Ported,
    /// Ported, but with the listed gaps.
    Partial,
    /// HL never draws it (helpers, blockers); skipped on purpose.
    Hidden,
    /// No port: the generic texture-slot mapping draws it.
    Generic,
}

impl St {
    fn label(self) -> &'static str {
        match self {
            St::Ported => "ported",
            St::Partial => "partial",
            St::Hidden => "hidden",
            St::Generic => "unported",
        }
    }
    fn done(self) -> bool {
        matches!(self, St::Ported | St::Hidden)
    }
}

/// master → (status, path in the client, gaps). Anything not listed is [`St::Generic`].
const STATUS: &[(&str, St, &str, &str)] = &[
    ("MM_BasicMRO", St::Ported, "plain path / layers BASIC", ""),
    ("MM_BasicSRO", St::Ported, "plain path / layers BASIC", ""),
    ("MM_BasicMRO_Detail", St::Ported, "layers DETAIL", ""),
    ("MM_BasicSRO_Detail", St::Ported, "layers DETAIL", ""),
    ("MM_BasicMROA", St::Ported, "layers MASKED", ""),
    ("MM_BasicSROA", St::Ported, "layers MASKED", ""),
    ("M_P_DetailLayer_Moss_HRO", St::Ported, "layers MOSS", ""),
    ("M_P_Detail2Layers_Moss_HRO", St::Ported, "layers MOSS", ""),
    ("MM_2LayersBlend", St::Ported, "layers LAYERS2", ""),
    ("MM_3LayersBlend", St::Ported, "layers LAYERS3", ""),
    ("MM_3layersBlend", St::Ported, "layers LAYERS3", ""),
    ("MM_Foliage_Master", St::Ported, "layers FOLIAGE (+ objects::wind sway, render::foliage season)", ""),
    ("MM_LeafStatics_MRO", St::Ported, "layers FOLIAGE", ""),
    ("MM_TreeLeaves", St::Ported, "layers FOLIAGE (+ MF_WorldPositionHueShift)", ""),
    ("MM_CombinedCrosshatch_Fixed_Normals", St::Ported, "layers FOLIAGE + imposter", ""),
    ("MM_Cloth", St::Ported, "layers CLOTH (wind MIs: objects::wind)", ""),
    ("MM_BlendPOM", St::Ported, "layers POM", ""),
    ("MM_LampInterior", St::Ported, "layers LAMP", ""),
    ("MM_Blend_Detail_Moss", St::Ported, "layers SIMPLE_MOSS", ""),
    ("MM_BasicSRO_Moss", St::Ported, "layers SIMPLE_MOSS", ""),
    ("MM_GlassOpaque", St::Ported, "layers GLASS_OPAQUE", ""),
    ("MM_HW_Rugs", St::Ported, "layers RUGS", ""),
    ("MM_Glass_Basic_Texture", St::Ported, "layers GLASS_TEX (HL's compiled translucent PS: `UseFakePBR` = MF_InteriorGlassReflection + MF_AdvancedFakeSpec with the cube strip; TLM_Volumetric specular folded into the diffuse; refraction is the renderer's distortion pass)", ""),
    ("MM_Sanc_Glass_Basic_Texture", St::Ported, "layers GLASS_TEX (HL's compiled PS = MM_Glass_Basic_Texture's FakePBR branch, emissive over the eye adaptation; the kit graph's cube parallax box feeds nothing)", ""),
    ("MM_Glass_Advanced_FakeSpec", St::Ported, "layers GLASS_FAKESPEC (HL's compiled translucent PS: sun fake specular, bump-offset content mask; OutdoorsDayTime = MP_EmissiveAdaptation default)", ""),
    ("MM_OL_RiverBank_A", St::Ported, "layers RIVERBANK (MF_Weather_Global_Water is identity: `Weather_Rain` off in every MI)", ""),
    ("MM_WorldAligned_DetailBlend", St::Ported, "layers WA_BLEND (+ double-layer distortion, MF_RoughnessClamp; MF_WaterlineInteraction_01 is off: no MI sets `Use Waterline Tech`, the compiled base pass reads no water cascade)", ""),
    ("TEST_MM_CliffRocks_ObjectDistanceBlend_Moss_New", St::Ported, "layers CLIFF", ""),
    ("MM_TreeBark_ObjectDistanceBlend_Moss", St::Ported, "layers CLIFF (bark, + wet-streak roughness / darkening)", ""),
    ("MM_Candles", St::Ported, "layers CANDLE", ""),
    ("MM_TransfigurationColorSwap_MROA", St::Ported, "layers TRANSFIG", ""),
    ("MM_LayeredDetailBlend", St::Ported, "layers LAYERED (+ double-layer distortion)", ""),
    ("MM_MaskedProxies", St::Ported, "generic + per-proxy array element (`<MI>@<i>`)", ""),
    ("MM_Glass_Textured_OpaqueCubeMap", St::Ported, "surfaces GLASS (kit graph; the retail master has the kit's parameter set, the MIs' `Interior_Cube_Map` / `Bluriness Cube` / day-night min-max / `Refract Ratio` are stale; RealExtCube as a 6-face strip; the LockSwitch < 0 physical branches are selected by no MI)", ""),
    ("MM_Glass_Emiss_Int_Cube", St::Partial, "surfaces FakeExt", "not checked against the kit graph"),
    ("MM_Invisible", St::Hidden, "world::tier NEVER_DRAWN", ""),
    ("MM_VolFog_3D", St::Hidden, "world::tier NEVER_DRAWN", ""),
    ("MM_WaterOccluder", St::Hidden, "surfaces Hidden", ""),
    ("VFX_MM_CandleFlame", St::Partial, "objects::vfx flames", "not checked against the kit graph"),
    ("MM_WorldAligned_SRO", St::Ported, "layers WA_SRO", ""),
    ("MM_BaseColor", St::Ported, "layers SIMPLE", ""),
    ("M_PlantBase", St::Ported, "layers SIMPLE", ""),
    ("M_HerbsMasterMaterial", St::Ported, "layers SIMPLE", ""),
    ("M_TestLeaves", St::Ported, "layers SIMPLE", ""),
    ("MM_CavDungeon_OptimisedWater_01", St::Partial, "surfaces Water (water module)", "not re-verified against the kit graph (caustics)"),
    ("MM_waterfall", St::Partial, "surfaces Waterfall (water module)", "not re-verified against the kit graph"),
    ("MM_waterfallBase", St::Partial, "surfaces Waterfall (water module)", "not re-verified against the kit graph"),
    ("MM_waterfall_Whitewater", St::Partial, "surfaces Waterfall (water module)", "not re-verified against the kit graph"),
    ("MM_Window_Opaque", St::Partial, "surfaces Window", "not checked against the kit graph"),
    ("MM_ClothMasked", St::Ported, "layers CLOTH_MASKED (+ objects::wind sway; `Use Advanced Color Adjusters` / `Hue` / `desaturation` are stale: not in the cooked master's parameters, no hue maths in the compiled base pass)", ""),
    ("MM_PlantsGrassMRO", St::Partial, "layers FOLIAGE (SRO specular)", "WPO: the retail master is far newer than the kit (Wind_Texture / Rain_Texture branch and sway, volumetric-spell flutter, `DisableActorDisplaceVegetation`, 50+ parameters): port from its compiled VS"),
    ("BaseFlattenMaterial", St::Ported, "plain path / layers FLATTEN", ""),
    ("MM_Prop", St::Ported, "layers PROP (VFX_MF_Corruption is the identity at rest: every MI has CorruptionScale 0 / CorruptionMin 0, so the compiled erosion saturate(m(5S+1) - (5S+2)(1 - max(Alpha x Scale, Min))) is 0)", ""),
    ("MM_Icicle", St::Ported, "layers ICICLE (+ MeshTag object bounds)", ""),
    ("VFX_M_AmbientPainting", St::Ported, "layers PAINTING (HL's compiled base pass: MF_BrushStroke, FuzzyShading, tan contrast; objects::video canvas twins + static canvases)", ""),
    ("WorldGridMaterial", St::Ported, "layers WORLD_GRID (HL's compiled base pass)", ""),
    ("M_P_Decal_TexCoords", St::Ported, "surfaces Decal", ""),
    ("M_P_Decal_TexCoords_Stain", St::Ported, "surfaces Decal", ""),
    ("M_P_Decal_Simple", St::Ported, "surfaces Decal", ""),
    ("M_P_Decal_MRO", St::Ported, "surfaces Decal", ""),
    ("M_P_Decal_Moss", St::Ported, "surfaces Decal", ""),
    ("M_P_Decal_Stain", St::Ported, "surfaces Decal", ""),
    ("MM_Overland_Coast_FoliageOnWater", St::Partial, "layers FOLIAGE (subsurface tex x colour, roughness / specular overrides, Diffuse Brightness x Leaf Color)", "WPO: floating on the water surface (Flow VT heightmap + wave cascades)"),
    ("VFX_GH_MM_SkyDome_Day", St::Partial, "surfaces SKYDOME day (kit graph; DitherTemporalAA drawn as its TAA-resolved coverage)", "MF_Distort_Texture branch (off in the only MI)"),
    ("VFX_MM_GH_SkyDome_CloudsDay", St::Ported, "surfaces SKYDOME clouds, near + far layers (kit graph)", ""),
    ("M_P_Decal_Diffuse_Opacity", St::Ported, "surfaces Decal", ""),
];

/// MIs whose static switches select a branch a master's port lacks: (master, static switch set
/// true, gap). Their pairs count as partial under a `<master> [<switch>]` row.
const PARTIAL_MIS: &[(&str, &str, &str)] = &[
    ("TEST_MM_CliffRocks_ObjectDistanceBlend_Moss_New", "Use Waterline Tech", "MF_WaterlineInteraction_01 (needs Flow's water render-target cascades)"),
    ("MM_ClothMasked", "ClothingTransition", "VFX_MF_ClothingTransition: the compiled base pass scales the Subsurface opacity (GBuffer CustomData.a) by a world-Z RemapValueRange (BlendLocation / BlendHeight / bDown); render::shading's constant thin transmission has no opacity input"),
];

/// Emissive kind per master (see the generated section).
const EMISSIVE_KIND: &[(&str, &str, &str)] = &[
    ("MM_BasicMRO / MM_BasicSRO / MM_BasicMRO_Detail", "display", "MF_AutoExposureAdaptation: MP_EmissiveAdaptation [1].w (AutoFinalMultiplierClamped) x [7] (AutoDebugMask)"),
    ("MM_BasicSRO_Detail", "-", "no emissive in the compiled base pass"),
    ("MM_Prop", "display", "MF_AutoExposureAdaptation"),
    ("MM_LampInterior", "display", "MF_AutoExposureAdaptation"),
    ("MM_Candles", "display", "MF_AutoExposureAdaptation"),
    ("MM_WorldAligned_DetailBlend / MM_LayeredDetailBlend (double-layer distortion)", "display", "MF_AutoExposureAdaptation (MIs with `Use Double Layer Distortion`)"),
    ("MM_Glass_Basic_Texture (UseFakePBR)", "display", "MF_AutoExposureAdaptation (applied twice)"),
    ("MM_Glass_Advanced_FakeSpec", "display", "MF_AutoExposureAdaptation"),
    ("MM_Sanc_Glass_Basic_Texture", "display", "emissive / EyeAdaptation (texture load at 0,0)"),
    ("MM_TransfigurationColorSwap_MROA", "display [I]", "MF_BloomAdaptation: MP_EmissiveAdaptation [0].z (FinalMultiplier) x [6] (BloomDebugMask), same adaptation family"),
    ("MM_Glass_Textured_OpaqueCubeMap", "scene", "no MP_EmissiveAdaptation, no EyeAdaptation: emissive x PreExposure only (surfaces GLASS)"),
];

fn area(kind: &str, key: &str) -> Option<&'static str> {
    match kind {
        "seasonal" | "holiday" => None,
        "town" | "town_interior" => Some("Hogsmeade"),
        "shell" if key.starts_with("hm") => Some("Hogsmeade"),
        "castle_wing" | "interior" | "shell" | "meal" => Some("Castle"),
        _ => Some("Overland"),
    }
}

#[derive(Default)]
struct Area {
    total: u64,
    /// master → (instances, MI → instances)
    masters: HashMap<String, (u64, HashMap<String, u64>)>,
}

fn read(p: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(p).ok()?).ok()
}

fn world_dir() -> anyhow::Result<PathBuf> {
    if let Some(a) = std::env::args().nth(1) {
        return Ok(PathBuf::from(a));
    }
    let install = hlassets::locate::find_install()?;
    Ok(hlassets::locate::cache_dir(&install.build_id)?.join(format!("rt_v{}", hlassets::cache::FORMAT_VERSION)).join("world"))
}

fn main() -> anyhow::Result<()> {
    let w = world_dir()?;
    let world = read(&w.join("world.json")).ok_or_else(|| anyhow::anyhow!("no world.json in {}", w.display()))?;
    let mut master_of: HashMap<String, String> = HashMap::new();
    let mut mesh_slots: HashMap<String, Vec<String>> = HashMap::new();
    let mut areas: BTreeMap<&str, Area> = BTreeMap::new();
    let mut tiers = 0usize;
    for r in world["regions"].as_array().into_iter().flatten() {
        let (kind, key) = (r["kind"].as_str().unwrap_or(""), r["key"].as_str().unwrap_or(""));
        let Some(a) = area(kind, key) else { continue };
        for (_, t) in r["tiers"].as_object().into_iter().flatten() {
            let Some(lv) = t.as_str().and_then(|t| read(&w.join(t).join("level.json"))) else { continue };
            tiers += 1;
            let ar = areas.entry(a).or_default();
            for rec in lv["instances"].as_array().into_iter().flatten() {
                let n = rec["transforms"].as_array().map_or(1, |t| t.len().max(1)) as u64;
                let mut mats: Vec<String> = rec["materials"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
                if mats.is_empty() {
                    let mesh = rec["mesh"].as_str().unwrap_or("");
                    mats = mesh_slots
                        .entry(mesh.to_owned())
                        .or_insert_with(|| read(&w.join("meshes").join(format!("{mesh}.json"))).and_then(|v| v["material_slots"].as_array().map(|s| s.iter().filter_map(Value::as_str).map(str::to_owned).collect())).unwrap_or_default())
                        .clone();
                }
                mats.sort();
                mats.dedup();
                for mi in mats {
                    let master = master_of
                        .entry(mi.clone())
                        .or_insert_with(|| {
                            let v = read(&w.join("materials").join(format!("{mi}.json")));
                            let m = v.as_ref().and_then(|v| v["chain"].as_array()?.last()?["name"].as_str().map(str::to_owned)).unwrap_or_else(|| "(no material JSON)".into());
                            match PARTIAL_MIS.iter().find(|p| p.0 == m && v.as_ref().is_some_and(|v| v["static_switches"][p.1]["value"].as_bool() == Some(true))) {
                                Some(p) => format!("{m} [{}]", p.1),
                                None => m,
                            }
                        })
                        .clone();
                    ar.total += n;
                    let e = ar.masters.entry(master).or_default();
                    e.0 += n;
                    *e.1.entry(mi).or_default() += n;
                }
            }
        }
    }
    let status = |m: &str| {
        if let Some(p) = PARTIAL_MIS.iter().find(|p| m == format!("{} [{}]", p.0, p.1)) {
            return (St::Partial, STATUS.iter().find(|s| s.0 == p.0).map_or("generic", |s| s.2), p.2);
        }
        STATUS.iter().find(|s| s.0 == m).map_or((St::Generic, "generic", ""), |s| (s.1, s.2, s.3))
    };
    println!("# Material coverage ledger\n");
    println!("Generated by `cargo run -p hlassets --example material_coverage` from the cached world tiers ({}, {tiers} tiers; seasonal and holiday overlays left out). A row counts **drawn instance × material pairs** (an instance with three materials counts three times). *Partial* counts as not done. Status legend: **ported** = the kit graph's maths with every High-quality parameter, switch and slot honoured; **partial** = ported with the listed gaps; **hidden** = HL never draws it; **unported** = the generic texture-slot mapping.\n", w.display());
    println!("| Area | Pairs | Done (ported + hidden) | Partial | Unported |\n|---|---|---|---|---|");
    for (name, a) in &areas {
        let sum = |f: &dyn Fn(St) -> bool| a.masters.iter().filter(|(m, _)| f(status(m).0)).map(|(_, v)| v.0).sum::<u64>();
        let pct = |x: u64| 100.0 * x as f64 / a.total.max(1) as f64;
        let (d, p, g) = (sum(&|s| s.done()), sum(&|s| s == St::Partial), sum(&|s| s == St::Generic));
        println!("| {name} | {} | {:.1} % | {:.1} % | {:.1} % |", a.total, pct(d), pct(p), pct(g));
    }
    for (name, a) in &areas {
        println!("\n## {name}\n\n| Master | Pairs | Share | MIs | Status | Path | Gaps |\n|---|---|---|---|---|---|---|");
        let mut rows: Vec<_> = a.masters.iter().collect();
        rows.sort_by(|x, y| y.1.0.cmp(&x.1.0).then(x.0.cmp(y.0)));
        for (m, (n, mis)) in rows {
            let (s, how, gaps) = status(m);
            println!("| `{m}` | {n} | {:.2} % | {} | {} | {how} | {gaps} |", 100.0 * *n as f64 / a.total.max(1) as f64, mis.len(), s.label());
        }
    }
    println!("\n## Emissive kind (compiled base pass)\n\nRendering lead's rule (2026-10-04): **display-referred** (HL cancels the eye adaptation) = no EXPOSURE_GAIN, Bevy `emissive_exposure_weight` 0; **scene-referred** (plain nits x PreExposure, the default for every other master) = x EXPOSURE_GAIN, weight 1. Read from each master's (or an emissive MI's) compiled pixel shaders; HL's runtime multipliers are taken as 1 [I]. Client list: `hlmaterial::layers::DISPLAY_REFERRED_EMISSIVE`.\n\n| Master | Kind | Evidence |\n|---|---|---|");
    for (m, kind, ev) in EMISSIVE_KIND {
        println!("| `{m}` | {kind} | {ev} |");
    }
    Ok(())
}
