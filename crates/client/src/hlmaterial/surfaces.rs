//! HL material families a plain `StandardMaterial` can't express (docs/design/visuals.md "HL material families"):
//! mesh decals (`M_P_Decal_*`: atlas cells, HL's opacity curves, DBuffer stain multiply),
//! stained glass (`MM_Glass_Textured_OpaqueCubeMap`: self-lit by its own texture), windows
//! with a fake interior / fake exterior behind them (`MM_Window_Opaque`,
//! `MM_Glass_Emiss_Int_Cube`: a parallax-offset picture on UV1), UE Single Layer Water
//! meshes (rivers, ponds, fountains, puddles) and waterfalls.
//!
//! hlmaterial builds the `StandardMaterial` as usual (every texture, HL's own *and* the
//! extra ones these families need, goes into one of its slots, so the texture streamer
//! handles them like any other) and records a [`SurfaceSpec`] for the material name. This
//! module then swaps each entity drawing that material onto a [`SurfaceMaterial`] twin
//! (the same `StandardMaterial` + [`SurfaceExt`]): `surfaces.wgsl` reads the slots with
//! HL's math. Specs marked `hidden` (HL helper geometry that is never visible at rest, e.g.
//! the `BP_MagicBarrier` force field or the boats' water occluders) get `Visibility::Hidden`
//! in `hlmaterial::apply_materials` instead.
//!
//! Like `objects::wind`, every twin keeps one hidden proxy entity drawing the source
//! `StandardMaterial` at its nearest instance, because `texstream` ranks textures by the
//! `StandardMaterial`s on screen.
//!
//! `OPENHL_SURFACES=0` keeps every entity on its plain `StandardMaterial` (A/B).

use std::collections::HashMap;

use bevy::{
    asset::uuid_handle,
    gltf::GltfMaterialName,
    mesh::MeshVertexBufferLayoutRef,
    pbr::{ExtendedMaterial, MaterialExtension, MaterialExtensionKey, MaterialExtensionPipeline},
    prelude::*,
    render::render_resource::{AsBindGroup, CompareFunction, Face, RenderPipelineDescriptor, ShaderType, SpecializedMeshPipelineError},
    shader::ShaderRef,
};

pub type SurfaceMaterial = ExtendedMaterial<StandardMaterial, SurfaceExt>;

const SHADER: Handle<Shader> = uuid_handle!("5f2b8c41-9e3d-4a7b-b16c-0d4e7a93f258");

/// Mesh decal (`M_P_Decal_*`). Slots: base = colour (+ alpha), emissive = second mask
/// (opacity / grunge texture), normal / metallic-roughness as usual.
pub const MODE_DECAL: u32 = 1;
/// `MM_Glass_Textured_OpaqueCubeMap`: opaque glass lit through by its own texture.
pub const MODE_GLASS: u32 = 2;
/// `MM_Window_Opaque`: glass over a parallax interior picture (emissive slot, UV1) that
/// glows at night (interior emissive picture in the occlusion slot).
pub const MODE_WINDOW: u32 = 3;
/// `MM_Glass_Emiss_Int_Cube`: glass over a parallax "fake exterior" picture (emissive slot,
/// UV1) lit by the scene's light.
pub const MODE_FAKE_EXT: u32 = 4;
/// Single Layer Water meshes. Emissive slot = detail normal map, occlusion slot = foam noise.
pub const MODE_WATER: u32 = 5;
/// Waterfall sheets (`MM_waterfall*`). Emissive slot = foam texture.
pub const MODE_WATERFALL: u32 = 6;
/// The Great Hall's enchanted ceiling (`VFX_BP_GH_MagicalCeiling_Stars_Constant`): its four
/// unlit dome masters from the kit graphs, one of `F_SKY_*` (layout: surfaces.wgsl mode 7).
pub const MODE_SKYDOME: u32 = 7;

