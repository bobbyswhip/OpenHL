//! WP-A "material parameter coverage" (docs/research/render-gap-analysis.md §2.1): HL's
//! environment masters whose look a plain `StandardMaterial` can't express — the Basic masters'
//! additive adjusters, `MF_NormalHeight` and `BumpOffset`, the detail masters' `DetailTexturing`,
//! the moss detail layer (`M_P_DetailLayer_Moss_HRO`) and the vertex-colour 2/3-layer blends
//! (`MM_2LayersBlend`, `MM_3layersBlend`). Every formula here and in `layers.wgsl` is transcribed
//! from the master graph in the Creator Kit (uncooked `.uasset` expression exports, read with a
//! property parser; nodes are cited by name in the shader), at HL's High material quality
//! (`r.MaterialQualityLevel=1`: the `QualitySwitch` High input).
//!
//! The mechanism is `surfaces.rs`'s: hlmaterial builds the `StandardMaterial` (albedo, normal and
//! the *raw* packed mask, so `layers.wgsl` reads the master's own channel layout), records a
//! [`LayerSpec`] for the material name, and every entity drawing it is swapped onto a
//! [`LayersMaterial`] twin (`StandardMaterial` + [`LayersExt`], bindless). Textures beyond the
//! five `StandardMaterial` slots (moss, detail, layer B/C) go into the extension's own bindless
//! slots; they stream like any other because each is assigned to a hidden *companion*
//! `StandardMaterial` (five textures each) that a hidden proxy entity draws at the nearest
//! instance (`texstream` ranks textures by the `StandardMaterial`s on screen), scaled by the
//! texture's tiling so tiled detail maps get their sharper mips.
//!
//! Vertex colours (UE's layer / moss masks) arrive as [`ATTRIBUTE_HL_VC`] (hlmaterial keeps
//! glTF `COLOR_0` under that id, never as Bevy's `ATTRIBUTE_COLOR`, which a `StandardMaterial`
//! would multiply into the albedo); the twin's pipeline binds it to the vertex-colour location.
//!
//! Switches: `OPENHL_MATERIAL_LAYERS=0` (no twins: hlmaterial's plain mapping),
//! `OPENHL_MATERIAL_ADJUSTERS=0` (no adjusters on the plain path either),
//! `OPENHL_MATERIAL_BUMP=0` (no BumpOffset), `OPENHL_VERTEX_COLORS=0` (vertex colours dropped at load).

use std::collections::HashMap;

use bevy::{
    asset::uuid_handle,
    gltf::GltfMaterialName,
    mesh::{MeshVertexAttribute, MeshVertexBufferLayoutRef, morph::MeshMorphWeights, skinning::SkinnedMesh},
    pbr::{ExtendedMaterial, MaterialExtension, MaterialExtensionKey, MaterialExtensionPipeline},
    prelude::*,
    render::render_resource::{AsBindGroup, RenderPipelineDescriptor, ShaderType, SpecializedMeshPipelineError, VertexFormat},
    shader::ShaderRef,
};

use super::{Library, Log, MatJson, Slot, leaf};
use crate::objects::wind::WindMaterial;

pub type LayersMaterial = ExtendedMaterial<StandardMaterial, LayersExt>;
/// Moving-portrait canvases (MODE_PAINTING): [`LayersMaterial`]'s layout and shader as a type of its own.
pub type PaintingMaterial = ExtendedMaterial<StandardMaterial, PaintingExt>;

/// HL vertex colours (UE `FColor` as stored, RGBA unorm8; UE's VertexColor node reads it raw).
/// Id agreed with WP-B (`terrain/grass.rs` `ATTRIBUTE_HL_PIVOT` is 3_640_027_201). The layers
/// pipeline binds it at Bevy's vertex-colour location (5, `VERTEX_COLORS`); a custom vertex
/// shader that reads it next to the grass pivot uses location 21.
pub const ATTRIBUTE_HL_VC: MeshVertexAttribute = MeshVertexAttribute::new("HlVertexColor", 3_640_027_202, VertexFormat::Unorm8x4);

const SHADER: Handle<Shader> = uuid_handle!("541de642-dee5-406d-a32f-9cec706807fe");
/// `openhl::layers_wind` (params + wind sway for the vertex stages) and the two vertex shaders of
/// the twins that carry wind.
const WIND_LIB: Handle<Shader> = uuid_handle!("3014965b-4229-4a94-8da3-7176ed0106aa");
const WIND_VS: Handle<Shader> = uuid_handle!("8a1c2f4e-63b7-4d0a-9e25-c1d84b7f3a96");
const WIND_PREPASS_VS: Handle<Shader> = uuid_handle!("f0e7a3b2-1c4d-4e8f-b6a9-5d2c7e9b0a14");
/// `openhl::imposter` (crosshatch imposter normal + view fade) and the imposter twins' prepass fragment.
const IMPOSTER_LIB: Handle<Shader> = uuid_handle!("6b0f2d3e-8a41-4c57-9e1d-2f7a5c3b8e60");
const IMPOSTER_PREPASS: Handle<Shader> = uuid_handle!("c3a9e7f1-5d28-4b6e-a0f4-91d2b6c8e735");

/// `MM_BasicMRO` / `MM_BasicSRO`: additive adjusters, NormalHeight, partial saturation, BumpOffset.
pub const MODE_BASIC: u32 = 1;
/// `MM_BasicMRO_Detail` / `MM_BasicSRO_Detail`: Basic + DetailTexturing + detail mask.
pub const MODE_DETAIL: u32 = 2;
/// `M_P_DetailLayer_Moss_HRO`: DetailTexturing base + moss layer (MatLayerBlend_Standard).
pub const MODE_MOSS: u32 = 3;
/// `MM_2LayersBlend`: A/B HeightLerp by vertex colour R.
pub const MODE_LAYERS2: u32 = 4;
/// `MM_3layersBlend`: A/B by vertex colour G, then moss C by a vertex-colour channel mask.
pub const MODE_LAYERS3: u32 = 5;
/// `MM_Foliage_Master` / `MM_CombinedCrosshatch_Fixed_Normals` (TwoSidedFoliage): the
/// StandardMaterial shading as is, plus UE's `TwoSidedBxDF` transmission (wrap + GGX scatter)
/// with the material's own subsurface colour, instead of Bevy's Lambert diffuse transmission.
pub const MODE_FOLIAGE: u32 = 6;
/// `TEST_MM_CliffRocks_ObjectDistanceBlend_Moss_New` (Overland cliffs and rocks): base/blend
/// layers by an RGBA mask, world noise, cavity and lichen layers, detail normal, and the moss /
/// grass top blend on up-facing faces, tiled by the instance's radius.
pub const MODE_CLIFF: u32 = 7;
/// `MM_BasicMROA` / `MM_BasicSROA` (masked): opacity is the packed mask's A, so the raw mask goes
/// into the base-colour slot (Bevy's main pass *and* its prepass / shadow cut-out read their alpha
/// there) and the diffuse into extension slot 0.
pub const MODE_MASKED: u32 = 8;
/// `MM_Cloth` (curtains, banners, tablecloths that don't sway): per-pixel `Color Mask` palette,
/// FuzzyShading by the diffuse's alpha × `Fuzz Intensity`, flattened detail normal.
pub const MODE_CLOTH: u32 = 9;
/// `MM_BlendPOM` (castle floor tiles, cobbles): layer A parallax-occlusion mapped (UE's
/// ParallaxOcclusionMapping on its height), HeightLerp to layer B by vertex colour R.
pub const MODE_POM: u32 = 10;
/// `MM_LampInterior` (lanterns, candle lamps): the flame / interior picture parallax-offset behind
/// a top layer (alpha = where the lamp's frame covers it), glowing at every time of day.
pub const MODE_LAMP: u32 = 11;
/// `MM_Blend_Detail_Moss` (Hogsmeade / Overland stone trims): a plain base under a top-projected
/// world moss layer (`MF_Overland_SimpleMossMask`) on up-facing, vertex-alpha-painted faces.
pub const MODE_SIMPLE_MOSS: u32 = 12;
/// `MM_GlassOpaque` (Hogsmeade shop windows, bottles): view-dependent fake glass — darker
/// through the pane, brighter "outside" at grazing angles, the frame (base alpha) untouched.
pub const MODE_GLASS_OPAQUE: u32 = 13;
/// `MM_HW_Rugs` (castle rugs): 4–7 colour palette by colour masks over the fine weave, worn
/// patches by a wear mask, FuzzyShading.
pub const MODE_RUGS: u32 = 14;
/// `MM_Glass_Basic_Texture` (translucent jars, bottles, display cases): HL's fresnel-driven opacity
/// with a dirt layer; refraction is not drawn.
pub const MODE_GLASS_TEX: u32 = 15;
/// `MM_OL_RiverBank_A` (Overland river and bog banks): the object textures under MF_OL_RockTop_A's
/// moss/dirt top layer, tiled by the instance radius, where the top mask's alpha paints it.
pub const MODE_RIVERBANK: u32 = 16;
/// `MM_WorldAligned_DetailBlend` (castle and dungeon stone): two world-aligned layers blended by
/// height (vertex colour or a displacement map) over a UV0 base normal / mask.
pub const MODE_WA_BLEND: u32 = 17;
/// `MM_TransfigurationColorSwap_MROA` (Room of Requirement / castle props): the diffuse recoloured
/// from a swatch strip by the mask alpha, with metal / roughness variation and the glow pulse.
pub const MODE_TRANSFIG: u32 = 18;
/// `MM_Candles`: tinted diffuse, constant metal / spec / roughness, and the emissive with its
/// Fresnel falloff and MF_Flicker animated over time.
pub const MODE_CANDLE: u32 = 19;
/// `MM_LayeredDetailBlend` (castle dungeon / cavern rock): two DetailTexturing layers, B over A by
/// MF_HeightVC (vertex colour), then MF_DoubleLayers_Distortions.
pub const MODE_LAYERED: u32 = 20;
/// `MM_Icicle` (ML_Icicle ice layer): parallaxed bubble / noise / cloud layers, fuzzy-shaded
/// background-to-content colour, and the up-facing frost.
pub const MODE_ICICLE: u32 = 21;
/// `MM_WorldAligned_SRO` (castle walls): diffuse / normal / SRO all world-aligned.
pub const MODE_WA_SRO: u32 = 22;
/// `MM_ClothMasked` (banners, curtains, awnings): colour-mask palette, FuzzyShading, flattened
/// detail normal, opacity from the mask's A (sways through objects::wind's parameters).
pub const MODE_CLOTH_MASKED: u32 = 23;
/// `BaseFlattenMaterial` (merged-actor / proxy bakes) with packed or separate metal / roughness /
/// specular / AO textures; the constant-only ones stay on the plain path.
pub const MODE_FLATTEN: u32 = 24;
/// `MM_Prop` (rigged props: armour stands, weapons, cages): MRO / SRO / MROS mask selection,
/// view-angle base darkening, Fresnel-shaped flickering emissive.
pub const MODE_PROP: u32 = 25;
/// Small masters that are a straight texture → attribute wiring (kit graphs; [`SIMPLE`]).
pub const MODE_SIMPLE: u32 = 26;
/// `WorldGridMaterial` (UE's default material: HL draws it on mesh slots with no material, e.g.
/// station pose props and a few props' unassigned sections). Read from HL's compiled base-pass
/// pixel shader (shader library), not the kit: three samples of T_Default_Material_Grid_M and one
/// of _N, faded with the pixel depth.
pub const MODE_WORLD_GRID: u32 = 27;
/// `VFX_M_AmbientPainting` (moving portraits, objects::video): MF_BrushStroke over the canvas
/// (video frame or poster), FuzzyShading, the tan contrast and `x*0.85+0.05`. From HL's compiled
/// base pass (`material_shader` example), which the kit graph agrees with. See [`PaintingCanvas`].
pub const MODE_PAINTING: u32 = 28;
/// `MM_Glass_Advanced_FakeSpec` (crystal balls): translucent glass with MF_AdvancedFakeSpec's full
/// (sun-lit) calculation and a bump-offset content mask. From HL's compiled translucent base pass,
/// which differs from the kit graph (see [`glass_fakespec`]).
pub const MODE_GLASS_FAKESPEC: u32 = 29;
/// `MM_Cobweb_Additive` / `MM_Cobweb_Additive_Shimmer` / `MM_Cobweb_Masked` (spider webs; kit
/// graphs, see [`cobweb`]).
pub const MODE_COBWEB: u32 = 30;
/// `MM_ObjectDistanceBlend_Moss` (1,443 Overland MIs): the object's textures blended into a
/// world-aligned ground layer by painted vertex colour, plus the up-facing Overland moss.
pub const MODE_ODB_MOSS: u32 = 31;

/// A moving painting's canvas (`objects::painting_canvas`): its `StandardMaterial` keeps what
/// `objects::video` plays into the base slot (Bink flipbook frame or the poster, cropped by
/// `uv_transform` to the painting's cell); hlmaterial adds MF_BrushStroke's `BrushNormal` /
/// `BrushMap` in the normal / metallic-roughness slots and the twin here shades it
/// (layers.wgsl mode 28). `scalars` = the canvas MID's overrides over its `parent` MI.
#[derive(Component)]
pub struct PaintingCanvas {
    pub material: Handle<StandardMaterial>,
    pub parent: String,
    pub scalars: HashMap<String, f32>,
    /// `FrameScaleOffset` (the cell in the atlas / poster).
    pub cell: [f32; 4],
    /// The twin (set by hlmaterial), held here so it lives as long as the painting. `objects::video`
    /// plays into its base slot (the source keeps the poster for texture streaming).
    pub twin: Option<Handle<PaintingMaterial>>,
}

/// MODE_PAINTING parameters: v0 (BrushTiling, Distortion, Divider, Fuzz), v1 (FuzzCoreDarkness,
/// FuzzPower, FuzzEdgeBrightness, RoughnessMultiplier), v2 FrameScaleOffset. `get` reads the MID
/// over its MI; the defaults are the cooked master's (`CachedExpressionData` ScalarValues).
pub fn painting_params(get: &dyn Fn(&str) -> Option<f32>, cell: [f32; 4]) -> LayersParams {
    let s = |k: &str, d: f32| get(k).unwrap_or(d);
    let mut p = LayersParams { mode: MODE_PAINTING, ..default() };
    p.v[0] = Vec4::new(s("BrushTiling", 1.0), s("Distortion", 0.015), s("Divider", 25.0), s("Fuzz", 0.0));
    p.v[1] = Vec4::new(s("FuzzCoreDarkness", 0.8), s("FuzzPower", 6.0), s("FuzzEdgeBrightness", 0.8), s("RoughnessMultiplier", 4.5));
    p.v[2] = Vec4::from(cell);
    p
}

/// The [`PaintingMaterial`] twin of a painting canvas' `StandardMaterial`. `sync_materials` copies
/// the source's brush maps and texture-stream swaps into it (not its base colour / UV: those are
/// `objects::video`'s); [`swap_canvases`] gives each canvas primitive a hidden proxy drawing the
/// source so its textures keep streaming.
pub fn canvas_twin(specs: &mut LayerSpecs, paint_mats: &mut Assets<PaintingMaterial>, std_mats: &Assets<StandardMaterial>, source: &Handle<StandardMaterial>, params: LayersParams) -> Option<Handle<PaintingMaterial>> {
    let src = std_mats.get(source)?;
    let id = source.id();
    let h = specs.canvases.entry(id).or_insert_with(|| paint_mats.add(PaintingMaterial { base: twin_base(src, MODE_PAINTING), extension: PaintingExt::new(params) }));
    Some(h.clone())
}

/// A painting twin's base from its source, keeping the twin's own base colour texture and UV
/// transform (the video frame, or the poster `objects::video` mirrors).
fn canvas_base(src: &StandardMaterial, cur: &StandardMaterial) -> StandardMaterial {
    let mut b = twin_base(src, MODE_PAINTING);
    b.base_color_texture = cur.base_color_texture.clone();
    b.uv_transform = cur.uv_transform;
    b
}

/// Painting canvas primitives (objects::attach_meshes gives them the canvas `StandardMaterial`,
/// no glTF material name): swapped onto their twin.
type NewCanvas<'a> = (Entity, &'a MeshMaterial3d<StandardMaterial>, Option<&'a Mesh3d>);
type NewCanvasFilter = (Added<MeshMaterial3d<StandardMaterial>>, Without<GltfMaterialName>, Without<LayersProxy>, Without<SkinnedMesh>, Without<MeshMorphWeights>);

fn swap_canvases(mut commands: Commands, specs: Res<LayerSpecs>, q: Query<NewCanvas, NewCanvasFilter>) {
    if specs.canvases.is_empty() {
        return;
    }
    for (e, mat, mesh) in &q {
        let id = mat.0.id();
        let Some(twin) = specs.canvases.get(&id) else { continue };
        commands.entity(e).try_remove::<MeshMaterial3d<StandardMaterial>>().try_insert(MeshMaterial3d(twin.clone()));
        // The source (poster, brush maps) keeps streaming through a hidden twin of this primitive.
        if let Some(mesh) = mesh {
            let _p = commands.spawn((Name::new("painting texture proxy"), Mesh3d(mesh.0.clone()), MeshMaterial3d(mat.0.clone()), Transform::IDENTITY, Visibility::Hidden, LayersProxy, ChildOf(e))).id();
            // Stands in for the drawn canvas: on screen for the streamer (texture sharpness 2026-10-12).
            #[cfg(not(target_arch = "wasm32"))]
            commands.entity(_p).insert(crate::texstream::DemandProxy);
        }
    }
}

/// One straight-wired master: (master, base colour texture param, base colour vector param,
/// normal param, mask param, mask channel per (metal, rough, AO, spec) — 0..3 = R..A, 4 = the
/// constant), (metal, rough, spec) constant params with their kit defaults.
type SimpleWiring = (&'static str, Option<&'static str>, Option<&'static str>, Option<&'static str>, Option<&'static str>, [u32; 4], [(&'static str, f32); 3]);
const SIMPLE: &[SimpleWiring] = &[
    // MM_BaseColor: BaseColor = `Base Color`, Metallic / Roughness constants (Specular is unwired).
    ("MM_BaseColor", None, Some("Base Color"), None, None, [4, 4, 4, 4], [("Metallic", 1.0), ("Roughness", 0.7), ("", 0.5)]),
    // M_PlantBase / M_HerbsMasterMaterial: BaseColor (A = opacity mask), Mask R/G/B = metal / rough / AO.
    ("M_PlantBase", Some("BaseColor"), None, Some("Normal"), Some("Mask"), [0, 1, 2, 4], [("", 0.0), ("", 0.5), ("", 0.5)]),
    ("M_HerbsMasterMaterial", Some("Diffuse"), None, Some("Normal"), Some("Mask"), [0, 1, 4, 4], [("", 0.0), ("", 0.5), ("", 0.5)]),
    // M_TestLeaves: BaseColor only (UE defaults: metal 0, roughness 0.5, specular 0.5).
    ("M_TestLeaves", Some("T:T_TestLeaves_D"), None, None, None, [4, 4, 4, 4], [("", 0.0), ("", 0.5), ("", 0.5)]),
];

/// `BaseFlattenMaterial`: which properties come from textures (else the `*Const` scalars).
fn flatten_textured(m: &MatJson) -> bool {
    ["PackMetallic", "PackRoughness", "PackSpecular", "UseMetallic", "UseRoughness", "UseSpecular", "UseAmbientOcclusion"].iter().any(|k| m.switch(k) == Some(true))
}

/// Partial desaturation (`MF_PartialSaturation`) on the base colour.
pub const F_SAT: u32 = 1;
/// BumpOffset on UV0 (height from the base mask's A).
pub const F_BUMP: u32 = 2;
/// The base mask's R is metallic (MRO layout); else metallic is `v[1].w`.
pub const F_MASK_METAL: u32 = 4;
/// MOSS: world-aligned moss (`MF_WTombMoss`, triplanar) instead of UV moss (`MF_WTombMoss_NonTile`).
pub const F_WORLD_ALIGNED: u32 = 8;
/// LAYERS2: `Add_Wind_CharacterResponse` mask (vertex red + upward faces) instead of vertex red.
pub const F_UP_MASK: u32 = 16;
/// DETAIL: master default detail diffuse (`base_white_d`) is sampled as white.
pub const F_DETAIL_WHITE: u32 = 32;
/// Emissive fresnel (`MM_BasicMRO`: lerp to `Emissive Fresnel Color` by `Fresnel`).
pub const F_FRESNEL: u32 = 64;
/// LAYERS2/3: layer A's mask R is metal-less specular (`Use SROH for A`).
pub const F_A_SRO: u32 = 128;
pub const F_B_SRO: u32 = 256;
pub const F_C_SRO: u32 = 512;
/// LAYERS3: `MRO is SRO` (metallic is the constant `Metalic adjuster`).
pub const F_METAL_CONST: u32 = 1024;
/// MASKED: the base-colour slot holds the raw packed mask (diffuse in extension slot 0).
pub const F_MASK_IN_BASE: u32 = 2048;
/// MASKED (`MM_BasicSROA` `Use Packed Alpha`): Specular 0.5, Roughness 1, AO 1 constants.
pub const F_PACKED_ALPHA: u32 = 4096;
/// CLOTH: the colour mask is projected in world space (`WorldAlignedColorMask`, XY plane, `ColorSize`).
pub const F_WORLD_COLOR_MASK: u32 = 8192;
/// POM: `Use MROH` (R is metallic; Specular stays 0.5) instead of R = specular.
pub const F_USE_MROH: u32 = 16384;
/// LAMP: `Use MRO` (metal / roughness / AO from the MRO map; else roughness = top layer alpha).
pub const F_USE_MRO: u32 = 32768;
/// MOSS (`M_P_Detail2Layers_Moss_HRO`): the base is a HeightLerp of layers A and B by vertex red.
pub const F_TWO_LAYERS: u32 = 65536;
/// SIMPLE_MOSS: `Ground Mask Use as SRO` (the moss mask's R is its specular).
pub const F_GROUND_SRO: u32 = 131072;
/// FOLIAGE: the subsurface colour is a texture (extension slot 0) × v12 (`MM_LeafStatics_MRO`).
pub const F_SSS_TEX: u32 = 262144;
/// RUGS: `Second color masks` (colours 5–7 by `Color Mask 2`).
pub const F_SECOND_MASKS: u32 = 524288;
/// RUGS: `Rug Wrinkles` (RNM of the rotated wrinkle normal).
pub const F_WRINKLES: u32 = 1048576;
/// FOLIAGE twin taking over a swaying entity from `objects::wind`: v14 / v15 = its `WindParams`
/// a / b, displaced in `layers_vs.wgsl` / `layers_prepass_vs.wgsl` (layers_wind.wgsl).
pub const F_WIND: u32 = 2097152;
/// Modes whose shader reads HL's vertex colours (`ATTRIBUTE_HL_VC`): MOSS (alpha; + red with
/// two layers), LAYERS2 / LAYERS3, POM and SIMPLE_MOSS.
pub fn reads_vertex_colors(mode: Option<u32>) -> bool {
    matches!(mode, Some(MODE_MOSS | MODE_LAYERS2 | MODE_LAYERS3 | MODE_POM | MODE_SIMPLE_MOSS | MODE_WA_BLEND | MODE_LAYERED))
}

/// CLIFF / RIVERBANK / MOSS with `Use_Virtual_Texturing_Terrain_Blend` (Overland branch): HL's
/// `MF_Virtual_Texturing_Terrain_Blend` toward the ground (terrain/vt.rs) near the terrain height.
/// v15 = (Distance_Near m, Distance_Far m, Z_Offset_Near, Z_Offset_Far), v13 = (Z_Contrast,
/// Value_Blend_Offset m, Value_Blend_Range m, -).
pub const F_TERRAIN_BLEND: u32 = 4194304;
/// FOLIAGE on `MM_CombinedCrosshatch_Fixed_Normals` (far-field, docs/research/far-field-rendering.md):
/// camera-space normal map + view-angle dithered fade (`LAYERS_IMPOSTER`, imposter.wgsl), also in
/// the prepass. `OPENHL_IMPOSTER_NORMALS=0` = the plain FOLIAGE shading on the cards.
pub const F_IMPOSTER: u32 = 8388608;
/// FOLIAGE `MM_TreeLeaves` with a `Hue Shift Range`: MF_WorldPositionHueShift per instance
/// (v11.x = the range).
pub const F_HUE: u32 = 1 << 29;
/// SIMPLE_MOSS for `MM_BasicSRO_Moss`: the BasicSRO base (adjusters, NormalHeight, SRO specular)
/// and MF_Overland_Moss's FuzzyShading × `Moss Color`.
pub const F_SRO_MOSS: u32 = 1 << 30;
/// FOLIAGE: the packed mask's R is Specular, not Metallic (`MM_PlantsGrassMRO`'s SRO).
pub const F_MASK_SPEC: u32 = 1 << 31;
/// FOLIAGE `MM_Foliage_Master` `Use Backface Normal fix`: tangent normal × TwoSidedSign before UE's
/// own back-face flip, so back faces shade with the front normal (HL's compiled base pass). Shares
/// its bit with `F_WA_B` (WA_BLEND only; flags are per mode).
pub const F_FOL_BACKFACE_FIX: u32 = 1 << 24;
/// FOLIAGE `MM_Foliage_Master` `PointNormalsUpOverDistance` (MF_Grass_Upward_Normals): normals bend
/// toward the object's up with camera distance, roughness rises. v10 = (Near / Far upward blend
/// intensity, blend distance range cm, distant roughness offset). Shares its bit with `F_WA_VC`.
pub const F_FOL_UP_NORMALS: u32 = 1 << 25;

fn imposter_normals() -> bool {
    !std::env::var("OPENHL_IMPOSTER_NORMALS").is_ok_and(|v| v == "0")
}

/// Extension texture slots (five per companion `StandardMaterial`).
pub const EXT_SLOTS: usize = 16;
const PER_COMPANION: usize = 5;
const COMPANION_SLOTS: [Slot; PER_COMPANION] = [Slot::Base, Slot::Normal, Slot::MetalRough, Slot::Occlusion, Slot::Emissive];

/// The streamed world's UE origin (cm; world/stream.rs sets it on load). Our world positions are
/// `(ue − origin)` swizzled, so absolute UE positions in material parameters (`LightPositionWS`)
/// are rebased by it before they reach the shader's `ue_pos` frame.
static WORLD_ORIGIN_UE_CM: std::sync::Mutex<[f32; 3]> = std::sync::Mutex::new([354430.0, -443246.0, -83000.0]);

pub fn set_world_origin(o: [f32; 3]) {
    if let Ok(mut g) = WORLD_ORIGIN_UE_CM.lock() {
        *g = o;
    }
}

fn world_origin() -> Vec3 {
    Vec3::from(WORLD_ORIGIN_UE_CM.lock().map_or([354430.0, -443246.0, -83000.0], |g| *g))
}

/// The per-material uniform. `v` meaning per mode: see `layers.wgsl`.
#[derive(Clone, Copy, Debug, ShaderType)]
pub struct LayersParams {
    pub mode: u32,
    pub flags: u32,
    /// Bit i: extension slot i holds its texture (set by [`sync_materials`] as they stream in).
    pub tex: u32,
    /// HL emissive values (UE units) → ours: `light_units::EXPOSURE_GAIN` for scene-referred
    /// masters, 1 for display-referred ones ([`emissive_gain`]; set per material in `map`).
    pub gain: f32,
    pub v: [Vec4; 16],
}

impl Default for LayersParams {
    fn default() -> Self {
        LayersParams { mode: 0, flags: 0, tex: 0, gain: crate::world::light_units::EXPOSURE_GAIN, v: [Vec4::ZERO; 16] }
    }
}

/// Bindless like `SurfaceExt` / `WindExt` (docs/design/render-performance.md): every layers
/// material sits in one set of slabs and multi-draws with the others; no per-material bind groups.
/// [`PaintingExt`] is the same layout (so `layers.wgsl` draws it unchanged) as its own material
/// type: its own small slab, so a playing portrait's frame steps never re-prepare the big one.
macro_rules! layers_ext {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
        #[data(50, LayersParams, binding_array(101))]
        #[bind_group_data(LayersKey)]
        #[bindless(index_table(range(50..89), binding(100)))]
        pub struct $name {
            pub p: LayersParams,
            #[texture(51)]
            #[sampler(52)]
            pub t0: Option<Handle<Image>>,
            #[texture(53)]
            #[sampler(54)]
            pub t1: Option<Handle<Image>>,
            #[texture(55)]
            #[sampler(56)]
            pub t2: Option<Handle<Image>>,
            #[texture(57)]
            #[sampler(58)]
            pub t3: Option<Handle<Image>>,
            #[texture(59)]
            #[sampler(60)]
            pub t4: Option<Handle<Image>>,
            #[texture(61)]
            #[sampler(62)]
            pub t5: Option<Handle<Image>>,
            #[texture(63)]
            #[sampler(64)]
            pub t6: Option<Handle<Image>>,
            #[texture(65)]
            #[sampler(66)]
            pub t7: Option<Handle<Image>>,
            #[texture(67)]
            #[sampler(68)]
            pub t8: Option<Handle<Image>>,
            #[texture(69)]
            #[sampler(70)]
            pub t9: Option<Handle<Image>>,
            #[texture(71)]
            #[sampler(72)]
            pub t10: Option<Handle<Image>>,
            #[texture(73)]
            #[sampler(74)]
            pub t11: Option<Handle<Image>>,
            #[texture(75)]
            #[sampler(76)]
            pub t12: Option<Handle<Image>>,
            #[texture(77)]
            #[sampler(78)]
            pub t13: Option<Handle<Image>>,
            #[texture(79)]
            #[sampler(80)]
            pub t14: Option<Handle<Image>>,
            #[texture(81)]
            #[sampler(82)]
            pub t15: Option<Handle<Image>>,
            /// The world's landscape max heights for the far terrain sun shadow on rocks
            /// (`terrain::heightshadow::HEIGHT_TEXTURE`, the same handle in every material).
            #[texture(83)]
            #[sampler(84)]
            pub heights: Handle<Image>,
            /// The terrain-blend stand-in (`terrain::vt`): ground height (r + g) and colour around the camera.
            #[texture(85)]
            #[sampler(86)]
            pub vt_height: Handle<Image>,
            #[texture(87)]
            #[sampler(88)]
            pub vt_albedo: Handle<Image>,
        }

        impl From<&$name> for LayersParams {
            fn from(e: &$name) -> Self {
                e.p
            }
        }

        impl From<&$name> for LayersKey {
            fn from(e: &$name) -> Self {
                LayersKey { wind: e.p.flags & F_WIND != 0, foliage: e.p.mode == MODE_FOLIAGE, imposter: e.p.mode == MODE_FOLIAGE && e.p.flags & F_IMPOSTER != 0, main_depth_write: main_cutout_differs(&e.p) }
            }
        }
    };
}

layers_ext!(LayersExt);
layers_ext!(
    /// The painting canvases' twin extension ([`PaintingMaterial`], `objects::video`).
    PaintingExt
);

/// Pipeline key: twins that carry wind get the swaying vertex shaders; FOLIAGE gets its own lean
/// fragment shader (`LAYERS_FOLIAGE`: foliage is the heaviest overdraw, it shouldn't pay the
/// register cost of the other modes). Everything else shares one pipeline (fewer batch sets: the
/// render thread, not the GPU, is the frame's limit).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct LayersKey {
    wind: bool,
    foliage: bool,
    imposter: bool,
    /// The main pass's cut-out differs from the prepass's (which cuts on the base alpha), so the
    /// main pass must keep writing depth under `OPENHL_PREPASS_DEPTH_READONLY` (review fix D1).
    main_depth_write: bool,
}

