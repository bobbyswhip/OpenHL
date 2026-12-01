//! Terrain splat material: `StandardMaterial` extended with HL's paint layers
//! (see `terrain.wgsl` for the texture layout).

use bevy::{
    asset::uuid_handle,
    mesh::MeshVertexBufferLayoutRef,
    pbr::{ExtendedMaterial, MaterialExtension, MaterialExtensionKey, MaterialExtensionPipeline},
    prelude::*,
    render::render_resource::{AsBindGroup, RenderPipelineDescriptor, ShaderType, SpecializedMeshPipelineError},
    shader::ShaderRef,
};

/// Allocations one component can blend (the shader's `MAX_ALLOCS`).
pub const MAX_ALLOCS: usize = 24;
/// "No texture" layer index (the shader's `NO_TEX`).
pub const NO_TEX: u32 = 0xffff;

pub type TerrainMaterial = ExtendedMaterial<StandardMaterial, TerrainExt>;

const SHADER: Handle<Shader> = uuid_handle!("6f0d7c1e-7b43-4c55-9a1e-3c1f7a0e5b21");
/// `terrain_vs.wgsl`: the geomorphing vertex stage (main and prepass).
const VS_SHADER: Handle<Shader> = uuid_handle!("2d6a0f4b-91c3-4e7a-b5d8-7c0e3a9f1b64");

/// LOD geomorphing (`terrain_vs.wgsl`, RC24 "terrain flicker" in flight); `OPENHL_TERRAIN_MORPH=0`
/// = Bevy's stock vertex stage (whole-mesh LOD pops, old behaviour).
pub fn morph_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_TERRAIN_MORPH").map_or(true, |v| v != "0"))
}

#[derive(Clone, Copy, Debug, ShaderType)]
pub struct TerrainParams {
    pub count: u32,
    pub verts: f32,
    pub debug: u32,
    pub lod: u32,
    /// x = HL's `Global_Tiling_Ratio_Blend_Distance` (m), y = its power (the near → `Tile Low`
    /// blend of layers without their own fade), zw unused.
    pub global: Vec4,
    /// x = diffuse array layer, y = normal array layer ([`NO_TEX`] = none), z = palette index
    /// (low 16 bits; the high 16 = a blend pair's mask array layer, [`F_BLEND_A`]),
    /// w = mask array layer (SRO/MRO(H): G roughness, B AO, A height; [`NO_TEX`] = none).
    pub layer: [UVec4; MAX_ALLOCS],
    /// x / y / z = the far ("Low") diffuse / normal / mask array layers, w = `F_*` bits.
    pub layer2: [UVec4; MAX_ALLOCS],
    /// x = tile per metre, y = normal intensity, z = roughness (constant, or the mask's multiplier
    /// with [`F_SHADED`]), w = `HeightStrength`.
    pub params: [Vec4; MAX_ALLOCS],
    /// x = `Tile Low`, y = its normal intensity, z = `Tile Lowest`, w = its normal intensity.
    pub params2: [Vec4; MAX_ALLOCS],
    /// x = the mid fade (m: alpha = (d / x)², 0 = the global blend), y = the far fade (m).
    pub fades: [Vec4; MAX_ALLOCS],
    /// rgb = tint multiplier.
    pub tint: [Vec4; MAX_ALLOCS],
}

// [`TerrainParams::layer2`] w bits (terrain.wgsl's `LF_*`).
/// HL shading from terrain_shading.json (mask texture, tiers, height blend).
pub const F_SHADED: u32 = 1;
/// `LB_HeightBlend` in the master's layer blend.
pub const F_HEIGHT_BLEND: u32 = 2;
/// A `Tile Low` tier (same textures).
pub const F_MID: u32 = 4;
/// A `Tile Lowest` tier (the "Low" textures).
pub const F_FAR: u32 = 8;
/// Not part of the master's attribute blend (foliage / wetness paint layers): no surface.
pub const F_IGNORED: u32 = 16;
/// The `Tile Low` tier samples the far ("Low") diffuse / normal.
pub const F_MID_LOW: u32 = 32;
/// Masks at UV0 (1 per metre) instead of the tiers' tiling.
pub const F_MASK_UV0: u32 = 64;
/// HL's painted `Wetness` layer (with [`F_IGNORED`]): `MF_OL_LandscapeWetness` puddles.
pub const F_WETNESS: u32 = 128;
/// RC32 blend functions (`MF_OL_MossLeavesBlend_A`, the Forbidden Forest floor): this allocation
/// is the first function of a blend pair, weight × (1 − mask). The mask's array layer (in
/// `masks`) is packed into `layer.z`'s high 16 bits (the palette index keeps the low 16), its
/// tiling per metre in `fades.z`, its CheapContrast in `fades.w` and its offset in `tint.w`.
pub const F_BLEND_A: u32 = 256;
/// The pair's second function on a copy of the same weight channel: weight × mask.
pub const F_BLEND_B: u32 = 512;
/// A kit dirt function's High/Epic colour grade (`data::dirt_adjust`): `lerp(Desaturation(c,
/// fades.z) × tint.rgb, c, MF_Dirt_Foliage_Mask(c))` instead of `c × tint.rgb`.
pub const F_DIRT_ADJUST: u32 = 1024;