/// DECAL: HL's `M_P_Decal_Stain` (`DBM_Stain`): multiplies the surface under it.
pub const F_STAIN: u32 = 1;
/// DECAL: opacity × CheapContrast(RadialGradient) (`M_P_Decal_Stain`, `M_P_Decal_Moss`).
pub const F_RADIAL: u32 = 2;
/// DECAL: opacity × SphereMask^softness (`M_P_Decal_Diffuse_Opacity`).
pub const F_SPHERE: u32 = 4;
/// DECAL: Moss grunge lerp with the packed mask in the emissive slot.
pub const F_GRUNGE: u32 = 8;
/// DECAL: invert the grunge channel.
pub const F_GRUNGE_INVERT: u32 = 16;
/// DECAL: opacity from the emissive-slot texture (`Opacity` / `OpacityMap`) instead of the base.
pub const F_OPACITY_TEX: u32 = 32;
/// DECAL: base colour is a greyscale channel of the base texture (`Diffuse/SRO`).
pub const F_GREY_BASE: u32 = 64;
/// DECAL: base colour is the constant colour only (stains).
pub const F_CONST_COLOR: u32 = 128;
/// WATER / WATERFALL / WINDOW: the emissive slot holds a texture.
pub const F_TEX_A: u32 = 256;
/// WATER: the occlusion slot holds a texture.
pub const F_TEX_B: u32 = 512;
/// WATER: river (flow along the mesh's U tangent, foam on rapids).
pub const F_RIVER: u32 = 1024;
/// WATER debug views (`OPENHL_SURFACE_DEBUG=normal|path|spec|light`): shading normal / water column / specular only /
/// the white-Lambert light the body is lit by; `nofoam` = river foam off.
pub const F_DEBUG_N: u32 = 2048;
pub const F_DEBUG_PATH: u32 = 4096;
pub const F_DEBUG_L: u32 = 8192;
pub const F_DEBUG_NOFOAM: u32 = 16384;
/// DECAL: a deferred decal (`DecalComponent`) drawn as its projector box (`ProjectedDecal`,
/// `crate::decals`): back faces, no depth test; the shader projects onto the depth prepass.
pub const F_PROJECTED: u32 = 32768;
/// DECAL: HL `MM_P_Decal_Wetness_drips` (DBM_Stain): the surface multiplied by v0 (as a
/// luminance) plus the wet sheen (a black dielectric at the wet roughness), premultiplied.
pub const F_WET: u32 = 65536;
/// DECAL (DBM_Stain with a wet layer: `MM_P_Decal_Wetness_drips`, `MM_Sanc_Decal_Atlas`): UE's
/// stain decal multiplies the GBuffer base colour *and* replaces roughness / specular / normal, so
/// the surface turns darker in the decal's own hue and glossy. Forward: the twin multiplies the
/// colour (per channel); a child projector draws the wet layer's specular additively
/// ([`F_SHEEN_PASS`], `AlphaMode::Add`), after it in the transparent sort.
/// Water (MM_RiverDefault static switches): `Blend River To Lake`.
pub const F_LAKE: u32 = 1 << 17;
/// `Use texture for time offset` (the foam phase offset texture).
pub const F_FOAM_OFFSET: u32 = 1 << 18;
/// `Brightenfoam` (foam opacity × Brighten Foam toward grazing views).
pub const F_BRIGHTEN_FOAM: u32 = 1 << 19;
/// `Foam scattering and absorption controls`.
pub const F_FOAM_CTRL: u32 = 1 << 20;
/// WATER: the mirror term goes through Bevy's reflection probes (HL's box captures) again, the
/// pre-rc87 path (`OPENHL_SURFACE_WATER_PROBES=1`, [`water_probes`]). Default: the sky's, as the lakes'.
pub const F_WATER_PROBES: u32 = 1 << 21;

/// `OPENHL_SURFACE_WATER_PROBES=1`: [`F_WATER_PROBES`] on every water surface (read once).
pub fn water_probes() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_SURFACE_WATER_PROBES").is_ok_and(|v| v.trim() == "1"))
}
pub const F_SHEEN: u32 = 1 << 26;
/// DECAL: this draw is the [`F_SHEEN`] decal's additive wet-specular pass.
pub const F_SHEEN_PASS: u32 = 1 << 27;
/// SKYDOME: `VFX_GH_MM_SkyDome_Day` (masked, the daylight sky).
pub const F_SKY_DAY: u32 = 1 << 28;
/// SKYDOME: `VFX_MM_GH_SkyDome_StarsMask` (masked, the night sky with parallax stars + moon glow).
pub const F_SKY_STARS: u32 = 1 << 29;
/// SKYDOME: `VFX_MM_GH_SkyDome_Clouds` / `_CloudsDay` (translucent cloud layer).
pub const F_SKY_CLOUDS: u32 = 1 << 30;
/// SKYDOME clouds: `_CloudsDay`'s far cloud layer (bump-offset, mip-biased, under the near one).
pub const F_SKY_FAR: u32 = 1 << 31;

/// `OPENHL_SURFACE_DEBUG` flags for the water modes.
pub fn debug_flags() -> u32 {
    match std::env::var("OPENHL_SURFACE_DEBUG").as_deref() {
        Ok("normal") => F_DEBUG_N,
        Ok("path") => F_DEBUG_PATH,
        Ok("spec") => F_DEBUG_N | F_DEBUG_PATH,
        Ok("light") => F_DEBUG_L,
        Ok("nofoam") => F_DEBUG_NOFOAM,
        _ => 0,
    }
}

/// The per-material uniform. `v` meaning per mode: see `surfaces.wgsl`.
#[derive(Clone, Copy, Debug, ShaderType)]
pub struct SurfaceParams {
    pub mode: u32,
    pub flags: u32,
    /// HL `MP_EnvironmentalGlobals.Night` (0 day .. 1 night), updated from the day/night cycle.
    pub night: f32,
    /// `light_units::EXPOSURE_GAIN`: HL emissive values (UE units) → ours.
    pub gain: f32,
    pub v: [Vec4; 10],
}