/// Modes whose main-pass opacity is not the base colour's alpha (the prepass and shadow cut-out):
/// `MM_Prop` with `MaskOnDiffuse` < 1 (opacity lerps MRO.A / SRO.A toward D.A), and masked
/// `MM_Cobweb_Masked` without `Use Packed Texture` (opacity from Alpha_Mask.R or SROA.A plus the
/// edge dither).
pub(crate) fn main_cutout_differs(p: &LayersParams) -> bool {
    (p.mode == MODE_PROP && p.v[0].z < 1.0) || (p.mode == MODE_COBWEB && p.v[3].z == 2.0 && p.v[3].w == 0.0)
}

impl LayersExt {
    pub(crate) fn new(p: LayersParams) -> Self {
        LayersExt { p, t0: None, t1: None, t2: None, t3: None, t4: None, t5: None, t6: None, t7: None, t8: None, t9: None, t10: None, t11: None, t12: None, t13: None, t14: None, t15: None, heights: crate::terrain::heightshadow::HEIGHT_TEXTURE, vt_height: crate::terrain::vt::HEIGHT, vt_albedo: crate::terrain::vt::ALBEDO }
    }

    fn slots(&self) -> [&Option<Handle<Image>>; EXT_SLOTS] {
        [&self.t0, &self.t1, &self.t2, &self.t3, &self.t4, &self.t5, &self.t6, &self.t7, &self.t8, &self.t9, &self.t10, &self.t11, &self.t12, &self.t13, &self.t14, &self.t15]
    }

    fn slot_mut(&mut self, i: usize) -> Option<&mut Option<Handle<Image>>> {
        Some(match i {
            0 => &mut self.t0,
            1 => &mut self.t1,
            2 => &mut self.t2,
            3 => &mut self.t3,
            4 => &mut self.t4,
            5 => &mut self.t5,
            6 => &mut self.t6,
            7 => &mut self.t7,
            8 => &mut self.t8,
            9 => &mut self.t9,
            10 => &mut self.t10,
            11 => &mut self.t11,
            12 => &mut self.t12,
            13 => &mut self.t13,
            14 => &mut self.t14,
            15 => &mut self.t15,
            _ => return None,
        })
    }
}

impl MaterialExtension for LayersExt {
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Handle(SHADER)
    }

    /// Render lead v12 (vendored bevy_pbr depth-only shadows): wind twins swap in
    /// `WIND_PREPASS_VS` below, which reads the wind parameters from the material bind group, so
    /// their opaque shadow draws must keep it. Every other layers material casts depth-only.
    fn openhl_depth_only_reads_material(&self) -> bool {
        self.p.flags & F_WIND != 0
    }

    fn specialize(_: &MaterialExtensionPipeline, descriptor: &mut RenderPipelineDescriptor, layout: &MeshVertexBufferLayoutRef, key: MaterialExtensionKey<Self>) -> Result<(), SpecializedMeshPipelineError> {
        let prepass = descriptor.vertex.shader_defs.iter().any(|d| matches!(d, bevy::shader::ShaderDefVal::Bool(n, true) if n == "PREPASS_PIPELINE"));
        // Swaying foliage: the same displacement in every pass (depth, shadows, motion vectors).
        if key.bind_group_data.wind {
            descriptor.vertex.shader = if prepass { WIND_PREPASS_VS } else { WIND_VS };
        }
        if key.bind_group_data.foliage
            && let Some(f) = descriptor.fragment.as_mut()
        {
            f.shader_defs.push("LAYERS_FOLIAGE".into());
        }
        // Review fix D1 (vendored `OPENHL_PREPASS_DEPTH_READONLY`): keep the main pass's depth write.
        if key.bind_group_data.main_depth_write
            && !prepass
            && let Some(f) = descriptor.fragment.as_mut()
        {
            f.shader_defs.push("OPENHL_MAIN_DEPTH_WRITE".into());
        }
        // `OPENHL_TERRAIN_BLEND_DEBUG=1` (diagnostic view): the terrain-blend mask instead of the lit colour.
        if !prepass
            && std::env::var("OPENHL_TERRAIN_BLEND_DEBUG").is_ok_and(|v| v == "1")
            && let Some(f) = descriptor.fragment.as_mut()
        {
            f.shader_defs.push("LAYERS_BLEND_DEBUG".into());
        }
        // Crosshatch imposters: the same view fade in the prepass (depth, normals, shadows) as in the
        // main pass, or the prepass would keep depth where the main pass discards (holes).
        if key.bind_group_data.imposter
            && let Some(f) = descriptor.fragment.as_mut()
        {
            f.shader_defs.push("LAYERS_IMPOSTER".into());
            // `OPENHL_IMPOSTER_DEBUG=1` (diagnostic): imposter pixels tinted magenta.
            if std::env::var("OPENHL_IMPOSTER_DEBUG").is_ok_and(|v| v == "1") {
                f.shader_defs.push("LAYERS_IMPOSTER_DEBUG".into());
            }
            // `OPENHL_IMPOSTER_TEMPORAL=1`: the edge-on fade's noise walks per frame (opt-in).
            if std::env::var("OPENHL_IMPOSTER_TEMPORAL").is_ok_and(|v| v == "1") {
                f.shader_defs.push("IMPOSTER_TEMPORAL".into());
            }
            if prepass {
                f.shader = IMPOSTER_PREPASS;
            }
        }
        bind_hl_vc(descriptor, layout, prepass)
    }
}

/// Main pass only (the prepass doesn't shade): HL's vertex colours at Bevy's colour location,
/// with VERTEX_COLORS so the vertex shader passes them on. layers.wgsl takes them out of
/// `in.color` before the StandardMaterial code could multiply them in.
fn bind_hl_vc(descriptor: &mut RenderPipelineDescriptor, layout: &MeshVertexBufferLayoutRef, prepass: bool) -> Result<(), SpecializedMeshPipelineError> {
    if prepass || !layout.0.contains(ATTRIBUTE_HL_VC) || layout.0.contains(Mesh::ATTRIBUTE_COLOR) {
        return Ok(());
    }
    let vc = layout.0.get_layout(&[ATTRIBUTE_HL_VC.at_shader_location(5)])?;
    if let Some(b) = descriptor.vertex.buffers.first_mut() {
        b.attributes.extend(vc.attributes);
        descriptor.vertex.shader_defs.push("VERTEX_COLORS".into());
        if let Some(f) = descriptor.fragment.as_mut() {
            f.shader_defs.push("VERTEX_COLORS".into());
        }
    }
    Ok(())
}

/// A default painting extension (objects::video tests).
#[cfg(test)]
pub(crate) fn painting_ext_for_tests() -> PaintingExt {
    PaintingExt::new(LayersParams { mode: MODE_PAINTING, ..default() })
}

impl PaintingExt {
    fn new(p: LayersParams) -> Self {
        let l = LayersExt::new(p);
        PaintingExt { p: l.p, t0: None, t1: None, t2: None, t3: None, t4: None, t5: None, t6: None, t7: None, t8: None, t9: None, t10: None, t11: None, t12: None, t13: None, t14: None, t15: None, heights: l.heights, vt_height: l.vt_height, vt_albedo: l.vt_albedo }
    }
}

/// The painting canvases share `layers.wgsl` (mode 28) and its vertex-colour binding; no wind,
/// foliage or imposter variants.
impl MaterialExtension for PaintingExt {
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Handle(SHADER)
    }

    fn specialize(_: &MaterialExtensionPipeline, descriptor: &mut RenderPipelineDescriptor, layout: &MeshVertexBufferLayoutRef, _key: MaterialExtensionKey<Self>) -> Result<(), SpecializedMeshPipelineError> {
        let prepass = descriptor.vertex.shader_defs.iter().any(|d| matches!(d, bevy::shader::ShaderDefVal::Bool(n, true) if n == "PREPASS_PIPELINE"));
        bind_hl_vc(descriptor, layout, prepass)
    }
}

// ---------------------------------------------------------------------------
// Specs and twins
// ---------------------------------------------------------------------------

/// What hlmaterial decided for one material name.
#[derive(Clone, Debug)]
pub struct LayerSpec {
    pub params: LayersParams,
    /// Hidden `StandardMaterial`s holding the extension textures (slot i = companion i / 5,
    /// field i % 5 in [`COMPANION_SLOTS`] order).
    companions: Vec<Handle<StandardMaterial>>,
    /// UV tiling of each extension slot relative to UV0 (texture streaming demand).
    tiling: [f32; EXT_SLOTS],
}

#[derive(Resource, Default)]
pub struct LayerSpecs {
    pub by_name: HashMap<String, LayerSpec>,
    twins: HashMap<AssetId<StandardMaterial>, Twin>,
    /// Companion → (twin source, companion index).
    by_companion: HashMap<AssetId<StandardMaterial>, (AssetId<StandardMaterial>, usize)>,
    /// `objects::wind` twin → the layers twin (source) that took its entities over.
    by_wind: HashMap<AssetId<WindMaterial>, AssetId<StandardMaterial>>,
    pub swapped: usize,
    /// Some spec reads UE ObjectBounds ([`tag_object_bounds`] has work).
    bounds_users: bool,
    /// Painting canvas source -> its [`PaintingMaterial`] twin ([`canvas_twin`]).
    canvases: HashMap<AssetId<StandardMaterial>, Handle<PaintingMaterial>>,
}

impl LayerSpecs {
    /// The layers mode a material (glTF material name) was mapped to, if any.
    pub fn mode_of(&self, name: &str) -> Option<u32> {
        self.by_name.get(name).map(|s| s.params.mode)
    }
}

struct Twin {
    source: Handle<StandardMaterial>,
    layers: Handle<LayersMaterial>,
    companions: Vec<Handle<StandardMaterial>>,
    /// Companion texture-streaming scale (max tiling of its slots).
    scales: Vec<f32>,
    /// Hidden entities keeping the source and the companions "on screen" for texture streaming.
    proxies: Vec<Entity>,
}

/// Marks the texture-streaming proxies this module spawns.
#[derive(Component)]
struct LayersProxy;

pub fn enabled() -> bool {
    !std::env::var("OPENHL_MATERIAL_LAYERS").is_ok_and(|v| v == "0")
}

pub fn adjusters() -> bool {
    !std::env::var("OPENHL_MATERIAL_ADJUSTERS").is_ok_and(|v| v == "0")
}

/// `OPENHL_FOLIAGE_SSS=0`: TwoSidedFoliage keeps Bevy's diffuse transmission only (A/B).
fn foliage_sss() -> bool {
    !std::env::var("OPENHL_FOLIAGE_SSS").is_ok_and(|v| v == "0")
}

fn bump_enabled() -> bool {
    !std::env::var("OPENHL_MATERIAL_BUMP").is_ok_and(|v| v == "0")
}

pub(super) fn build(app: &mut App) {
    {
        let mut shaders = app.world_mut().resource_mut::<Assets<Shader>>();
        for (h, src, path) in [
            (&SHADER, include_str!("layers.wgsl"), "openhl/hlmaterial/layers.wgsl"),
            (&WIND_LIB, include_str!("layers_wind.wgsl"), "openhl/hlmaterial/layers_wind.wgsl"),
            (&crate::terrain::heightshadow::SHADER, include_str!("../terrain/heightshadow.wgsl"), "openhl/terrain/heightshadow.wgsl"),
            (&WIND_VS, include_str!("layers_vs.wgsl"), "openhl/hlmaterial/layers_vs.wgsl"),
            (&WIND_PREPASS_VS, include_str!("layers_prepass_vs.wgsl"), "openhl/hlmaterial/layers_prepass_vs.wgsl"),
            (&IMPOSTER_LIB, include_str!("imposter.wgsl"), "openhl/hlmaterial/imposter.wgsl"),
            (&IMPOSTER_PREPASS, include_str!("imposter_prepass.wgsl"), "openhl/hlmaterial/imposter_prepass.wgsl"),
        ] {
            if let Err(e) = shaders.insert(h, Shader::from_wgsl(src, path)) {
                error!("hlmaterial: could not register {path}: {e}");
            }
        }
    }
    // Every twin binds the far-shadow height texture: give it a "no landscape" texel until (or
    // unless) terrain::heightshadow builds the world's, so a missing asset never blocks the twins.
    {
        let mut images = app.world_mut().resource_mut::<Assets<Image>>();
        if !images.contains(&crate::terrain::heightshadow::HEIGHT_TEXTURE) {
            let texel = crate::render::tonemap::f16_bits(-10000.0).to_le_bytes().to_vec();
            let img = Image::new(
                bevy::render::render_resource::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                bevy::render::render_resource::TextureDimension::D2,
                texel,
                bevy::render::render_resource::TextureFormat::R16Float,
                bevy::asset::RenderAssetUsages::RENDER_WORLD,
            );
            let _ = images.insert(&crate::terrain::heightshadow::HEIGHT_TEXTURE, img);
        }
        if !images.contains(&crate::terrain::vt::HEIGHT) {
            let (h, a) = crate::terrain::vt::placeholders();
            let _ = images.insert(&crate::terrain::vt::HEIGHT, h);
            let _ = images.insert(&crate::terrain::vt::ALBEDO, a);
        }
    }
    app.add_plugins((MaterialPlugin::<LayersMaterial>::default(), MaterialPlugin::<PaintingMaterial>::default()))
        .init_resource::<LayerSpecs>()
        // PostUpdate: after every Update swap (objects::wind takes its foliage/cloth first; an
        // entity it swapped no longer has a StandardMaterial here) and after hlmaterial applied.
        .add_systems(PostUpdate, (swap_materials, swap_canvases, take_over_wind, sync_materials, sync_wind, update_proxies).chain().before(bevy::camera::visibility::VisibilitySystems::CheckVisibility))
        .add_systems(PostUpdate, prune_twins.after(update_proxies))
        .add_systems(PostUpdate, tag_object_bounds.after(bevy::camera::visibility::VisibilitySystems::CalculateBounds).after(update_proxies));
}

type NewStd<'a> = (Entity, &'a GltfMaterialName, &'a MeshMaterial3d<StandardMaterial>);
type NewStdFilter = (Added<MeshMaterial3d<StandardMaterial>>, Without<LayersProxy>, Without<SkinnedMesh>, Without<MeshMorphWeights>);

/// Every (static) entity whose `StandardMaterial` has a layer spec gets the twin. Skinned and
/// morphed meshes keep their `StandardMaterial`: a texture proxy can't draw them (warmup.rs).
/// UE `ObjectBounds` / `LocalPosition` for ICICLE: the mesh's local Aabb (Y up = UE Z) packed into
/// its `MeshTag` as two f16s, low = Y size (m), high = Y centre (m). Runs once per entity, when its
/// layers twin is in place and Bevy has computed its Aabb.
fn tag_object_bounds(mut commands: Commands, specs: Res<LayerSpecs>, q: Query<(Entity, &MeshMaterial3d<LayersMaterial>, &bevy::camera::primitives::Aabb), (Without<bevy::mesh::MeshTag>, Or<(Changed<MeshMaterial3d<LayersMaterial>>, Changed<bevy::camera::primitives::Aabb>)>)>, mats: Res<Assets<LayersMaterial>>) {
    if !specs.bounds_users {
        return;
    }
    for (e, m, aabb) in &q {
        let Some(mat) = mats.get(&m.0) else { continue };
        if mat.extension.p.mode != MODE_ICICLE {
            continue;
        }
        let size = crate::render::tonemap::f16_bits(aabb.half_extents.y * 2.0) as u32;
        let center = crate::render::tonemap::f16_bits(aabb.center.y) as u32;
        commands.entity(e).insert(bevy::mesh::MeshTag(size | (center << 16)));
    }
}

/// Twins and specs nothing draws any more (their tier unloaded): every ~5 s, drop a twin whose
/// `LayersMaterial` only the twin holds (and despawn its texture proxies, which pinned the source
/// material, the companions and a mesh), then the specs whose material hlmaterial released too.
/// Without this every image a layers material ever bound stayed alive (rendering lead's leak hunt).
fn prune_twins(mut commands: Commands, time: Res<Time<Real>>, mut next: Local<f32>, mut specs: ResMut<LayerSpecs>, lib: Res<Library>) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 5.0;
    fn unshared<A: Asset>(h: &Handle<A>) -> bool {
        matches!(h, Handle::Strong(a) if std::sync::Arc::strong_count(a) == 1)
    }
    let specs = &mut *specs;
    let dead: Vec<AssetId<StandardMaterial>> = specs.twins.iter().filter(|(_, t)| unshared(&t.layers)).map(|(k, _)| *k).collect();
    for id in &dead {
        let Some(t) = specs.twins.remove(id) else { continue };
        for p in t.proxies {
            commands.entity(p).try_despawn();
        }
        for c in &t.companions {
            specs.by_companion.remove(&c.id());
        }
    }
    if !dead.is_empty() {
        specs.by_wind.retain(|_, src| specs.twins.contains_key(src));
        specs.canvases.retain(|_, h| !unshared(h));
    }
    // A spec must outlive its twin while hlmaterial still caches the material (a tier coming back
    // reuses the built StandardMaterial and needs the spec to swap again).
    let n0 = specs.by_name.len();
    specs.by_name.retain(|name, _| lib.built.contains_key(name) || lib.built.contains_key(&name.to_lowercase()));
    let pruned_specs = n0 - specs.by_name.len();
    if !dead.is_empty() || pruned_specs > 0 {
        info!("layers: pruned {} twins, {} specs ({} twins, {} specs left)", dead.len(), pruned_specs, specs.twins.len(), specs.by_name.len());
    }
}

fn swap_materials(mut commands: Commands, mut specs: ResMut<LayerSpecs>, std_mats: Res<Assets<StandardMaterial>>, mut layer_mats: ResMut<Assets<LayersMaterial>>, q: Query<NewStd, NewStdFilter>) {
    if q.is_empty() {
        return;
    }
    let specs = &mut *specs;
    for (e, name, mat) in &q {
        let Some(spec) = specs.by_name.get(&name.0) else { continue };
        let Some(src) = std_mats.get(&mat.0) else { continue };
        let id = mat.0.id();
        if !specs.twins.contains_key(&id) {
            let mut ext = LayersExt::new(spec.params);
            fill_ext(&mut ext, &spec.companions, &std_mats);
            let scales = spec.companions.iter().enumerate().map(|(c, _)| (0..PER_COMPANION).map(|k| spec.tiling.get(c * PER_COMPANION + k).copied().unwrap_or(1.0)).fold(1.0f32, f32::max)).collect();
            for (i, c) in spec.companions.iter().enumerate() {
                specs.by_companion.insert(c.id(), (id, i));
            }
            specs.twins.insert(id, Twin { source: mat.0.clone(), layers: layer_mats.add(LayersMaterial { base: twin_base(src, spec.params.mode), extension: ext }), companions: spec.companions.clone(), scales, proxies: vec![] });
        }
        let h = specs.twins[&id].layers.clone();
        // try_: a tier may despawn the entity in the same frame.
        commands.entity(e).try_remove::<MeshMaterial3d<StandardMaterial>>().try_insert(MeshMaterial3d(h));
        specs.swapped += 1;
    }
}

type NewWind<'a> = (Entity, &'a GltfMaterialName, &'a MeshMaterial3d<WindMaterial>);
type NewWindFilter = (Added<MeshMaterial3d<WindMaterial>>, Without<SkinnedMesh>, Without<MeshMorphWeights>);

/// TwoSidedFoliage that `objects::wind` swayed (most of HL's foliage): the FOLIAGE twin takes the
/// entity over with the wind twin's own parameters, so it both sways (layers_vs.wgsl, the same
/// displacement) and gets UE's TwoSidedBxDF transmission, which WindExt has no fragment stage for.
fn take_over_wind(
    mut commands: Commands,
    mut specs: ResMut<LayerSpecs>,
    lib: Res<Library>,
    std_mats: Res<Assets<StandardMaterial>>,
    wind_mats: Option<Res<Assets<WindMaterial>>>,
    mut layer_mats: ResMut<Assets<LayersMaterial>>,
    q: Query<NewWind, NewWindFilter>,
) {
    let Some(wind_mats) = wind_mats else { return };
    if q.is_empty() {
        return;
    }
    let specs = &mut *specs;
    for (e, name, wm) in &q {
        let Some(wind) = wind_mats.get(&wm.0) else { continue };
        // World-motion pass: tree wind (kind 4, objects::wind::tree_params) also sways the bark of
        // HL's trees, whose layer modes (2/3-layer blends) must keep their own shading too.
        let tree = wind.extension.params.a.x > 3.5;
        let Some(spec) = specs.by_name.get(&name.0).filter(|s| tree || matches!(s.params.mode, MODE_FOLIAGE | MODE_CLOTH | MODE_CLOTH_MASKED)) else { continue };
        let Some(source) = lib.built.get(&name.0) else { continue };
        let Some(src) = std_mats.get(source) else { continue };
        let id = source.id();
        if !specs.twins.contains_key(&id) {
            let mut p = spec.params;
            p.flags |= F_WIND;
            p.v[14] = wind.extension.params.a;
            p.v[15] = wind.extension.params.b;
            let mut ext = LayersExt::new(p);
            fill_ext(&mut ext, &spec.companions, &std_mats);
            let scales = spec.companions.iter().enumerate().map(|(c, _)| (0..PER_COMPANION).map(|k| spec.tiling.get(c * PER_COMPANION + k).copied().unwrap_or(1.0)).fold(1.0f32, f32::max)).collect();
            for (i, c) in spec.companions.iter().enumerate() {
                specs.by_companion.insert(c.id(), (id, i));
            }
            specs.twins.insert(id, Twin { source: source.clone(), layers: layer_mats.add(LayersMaterial { base: twin_base(src, spec.params.mode), extension: ext }), companions: spec.companions.clone(), scales, proxies: vec![] });
        }
        specs.by_wind.insert(wm.0.id(), id);
        let h = specs.twins[&id].layers.clone();
        commands.entity(e).try_remove::<MeshMaterial3d<WindMaterial>>().try_insert(MeshMaterial3d(h));
        specs.swapped += 1;
    }
}

/// Weather gusts rescale the wind twins' parameters (`WindRegistry::rescale`): follow them.
fn sync_wind(mut events: MessageReader<AssetEvent<WindMaterial>>, specs: Res<LayerSpecs>, wind_mats: Option<Res<Assets<WindMaterial>>>, mut layer_mats: ResMut<Assets<LayersMaterial>>) {
    let Some(wind_mats) = wind_mats else {
        events.clear();
        return;
    };
    for ev in events.read() {
        let AssetEvent::Modified { id } = ev else { continue };
        let (Some(src), Some(w)) = (specs.by_wind.get(id), wind_mats.get(*id)) else { continue };
        let Some(t) = specs.twins.get(src) else { continue };
        let (a, b) = (w.extension.params.a, w.extension.params.b);
        if layer_mats.get(&t.layers).is_some_and(|l| l.extension.p.v[14] != a || l.extension.p.v[15] != b)
            && let Some(mut l) = layer_mats.get_mut(&t.layers)
        {
            l.extension.p.v[14] = a;
            l.extension.p.v[15] = b;
        }
    }
}

/// The twin's `StandardMaterial`: the source's, except that FOLIAGE replaces Bevy's Lambert
/// diffuse transmission (render/shading.rs) with UE's TwoSidedBxDF lobe in layers.wgsl.
fn twin_base(src: &StandardMaterial, mode: u32) -> StandardMaterial {
    let mut b = src.clone();
    if mode == MODE_FOLIAGE {
        b.diffuse_transmission = 0.0;
    }
    b
}

/// Copies the companions' textures into the extension slots and marks which are present.
fn fill_ext(ext: &mut LayersExt, companions: &[Handle<StandardMaterial>], std_mats: &Assets<StandardMaterial>) {
    let mut bits = 0u32;
    for (c, h) in companions.iter().enumerate() {
        let Some(m) = std_mats.get(h) else { continue };
        let fields = [&m.base_color_texture, &m.normal_map_texture, &m.metallic_roughness_texture, &m.occlusion_texture, &m.emissive_texture];
        for (k, f) in fields.into_iter().enumerate() {
            let i = c * PER_COMPANION + k;
            if let Some(slot) = ext.slot_mut(i) {
                if *slot != *f {
                    *slot = f.clone();
                }
                if f.is_some() {
                    bits |= 1 << i;
                }
            }
        }
    }
    ext.p.tex = bits;
}

/// hlmaterial / texstream fill the `StandardMaterial`s in later (textures stream in): copy every
/// change of a source into the twin's base and every change of a companion into its slots.
fn sync_materials(mut events: MessageReader<AssetEvent<StandardMaterial>>, specs: Res<LayerSpecs>, std_mats: Res<Assets<StandardMaterial>>, mut layer_mats: ResMut<Assets<LayersMaterial>>, mut paint_mats: ResMut<Assets<PaintingMaterial>>) {
    for ev in events.read() {
        let AssetEvent::Modified { id } = ev else { continue };
        if let Some(h) = specs.canvases.get(id) {
            if let Some(src) = std_mats.get(*id)
                && let Some(cur) = paint_mats.get(h)
            {
                let base = canvas_base(src, &cur.base);
                if let Some(mut m) = paint_mats.get_mut(h) {
                    m.base = base;
                }
            }
            continue;
        }
        if let Some(t) = specs.twins.get(id) {
            if let (Some(src), Some(mut l)) = (std_mats.get(*id), layer_mats.get_mut(&t.layers)) {
                let mode = l.extension.p.mode;
                l.base = twin_base(src, mode);
            }
            continue;
        }
        if let Some((src, _)) = specs.by_companion.get(id)
            && let Some(t) = specs.twins.get(src)
            && let Some(cur) = layer_mats.get(&t.layers)
        {
            let mut ext = cur.extension.clone();
            fill_ext(&mut ext, &t.companions, &std_mats);
            // Only touch (and so re-prepare) the twin when a slot really changed.
            let changed = ext.p.tex != cur.extension.p.tex || ext.slots() != cur.extension.slots();
            if changed && let Some(mut l) = layer_mats.get_mut(&t.layers) {
                l.extension = ext;
            }
        }
    }
}

/// A time-sliced pass over the twin-drawn entities.
#[derive(Default)]
struct ProxyPass {
    entities: Vec<Entity>,
    cursor: usize,
    cam: Vec3,
    best: HashMap<AssetId<StandardMaterial>, (f32, Handle<Mesh>, Transform)>,
    /// Twin material → its source, built once per pass.
    by_layers: HashMap<AssetId<LayersMaterial>, AssetId<StandardMaterial>>,
    next: f32,
}

const PROXY_PASS_PER_FRAME: usize = 4000;

type ProxyQuery<'a> = (&'a mut Transform, &'a mut Mesh3d);
type ProxyFilter = (With<LayersProxy>, Without<MeshMaterial3d<LayersMaterial>>);

