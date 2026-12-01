//! Rendering of fog volumes.

use core::array;

use bevy_asset::{load_embedded_asset, AssetId, AssetServer, Handle};
use bevy_camera::Camera3d;
use bevy_color::ColorToComponents as _;
use bevy_derive::{Deref, DerefMut};
use bevy_ecs::{
    component::Component,
    entity::Entity,
    query::With,
    resource::Resource,
    system::{Commands, Local, Query, Res, ResMut},
};
use bevy_image::Image;
use bevy_light::{FogVolume, VolumetricFog, VolumetricLight};
use bevy_math::{vec4, Affine3A, Mat4, UVec4, Vec3, Vec3A, Vec4};
use bevy_mesh::{Mesh, MeshVertexBufferLayoutRef};
use bevy_render::{
    diagnostic::RecordDiagnostics as _,
    mesh::{allocator::MeshAllocator, RenderMesh, RenderMeshBufferInfo},
    render_asset::RenderAssets,
    render_resource::{
        binding_types::{
            sampler, texture_3d, texture_depth_2d, texture_depth_2d_multisampled, uniform_buffer,
        },
        BindGroupLayoutDescriptor, BindGroupLayoutEntries, BindingResource, BlendComponent,
        BlendFactor, BlendOperation, BlendState, CachedRenderPipelineId, ColorTargetState,
        ColorWrites, DynamicBindGroupEntries, DynamicUniformBuffer, Face, FragmentState, LoadOp,
        Operations, PipelineCache, PrimitiveState, RenderPassColorAttachment, RenderPassDescriptor,
        RenderPipelineDescriptor, SamplerBindingType, ShaderStages, ShaderType,
        SpecializedRenderPipeline, SpecializedRenderPipelines, StoreOp, TextureFormat,
        TextureSampleType, TextureUsages, VertexState,
    },
    renderer::{RenderContext, RenderDevice, RenderQueue, ViewQuery},
    sync_world::RenderEntity,
    texture::GpuImage,
    view::{ExtractedView, Msaa, ViewDepthTexture, ViewTarget},
    Extract,
};
use bevy_shader::Shader;
use bevy_transform::components::GlobalTransform;
use bevy_utils::prelude::default;
use bitflags::bitflags;

use crate::{MeshPipelineViewLayoutKey, MeshPipelineViewLayouts, MeshViewBindGroup, ViewKeyCache};

use super::FogAssets;

/// OpenHL patch (RC32): the fog samples the lights' textures (spot gobos, point cubemaps, the
/// sun's cloud-shade cookie) like the surfaces do. The fog's own group moves to 2 and the view's
/// binding-array group (light textures = clustered decal bindings 5..7) takes group 1.
/// `OPENHL_VOLFOG_LIGHT_TEXTURES=0` (or `off`) = stock (fog at group 1, no light textures).
pub fn openhl_light_textures() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| {
        let on = !std::env::var("OPENHL_VOLFOG_LIGHT_TEXTURES").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off"));
        bevy_log::info!("volumetric fog: light textures in the fog {} (OPENHL_VOLFOG_LIGHT_TEXTURES)", if on { "on" } else { "off" });
        on
    })
}

/// OpenHL patch (scenecost 2026-10-31): `OPENHL_VOLFOG_FAST` (default on) compiles the fog with
/// `OPENHL_FOG_FAST`: one raymarch per volume instead of one per volumetric directional light plus
/// one for the local lights (the step's density, noise / HL ground-fog graph and extinction were
/// evaluated in each), and the listed local lights culled per pixel by a ray / range-sphere test
/// (a light the ray never enters adds 0 at every step). Same terms; only the summation order
/// differs. On by default since the vendor review (2026-10-31, `vendor-review-fog.md` in the scratch notes);
/// `0` / `off` = the stock march.
pub fn openhl_volfog_fast() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| {
        let on = !std::env::var("OPENHL_VOLFOG_FAST").is_ok_and(|v| v.trim() == "0" || v.trim().eq_ignore_ascii_case("off"));
        bevy_log::info!("volumetric fog: single merged march with per-pixel light culling {} (OPENHL_VOLFOG_FAST)", if on { "on" } else { "off" });
        on
    })
}

/// OpenHL patch (scenecost 2026-10-31): `OPENHL_VOLFOG_HALF` (default on) raymarches the fog volumes at half
/// resolution into an Rgba16Float target (in-scatter, background transmittance) and composites it onto
/// the view with a depth-aware upsample (`openhl_fog_composite.wgsl`). Views with MSAA keep the stock
/// full-resolution pass. On by default since the vendor review (2026-10-31); `0` / `off` = stock.
pub fn openhl_volfog_half() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| {
        let on = !std::env::var("OPENHL_VOLFOG_HALF").is_ok_and(|v| v.trim() == "0" || v.trim().eq_ignore_ascii_case("off"));
        bevy_log::info!("volumetric fog: half-resolution march with depth-aware upsample {} (OPENHL_VOLFOG_HALF)", if on { "on" } else { "off" });
        on
    })
}

/// OpenHL patch (scenecost): `OPENHL_VOLFOG_AB=<s>` (s >= 5) alternates every `s` seconds between the
/// configured fog (`OPENHL_VOLFOG_FAST` / `OPENHL_VOLFOG_HALF`) and a baseline, so one session measures
/// both under the same load (`volumetric fog: ab: ...` in the log at every flip). The baseline is stock
/// unless `OPENHL_VOLFOG_AB_BASE` names what stays on in it: `fast` or `half`.
fn openhl_volfog_ab() -> Option<(f32, (bool, bool))> {
    static V: std::sync::OnceLock<Option<(f32, (bool, bool))>> = std::sync::OnceLock::new();
    *V.get_or_init(|| {
        let s = std::env::var("OPENHL_VOLFOG_AB").ok()?.trim().parse::<f32>().ok().filter(|s| *s >= 5.0)?;
        let base = match std::env::var("OPENHL_VOLFOG_AB_BASE").unwrap_or_default().trim() {
            "fast" => (true, false),
            "half" => (false, true),
            _ => (false, false),
        };
        Some((s, base))
    })
}

/// (merged march, half resolution) for this frame: the configured switches, or the A/B baseline in
/// the A/B's off phases.
pub fn openhl_volfog_mode() -> (bool, bool) {
    let conf = (openhl_volfog_fast(), openhl_volfog_half());
    let Some((period, base)) = openhl_volfog_ab() else { return conf };
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    static LAST: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(2);
    let off = (START.get_or_init(std::time::Instant::now).elapsed().as_secs_f32() / period) as u64 % 2 == 1;
    let mode = if off { base } else { conf };
    if LAST.swap(off as u8, core::sync::atomic::Ordering::Relaxed) != off as u8 {
        bevy_log::info!("volumetric fog: ab: {} (fast {}, half {})", if off { "baseline" } else { "configured" }, mode.0, mode.1);
    }
    mode
}