impl Default for SurfaceParams {
    fn default() -> Self {
        SurfaceParams { mode: 0, flags: 0, night: 0.0, gain: crate::world::light_units::EXPOSURE_GAIN, v: [Vec4::ZERO; 10] }
    }
}

/// Bindless (docs/design/render-performance.md): with a uniform per material every surface
/// material was its own bind group and multi-draw batch set in every pass and view; now they
/// sit in the StandardMaterial slabs. Non-bindless platforms get the uniform at binding 50.
#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
#[data(50, SurfaceParams, binding_array(101))]
#[bind_group_data(SurfaceKey)]
#[bindless(index_table(range(50..51), binding(100)))]
pub struct SurfaceExt {
    pub p: SurfaceParams,
}

impl From<&SurfaceExt> for SurfaceParams {
    fn from(e: &SurfaceExt) -> Self {
        e.p
    }
}

/// Pipeline key: projected decals need their own depth / culling state.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct SurfaceKey {
    projected: bool,
    /// HL river water ([`is_river`]): writes depth like UE's Single Layer Water.
    river: bool,
}

impl From<&SurfaceExt> for SurfaceKey {
    fn from(e: &SurfaceExt) -> Self {
        let projected = e.p.flags & F_PROJECTED != 0;
        SurfaceKey { projected, river: !projected && is_river(&e.p) }
    }
}

/// HL's river surfaces (`MM_RiverDefault` family: [`MODE_WATER`] + [`F_RIVER`]) that get the
/// Single Layer Water depth write below.
///
/// **OFF by default (Codex review: request changes):** the +2 sort bias is not a tier (decals can
/// draw after the river), the constant raster bias also moves the depth test (water through banks
/// and rocks), and zero-coverage shore pixels write depth. Research only: `OPENHL_RIVER_DEPTH_WRITE=1`.
/// A rework: categorical decal < water < translucent ordering, a river mask / stencil suppressing
/// lake pixels instead of a bias, coverage discard at the shore.
pub fn is_river(p: &SurfaceParams) -> bool {
    river_depth_write() && p.mode == MODE_WATER && p.flags & F_RIVER != 0
}

fn river_depth_write() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("OPENHL_RIVER_DEPTH_WRITE").is_ok_and(|v| v == "1"))
}

/// Sort bias of river water: right after the projected decals (whose stains lie on the river bed),
/// before every other translucent. With the depth write below, only the front water surface
/// shows and translucents behind it are hidden, as with UE's Single Layer Water. render-56: where
/// the river runs into a lake (both at the lake's level) the two blended over each other (a
/// darker, doubled band with a hard seam); HL's river takes the lake's look there itself
/// (VertexColor A "Blend River To Lake", water()).
const RIVER_SORT_BIAS: f32 = DECAL_SORT_BIAS + 2.0;

/// The river's written depth is pulled this many depth-bias units towards the camera so a lake
/// surface at the same height fails the depth test (D32F: ~2^-23 of the distance per unit, so
/// 16,000 ≈ 0.2 %: 4 cm at 20 m, 20 cm at 100 m).
const RIVER_DEPTH_BIAS: i32 = 16_000;

impl MaterialExtension for SurfaceExt {
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Handle(SHADER)
    }

    fn specialize(_: &MaterialExtensionPipeline, descriptor: &mut RenderPipelineDescriptor, layout: &MeshVertexBufferLayoutRef, key: MaterialExtensionKey<Self>) -> Result<(), SpecializedMeshPipelineError> {
        // HL's vertex colours (kept only on meshes whose materials read them, the dome's) at
        // Bevy's colour location in the main pass, as layers.rs does; surfaces.wgsl reads them
        // through `hl_vc` and never lets the StandardMaterial code tint by them.
        let prepass = descriptor.vertex.shader_defs.iter().any(|d| matches!(d, bevy::shader::ShaderDefVal::Bool(n, true) if n == "PREPASS_PIPELINE"));
        if !prepass && layout.0.contains(super::layers::ATTRIBUTE_HL_VC) && !layout.0.contains(Mesh::ATTRIBUTE_COLOR) {
            let vc = layout.0.get_layout(&[super::layers::ATTRIBUTE_HL_VC.at_shader_location(5)])?;
            if let Some(b) = descriptor.vertex.buffers.first_mut() {
                b.attributes.extend(vc.attributes);
                descriptor.vertex.shader_defs.push("VERTEX_COLORS".into());
                if let Some(f) = descriptor.fragment.as_mut() {
                    f.shader_defs.push("VERTEX_COLORS".into());
                }
            }
        }
        if key.bind_group_data.river
            && !prepass
            && let Some(ds) = descriptor.depth_stencil.as_mut()
        {
            // UE Single Layer Water writes depth. Replaces the StandardMaterial's depth-bias state
            // (its `depth_bias` is the sort bias [`RIVER_SORT_BIAS`] here, not a raster bias).
            ds.depth_write_enabled = Some(true);
            ds.bias.constant = RIVER_DEPTH_BIAS;
            ds.bias.slope_scale = 0.0;
            ds.bias.clamp = 0.0;
        }
        if key.bind_group_data.projected {
            // The projector box: its back faces (the camera may be inside it), never depth-tested
            // against the scene (the shader rebuilds the visible surface from the depth prepass).
            descriptor.primitive.cull_mode = Some(Face::Front);
            if let Some(ds) = descriptor.depth_stencil.as_mut() {
                ds.depth_compare = Some(CompareFunction::Always);
                ds.depth_write_enabled = Some(false);
            }
        }
        Ok(())
    }
}