/// Keeps hidden entities per twin (source + companions) at its nearest instance (a pass every
/// ~2 s, time-sliced), so `texstream` streams those textures at the right mip. A companion's proxy
/// is scaled by its textures' tiling: the streamer's demand is per UV0 unit.
fn update_proxies(
    mut commands: Commands,
    time: Res<Time>,
    mut pass: Local<ProxyPass>,
    mut specs: ResMut<LayerSpecs>,
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
    all: Query<Entity, With<MeshMaterial3d<LayersMaterial>>>,
    drawn: Query<(&MeshMaterial3d<LayersMaterial>, &Mesh3d, &GlobalTransform)>,
    mut proxies: Query<ProxyQuery, ProxyFilter>,
) {
    if specs.twins.is_empty() {
        return;
    }
    if pass.cursor >= pass.entities.len() {
        if time.elapsed_secs() < pass.next {
            return;
        }
        let Some(cam) = cams.iter().find(|(_, c)| c.is_active).map(|(t, _)| t.translation()) else { return };
        pass.entities.clear();
        pass.entities.extend(all.iter());
        pass.cursor = 0;
        pass.cam = cam;
        pass.best.clear();
        pass.by_layers = specs.twins.iter().map(|(k, t)| (t.layers.id(), *k)).collect();
        pass.next = time.elapsed_secs() + 2.0;
    }
    let end = (pass.cursor + PROXY_PASS_PER_FRAME).min(pass.entities.len());
    let cam = pass.cam;
    let pass = &mut *pass;
    for i in pass.cursor..end {
        let Ok((m, mesh, gt)) = drawn.get(pass.entities[i]) else { continue };
        let Some(src) = pass.by_layers.get(&m.0.id()) else { continue };
        let d = gt.translation().distance_squared(cam);
        if pass.best.get(src).is_none_or(|b| d < b.0) {
            pass.best.insert(*src, (d, mesh.0.clone(), gt.compute_transform()));
        }
    }
    pass.cursor = end;
    if pass.cursor < pass.entities.len() {
        return;
    }
    for (src, (_, mesh, tf)) in std::mem::take(&mut pass.best) {
        let Some(t) = specs.twins.get_mut(&src) else { continue };
        let mats: Vec<(Handle<StandardMaterial>, f32)> = std::iter::once((t.source.clone(), 1.0)).chain(t.companions.iter().cloned().zip(t.scales.iter().copied())).collect();
        for (k, (mat, scale)) in mats.into_iter().enumerate() {
            let tfk = Transform { scale: tf.scale * scale.max(1.0), ..tf };
            match t.proxies.get(k).copied().and_then(|p| proxies.get_mut(p).ok()) {
                Some((mut ptf, mut pm)) => {
                    // Only touch what moved (a changed Transform costs propagation every pass).
                    if *ptf != tfk {
                        *ptf = tfk;
                    }
                    if pm.0 != mesh {
                        pm.0 = mesh.clone();
                    }
                }
                None => {
                    let p = commands.spawn((Name::new("layers texture proxy"), Mesh3d(mesh.clone()), MeshMaterial3d(mat), tfk, Visibility::Hidden, LayersProxy)).id();
                    // Stands in for the drawn twins: on screen for the streamer (texture sharpness 2026-10-12).
                    #[cfg(not(target_arch = "wasm32"))]
                    commands.entity(p).insert(crate::texstream::DemandProxy);
                    if k < t.proxies.len() {
                        t.proxies[k] = p;
                    } else {
                        t.proxies.push(p);
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Mapping (called by hlmaterial while it builds a material)
// ---------------------------------------------------------------------------

/// The layers mode of a master, if this module handles it.
pub(super) fn mode_of(m: &MatJson) -> Option<u32> {
    match m.master() {
        "MM_BasicMRO" | "MM_BasicSRO" => Some(MODE_BASIC),
        "MM_BasicMRO_Detail" | "MM_BasicSRO_Detail" => Some(MODE_DETAIL),
        "M_P_DetailLayer_Moss_HRO" | "M_P_Detail2Layers_Moss_HRO" => Some(MODE_MOSS),
        "MM_2LayersBlend" => Some(MODE_LAYERS2),
        "MM_3LayersBlend" | "MM_3layersBlend" => Some(MODE_LAYERS3),
        "TEST_MM_CliffRocks_ObjectDistanceBlend_Moss_New" | "MM_TreeBark_ObjectDistanceBlend_Moss" => Some(MODE_CLIFF),
        "MM_BasicMROA" | "MM_BasicSROA" if m.blend == "BLEND_Masked" => Some(MODE_MASKED),
        // Swaying cloth: objects::wind swaps it first, then `take_over_wind` gives it this mode
        // with the same sway (F_WIND).
        "MM_Cloth" => Some(MODE_CLOTH),
        "MM_ClothMasked" => Some(MODE_CLOTH_MASKED),
        "BaseFlattenMaterial" if flatten_textured(m) => Some(MODE_FLATTEN),
        "MM_Prop" => Some(MODE_PROP),
        m if SIMPLE.iter().any(|w| w.0 == m) => Some(MODE_SIMPLE),
        "WorldGridMaterial" => Some(MODE_WORLD_GRID),
        "VFX_M_AmbientPainting" => Some(MODE_PAINTING),
        "MM_Glass_Advanced_FakeSpec" if m.blend == "BLEND_Translucent" => Some(MODE_GLASS_FAKESPEC),
        "MM_Cobweb_Additive" | "MM_Cobweb_Additive_Shimmer" if m.blend == "BLEND_Translucent" || m.blend == "BLEND_Additive" => Some(MODE_COBWEB),
        "MM_Cobweb_Masked" if m.blend == "BLEND_Masked" => Some(MODE_COBWEB),
        "MM_BlendPOM" => Some(MODE_POM),
        "MM_LampInterior" => Some(MODE_LAMP),
        "MM_Blend_Detail_Moss" | "MM_BasicSRO_Moss" => Some(MODE_SIMPLE_MOSS),
        "MM_ObjectDistanceBlend_Moss" => Some(MODE_ODB_MOSS),
        "MM_GlassOpaque" => Some(MODE_GLASS_OPAQUE),
        "MM_HW_Rugs" => Some(MODE_RUGS),
        "MM_Glass_Basic_Texture" | "MM_Sanc_Glass_Basic_Texture" if m.blend == "BLEND_Translucent" => Some(MODE_GLASS_TEX),
        "MM_OL_RiverBank_A" => Some(MODE_RIVERBANK),
        "MM_WorldAligned_DetailBlend" => Some(MODE_WA_BLEND),
        "MM_TransfigurationColorSwap_MROA" => Some(MODE_TRANSFIG),
        "MM_Candles" => Some(MODE_CANDLE),
        "MM_LayeredDetailBlend" => Some(MODE_LAYERED),
        "MM_Icicle" => Some(MODE_ICICLE),
        "MM_WorldAligned_SRO" => Some(MODE_WA_SRO),
        "MM_Foliage_Master" | "MM_CombinedCrosshatch_Fixed_Normals" | "MM_LeafStatics_MRO" | "MM_TreeLeaves" | "MM_PlantsGrassMRO" | "MM_Overland_Coast_FoliageOnWater" if m.shading == "MSM_TwoSidedFoliage" && foliage_sss() => Some(MODE_FOLIAGE),
        _ => None,
    }
}

/// One material's build: its textures (main slots and extension slots) and parameters.
struct Build<'a> {
    lib: &'a mut Library,
    materials: &'a mut Assets<StandardMaterial>,
    h: &'a Handle<StandardMaterial>,
    m: &'a MatJson,
    log: &'a mut Log,
    dir: usize,
    p: LayersParams,
    companions: Vec<Handle<StandardMaterial>>,
    tiling: [f32; EXT_SLOTS],
    used: Vec<String>,
    /// The base-colour factor's alpha (opacity scale), when the master has one.
    alpha: Option<f32>,
    /// The emissive factor (UE nits × exposure gain), when the master's emissive is set here.
    emissive: Option<LinearRgba>,
}

impl Build<'_> {
    fn s(&mut self, k: &str, d: f32) -> f32 {
        self.used.push(k.to_owned());
        self.m.scalar(k).unwrap_or(d)
    }
    fn v(&mut self, k: &str, d: [f32; 4]) -> Vec4 {
        self.used.push(k.to_owned());
        Vec4::from(self.m.vector(k).unwrap_or(d))
    }
    fn sw(&self, k: &str, d: bool) -> bool {
        self.m.switch(k).unwrap_or(d)
    }

    /// Package path of a texture parameter, else of the master's default (`referenced`).
    fn tex_path(&self, param: &str, default: Option<&str>) -> Option<String> {
        self.m.tex_path(param).map(str::to_owned).or_else(|| {
            let want = default?;
            self.m.referenced_paths.iter().find(|p| leaf(p).eq_ignore_ascii_case(want)).cloned()
        })
    }

    /// A texture into one of the material's own slots.
    fn main(&mut self, slot: Slot, param: &str, default: Option<&str>, srgb: bool) -> bool {
        let Some(path) = self.tex_path(param, default) else { return false };
        let l = leaf(&path);
        let srgb = self.lib.sidecar_flag(&l, "srgb").unwrap_or(srgb);
        let ok = self.lib.tex_or_export(format!("{}: {param}", self.m.name), self.h, &[slot], &path, self.dir, srgb);
        if ok {
            self.used.push(param.to_owned());
            self.log.map(format!("{slot:?}<-{param}({l}) raw"), &[param]);
        }
        ok
    }

    /// A texture into extension slot `i` (through its companion), tiled `tiling`× over UV0.
    fn ext(&mut self, i: usize, param: &str, dflt: Option<&str>, srgb: bool, tiling: f32) -> bool {
        let Some(path) = self.tex_path(param, dflt) else { return false };
        let l = leaf(&path);
        let srgb = self.lib.sidecar_flag(&l, "srgb").unwrap_or(srgb);
        let c = i / PER_COMPANION;
        while self.companions.len() <= c {
            self.companions.push(self.materials.add(StandardMaterial { unlit: true, ..default() }));
        }
        let comp = self.companions[c].clone();
        let ok = self.lib.tex_or_export(format!("{}: {param}", self.m.name), &comp, &[COMPANION_SLOTS[i % PER_COMPANION]], &path, self.dir, srgb);
        if ok {
            self.tiling[i] = tiling.abs().max(1.0);
            self.used.push(param.to_owned());
            self.log.map(format!("ext{i}<-{param}({l})"), &[param]);
        }
        ok
    }
}

/// HL masters whose compiled base pass makes the emissive display-referred: MF_AutoExposureAdaptation
/// (× MP_EmissiveAdaptation AutoFinalMultiplierClamped × AutoDebugMask), MF_BloomAdaptation
/// (FinalMultiplier × BloomDebugMask: Transfig, [I] same family) or a divide by EyeAdaptation (Sanc
/// glass). Read with the scratchpad `emkind.py` over `material_shader` output, 2026-10-04. The
/// runtime multipliers are HL-native and taken as 1 [I]. Rendering lead's rule: display-referred =
/// no EXPOSURE_GAIN, `emissive_exposure_weight` 0; scene-referred (plain nits × PreExposure, the
/// default) = × EXPOSURE_GAIN, weight 1. Classification table: docs/research/material-coverage.md.
pub(super) const DISPLAY_REFERRED_EMISSIVE: &[&str] = &[
    "MM_BasicMRO",
    "MM_BasicSRO",
    "MM_BasicMRO_Detail",
    "MM_Prop",
    "MM_LampInterior",
    "MM_Candles",
    "MM_WorldAligned_DetailBlend",
    "MM_LayeredDetailBlend",
    "MM_Glass_Basic_Texture",
    "MM_Glass_Advanced_FakeSpec",
    "MM_Sanc_Glass_Basic_Texture",
    "MM_TransfigurationColorSwap_MROA",
];

fn display_referred(master: &str) -> bool {
    DISPLAY_REFERRED_EMISSIVE.contains(&master)
}

/// RC32 local-lights pass (owner, RC31: "lights ... are overly bright also"): the on-screen gain of
/// display-referred emissives. HL does not show them at 1: its `D_EmissiveAdaptationSettings`
/// (cooked, `/RenderSettings/EmissiveAdaptation/`) aims every area setting (OutdoorsDay/Night,
/// IndoorsDay/Night) at `PhysicalBloomTarget = min(AutoExposureEV + PhysicalAutoExpOffset,
/// BiasedMaxEV)` with `PhysicalAutoExpOffset` = 2.0, i.e. the emissive is shown as if the eye were
/// adapted 2 stops brighter than it is: 2^-2. The native conversion of that target into
/// `MP_EmissiveAdaptation`'s multipliers is C++ [I]; the spell VFX's independently tuned display gain
/// (`OPENHL_SPELLVFX_GAIN` 0.25) is the same 2 stops. The `DefaultOutdoorsDaytimeBoost` (+1 EV
/// outdoors by day, `OutdoorsDayTime`) is not modelled. `OPENHL_EMISSIVE_DISPLAY_GAIN=<x>` overrides
/// (1 = RC31's display gain).
pub const EMISSIVE_DISPLAY_GAIN: f32 = 0.25;

/// [`EMISSIVE_DISPLAY_GAIN`] or `OPENHL_EMISSIVE_DISPLAY_GAIN` (read once).
pub fn emissive_display_gain() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_EMISSIVE_DISPLAY_GAIN").ok().and_then(|v| v.trim().parse::<f32>().ok()).filter(|v| v.is_finite()).map_or(EMISSIVE_DISPLAY_GAIN, |v| v.clamp(0.0, 16.0)))
}

/// HL emissive (UE units) → ours, by the master's emissive kind.
pub(super) fn emissive_gain(master: &str) -> f32 {
    if display_referred(master) { emissive_display_gain() } else { crate::world::light_units::EXPOSURE_GAIN }
}

/// Bevy's `emissive_exposure_weight` for the master's emissive kind.
pub(super) fn emissive_exposure_weight(master: &str) -> f32 {
    if display_referred(master) { 0.0 } else { 1.0 }
}

/// Basic masters: whether their parameters need the shader at all (else the plain
/// `StandardMaterial` mapping in hlmaterial already is HL's math).
fn basic_needs_shader(m: &MatJson) -> bool {
    let nz = |k: &str| m.scalar(k).is_some_and(|x| x.abs() > 1e-4);
    nz("Roughness Adjuster")
        || nz("Metallic Adjuster")
        || nz("AO Adjuster")
        || m.scalar("Normal Height").is_some_and(|x| (x - 1.0).abs() > 1e-3)
        || m.scalar("Diffuse Brightness").is_some_and(|x| x > 1.0)
        || (m.switch("Use Partial Desaturation") == Some(true) && m.scalar("Saturation").is_some_and(|x| (x - 1.0).abs() > 1e-3))
        || m.scalar("Height Ratio").is_some_and(|x| x > 0.0)
        || m.scalar("Fresnel Emissive Strength").is_some_and(|x| x > 0.0)
        // Packed masks the plain path can't read: hlconv's `__orm` variant comes from the
        // texture's suffix, not from the master's layout (an `SRO` texture in `MM_BasicMRO`
        // has HL read its specular channel as metallic), and older caches have none for `MROH`.
        || m.textures.iter().any(|(k, t)| matches!(k.as_str(), "MRO Map" | "SRO Map") && !t.to_ascii_uppercase().ends_with(if m.master() == "MM_BasicMRO" { "_MRO" } else { "_SRO" }))
}

/// Plain `StandardMaterial` parts of the Basic masters (no shader needed): HL multiplies the
/// diffuse by `Diffuse Brightness` (≤ 1 here: above it UE saturates the product, which only the
/// shader can do), scales UV0 by `UV scale` (every Basic master, no switch: the cooked
/// `Use UV Scaling` switch is stale, the kit graph has none) and adds `Emissive Map × Emissive
/// Brightness` (UE nits, × the exposure gain the glass family uses).
pub(super) fn plain_adjusters(lib: &mut Library, h: &Handle<StandardMaterial>, m: &MatJson, mat: &mut StandardMaterial, log: &mut Log) {
    if adjusters() && m.master() == "MM_Candles" {
        candles(lib, h, m, mat, log);
        return;
    }
    if adjusters() && m.master() == "BaseFlattenMaterial" {
        flatten_plain(m, mat, log);
        return;
    }
    if !adjusters() || !matches!(m.master(), "MM_BasicMRO" | "MM_BasicSRO" | "MM_BasicMRO_Detail" | "MM_BasicSRO_Detail" | "M_P_DetailLayer_Moss_HRO") {
        return;
    }
    let b = m.scalar("Diffuse Brightness").unwrap_or(1.0);
    if (b - 1.0).abs() > 1e-4 {
        let k = b.clamp(0.0, 1.0);
        let c = mat.base_color.to_linear();
        mat.base_color = Color::linear_rgba(c.red * k, c.green * k, c.blue * k, c.alpha);
        log.map(format!("base_color*=Diffuse Brightness {b}{}", if b > 1.0 { " (>1: saturated by the layers shader)" } else { "" }), &["Diffuse Brightness"]);
    }
    let uv = m.scalar("UV scale").unwrap_or(1.0);
    if (uv - 1.0).abs() > 1e-4 && uv > 0.0 {
        mat.uv_transform = bevy::math::Affine2::from_scale(Vec2::splat(uv)) * mat.uv_transform;
        log.map(format!("uv_transform*=UV scale {uv}"), &["UV scale", "Use UV Scaling"]);
    }
    // Emissive (MM_BasicMRO: Emissive Map default black; MM_BasicSRO / *_Detail: white, × flicker).
    let eb = m.scalar("Emissive Brightness").unwrap_or(0.0);
    let has_map = m.tex("Emissive Map").is_some();
    let white_default = matches!(m.master(), "MM_BasicSRO" | "MM_BasicMRO_Detail");
    if eb > 0.0 && (has_map || white_default) && m.master() != "MM_BasicSRO_Detail" && m.master() != "M_P_DetailLayer_Moss_HRO" {
        // MF_Flicker = lerp(Low, High, T_FlickerNoice_MSK.r panned over time): its mean, with the
        // noise at its mid value (the flicker animation itself isn't reproduced).
        let flicker = if m.master() == "MM_BasicMRO" {
            1.0
        } else {
            let lo = m.scalar("Flicker Low Brightness").unwrap_or(if m.master() == "MM_BasicMRO_Detail" { 1.0 } else { 0.0 });
            let hi = m.scalar("Flicker High Brightness").unwrap_or(1.0);
            0.5 * (lo + hi)
        };
        let k = eb * flicker * emissive_gain(m.master());
        mat.emissive = LinearRgba::rgb(k, k, k);
        mat.emissive_exposure_weight = emissive_exposure_weight(m.master());
        if has_map
            && let Some(t) = m.tex("Emissive Map")
            && let Some(key) = lib.ktx_key(t)
        {
            let srgb = lib.sidecar_flag(t, "srgb").unwrap_or(true);
            lib.gpu_job(format!("{}: emissive", m.name), h, &[Slot::Emissive], key, srgb);
        }
        log.map(format!("emissive<-Emissive Map x Emissive Brightness {eb} x flicker {flicker:.2}"), &["Emissive Map", "Emissive Brightness", "Flicker Low Brightness", "Flicker High Brightness", "Flicker Frenquency", "Use Emissive"]);
    }
}

/// `MM_Candles` (kit graph), without a shader: BaseColor = Diffuse × `Color Tint`, Metallic /
/// Spec / Roughness constants, and Emissive = `EmissiveColor` × Emissive Map × MF_Flicker (its
/// mean, `Flicker Low / High Brightness` 5 / 10) × `Emissive Intensity` (× HL's exposure gain, as
/// the lanterns). Not done: the emissive's Fresnel falloff (`Fresnel Strength` 0.5 toward
/// pow(1 − Fresnel, 2)), the flicker animation, the wick sway (SimpleGrassWind), the particle
/// `UseEmDistanceFade` (off by default).
fn candles(lib: &mut Library, h: &Handle<StandardMaterial>, m: &MatJson, mat: &mut StandardMaterial, log: &mut Log) {
    let tint = m.vector("Color Tint").unwrap_or([1.0; 4]);
    let c = mat.base_color.to_linear();
    mat.base_color = Color::linear_rgba(c.red * tint[0], c.green * tint[1], c.blue * tint[2], c.alpha);
    mat.metallic = m.scalar("Metallic").unwrap_or(0.0);
    mat.perceptual_roughness = m.scalar("Roughness").unwrap_or(0.4);
    mat.reflectance = (0.5 * m.scalar("Spec").unwrap_or(0.5)).max(0.0).sqrt();
    mat.metallic_roughness_texture = None;
    let e = m.vector("EmissiveColor").unwrap_or([0.96875, 0.84745, 0.48353, 1.0]);
    let flicker = 0.5 * (m.scalar("Flicker Low Brightness").unwrap_or(5.0) + m.scalar("Flicker High Brightness").unwrap_or(10.0));
    let k = m.scalar("Emissive Intensity").unwrap_or(5.0) * flicker * emissive_gain(m.master());
    mat.emissive = LinearRgba::rgb(e[0] * k, e[1] * k, e[2] * k);
    mat.emissive_exposure_weight = emissive_exposure_weight(m.master());
    if let Some(t) = m.tex("Emissive Map")
        && let Some(key) = lib.ktx_key(t)
    {
        let srgb = lib.sidecar_flag(t, "srgb").unwrap_or(true);
        lib.gpu_job(format!("{}: emissive", m.name), h, &[Slot::Emissive], key, srgb);
    }
    log.map(
        format!("MM_Candles: tint, emissive = EmissiveColor x Emissive Map x flicker {flicker:.1} x intensity"),
        &["Color Tint", "Metallic", "Roughness", "Spec", "EmissiveColor", "Emissive Map", "Emissive Intensity", "Flicker Low Brightness", "Flicker High Brightness", "Flicker Frenquency"],
    );
}

/// Builds the layers spec for `m` (if its master is one of ours) and remaps the material's own
/// slots to the raw textures the shader reads. Returns the material to store.
pub(super) fn map(lib: &mut Library, materials: &mut Assets<StandardMaterial>, h: &Handle<StandardMaterial>, m: &MatJson, mut mat: StandardMaterial, log: &mut Log, specs: &mut LayerSpecs) -> StandardMaterial {
    let Some(mode) = mode_of(m).filter(|_| enabled()) else { return mat };
    if mode != MODE_FOLIAGE && !adjusters() {
        return mat;
    }
    if mode == MODE_BASIC && !basic_needs_shader(m) {
        return mat;
    }
    let dir = lib.json.get(&m.stem.to_lowercase()).map_or(0, |(i, _)| *i);
    if mode == MODE_FOLIAGE {
        // The plain mapping stays (season tint, imposter bakes, wind twins keep working on it).
        let mut b = Build { lib, materials, h, m, log, dir, p: LayersParams { mode, ..default() }, companions: vec![], tiling: [1.0; EXT_SLOTS], used: vec![], alpha: None, emissive: None };
        foliage(&mut b);
        if m.master() == "MM_Overland_Coast_FoliageOnWater" {
            foliage_on_water_plain(m, &mut mat, &mut b.used);
        }
        let used: Vec<String> = std::mem::take(&mut b.used);
        let (p, companions, tiling) = (b.p, b.companions, b.tiling);
        log.map("TwoSidedBxDF transmission (layers mode 6)", &used.iter().map(String::as_str).collect::<Vec<_>>());
        specs.by_name.insert(m.stem.clone(), LayerSpec { params: p, companions, tiling });
        return mat;
    }
    // Every texture comes from here: drop the generic mapping's jobs for this material.
    lib.jobs.retain(|j| j.material.id() != h.id() || matches!(j.slots.as_slice(), [Slot::Emissive]));
    let mut b = Build { lib, materials, h, m, log, dir, p: LayersParams { mode, gain: emissive_gain(m.master()), ..default() }, companions: vec![], tiling: [1.0; EXT_SLOTS], used: vec![], alpha: None, emissive: None };
    match mode {
        MODE_BASIC | MODE_DETAIL => basic(&mut b),
        MODE_MOSS => moss(&mut b),
        MODE_LAYERS2 => layers2(&mut b),
        MODE_CLIFF => cliff(&mut b),
        MODE_MASKED => masked(&mut b),
        MODE_CLOTH => cloth(&mut b),
        MODE_POM => pom(&mut b),
        MODE_LAMP => lamp(&mut b),
        MODE_SIMPLE_MOSS => simple_moss(&mut b),
        MODE_GLASS_OPAQUE => glass_opaque(&mut b),
        MODE_RUGS => rugs(&mut b),
        MODE_GLASS_TEX => glass_tex(&mut b),
        MODE_RIVERBANK => riverbank(&mut b),
        MODE_WA_BLEND => wa_blend(&mut b),
        MODE_TRANSFIG => transfig(&mut b),
        MODE_CANDLE => candle(&mut b),
        MODE_LAYERED => layered(&mut b),
        MODE_ICICLE => icicle(&mut b),
        MODE_WA_SRO => wa_sro(&mut b),
        MODE_CLOTH_MASKED => cloth_masked(&mut b),
        MODE_FLATTEN => flatten(&mut b),
        MODE_PROP => prop(&mut b),
        MODE_SIMPLE => simple(&mut b),
        MODE_WORLD_GRID => world_grid(&mut b),
        MODE_PAINTING => painting_mi(&mut b),
        MODE_GLASS_FAKESPEC => glass_fakespec(&mut b),
        MODE_COBWEB => cobweb(&mut b),
        MODE_ODB_MOSS => odb_moss(&mut b),
        _ => layers3(&mut b),
    }
    if matches!(mode, MODE_CLIFF | MODE_RIVERBANK | MODE_MOSS | MODE_WA_BLEND) {
        terrain_blend(&mut b);
    }
    if !bump_enabled() {
        b.p.flags &= !F_BUMP;
    }
    let (p, companions, tiling, alpha, emissive) = (b.p, b.companions, b.tiling, b.alpha, b.emissive);
    let used: Vec<String> = b.used;
    let used: Vec<&str> = used.iter().map(String::as_str).collect();
    log.map(format!("layers mode {mode} (flags {:#x}, {} companions)", p.flags, companions.len()), &used);
    // The shader reads every channel itself: neutral factors, no occlusion slot.
    mat.base_color = Color::linear_rgba(1.0, 1.0, 1.0, alpha.unwrap_or(mat.base_color.alpha()));
    if let Some(e) = emissive {
        mat.emissive = e;
    }
    mat.emissive_exposure_weight = emissive_exposure_weight(m.master());
    mat.perceptual_roughness = 1.0;
    mat.metallic = 1.0;
    mat.occlusion_texture = None;
    // The material's own slots are sampled at the master's main UVs (layers.wgsl derives the
    // others from UV0): UV scale (Basic, Detail, Moss) or UV scale × UV scale A (layer A).
    let main_uv = match mode {
        MODE_LAYERS2 | MODE_LAYERS3 => p.v[4].x * p.v[4].y,
        MODE_POM => p.v[4].x,
        MODE_TRANSFIG => p.v[0].y,
        MODE_PROP => p.v[4].w,
        MODE_LAYERED => p.v[0].x,
        MODE_SIMPLE_MOSS if p.flags & F_SRO_MOSS != 0 => p.v[1].w,
        MODE_PAINTING | MODE_WORLD_GRID | MODE_SIMPLE | MODE_FLATTEN | MODE_CLOTH_MASKED | MODE_WA_SRO | MODE_ICICLE | MODE_CANDLE | MODE_LAMP | MODE_SIMPLE_MOSS | MODE_GLASS_OPAQUE | MODE_GLASS_TEX | MODE_GLASS_FAKESPEC | MODE_RIVERBANK | MODE_WA_BLEND | MODE_COBWEB | MODE_ODB_MOSS => 1.0,
        MODE_CLOTH => 1.0,
        // Tiled by the instance's radius: layers.wgsl moves UV0 itself.
        MODE_CLIFF => 1.0,
        _ => p.v[1].z,
    };
    mat.uv_transform = if mode == MODE_RUGS {
        // Texture Scale U / V (non-uniform).
        bevy::math::Affine2::from_scale(Vec2::new(p.v[10].z.max(1e-4), p.v[10].w.max(1e-4)))
    } else {
        bevy::math::Affine2::from_scale(Vec2::splat(if main_uv.abs() > 1e-4 { main_uv } else { 1.0 }))
    };
    if mode == MODE_ICICLE {
        specs.bounds_users = true;
    }
    if mode == MODE_COBWEB && m.blend == "BLEND_Masked" {
        // UE's default OpacityMaskClipValue (the master doesn't override it).
        mat.alpha_mode = AlphaMode::Mask(1.0 / 3.0);
    }
    if mode == MODE_PAINTING {
        // UV0 × FrameScale + FrameOffset (FrameScaleOffset).
        mat.uv_transform = bevy::math::Affine2::from_scale_angle_translation(p.v[2].truncate().truncate(), 0.0, Vec2::new(p.v[2].z, p.v[2].w));
    }
    specs.by_name.insert(m.stem.clone(), LayerSpec { params: p, companions, tiling });
    mat
}

/// `MM_BasicMRO` / `MM_BasicSRO` (+ `_Detail`). v layout (layers.wgsl `basic`):
/// v0 x rough adj, y metal adj, z ao adj, w Normal Height
/// v1 x desaturation fraction, y bump height ratio, z UV scale, w constant metallic
/// v2 rgb Diffuse Brightness (saturated product), a Fresnel power
/// v3 rgb Emissive Fresnel Color, a Fresnel strength
/// v4 DETAIL: x Detail Scale, y Detail Diffuse Intensity, z Detail Normal Intensity
/// v5 DETAIL: x metal(MRO)/spec(SRO) intensity, y rough intensity, z ao intensity
fn basic(b: &mut Build) {
    let detail = b.p.mode == MODE_DETAIL;
    let mro = matches!(b.m.master(), "MM_BasicMRO" | "MM_BasicMRO_Detail");
    let mask_param = if mro { "MRO Map" } else { "SRO Map" };
    let default_mask = if b.m.master() == "MM_BasicMRO" { Some("T_Base011_MRO") } else { None };
    b.main(Slot::Base, "Diffuse Map", None, true);
    b.main(Slot::Normal, "Normal Map", None, false);
    b.main(Slot::MetalRough, mask_param, default_mask, false);
    if mro {
        b.p.flags |= F_MASK_METAL;
    }
    let uv = b.s("UV scale", 1.0);
    b.p.v[0] = Vec4::new(b.s("Roughness Adjuster", 0.0), if mro { b.s("Metallic Adjuster", 0.0) } else { 0.0 }, b.s("AO Adjuster", 0.0), b.s("Normal Height", 1.0));
    let mut desat = 0.0;
    if mro && b.sw("Use Partial Desaturation", false) {
        // MF_PartialSaturation: Desaturation(c, min(1 - Saturation, 1)).
        desat = (1.0 - b.s("Saturation", 1.0)).min(1.0);
        b.p.flags |= F_SAT;
    }
    let mut ratio = 0.0;
    if b.m.master() == "MM_BasicSRO" {
        // BumpOffset(UV0 × UV scale, SRO.A at UV0, Height Ratio): HL's master default is 0.
        ratio = b.s("Height Ratio", 0.0);
        if ratio > 0.0 {
            b.p.flags |= F_BUMP;
        }
    }
    b.p.v[1] = Vec4::new(desat, ratio, uv, 0.0);
    let bright = b.s("Diffuse Brightness", 1.0);
    b.p.v[2] = Vec4::new(bright, bright, bright, b.s("Fresnel Emissive Power", 1.0));
    if b.m.master() == "MM_BasicMRO" && b.s("Fresnel Emissive Strength", 0.0) > 0.0 {
        b.p.flags |= F_FRESNEL;
        let c = b.v("Emissive Fresnel Color", [0.0, 0.0, 0.0, 1.0]);
        b.p.v[3] = c.truncate().extend(b.s("Fresnel Emissive Strength", 0.0));
    }
    if detail {
        let scale = b.s("Detail Scale", if mro { 64.0 } else { 1.0 });
        b.p.v[4] = Vec4::new(scale, b.s("Detail Diffuse Intensity", 1.0), b.s("Detail Normal Intensity", 1.0), 0.0);
        // DetailTexturing with the master's default detail diffuse (base_white_d) is a ×1.5 at
        // intensity 1: `lerp(1, 0.5 + white, I)`. Kept, since that is what HL renders.
        if !b.ext(0, "Detail Diffuse", None, true, scale * uv.max(1.0)) {
            b.p.flags |= F_DETAIL_WHITE;
        }
        b.ext(1, "Detail Normal", None, false, scale);
        let dmask = if mro { "Detail MRO" } else { "Detail SRO" };
        let has_mask = b.ext(2, dmask, None, false, scale);
        b.p.v[5] = Vec4::new(
            if mro { b.s("Detail Metallic Intensity", 0.0) } else { b.s("Detail Spec Intensity", 0.0) },
            b.s("Detail Roughness Intensity", 0.0),
            b.s("Detail AO Intensity", 0.0),
            0.0,
        );
        // No detail mask resolved (neither the MI's nor a master default): neutral, not a black
        // mask (lerp(1, 0, I) would zero roughness / AO).
        if !has_mask {
            b.p.v[5] = Vec4::ZERO;
        }
        if mro && b.sw("Use WorldAligned Detail", false) {
            // MF_WorldAlignedDetailTexturing: triplanar detail, `Detail Scale` as the texture size (cm).
            b.p.flags |= F_WORLD_ALIGNED;
        }
        b.used.extend(["Use WorldAligned Detail".to_owned(), "Use Adjusters".to_owned()]);
    }
    b.used.extend(["Use Adjusters".to_owned(), "Use UV Scaling".to_owned(), "RefractionDepthBias".to_owned()]);
}

/// `M_P_DetailLayer_Moss_HRO`. v layout (layers.wgsl `moss`):
/// v0 x rough adj, y -, z ao adj, w Normal Height
/// v1 x Diffuse Desaturation, y -, z UV scale, w Metallic (= Metallic Adjuster, a constant)
/// v4 x Detail Scale, y Detail Diffuse Intensity, z Detail Normal Intensity
/// v5 rgb Diffuse Adjuster, a Diffuse Brightness
/// v6 x MossOpacity, y WorldLandMask, z blend normal, w Opacity Grunge UV scale
/// v7 GrungeStrength (rgba)
/// v8 x moss tiling (NonTile: Moss Tiling; world aligned: Moss Texture Size, cm), y Tightening,
///    z Moss Normal Strength, w Moss Brightness
/// v9 rgb Moss Color
/// v10 x CoreDarkness, y Power, z EdgeBrightness (FuzzyShading)
/// v11 x moss spec adj, y moss rough adj, z moss ao adj
/// ext: 0 detail diffuse, 1 detail normal, 2 moss diffuse, 3 moss normal, 4 moss SRO, 5 grunge mask
fn moss(b: &mut Build) {
    let two = b.m.master() == "M_P_Detail2Layers_Moss_HRO";
    let uv = if two {
        // Layers A / B (kit graph): HeightLerp(A, B, VertexColor.R × Opcity B, SROH A.A, Blend
        // Height Contrast) of diffuse, mask and normal at UV0 × UV scale A / B, then the moss
        // master's own chain. v14: x UV scale A, y UV scale B, z Opcity B, w contrast.
        b.p.flags |= F_TWO_LAYERS;
        b.main(Slot::Base, "Diffuse A Map", None, true);
        b.main(Slot::Normal, "Normal A Map", None, false);
        b.main(Slot::MetalRough, "SROH A Map", None, false);
        let (ua, ub) = (b.s("UV scale A", 1.0), b.s("UV scale B", 1.0));
        b.p.v[14] = Vec4::new(ua, ub, b.s("Opcity B", 0.5), b.s("Blend Height Contrast", 0.5));
        b.ext(6, "Diffuse B Map", None, true, ub);
        b.ext(7, "Normal B Map", None, false, ub);
        b.ext(8, "SRO B Map", None, false, ub);
        b.used.extend(["ScaleInfluence", "ScalingBias"].map(str::to_owned));
        ua
    } else {
        b.main(Slot::Base, "Diffuse Map", None, true);
        b.main(Slot::Normal, "Normal Map", None, false);
        b.main(Slot::MetalRough, "SRO Map", None, false);
        b.s("UV scale", 1.0)
    };
    b.p.v[0] = Vec4::new(b.s("Roughness Adjuster", 0.0), 0.0, b.s("AO Adjuster", 0.0), b.s("Normal Height", 1.0));
    b.p.v[1] = Vec4::new(b.s("Diffuse Desaturation", 0.0), 0.0, uv, b.s("Metallic Adjuster", 0.0));
    let scale = b.s("Detail Scale", 2.0);
    b.p.v[4] = Vec4::new(scale, b.s("Detail Diffuse Intensity", 0.0), b.s("Detail Normal Intensity", 0.0), 0.0);
    b.p.v[5] = b.v("Diffuse Adjuster", [1.0, 1.0, 1.0, 0.0]).truncate().extend(b.s("Diffuse Brightness", 1.0));
    b.ext(0, "Detail Diffuse", Some("T_Cairn_RockDetail_D"), true, scale);
    b.ext(1, "Detail Normal", Some("T_Cairn_RockDetail_N"), false, scale);
    let grunge_uv = b.s("Opacity Grunge UV scale", 1.0);
    b.p.v[6] = Vec4::new(b.s("MossOpacity", 0.0), b.s("WorldLandMask", 2.0), b.s("blend normal", 1.0), grunge_uv);
    b.p.v[7] = b.v("GrungeStrength", [0.0, 0.0, 0.0, 0.0]);
    if b.p.v[7].max_element() > 0.0 {
        b.ext(5, "Mask Texture (packed)", Some("T_Cairn_WaterTextures_MSK"), false, grunge_uv);
    }
    let world = b.sw("Use World Aligned", false);
    if world {
        b.p.flags |= F_WORLD_ALIGNED;
        b.p.v[8] = Vec4::new(b.s("Moss Texture Size", 1024.0), b.s("Tightening", 0.576), 1.0, b.s("Moss Brightness", 1.0));
        // FuzzyShading with its own defaults (inputs unconnected in MF_WTombMoss).
        b.p.v[10] = Vec4::new(0.8, 6.0, 0.8, 0.0);
        b.ext(2, "Moss Diffuse", Some("T_Cairn_Moss_D"), true, 1.0);
    } else {
        let tiling = b.s("Moss Tiling", 10.0);
        b.p.v[8] = Vec4::new(tiling, 0.0, b.s("Moss Normal Strength", 1.0), 1.0);
        b.p.v[9] = b.v("Moss Color", [1.0, 1.0, 1.0, 1.0]);
        b.p.v[10] = Vec4::new(b.s("CoreDarkness (S)", 0.8), b.s("Power (S)", 6.0), b.s("EdgeBrightness (S)", 0.8), 0.0);
        b.ext(2, "Moss Diffuse", Some("T_Cairn_Moss_02_D"), true, tiling);
    }
    let t = if world { 1.0 } else { b.p.v[8].x };
    b.ext(3, "Moss Normal", Some("T_Cairn_Moss_N"), false, t);
    b.ext(4, "Moss SRO", Some("T_Cairn_Moss_MSK"), false, t);
    b.p.v[11] = Vec4::new(b.s("Moss Spec Adjuster", 0.0), b.s("Moss Roughness Adjuster", 0.0), b.s("Moss AO Adjuster", 0.0), 0.0);
    b.used.extend(["Spec  Adjuster", "Use Adjusters", "Use World Aligned", "RefractionDepthBias", "Metallic"].map(str::to_owned));
}

/// `MM_2LayersBlend`. v layout (layers.wgsl `layers2`):
/// v1 y bump height ratio
/// v4 x UV scale, y UV scale A, z UV scale B, w UV scale Base Heightmap
/// v5 x Opcity B, y Diffuse B Height Contrast
/// v6 x Brightness A, y Brightness B, z Normal A Height, w Normal B Height
/// v7 x Roughness A, y Roughness B, z AO A, w AO B
/// v8 x Met A, y Met B
/// v9 GrungeStrength, v10 x grunge UV scale
/// v11 x Vert Red Strength, y WorldLandMask, z WorldLandMask_Contrast, w B_Ammount
/// ext: 0 B diffuse, 1 B normal, 2 B mask, 3 grunge mask
fn layers2(b: &mut Build) {
    b.main(Slot::Base, "Diffuse A", None, true);
    b.main(Slot::Normal, "Normal Map A", None, false);
    b.main(Slot::MetalRough, "MROH/SROH Map A", None, false);
    let (uv, uva, uvb) = (b.s("UV scale", 1.0), b.s("UV scale A", 1.0), b.s("UV scale B", 1.0));
    b.p.v[4] = Vec4::new(uv, uva, uvb, b.s("UV scale Base Heightmap", 1.0));
    // `Sanctuary/Overland` (default true) selects the BumpOffset UVs.
    if b.sw("Sanctuary/Overland", true) {
        b.p.flags |= F_BUMP;
        b.p.v[1].y = b.s("Height Ratio", 0.05);
    }
    b.p.v[5] = Vec4::new(b.s("Opcity B", 0.5), b.s("Diffuse B Height Contrast", 0.5), 0.0, 0.0);
    b.p.v[6] = Vec4::new(b.s("Diffuse Brightness A", 1.0), b.s("Diffuse Brightness B", 1.0), b.s("Normal A Height", 1.0), b.s("Normal B Height", 1.0));
    b.p.v[7] = Vec4::new(b.s("Roughness A", 0.0), b.s("Roughness B", 0.0), b.s("AO A", 0.0), b.s("AO B", 0.0));
    b.p.v[8] = Vec4::new(b.s("Met A", 0.0), b.s("Met B", 0.0), 0.0, 0.0);
    if b.sw("Use SROH for A", false) {
        b.p.flags |= F_A_SRO;
    }
    if b.sw("Use SRO for B", false) {
        b.p.flags |= F_B_SRO;
    }
    let s = uv * uvb;
    b.ext(0, "Diffuse B", None, true, s);
    b.ext(1, "Normal Map B", None, false, s);
    b.ext(2, "MRO/SRO Map B", None, false, s);
    b.p.v[9] = b.v("GrungeStrength", [0.0; 4]);
    let gu = b.s("Opacity Grunge UV scale", 1.0);
    b.p.v[10].x = gu;
    if b.p.v[9].max_element() > 0.0 {
        b.ext(3, "Mask Texture (packed)", Some("T_Cairn_WaterTextures_MSK"), false, gu);
    }
    if b.sw("Add_Wind_CharacterResponse", false) {
        b.p.flags |= F_UP_MASK;
        b.p.v[11] = Vec4::new(b.s("Vert Red Strength", 0.0), b.s("WorldLandMask", 1.0), b.s("WorldLandMask_Contrast", 0.5), b.s("B_Ammount", 0.75));
    }
    b.used.extend(["Spec A", "Spec B", "Diffuse Desaturation A", "Diffuse Desaturation B", "RefractionDepthBias"].map(str::to_owned));
}

/// `MM_3layersBlend`. v layout (layers.wgsl `layers3`):
/// v4 x UV scale, y UV scale A, z UV scale B, w UV scale C
/// v5 x Opcity B, y Diffuse B Height Contrast, z Opcity C, w Moss Height Contrast
/// v6 x Brightness A, y Brightness B
/// v7 x Roughness A, y Roughness B, z Roughness C
/// v8 x Metalic adjuster
/// v9 rgb Moss Color Multiplier, v10 rgb Layer C Vertex Channel
/// ext: 0 B diffuse, 1 B normal, 2 B mask, 3 C diffuse, 4 C normal, 5 C mask
fn layers3(b: &mut Build) {
    b.main(Slot::Base, "Diffuse A", None, true);
    b.main(Slot::Normal, "Normal Map A", None, false);
    b.main(Slot::MetalRough, "MROH/SROH Map A", None, false);
    let (uv, uva, uvb, uvc) = (b.s("UV scale", 1.0), b.s("UV scale A", 1.0), b.s("UV scale B", 1.0), b.s("UV scale C", 1.0));
    b.p.v[4] = Vec4::new(uv, uva, uvb, uvc);
    b.p.v[5] = Vec4::new(b.s("Opcity B", 0.5), b.s("Diffuse B Height Contrast", 0.5), b.s("Opcity C", 0.5), b.s("Moss Height Contrast", 0.8));
    b.p.v[6] = Vec4::new(b.s("Diffuse Brightness A", 1.0), b.s("Diffuse Brightness B", 1.0), 0.0, 0.0);
    b.p.v[7] = Vec4::new(b.s("Roughness A", 0.0), b.s("Roughness B", 0.0), b.s("Roughness C", 0.0), 0.0);
    b.p.v[8] = Vec4::new(b.s("Metalic adjuster", 0.0), 0.0, 0.0, 0.0);
    for (k, f) in [("Use SROH for A", F_A_SRO), ("Use SRO for B", F_B_SRO), ("Use SRO for C", F_C_SRO), ("MRO is SRO", F_METAL_CONST)] {
        if b.sw(k, false) {
            b.p.flags |= f;
        }
    }
    b.p.v[9] = b.v("Moss Color Multiplier", [0.7, 1.0, 1.0, 0.0]);
    b.p.v[10] = b.v("Layer C Vertex Channel", [1.0, 0.0, 0.0, 0.0]);
    b.ext(0, "Diffuse B", None, true, uv * uvb);
    b.ext(1, "Normal Map B", None, false, uv * uvb);
    b.ext(2, "MRO/SRO Map B", None, false, uv * uvb);
    b.ext(3, "Moss Diffuse", Some("T_HM_Moss_D"), true, uv * uvc);
    b.ext(4, "Moss Normal Map", Some("T_HM_Moss_N"), false, uv * uvc);
    b.ext(5, "Moss MRO/SRO Map", Some("T_HM_Moss_MRO"), false, uv * uvc);
    // Wired to nothing at High in the kit graph (kept for the log's "unmapped" list).
    b.used.extend(
        ["Depth Ratio", "Normal A Height", "Normal B Height", "Moss Normal Height", "Diffuse Desaturation A", "Diffuse Desaturation B", "Diffuse Desaturation C", "AO A", "AO B", "AO C", "Spec A", "Spec B", "Spec C", "Met A", "Met B", "Met C", "Moss UV scale", "Roughness", "RefractionDepthBias", "Use Bump Offset"]
            .map(str::to_owned),
    );
}

/// `TEST_MM_CliffRocks_ObjectDistanceBlend_Moss_New` (kit graph + MF_TEST_Detail_Texturing,
/// MF_TEST_Lichen_Cavity_Cheap, MF_TEST_Moss_Cheap, MF_WorldNoise, MF_PerInstanceObjectRadius).
/// R = `ObjectRadius` × 0.001 × the instance's scale (the "pre-multiplied per-instance object
/// radius") multiplies every tiled UV but the object normal, detail, mask and top-mask ones.
/// v layout (layers.wgsl `cliff`):
/// v0 x Normal Intensity (object normal), y Base Normal Intensity, z Detail_Scale, w Detail_Normal_Intensity
/// v1 x Tiling_Base, y TIle_ Mat_Blend, z ObjectRadius × 0.001, w Wear_Lightness
/// v2 x Noise_Breakup_Scale, y Mask_Warp × 0.01, z WN_Contrast, w WN_Opacity
/// v3 rgb WN_Colour; v4 rgb Base_Tint; v5 rgb Blend_Tint
/// v6 x Cavity Tile, y Cavity_Opacity, z Cavity_Contrast, w Cavity Normal Intensity
/// v7 x Lichen Tile, y Lichen Opacity, z Lichen Normal Intensity
/// v8 rgb Cavity_Tint; v9 rgb Lichen_Tint
/// v10 x TopBlend Tiling, y TopBlend Opacity, z TopBlend_N_Blend, w PID_WorldLandMask
/// v11 x TopBlendMask Tiling, y MossMask; v12 rgb TopBlend_Colour
/// ext: 0 Albedo_Blend, 1 Normal_Blend, 2 MROH_Blend, 3 RGBA_Mask, 4 Object_Normal, 5 Detail_Normal,
/// 6 Cavity Diffuse, 7 Cavity Normal, 8 Lichen DIffuse, 9 Lichen Normal, 10 TopBlend_Albedo,
/// 11 TopBlend_Normal, 12 TopBlend_SRO, 13 TopBlend Mask, 14 T_Waves_N (mask warp), 15 world noise.
/// `Use_Virtual_Texturing_Terrain_Blend`: [`terrain_blend`]. Not done: the waterline;
/// `MF_SeasonTint_Cheap` is the identity in spring (HL's default season).
fn cliff(b: &mut Build) {
    // `MM_TreeBark_ObjectDistanceBlend_Moss` (kit graph, 4,119 Overland trunks) is this graph with
    // one tiled layer: the blend layer is the base one (only the tint lerps by RGBA_Mask.R), no
    // mask warp, no detail normal, and the top moss behind `Add_Landscape_Top`. Not done there:
    // its roughness variation noise and wetness darkening.
    let bark = b.m.master() == "MM_TreeBark_ObjectDistanceBlend_Moss";
    b.main(Slot::Base, "Albedo_Base", Some("T_RockTillable_01_D"), true);
    b.main(Slot::Normal, "Normal_Base", Some("T_RockTillable_01_N"), false);
    b.main(Slot::MetalRough, "MROH_Base", Some("T_RockTillable_01_MROH"), false);
    let r = b.s("ObjectRadius", 2800.0) * 0.001;
    let tb = b.s("Tiling_Base", 1.0);
    let tm = if bark { tb } else { b.s("TIle_ Mat_Blend", 1.0) };
    b.p.v[0] = Vec4::new(b.s("Normal Intensity", 1.0), b.s("Base Normal Intensity", 1.0), b.s("Detail_Scale", 10.0), b.s("Detail_Normal_Intensity", 1.0));
    b.p.v[1] = Vec4::new(tb, tm, r, b.s("Wear_Lightness", 1.5));
    b.p.v[2] = Vec4::new(b.s("Noise_Breakup_Scale", 1.0), b.s("Mask_Warp", 0.0) * 0.01, b.s("WN_Contrast", 0.5), b.s("WN_Opacity", 1.0));
    b.p.v[3] = b.v("WN_Colour", [0.55208, 0.48554, 0.34811, 1.0]);
    b.p.v[4] = b.v("DO NOT MODIFY_Base_Tint", [1.0; 4]);
    b.p.v[5] = b.v("DO NOT MODIFY_Blend_Tint", [1.0; 4]);
    b.p.v[6] = Vec4::new(b.s("Cavity Tile", 1.0), b.s("Cavity_Opacity", 1.0), b.s("Cavity_Contrast", 1.0), b.s("Cavity Normal Intensity", 1.0));
    b.p.v[7] = Vec4::new(b.s("Lichen Tile", 1.0), b.s("Lichen Opacity", 1.0), b.s("Lichen Normal Intensity", 1.0), 0.0);
    b.p.v[8] = b.v("DO NOT MODIFY_Cavity_Tint", [1.0; 4]);
    b.p.v[9] = b.v("DO NOT MODIFY_Lichen_Tint", [1.0; 4]);
    b.p.v[10] = Vec4::new(b.s("TopBlend Tiling", 1.0), b.s("TopBlend Opacity", 0.0), b.s("TopBlend_N_Blend", 1.0), b.s("PID_WorldLandMask", 2.0));
    b.p.v[11] = Vec4::new(b.s("TopBlendMask Tiling", 9.0), b.s("MossMask", 0.0), 0.0, 0.0);
    b.p.v[12] = b.v("DO NOT MODIFY_TopBlend_Colour", [1.0; 4]);
    if bark {
        b.p.v[0].w = 0.0;
        b.p.v[2].y = 0.0;
        if !b.sw("Add_Landscape_Top", false) {
            b.p.v[10].y = 0.0;
        }
    }
    // Streaming tiling per slot (R at a typical scale of 1).
    let (rb, rt) = (r * tb.max(1.0), r * tm.max(1.0));
    let blend = if bark { ["Albedo_Base", "Normal_Base", "MROH_Base"] } else { ["Albedo_Blend", "Normal_Blend", "MROH_Blend"] };
    b.ext(0, blend[0], Some("T_RockTillable_01_D"), true, rt);
    b.ext(1, blend[1], Some(if bark { "T_RockTillable_01_N" } else { "T_RockTillable_02_N" }), false, rt);
    b.ext(2, blend[2], Some(if bark { "T_RockTillable_01_MROH" } else { "T_RockTillable_02_MROH" }), false, rt);
    b.ext(3, "RGBA_Mask", Some("T_CliffRock_B8_MSK"), false, 1.0);
    b.ext(4, "Object_Normal", Some("T_CliffRock_B8_N"), false, 1.0);
    if !bark {
        b.ext(5, "Detail_Normal", Some("T_RockTillable_02_N"), false, b.p.v[0].z);
    }
    let (ct, lt) = (b.p.v[6].x, b.p.v[7].x);
    b.ext(6, "Cavity Diffuse", Some("T_OL_Moss_D"), true, r * ct);
    b.ext(7, "Cavity Normal", Some("T_OL_Moss_N"), false, r * ct);
    b.ext(8, "Lichen DIffuse", Some("T_OL_CliffRock_B_Lichen_D"), true, r * lt);
    b.ext(9, "Lichen Normal", Some("T_OL_CliffRock_B_Lichen_N"), false, r * lt);
    if b.p.v[10].y > 0.0 {
        let tt = r * b.p.v[10].x;
        b.ext(10, "TopBlend_Albedo", Some("T_OL_MossyDirt_B_D"), true, tt);
        b.ext(11, "TopBlend_Normal", Some("T_OL_MossyDirt_B_N"), false, tt);
        b.ext(12, "TopBlend_SRO", Some("T_OL_MossyDirt_B_SRO"), false, tt);
        if b.p.v[11].y > 0.0 {
            let mt = b.p.v[11].x;
            b.ext(13, "TopBlend Mask", Some("T_OL_Rock_Mask_D"), false, mt);
        }
    }
    if b.p.v[2].y != 0.0 {
        let nb = b.p.v[2].x;
        b.ext(14, "Mask Warp", Some("T_Waves_N"), false, nb);
    }
    if b.p.v[2].w > 0.0 {
        b.ext(15, "World Noise", Some("VFX_T_Noise_Anisotropic2_height_D"), false, 1.0);
    }
    if bark {
        // The bark's wet streaks (kit graph): noise = T_HW_Greenhouse_Glass_Tile_MRO.G at world
        // (Y, Z) / (X, Z) × `Noise_Scale_1/centimetres`, picked by |N·Y|; dry = max(saturate((noise
        // − Offset) × Contrast), max(saturate(|WorldPosition| × Roughness_Fade), |N.Z|)) (UE axes):
        // Roughness = lerp(Roughness_Variation_Min, roughness, dry); BaseColor = lerp(c, c ×
        // lerp(Wetness_Darken, 1, max(fade, |N.Z|)), dry). `Wetness_Normal_MIP` (a normal mip bias
        // on the wet parts) is 1 in every MI, i.e. none. Slot 14 (mask warp) is free on bark.
        b.p.v[13] = Vec4::new(b.s("Noise_Scale_1/centimetres", 0.001), b.s("Roughness_Variation_Offset", 0.13), b.s("Roughness_Variation_Contrast", 20.0), b.s("Roughness_Variation_Min", 0.25));
        b.p.v[14] = Vec4::new(b.s("Roughness_Fade", 0.0003), b.s("Wetness_Darken", 0.6).clamp(0.0, 1.0), 0.0, 0.0);
        if b.ext(14, "(master) T_HW_Greenhouse_Glass_Tile_MRO", Some("T_HW_Greenhouse_Glass_Tile_MRO"), false, 1.0) {
            b.p.v[14].w = 1.0;
        }
    }
    let _ = rb;
    b.used.extend(["Add_Landscape_Top", "Roughness_Variation_Min", "Roughness_Variation_Offset", "Roughness_Variation_Contrast", "Roughness_Fade", "Wetness_Darken", "Wetness_Normal_MIP", "Noise_Scale_1/centimetres", "Simple_Wind_Intensity", "Use_Linear_Displacement_Uber"].map(str::to_owned));
    b.used.extend(
        ["Detail_Scale", "Use_Virtual_Texturing_Terrain_Blend", "VirtualTextureMask_Distance_Far", "VirtualTexture_Value_Blend_Offset", "VirtualTexture_Value_Blend_Range", "VirtualTextureMask_Distance", "VirtualTextureMask_Z_Offset", "VirtualTextureMask_Distance_Near", "Top_Moss_Use_Seasonal_Tint", "Season_General_Colour", "Season_Fall/Winter_Colour", "Season_Grass_Masking_Contrast", "Season_HardMask_Contrast", "Season_Mask_Strength", "Debug_Theme_Colour", "Sanctuary/Overland", "RefractionDepthBias"]
            .map(str::to_owned),
    );
}

/// `MM_BasicMROA` / `MM_BasicSROA` (masked). Kit graphs: MROA applies its adjusters (incl.
/// NormalHeight and `Albedo_Tint`) only behind `Use Adjusters` and UV scale behind `Use UV
/// Scaling`; opacity = MROA.A. SROA always adds its adjusters, multiplies `Diffuse Brightness`, and
/// takes opacity = SROA.A × `Opacity Multiplier` — or, with `Use Packed Alpha`, the diffuse's alpha
/// with Specular 0.5 / Roughness 1 / AO 1. v layout as BASIC (v0 adjusters + NormalHeight,
/// v1.z UV scale, v1.w constant metallic, v2.rgb diffuse multiplier). ext: 0 diffuse (mask in base).
fn masked(b: &mut Build) {
    let sroa = b.m.master() == "MM_BasicSROA";
    let mask_param = if sroa { "SROA Map" } else { "MROA Map" };
    let packed = sroa && b.sw("Use Packed Alpha", false);
    let uv = if b.sw("Use UV Scaling", false) { b.s("UV scale", 1.0) } else { 1.0 };
    let adjust = sroa || b.sw("Use Adjusters", false);
    if packed {
        b.p.flags |= F_PACKED_ALPHA;
        b.main(Slot::Base, "Diffuse Map", None, true);
        b.main(Slot::MetalRough, mask_param, None, false);
    } else {
        b.p.flags |= F_MASK_IN_BASE;
        b.main(Slot::Base, mask_param, if sroa { None } else { Some("T_Base011_MRO") }, false);
        b.ext(0, "Diffuse Map", None, true, uv);
    }
    b.main(Slot::Normal, "Normal Map", None, false);
    if !sroa {
        b.p.flags |= F_MASK_METAL;
    }
    b.p.v[0] = if adjust {
        Vec4::new(b.s("Roughness Adjuster", 0.0), if sroa { 0.0 } else { b.s("Metallic Adjuster", 0.0) }, b.s("AO Adjuster", 0.0), b.s("Normal Height", 1.0))
    } else {
        Vec4::new(0.0, 0.0, 0.0, 1.0)
    };
    b.p.v[1] = Vec4::new(0.0, 0.0, uv, 0.0);
    b.p.v[2] = if sroa {
        Vec4::splat(b.s("Diffuse Brightness", 1.0))
    } else if adjust {
        b.v("Albedo_Tint", [1.0; 4])
    } else {
        Vec4::ONE
    };
    if sroa && !packed {
        b.alpha = Some(b.s("Opacity Multiplier", 1.0).clamp(0.0, 1.0));
    }
    b.used.extend(["Use Adjusters", "Use UV Scaling", "Use Packed Alpha", "Spec Adjuster", "RefractionDepthBias"].map(str::to_owned));
}

/// WA_BLEND flags: the B layer is on (`Enable Blend Layer`), blended by vertex colour
/// (`Use Height Vertex Color Blend`, MF_HeightVC) instead of MLB_Height; the base mask replaces
/// the layers' metal / roughness / AO / specular (`Use Base SRO/MRO`); A / B give only colour and
/// normal (`Only Use Diffuse and Normal` / `... Norma B`).
pub const F_WA_B: u32 = 1 << 24;
pub const F_WA_VC: u32 = 1 << 25;
pub const F_WA_BASE: u32 = 1 << 26;
pub const F_WA_A_DN: u32 = 1 << 27;
pub const F_WA_B_DN: u32 = 1 << 28;

/// `MM_WorldAligned_DetailBlend` (kit graph; the cooked master is newer: its `Use Brightness /
/// PBR / Normal Adjusters (for A / B)` and `Use Desaturation A / B` switches gate the matching
/// parameters [I], off = neutral). Per layer: MF_WorldAlignedTextureFast diffuse / normal / mask
/// at `Texture SizeA` / `Texture Size B` (cm); metal = (SRO ? 0 : R) + Met, roughness = G +
/// Roughness, AO = B + AO, specular = (SRO ? R : 0.5) + Spec; NormalHeight. B over A by
/// MF_HeightVC (clamp(VC.R × lerp(1, lerp(h + MaskOffset, 1 − h − MaskOffset, Invert Height Map),
/// Height Strength) × Layer Opcity Multiplier), h = Displacement.G at UV0) or MLB_Height
/// (clamp(lerp(1, CheapContrast(lerp(D.G, 1 − D.G, Invert Displacement) + MaskOffset,
/// MaskContrast), Mask Strength) × Layer Opcity Multiplier)). The UV0 `Base Normal` (NormalHeight)
/// goes under the layered normal by BlendAngleCorrectedNormals; `Use Base SRO/MRO` takes metal /
/// roughness / AO / specular from `Base MRO/SRO` + Met / Roughness / AO / Spec (`Use SRO for Base`).
/// Not done: Texture Rotation, the double-layer distortion, MF_RoughnessClamp.
/// v0 x Texture SizeA, y Texture Size B, z Normal A Height, w Normal B Height
/// v1 x Brightness A, y Brightness B, z Normal Height (base), w -
/// v2 A adjusters (Met, Roughness, AO, Spec); v3 B adjusters; v4 base adjusters
/// v5 x MaskOffset, y MaskContrast, z invert, w strength; v6 x Layer Opcity Multiplier,
/// y Desaturation A, z Desaturation B
/// ext: 0 Diffuse, 1 Normal Map, 2 MRO/SRO, 3 Diffuse B, 4 Normal Map B, 5 MRO/SRO B, 6 Displacement.
fn wa_blend(b: &mut Build) {
    b.main(Slot::Normal, "Base Normal", None, false);
    let shared = b.s("Texture Size", 128.0);
    let size_a = b.s("Texture SizeA", shared);
    let size_b = b.s("Texture Size B", 128.0);
    let on = |b: &Build, k: &str| b.sw(k, false);
    let (na, nb, n0) = (
        if on(b, "Use Normal Adjuster for A") { b.s("Normal A Height", 1.0) } else { 1.0 },
        if on(b, "Use Normal Adjuster for B") { b.s("Normal B Height", 1.0) } else { 1.0 },
        if on(b, "Use Normal Adjusters") { b.s("Normal Height", 1.0) } else { 1.0 },
    );
    b.p.v[0] = Vec4::new(size_a, size_b, na, nb);
    let ba = if on(b, "Use Brightness Adjusters for A") { b.s("Diffuse Brightness A", 1.0) } else { 1.0 };
    let bb = if on(b, "Use Brightness Adjusters for B") { b.s("Diffuse Brightness B", 1.0) } else { 1.0 };
    b.p.v[1] = Vec4::new(ba, bb, n0, 0.0);
    let adj = |b: &mut Build, sw: &str, sfx: &str| -> Vec4 {
        if b.sw(sw, false) {
            Vec4::new(b.s(&format!("Met{sfx}"), 0.0), b.s(&format!("Roughness{sfx}"), 0.0), b.s(&format!("AO{sfx}"), 0.0), b.s(&format!("Spec{sfx}"), 0.0))
        } else {
            Vec4::ZERO
        }
    };
    b.p.v[2] = adj(b, "Use PBR Adjusters for A", " A");
    b.p.v[3] = adj(b, "Use PBR Adjusters for B", " B");
    b.p.v[4] = adj(b, "Use PBR Adjusters", "");
    let vc = b.sw("Use Height Vertex Color Blend", false);
    let (invert, strength) = if vc { (b.s("Invert Height Map", 0.0), b.s("Height Strength", 1.0)) } else { (b.s("Invert Displacement", 0.0), b.s("Mask Strength", 1.0)) };
    b.p.v[5] = Vec4::new(b.s("MaskOffset", 0.0), b.s("MaskContrast", 0.0), invert, strength);
    let da = if on(b, "Use Desaturation A") { b.s("Diffuse Desaturation A", 0.0) } else { 0.0 };
    let db = if on(b, "Use Desaturation B") { b.s("Diffuse Desaturation B", 0.0) } else { 0.0 };
    b.p.v[6] = Vec4::new(b.s("Layer Opcity Multiplier", 1.0), da, db, 0.0);
    b.ext(0, "Diffuse", None, true, 1.0);
    b.ext(1, "Normal Map", None, false, 1.0);
    if b.sw("Use as SRO", false) {
        b.p.flags |= F_A_SRO;
    }
    if b.sw("Only Use Diffuse and Normal", false) {
        b.p.flags |= F_WA_A_DN;
    } else {
        b.ext(2, "MRO/SRO", None, false, 1.0);
    }
    if b.sw("Enable Blend Layer", false) {
        b.p.flags |= F_WA_B;
        if vc {
            b.p.flags |= F_WA_VC;
        }
        b.ext(3, "Diffuse B", None, true, 1.0);
        b.ext(4, "Normal Map B", None, false, 1.0);
        if b.sw("Use as SRO B", false) {
            b.p.flags |= F_B_SRO;
        }
        if b.sw("Only Use Diffuse and Norma B", false) {
            b.p.flags |= F_WA_B_DN;
        } else {
            b.ext(5, "MRO/SRO B", None, false, 1.0);
        }
        b.ext(6, "Displacement", None, false, 1.0);
    }
    if b.sw("Use Base SRO/MRO", false) {
        b.p.flags |= F_WA_BASE;
        b.main(Slot::MetalRough, "Base MRO/SRO", None, false);
        if b.sw("Use SRO for Base", false) {
            b.p.flags |= F_C_SRO;
        }
    }
    double_distortion(b, 7);
    b.used.extend(["RefractionDepthBias", "Texture Rotation", "Texture Rotation B"].map(str::to_owned));
}

/// `MF_DoubleLayers_Distortions` (kit graph; `Use Double Layer Distortion`, on WA_BLEND and
/// LAYERED): two MF_Distort_Texture layers (bottom, top) over the base colour and emissive by
/// their alpha × `Disorder Opacity Bottom ` / `Top` × VertexColor.B. MF_Distort_Texture: d =
/// DistortionMap(UV0 × `Distortion Tiling` + Time × speed).RG × 2 × strength + (1 − strength);
/// uv = UV0 × layer tiling × d; BumpOffset(uv, lerp(1 − layer(uv).A, 0, `FlattenHeight`), layer
/// height ratio). Emissive = lerp(lerp(0, bottom, ab), top, at) × `Distortion Emissive Brightness`
/// × EmissiveAlphaMask(bottom uv) (× the exposure gain, MF_EmissiveAdaptation).
/// v7 bottom (tiling, height ratio, strength, opacity), v8 top (same), v9 (bottom speed xy, top
/// speed xy), v10 (Distortion Tiling, emissive brightness, FlattenHeight, on). ext: `first` bottom,
/// +1 top, +2 Distortion Map, +3 EmissiveAlphaMask.
fn double_distortion(b: &mut Build, first: usize) {
    if !b.sw("Use Double Layer Distortion", false) {
        return;
    }
    b.p.v[7] = Vec4::new(b.s("Distortion Bottom Tiling", 1.0), b.s("Distortion Bottom Height", 0.0), b.s("Disorder Strength Bottom (S)", 0.2), b.s("Disorder Opacity Bottom ", 1.0));
    b.p.v[8] = Vec4::new(b.s("Distortion Top Tiling", 1.0), b.s("Distortion Top Height", 0.0), b.s("Disorder Strength Top (S)", 0.2), b.s("Disorder Opacity Top", 1.0));
    let (sb, st) = (b.v("Disorder Speed Bottom (V2)", [0.01, 0.01, 0.0, 0.0]), b.v("Disorder Speed Top (V2)", [0.01, 0.01, 0.0, 0.0]));
    b.p.v[9] = Vec4::new(sb.x, sb.y, st.x, st.y);
    b.p.v[10] = Vec4::new(b.s("Distortion Tiling", 1.0), b.s("Distortion Emissive Brightness", 0.1), b.s("FlattenHeight", 0.0), 1.0);
    let (tb, tt) = (b.p.v[7].x, b.p.v[8].x);
    b.ext(first, "Distortion Bottom", Some("T_Blank_D"), true, tb);
    b.ext(first + 1, "Distortion Top", Some("T_Blank_D"), true, tt);
    b.ext(first + 2, "Distortion Map", Some("T_WaterCaustics_Disorder_A"), false, b.p.v[10].x);
    b.ext(first + 3, "EmissiveAlphaMask", Some("T_Blank_A"), false, tb);
    b.used.extend(["Use Double Layer Distortion", "TranslucentOverride_DstortionOpaicty", "EmissiveAdaptationDisable"].map(str::to_owned));
}

/// `MM_LayeredDetailBlend` (kit graph; the cooked master is newer: its `Use Brightness / PBR /
/// Normal Adjusters for A / B` and `Use Desaturation A / B` switches gate those parameters, off =
/// neutral, as in WA_BLEND [I]; MIs override them to *true*, so their default is false). Per layer
/// X: DetailTexturing(`Diffuse X` / `Normal Map X` at UV0 × `UV scale X` (BumpOffset by the UV0
/// mask's A × `Height Ratio X` with `Use Bump Offset X`), `Detail Diffuse X` / `Detail Normal X`
/// at UV0 × `Detail Scale X`, `Diffuse Intensity X`, `Normal Intensity X`) × `Diffuse Brightness
/// X`, Desaturation(`Diffuse Desaturation X`), NormalHeight(`Normal X Height`); metal = (SROH ? 0 :
/// M.R) + `Met X`, roughness = M.G + `Roughness X`, AO = M.B + `AO X`, specular = (SROH ? M.R :
/// 0.5) + `Spec X`. B over A by MF_HeightVC: clamp(VC.R × lerp(1, lerp(h, 1 − h, `Invert Height
/// Map`), `Height Strength`) × `Top Layer Opacity`), h = `MROH/SROH`.A at UV0 (white by default).
/// Then MF_DoubleLayers_Distortions ([`double_distortion`]).
/// v0 (UV scale A, B, Detail Scale A, B), v1 (Diffuse Intensity A, B, Normal Intensity A, B),
/// v2 (Brightness A, B, Desaturation A, B), v3 (Normal A / B Height, Height Ratio A / B: 0 = no
/// bump), v4 / v5 PBR adjusters A / B (Met, Roughness, AO, Spec), v6 (invert, strength, opacity,
/// detail diffuse B default: 1 white / 0.5 neutral). ext: 0 Detail Diffuse A, 1 Detail Normal A,
/// 2 Diffuse B, 3 Normal Map B, 4 MROH/SROH B, 5 Detail Diffuse B, 6 Detail Normal B,
/// 7..10 distortion, 11 MROH/SROH (blend height).
fn layered(b: &mut Build) {
    b.main(Slot::Base, "Diffuse A", Some("base_white_d"), true);
    b.main(Slot::Normal, "Normal Map A", None, false);
    b.main(Slot::MetalRough, "MROH/SROH A", Some("base_white_MSK"), false);
    let on = |b: &Build, k: &str| b.sw(k, false);
    let (ua, ub, da, db) = (b.s("UV scale A", 1.0), b.s("UV scale B", 1.0), b.s("Detail Scale A", 4.0), b.s("Detail Scale B", 4.0));
    b.p.v[0] = Vec4::new(ua, ub, da, db);
    b.p.v[1] = Vec4::new(b.s("Diffuse Intensity A", 1.0), b.s("Diffuse Intensity B", 1.0), b.s("Normal Intensity A", 1.0), b.s("Normal Intensity B", 1.0));
    let ba = if on(b, "Use Brightness Adjusters for A") { b.s("Diffuse Brightness A", 1.0) } else { 1.0 };
    let bb = if on(b, "Use Brightness Adjusters for B") { b.s("Diffuse Brightness B", 1.0) } else { 1.0 };
    let dsa = if on(b, "Use Desaturation A") { b.s("Diffuse Desaturation A", 0.0) } else { 0.0 };
    let dsb = if on(b, "Use Desaturation B") { b.s("Diffuse Desaturation B", 0.0) } else { 0.0 };
    b.p.v[2] = Vec4::new(ba, bb, dsa, dsb);
    let na = if on(b, "Use Normal Adjuster for A") { b.s("Normal A Height", 1.0) } else { 1.0 };
    let nb = if on(b, "Use Normal Adjuster for B") { b.s("Normal B Height", 1.0) } else { 1.0 };
    let ha = if on(b, "Use Bump Offset A") { b.s("Height Ratio A", 0.05) } else { 0.0 };
    let hb = if on(b, "Use Bump Offset B") { b.s("Height Ratio B", 0.05) } else { 0.0 };
    b.p.v[3] = Vec4::new(na, nb, ha, hb);
    if ha != 0.0 {
        b.p.flags |= F_BUMP;
    }
    let adj = |b: &mut Build, sw: &str, sfx: &str| -> Vec4 {
        if b.sw(sw, false) {
            Vec4::new(b.s(&format!("Met{sfx}"), 0.0), b.s(&format!("Roughness{sfx}"), 0.0), b.s(&format!("AO{sfx}"), 0.0), b.s(&format!("Spec{sfx}"), 0.0))
        } else {
            Vec4::ZERO
        }
    };
    b.p.v[4] = adj(b, "Use PBR Adjusters for A", " A");
    b.p.v[5] = adj(b, "Use PBR Adjusters for B", " B");
    // The master's Detail Diffuse defaults are base_white_d: white (DetailTexturing's 0.5 + 1 = ×1.5).
    let white_b = if b.m.tex("Detail Diffuse B").is_none() { 1.0 } else { 0.5 };
    b.p.v[6] = Vec4::new(b.s("Invert Height Map", 0.0), b.s("Height Strength", 0.0), b.s("Top Layer Opacity", 1.0), white_b);
    if b.sw("Use SROH for A", false) {
        b.p.flags |= F_A_SRO;
    }
    if b.sw("Use SROH for B", false) {
        b.p.flags |= F_B_SRO;
    }
    if b.m.tex("Detail Diffuse A").is_none() {
        b.p.flags |= F_DETAIL_WHITE;
    }
    b.ext(0, "Detail Diffuse A", None, true, da);
    b.ext(1, "Detail Normal A", None, false, da);
    b.ext(2, "Diffuse B", Some("base_white_d"), true, ub);
    b.ext(3, "Normal Map B", None, false, ub);
    b.ext(4, "MROH/SROH B", Some("base_white_MSK"), false, ub);
    b.ext(5, "Detail Diffuse B", None, true, db);
    b.ext(6, "Detail Normal B", None, false, db);
    b.ext(11, "MROH/SROH", None, false, 1.0);
    double_distortion(b, 7);
    b.used.extend(
        ["Top Layer Channel", "RefractionDepthBias", "Use Brightness Adjusters for A", "Use Brightness Adjusters for B", "Use Desaturation A", "Use Desaturation B", "Use Normal Adjuster for A", "Use Normal Adjuster for B", "Use PBR Adjusters for A", "Use PBR Adjusters for B", "Use Bump Offset A", "Use Bump Offset B"]
            .map(str::to_owned),
    );
}

/// `MF_Virtual_Texturing_Terrain_Blend` (kit graph, Overland branch at High): the object's
/// colour / roughness / normal blend toward the ground's (HL: the landscape RVT; ours:
/// terrain/vt.rs) by mask = (1 − saturate(|h − z| / D)) × CheapContrast(N_vertex.z + offset,
/// Z_Contrast), D = lerp(Distance_Near, Distance_Far, saturate((d − Value_Blend_Offset) /
/// Value_Blend_Range)), offset = lerp(Z_Offset_Near, Z_Offset_Far, saturate((d − 30 m) / 250 m));
/// the normal by (1 − saturate(|h − z| / D)) alone. Only MIs with the switch on and
/// `Sanctuary/Overland` off (the Sanctuary RVT is a different texture) and not `Virtual_Texturing_
/// Only_On_Epic_Settings` (off at High). `OPENHL_TERRAIN_BLEND=0` turns it off.
fn terrain_blend(b: &mut Build) {
    if std::env::var("OPENHL_TERRAIN_BLEND").is_ok_and(|v| v == "0")
        || !b.sw("Use_Virtual_Texturing_Terrain_Blend", false)
        || b.sw("Sanctuary/Overland", true)
        || b.sw("Virtual_Texturing_Only_On_Epic_Settings", false)
    {
        return;
    }
    b.p.flags |= F_TERRAIN_BLEND;
    b.p.v[15] = Vec4::new(
        b.s("VirtualTextureMask_Distance_Near", 50.0) * 0.01,
        b.s("VirtualTextureMask_Distance_Far", 50.0) * 0.01,
        b.s("VirtualTextureMask_Z_Offset_Near", -0.25),
        b.s("VirtualTextureMask_Z_Offset_Far", 1.0),
    );
    b.p.v[13] = Vec4::new(b.s("VirtualTextureMask_Z_Contrast", 1.0), b.s("VirtualTexture_Value_Blend_Offset", -3000.0) * 0.01, b.s("VirtualTexture_Value_Blend_Range", 7500.0) * 0.01, 0.0);
}

/// `MM_OL_RiverBank_A` (kit graph + MF_OL_RockTop_A "Result1"): base = Object Diffuse, roughness
/// Object SRO.G × `Rough`, AO SRO.B, Object Normal (UV0); top = TopBlend_Albedo × `DO NOT
/// MODIFY_TopBlend_Colour`, TopBlend_SRO.G / .B, TopBlend_Normal, Specular 0.25, at UV0 ×
/// `TopBlend Tiling` × the pre-multiplied instance radius (`ObjectRadius` 2800 × 0.001 × scale);
/// alpha = `GrassTopMask Opacity` × GrassTopMask.A (UV0) through MatLayerBlend_Standard. Not done:
/// MF_Weather_Global_Water (rain wetness), the RVT terrain blend. v layout: v0 x Rough, y TopBlend
/// Tiling, z GrassTopMask Opacity; v1 z ObjectRadius × 0.001 (shared with CLIFF's radius);
/// v2 rgb top colour. ext: 0 GrassTopMask, 1 TopBlend_Albedo, 2 TopBlend_Normal, 3 TopBlend_SRO.
fn riverbank(b: &mut Build) {
    b.main(Slot::Base, "Object Diffuse", None, true);
    b.main(Slot::Normal, "Object Normal", None, false);
    b.main(Slot::MetalRough, "Object MRO/SRO", None, false);
    let r = b.s("ObjectRadius", 2800.0) * 0.001;
    let tiling = b.s("TopBlend Tiling", 1.0);
    b.p.v[0] = Vec4::new(b.s("Rough", 1.0), tiling, b.s("GrassTopMask Opacity", 0.0), 0.0);
    b.p.v[1] = Vec4::new(0.0, 0.0, r, 0.0);
    b.p.v[2] = b.v("DO NOT MODIFY_TopBlend_Colour", [1.0; 4]);
    if b.p.v[0].z > 0.0 {
        b.ext(0, "GrassTopMask", Some("T_OL_BogBank_A_A_SRO"), false, 1.0);
        b.ext(1, "TopBlend_Albedo", Some("T_OL_MossyDirt_B_D"), true, r * tiling);
        b.ext(2, "TopBlend_Normal", Some("T_OL_MossyDirt_B_N"), false, r * tiling);
        b.ext(3, "TopBlend_SRO", Some("T_OL_MossyDirt_B_SRO"), false, r * tiling);
    }
    b.used.extend(["Normal", "RefractionDepthBias"].map(str::to_owned));
}

/// `MM_Glass_Basic_Texture` (kit graph): BaseColor = lerp(Diffuse × `Color Glass`, DirtMask.rgb,
/// d), d = lerp(`Dirt Opac Low`, `High`, DirtMask.A); Opacity = d + lerp(`low`, `high`,
/// Fresnel(`Fresnel Exponent`) × lerp(Diffuse.A, MRO.G, `RoughnessOpacity Strength`)); the
/// material-attributes path leaves Roughness 0.5 / Metallic 0 (the MRO only feeds opacity) and AO
/// = MRO.B. TLM_VolumetricPerVertexDirectional has no specular: HL's compiled PS adds 0.45 × the
/// specular colour (0.04) to the diffuse and zeroes the specular, so Specular = 0 here.
///
/// `UseFakePBR` (retail master, newer than the kit: ported from HL's compiled translucent PS at
/// High quality, `MI_HW_Display_Glass_A`'s shader maps) adds MF_InteriorGlassReflection's
/// emissive, MF_AdvancedFakeSpec with `SimpleCalculation` and the light vector L =
/// normalize(`LightPositionWS` − ActorPositionWS): with R = lerp(`Roughness Low`, `High`, MRO.G),
/// H = normalize(V + L), c6 = saturate(1 − N·V), m = (min(N·H, 0.5) × c6)², k = 1 + 2 ×
/// min(0.0005 × clamp(|actor − camera| − 200, 0, |actor − camera|), 1) and the interior colour
/// S = `Interior_Cube_Map`(mip 0, the reflection vector rotated about `SecondaryEnvRotationAxis`
/// by `SecondaryEnvRotation`°) × `Subsureface Color`:
/// E = min(max((`Spec` × max(N·H^(15000 − 14997 R^0.08), m² / 2) × (2.9 − 2.8 R) × k + S ×
/// (lerp(1 − c6, c6², saturate(N·L)) × lerp(0.3, 0.8, saturate(N·L)) + m)) × `FakePBRBoost`, 0),
/// `MaxPBRClamp`) × the exposure gain (MF_AutoExposureAdaptation, twice). Defaults are the cooked
/// master's (`material_defaults` example); MF_ObjectFade is the identity at its defaults.
/// Refraction is the renderer's distortion pass (render-gap-analysis §2.11), not drawn yet.
/// v0 x low, y high, z Fresnel Exponent, w RoughnessOpacity Strength; v1 x Dirt Opac Low, y High;
/// v2 rgb Color Glass; v3 xyz LightPositionWS (UE cm), w FakePBR on; v4 x Spec, y Roughness Low,
/// z Roughness High, w FakePBRBoost; v5 x MaxPBRClamp, y SecondaryEnvRotation (radians);
/// v6 xyz SecondaryEnvRotationAxis; v7 rgb Subsureface Color. ext: 0 DirtMask, 1 Interior_Cube_Map
/// (six-face strip).
fn glass_tex(b: &mut Build) {
    b.main(Slot::Base, "Diffuse", None, true);
    b.main(Slot::Normal, "Normal", None, false);
    b.main(Slot::MetalRough, "MRO", None, false);
    b.p.v[0] = Vec4::new(b.s("low", 0.1), b.s("high", 1.0), b.s("Fresnel Exponent", 3.0), b.s("RoughnessOpacity Strength", 0.0));
    // MM_Sanc_Glass_Basic_Texture's compiled PS is this master's FakePBR branch (always on), with
    // the emissive divided by the eye adaptation instead of MF_AutoExposureAdaptation (both taken
    // as the exposure gain) and its own dirt defaults (1, cooked master).
    let sanc = b.m.master() == "MM_Sanc_Glass_Basic_Texture";
    let dirt = if sanc { 1.0 } else { 0.0 };
    b.p.v[1] = Vec4::new(b.s("Dirt Opac Low", dirt), b.s("Dirt Opac High", dirt), 0.0, 0.0);
    b.p.v[2] = b.v("Color Glass", [1.0; 4]);
    b.ext(0, "DirtMask", None, true, 1.0);
    if sanc || b.sw("UseFakePBR", false) {
        let lp = b.v("LightPositionWS", [100.0, 0.0, 0.0, 1.0]);
        // Absolute UE → the shader's `ue_pos` frame (rebased by the world origin).
        b.p.v[3] = (lp.truncate() - world_origin()).extend(1.0);
        b.p.v[4] = Vec4::new(b.s("Spec", 0.5), b.s("Roughness Low", 0.0), b.s("Roughness High", 1.0), b.s("FakePBRBoost", 1.0));
        b.p.v[5] = Vec4::new(b.s("MaxPBRClamp", 1.0), b.s("SecondaryEnvRotation", 0.0).to_radians(), 0.0, 0.0);
        b.p.v[6] = b.v("SecondaryEnvRotationAxis", [0.0, 0.0, 1.0, 1.0]).truncate().extend(0.0);
        b.p.v[7] = b.v("Subsureface Color", [0.005208, 0.005208, 0.005208, 1.0]).truncate().extend(0.0);
        b.ext(1, "Interior_Cube_Map", Some("T_BlankCubemap_HDR"), false, 1.0);
    }
    // Sanc: `Refract Ratio`, the parallax box (`BoxMin / Max`, `Center Offset`, `Basis*`, `Rotation
    // Angle (0-1)`) and `Interior Color` feed nothing in its compiled base pass.
    b.used.extend(
        [
            "Fresnel Falloff", "IOR (Index of Refraction)", "Refraction Fade Distance", "Min IOR", "Use Refraction Fade", "UseFakePBR", "Subsurface Color", "RefractionDepthBias", "ObjectFadePerinstanceOverride",
            "ObjectFadeOpacity", "Refract Ratio", "Rotation Angle (0-1)", "BoxMin", "BoxMax", "Center Offset", "Interior Color", "BasisX", "BasisY", "BasisZ",
        ]
        .map(str::to_owned),
    );
}

/// Spider webs (kit graphs `MM_Cobweb_Additive`, `MM_Cobweb_Additive_Shimmer`, `MM_Cobweb_Masked`).
/// HL's web meshes have no vertex colours (`mesh_vc_probe`), so UE's VertexColor is white and the
/// graphs' `VertexColor.G` factor is 1. UV = UV0 × `Textures_Tilling_Multiplier` × (|ObjectScale| /
/// |(1,1,1)| when the mesh UV scalar is on: `UseMeshUVScalar` lerp (Additive) / `Use Mesh UV
/// Scalar` switch (default on)).
/// - Additive / Shimmer (lit translucent, TLM_VolumetricPerVertexNonDirectional; MIs are
///   Translucent or Additive): BaseColor = ChannelMask(Diffuse, `Diffuse Channel` (default A)) ×
///   `Diffuese_Color_Tint`; Opacity = saturate(m) × `Opacity_Multiplier` with m = channel ×
///   `Alpha_Mask`.R (Additive) or, Shimmer, `Use Packed Texture` ? channel : Alpha_Mask.R;
///   Emissive = `EmissiveColor` (MF_AutoExposureAdaptation) [+ Shimmer sparkle: saturate((frac(
///   N(UV × Shimmer_Scale + N(UV)) + (N(UV × Shimmer_UvWarp_Scale) + Nv·V) × 10) −
///   Sparkle_Cutoff) × 1000) × Shimmer_Emissive × (1 − saturate((|AbsoluteWorldPosition| +
///   Shimmer_Distance_Offset) / Shimmer_Falloff)), N = VFX_T_Noise02_D.R].
/// - Masked: BaseColor = Diffuse × tint, Specular / Roughness / AO = SROA R / G / B; opacity a =
///   saturate(Use Packed Texture ? Diffuse.A : Use SROA Map ? SROA.A : Alpha_Mask.R) × mult, then
///   MF_EdgeMask: t = (max(a, `1 − Opacity_Dither_Falloff`) − a) × a, mask = lerp(a,
///   DitherTemporalAA(t, `Opacity_Dither_Random`), saturate(10 t) × `Opacity_Dither_Amount`),
///   clipped at 1/3.
/// Not modelled: Burn (MF_IncendioMask, 0 without Incendio), depth fade, the high-contrast
/// gameplay option, WPO (wind / hanging / sticky).
/// Specular is folded away as for TLM_Volumetric glass (spec 0) on the translucent variants.
/// v0 Diffuse Channel mask; v1 rgb tint; v2 rgb EmissiveColor, a Opacity_Multiplier;
/// v3 (mesh UV scalar 0..1, tiling, variant 0 additive / 1 shimmer / 2 masked, Use Packed Texture);
/// v4 masked (min cap, dither random, dither amount, Use SROA Map) | shimmer (Shimmer_Scale,
/// Shimmer_UvWarp_Scale, Sparkle_Cutoff, Shimmer_Emissive); v5 shimmer (distance offset, falloff);
/// v6 xyz world origin (UE cm). ext 0 Alpha_Mask, ext 1 VFX_T_Noise02_D (shimmer).
fn cobweb(b: &mut Build) {
    let master = b.m.master().to_owned();
    let masked = master == "MM_Cobweb_Masked";
    let shimmer = master == "MM_Cobweb_Additive_Shimmer";
    b.main(Slot::Base, "Diffuse", Some("base_white_d"), true);
    b.ext(0, "Alpha_Mask", Some("T_Blank_A"), false, 1.0);
    if masked {
        b.main(Slot::MetalRough, "SROA", Some("base_white_MSK"), false);
    }
    if shimmer {
        b.ext(1, "(master) VFX_T_Noise02_D", Some("VFX_T_Noise02_D"), false, 1.0);
    }
    b.p.v[0] = b.v("Diffuse Channel", [0.0, 0.0, 0.0, 1.0]);
    b.p.v[1] = b.v("Diffuese_Color_Tint", [1.0; 4]);
    let e = b.v("EmissiveColor", [0.003, 0.004, 0.005, 0.0]);
    b.p.v[2] = e.truncate().extend(b.s("Opacity_Multiplier", 1.0));
    let mesh_uv = if master == "MM_Cobweb_Additive" { b.s("UseMeshUVScalar", 1.0) } else if b.sw("Use Mesh UV Scalar", true) { 1.0 } else { 0.0 };
    let variant = if masked { 2.0 } else if shimmer { 1.0 } else { 0.0 };
    b.p.v[3] = Vec4::new(mesh_uv, b.s("Textures_Tilling_Multiplier", 1.0), variant, if b.sw("Use Packed Texture", false) { 1.0 } else { 0.0 });
    if masked {
        b.p.v[4] = Vec4::new(1.0 - b.s("Opacity_Dither_Falloff", 0.5), b.s("Opacity_Dither_Random", 1.0), b.s("Opacity_Dither_Amount", 1.0), if b.sw("Use SROA Map", false) { 1.0 } else { 0.0 });
    } else if shimmer {
        b.p.v[4] = Vec4::new(b.s("Shimmer_Scale", 0.25), b.s("Shimmer_UvWarp_Scale", 10.0), b.s("Sparkle_Cutoff", 0.9), b.s("Shimmer_Emissive", 0.5));
        b.p.v[5] = Vec4::new(b.s("Shimmer_Distance_Offset", -1500.0), b.s("Shimmer_Falloff", 1000.0), 0.0, 0.0);
    }
    b.p.v[6] = world_origin().extend(0.0);
    // OPENHL_COBWEB_OPACITY_SAT=0: RC45's unsaturated opacity (layers.wgsl `cobweb`).
    b.p.v[7].x = if std::env::var("OPENHL_COBWEB_OPACITY_SAT").is_ok_and(|v| v.trim() == "0") { 1.0 } else { 0.0 };
    b.used.extend(
        [
            "RefractionDepthBias", "Burn", "Burn Color", "Burn Glow Sharpness", "Use_DepthFade", "Fade Distance", "Use_Wind", "Wind_Intensity", "Wind_Weight", "Wind_Speed",
            "WPO Hanging Direction", "WPO Proportional Strength", "WPO Push Impact vs Center", "WPO Wind Tile", "WPO Center Push", "Use_Sticky", "Hardness", "Radius", "StickLocation",
            "Noise_Blend_Distance", "Noise_Tiling", "UVOffset", "Use Emissive adaptation",
        ]
        .map(str::to_owned),
    );
}

/// `MM_Glass_Advanced_FakeSpec` (HL's compiled translucent base pass at High quality, map of the
/// master: the retail graph differs from the kit's, which also feeds Fresnel_1 terms the shipped
/// shader doesn't have). With N the normal-mapped world normal, V the view vector, L the sun
/// (View.AtmosphereLightDirection[0]), H = normalize(V + L), c5 = saturate(N·L), c6 = saturate(1 −
/// N·V), m = (min(N·H, 0.5) × c6)² and R = lerp(`Roughness Low`, `High`, `Scratch Roughness`.R):
/// - MF_AdvancedFakeSpec, full calculation: spec = (0.1 + 0.9 × OutdoorsDayTime × min(N·H, 1) ×
///   c5 × c6) × clamp(max(N·H^(15000 − 14997 R^0.08), m²/2) × (2.9 − 2.8 R), 0, 0.5); E =
///   min(max((`Spec` × spec + S × (lerp(1 − c6, c6², c5) × lerp(0.3, 0.8, c5) + m)) ×
///   `FakePBRBoost`, 0), `MaxPBRClamp`) × the exposure gain (MF_AutoExposureAdaptation once), S =
///   `Subsureface Color`;
/// - content = `ContentMask`.R(BumpOffset(uv × `Tiling_R`, `Height_R`)) × `Opacity R` +
///   ContentMask.G(BumpOffset(uv × `Tiling_G`, `Height_G`)) × `Opacity G` (BumpOffset ratio 0.05,
///   reference 0.5); c = content × (1 − R); f = lerp(c, 1, (1 − N·V)^`Fresnel_Exp`);
/// - BaseColor = lerp(`GlassColor_Center`, `GlassColor_Edge` × saturate(f), f); Opacity =
///   saturate(lerp(`Opacity_Low`, `Opacity_high`, saturate(max(f, ContentMask.B(G uv) × `Center
///   Opacity Offset`))) + R); TLM_Volumetric: specular folded into the diffuse as GLASS_TEX.
/// OutdoorsDayTime is MP_EmissiveAdaptation's default 0 (HL's native emissive adaptation writes it
/// at runtime; the one MI is indoors). MF_Distort_Texture: `Disorder Strength (S)` is 0 in every
/// MI, so its UV is UV0; `FlattenHeight` only feeds its compiled-away BumpOffset. Refraction: the
/// renderer's distortion pass.
/// v0 (Roughness Low, High, Spec, FakePBRBoost), v1 (MaxPBRClamp, Fresnel_Exp, Center Opacity
/// Offset, Opacity_high), v2 rgb Subsureface Color, w Opacity_Low; v3 rgb GlassColor_Edge, w Tiling_R;
/// v4 rgb GlassColor_Center, w Tiling_G; v5 (Height_R, Height_G, Opacity R, Opacity G); v6 x
/// OutdoorsDayTime. ext: 0 Scratch Roughness, 1 ContentMask.
fn glass_fakespec(b: &mut Build) {
    b.main(Slot::Normal, "Normal", None, false);
    b.p.v[0] = Vec4::new(b.s("Roughness Low", 0.5), b.s("Roughness High", 1.0), b.s("Spec", 0.5), b.s("FakePBRBoost", 1.0));
    b.p.v[1] = Vec4::new(b.s("MaxPBRClamp", 1.0), b.s("Fresnel_Exp", 1.5), b.s("Center Opacity Offset", 0.5), b.s("Opacity_high", 0.5));
    b.p.v[2] = b.v("Subsureface Color", [0.008, 0.008, 0.008, 1.0]).truncate().extend(b.s("Opacity_Low", 0.1));
    b.p.v[3] = b.v("GlassColor_Edge", [0.028922, 0.036458, 0.001139, 1.0]).truncate().extend(b.s("Tiling_R", 5.0));
    b.p.v[4] = b.v("GlassColor_Center", [0.130208, 0.130208, 0.130208, 1.0]).truncate().extend(b.s("Tiling_G", 5.0));
    b.p.v[5] = Vec4::new(b.s("Height_R", -5.0), b.s("Height_G", -10.0), b.s("Opacity R", 1.0), b.s("Opacity G", 1.0));
    b.p.v[6] = Vec4::ZERO;
    b.ext(0, "Scratch Roughness", Some("T_Blank_A"), false, 1.0);
    b.ext(1, "ContentMask", Some("T_CrystalBubble2_MSK"), false, 1.0);
    b.used.extend(
        [
            "Disorder Strength (S)", "Disorder Speed (V2)", "FlattenHeight", "Refrection_Center", "Refrection_Edge", "Refrection_Center_ Far", "Refrection_Edge_Far", "Distance divider (S)",
            "Clamp Position (S)", "Falloff Power (S)", "Use Distance based Refraction", "RefractionDepthBias",
        ]
        .map(str::to_owned),
    );
}

/// `MM_HW_Rugs` (kit graph): fine textures at UV0 × (Texture Scale U, V); palette P = lerp chain of
/// `Color 1`..`color 4` by `Color Mask`.rgb (+ `color 5`..`7` by `Color Mask 2` with `Second color
/// masks`), both at UV0; w = saturate(Overlay(`Patch Strength` × Wear Mask(UV0 × Wear Scale)[ch],
/// Worn MRO.R) + `Wear Strength`); base = lerp(Desaturation(P × Fine_MRO.R, `Desaturation`),
/// Worn_D, w); BaseColor = lerp(base, FuzzyShading(base, N, 0.2, 10, 1.2), `Fuzz Intensity`);
/// normal = lerp(Fine, Worn, w) (RNM with the rotated wrinkle normal with `Rug Wrinkles`);
/// roughness / AO = lerp(Fine, Worn).G / .B. Main slots: base = Worn_D, normal = Fine Normal,
/// mask = Fine_MRO. v layout: v0 x Fuzz Intensity, y Wear Strength, z Patch Strength,
/// w Desaturation; v1 xy Wear Scale U/V, zw Wrinkle Scale U/V; v2..v8 rgb colours 1..7;
/// v9 rgb wear-mask channel; v10 x Wrinkle Rotation (turns), zw Texture Scale U/V.
/// ext: 0 Color Mask, 1 Color Mask 2, 2 Worn Normal, 3 Worn MRO, 4 Wear Mask, 5 wrinkles normal.
fn rugs(b: &mut Build) {
    b.main(Slot::Base, "Worn Diffuse", Some("T_Rug_Detail_Worn_D"), true);
    b.main(Slot::Normal, "Fine Normal", Some("T_Rug_Detail_Fine_N"), false);
    b.main(Slot::MetalRough, "Fine_MRO", Some("T_Rug_Detail_Fine_MRO"), false);
    let (tu, tv) = (b.s("Texture Scale U", 1.0), b.s("Texture Scale V", 1.0));
    b.p.v[0] = Vec4::new(b.s("Fuzz Intensity", 1.0), b.s("Wear Strength", 0.0), b.s("Patch Strength", 0.0), b.s("Desaturation", 0.0));
    b.p.v[1] = Vec4::new(b.s("Wear Scale U", 1.0), b.s("Wear Scale V", 1.0), b.s("Wrinkle Scale U", 1.0), b.s("Wrinkle Scale V", 1.0));
    for (i, k) in ["Color 1", "color 2", "color 3", "color 4", "color 5", "color 6", "color 7"].into_iter().enumerate() {
        b.p.v[2 + i] = b.v(k, [1.0; 4]);
    }
    // `Wear Mask RGB` is a static component mask (default R); the cooked MI keeps no value for it.
    b.p.v[9] = Vec4::new(1.0, 0.0, 0.0, 0.0);
    b.p.v[10] = Vec4::new(b.s("Wrinkle Rotation", 0.0), 0.0, tu, tv);
    if b.sw("Second color masks", false) {
        b.p.flags |= F_SECOND_MASKS;
        b.ext(1, "Color Mask 2", Some("T_Circular_Rug_02_MSK"), false, 1.0);
    }
    if b.sw("Rug Wrinkles", false) {
        b.p.flags |= F_WRINKLES;
        b.ext(5, "Wrinkles", Some("T_Rug_Wrinkles_N"), false, b.p.v[1].z.max(b.p.v[1].w));
    }
    let t = tu.max(tv);
    b.ext(0, "Color Mask", Some("T_Circular_Rug_01_MSK"), false, 1.0);
    b.ext(2, "Worn Normal", Some("T_Rug_Detail_Worn_N"), false, t);
    b.ext(3, "Worn MRO", Some("T_Rug_Detail_Worn_MRO"), false, t);
    b.ext(4, "Wear Mask", Some("T_Wear_MSK"), false, b.p.v[1].x.max(b.p.v[1].y));
    b.used.extend(["Wear Mask RGB", "RefractionDepthBias"].map(str::to_owned));
}

/// `MM_GlassOpaque` (kit graph; `Diffuse Brightness` / `Use as MRO` are unwired): with
/// c = lerp(Base × `Diffuse Tint`, Base, Base.A), F(e) = (1 − N·V)^e:
/// pane = c × saturate((N·V)^S × (1 − H·F(3H))^(10 S)), S = `Fresnel Strength`, H = mask A;
/// BaseColor = clamp(lerp(lerp(pane, c × 2 × `Outside Brightness`, F(6)), c, Base.A), 0.03, 1);
/// Roughness = lerp(`Roughness Adjuster Low`, `High`, mask G), AO = mask B. Subsurface (Bevy
/// diffuse transmission, render/shading.rs) as before. v0: x Fresnel Strength, y Outside
/// Brightness, z Roughness Adjuster Low, w High; v2 rgb Diffuse Tint.
fn glass_opaque(b: &mut Build) {
    b.main(Slot::Base, "Base Color", None, true);
    b.main(Slot::Normal, "Normal", None, false);
    b.main(Slot::MetalRough, "MROH/SROH", None, false);
    b.p.v[0] = Vec4::new(b.s("Fresnel Strength", 5.0), b.s("Outside Brightness", 2.0), b.s("Roughness Adjuster Low", 0.0), b.s("Roughness Adjuster High", 1.0));
    b.p.v[2] = b.v("Diffuse Tint", [1.0; 4]);
    b.used.extend(["Diffuse Brightness", "Use as MRO", "Subsurface Brightness", "FresnelPower", "RefractionDepthBias"].map(str::to_owned));
}

/// `MM_Blend_Detail_Moss` (kit graph + MF_Overland_SimpleMossMask): base = Difuse / MRO (metallic =
/// `Metalic adjuster` while `MRO is SRO`, the default) / lerp(flat, Normal, `Normal Intensity`) at
/// UV0; moss = WorldAlignedTexture's top (Z) projection of Moss_Diffuse / Moss_Normal at
/// WorldPosition × `Moss Tiling` / 10024 cm, roughness Moss_SRO.G + `Roughness moss` (UV0), AO
/// Moss_SRO.B, specular Moss_SRO.R with `Ground Mask Use as SRO`; alpha = VertexColor.A ×
/// saturate(lerp(−4, WorldLandMask, up)) × `MossOpacity`, up from lerp(flat, normal, `blend normal`).
/// v layout (layers.wgsl `simple_moss`): v0 x Normal Intensity, y blend normal, z WorldLandMask,
/// w MossOpacity; v1 x Moss Tiling, y Roughness moss, z Metalic adjuster. ext: 0 moss diffuse,
/// 1 moss normal, 2 moss SRO.
fn simple_moss(b: &mut Build) {
    if b.m.master() == "MM_BasicSRO_Moss" {
        sro_moss(b);
        return;
    }
    b.main(Slot::Base, "Difuse", None, true);
    b.main(Slot::Normal, "Normal", None, false);
    b.main(Slot::MetalRough, "MRO", Some("T_Base011_MRO"), false);
    if b.sw("MRO is SRO", true) {
        b.p.flags |= F_METAL_CONST;
    }
    if b.sw("Ground Mask Use as SRO", false) {
        b.p.flags |= F_GROUND_SRO;
    }
    b.p.v[0] = Vec4::new(b.s("Normal Intensity", 2.0), b.s("blend normal", 1.0), b.s("WorldLandMask", 2.0), b.s("MossOpacity", 1.0));
    let tiling = b.s("Moss Tiling", 10.0);
    b.p.v[1] = Vec4::new(tiling, b.s("Roughness moss", 1.0), b.s("Metalic adjuster", 0.0), 0.0);
    b.ext(0, "Moss_Diffuse", Some("T_OverlandMoss_D"), true, 1.0);
    b.ext(1, "Moss_Normal", Some("T_OverlandMoss_N"), false, 1.0);
    b.ext(2, "Moss_SRO", Some("T_OverlandMoss_MRO"), false, 1.0);
    b.used.extend(["RefractionDepthBias"].map(str::to_owned));
}

/// `MM_ObjectDistanceBlend_Moss` (kit graph; 1,443 Overland MIs). Every attribute but the normal
/// lerps ground -> object by a = saturate(VertexColor.R / (T_PerlinNoise.R(UV0 x `Tiling`) x
/// `Noise Blend Distance`)) (`Paint intersection` + `Use Edge Noise Mask`; without the noise mask
/// a = VertexColor.R). Object: `Object Diffuse` / `Object Normal` / `Object MRO/SRO` (UV0; R metallic
/// unless `Object Mask Use as SRO`, G roughness, B AO), specular 0.5. Ground: `Ground Diffuse` =
/// WorldAlignedTexture's Z (top) projection (TextureSize unconnected: the input's 64 cm preview
/// value [I]), `Ground MRO/SRO` at UV0. Normal = the object's. Then MatLayerBlend_Standard with
/// MF_Overland_OpacityMaskMoss (`Tiling_1`: Moss_Diffuse / Moss_Normal top projection at world
/// position x Tiling_1 / 10024 cm, FuzzyShading(`Core Darkness` 0.3, `Power` 8, `Edge Brightness`
/// 1) x `Moss Color`; Moss_SRO at UV0: specular R (`Ground Mask Use as SRO` on), roughness G +
/// `Roughness moss`, AO B, metallic 0) at alpha VertexColor.A x saturate(lerp(-4, `WorldLandMask`,
/// (N.up + 1) / 2)) x `SnowOpacity`, N = lerp(flat, object normal, `blend normal`).
/// Not done: `Paint intersection` off (DistanceToNearestSurface: no distance fields; the object
/// layer is used), `Dithering Debug`, MF_Wind_CharacterResponse, MF_Impostor_Baking_SRO_Bark.
/// v: v0 y blend normal, z WorldLandMask, w SnowOpacity; v1 x Tiling_1, y Roughness moss;
/// v3 rgb Moss Color; v4 FuzzyShading (core, power, edge); v5 x noise Tiling, y Noise Blend
/// Distance, z paint intersection, w edge noise; v6 x ground texture size (cm), y ground mask is
/// SRO, z object mask is SRO. ext: 0..2 moss D / N / SRO, 3 Ground Diffuse, 4 Ground MRO/SRO,
/// 5 T_PerlinNoise.
fn odb_moss(b: &mut Build) {
    b.main(Slot::Base, "Object Diffuse", None, true);
    b.main(Slot::Normal, "Object Normal", None, false);
    b.main(Slot::MetalRough, "Object MRO/SRO", None, false);
    b.p.v[0] = Vec4::new(1.0, b.s("blend normal", 1.0), b.s("WorldLandMask", 2.0), b.s("SnowOpacity", 1.0));
    b.p.v[1] = Vec4::new(b.s("Tiling_1", 10.0), b.s("Roughness moss", 1.0), 0.0, 0.0);
    b.p.v[3] = b.v("Moss Color", [1.0; 4]);
    b.p.v[4] = Vec4::new(b.s("Core Darkness", 0.3), b.s("Power", 8.0), b.s("Edge Brightness", 1.0), 0.0);
    let paint = b.sw("Paint intersection", true);
    let edge = b.sw("Use Edge Noise Mask", true);
    b.p.v[5] = Vec4::new(b.s("Tiling", 3.0), b.s("Noise Blend Distance", 1.0), f32::from(u8::from(paint)), f32::from(u8::from(edge)));
    let ground_sro = b.sw("Ground Mask Use as SRO", false);
    let object_sro = b.sw("Object Mask Use as SRO", false);
    b.p.v[6] = Vec4::new(64.0, f32::from(u8::from(ground_sro)), f32::from(u8::from(object_sro)), 0.0);
    b.ext(0, "Moss_Diffuse", Some("T_OverlandMoss_D"), true, 1.0);
    b.ext(1, "Moss_Normal", Some("T_OverlandMoss_N"), false, 1.0);
    b.ext(2, "Moss_SRO", Some("T_OverlandMoss_MRO"), false, 1.0);
    b.ext(3, "Ground Diffuse", None, true, 1.0);
    b.ext(4, "Ground MRO/SRO", None, false, 1.0);
    if paint && edge {
        let t = b.p.v[5].x;
        b.ext(5, "(master) T_PerlinNoise", Some("T_PerlinNoise"), false, t);
    }
    b.used.extend(["Blend Edge Fall Off", "Dithering Fall Off", "Dithering Debug", "RefractionDepthBias"].map(str::to_owned));
}

/// `MM_BasicSRO_Moss` (kit graph + MF_Overland_Moss; 1,771 Overland instances): the BasicSRO
/// base at UV0 × `UV scale` (with `Use Adjusters`: Diffuse Brightness, Specular / Roughness / AO
/// Adjuster, NormalHeight), SROMap R = specular, metallic 0; moss = SIMPLE_MOSS's top projection
/// (`Tiling_1`) with FuzzyShading(`Core Darkness` 0.8, `Power` 8, `Edge Brightness` 1) ×
/// `Moss Color`, specular / roughness (+ `Roughness moss`) / AO from Moss_SRO; the same alpha.
/// Not done: the emissive (`Use Emissive`). v: v0 x Normal Height, y blend normal, z WorldLandMask,
/// w MossOpacity; v1 x Tiling_1, y Roughness moss, w UV scale; v2 adjusters (spec, rough, AO,
/// brightness); v3 rgb Moss Color; v4 FuzzyShading (core, power, edge).
fn sro_moss(b: &mut Build) {
    b.p.flags |= F_SRO_MOSS;
    b.main(Slot::Base, "Diffuse Map", None, true);
    b.main(Slot::Normal, "Normal Map", None, false);
    b.main(Slot::MetalRough, "SROMap", Some("T_Base011_MRO"), false);
    let adj = b.sw("Use Adjusters", false);
    let a = |b: &mut Build, k: &str, d: f32, n: f32| if adj { b.s(k, d) } else { n };
    let nh = a(b, "Normal Height", 1.0, 1.0);
    let bright = a(b, "Diffuse Brightness", 1.0, 1.0);
    b.p.v[2] = Vec4::new(a(b, "Specular Adjuster", 0.0, 0.0), a(b, "Roughness Adjuster", 0.0, 0.0), a(b, "AO Adjuster", 0.0, 0.0), bright);
    b.p.v[0] = Vec4::new(nh, b.s("blend normal", 1.0), b.s("WorldLandMask", 2.0), b.s("MossOpacity", 1.0));
    let uv = if b.sw("Use UV Scaling", false) { b.s("UV scale", 1.0) } else { 1.0 };
    b.p.v[1] = Vec4::new(b.s("Tiling_1", 10.0), b.s("Roughness moss", 1.0), 0.0, uv);
    b.p.v[3] = b.v("Moss Color", [1.0, 0.64433, 0.62442, 1.0]);
    b.p.v[4] = Vec4::new(b.s("Core Darkness", 0.8), b.s("Power", 8.0), b.s("Edge Brightness", 1.0), 0.0);
    b.ext(0, "Moss_Diffuse", Some("T_OverlandMoss_D"), true, 1.0);
    b.ext(1, "Moss_Normal", Some("T_OverlandMoss_N"), false, 1.0);
    b.ext(2, "Moss_SRO", Some("T_OverlandMoss_MRO"), false, 1.0);
    b.used.extend(["RefractionDepthBias", "Use Emissive", "Emissive Brightness", "Emissive Map"].map(str::to_owned));
}

/// `MM_LampInterior` (kit graph): Lamp / Lamp Emissive at BumpOffset(UV0, height = `Parallax Depth`,
/// `Height Ratio`); BaseColor = lerp(Lamp, Top Layer, Top.A); Emissive = Lamp Emissive × `Emissive
/// Color` × `Emissive Multiplier` × `AnimatedFlicker` × MF_Flicker (its mean: (Low + High) / 2) ×
/// `Flicker Strength (S)` × (1 − Top.A), × the exposure gain (UE's emissive adaptation). With `Use
/// MRO` the MRO map's R/G/B (UV0), else roughness = Top.A. Not done: `AdjustForDayNight` (2 MIs),
/// `Lamp Use Rotation`, the flicker animation. v layout: v0 x Parallax Depth, y Height Ratio, z
/// Normal Height. ext: 0 Top Layer Base Color.
fn lamp(b: &mut Build) {
    b.main(Slot::Base, "Lamp", Some("T_candle_light_D"), true);
    b.main(Slot::Emissive, "Lamp Emissive", Some("T_candle_light_D"), true);
    b.main(Slot::Normal, "Normal Map", None, false);
    if b.sw("Use MRO", false) {
        b.p.flags |= F_USE_MRO | F_MASK_METAL;
        b.main(Slot::MetalRough, "MRO Map", Some("T_Base011_MRO"), false);
    }
    b.ext(0, "Top Layer Base Color", None, true, 1.0);
    b.p.flags |= F_BUMP;
    b.p.v[0] = Vec4::new(b.s("Parallax Depth", 0.0), b.s("Height Ratio", 0.0), b.s("Normal Height", 1.0), 0.0);
    let flicker = 0.5 * (b.s("Flicker Low Brightness", 0.0) + b.s("Flicker High Brightness", 3.0));
    let k = b.s("Emissive Multiplier", 5.0) * b.s("AnimatedFlicker", 1.0) * flicker * b.s("Flicker Strength (S)", 3.0) * b.p.gain;
    let c = b.v("Emissive Color", [1.0; 4]);
    b.emissive = Some(LinearRgba::rgb(c.x * k, c.y * k, c.z * k));
    b.used.extend(["Flicker Frequency (S)", "Use MRO", "Use emissive adaptation", "RefractionDepthBias"].map(str::to_owned));
}

/// `MM_BlendPOM` (kit graph + engine ParallaxOcclusionMapping): layer A's UVs (UV0 × UV scale) are
/// ray-marched against its mask's A (steps = floor(lerp(Max, Min, |V·N|)), UV step = −V.xy/V.z ×
/// Height Ratio A / steps, linear refinement); B is not parallaxed. HeightLerp(A, B, VertexColor.R ×
/// Opacity B, lerp(B.A, A.A, Top Layer Height Blend Opacity), Diffuse B Height Contrast) for base
/// (× brightness), NormalHeight normals, roughness (+ adjusters), AO, specular / metallic by
/// `Use MROH`. v layout (layers.wgsl `pom`): v4 x UV scale, y Height Ratio A, z Min Steps, w Max
/// Steps; v5 x Opacity B, y contrast, z Top Layer Height Blend Opacity; v6 x Brightness A, y
/// Brightness B, z Normal A Height, w Normal B Height; v7 x Roughness A Adjuster, y Roughness B
/// Adjuster, z Spec Adjuster, w Met Adjuster. ext: 0 Diffuse B, 1 Normal Map B, 2 mask B.
fn pom(b: &mut Build) {
    b.main(Slot::Base, "Diffuse A", None, true);
    b.main(Slot::Normal, "Normal Map A", None, false);
    b.main(Slot::MetalRough, "MROH/SROH Map A", None, false);
    let uv = b.s("UV scale", 1.0);
    // HL scales Max Steps per pixel by DitherTemporalAA × `TempAA Step Multiplier` (TAA resolves the
    // noise); a fixed Max Steps is the deterministic equivalent.
    b.p.v[4] = Vec4::new(uv, b.s("Height Ratio A", 0.025), b.s("Min Steps", 8.0), b.s("Max Steps", 32.0));
    b.used.push("TempAA Step Multiplier".to_owned());
    b.p.v[5] = Vec4::new(b.s("Opacity B", 1.0), b.s("Diffuse B Height Contrast", 1.0), b.s("Top Layer Height Blend Opacity", 0.0), 0.0);
    b.p.v[6] = Vec4::new(b.s("Diffuse Brightness A", 1.0), b.s("Diffuse Brightness B", 1.0), b.s("Normal A Height", 1.0), b.s("Normal B Height", 1.0));
    b.p.v[7] = Vec4::new(b.s("Roughness A Adjuster", 0.0), b.s("Roughness B Adjuster", 0.0), b.s("Spec Adjuster", 0.0), b.s("Met Adjuster", 0.0));
    if b.sw("Use MROH", false) {
        b.p.flags |= F_USE_MROH;
    }
    b.p.flags |= F_BUMP;
    b.ext(0, "Diffuse B", None, true, uv);
    b.ext(1, "Normal Map B", None, false, uv);
    b.ext(2, "MROH/SROH Map B", None, false, uv);
    b.used.extend(["Height Ratio B", "Use Roughness Adjuster", "Use Brightness Adjusters for A", "Use Brightness Adjusters for B", "Use Spec Adjuster", "Use AO Adjuster", "Use Normal Adjuster for A", "Use Normal Adjuster for B", "Use Met Adjuster", "Specify Manual Texture", "RefractionDepthBias"].map(str::to_owned));
}

/// `MM_Cloth` (kit graph; `Use Fuzzy Shading` / `Use Micro Details` are stale switches):
/// BaseColor = lerp(c, FuzzyShading(c, N, 0.2, 10, 1.2), Diffuse.A × Fuzz Intensity) with
/// c = Diffuse × Π lerp(1, colorN, ColorMask.rgb[N]) × Base Color Brightness; Normal =
/// RNM(Normal, lerp(flat, FlattenNormal(Cloth Detail Normal(UV0 × Detail Scale), 1 − Diffuse.A),
/// Detail Amount)); MRO adjusters added. Everything at UV0. v layout (layers.wgsl `cloth`):
/// v0 x rough adj, y metal adj, z ao adj, w Base Color Brightness; v1 x Detail Scale, y Detail
/// Amount, z Fuzz Intensity; v2/v3/v4 rgb color1/2/3; v5 xyz |ColorSize| (cm). ext: 0 detail
/// normal, 1 colour mask.
fn cloth(b: &mut Build) {
    b.main(Slot::Base, "Diffuse", None, true);
    b.main(Slot::Normal, "Normal", None, false);
    b.main(Slot::MetalRough, "MRO Mask", Some("T_Base011_MRO"), false);
    b.p.flags |= F_MASK_METAL;
    b.p.v[0] = Vec4::new(b.s("Roughness  Adjuster", 0.0), b.s("Metallic Adjuster", 0.0), b.s("AO  Adjuster", 0.0), b.s("Base Color Brightness", 1.0));
    let scale = b.s("Detail Scale", 1.0);
    b.p.v[1] = Vec4::new(scale, b.s("Detail Amount", 0.4), b.s("Fuzz Intensity", 1.0), 0.0);
    b.p.v[2] = b.v("color1", [1.0; 4]);
    b.p.v[3] = b.v("color2", [1.0; 4]);
    b.p.v[4] = b.v("color3", [1.0; 4]);
    b.p.v[5] = b.v("ColorSize", [1024.0, 1024.0, 1024.0, 1.0]).abs().max(Vec4::splat(1.0));
    if b.sw("WorldAlignedColorMask", false) {
        b.p.flags |= F_WORLD_COLOR_MASK;
    }
    b.ext(0, "Cloth Detail Normal", Some("T_Fabric001_N"), false, scale);
    b.ext(1, "Color Mask", None, false, 1.0);
    b.used.extend(["Use Fuzzy Shading", "Use Micro Details", "Use PBR Adjusters", "spec", "RefractionDepthBias", "Color Mask"].map(str::to_owned));
}

/// `MM_TransfigurationColorSwap_MROA` (kit graph). With D / N / M = Diffuse / Normal / MROA Map at
/// UV0 × `UV_Scale` and a = (`BlackAlpha` ? 0 : M.A):
/// - swatch s = `Current Color Swatch` at (0, clamp(CheapContrast(a, `Colour_Gradient_Contrast`) +
///   `Colour_Gradient_Offset`)), clamped sampler;
/// - L = Desaturation(D) + `BaseColour_TintLuminosity_Offset` + (lum(swatch(0, 0.7)) −
///   lum(T_SwatchColor_03_D(0, 0.7))) × `Luminosity_Albedo_Offset`;
/// - k = clamp(CheapContrast(1 − a + `Mask_Offset`, `Mask_Contrast`));
/// - BaseColor = lerp(lerp(lerp(s, normalize(s) × L, `DONOTEDIT_Use_BaseColor_Luminosity`), D, k), D,
///   `Colour_Is_Default`);
/// - Metallic = lerp(0, lerp(`MinMetal `, `MaxMetal `, M.R), k); Roughness = lerp(saturate(lerp(
///   `Colovaria_Roughness_Min`, `Max`, M.G)), M.G, k); AO = M.B; Normal = (N.xy × `Normal intensity`, N.z);
/// - Emissive = `BaseColor_Alpha_Is_Emissive` ? (1 − D.A) × `Emissive Color` × `Emissive_Power` ×
///   lerp(`Glow_Pulse_Min_Intensity`, `Max`, MF_PotionTablesOvenPulse) : `Emissive Color` (× the
///   exposure gain for MF_BloomAdaptation, as the other emissive ports). The pulse is
///   VFX_T_Noise04_D.B panned by (t, 0.1468 t), t = Time × `Glow_Pulse Speed` (+ (x − y − z) /
///   `World pos randomisation` with `Use world offset`, UE world cm).
/// The cooked master's newer `UseMetalnessAdjust` / `Roughness Adjust` (25 / 6 pairs) aren't in the kit graph.
/// v0 x Normal intensity, y UV_Scale, z MinMetal, w MaxMetal; v1 x/y roughness min/max, z gradient
/// contrast, w gradient offset; v2 x Mask_Contrast, y Mask_Offset, z Colour_Is_Default, w use
/// luminosity; v3 x tint luminosity offset, y Luminosity_Albedo_Offset, z BlackAlpha, w alpha is
/// emissive; v4 x glow min, y glow max, z pulse speed, w world randomisation (0 = off).
/// ext: 0 swatch, 1 T_SwatchColor_03_D, 2 VFX_T_Noise04_D.
fn transfig(b: &mut Build) {
    b.main(Slot::Base, "Diffuse Map", None, true);
    b.main(Slot::Normal, "Normal Map", None, false);
    b.main(Slot::MetalRough, "MROA Map", None, false);
    b.p.v[0] = Vec4::new(b.s("Normal intensity", 1.0), b.s("UV_Scale", 1.0), b.s("MinMetal ", 0.0), b.s("MaxMetal ", 1.0));
    b.p.v[1] = Vec4::new(b.s("Colovaria_Roughness_Min", 0.0), b.s("Colovaria_Roughness_Max", 1.0), b.s("Colour_Gradient_Contrast", 0.0), b.s("Colour_Gradient_Offset", 0.0));
    b.p.v[2] = Vec4::new(b.s("Mask_Contrast", 0.0), b.s("Mask_Offset", 0.0), b.s("Colour_Is_Default", 1.0), b.s("DONOTEDIT_Use_BaseColor_Luminosity", 0.0));
    let alpha_emissive = b.sw("BaseColor_Alpha_Is_Emissive", false);
    b.p.v[3] = Vec4::new(b.s("BaseColour_TintLuminosity_Offset", 0.0), b.s("Luminosity_Albedo_Offset", 1.0), if b.sw("BlackAlpha", false) { 1.0 } else { 0.0 }, if alpha_emissive { 1.0 } else { 0.0 });
    let rand = if b.sw("Use world offset", true) { b.s("World pos randomisation", 0.0) } else { 0.0 };
    b.p.v[4] = Vec4::new(b.s("Glow_Pulse_Min_Intensity", 0.0), b.s("Glow_Pulse_Max_Intensity", 1.0), b.s("Glow_Pulse Speed", 0.5), rand);
    let e = b.v("Emissive Color", [0.0, 0.0, 0.0, 1.0]);
    let k = b.p.gain * if alpha_emissive { b.s("Emissive_Power", 1.0) } else { 1.0 };
    b.emissive = Some(LinearRgba::rgb(e.x * k, e.y * k, e.z * k));
    b.ext(0, "Current Color Swatch", Some("T_SwatchColor_01_D"), true, 1.0);
    b.ext(1, "(master) T_SwatchColor_03_D", Some("T_SwatchColor_03_D"), true, 1.0);
    if alpha_emissive {
        b.ext(2, "(master) VFX_T_Noise04_D", Some("VFX_T_Noise04_D"), false, 1.0);
    }
    b.used.extend(["Dithered Opacity Switch", "RefractionDepthBias", "UseMetalnessAdjust", "Roughness Adjust"].map(str::to_owned));
}

/// [`SIMPLE`] masters: the wiring table's textures into the material's slots (raw), its mask
/// channels and constants. v0 constants (metal, rough, spec, AO 1), v1 channel per (metal, rough,
/// AO, spec), v2 rgb base colour vector (white without one).
fn simple(b: &mut Build) {
    let Some(w) = SIMPLE.iter().find(|w| w.0 == b.m.master()).copied() else { return };
    let (_, base, color, normal, mask, ch, consts) = w;
    // "T:<texture>": a non-parameter sample of a fixed texture (the master's own reference).
    match base {
        Some(p) if p.starts_with("T:") => {
            b.main(Slot::Base, "(master)", Some(&p[2..]), true);
        }
        Some(p) => {
            b.main(Slot::Base, p, None, true);
        }
        None => {}
    }
    if let Some(p) = normal {
        b.main(Slot::Normal, p, None, false);
    }
    if let Some(p) = mask {
        b.main(Slot::MetalRough, p, None, false);
    }
    let c = |b: &mut Build, (k, d): (&str, f32)| if k.is_empty() { d } else { b.s(k, d) };
    b.p.v[0] = Vec4::new(c(b, consts[0]), c(b, consts[1]), c(b, consts[2]), 1.0);
    b.p.v[1] = Vec4::new(ch[0] as f32, ch[1] as f32, ch[2] as f32, ch[3] as f32);
    b.p.v[2] = match color {
        Some(k) => b.v(k, [0.7, 0.7, 0.7, 1.0]),
        None => Vec4::ONE,
    };
    b.used.push("RefractionDepthBias".to_owned());
}

/// `WorldGridMaterial`, transcribed from HL's compiled base pass (`material_shader` example,
/// shader map of /Engine/EngineMaterials/WorldGridMaterial): M = T_Default_Material_Grid_M,
/// N = T_Default_Material_Grid_N (both raw), UV = UV0, fade = saturate((PixelDepth − 24 cm) /
/// 1500 cm):
/// - a = M.r(UV × 20) × 0.6 + 0.4; b = M.g(UV × 5); c = M.g(UV × 0.5); bf = lerp(b, 1, fade);
/// - BaseColor = saturate(lerp(a, 1 − a, bf) × ((c + b(1 − fade)) × 0.5 + 0.25) × 0.365 + 0.295) × 0.5)
///   (grey);
/// - Roughness = saturate(c × 0.5 + lerp(b × 0.3 + 0.7, 1, fade)); Metallic 0, Specular 0.5;
/// - Normal = (N.xy(UV × 10) × 0.3, N.z).
/// The shader has no parameters (its emissive reads two uniform-expression slots; not decoded,
/// taken as black).
fn world_grid(b: &mut Build) {
    b.main(Slot::Base, "(master) T_Default_Material_Grid_M", Some("T_Default_Material_Grid_M"), false);
    b.main(Slot::Normal, "(master) T_Default_Material_Grid_N", Some("T_Default_Material_Grid_N"), false);
}

/// `VFX_M_AmbientPainting` on a static canvas (a frame mesh whose slot is the MI itself, no
/// painting blueprint: HL shows the MI's own `RenderTarget` texture, or `PosterTexture` when
/// `Poster` is 1; no MI uses a fractional `Poster`). Moving portraits come through
/// [`PaintingCanvas`] instead. Slots: base = the canvas, normal = BrushNormal, mask = BrushMap.
fn painting_mi(b: &mut Build) {
    let poster = b.s("Poster", 0.0) >= 0.5;
    if poster {
        b.main(Slot::Base, "PosterTexture", Some("3BroomStx_Door_01_D"), true);
    } else {
        b.main(Slot::Base, "RenderTarget", Some("T_AmbientPaintingMediaBink_D"), true);
    }
    b.main(Slot::Normal, "BrushNormal", Some("T_PaintingTextures_N"), false);
    b.main(Slot::MetalRough, "BrushMap", Some("T_PaintingTextures_MSK"), false);
    let cell = b.v("FrameScaleOffset", [0.25; 4]);
    let m = b.m;
    let used = std::cell::RefCell::new(vec![]);
    b.p = painting_params(
        &|k: &str| {
            used.borrow_mut().push(k.to_owned());
            m.scalar(k)
        },
        cell.to_array(),
    );
    b.used.extend(used.into_inner());
    b.used.extend(["VignetteColor", "VignetteTexture", "Color Addition", "RefractionDepthBias"].map(str::to_owned));
}

/// `MM_Prop` (kit graph). UV = UV0 × `UV scale` for Diffuse / Normal / MRO / SRO / MROS (the
/// `Use UV Scaling` switch feeds nothing); with s = `UseSpecInput`, b = `UseBoth` (scalars):
/// - BaseColor = `Diffuse Tint` × D × pow(clamp(1 − VertexNormalWS·CameraVector, 1e-6), `Fresnel
///   Power`) (`Socket` lerps the value with itself; `Graident Fade` is off in every MI);
/// - Metallic = lerp(MRO.R, lerp(0, MROS.R, b), s); Specular = lerp(0.5, lerp(SRO.R, MROS.A, b), s);
///   Roughness = lerp(MRO.G, lerp(SRO.G, MROS.G, b), s); AO = lerp(MRO.B, lerp(SRO.B, MROS.B, b), s);
/// - OpacityMask = lerp(lerp(MRO.A, SRO.A, s), D.A, `MaskOnDiffuse`) × `Mask Opacity Multiplier`;
/// - Normal = NormalHeight(N, `Normal Height`);
/// - Emissive = lerp(`EmssiveFresnel_Low`, `High`, Fresnel(5, 0.04)) × `Emissive Map`(UV0) ×
///   `Emissive Brightness` × `Emissive Color Tint` × MF_Flicker(`Flicker Low / High Brightness`,
///   `Flicker Frenquency`) (× the exposure gain, MF_AutoExposureAdaptation).
/// The VFX layers (Corruption, Ghostify, DeathlyHallowfy, wetness, iridescence, relic glow,
/// backlit, portrait flatten, cutout) are gameplay effects, off at rest. With `MaskOnDiffuse` < 1
/// the depth / shadow cut-out still uses D.A (6 pairs).
/// v0 (UseSpecInput, UseBoth, MaskOnDiffuse, Mask Opacity Multiplier), v1 (Fresnel Power, Normal
/// Height, EmssiveFresnel_Low, High), v2 Diffuse Tint, v3 rgb emissive tint × brightness, v4
/// (flicker low, high, frequency, UV scale). ext: 0 SRO, 1 MROS, 2 Emissive Map, 3 T_FlickerNoice_MSK.
fn prop(b: &mut Build) {
    b.main(Slot::Base, "Diffuse", Some("T_Blank_D"), true);
    b.main(Slot::Normal, "Normal", None, false);
    b.main(Slot::MetalRough, "MRO", Some("T_Blank_MSK"), false);
    let uv = b.s("UV scale", 1.0);
    b.p.v[0] = Vec4::new(b.s("UseSpecInput", 0.0), b.s("UseBoth", 0.0), b.s("MaskOnDiffuse", 1.0), b.s("Mask Opacity Multiplier", 1.0));
    b.p.v[1] = Vec4::new(b.s("Fresnel Power", 0.0), b.s("Normal Height", 1.0), b.s("EmssiveFresnel_Low", 1.0), b.s("EmssiveFresnel_High", 1.0));
    b.p.v[2] = b.v("Diffuse Tint", [1.0; 4]);
    let et = b.v("Emissive Color Tint", [1.0; 4]) * b.s("Emissive Brightness", 0.0);
    b.p.v[3] = et.truncate().extend(0.0);
    b.p.v[4] = Vec4::new(b.s("Flicker Low Brightness", 1.0), b.s("Flicker High Brightness", 1.0), b.s("Flicker Frenquency", 5.0), uv);
    b.alpha = Some(b.p.v[0].w.max(0.0));
    b.ext(0, "SRO", Some("T_Blank_MSK"), false, uv);
    b.ext(1, "MROS", Some("T_Blank_MSK"), false, uv);
    if et.truncate().max_element() > 0.0 {
        b.ext(2, "Emissive Map", Some("T_Blank_D"), true, 1.0);
        b.ext(3, "(function) T_FlickerNoice_MSK", Some("T_FlickerNoice_MSK"), false, 1.0);
    }
    b.used.extend(
        ["Use UV Scaling", "Socket", "Graident Fade", "Gradient Map", "Gradient Threadshold", "Gradient Power", "Fade Color", "Mask Opacity Power", "Use Spec Input", "Use Both", "Mask On Diffuse", "RefractionDepthBias"]
            .map(str::to_owned),
    );
}

/// `BaseFlattenMaterial` (engine graph), constants: Metallic / Specular / Roughness / AO =
/// `MetallicConst` / `SpecularConst` / `RoughnessConst` / `AmbientOcclusionConst`; BaseColor =
/// `DiffuseTexture` (`UseDiffuse`) else `DiffuseConst`; Normal = `NormalTexture` (all at UV0: the
/// cooked `UseCustomUV` / `UseUV-1` pick UV0 when no other channel switch is on). The generic
/// mapping already bound the diffuse / normal textures.
fn flatten_plain(m: &MatJson, mat: &mut StandardMaterial, log: &mut Log) {
    mat.metallic = m.scalar("MetallicConst").unwrap_or(0.0);
    mat.perceptual_roughness = m.scalar("RoughnessConst").unwrap_or(0.0);
    mat.reflectance = (0.5 * m.scalar("SpecularConst").unwrap_or(0.0)).max(0.0).sqrt();
    mat.metallic_roughness_texture = None;
    if m.switch("UseDiffuse") == Some(false) {
        let c = m.vector("DiffuseConst").unwrap_or([0.0; 4]);
        mat.base_color = Color::linear_rgb(c[0], c[1], c[2]);
        mat.base_color_texture = None;
    }
    if m.switch("UseNormal") == Some(false) {
        mat.normal_map_texture = None;
    }
    log.map("BaseFlattenMaterial: metallic / roughness / specular constants", &["MetallicConst", "RoughnessConst", "SpecularConst", "AmbientOcclusionConst", "OpacityConst", "OpacityMaskConst", "UseDiffuse", "UseNormal", "UseCustomUV", "UseUV-1"]);
}

/// `BaseFlattenMaterial` with textures (engine graph): Metallic = `PackMetallic` ? Packed.R :
/// `UseMetallic` ? MetallicTexture : `MetallicConst`; Roughness = `PackRoughness` ? Packed.G :
/// `UseRoughness` ? RoughnessTexture : const; Specular = `PackSpecular` ? Packed.B : `UseSpecular` ?
/// SpecularTexture : const; AO = `UseAmbientOcclusion` ? AO texture : const.
/// v0 consts (metal, rough, spec, AO); v1 (pack metal, pack rough, pack spec, use AO); v2 (use
/// metal, use rough, use spec). ext: 0 Packed, 1 Metallic, 2 Roughness, 3 Specular, 4 AO texture.
fn flatten(b: &mut Build) {
    b.main(Slot::Base, "DiffuseTexture", None, true);
    if b.sw("UseNormal", true) {
        b.main(Slot::Normal, "NormalTexture", None, false);
    }
    b.p.v[0] = Vec4::new(b.s("MetallicConst", 0.0), b.s("RoughnessConst", 0.0), b.s("SpecularConst", 0.0), b.s("AmbientOcclusionConst", 1.0));
    let f = |b: &Build, k: &str| if b.sw(k, false) { 1.0 } else { 0.0 };
    b.p.v[1] = Vec4::new(f(b, "PackMetallic"), f(b, "PackRoughness"), f(b, "PackSpecular"), f(b, "UseAmbientOcclusion"));
    b.p.v[2] = Vec4::new(f(b, "UseMetallic"), f(b, "UseRoughness"), f(b, "UseSpecular"), 0.0);
    b.ext(0, "PackedTexture", None, false, 1.0);
    b.ext(1, "MetallicTexture", None, false, 1.0);
    b.ext(2, "RoughnessTexture", None, false, 1.0);
    b.ext(3, "SpecularTexture", None, false, 1.0);
    b.ext(4, "AmbientOcclusionTexture", None, false, 1.0);
    b.used.extend(["OpacityConst", "OpacityMaskConst", "UseDiffuse", "UseCustomUV", "UseUV-1", "UseUV1", "UseUV2", "UseUV3", "UseUV4", "UseUV5", "UseUV6", "UseEmissive", "UseOpacity", "UseOpacityMask", "RefractionDepthBias"].map(str::to_owned));
}

/// `MM_ClothMasked` (kit graph). With D = `Diffuse`, M = `MROA Mask`, CM = `Color Mask` at UV0:
/// c = D × lerp(1, `color1`, CM.R) × lerp(1, `color2`, CM.G) × lerp(1, `color3`, CM.B) × `Base Color
/// Brightness`; BaseColor = lerp(c, FuzzyShading(c, N, 0.2, 10, 1.2), D.A × `Fuzz Intensity`);
/// Metallic / Roughness / AO = M.RGB + `Metallic / Roughness / AO Adjuster`; OpacityMask = M.A ×
/// `opacity`; Normal = BlendAngleCorrectedNormals(`Normal`, lerp(flat, FlattenNormal(`Cloth Detail
/// Normal` at UV0 × `Detail Scale`, 1 − D.A), `Detail Amount`)). The cooked master is newer: `Use
/// Fuzzy Shading` / `Use PBR Adjusters` switch those parts (applied unless an MI sets them false,
/// as the kit graph always applies them [I]). The mask goes into the base-colour slot (the alpha
/// cut-out of every pass reads it there, × `opacity` in the factor's alpha) and the diffuse into
/// ext 0. Subsurface colour / thickness: render::shading's transmission.
/// v0 (Metallic, Roughness, AO Adjuster, Base Color Brightness), v1 (Detail Scale, Detail Amount,
/// Fuzz Intensity, fuzzy on), v2..v4 color1..3. ext: 0 Diffuse, 1 Cloth Detail Normal, 2 Color Mask.
fn cloth_masked(b: &mut Build) {
    b.p.flags |= F_MASK_IN_BASE;
    b.main(Slot::Base, "MROA Mask", Some("T_Base011_MRO"), false);
    b.main(Slot::Normal, "Normal", None, false);
    let adj = b.sw("Use PBR Adjusters", true);
    b.p.v[0] = if adj { Vec4::new(b.s("Metallic Adjuster", 0.0), b.s("Roughness Adjuster", 0.0), b.s("AO Adjuster", 0.0), 0.0) } else { Vec4::ZERO };
    b.p.v[0].w = b.s("Base Color Brightness", 1.0);
    let scale = b.s("Detail Scale", 1.0);
    b.p.v[1] = Vec4::new(scale, b.s("Detail Amount", 0.4), b.s("Fuzz Intensity", 1.0), if b.sw("Use Fuzzy Shading", true) { 1.0 } else { 0.0 });
    b.p.v[2] = b.v("color1", [1.0, 1.0, 1.0, 0.0]);
    b.p.v[3] = b.v("color2", [1.0, 1.0, 1.0, 0.0]);
    b.p.v[4] = b.v("color3", [1.0, 1.0, 1.0, 0.0]);
    b.alpha = Some(b.s("opacity", 1.0).max(0.0));
    b.ext(0, "Diffuse", Some("base_white_d"), true, 1.0);
    b.ext(1, "Cloth Detail Normal", Some("T_Fabric001_N"), false, scale);
    b.ext(2, "Color Mask", None, false, 1.0);
    b.used.extend(
        ["Use PBR Adjusters", "Use Fuzzy Shading", "Use Wind Feature", "Wind Intensity", "Wind Speed", "Wind Weight", "Subsurface Brightness", "Subsurface Texture Strength", "Subsurface Thickness", "Subsurface Color", "spec", "Burn Color", "RefractionDepthBias"]
            .map(str::to_owned),
    );
}

/// `MM_WorldAligned_SRO` (kit graph): BaseColor / Normal = MF_WorldAlignedTextureFast of `Diffuse
/// Map` / `Normal Map` at `Texture Size` (cm); Roughness / AO = the same projection of `SRO Map`'s
/// G / B (its R is unwired: Specular stays 0.5, Metallic 0). v0 x Texture Size. ext: 0 diffuse,
/// 1 normal, 2 SRO.
fn wa_sro(b: &mut Build) {
    b.p.v[0] = Vec4::new(b.s("Texture Size", 1024.0), 0.0, 0.0, 0.0);
    b.ext(0, "Diffuse Map", Some("base_white_d"), true, 1.0);
    b.ext(1, "Normal Map", None, false, 1.0);
    b.ext(2, "SRO Map", Some("base_Black_SRO"), false, 1.0);
    b.used.push("RefractionDepthBias".to_owned());
}

/// `MM_Icicle` + `ML_Icicle` (kit graphs; `Add Crack` and `Use Diffuse Input` are off in every
/// cooked MI, so only those branches are ported). With UV = UV0 × `Master Tiling` and C =
/// T_CrystalCrack_MSK(UV):
/// - bubbles: T_CrystalBubble_MSK at BumpOffset(UV × `Bubble / Noise / Cloud Tiling`, C.G,
///   −0.2 / −0.5 / −1.0, reference 0.3 / 0.2 / 0.3); m = R × `Bubble (R) Strength` × 0.2 + G ×
///   `Noise (G) Strength` × 0.15 + B × `Cloud (B) Strength` × 0.05;
/// - base = FuzzyShading(lerp(`Background Color`, `Content Color`, m × `Overall Opacity`),
///   normalize(NormalHeight(N, `Ice Normal Height`)), `Core Darkness`, `Shading Power`, `Edge
///   Brightness`);
/// - frost f = saturate(3 max(R₁, G₂, B₃, k) k), k = saturate(((LocalPosition / ObjectBounds).z +
///   VertexNormalWS.z + 2) / 4)² × `Frosted Amount`;
/// - BaseColor = clamp(lerp(base, lerp(lerp(lerp(`Frosted Color`, 0, F(0.8, 0.001)), 0.6, F(6, 0)),
///   `Content Color`, F(6, 0) × m), f × `Frosted Color`.A), 0, 0.95) with F(e, b) UE Fresnel of the
///   vertex normal; Roughness = lerp(r, lerp(f, 1, r)², f) × SROA.G, r = `Roughtness Multiplier`;
///   Specular = SROA.R; AO = SROA.B; Normal = NormalHeight(normalize(NormalHeight(N, lerp(0.2, 0.8,
///   f))), `Normal Height`). The SubsurfaceColor (lerp(c, c², f) × `Subsurface Brighness`, c =
///   saturate(base) × `Subsurface Color`) goes to render::shading's subsurface transmission.
/// ObjectBounds comes from the entity's Aabb through its MeshTag ([`tag_object_bounds`]).
/// v0 (Master, Bubble, Noise, Cloud Tiling), v1 (Bubble, Noise, Cloud strength, Overall Opacity),
/// v2 rgb Background, v3 rgb Content w Frosted Amount, v4 Frosted Color, v5 (Core Darkness,
/// Shading Power, Edge Brightness, Ice Normal Height), v6 (Roughtness Multiplier, Normal Height,
/// frost on). ext: 0 T_CrystalCrack_MSK, 1 T_CrystalBubble_MSK.
fn icicle(b: &mut Build) {
    b.main(Slot::Normal, "Normal", Some("T_Rock_Dark_Brown1_N"), false);
    b.main(Slot::MetalRough, "SROA", Some("base_white_MSK"), false);
    b.p.v[0] = Vec4::new(b.s("Master Tiling", 1.0), b.s("Bubble Tiling", 10.0), b.s("Noise Tiling", 4.0), b.s("Cloud Tiling", 2.5));
    b.p.v[1] = Vec4::new(b.s("Bubble (R) Strength", 1.0), b.s("Noise (G) Strength", 0.55), b.s("Cloud (B) Strength", 0.2), b.s("Overall Opacity", 1.0));
    b.p.v[2] = b.v("Background Color", [0.03311, 0.04374, 0.07227, 1.0]);
    let content = b.v("Content Color", [0.72196, 0.80611, 0.95597, 1.0]);
    b.p.v[3] = content.truncate().extend(b.s("Frosted Amount", 1.0));
    b.p.v[4] = b.v("Frosted Color", [0.7991, 0.88792, 1.0, 1.0]);
    b.p.v[5] = Vec4::new(b.s("Core Darkness", 0.2), b.s("Shading Power", 2.0), b.s("Edge Brightness", 4.0), b.s("Ice Normal Height", 1.0));
    b.p.v[6] = Vec4::new(b.s("Roughtness Multiplier", 0.1), b.s("Normal Height", 0.0), if b.sw("Use Frost Effect", true) { 1.0 } else { 0.0 }, 0.0);
    let t = b.p.v[0].x;
    b.ext(0, "(layer) T_CrystalCrack_MSK", Some("T_CrystalCrack_MSK"), false, t);
    b.ext(1, "(layer) T_CrystalBubble_MSK", Some("T_CrystalBubble_MSK"), false, t * b.p.v[0].y.max(b.p.v[0].z).max(b.p.v[0].w));
    b.used.extend(["Subsurface Color", "Subsurface Brighness", "Icicle Opacity", "Chip Tensity", "Crack Opacity", "Crack Tiling", "Crack Color", "Chip Color", "Add Crack", "Use Diffuse Input", "RefractionDepthBias"].map(str::to_owned));
}

/// `MM_Candles` (kit graph): BaseColor = Diffuse × `Color Tint`; Metallic / Specular / Roughness =
/// `Metallic` / `Spec` / `Roughness`; Emissive = `EmissiveColor` × lerp(E, E × (1 − F)^`Power`,
/// `Fresnel Strength`) × MF_Flicker × `Emissive Intensity` (× the particle dynamic parameter, 1 on
/// meshes; × the exposure gain for MF_AutoExposureAdaptation, as the lanterns), with E = Emissive
/// Map, F = UE Fresnel(`Exponet`, `ReflectionFraction`) of the pixel normal. MF_Flicker =
/// lerp(`Flicker Low Brightness`, `High`, T_FlickerNoice_MSK.R at (s − 1, s − 1)), s =
/// sin(Time × 0.01 × `Flicker Frenquency`) (the particle-random offset is 0 on meshes, so every
/// candle flickers together, as in HL). `UseEmDistanceFade` is a particle parameter (0 on meshes);
/// the SimpleGrassWind node is unwired.
/// v0 rgb Color Tint, w Metallic; v1 x Spec, y Roughness, z Exponet, w ReflectionFraction;
/// v2 x Power, y Fresnel Strength, z Flicker Low, w Flicker High; v3 x Flicker Frenquency.
/// ext: 0 T_FlickerNoice_MSK.
fn candle(b: &mut Build) {
    // The plain path (`candles`) may already have queued the emissive map: one job is enough.
    let id = b.h.id();
    b.lib.jobs.retain(|j| j.material.id() != id);
    b.main(Slot::Base, "Diffuse Map", Some("base_white_d"), true);
    b.main(Slot::Normal, "Normal Map", None, false);
    b.main(Slot::Emissive, "Emissive Map", Some("base_white_d"), true);
    b.p.v[0] = b.v("Color Tint", [1.0; 4]).truncate().extend(b.s("Metallic", 0.0));
    b.p.v[1] = Vec4::new(b.s("Spec", 0.5), b.s("Roughness", 0.4), b.s("Exponet", 1.0), b.s("ReflectionFraction", 0.16));
    b.p.v[2] = Vec4::new(b.s("Power", 2.0), b.s("Fresnel Strength", 0.5), b.s("Flicker Low Brightness", 5.0), b.s("Flicker High Brightness", 10.0));
    b.p.v[3] = Vec4::new(b.s("Flicker Frenquency", 5.0), 0.0, 0.0, 0.0);
    let e = b.v("EmissiveColor", [0.96875, 0.84745, 0.48353, 1.0]);
    let k = b.s("Emissive Intensity", 5.0) * b.p.gain;
    b.emissive = Some(LinearRgba::rgb(e.x * k, e.y * k, e.z * k));
    b.ext(0, "(master) T_FlickerNoice_MSK", Some("T_FlickerNoice_MSK"), false, 1.0);
    b.used.extend(["Use Emissive Flicker", "minFrom (S)", "maxFrom (S)", "EmDistanceScale_Min", "RefractionDepthBias"].map(str::to_owned));
}

/// `MM_Foliage_Master` (and the crosshatch imposters, same parameter names): UE's TwoSidedFoliage
/// `SubsurfaceColor` = Desaturation(BaseColor, 1 − SSS Saturation) × SSS Tint ×
/// max(lerp(SSS Opacity Min, SSS Opacity Max, MROA.B), SSS OpacityClamp) (kit graph, `SSSColour`).
/// v layout (layers.wgsl `foliage_transmission`): v12 rgb SSS Tint, a 1 − SSS Saturation;
/// v13 x SSS Opacity Min, y SSS Opacity Max, z SSS OpacityClamp.
/// `MM_LeafStatics_MRO` (kit graph): SubsurfaceColor = `Subsurface` texture × `Subsurface Color`
/// (× MF_GlobalSubsurface's day factor, 1): F_SSS_TEX, ext 0 = the texture, v12 rgb = the colour,
/// v13 = (1, 1, 0) so the opacity term is 1.
/// `MM_Overland_Coast_FoliageOnWater` (coast seaweed; kit graph), the plain `StandardMaterial`
/// parts: BaseColor = HueShift(Diffuse × `Diffuse Brightness` × `Leaf Color`) (× saturate(max(
/// height above the water, 0.99)) with `Offset to Water_Overland`, i.e. ≥ 0.99: taken as 1);
/// `Override_Roughness` → the `Roughness` constant; `Override_Specular` → `Specular` (else MRO.R
/// with `MRO/SRO` off); Metallic = MRO.R with `MRO/SRO`, else 0. Not modelled: the WPO that floats
/// the fronds on the water surface (Flow's VT heightmap + wave cascades), `Hue Shift Range` (0 in
/// every MI).
fn foliage_on_water_plain(m: &MatJson, mat: &mut StandardMaterial, used: &mut Vec<String>) {
    let k = m.scalar("Diffuse Brightness").unwrap_or(1.0).max(0.0);
    let leaf = m.vector("Leaf Color").unwrap_or([1.0; 4]);
    let c = mat.base_color.to_linear();
    mat.base_color = Color::linear_rgba((c.red * k * leaf[0]).min(1.0), (c.green * k * leaf[1]).min(1.0), (c.blue * k * leaf[2]).min(1.0), c.alpha);
    let mro = m.switch("MRO/SRO") != Some(false);
    if m.switch("Override_Roughness") == Some(true) {
        mat.perceptual_roughness = m.scalar("Roughness").unwrap_or(0.5).clamp(0.089, 1.0);
        // The constant replaces the texture's roughness; the texture's metal (MRO.R) is ~0 on
        // every coast frond, so the slot goes (metal 0) rather than carry roughness along.
        mat.metallic_roughness_texture = None;
        mat.metallic = 0.0;
    } else if !mro {
        mat.metallic = 0.0;
    }
    let spec = if m.switch("Override_Specular") == Some(true) || mro { m.scalar("Specular").unwrap_or(0.5) } else { 0.5 };
    // UE F0 = 0.08 × Specular; Bevy F0 = 0.16 × reflectance².
    mat.reflectance = (0.5 * spec.clamp(0.0, 1.0)).sqrt();
    used.extend(["Diffuse Brightness", "Leaf Color", "MRO/SRO", "Override_Roughness", "Roughness", "Override_Specular", "Specular", "Offset to Water_Overland"].map(str::to_owned));
}

fn foliage(b: &mut Build) {
    if b.m.master() == "MM_Overland_Coast_FoliageOnWater" {
        // SubsurfaceColor = `Subsurface` × `Subsurface Color` (no multiplier, no hue shift: the
        // MIs leave `Hue Shift Range` at 0).
        b.p.flags |= F_SSS_TEX;
        b.p.v[12] = b.v("Subsurface Color", [0.452648, 0.625, 0.080729, 1.0]).truncate().extend(0.0);
        b.p.v[13] = Vec4::new(1.0, 1.0, 0.0, 0.0);
        b.ext(0, "Subsurface", Some("base_black_d"), true, 1.0);
        return;
    }
    if b.m.master() == "MM_PlantsGrassMRO" {
        // MM_PlantsGrassMRO (kit graph): Specular / Roughness = SRO.R / G, SubsurfaceColor =
        // `Subsurface` × `Subsurface Color` (× MF_GlobalSubsurface's day factor, 1).
        b.p.flags |= F_SSS_TEX | F_MASK_SPEC;
        b.p.v[12] = b.v("Subsurface Color", [0.45265, 0.625, 0.08073, 1.0]).truncate().extend(0.0);
        b.p.v[13] = Vec4::new(1.0, 1.0, 0.0, 0.0);
        b.ext(0, "Subsurface", Some("base_black_d"), true, 1.0);
        return;
    }
    if matches!(b.m.master(), "MM_LeafStatics_MRO" | "MM_TreeLeaves") {
        // MM_TreeLeaves (kit graph): HueShift(Subsurface) × `Subsurface Color` × `Subsurface
        // multiplier` (0.5). MF_WorldPositionHueShift: HueShift(diffuse and subsurface) by
        // (noise × 2 − 1) × `Hue Shift Range`, the noise looked up at a sine of the instance
        // position (ours: a hash of it: the same spread, other values).
        b.p.flags |= F_SSS_TEX;
        if b.m.master() == "MM_TreeLeaves" {
            // `Hue Shift Range` defaults to 0 (MF_WorldPositionHueShift): MIs without it don't shift.
            let range = b.s("Hue Shift Range", 0.0);
            if range != 0.0 {
                b.p.flags |= F_HUE;
                b.p.v[11] = Vec4::new(range, b.s("Hue Shift Sensitivity", 0.1), 0.0, 0.0);
                b.ext(1, "(function) T_FlickerNoice_MSK", Some("T_FlickerNoice_MSK"), false, 1.0);
            }
        }
        let c = b.v("Subsurface Color", [0.45265, 0.625, 0.08073, 1.0]);
        let k = if b.m.master() == "MM_TreeLeaves" { b.s("Subsurface multiplier", 0.5) } else { 1.0 };
        b.p.v[12] = (c.truncate() * k).extend(0.0);
        b.p.v[13] = Vec4::new(1.0, 1.0, 0.0, 0.0);
        b.ext(0, "Subsurface", None, true, 1.0);
        return;
    }
    if b.m.master() == "MM_CombinedCrosshatch_Fixed_Normals" && imposter_normals() {
        b.p.flags |= F_IMPOSTER;
    }
    if b.m.master() == "MM_Foliage_Master" {
        // The Normal output (kit graph; `Use_Linear_Displacement_Uber` is on wherever
        // `Wind_Affects_Normals` is, so MF_Wind_Modifies_Normals never changes it):
        // `Use Backface Normal fix` ? n × TwoSidedSign : MF_Grass_Upward_Normals(n).
        if b.sw("Use Backface Normal fix", false) {
            b.p.flags |= F_FOL_BACKFACE_FIX;
        } else if b.sw("PointNormalsUpOverDistance", false) {
            b.p.flags |= F_FOL_UP_NORMALS;
            b.p.v[10] = Vec4::new(
                b.s("Near_Grass_Normal_Upward_Blend_Intensity", 0.0),
                b.s("Far_Grass_Normal_Upward_Blend_Intensity", 0.0),
                b.s("Grass_Normal_Upward_Blend_Distance_Range", 3000.0),
                b.s("Grass_Distant_Roughness_Offset", 0.5),
            );
        }
        b.used.extend(["Use Backface Normal fix", "PointNormalsUpOverDistance", "Use_Linear_Displacement_Uber", "Wind_Affects_Normals"].map(str::to_owned));
    }
    let tint = b.v("SSS Tint", [1.0; 4]);
    let sat = b.s("SSS Saturation", 1.0);
    b.p.v[12] = tint.truncate().extend(1.0 - sat);
    b.p.v[13] = Vec4::new(b.s("SSS Opacity Min", 0.0), b.s("SSS Opacity Max", 1.0), b.s("SSS OpacityClamp", 0.0), 0.0);
    b.used.push("Use SSS opacity for translucency".to_owned());
}

#[cfg(test)]
pub(super) mod shader_tests {
    //! Composes `layers.wgsl` (and `cloth_lib.wgsl`) with Bevy 0.19's own shader modules (the
    //! vendored crates first, then the registry's) under the shader defs of a typical layers
    //! pipeline and validates the result with naga, so WGSL errors fail `cargo test` instead of
    //! the pipeline at runtime. Validation uses wgpu-core's own flags (`ValidationFlags::all()`).

    use std::{
        collections::HashMap,
        path::{Path, PathBuf},
    };

    use naga_oil::compose::{ComposableModuleDescriptor, Composer, NagaModuleDescriptor, ShaderDefValue, ShaderLanguage};

    fn wgsl_under(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                wgsl_under(&p, out);
            } else if p.extension().is_some_and(|x| x == "wgsl") {
                out.push(p);
            }
        }
    }

    /// Every importable Bevy / OpenHL WGSL module: (import path, file, source). Vendored crates win.
    fn modules() -> Vec<(String, String, String)> {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut roots: Vec<PathBuf> = vec![repo.join("crates/client/src")];
        let vendored: Vec<String> = std::fs::read_dir(repo.join("vendor")).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        roots.extend(vendored.iter().map(|v| repo.join("vendor").join(v).join("src")));
        let home = std::env::var("CARGO_HOME").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from(std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).unwrap_or_default()).join(".cargo"));
        for reg in std::fs::read_dir(home.join("registry/src")).into_iter().flatten().flatten() {
            for c in std::fs::read_dir(reg.path()).into_iter().flatten().flatten() {
                let n = c.file_name().to_string_lossy().into_owned();
                if n.starts_with("bevy_") && n.ends_with("-0.19.1") && !vendored.iter().any(|v| n.starts_with(&format!("{v}-"))) {
                    roots.push(c.path().join("src"));
                }
            }
        }
        let mut seen = std::collections::HashSet::new();
        let mut out = vec![];
        for r in roots {
            let mut files = vec![];
            wgsl_under(&r, &mut files);
            for f in files {
                let Ok(src) = std::fs::read_to_string(&f) else { continue };
                let Some(path) = src.lines().find_map(|l| l.trim().strip_prefix("#define_import_path").map(|p| p.trim().to_owned())) else { continue };
                if seen.insert(path.clone()) {
                    out.push((path, f.to_string_lossy().into_owned(), src));
                }
            }
        }
        out
    }

    pub(in crate::hlmaterial) fn composer() -> Composer {
        let mut c = Composer::non_validating().with_capabilities(naga::valid::Capabilities::all());
        let mut pending = modules();
        loop {
            let before = pending.len();
            pending.retain(|(_, file, src)| {
                c.add_composable_module(ComposableModuleDescriptor { source: src, file_path: file, language: ShaderLanguage::Wgsl, as_name: None, additional_imports: &[], shader_defs: HashMap::new() })
                    .is_err()
            });
            if pending.is_empty() || pending.len() == before {
                break;
            }
        }
        c
    }

    pub(in crate::hlmaterial) fn defs(list: &[&str], uints: &[(&str, u32)]) -> HashMap<String, ShaderDefValue> {
        let mut d: HashMap<String, ShaderDefValue> = list.iter().map(|k| (k.to_string(), ShaderDefValue::Bool(true))).collect();
        d.extend(uints.iter().map(|(k, v)| (k.to_string(), ShaderDefValue::UInt(*v))));
        d
    }

    pub(in crate::hlmaterial) fn check(c: &mut Composer, src: &str, file: &str, d: HashMap<String, ShaderDefValue>) {
        let module = match c.make_naga_module(NagaModuleDescriptor { source: src, file_path: file, shader_defs: d, ..Default::default() }) {
            Ok(m) => m,
            Err(e) => panic!("{file}: {}", e.emit_to_string(c)),
        };
        // The flags wgpu-core validates shader modules with (device/resource.rs).
        let flags = naga::valid::ValidationFlags::all();
        if let Err(e) = naga::valid::Validator::new(flags, naga::valid::Capabilities::all()).validate(&module) {
            panic!("{file}: validation: {}", e.emit_to_string(src));
        }
    }

    pub(in crate::hlmaterial) const UINTS: &[(&str, u32)] = &[("MATERIAL_BIND_GROUP", 3), ("MAX_DIRECTIONAL_LIGHTS", 10), ("MAX_CASCADES_PER_LIGHT", 4), ("AVAILABLE_STORAGE_BUFFER_BINDINGS", 16), ("MAX_RECT_LIGHTS", 8), ("SCREEN_SPACE_SPECULAR_TRANSMISSION_BLUR_TAPS", 8), ("SORTED_FRAGMENT_MAX_COUNT", 8)];

    #[test]
    fn layers_wgsl_composes() {
        let mut c = composer();
        let src = include_str!("layers.wgsl");
        let common = ["VERTEX_POSITIONS", "VERTEX_NORMALS", "VERTEX_UVS", "VERTEX_UVS_A", "VERTEX_OUTPUT_INSTANCE_INDEX", "VISIBILITY_RANGE_DITHER", "DEPTH_PREPASS", "SCREEN_SPACE_AMBIENT_OCCLUSION", "TONEMAP_IN_SHADER"];
        // Bindless, every vertex attribute (the world statics with HL vertex colours).
        let mut a: Vec<&str> = common.to_vec();
        a.extend(["BINDLESS", "VERTEX_TANGENTS", "VERTEX_COLORS", "STANDARD_MATERIAL_NORMAL_MAP"]);
        check(&mut c, src, "layers.wgsl", defs(&a, UINTS));
        // Bindless, no tangents / colours / normal map (older caches, untextured).
        let mut b: Vec<&str> = common.to_vec();
        b.push("BINDLESS");
        check(&mut c, src, "layers.wgsl", defs(&b, UINTS));
        // No UVs / normals beyond positions (degenerate meshes must still compose).
        check(&mut c, src, "layers.wgsl", defs(&["VERTEX_POSITIONS", "VERTEX_NORMALS", "VERTEX_OUTPUT_INSTANCE_INDEX", "BINDLESS"], UINTS));
        // The FOLIAGE pipelines' lean variant.
        let mut f: Vec<&str> = common.to_vec();
        f.extend(["BINDLESS", "VERTEX_TANGENTS", "VERTEX_COLORS", "STANDARD_MATERIAL_NORMAL_MAP", "LAYERS_FOLIAGE"]);
        check(&mut c, src, "layers.wgsl", defs(&f, UINTS));
        // Crosshatch imposters (far-field), with and without a normal map.
        f.push("LAYERS_IMPOSTER");
        check(&mut c, src, "layers.wgsl", defs(&f, UINTS));
        let mut fd = f.clone();
        fd.push("LAYERS_IMPOSTER_DEBUG");
        fd.push("LAYERS_BLEND_DEBUG");
        fd.push("IMPOSTER_TEMPORAL");
        check(&mut c, src, "layers.wgsl", defs(&fd, UINTS));
        let fi: Vec<&str> = f.iter().copied().filter(|d| *d != "STANDARD_MATERIAL_NORMAL_MAP").collect();
        check(&mut c, src, "layers.wgsl", defs(&fi, UINTS));
        // Non-bindless platforms.
        let mut n: Vec<&str> = common.to_vec();
        n.extend(["VERTEX_TANGENTS", "VERTEX_COLORS", "STANDARD_MATERIAL_NORMAL_MAP"]);
        check(&mut c, src, "layers.wgsl", defs(&n, UINTS));
    }

    /// RC36 (research/mainthread-freeze.md Q4): the persistent driver pipeline cache can only hit
    /// if a variant composes to the same module in every session. Two fresh composers (each with
    /// its own randomly seeded hash maps, as two game sessions) must produce identical modules
    /// for the slow blended variants.
    #[test]
    fn blended_layers_variants_compose_deterministically() {
        // The defs of the slow (15-20 s) surfaces.wgsl multiply variant of the RC36 cold run.
        let base = [
            "MESH_PIPELINE", "VERTEX_OUTPUT_INSTANCE_INDEX", "VERTEX_POSITIONS", "VERTEX_NORMALS", "VERTEX_UVS", "VERTEX_UVS_A", "VERTEX_UVS_B", "VERTEX_TANGENTS", "SCREEN_SPACE_AMBIENT_OCCLUSION", "CONTACT_SHADOWS",
            "NORMAL_PREPASS", "DEPTH_PREPASS", "MOTION_VECTOR_PREPASS", "VIEW_PROJECTION_PERSPECTIVE", "PCSS_SAMPLERS_AVAILABLE", "ENVIRONMENT_MAP", "IRRADIANCE_VOLUME", "TEMPORAL_JITTER", "SHADOW_FILTER_METHOD_TEMPORAL",
            "DISTANCE_FOG", "ATMOSPHERE", "MULTIPLE_LIGHT_PROBES_IN_ARRAY", "MULTIPLE_LIGHTMAPS_IN_ARRAY", "IRRADIANCE_VOLUMES_ARE_USABLE", "CLUSTERED_DECALS_ARE_USABLE", "LIGHT_TEXTURES", "BINDLESS",
        ];
        for (file, src) in [("layers.wgsl", include_str!("layers.wgsl")), ("surfaces.wgsl", include_str!("surfaces.wgsl"))] {
            for blend in [&["PREMULTIPLY_ALPHA", "BLEND_PREMULTIPLIED_ALPHA"][..], &["PREMULTIPLY_ALPHA", "BLEND_MULTIPLY"][..], &["BLEND_ALPHA"][..]] {
                let mut d: Vec<&str> = base.to_vec();
                d.extend(blend);
                let module = || {
                    let mut c = composer();
                    let m = c.make_naga_module(NagaModuleDescriptor { source: src, file_path: file, shader_defs: defs(&d, UINTS), ..Default::default() }).expect("composes");
                    format!("{m:?}")
                };
                let (a, b) = (module(), module());
                assert!(a == b, "{file} {blend:?}: two sessions compose different modules ({} vs {} bytes of debug), so their pipelines miss the driver cache", a.len(), b.len());
            }
        }
    }

    #[test]
    fn layers_vertex_shaders_compose() {
        let mut c = composer();
        let common = ["VERTEX_POSITIONS", "VERTEX_NORMALS", "VERTEX_UVS", "VERTEX_UVS_A", "VERTEX_TANGENTS", "VERTEX_OUTPUT_INSTANCE_INDEX", "VISIBILITY_RANGE_DITHER"];
        let mut main: Vec<&str> = common.to_vec();
        main.extend(["BINDLESS", "VERTEX_COLORS"]);
        check(&mut c, include_str!("layers_vs.wgsl"), "layers_vs.wgsl", defs(&main, UINTS));
        let mut pre: Vec<&str> = common.to_vec();
        pre.extend(["BINDLESS", "PREPASS_PIPELINE", "NORMAL_PREPASS", "NORMAL_PREPASS_OR_DEFERRED_PREPASS", "MOTION_VECTOR_PREPASS", "DEPTH_PREPASS"]);
        check(&mut c, include_str!("layers_prepass_vs.wgsl"), "layers_prepass_vs.wgsl", defs(&pre, UINTS));
        // Shadow pass: depth only.
        let shadow: Vec<&str> = vec!["VERTEX_POSITIONS", "VERTEX_UVS", "VERTEX_UVS_A", "BINDLESS", "PREPASS_PIPELINE", "DEPTH_PREPASS", "VERTEX_OUTPUT_INSTANCE_INDEX"];
        check(&mut c, include_str!("layers_prepass_vs.wgsl"), "layers_prepass_vs.wgsl", defs(&shadow, UINTS));
    }

    /// The crosshatch imposter prepass fragment (far-field): normal + motion prepass, depth-only /
    /// shadow, non-bindless.
    #[test]
    fn imposter_prepass_composes() {
        let mut c = composer();
        let src = include_str!("imposter_prepass.wgsl");
        let common = ["VERTEX_POSITIONS", "VERTEX_NORMALS", "VERTEX_UVS", "VERTEX_UVS_A", "VERTEX_TANGENTS", "VERTEX_OUTPUT_INSTANCE_INDEX", "PREPASS_PIPELINE", "MAY_DISCARD", "LAYERS_IMPOSTER"];
        let mut full: Vec<&str> = common.to_vec();
        full.extend(["BINDLESS", "PREPASS_FRAGMENT", "NORMAL_PREPASS", "NORMAL_PREPASS_OR_DEFERRED_PREPASS", "MOTION_VECTOR_PREPASS", "DEPTH_PREPASS", "VISIBILITY_RANGE_DITHER", "STANDARD_MATERIAL_NORMAL_MAP"]);
        check(&mut c, src, "imposter_prepass.wgsl", defs(&full, UINTS));
        let shadow: Vec<&str> = vec!["VERTEX_POSITIONS", "VERTEX_UVS", "VERTEX_UVS_A", "BINDLESS", "PREPASS_PIPELINE", "DEPTH_PREPASS", "VERTEX_OUTPUT_INSTANCE_INDEX", "MAY_DISCARD", "LAYERS_IMPOSTER", "UNCLIPPED_DEPTH_ORTHO_EMULATION"];
        check(&mut c, src, "imposter_prepass.wgsl", defs(&shadow, UINTS));
        let mut nb: Vec<&str> = common.to_vec();
        nb.extend(["PREPASS_FRAGMENT", "NORMAL_PREPASS", "NORMAL_PREPASS_OR_DEFERRED_PREPASS", "STANDARD_MATERIAL_NORMAL_MAP"]);
        check(&mut c, src, "imposter_prepass.wgsl", defs(&nb, UINTS));
    }

    #[test]
    fn cloth_lib_composes() {
        let mut c = composer();
        let src = "#import openhl::cloth::cloth_sheen\n@fragment fn f() -> @location(0) vec4<f32> { let n = vec3<f32>(0.0, 0.0, 1.0); return vec4<f32>(cloth_sheen(vec3<f32>(0.5), 0.6, n, n, n, n), 1.0); }";
        check(&mut c, src, "cloth_test.wgsl", HashMap::new());
    }
}