/// OpenHL patch (scenecost): this view's half-resolution fog target (`OPENHL_VOLFOG_HALF`).
#[derive(Component)]
pub struct OpenhlFogHalfTexture(pub bevy_render::texture::CachedTexture);

/// OpenHL patch (scenecost): the half-resolution composite (`openhl_fog_composite.wgsl`).
#[derive(Resource)]
pub struct OpenhlFogCompositePipeline {
    layout: BindGroupLayoutDescriptor,
    fullscreen_shader: bevy_core_pipeline::FullscreenShader,
    shader: Handle<Shader>,
}

impl SpecializedRenderPipeline for OpenhlFogCompositePipeline {
    type Key = TextureFormat;

    fn specialize(&self, format: Self::Key) -> RenderPipelineDescriptor {
        RenderPipelineDescriptor {
            label: Some("openhl volumetric fog composite".into()),
            layout: vec![self.layout.clone()],
            vertex: self.fullscreen_shader.to_vertex_state(),
            fragment: Some(FragmentState {
                shader: self.shader.clone(),
                targets: vec![Some(ColorTargetState {
                    format,
                    // view = fog.rgb + view × fog.a (the remaining transmittance); the view's alpha kept.
                    blend: Some(BlendState {
                        color: BlendComponent { src_factor: BlendFactor::One, dst_factor: BlendFactor::SrcAlpha, operation: BlendOperation::Add },
                        alpha: BlendComponent { src_factor: BlendFactor::Zero, dst_factor: BlendFactor::One, operation: BlendOperation::Add },
                    }),
                    write_mask: ColorWrites::ALL,
                })],
                ..default()
            }),
            ..default()
        }
    }
}

bitflags! {
    /// Flags that describe the bind group layout used to render volumetric fog.
    #[derive(Clone, Copy, PartialEq)]
    struct VolumetricFogBindGroupLayoutKey: u8 {
        /// The framebuffer is multisampled.
        const MULTISAMPLED = 0x1;
        /// The volumetric fog has a 3D voxel density texture.
        const DENSITY_TEXTURE = 0x2;
    }
}

/// The total number of bind group layouts.
///
/// This is the total number of combinations of all
/// [`VolumetricFogBindGroupLayoutKey`] flags.
const VOLUMETRIC_FOG_BIND_GROUP_LAYOUT_COUNT: usize =
    VolumetricFogBindGroupLayoutKey::all().bits() as usize + 1;

/// A matrix that converts from local 1×1×1 space to UVW 3D density texture
/// space.
static UVW_FROM_LOCAL: Mat4 = Mat4::from_cols(
    vec4(1.0, 0.0, 0.0, 0.0),
    vec4(0.0, 1.0, 0.0, 0.0),
    vec4(0.0, 0.0, 1.0, 0.0),
    vec4(0.5, 0.5, 0.5, 1.0),
);

/// The GPU pipeline for the volumetric fog postprocessing effect.
#[derive(Resource)]
pub struct VolumetricFogPipeline {
    /// A reference to the shared set of mesh pipeline view layouts.
    mesh_view_layouts: MeshPipelineViewLayouts,

    /// All bind group layouts.
    ///
    /// Since there aren't too many of these, we precompile them all.
    volumetric_view_bind_group_layouts:
        [BindGroupLayoutDescriptor; VOLUMETRIC_FOG_BIND_GROUP_LAYOUT_COUNT],

    // The shader asset handle.
    shader: Handle<Shader>,
}

/// The two render pipelines that we use for fog volumes: one for when a 3D
/// density texture is present and one for when it isn't.
#[derive(Component)]
pub struct ViewVolumetricFogPipelines {
    /// The render pipeline that we use when no density texture is present, and
    /// the density distribution is uniform.
    pub textureless: CachedRenderPipelineId,
    /// The render pipeline that we use when a density texture is present.
    pub textured: CachedRenderPipelineId,
    /// OpenHL patch: HL ground fog (`bevy_light::OpenhlGroundFog`; density texture layout).
    pub openhl_ground: CachedRenderPipelineId,
    /// OpenHL patch (scenecost): this frame's half-resolution variants (textureless, textured,
    /// ground) and the composite, when `openhl_volfog_mode` asks for half resolution.
    pub openhl_half: Option<([CachedRenderPipelineId; 3], CachedRenderPipelineId)>,
}

/// Identifies a single specialization of the volumetric fog shader.
#[derive(PartialEq, Eq, Hash, Clone)]
pub struct VolumetricFogPipelineKey {
    /// The layout of the view, which is needed for the raymarching.
    mesh_pipeline_view_key: MeshPipelineViewLayoutKey,

    /// The vertex buffer layout of the primitive.
    ///
    /// Both planes (used when the camera is inside the fog volume) and cubes
    /// (used when the camera is outside the fog volume) use identical vertex
    /// buffer layouts, so we only need one of them.
    vertex_buffer_layout: MeshVertexBufferLayoutRef,

    /// Texture format of the view target
    target_format: TextureFormat,

    /// The volumetric fog has a 3D voxel density texture.
    has_density_texture: bool,

    /// OpenHL patch: `OPENHL_GROUND_FOG` (implies the density texture layout).
    openhl_ground_fog: bool,

    /// OpenHL patch (scenecost): `OPENHL_FOG_FAST` (the merged march).
    openhl_fast: bool,

    /// OpenHL patch (scenecost): `OPENHL_FOG_HALF` (half-resolution target, transmittance blend).
    openhl_half: bool,
}

/// The same as [`VolumetricFog`] and [`FogVolume`], but formatted for
/// the GPU.
///
/// See the documentation of those structures for more information on these
/// fields.
#[derive(ShaderType)]
pub struct VolumetricFogUniform {
    clip_from_local: Mat4,

    /// The transform from world space to 3D density texture UVW space.
    uvw_from_world: Mat4,

    /// View-space plane equations of the far faces of the fog volume cuboid.
    ///
    /// The vector takes the form V = (N, -N⋅Q), where N is the normal of the
    /// plane and Q is any point in it, in view space. The equation of the plane
    /// for homogeneous point P = (Px, Py, Pz, Pw) is V⋅P = 0.
    far_planes: [Vec4; 6],

    fog_color: Vec3,
    light_tint: Vec3,
    ambient_color: Vec3,
    ambient_intensity: f32,
    step_count: u32,

    /// The radius of a sphere that bounds the fog volume in view space.
    bounding_radius: f32,

    absorption: f32,
    scattering: f32,
    density: f32,
    density_texture_offset: Vec3,
    scattering_asymmetry: f32,
    light_intensity: f32,
    jitter_strength: f32,