/// The twin's `StandardMaterial`: a projector box must never reach the opaque / depth passes
/// (its faces would write depth), so a projected decal is always blended (stains keep Multiply).
fn projected_base(src: &StandardMaterial, projected: bool) -> StandardMaterial {
    twin_base(src, projected, false)
}

/// The twin's `StandardMaterial` (see [`projected_base`]); river water sorts at [`RIVER_SORT_BIAS`].
fn twin_base(src: &StandardMaterial, projected: bool, river: bool) -> StandardMaterial {
    let mut b = src.clone();
    if river && !projected {
        b.depth_bias = RIVER_SORT_BIAS;
    }
    if projected && !matches!(b.alpha_mode, AlphaMode::Blend | AlphaMode::Multiply | AlphaMode::Premultiplied) {
        b.alpha_mode = AlphaMode::Blend;
    }
    if projected {
        // UE's deferred (DBuffer) decals apply to the opaque GBuffer before any translucency, so
        // they never darken water or glass in front of their surface. Our boxes are sorted with
        // the translucents (by view depth + `depth_bias`, ascending = far first): this bias puts
        // every projected decal before every translucent. render-51/52: a stain decal box nearer
        // than the river surface multiplied the water itself (dark stepped patches). The boxes
        // test depth Always and write none, so the pipeline's depth-bias state has no effect.
        b.depth_bias = DECAL_SORT_BIAS;
    }
    b
}

/// Sort bias of projected decals: below any view depth, so they draw before all translucents.
const DECAL_SORT_BIAS: f32 = -1.0e6;

/// The twin of a sheen decal's additive wet-specular pass (see [`F_SHEEN`]).
fn sheen_base(src: &StandardMaterial) -> StandardMaterial {
    let mut b = projected_base(src, true);
    b.alpha_mode = AlphaMode::Add;
    // Sorted after the multiply pass of the same box (the same centre), still before translucents.
    b.depth_bias = DECAL_SORT_BIAS + 1.0;
    b
}

/// The additive wet-specular child of a sheen decal's projector box.
#[derive(Component)]
pub struct DecalSheen;

/// A deferred decal's projector box (`crate::decals`): drawn through the projected twin of its
/// material (`F_PROJECTED`).
#[derive(Component)]
pub struct ProjectedDecal;

/// What hlmaterial decided for one material name.
#[derive(Clone, Debug, Default)]
pub struct SurfaceSpec {
    /// Never drawn (HL helper geometry hidden at rest).
    pub hidden: bool,
    /// Drawn through [`SurfaceMaterial`] with these parameters.
    pub params: Option<SurfaceParams>,
}

/// Specs by material name (hlmaterial fills it while building materials) and the twins.
#[derive(Resource, Default)]
pub struct SurfaceSpecs {
    pub by_name: HashMap<String, SurfaceSpec>,
    twins: HashMap<TwinKey, Twin>,
    pub swapped: usize,
    night: f32,
}

impl SurfaceSpecs {
    pub fn hidden(&self, name: &str) -> bool {
        self.by_name.get(name).is_some_and(|s| s.hidden)
    }

    /// Whether the material's shader reads HL's vertex colours (`layers::ATTRIBUTE_HL_VC`): the
    /// dome masters' VertexColor masks, and HL's river meshes (MM_RiverDefault reads VertexColor
    /// RG = low-frequency flow, B = bank distance, A = river → lake blend / dither; the
    /// Houdini-built `SM_River_*_Surface` LODs all carry them), and MM_waterfall_Whitewater's foam
    /// erosion (VC.g + VC.b) and edge opacity (VC.a).
    pub fn reads_vertex_colors(&self, name: &str) -> bool {
        self.by_name.get(name).and_then(|s| s.params).is_some_and(|p| p.mode == MODE_SKYDOME || (p.mode == MODE_WATER && p.flags & F_RIVER != 0) || (p.mode == MODE_WATERFALL && p.v[4].x > 0.5))
    }
}

/// A twin per source material and projection (`ProjectedDecal`).
type TwinKey = (AssetId<StandardMaterial>, bool);

struct Twin {
    source: Handle<StandardMaterial>,
    surface: Handle<SurfaceMaterial>,
    /// A projected [`F_SHEEN`] decal's additive pass (drawn by a [`DecalSheen`] child).
    sheen: Option<Handle<SurfaceMaterial>>,
    /// Hidden entity keeping the source material "on screen" for texture streaming.
    proxy: Option<Entity>,
    /// River water ([`is_river`]): its base keeps [`RIVER_SORT_BIAS`] through `sync_materials`.
    river: bool,
}