#[cfg(test)]
mod map_tests {
    //! The Rust side of the mapping on synthetic material JSONs (the shader is covered by
    //! `shader_tests`): which textures go where and what lands in the parameter vectors.

    use super::*;
    use crate::hlmaterial::{JobKind, Library, Log};

    /// Vendored bevy_pbr depth-only shadows: only wind twins (whose prepass vertex shader reads
    /// the material) keep the material bind group in opaque shadow draws, through the extended
    /// material's forward as well.
    #[test]
    fn only_wind_twins_keep_the_material_in_depth_only_draws() {
        use bevy::pbr::{ExtendedMaterial, Material, StandardMaterial};
        let calm = LayersExt::new(LayersParams::default());
        let windy = LayersExt::new(LayersParams { flags: F_WIND, ..Default::default() });
        assert!(!calm.openhl_depth_only_reads_material());
        assert!(windy.openhl_depth_only_reads_material());
        let ext = |e: LayersExt| ExtendedMaterial { base: StandardMaterial::default(), extension: e };
        assert!(!ext(calm).openhl_depth_only_reads_material());
        assert!(ext(windy).openhl_depth_only_reads_material());
        assert!(!StandardMaterial::default().openhl_depth_only_reads_material());
    }

    fn lib_with(textures: &[&str]) -> Library {
        let mut lib = Library::index(&[]);
        lib.dirs.push(("hlmat0://".into(), std::path::PathBuf::from("does-not-exist")));
        for t in textures {
            lib.ktx.insert(t.to_lowercase(), (0, format!("{t}.ktx2")));
        }
        lib
    }