    // OpenHL patch: HL's fog source terms and near fade (`bevy_light::OpenhlFogVolumeTerms`).
    openhl_ambient: Vec3,
    openhl_near_start: f32,
    openhl_emissive: Vec3,
    openhl_near_full: f32,
    // OpenHL patch (forest-mood 2026-10-16): UE's froxel terms (`bevy_light::OpenhlFogVolumeTerms`):
    // x = depth distribution scale (0 = uniform steps), y = extinction share on the background,
    // z = sun lit outside its cascades (> 0), w = no light self-shadowing (> 0).
    openhl_march: Vec4,
    // HL directional in-scatter colour (xyz, Bevy units); w unused.
    openhl_dir_inscatter: Vec4,
    // HL density noise: (NoiseMinFactor, NoiseMaxFactor, NoiseTilingSize cm, on > 0).
    openhl_noise: Vec4,
    // Noise offset (UE cm, xyz) and StepMin (w).
    openhl_noise_offset: Vec4,
    // StepMax (x); yzw unused.
    openhl_noise_step: Vec4,

    // OpenHL patch (render lead v22): the volumetric local lights' indices (x of
    // `openhl_vol_count` = how many; u32::MAX = loop the cluster, stock). See
    // `crate::OPENHL_VOL_LIGHTS`.
    openhl_vol_count: UVec4,
    openhl_vol_lights: [UVec4; 4],

    // OpenHL patch: HL ground fog (`bevy_light::OpenhlGroundFog`), read by `OPENHL_GROUND_FOG` only.
    openhl_gf_local_from_world: Mat4,
    openhl_gf: [Vec4; 14],
}

/// Specifies the offset within the [`VolumetricFogUniformBuffer`] of the
/// [`VolumetricFogUniform`] for a specific view.
#[derive(Component, Deref, DerefMut)]
pub struct ViewVolumetricFog(Vec<ViewFogVolume>);

/// Information that the render world needs to maintain about each fog volume.
pub struct ViewFogVolume {
    /// The 3D voxel density texture for this volume, if present.
    density_texture: Option<AssetId<Image>>,
    /// The offset of this view's [`VolumetricFogUniform`] structure within the
    /// [`VolumetricFogUniformBuffer`].
    uniform_buffer_offset: u32,
    /// True if the camera is outside the fog volume; false if it's inside the
    /// fog volume.
    exterior: bool,
    /// OpenHL patch: drawn with the ground-fog pipeline.
    openhl_ground: bool,
}

/// The GPU buffer that stores the [`VolumetricFogUniform`] data.
#[derive(Resource, Default, Deref, DerefMut)]
pub struct VolumetricFogUniformBuffer(pub DynamicUniformBuffer<VolumetricFogUniform>);

pub fn init_volumetric_fog_pipeline(
    mut commands: Commands,
    mesh_view_layouts: Res<MeshPipelineViewLayouts>,
    asset_server: Res<AssetServer>,
    fullscreen_shader: Res<bevy_core_pipeline::FullscreenShader>,
) {
    // OpenHL patch (scenecost): the half-resolution composite (half fog, full-resolution depth).
    commands.insert_resource(OpenhlFogCompositePipeline {
        layout: BindGroupLayoutDescriptor::new(
            "openhl volumetric fog composite",
            &BindGroupLayoutEntries::sequential(
                ShaderStages::FRAGMENT,
                (
                    bevy_render::render_resource::binding_types::texture_2d(TextureSampleType::Float { filterable: false }),
                    texture_depth_2d(),
                ),
            ),
        ),
        fullscreen_shader: fullscreen_shader.clone(),
        shader: load_embedded_asset!(asset_server.as_ref(), "openhl_fog_composite.wgsl"),
    });

    // Create the bind group layout entries common to all bind group
    // layouts.
    let base_bind_group_layout_entries = &BindGroupLayoutEntries::single(
        ShaderStages::VERTEX_FRAGMENT,
        // `volumetric_fog`
        uniform_buffer::<VolumetricFogUniform>(true),
    );

    // For every combination of `VolumetricFogBindGroupLayoutKey` bits,
    // create a bind group layout.
    let bind_group_layouts = array::from_fn(|bits| {
        let flags = VolumetricFogBindGroupLayoutKey::from_bits_retain(bits as u8);

        let mut bind_group_layout_entries = base_bind_group_layout_entries.to_vec();

        // `depth_texture`
        bind_group_layout_entries.extend_from_slice(&BindGroupLayoutEntries::with_indices(
            ShaderStages::FRAGMENT,
            ((
                1,
                if flags.contains(VolumetricFogBindGroupLayoutKey::MULTISAMPLED) {
                    texture_depth_2d_multisampled()
                } else {
                    texture_depth_2d()
                },
            ),),
        ));

        // `density_texture` and `density_sampler`
        if flags.contains(VolumetricFogBindGroupLayoutKey::DENSITY_TEXTURE) {
            bind_group_layout_entries.extend_from_slice(&BindGroupLayoutEntries::with_indices(
                ShaderStages::FRAGMENT,
                (
                    (2, texture_3d(TextureSampleType::Float { filterable: true })),
                    (3, sampler(SamplerBindingType::Filtering)),
                ),
            ));
        }

        // Create the bind group layout.
        let description = flags.bind_group_layout_description();
        BindGroupLayoutDescriptor::new(description, &bind_group_layout_entries)
    });

    commands.insert_resource(VolumetricFogPipeline {
        mesh_view_layouts: mesh_view_layouts.clone(),
        volumetric_view_bind_group_layouts: bind_group_layouts,
        shader: load_embedded_asset!(asset_server.as_ref(), "volumetric_fog.wgsl"),
    });
}

/// Extracts [`VolumetricFog`], [`FogVolume`], and [`VolumetricLight`]s
/// from the main world to the render world.
pub fn extract_volumetric_fog(
    mut commands: Commands,
    view_targets: Extract<Query<(RenderEntity, &VolumetricFog)>>,
    fog_volumes: Extract<
        Query<(
            RenderEntity,
            &FogVolume,
            &GlobalTransform,
            Option<&bevy_light::OpenhlFogVolumeTerms>,
            Option<&bevy_light::OpenhlGroundFog>,
            Option<&bevy_camera::visibility::InheritedVisibility>,
        )>,
    >,
    volumetric_lights: Extract<Query<(RenderEntity, &VolumetricLight)>>,
) {
    if volumetric_lights.is_empty() {
        // TODO: needs better way to handle clean up in render world
        for (entity, ..) in view_targets.iter() {
            commands
                .entity(entity)
                .remove::<(VolumetricFog, ViewVolumetricFogPipelines, ViewVolumetricFog)>();
        }
        for (entity, ..) in fog_volumes.iter() {
            commands.entity(entity).remove::<FogVolume>();
        }
        return;
    }

    for (entity, volumetric_fog) in view_targets.iter() {
        commands
            .get_entity(entity)
            .expect("Volumetric fog entity wasn't synced.")
            .insert(*volumetric_fog);
    }

    for (entity, fog_volume, fog_transform, terms, ground, visibility) in fog_volumes.iter() {
        let mut e = commands.get_entity(entity).expect("Fog volume entity wasn't synced.");
        // OpenHL patch (intentional deviation from stock Bevy, which ignores visibility here and
        // raymarches every FogVolume): a hidden fog volume is not drawn.
        if visibility.is_some_and(|v| !v.get()) {
            e.remove::<FogVolume>();
            continue;
        }
        e.insert((*fog_volume).clone()).insert(*fog_transform);
        // OpenHL patch: HL fog terms and ground fog.
        match terms {
            Some(t) => e.insert(*t),
            None => e.remove::<bevy_light::OpenhlFogVolumeTerms>(),
        };
        match ground {
            Some(g) => e.insert(*g),
            None => e.remove::<bevy_light::OpenhlGroundFog>(),
        };
    }

    for (entity, volumetric_light) in volumetric_lights.iter() {
        commands
            .get_entity(entity)
            .expect("Volumetric light entity wasn't synced.")
            .insert(*volumetric_light);
    }
}