/// Marks the texture-streaming proxies this module spawns.
#[derive(Component)]
struct SurfaceProxy;

/// rc88: `surfaces.wgsl` lights every family at one call site, so a pipeline variant compiles in a
/// fraction of the rc87 module's 15-22 s on a cold driver cache (which held the owner's rc87 loading
/// screen at its 180 s cap and lifted it on an undrawn world). `OPENHL_SURFACE_ONE_LIGHT=0` = the
/// rc87 module (`surfaces_legacy.wgsl`, a lighting call per family).
pub fn one_light() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_SURFACE_ONE_LIGHT").is_ok_and(|v| v.trim() == "0" || v.eq_ignore_ascii_case("off")))
}

pub(super) fn build(app: &mut App) {
    let shader = if one_light() {
        Shader::from_wgsl(include_str!("surfaces.wgsl"), "openhl/hlmaterial/surfaces.wgsl")
    } else {
        info!("hlmaterial: surface shader = the rc87 module (OPENHL_SURFACE_ONE_LIGHT=0)");
        Shader::from_wgsl(include_str!("surfaces_legacy.wgsl"), "openhl/hlmaterial/surfaces_legacy.wgsl")
    };
    if let Err(e) = app.world_mut().resource_mut::<Assets<Shader>>().insert(&SHADER, shader) {
        error!("hlmaterial: could not register the surface shader: {e}");
    }
    app.add_plugins(MaterialPlugin::<SurfaceMaterial>::default())
        .init_resource::<SurfaceSpecs>()
        .add_systems(Update, (swap_materials, sync_materials, update_night, update_proxies).chain().after(super::apply_materials));
}

fn enabled() -> bool {
    !std::env::var("OPENHL_SURFACES").is_ok_and(|v| v == "0")
}

type NewStd<'a> = (Entity, &'a GltfMaterialName, &'a MeshMaterial3d<StandardMaterial>, Has<ProjectedDecal>, Option<&'a Mesh3d>);
type NewStdFilter = (Added<MeshMaterial3d<StandardMaterial>>, Without<SurfaceProxy>);
type ProxyQuery<'a> = (&'a mut Transform, &'a mut Mesh3d);
type ProxyFilter = (With<SurfaceProxy>, Without<MeshMaterial3d<SurfaceMaterial>>);

/// Every entity whose `StandardMaterial` has a surface spec gets the twin.
///
/// Deferred-decal projector boxes (`ProjectedDecal`) are only ever drawn through the projected
/// twin. render-26..30's "white boxes and flat white ground" in Lower Hogsfield were decal
/// boxes that missed it: their material had no decal surface spec (or its `StandardMaterial`
/// wasn't loaded at `Added` time, which never fired again), so the unit cube was drawn as an
/// ordinary mesh, as 2.5 m white boxes and 5 m flat "wetness" slabs. Now an unswapped box is
/// retried every frame until its material has loaded, and one that can't be projected loses
/// its `Mesh3d` (it is never drawn; decals.rs still owns its lifetime).
fn swap_materials(
    mut commands: Commands,
    mut specs: ResMut<SurfaceSpecs>,
    std_mats: Res<Assets<StandardMaterial>>,
    mut surf_mats: ResMut<Assets<SurfaceMaterial>>,
    q: Query<NewStd, NewStdFilter>,
    unswapped_decals: Query<NewStd, (With<ProjectedDecal>, With<Mesh3d>, Without<SurfaceProxy>)>,
    mut on: Local<Option<bool>>,
    mut warned: Local<bevy::platform::collections::HashSet<String>>,
) {
    let enabled = *on.get_or_insert_with(enabled);
    let night = specs.night;
    let specs = &mut *specs;
    for (e, name, mat, projected, mesh) in q.iter().chain(unswapped_decals.iter().filter(|(e, ..)| !q.contains(*e))) {
        let Some(src) = std_mats.get(&mat.0) else { continue };
        let spec = if enabled { specs.by_name.get(&name.0).and_then(|s| s.params) } else { None };
        let Some(mut params) = spec.filter(|p| !projected || p.mode == MODE_DECAL) else {
            if projected {
                if warned.insert(name.0.clone()) {
                    warn!("decals: {} has no projected decal surface; its projector box is not drawn", name.0);
                }
                commands.entity(e).try_remove::<Mesh3d>();
            }
            continue;
        };
        params.night = night;
        if projected {
            params.flags |= F_PROJECTED;
            // `OPENHL_DECAL_DEBUG=1`: projected decals drawn magenta (the water debug bit, unused by decals).
            if std::env::var("OPENHL_DECAL_DEBUG").is_ok_and(|v| v == "1") {
                params.flags |= F_DEBUG_N;
            }
        }
        let sheen = projected && params.mode == MODE_DECAL && params.flags & F_SHEEN != 0;
        let twin = specs.twins.entry((mat.0.id(), projected)).or_insert_with(|| Twin {
            source: mat.0.clone(),
            surface: surf_mats.add(SurfaceMaterial { base: twin_base(src, projected, is_river(&params)), extension: SurfaceExt { p: params } }),
            sheen: sheen.then(|| surf_mats.add(SurfaceMaterial { base: sheen_base(src), extension: SurfaceExt { p: SurfaceParams { flags: params.flags | F_SHEEN_PASS, ..params } } })),
            proxy: None,
            river: !projected && is_river(&params),
        });
        let h = twin.surface.clone();
        let sheen_twin = twin.sheen.clone();
        commands.entity(e).try_remove::<MeshMaterial3d<StandardMaterial>>().try_insert(MeshMaterial3d(h));
        if let (Some(sh), Some(mesh)) = (sheen_twin, mesh) {
            // Despawned with its box (decals.rs streams the boxes). Applied as a command that
            // re-checks the box exists: it may have streamed out this frame.
            let child = (Name::new("decal sheen"), Mesh3d(mesh.0.clone()), MeshMaterial3d(sh), Transform::IDENTITY, bevy::light::NotShadowCaster, DecalSheen);
            commands.queue(move |world: &mut World| {
                if let Ok(mut parent) = world.get_entity_mut(e) {
                    parent.with_child(child);
                }
            });
        }
        // Decals, water and waterfalls cast no shadow in HL (translucent / Single Layer Water);
        // casting them into the cascades self-shadows the surface in moire patterns.
        // The Great Hall dome (unlit sky and clouds) neither.
        if matches!(params.mode, MODE_DECAL | MODE_WATER | MODE_WATERFALL | MODE_SKYDOME) {
            commands.entity(e).try_insert(bevy::light::NotShadowCaster);
        }
        specs.swapped += 1;
    }
}