impl Default for TerrainParams {
    fn default() -> Self {
        TerrainParams {
            count: 0,
            verts: 127.0,
            debug: 0,
            lod: 1,
            global: Vec4::new(61.44, 5.0, 0.0, 0.0),
            layer: [UVec4::new(NO_TEX, NO_TEX, 0, NO_TEX); MAX_ALLOCS],
            layer2: [UVec4::new(NO_TEX, NO_TEX, NO_TEX, 0); MAX_ALLOCS],
            params: [Vec4::new(0.25, 1.0, 0.85, 0.0); MAX_ALLOCS],
            params2: [Vec4::ZERO; MAX_ALLOCS],
            fades: [Vec4::ZERO; MAX_ALLOCS],
            tint: [Vec4::ONE; MAX_ALLOCS],
        }
    }
}

#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
pub struct TerrainExt {
    #[uniform(100)]
    pub params: TerrainParams,
    #[texture(101, dimension = "2d_array")]
    #[sampler(102)]
    pub weights: Handle<Image>,
    #[texture(103, dimension = "2d_array")]
    #[sampler(104)]
    pub diffuse: Handle<Image>,
    #[texture(105, dimension = "2d_array")]
    pub normals: Handle<Image>,
    /// Packed layer masks (BC3 linear; sampled with the layer sampler).
    #[texture(108, dimension = "2d_array")]
    pub masks: Handle<Image>,
    /// The world's landscape max-height texture for the far sun shadow
    /// ([`super::heightshadow::HEIGHT_TEXTURE`]; toroidal, `heightshadow::CELL_M` texels).
    #[texture(106)]
    #[sampler(107)]
    pub heights: Handle<Image>,
    /// HL's path ribbons painted top-down ([`super::paths::PATHS`]; toroidal, `paths::CELL_M`
    /// texels; rgb = albedo, a = coverage), composited over the layers within `paths::FADE_M`.
    #[texture(109)]
    #[sampler(110)]
    pub paths: Handle<Image>,
}

impl MaterialExtension for TerrainExt {
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Handle(SHADER)
    }
    fn vertex_shader() -> ShaderRef {
        if morph_enabled() { ShaderRef::Handle(VS_SHADER) } else { ShaderRef::Default }
    }
    fn prepass_vertex_shader() -> ShaderRef {
        if morph_enabled() { ShaderRef::Handle(VS_SHADER) } else { ShaderRef::Default }
    }
    fn specialize(_: &MaterialExtensionPipeline, descriptor: &mut RenderPipelineDescriptor, layout: &MeshVertexBufferLayoutRef, _: MaterialExtensionKey<Self>) -> Result<(), SpecializedMeshPipelineError> {
        // The morph targets live in the same interleaved buffer: add them to whatever the base
        // pipeline (main, prepass, shadow) already reads. Meshes without them (none today) keep
        // the stock stage's inputs and fail here loudly rather than draw garbage.
        if morph_enabled() {
            let m = layout.0.get_layout(&[
                super::data::ATTRIBUTE_MORPH.at_shader_location(super::data::MORPH_LOCATION),
                super::data::ATTRIBUTE_MORPH_NORMAL.at_shader_location(super::data::MORPH_NORMAL_LOCATION),
            ])?;
            if let Some(b) = descriptor.vertex.buffers.first_mut() {
                b.attributes.extend(m.attributes);
            }
        }
        Ok(())
    }
}

pub(super) fn build(app: &mut App) {
    let shader = Shader::from_wgsl(include_str!("terrain.wgsl"), "openhl/terrain/terrain.wgsl");
    if let Err(e) = app.world_mut().resource_mut::<Assets<Shader>>().insert(&SHADER, shader) {
        error!("terrain: could not register the shader: {e}");
    }
    let vs = Shader::from_wgsl(include_str!("terrain_vs.wgsl"), "openhl/terrain/terrain_vs.wgsl");
    if let Err(e) = app.world_mut().resource_mut::<Assets<Shader>>().insert(&VS_SHADER, vs) {
        error!("terrain: could not register the vertex shader: {e}");
    }
    app.add_plugins(MaterialPlugin::<TerrainMaterial>::default());
}

/// The debug-view colour of palette layer `i` (the shader's `hash_color(i + 1)`), as sRGB bytes.
pub fn debug_color(i: u32) -> [u8; 3] {
    let i = i + 1;
    let h = i.wrapping_mul(2654435761) ^ i.wrapping_mul(40503);
    [(h & 255) as u8, ((h >> 8) & 255) as u8, ((h >> 16) & 255) as u8]
}

/// The base material under the splat: the extension overrides colour, roughness and normal.
pub fn base() -> StandardMaterial {
    StandardMaterial { base_color: Color::WHITE, perceptual_roughness: 0.9, reflectance: 0.35, ..default() }
}