pub fn volumetric_fog(
    view: ViewQuery<(
        &ViewTarget,
        &ViewDepthTexture,
        &ViewVolumetricFogPipelines,
        &ViewVolumetricFog,
        &MeshViewBindGroup,
        &Msaa,
        Option<&OpenhlFogHalfTexture>,
    )>,
    pipeline_cache: Res<PipelineCache>,
    volumetric_lighting_pipeline: Res<VolumetricFogPipeline>,
    volumetric_lighting_pipeline_composite: Res<OpenhlFogCompositePipeline>,
    volumetric_lighting_uniform_buffers: Res<VolumetricFogUniformBuffer>,
    image_assets: Res<RenderAssets<GpuImage>>,
    mesh_allocator: Res<MeshAllocator>,
    fog_assets: Res<FogAssets>,
    render_meshes: Res<RenderAssets<RenderMesh>>,
    mut ctx: RenderContext,
) {
    let (
        view_target,
        view_depth_texture,
        view_volumetric_lighting_pipelines,
        view_fog_volumes,
        view_bind_group,
        msaa,
        openhl_half_texture,
    ) = view.into_inner();

    // Fetch the uniform buffer and binding.
    let (
        Some(textureless_pipeline),
        Some(textured_pipeline),
        Some(volumetric_lighting_uniform_buffer_binding),
    ) = (
        pipeline_cache.get_render_pipeline(view_volumetric_lighting_pipelines.textureless),
        pipeline_cache.get_render_pipeline(view_volumetric_lighting_pipelines.textured),
        volumetric_lighting_uniform_buffers.binding(),
    )
    else {
        openhl_diag::bump(openhl_diag::NO_BASE_PIPELINES);
        return;
    };
    openhl_diag::bump(openhl_diag::VIEWS);
    // OpenHL patch: may still be compiling; ground-fog volumes wait for it.
    let openhl_ground_pipeline =
        pipeline_cache.get_render_pipeline(view_volumetric_lighting_pipelines.openhl_ground);
    // OpenHL patch (scenecost): the half-resolution path when its target and every one of its
    // pipelines are ready (else this frame draws at full resolution, as stock).
    let openhl_half = match (openhl_half_texture, view_volumetric_lighting_pipelines.openhl_half) {
        (Some(t), Some((ids, composite))) => match (
            pipeline_cache.get_render_pipeline(ids[0]),
            pipeline_cache.get_render_pipeline(ids[1]),
            pipeline_cache.get_render_pipeline(ids[2]),
            pipeline_cache.get_render_pipeline(composite),
        ) {
            (Some(a), Some(b), g, Some(c)) => Some((t, a, b, g, c)),
            _ => None,
        },
        _ => None,
    };
    let (textureless_pipeline, textured_pipeline, openhl_ground_pipeline) = match openhl_half {
        Some((_, a, b, g, _)) => (a, b, g),
        None => (textureless_pipeline, textured_pipeline, openhl_ground_pipeline),
    };
    let mut openhl_half_cleared = false;

    // OpenHL patch (render lead v22): GPU time of the fog raymarch (render-106: the hall's
    // night step hid outside the timestamped passes).
    let openhl_diagnostics = ctx.diagnostic_recorder();
    let openhl_diagnostics = openhl_diagnostics.as_deref();
    let openhl_span = openhl_diagnostics.time_span(ctx.command_encoder(), "volumetric_fog");
    let command_encoder = ctx.command_encoder();
    command_encoder.push_debug_group("volumetric_lighting");

    for view_fog_volume in view_fog_volumes.iter() {
        // If the camera is outside the fog volume, pick the cube mesh;
        // otherwise, pick the plane mesh. In the latter case we'll be
        // effectively rendering a full-screen quad.
        let mesh_handle = if view_fog_volume.exterior {
            fog_assets.cube_mesh.clone()
        } else {
            fog_assets.plane_mesh.clone()
        };

        openhl_diag::bump(if view_fog_volume.openhl_ground { openhl_diag::GROUND } else { openhl_diag::OTHER });
        let Some(vertex_buffer_slice) = mesh_allocator.mesh_vertex_slice(&mesh_handle.id()) else {
            openhl_diag::bump(openhl_diag::NO_SLICE);
            continue;
        };

        let density_image = view_fog_volume
            .density_texture
            .and_then(|density_texture| image_assets.get(density_texture));

        // Pick the right pipeline, depending on whether a density texture
        // is present or not.
        let pipeline = if view_fog_volume.openhl_ground {
            // OpenHL patch: HL ground fog needs its noise volume and its own pipeline.
            match (openhl_ground_pipeline, density_image.is_some()) {
                (Some(p), true) => p,
                (None, _) => {
                    openhl_diag::bump(openhl_diag::GROUND_NO_PIPELINE);
                    continue;
                }
                (_, false) => {
                    openhl_diag::bump(openhl_diag::GROUND_NO_DENSITY);
                    continue;
                }
            }
        } else if density_image.is_some() {
            textured_pipeline
        } else {
            textureless_pipeline
        };

        // This should always succeed, but if the asset was unloaded don't
        // panic.
        let Some(render_mesh) = render_meshes.get(&mesh_handle) else {
            openhl_diag::bump(openhl_diag::NO_RENDER_MESH);
            return;
        };

        // Create the bind group for the view.
        //
        // TODO: Cache this.

        let mut bind_group_layout_key = VolumetricFogBindGroupLayoutKey::empty();
        bind_group_layout_key.set(
            VolumetricFogBindGroupLayoutKey::MULTISAMPLED,
            !matches!(*msaa, Msaa::Off),
        );

        // Create the bind group entries. The ones relating to the density
        // texture will only be filled in if that texture is present.
        let mut bind_group_entries = DynamicBindGroupEntries::sequential((
            volumetric_lighting_uniform_buffer_binding.clone(),
            BindingResource::TextureView(view_depth_texture.view()),
        ));
        if let Some(density_image) = density_image {
            bind_group_layout_key.insert(VolumetricFogBindGroupLayoutKey::DENSITY_TEXTURE);
            bind_group_entries = bind_group_entries.extend_sequential((
                BindingResource::TextureView(&density_image.texture_view),
                BindingResource::Sampler(&density_image.sampler),
            ));
        }

        let volumetric_view_bind_group_layout = &volumetric_lighting_pipeline
            .volumetric_view_bind_group_layouts[bind_group_layout_key.bits() as usize];

        let volumetric_view_bind_group = ctx.render_device().create_bind_group(
            None,
            &pipeline_cache.get_bind_group_layout(volumetric_view_bind_group_layout),
            &bind_group_entries,
        );

        let render_pass_descriptor = RenderPassDescriptor {
            label: Some("volumetric lighting pass"),
            // OpenHL patch (scenecost): half resolution draws into its own target, cleared to (0, 0, 0, 1)
            // (no in-scatter, full transmittance) by the first volume.
            color_attachments: &[Some(RenderPassColorAttachment {
                view: match openhl_half {
                    Some((t, ..)) => &t.0.default_view,
                    None => view_target.main_texture_view(),
                },
                depth_slice: None,
                resolve_target: None,
                ops: Operations {
                    load: if openhl_half.is_some() && !openhl_half_cleared {
                        LoadOp::Clear(bevy_color::LinearRgba::new(0.0, 0.0, 0.0, 1.0).into())
                    } else {
                        LoadOp::Load
                    },
                    store: StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        };

        openhl_half_cleared = true;
        let command_encoder = ctx.command_encoder();
        let mut render_pass = command_encoder.begin_render_pass(&render_pass_descriptor);

        render_pass.set_vertex_buffer(0, *vertex_buffer_slice.buffer.slice(..));
        render_pass.set_pipeline(pipeline);

        render_pass.set_bind_group(0, &view_bind_group.main, &view_bind_group.main_offsets);
        // OpenHL patch (RC32): the view's binding arrays (light textures) at 1, the fog at 2.
        let openhl_fog_group = if openhl_light_textures() {
            render_pass.set_bind_group(1, &view_bind_group.binding_array, &[]);
            2
        } else {
            1
        };
        render_pass.set_bind_group(
            openhl_fog_group,
            &volumetric_view_bind_group,
            &[view_fog_volume.uniform_buffer_offset],
        );

        // Draw elements or arrays, as appropriate.
        match &render_mesh.buffer_info {
            RenderMeshBufferInfo::Indexed {
                index_format,
                count,
            } => {
                let Some(index_buffer_slice) = mesh_allocator.mesh_index_slice(&mesh_handle.id())
                else {
                    continue;
                };

                render_pass.set_index_buffer(*index_buffer_slice.buffer.slice(..), *index_format);
                render_pass.draw_indexed(
                    index_buffer_slice.range.start..(index_buffer_slice.range.start + count),
                    vertex_buffer_slice.range.start as i32,
                    0..1,
                );
            }
            RenderMeshBufferInfo::NonIndexed => {
                render_pass.draw(vertex_buffer_slice.range, 0..1);
            }
        }
        openhl_diag::bump(if view_fog_volume.openhl_ground {
            if view_fog_volume.exterior { openhl_diag::DRAWN_GROUND_EXT } else { openhl_diag::DRAWN_GROUND_INT }
        } else {
            openhl_diag::DRAWN_OTHER
        });
    }

    // OpenHL patch (scenecost): composite the half-resolution fog onto the view (only when a volume
    // drew into it this frame).
    if let Some((t, _, _, _, composite)) = openhl_half
        && openhl_half_cleared
    {
        let bind_group = ctx.render_device().create_bind_group(
            Some("openhl volumetric fog composite"),
            &pipeline_cache.get_bind_group_layout(&volumetric_lighting_pipeline_composite.layout),
            &bevy_render::render_resource::BindGroupEntries::sequential((&t.0.default_view, view_depth_texture.view())),
        );
        let mut pass = ctx.command_encoder().begin_render_pass(&RenderPassDescriptor {
            label: Some("openhl volumetric fog composite"),
            color_attachments: &[Some(RenderPassColorAttachment {
                view: view_target.main_texture_view(),
                depth_slice: None,
                resolve_target: None,
                ops: Operations { load: LoadOp::Load, store: StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(composite);
        pass.set_bind_group(0, &bind_group, &[]);
        pass.draw(0..3, 0..1);
    }

    ctx.command_encoder().pop_debug_group();
    openhl_span.end(ctx.command_encoder());
    openhl_diag::report();
}

/// OpenHL diagnostic (render lead v18, R02: render-87's magenta debug fog never showed). Counts
/// where the volumetric fog node draws or silently skips a volume; `OPENHL_VOLFOG_DIAG=1` logs the
/// totals every 10 s. Counting / logging only.
mod openhl_diag {
    use core::sync::atomic::{AtomicU64, Ordering};
    pub const VIEWS: usize = 0;
    pub const NO_BASE_PIPELINES: usize = 1;
    pub const GROUND: usize = 2;
    pub const OTHER: usize = 3;
    pub const NO_SLICE: usize = 4;
    pub const GROUND_NO_PIPELINE: usize = 5;
    pub const GROUND_NO_DENSITY: usize = 6;
    pub const NO_RENDER_MESH: usize = 7;
    pub const DRAWN_GROUND_EXT: usize = 8;
    pub const DRAWN_GROUND_INT: usize = 9;
    pub const DRAWN_OTHER: usize = 10;
    const NAMES: [&str; 11] = [
        "view passes",
        "skipped: base pipelines/uniforms not ready",
        "ground volumes",
        "other volumes",
        "skipped: hull mesh slice",
        "ground skipped: pipeline not ready",
        "ground skipped: density image not ready",
        "stopped: hull render mesh missing",
        "ground drawn (camera outside)",
        "ground drawn (camera inside)",
        "other drawn",
    ];
    static C: [AtomicU64; 11] = [const { AtomicU64::new(0) }; 11];
    static NEXT: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);

    fn on() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var("OPENHL_VOLFOG_DIAG").is_ok_and(|v| v == "1"))
    }

    pub fn bump(i: usize) {
        if on() {
            C[i].fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Ground volumes' hull geometry for the next report (camera position in the hull's unit-cube
    /// space: inside = every |c| <= 0.5; hull centre and scale in world metres).
    static GEOM: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    pub fn geom(cam_local: [f32; 3], centre: [f32; 3], scale: [f32; 3], interior: bool) {
        if !on() {
            return;
        }
        if let Ok(mut g) = GEOM.lock()
            && g.len() < 8
        {
            g.push(format!(
                "hull centre ({:.1}, {:.1}, {:.1}) scale ({:.1}, {:.1}, {:.1}) m, camera in unit-cube space ({:.2}, {:.2}, {:.2}) -> {}",
                centre[0], centre[1], centre[2], scale[0], scale[1], scale[2], cam_local[0], cam_local[1], cam_local[2], if interior { "inside" } else { "outside" }
            ));
        }
    }

    pub fn report() {
        if !on() {
            return;
        }
        let Ok(mut next) = NEXT.lock() else { return };
        let now = std::time::Instant::now();
        if next.is_some_and(|n| now < n) {
            return;
        }
        *next = Some(now + std::time::Duration::from_secs(10));
        let parts: Vec<String> = NAMES.iter().enumerate().map(|(i, n)| format!("{n} {}", C[i].swap(0, Ordering::Relaxed))).collect();
        bevy_log::info!("volfog diag (10 s): {}", parts.join(" | "));
        if let Ok(mut g) = GEOM.lock() {
            for l in g.drain(..) {
                bevy_log::info!("volfog diag:   {l}");
            }
        }
    }
}

impl SpecializedRenderPipeline for VolumetricFogPipeline {
    type Key = VolumetricFogPipelineKey;

    fn specialize(&self, key: Self::Key) -> RenderPipelineDescriptor {
        // We always use hardware 2x2 filtering for sampling the shadow map; the
        // more accurate versions with percentage-closer filtering aren't worth
        // the overhead.
        let mut shader_defs = vec!["SHADOW_FILTER_METHOD_HARDWARE_2X2".into()];

        // We need a separate layout for MSAA and non-MSAA, as well as one for
        // the presence or absence of the density texture.
        let mut bind_group_layout_key = VolumetricFogBindGroupLayoutKey::empty();
        bind_group_layout_key.set(
            VolumetricFogBindGroupLayoutKey::MULTISAMPLED,
            key.mesh_pipeline_view_key
                .contains(MeshPipelineViewLayoutKey::MULTISAMPLED),
        );
        bind_group_layout_key.set(
            VolumetricFogBindGroupLayoutKey::DENSITY_TEXTURE,
            key.has_density_texture,
        );

        let volumetric_view_bind_group_layout =
            self.volumetric_view_bind_group_layouts[bind_group_layout_key.bits() as usize].clone();

        // Both the cube and plane have the same vertex layout, so we don't need
        // to distinguish between the two.
        let vertex_format = key
            .vertex_buffer_layout
            .0
            .get_layout(&[Mesh::ATTRIBUTE_POSITION.at_shader_location(0)])
            .expect("Failed to get vertex layout for volumetric fog hull");

        if key
            .mesh_pipeline_view_key
            .contains(MeshPipelineViewLayoutKey::MULTISAMPLED)
        {
            shader_defs.push("MULTISAMPLED".into());
        }

        if key
            .mesh_pipeline_view_key
            .contains(MeshPipelineViewLayoutKey::ATMOSPHERE)
        {
            shader_defs.push("ATMOSPHERE".into());
        }

        if key.has_density_texture {
            shader_defs.push("DENSITY_TEXTURE".into());
        }
        // OpenHL patch: HL ground fog.
        if key.openhl_ground_fog {
            shader_defs.push("OPENHL_GROUND_FOG".into());
        }
        // OpenHL patch (scenecost): the merged march (`openhl_volfog_fast`, per frame via the key).
        if key.openhl_fast {
            shader_defs.push("OPENHL_FOG_FAST".into());
        }
        // OpenHL patch (scenecost): half resolution (`openhl_volfog_half`).
        if key.openhl_half {
            shader_defs.push("OPENHL_FOG_HALF".into());
        }

        let layout = self
            .mesh_view_layouts
            .get_view_layout(key.mesh_pipeline_view_key);
        // OpenHL patch (RC32): with light textures, the view's binding-array group at 1 and the fog
        // at 2; the sampling code only where that group really has the light-texture bindings
        // (clustered decals usable: not on Metal / OPENHL_BINDLESS=0).
        let layout = if openhl_light_textures() {
            shader_defs.push(bevy_shader::ShaderDefVal::UInt("OPENHL_FOG_GROUP".into(), 2));
            if cfg!(feature = "pbr_light_textures")
                && layout.binding_array_layout.entries.iter().any(|e| e.binding == 5)
            {
                shader_defs.push("CLUSTERED_DECALS_ARE_USABLE".into());
                shader_defs.push("LIGHT_TEXTURES".into());
            }
            vec![
                layout.main_layout,
                layout.binding_array_layout,
                volumetric_view_bind_group_layout.clone(),
            ]
        } else {
            shader_defs.push(bevy_shader::ShaderDefVal::UInt("OPENHL_FOG_GROUP".into(), 1));
            vec![
                layout.main_layout,
                volumetric_view_bind_group_layout.clone(),
            ]
        };

        RenderPipelineDescriptor {
            label: Some("volumetric lighting pipeline".into()),
            layout,
            vertex: VertexState {
                shader: self.shader.clone(),
                shader_defs: shader_defs.clone(),
                buffers: vec![vertex_format],
                ..default()
            },
            primitive: PrimitiveState {
                cull_mode: Some(Face::Back),
                ..default()
            },
            fragment: Some(FragmentState {
                shader: self.shader.clone(),
                shader_defs,
                targets: vec![Some(ColorTargetState {
                    format: key.target_format,
                    // Blend on top of what's already in the framebuffer. Doing
                    // the alpha blending with the hardware blender allows us to
                    // avoid having to use intermediate render targets.
                    blend: Some(BlendState {
                        color: BlendComponent {
                            src_factor: BlendFactor::One,
                            dst_factor: BlendFactor::OneMinusSrcAlpha,
                            operation: BlendOperation::Add,
                        },
                        // OpenHL patch (scenecost): into the half-resolution target the alpha
                        // channel carries the background's remaining transmittance (cleared to 1).
                        alpha: BlendComponent {
                            src_factor: BlendFactor::Zero,
                            dst_factor: if key.openhl_half { BlendFactor::OneMinusSrcAlpha } else { BlendFactor::One },
                            operation: BlendOperation::Add,
                        },
                    }),
                    write_mask: ColorWrites::ALL,
                })],
                ..default()
            }),
            ..default()
        }
    }
}

/// Specializes volumetric fog pipelines for all views with that effect enabled.
pub fn prepare_volumetric_fog_pipelines(
    mut commands: Commands,
    pipeline_cache: Res<PipelineCache>,
    mut pipelines: ResMut<SpecializedRenderPipelines<VolumetricFogPipeline>>,
    volumetric_lighting_pipeline: Res<VolumetricFogPipeline>,
    fog_assets: Res<FogAssets>,
    view_targets: Query<(Entity, &ExtractedView, Option<&Msaa>, Option<&bevy_render::camera::ExtractedCamera>), With<VolumetricFog>>,
    meshes: Res<RenderAssets<RenderMesh>>,
    view_key_cache: Res<ViewKeyCache>,
    // OpenHL patch (scenecost): half resolution.
    composite: Res<OpenhlFogCompositePipeline>,
    mut composite_pipelines: ResMut<SpecializedRenderPipelines<OpenhlFogCompositePipeline>>,
    mut texture_cache: ResMut<bevy_render::texture::TextureCache>,
    render_device: Res<RenderDevice>,
) {
    let (openhl_fast, openhl_half_on) = openhl_volfog_mode();
    let Some(plane_mesh) = meshes.get(&fog_assets.plane_mesh) else {
        // There's an off chance that the mesh won't be prepared yet if `RenderAssetBytesPerFrame` limiting is in use.
        return;
    };

    for (entity, view, msaa, camera) in view_targets.iter() {
        let Some(mesh_pipeline_key) = view_key_cache.get(&view.retained_view_entity) else {
            continue;
        };
        let openhl_msaa_off = msaa.is_none_or(|m| matches!(*m, Msaa::Off));
        // OpenHL patch (vendor review 2026-10-31, fix P2): the composite maps full-target pixels to
        // half texels of the view's viewport, so only a view that covers its whole target (every game
        // camera; not a sub-viewport render-to-texture camera) takes the half path.
        let openhl_full_target = view.viewport.x == 0
            && view.viewport.y == 0
            && camera.is_none_or(|c| c.physical_target_size.is_none_or(|s| s.x == view.viewport.z && s.y == view.viewport.w));
        let openhl_half = openhl_half_on && openhl_msaa_off && openhl_full_target;

        // Specialize the pipeline.
        let textureless_pipeline_key = VolumetricFogPipelineKey {
            mesh_pipeline_view_key: (*mesh_pipeline_key).into(),
            vertex_buffer_layout: plane_mesh.layout.clone(),
            target_format: view.target_format,
            has_density_texture: false,
            openhl_ground_fog: false,
            openhl_fast,
            openhl_half: false,
        };
        let textureless_pipeline_id = pipelines.specialize(
            &pipeline_cache,
            &volumetric_lighting_pipeline,
            textureless_pipeline_key.clone(),
        );
        let textured_pipeline_id = pipelines.specialize(
            &pipeline_cache,
            &volumetric_lighting_pipeline,
            VolumetricFogPipelineKey {
                has_density_texture: true,
                ..textureless_pipeline_key.clone()
            },
        );
        // OpenHL patch: HL ground fog.
        let openhl_ground_pipeline_id = pipelines.specialize(
            &pipeline_cache,
            &volumetric_lighting_pipeline,
            VolumetricFogPipelineKey {
                has_density_texture: true,
                openhl_ground_fog: true,
                ..textureless_pipeline_key.clone()
            },
        );

        // OpenHL patch (scenecost): the half-resolution variants, their target and the composite. The
        // full-resolution ids stay specialized: the node falls back to them while these compile.
        let openhl_half_ids = openhl_half.then(|| {
            let half_key = VolumetricFogPipelineKey {
                target_format: TextureFormat::Rgba16Float,
                openhl_half: true,
                ..textureless_pipeline_key.clone()
            };
            let ids = [
                pipelines.specialize(&pipeline_cache, &volumetric_lighting_pipeline, half_key.clone()),
                pipelines.specialize(
                    &pipeline_cache,
                    &volumetric_lighting_pipeline,
                    VolumetricFogPipelineKey { has_density_texture: true, ..half_key.clone() },
                ),
                pipelines.specialize(
                    &pipeline_cache,
                    &volumetric_lighting_pipeline,
                    VolumetricFogPipelineKey { has_density_texture: true, openhl_ground_fog: true, ..half_key },
                ),
            ];
            (ids, composite_pipelines.specialize(&pipeline_cache, &composite, view.target_format))
        });
        // OpenHL patch (vendor review 2026-10-31, fix P1): the target stays allocated through the A/B's
        // baseline phases (the TextureCache frees a texture unused for a few frames, so every flip
        // back re-created it); it is only read when this frame's half pipelines are set.
        let openhl_keep_half_target = openhl_half_ids.is_some() || (openhl_volfog_half() && openhl_msaa_off && openhl_full_target);
        if openhl_keep_half_target {
            let texture = texture_cache.get(
                &render_device,
                bevy_render::render_resource::TextureDescriptor {
                    label: Some("openhl volumetric fog half"),
                    size: bevy_render::render_resource::Extent3d {
                        width: view.viewport.z.div_ceil(2).max(1),
                        height: view.viewport.w.div_ceil(2).max(1),
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: bevy_render::render_resource::TextureDimension::D2,
                    format: TextureFormat::Rgba16Float,
                    usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                },
            );
            commands.entity(entity).insert(OpenhlFogHalfTexture(texture));
        } else {
            commands.entity(entity).remove::<OpenhlFogHalfTexture>();
        }

        commands.entity(entity).insert(ViewVolumetricFogPipelines {
            textureless: textureless_pipeline_id,
            textured: textured_pipeline_id,
            openhl_ground: openhl_ground_pipeline_id,
            openhl_half: openhl_half_ids,
        });
    }
}

/// A system that converts [`VolumetricFog`] into [`VolumetricFogUniform`]s.
pub fn prepare_volumetric_fog_uniforms(
    mut commands: Commands,
    mut volumetric_lighting_uniform_buffer: ResMut<VolumetricFogUniformBuffer>,
    view_targets: Query<(Entity, &ExtractedView, &VolumetricFog)>,
    fog_volumes: Query<(
        Entity,
        &FogVolume,
        &GlobalTransform,
        Option<&bevy_light::OpenhlFogVolumeTerms>,
        Option<&bevy_light::OpenhlGroundFog>,
    )>,
    render_device: Res<RenderDevice>,
    render_queue: Res<RenderQueue>,
    mut local_from_world_matrices: Local<Vec<Affine3A>>,
) {
    // OpenHL patch: this frame's volumetric light list (written by `prepare_lights`).
    let (openhl_vol_count, openhl_vol_lights) = {
        let list = crate::OPENHL_VOL_LIGHTS.lock().map(|l| l.clone()).unwrap_or_default();
        let mut ids = [UVec4::ZERO; 4];
        // The list is global (every view's lights, no render-layer / frustum filter): only one
        // fog view may use it; with more, every view loops its own clusters (stock).
        if crate::openhl_volfog_list() && list.len() <= crate::OPENHL_MAX_VOL_LIGHT_LIST && view_targets.iter().len() <= 1 {
            for (i, id) in list.iter().enumerate() {
                ids[i / 4][i % 4] = *id;
            }
            (UVec4::new(list.len() as u32, 0, 0, 0), ids)
        } else {
            (UVec4::new(u32::MAX, 0, 0, 0), ids)
        }
    };

    // Do this up front to avoid O(n^2) matrix inversion.
    local_from_world_matrices.clear();
    for (_, _, fog_transform, _, _) in fog_volumes.iter() {
        local_from_world_matrices.push(fog_transform.affine().inverse());
    }

    let uniform_count = view_targets.iter().len() * local_from_world_matrices.len();

    let Some(mut writer) =
        volumetric_lighting_uniform_buffer.get_writer(uniform_count, &render_device, &render_queue)
    else {
        return;
    };

    for (view_entity, extracted_view, volumetric_fog) in view_targets.iter() {
        let world_from_view = extracted_view.world_from_view.affine();

        let mut view_fog_volumes = vec![];

        for ((_, fog_volume, _, terms, ground), local_from_world) in
            fog_volumes.iter().zip(local_from_world_matrices.iter())
        {
            // Calculate the transforms to and from 1×1×1 local space.
            let local_from_view = *local_from_world * world_from_view;
            let view_from_local = local_from_view.inverse();

            // Determine whether the camera is inside or outside the volume, and
            // calculate the clip space transform.
            let interior = camera_is_inside_fog_volume(&local_from_view);
            if ground.is_some() {
                let world_from_local = local_from_world.inverse();
                let (sc, _, tr) = world_from_local.to_scale_rotation_translation();
                openhl_diag::geom(local_from_view.translation.into(), tr.into(), sc.into(), interior);
            }
            let hull_clip_from_local = calculate_fog_volume_clip_from_local_transforms(
                interior,
                &extracted_view.clip_from_view,
                &view_from_local,
            );

            // Calculate the radius of the sphere that bounds the fog volume.
            let bounding_radius = view_from_local
                .transform_vector3a(Vec3A::splat(0.5))
                .length();

            // Write out our uniform.
            let uniform_buffer_offset = writer.write(&VolumetricFogUniform {
                clip_from_local: hull_clip_from_local,
                uvw_from_world: UVW_FROM_LOCAL * *local_from_world,
                far_planes: get_far_planes(&view_from_local),
                fog_color: fog_volume.fog_color.to_linear().to_vec3(),
                light_tint: fog_volume.light_tint.to_linear().to_vec3(),
                ambient_color: volumetric_fog.ambient_color.to_linear().to_vec3(),
                ambient_intensity: volumetric_fog.ambient_intensity,
                step_count: volumetric_fog.step_count,
                bounding_radius,
                absorption: fog_volume.absorption,
                scattering: fog_volume.scattering,
                density: fog_volume.density_factor,
                density_texture_offset: fog_volume.density_texture_offset,
                scattering_asymmetry: fog_volume.scattering_asymmetry,
                light_intensity: fog_volume.light_intensity,
                jitter_strength: volumetric_fog.jitter,
                openhl_ambient: terms.map_or(Vec3::ZERO, |t| t.ambient),
                openhl_near_start: terms.map_or(0.0, |t| t.near_fade.x),
                openhl_emissive: terms.map_or(Vec3::ZERO, |t| t.emissive),
                openhl_near_full: terms.map_or(0.0, |t| t.near_fade.y),
                openhl_march: terms.map_or(Vec4::new(0.0, 1.0, 0.0, 0.0), |t| {
                    Vec4::new(t.depth_scale, t.extinction_share, t.sun_outside_cascades_lit, t.no_light_self_shadow)
                }),
                openhl_dir_inscatter: terms.map_or(Vec4::ZERO, |t| t.dir_inscatter.extend(0.0)),
                openhl_noise: terms.map_or(Vec4::ZERO, |t| t.noise),
                openhl_noise_offset: terms.map_or(Vec4::ZERO, |t| t.noise_offset.extend(t.noise_step.x)),
                openhl_noise_step: terms.map_or(Vec4::new(1.0, 0.0, 0.0, 0.0), |t| Vec4::new(t.noise_step.y, t.march_floor_m, 0.0, 0.0)),
                openhl_vol_count,
                openhl_vol_lights,
                openhl_gf_local_from_world: ground.map_or(Mat4::IDENTITY, |g| g.local_from_world),
                openhl_gf: ground.map_or([Vec4::ZERO; 14], |g| g.params),
            });

            view_fog_volumes.push(ViewFogVolume {
                uniform_buffer_offset,
                exterior: !interior,
                density_texture: fog_volume.density_texture.as_ref().map(Handle::id),
                openhl_ground: ground.is_some(),
            });
        }

        commands
            .entity(view_entity)
            .insert(ViewVolumetricFog(view_fog_volumes));
    }
}

/// A system that marks all view depth textures as readable in shaders.
///
/// The volumetric lighting pass needs to do this, and it doesn't happen by
/// default.
pub fn prepare_view_depth_textures_for_volumetric_fog(
    mut view_targets: Query<&mut Camera3d>,
    fog_volumes: Query<&VolumetricFog>,
) {
    if fog_volumes.is_empty() {
        return;
    }

    for mut camera in view_targets.iter_mut() {
        camera.depth_texture_usages.0 |= TextureUsages::TEXTURE_BINDING.bits();
    }
}

fn get_far_planes(view_from_local: &Affine3A) -> [Vec4; 6] {
    let (mut far_planes, mut next_index) = ([Vec4::ZERO; 6], 0);

    for &local_normal in &[
        Vec3A::X,
        Vec3A::NEG_X,
        Vec3A::Y,
        Vec3A::NEG_Y,
        Vec3A::Z,
        Vec3A::NEG_Z,
    ] {
        let view_normal = view_from_local
            .transform_vector3a(local_normal)
            .normalize_or_zero();

        let view_position = view_from_local.transform_point3a(-local_normal * 0.5);
        let plane_coords = view_normal.extend(-view_normal.dot(view_position));

        // Filter planes that are facing away from the camera.
        if plane_coords.w <= 0.0 {
            // When planes are filtered here, the `far_planes` array will be padded with
            // one or more "zero" planes: (0.0, 0.0, 0.0, 0.0), these planes will be
            // correctly ignored by the shader in the plane sorting step.
            continue;
        }

        far_planes[next_index] = plane_coords;
        next_index += 1;
    }

    far_planes
}

impl VolumetricFogBindGroupLayoutKey {
    /// Creates an appropriate debug description for the bind group layout with
    /// these flags.
    fn bind_group_layout_description(&self) -> String {
        if self.is_empty() {
            return "volumetric lighting view bind group layout".to_owned();
        }

        format!(
            "volumetric lighting view bind group layout ({})",
            self.iter()
                .filter_map(|flag| {
                    if flag == VolumetricFogBindGroupLayoutKey::DENSITY_TEXTURE {
                        Some("density texture")
                    } else if flag == VolumetricFogBindGroupLayoutKey::MULTISAMPLED {
                        Some("multisampled")
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}

/// Given the transform from the view to the 1×1×1 cube in local fog volume
/// space, returns true if the camera is inside the volume.
fn camera_is_inside_fog_volume(local_from_view: &Affine3A) -> bool {
    local_from_view
        .translation
        .abs()
        .cmple(Vec3A::splat(0.5))
        .all()
}

/// Given the local transforms, returns the matrix that transforms model space
/// to clip space.
fn calculate_fog_volume_clip_from_local_transforms(
    interior: bool,
    clip_from_view: &Mat4,
    view_from_local: &Affine3A,
) -> Mat4 {
    if !interior {
        return *clip_from_view * Mat4::from(*view_from_local);
    }

    // If the camera is inside the fog volume, then we'll be rendering a full
    // screen quad. The shader will start its raymarch at the fragment depth
    // value, however, so we need to make sure that the depth of the full screen
    // quad is at the near clip plane `z_near`.
    let z_near = clip_from_view.w_axis[2];
    Mat4::from_cols(
        vec4(z_near, 0.0, 0.0, 0.0),
        vec4(0.0, z_near, 0.0, 0.0),
        vec4(0.0, 0.0, 0.0, 0.0),
        vec4(0.0, 0.0, z_near, z_near),
    )
}