/// hlmaterial / texstream fill the `StandardMaterial` in later (textures stream in): copy
/// every change into the twin.
fn sync_materials(mut events: MessageReader<AssetEvent<StandardMaterial>>, specs: Res<SurfaceSpecs>, std_mats: Res<Assets<StandardMaterial>>, mut surf_mats: ResMut<Assets<SurfaceMaterial>>) {
    for ev in events.read() {
        let AssetEvent::Modified { id } = ev else { continue };
        for projected in [false, true] {
            let Some(t) = specs.twins.get(&(*id, projected)) else { continue };
            let Some(src) = std_mats.get(*id) else { continue };
            if let Some(mut s) = surf_mats.get_mut(&t.surface) {
                s.base = twin_base(src, projected, t.river);
            }
            if let Some(mut s) = t.sheen.as_ref().and_then(|h| surf_mats.get_mut(h)) {
                s.base = sheen_base(src);
            }
        }
    }
}

/// HL's `Night` / `DayNightLerp` for the window materials (only when it moved noticeably).
fn update_night(dn: Option<Res<crate::daynight::DayNight>>, mut specs: ResMut<SurfaceSpecs>, mut surf_mats: ResMut<Assets<SurfaceMaterial>>) {
    let night = dn.map_or(0.0, |d| (1.0 - d.dayness).clamp(0.0, 1.0));
    if (night - specs.night).abs() < 0.02 {
        return;
    }
    specs.night = night;
    for t in specs.twins.values() {
        if let Some(mut m) = surf_mats.get_mut(&t.surface)
            && matches!(m.extension.p.mode, MODE_GLASS | MODE_WINDOW | MODE_FAKE_EXT)
        {
            m.extension.p.night = night;
        }
    }
}

/// A time-sliced pass over the twin-drawn entities.
#[derive(Default)]
struct ProxyPass {
    entities: Vec<Entity>,
    cursor: usize,
    cam: Vec3,
    best: HashMap<TwinKey, (f32, Handle<Mesh>, Transform)>,
    next: f32,
}

const PROXY_PASS_PER_FRAME: usize = 4000;