    fn mat(master: &str, textures: &[(&str, &str)], scalars: &[(&str, f32)], switches: &[(&str, bool)]) -> MatJson {
        let tex: serde_json::Map<String, serde_json::Value> = textures.iter().map(|(k, t)| (k.to_string(), serde_json::json!({"texture": format!("/Game/T/{t}.{t}")}))).collect();
        let sc: serde_json::Map<String, serde_json::Value> = scalars.iter().map(|(k, v)| (k.to_string(), serde_json::json!({"value": v}))).collect();
        let sw: serde_json::Map<String, serde_json::Value> = switches.iter().map(|(k, v)| (k.to_string(), serde_json::json!({"value": v}))).collect();
        let v = serde_json::json!({
            "path": "/Game/M/MI_Test.MI_Test",
            "chain": [{"name": "MI_Test"}, {"name": master, "referenced_textures": ["/Game/Cairn/T_Cairn_Moss_02_D", "/Game/Cairn/T_Cairn_Moss_N"]}],
            "textures": tex, "scalars": sc, "static_switches": sw, "vectors": {},
        });
        let mut m = MatJson::parse(&v).expect("parse");
        m.stem = "MI_Test".into();
        m
    }

    fn run(lib: &mut Library, m: &MatJson) -> (StandardMaterial, LayerSpecs, Assets<StandardMaterial>, Handle<StandardMaterial>) {
        let mut mats = Assets::<StandardMaterial>::default();
        let h = mats.add(StandardMaterial::default());
        let mut specs = LayerSpecs::default();
        let mut log = Log { mapped: vec![], used: Default::default() };
        let out = map(lib, &mut mats, &h, m, StandardMaterial::default(), &mut log, &mut specs);
        (out, specs, mats, h)
    }