/// Keeps one hidden entity per twin at its nearest instance (a pass every ~2 s,
/// time-sliced), so `texstream` still streams those textures at the right mip.
fn update_proxies(
    mut commands: Commands,
    time: Res<Time>,
    mut pass: Local<ProxyPass>,
    mut specs: ResMut<SurfaceSpecs>,
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
    all: Query<Entity, With<MeshMaterial3d<SurfaceMaterial>>>,
    drawn: Query<(&MeshMaterial3d<SurfaceMaterial>, &Mesh3d, &GlobalTransform)>,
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
        pass.next = time.elapsed_secs() + 2.0;
    }
    let by_surface: HashMap<AssetId<SurfaceMaterial>, TwinKey> = specs.twins.iter().map(|(k, t)| (t.surface.id(), *k)).collect();
    let end = (pass.cursor + PROXY_PASS_PER_FRAME).min(pass.entities.len());
    let cam = pass.cam;
    for i in pass.cursor..end {
        let Ok((m, mesh, gt)) = drawn.get(pass.entities[i]) else { continue };
        let Some(src) = by_surface.get(&m.0.id()) else { continue };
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
        match t.proxy.and_then(|p| proxies.get_mut(p).ok()) {
            Some((mut ptf, mut pm)) => {
                *ptf = tf;
                if pm.0 != mesh {
                    pm.0 = mesh;
                }
            }
            None => {
                let p = commands.spawn((Name::new("surface texture proxy"), Mesh3d(mesh), MeshMaterial3d(t.source.clone()), tf, Visibility::Hidden, SurfaceProxy)).id();
                // Stands in for the drawn surfaces: on screen for the streamer (texture sharpness 2026-10-12).
                #[cfg(not(target_arch = "wasm32"))]
                commands.entity(p).insert(crate::texstream::DemandProxy);
                t.proxy = Some(p);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// HL Single Layer Water coefficients (shared with the lake module)
// ---------------------------------------------------------------------------

/// UE Single Layer Water coefficients per metre from HL's two parameter styles, as HL's own
/// graphs compute them (Creator Kit: `MM_DefaultSimpleWater`, `MM_RiverDefault`,
/// `MF_LakeAbsorptionData`, `MF_LakeScatteringData`; SLW coefficients are per centimetre):
/// - `Absorption` (rgb = absorption distance in cm, a = divisor): `1 / rgb / a` per cm;
/// - `Scattering` (rgb colour, a = amount): `rgb * a / 1000` per cm.
pub fn slw_from_distance(absorption: [f32; 4], scattering: [f32; 4]) -> (Vec3, Vec3) {
    let a = Vec3::new(absorption[0], absorption[1], absorption[2]).max(Vec3::splat(1e-3)) * absorption[3].max(1e-3);
    (Vec3::splat(100.0) / a, Vec3::new(scattering[0], scattering[1], scattering[2]) * scattering[3] * 0.1)
}

/// Two parameters as the f16 bits of one f32: WGSL `unpack2x16float(bitcast<u32>(x))` = (a, b).
/// Finite halves never form a NaN f32 pattern, so the bits survive the uniform upload.
pub fn halves(a: f32, b: f32) -> f32 {
    use crate::render::rainocc::wetness::f16_bits;
    f32::from_bits(f16_bits(a) as u32 | (f16_bits(b) as u32) << 16)
}

/// `MM_CavDungeon_OptimisedWater_01`'s style: `Absorption Coefficients` rgb·a / 100 and
/// `Scattering Coefficients` rgb·a / 1000 (per cm).
pub fn slw_from_coefficients(absorption: [f32; 4], scattering: [f32; 4]) -> (Vec3, Vec3) {
    (Vec3::new(absorption[0], absorption[1], absorption[2]) * absorption[3], Vec3::new(scattering[0], scattering[1], scattering[2]) * scattering[3] * 0.1)
}

#[cfg(test)]
mod shader_tests {
    //! `surfaces.wgsl` composed with Bevy's modules and naga-validated (the layers harness).
    use super::super::layers::shader_tests::{UINTS, check, composer, defs};

    #[test]
    fn surfaces_wgsl_composes() {
        let mut c = composer();
        // rc88: the shipped module and the `OPENHL_SURFACE_ONE_LIGHT=0` one.
        for (src, name) in [(include_str!("surfaces.wgsl"), "surfaces.wgsl"), (include_str!("surfaces_legacy.wgsl"), "surfaces_legacy.wgsl")] {
            let common = ["VERTEX_POSITIONS", "VERTEX_NORMALS", "VERTEX_UVS", "VERTEX_UVS_A", "VERTEX_OUTPUT_INSTANCE_INDEX", "DEPTH_PREPASS", "TONEMAP_IN_SHADER"];
            let mut a: Vec<&str> = common.to_vec();
            a.extend(["BINDLESS", "VERTEX_TANGENTS", "VERTEX_UVS_B", "STANDARD_MATERIAL_NORMAL_MAP", "ENVIRONMENT_MAP", "VERTEX_COLORS"]);
            check(&mut c, src, name, defs(&a, UINTS));
            let mut b: Vec<&str> = common.to_vec();
            b.push("BINDLESS");
            check(&mut c, src, name, defs(&b, UINTS));
            let mut n: Vec<&str> = common.to_vec();
            n.extend(["VERTEX_TANGENTS", "VERTEX_UVS_B", "STANDARD_MATERIAL_NORMAL_MAP"]);
            check(&mut c, src, name, defs(&n, UINTS));
        }
    }

    /// rc88: the driver inlines Bevy's lighting and material input at every call site (the rc87
    /// module's ~15 lighting copies took 15-22 s per pipeline to create). The shipped module keeps
    /// one call site of each.
    #[test]
    fn surfaces_wgsl_has_one_lighting_call_site() {
        let src = include_str!("surfaces.wgsl");
        let code: String = src.lines().map(|l| l.split("//").next().unwrap_or("")).collect::<Vec<_>>().join("\n");
        assert_eq!(code.matches("apply_pbr_lighting(").count(), 1, "one apply_pbr_lighting call site");
        assert_eq!(code.matches("pbr_input_from_standard_material(").count(), 1, "one material input call site");
    }
}

#[cfg(test)]
mod decal_order_tests {
    use super::*;

    #[test]
    fn projected_decals_sort_before_translucents() {
        let src = StandardMaterial { alpha_mode: AlphaMode::Multiply, ..default() };
        let (decal, sheen) = (projected_base(&src, true), sheen_base(&src));
        // Transparent3d sorts ascending by view depth + bias (values grow towards the camera):
        // a decal 1 m away still draws before water 10 km away.
        assert!(-1.0 + decal.depth_bias < -10_000.0);
        assert!(sheen.depth_bias > decal.depth_bias && -1.0 + sheen.depth_bias < -10_000.0);
        assert_eq!(projected_base(&src, false).depth_bias, 0.0, "non-projected twins keep their order");
    }

    /// v11 (render-56 river mouth): river water sorts after the decals and before every other
    /// translucent; only rivers, and never their projected twins.
    #[test]
    fn river_water_sorts_after_decals_before_translucents() {
        let src = StandardMaterial { alpha_mode: AlphaMode::Premultiplied, ..default() };
        let river = twin_base(&src, false, true);
        assert!(river.depth_bias > sheen_base(&src).depth_bias && -1.0 + river.depth_bias < -10_000.0);
        assert_eq!(twin_base(&src, false, false).depth_bias, 0.0);
        assert_eq!(twin_base(&src, true, true).depth_bias, DECAL_SORT_BIAS);
        let p = SurfaceParams { mode: MODE_WATER, flags: F_RIVER, ..default() };
        // Off by default (Codex review); only checked when opted in.
        assert_eq!(is_river(&p), river_depth_write());
        assert_eq!(SurfaceKey::from(&SurfaceExt { p }).river, river_depth_write());
        let lake_like = SurfaceParams { mode: MODE_WATER, ..default() };
        assert!(!is_river(&lake_like));
        let projected = SurfaceParams { mode: MODE_WATER, flags: F_RIVER | F_PROJECTED, ..default() };
        assert!(!SurfaceKey::from(&SurfaceExt { p: projected }).river);
    }
}

#[cfg(test)]
mod decal_swap_tests {
    use super::*;

    /// Startup-conflict rule, plus render-30's white boxes: a decal projector box whose material
    /// has no decal surface spec loses its mesh instead of being drawn as a cube.
    #[test]
    fn unprojectable_decal_box_is_not_drawn() {
        let mut world = World::new();
        world.init_resource::<SurfaceSpecs>();
        world.init_resource::<Assets<StandardMaterial>>();
        world.init_resource::<Assets<SurfaceMaterial>>();
        let mat = world.resource_mut::<Assets<StandardMaterial>>().add(StandardMaterial::default());
        let decal = world
            .spawn((Mesh3d::default(), MeshMaterial3d(mat), bevy::gltf::GltfMaterialName("MI_Not_A_Decal".into()), ProjectedDecal))
            .id();
        let sys = world.register_system(swap_materials);
        world.run_system(sys).expect("swap_materials params valid");
        assert!(world.get::<Mesh3d>(decal).is_none(), "unprojectable decal box must not be drawn");
    }

    /// A wet stain decal (F_SHEEN) is drawn twice: its box multiplies the colour through the
    /// projected twin, a DecalSheen child adds the wet specular through an AlphaMode::Add twin.
    #[test]
    fn sheen_decal_gets_an_additive_child() {
        let mut world = World::new();
        world.init_resource::<SurfaceSpecs>();
        world.init_resource::<Assets<StandardMaterial>>();
        world.init_resource::<Assets<SurfaceMaterial>>();
        let p = SurfaceParams { mode: MODE_DECAL, flags: F_WET | F_SHEEN, ..default() };
        world.resource_mut::<SurfaceSpecs>().by_name.insert("MI_Wet".into(), SurfaceSpec { hidden: false, params: Some(p) });
        let mat = world.resource_mut::<Assets<StandardMaterial>>().add(StandardMaterial { alpha_mode: AlphaMode::Multiply, ..default() });
        let decal = world.spawn((Mesh3d::default(), MeshMaterial3d(mat), bevy::gltf::GltfMaterialName("MI_Wet".into()), ProjectedDecal)).id();
        let sys = world.register_system(swap_materials);
        world.run_system(sys).expect("swap_materials params valid");
        assert!(world.get::<MeshMaterial3d<SurfaceMaterial>>(decal).is_some(), "the box draws the multiply twin");
        let kids: Vec<Entity> = world.get::<Children>(decal).map(|c| c.iter().collect()).unwrap_or_default();
        assert_eq!(kids.len(), 1, "one sheen child");
        let k = kids[0];
        assert!(world.get::<DecalSheen>(k).is_some());
        let h = world.get::<MeshMaterial3d<SurfaceMaterial>>(k).expect("sheen twin").0.clone();
        let mats = world.resource::<Assets<SurfaceMaterial>>();
        let m = mats.get(&h).expect("sheen material");
        assert_eq!(m.base.alpha_mode, AlphaMode::Add);
        assert!(m.extension.p.flags & F_SHEEN_PASS != 0);
    }
}