    fn job_keys(lib: &Library, h: &Handle<StandardMaterial>) -> Vec<(Slot, String)> {
        lib.jobs
            .iter()
            .filter(|j| j.material.id() == h.id())
            .flat_map(|j| {
                let key = match &j.kind {
                    JobKind::Gpu { key, .. } => key.clone(),
                    JobKind::Bake { .. } => "bake".into(),
                };
                j.slots.iter().map(move |s| (*s, key.clone()))
            })
            .collect()
    }

    #[test]
    fn cobwebs_get_their_mode() {
        let mut lib = lib_with(&["T_Web_D", "T_Web_A"]);
        let mut m = mat("MM_Cobweb_Additive", &[("Diffuse", "T_Web_D"), ("Alpha_Mask", "T_Web_A")], &[("Opacity_Multiplier", 0.25), ("UseMeshUVScalar", 0.0)], &[]);
        m.blend = "BLEND_Translucent".into();
        let (_, specs, ..) = run(&mut lib, &m);
        let p = specs.by_name["MI_Test"].params;
        assert_eq!(p.mode, MODE_COBWEB);
        assert_eq!(p.v[0], Vec4::new(0.0, 0.0, 0.0, 1.0), "Diffuse Channel defaults to A");
        assert_eq!(p.v[2].w, 0.25);
        assert_eq!((p.v[3].x, p.v[3].z), (0.0, 0.0));
        // RC45b: the opacity is saturated in the shader by default (v7.x 0; OPENHL_COBWEB_OPACITY_SAT=0 sets 1).
        assert_eq!(p.v[7].x, 0.0);
        let mut mk = mat("MM_Cobweb_Masked", &[("Diffuse", "T_Web_D")], &[("Opacity_Dither_Falloff", 0.0)], &[("Use Packed Texture", true)]);
        mk.blend = "BLEND_Masked".into();
        let (out, specs, ..) = run(&mut lib, &mk);
        let p = specs.by_name["MI_Test"].params;
        assert_eq!((p.v[3].x, p.v[3].z, p.v[3].w, p.v[4].x), (1.0, 2.0, 1.0, 1.0));
        assert!(matches!(out.alpha_mode, AlphaMode::Mask(c) if (c - 1.0 / 3.0).abs() < 1e-6));
        // Review fix D1: packed masked cobwebs cut on D.A like the prepass; unpacked ones don't.
        assert!(!main_cutout_differs(&p));
        let mut unpacked = p;
        unpacked.v[3].w = 0.0;
        assert!(main_cutout_differs(&unpacked));
        let mut additive = p;
        additive.v[3].z = 0.0;
        additive.v[3].w = 0.0;
        assert!(!main_cutout_differs(&additive), "translucent cobwebs are not in the prepass");
        let mut prop = p;
        prop.mode = MODE_PROP;
        prop.v[0].z = 1.0;
        assert!(!main_cutout_differs(&prop), "MaskOnDiffuse 1 = D.A");
        prop.v[0].z = 0.0;
        assert!(main_cutout_differs(&prop));
    }

    #[test]
    fn object_distance_blend_moss_gets_its_mode() {
        let mut lib = lib_with(&["T_Obj_D", "T_Obj_N", "T_Obj_MRO", "T_Ground_D", "T_Ground_MRO", "T_OverlandMoss_D", "T_PerlinNoise"]);
        let m = mat(
            "MM_ObjectDistanceBlend_Moss",
            &[("Object Diffuse", "T_Obj_D"), ("Object Normal", "T_Obj_N"), ("Object MRO/SRO", "T_Obj_MRO"), ("Ground Diffuse", "T_Ground_D"), ("Ground MRO/SRO", "T_Ground_MRO")],
            &[("Tiling", 2.0), ("Noise Blend Distance", 0.5), ("WorldLandMask", 3.0)],
            &[("Object Mask Use as SRO", true)],
        );
        let (_, specs, ..) = run(&mut lib, &m);
        let p = specs.by_name["MI_Test"].params;
        assert_eq!(p.mode, MODE_ODB_MOSS);
        assert_eq!(p.v[5], Vec4::new(2.0, 0.5, 1.0, 1.0), "paint intersection + edge noise on by default");
        assert_eq!((p.v[6].x, p.v[6].y, p.v[6].z), (64.0, 0.0, 1.0));
        assert_eq!(p.v[0].z, 3.0);
    }

    #[test]
    fn basic_mro_without_adjusters_stays_plain() {
        let mut lib = lib_with(&["T_D", "T_N", "T_MRO"]);
        let m = mat("MM_BasicMRO", &[("Diffuse Map", "T_D"), ("Normal Map", "T_N"), ("MRO Map", "T_MRO")], &[], &[]);
        let (_, specs, ..) = run(&mut lib, &m);
        assert!(specs.by_name.is_empty());
    }

    #[test]
    fn basic_mro_adjusters_use_the_shader() {
        let mut lib = lib_with(&["T_D", "T_N", "T_MRO"]);
        let m = mat("MM_BasicMRO", &[("Diffuse Map", "T_D"), ("Normal Map", "T_N"), ("MRO Map", "T_MRO")], &[("Roughness Adjuster", -0.2), ("UV scale", 2.0)], &[]);
        let (out, specs, _, h) = run(&mut lib, &m);
        let p = specs.by_name["MI_Test"].params;
        assert_eq!(p.mode, MODE_BASIC);
        assert!(p.flags & F_MASK_METAL != 0);
        assert!((p.v[0].x + 0.2).abs() < 1e-6 && (p.v[1].z - 2.0).abs() < 1e-6);
        // The raw mask in the metallic-roughness slot, uv_transform = UV scale, neutral factors.
        let jobs = job_keys(&lib, &h);
        assert!(jobs.contains(&(Slot::MetalRough, "t_mro".into())));
        assert!(jobs.contains(&(Slot::Base, "t_d".into())));
        assert!(!jobs.iter().any(|(s, _)| *s == Slot::Occlusion));
        assert!((out.uv_transform.matrix2.x_axis.x - 2.0).abs() < 1e-6);
        assert_eq!(out.metallic, 1.0);
    }

    #[test]
    fn three_layers_fill_companions() {
        let tex = ["T_A_D", "T_A_N", "T_A_SROH", "T_B_D", "T_B_N", "T_B_SRO", "T_M_D", "T_M_N", "T_M_MRO"];
        let mut lib = lib_with(&tex);
        let m = mat(
            "MM_3LayersBlend",
            &[("Diffuse A", "T_A_D"), ("Normal Map A", "T_A_N"), ("MROH/SROH Map A", "T_A_SROH"), ("Diffuse B", "T_B_D"), ("Normal Map B", "T_B_N"), ("MRO/SRO Map B", "T_B_SRO"), ("Moss Diffuse", "T_M_D"), ("Moss Normal Map", "T_M_N"), ("Moss MRO/SRO Map", "T_M_MRO")],
            &[("Opcity B", 0.9), ("UV scale C", 2.0)],
            &[("Use SROH for A", true)],
        );
        let (_, specs, ..) = run(&mut lib, &m);
        let spec = &specs.by_name["MI_Test"];
        assert_eq!(spec.params.mode, MODE_LAYERS3);
        assert!(spec.params.flags & F_A_SRO != 0);
        assert_eq!(spec.companions.len(), 2);
        // Slot 5 (moss mask) = companion 1, field 0 (Base).
        let c1 = spec.companions[1].id();
        assert!(lib.jobs.iter().any(|j| j.material.id() == c1 && j.slots == [Slot::Base] && matches!(&j.kind, JobKind::Gpu { key, .. } if key == "t_m_mro")));
        assert!((spec.tiling[3] - 2.0).abs() < 1e-6);
    }

    #[test]
    fn moss_master_defaults_come_from_the_master() {
        let mut lib = lib_with(&["T_D", "T_N", "T_SRO", "T_Cairn_Moss_02_D", "T_Cairn_Moss_N"]);
        let m = mat("M_P_DetailLayer_Moss_HRO", &[("Diffuse Map", "T_D"), ("Normal Map", "T_N"), ("SRO Map", "T_SRO")], &[("MossOpacity", 0.8), ("Moss Tiling", 4.0)], &[]);
        let (_, specs, ..) = run(&mut lib, &m);
        let spec = &specs.by_name["MI_Test"];
        assert_eq!(spec.params.mode, MODE_MOSS);
        // Moss diffuse (slot 2) from the master's default texture.
        let c0 = spec.companions[0].id();
        assert!(lib.jobs.iter().any(|j| j.material.id() == c0 && j.slots == [Slot::MetalRough] && matches!(&j.kind, JobKind::Gpu { key, .. } if key == "t_cairn_moss_02_d")));
        assert!((spec.params.v[8].x - 4.0).abs() < 1e-6);
    }

    #[test]
    fn world_aligned_detail_blend_maps_layers() {
        let mut lib = lib_with(&["T_A_D", "T_A_N", "T_A_SRO", "T_B_D", "T_B_N", "T_B_SRO", "T_Disp", "T_Base_N"]);
        let m = mat(
            "MM_WorldAligned_DetailBlend",
            &[("Diffuse", "T_A_D"), ("Normal Map", "T_A_N"), ("MRO/SRO", "T_A_SRO"), ("Diffuse B", "T_B_D"), ("Normal Map B", "T_B_N"), ("MRO/SRO B", "T_B_SRO"), ("Displacement", "T_Disp"), ("Base Normal", "T_Base_N")],
            &[("Texture SizeA", 256.0), ("Texture Size B", 64.0), ("Diffuse Brightness A", 2.0), ("Height Strength", 0.5)],
            &[("Enable Blend Layer", true), ("Use Height Vertex Color Blend", true), ("Use as SRO B", true), ("Use Brightness Adjusters for A", true)],
        );
        let (_, specs, ..) = run(&mut lib, &m);
        let spec = &specs.by_name["MI_Test"];
        assert_eq!(spec.params.mode, MODE_WA_BLEND);
        let f = spec.params.flags;
        assert!(f & F_WA_B != 0 && f & F_WA_VC != 0 && f & F_B_SRO != 0 && f & F_A_SRO == 0 && f & F_WA_BASE == 0);
        assert_eq!((spec.params.v[0].x, spec.params.v[0].y, spec.params.v[1].x), (256.0, 64.0, 2.0));
        assert!((spec.params.v[5].w - 0.5).abs() < 1e-6);
        assert!(reads_vertex_colors(Some(MODE_WA_BLEND)));
    }

    #[test]
    fn masked_sroa_puts_the_mask_in_the_base_slot() {
        let mut lib = lib_with(&["T_D", "T_N", "T_SROA"]);
        let m = mat("MM_BasicSROA", &[("Diffuse Map", "T_D"), ("Normal Map", "T_N"), ("SROA Map", "T_SROA")], &[("Opacity Multiplier", 0.7)], &[]);
        let mut m = m;
        m.blend = "BLEND_Masked".into();
        let (out, specs, _, h) = run(&mut lib, &m);
        let spec = &specs.by_name["MI_Test"];
        assert_eq!(spec.params.mode, MODE_MASKED);
        assert!(spec.params.flags & F_MASK_IN_BASE != 0);
        assert!(job_keys(&lib, &h).contains(&(Slot::Base, "t_sroa".into())));
        assert!((out.base_color.alpha() - 0.7).abs() < 1e-6);
    }

    #[test]
    fn transfig_maps_swatches_and_uv_scale() {
        let mut lib = lib_with(&["T_D", "T_N", "T_MROH", "T_SwatchColor_02_D"]);
        let m = mat(
            "MM_TransfigurationColorSwap_MROA",
            &[("Diffuse Map", "T_D"), ("Normal Map", "T_N"), ("MROA Map", "T_MROH"), ("Current Color Swatch", "T_SwatchColor_02_D")],
            &[("UV_Scale", 2.0), ("Colour_Is_Default", 0.0), ("Mask_Offset", -0.25)],
            &[("BlackAlpha", true)],
        );
        let (out, specs, _, h) = run(&mut lib, &m);
        let spec = &specs.by_name["MI_Test"];
        assert_eq!(spec.params.mode, MODE_TRANSFIG);
        assert_eq!((spec.params.v[2].y, spec.params.v[2].z, spec.params.v[3].z), (-0.25, 0.0, 1.0));
        assert!(job_keys(&lib, &h).contains(&(Slot::MetalRough, "t_mroh".into())));
        let c0 = spec.companions[0].id();
        assert!(lib.jobs.iter().any(|j| j.material.id() == c0 && j.slots == [Slot::Base] && matches!(&j.kind, JobKind::Gpu { key, .. } if key == "t_swatchcolor_02_d")));
        assert!((out.uv_transform.matrix2.x_axis.x - 2.0).abs() < 1e-6);
    }

    #[test]
    fn candle_keeps_one_emissive_job() {
        let mut lib = lib_with(&["T_D", "T_E"]);
        let m = mat("MM_Candles", &[("Diffuse Map", "T_D"), ("Emissive Map", "T_E")], &[("Emissive Intensity", 2.0), ("Fresnel Strength", 0.25)], &[]);
        let mut mats = Assets::<StandardMaterial>::default();
        let h = mats.add(StandardMaterial::default());
        let mut specs = LayerSpecs::default();
        let mut log = Log { mapped: vec![], used: Default::default() };
        let mut sm = StandardMaterial::default();
        plain_adjusters(&mut lib, &h, &m, &mut sm, &mut log);
        let out = map(&mut lib, &mut mats, &h, &m, sm, &mut log, &mut specs);
        let spec = &specs.by_name["MI_Test"];
        assert_eq!(spec.params.mode, MODE_CANDLE);
        assert!((spec.params.v[2].y - 0.25).abs() < 1e-6);
        let emissive = job_keys(&lib, &h).iter().filter(|(s, _)| *s == Slot::Emissive).count();
        assert_eq!(emissive, 1);
        assert!(out.emissive.red > 0.0);
    }

    #[test]
    fn layered_detail_blend_gates_adjusters_and_distortion() {
        let tex = ["T_A_D", "T_A_N", "T_A_MRO", "T_B_D", "T_B_N", "T_B_SRO", "T_DN", "T_Bot", "T_Top", "T_Map"];
        let mut lib = lib_with(&tex);
        let m = mat(
            "MM_LayeredDetailBlend",
            &[("Diffuse A", "T_A_D"), ("Normal Map A", "T_A_N"), ("MROH/SROH A", "T_A_MRO"), ("Diffuse B", "T_B_D"), ("Normal Map B", "T_B_N"), ("MROH/SROH B", "T_B_SRO"), ("Detail Normal A", "T_DN"), ("Distortion Bottom", "T_Bot"), ("Distortion Top", "T_Top"), ("Distortion Map", "T_Map")],
            &[("Diffuse Brightness A", 0.8), ("Diffuse Brightness B", 0.7), ("UV scale B", 3.0), ("Disorder Strength Top (S)", 0.3)],
            &[("Use Brightness Adjusters for B", true), ("Use SROH for B", true), ("Use Double Layer Distortion", true)],
        );
        let (_, specs, ..) = run(&mut lib, &m);
        let spec = &specs.by_name["MI_Test"];
        assert_eq!(spec.params.mode, MODE_LAYERED);
        // A's brightness is gated off (switch not overridden), B's on.
        assert_eq!((spec.params.v[2].x, spec.params.v[2].y), (1.0, 0.7));
        assert!(spec.params.flags & F_B_SRO != 0 && spec.params.flags & F_A_SRO == 0);
        assert!((spec.params.v[8].z - 0.3).abs() < 1e-6 && spec.params.v[10].w == 1.0);
        assert!((spec.tiling[2] - 3.0).abs() < 1e-6);
        assert!(reads_vertex_colors(Some(MODE_LAYERED)));
    }

    #[test]
    fn tag_object_bounds_runs_in_a_world() {
        use bevy::ecs::system::RunSystemOnce;
        let mut world = World::new();
        world.init_resource::<LayerSpecs>();
        world.init_resource::<Assets<LayersMaterial>>();
        world.resource_mut::<LayerSpecs>().bounds_users = true;
        world.run_system_once(tag_object_bounds).expect("system params valid");
    }

    #[test]
    fn foliage_master_normal_switches() {
        let mut lib = lib_with(&["T_D", "T_N", "T_M"]);
        let mut m = mat("MM_Foliage_Master", &[("Base color", "T_D"), ("Normal", "T_N"), ("MROA", "T_M")], &[("Far_Grass_Normal_Upward_Blend_Intensity", 0.85)], &[("PointNormalsUpOverDistance", true)]);
        m.shading = "MSM_TwoSidedFoliage".into();
        let (_, specs, ..) = run(&mut lib, &m);
        let p = specs.by_name["MI_Test"].params;
        assert_eq!(p.mode, MODE_FOLIAGE);
        assert!(p.flags & F_FOL_UP_NORMALS != 0 && p.flags & F_FOL_BACKFACE_FIX == 0);
        assert_eq!((p.v[10].x, p.v[10].z, p.v[10].w), (0.0, 3000.0, 0.5));
        assert!((p.v[10].y - 0.85).abs() < 1e-6);
        // The backface fix wins (it is the switch in front of MF_Grass_Upward_Normals).
        let mut m = mat("MM_Foliage_Master", &[("Base color", "T_D")], &[], &[("Use Backface Normal fix", true), ("PointNormalsUpOverDistance", true)]);
        m.shading = "MSM_TwoSidedFoliage".into();
        let (_, specs, ..) = run(&mut lib, &m);
        let f = specs.by_name["MI_Test"].params.flags;
        assert!(f & F_FOL_BACKFACE_FIX != 0 && f & F_FOL_UP_NORMALS == 0);
        // Never inside the LayersKey bits.
        assert_eq!((F_FOL_BACKFACE_FIX | F_FOL_UP_NORMALS) & (F_WIND | F_IMPOSTER), 0);
    }

    #[test]
    fn swap_canvases_runs_in_a_world() {
        use bevy::ecs::system::RunSystemOnce;
        let mut world = World::new();
        world.init_resource::<LayerSpecs>();
        world.run_system_once(swap_canvases).expect("system params valid");
    }

    #[test]
    fn painting_canvases_runs_in_a_world() {
        use bevy::ecs::system::RunSystemOnce;
        let mut world = World::new();
        world.init_resource::<LayerSpecs>();
        world.init_resource::<Assets<PaintingMaterial>>();
        world.init_resource::<Assets<StandardMaterial>>();
        world.insert_resource(Library::index(&[]));
        world.run_system_once(super::super::painting_canvases).expect("system params valid");
    }

    #[test]
    fn sync_materials_runs_in_a_world() {
        use bevy::ecs::system::RunSystemOnce;
        let mut world = World::new();
        world.init_resource::<LayerSpecs>();
        world.init_resource::<Assets<LayersMaterial>>();
        world.init_resource::<Assets<PaintingMaterial>>();
        world.init_resource::<Assets<StandardMaterial>>();
        world.init_resource::<Messages<AssetEvent<StandardMaterial>>>();
        world.run_system_once(sync_materials).expect("system params valid");
    }

    /// A painting twin follows its source's brush maps but keeps its own frame and UV.
    #[test]
    fn canvas_base_keeps_the_video_frame() {
        let poster: Handle<Image> = Handle::default();
        let src = StandardMaterial { normal_map_texture: Some(Handle::default()), base_color_texture: Some(poster), ..default() };
        let frame: Handle<Image> = uuid_handle!("0b6f1c8e-3a2d-4e5f-9a7b-1c2d3e4f5a6b");
        let cur = StandardMaterial { base_color_texture: Some(frame.clone()), uv_transform: bevy::math::Affine2::from_scale(Vec2::splat(0.25)), ..default() };
        let b = canvas_base(&src, &cur);
        assert_eq!(b.base_color_texture, Some(frame));
        assert_eq!(b.uv_transform, cur.uv_transform);
        assert!(b.normal_map_texture.is_some());
    }

    #[test]
    fn prune_twins_runs_in_a_world() {
        use bevy::ecs::system::RunSystemOnce;
        let mut world = World::new();
        world.init_resource::<LayerSpecs>();
        world.init_resource::<Time<Real>>();
        world.insert_resource(Library::index(&[]));
        world.run_system_once(prune_twins).expect("system params valid");
    }

    #[test]
    fn glb_style_vertex_colours_convert() {
        use bevy::mesh::VertexAttributeValues as V;
        let v = crate::hlmaterial::hl_vertex_colors(V::Float32x4(vec![[1.0, 0.5, 0.0, 0.25]])).expect("converted");
        assert!(matches!(v, V::Unorm8x4(c) if c == vec![[255u8, 128, 0, 64]]));
    }
}
