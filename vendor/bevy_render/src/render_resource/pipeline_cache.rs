use bevy_material::descriptor::{
    BindGroupLayoutDescriptor, CachedComputePipelineId, CachedRenderPipelineId,
    ComputePipelineDescriptor, PipelineDescriptor, RenderPipelineDescriptor,
};

use crate::{
    render_resource::*,
    renderer::{RenderAdapter, RenderDevice, WgpuWrapper},
    Extract,
};
use alloc::{borrow::Cow, sync::Arc};
use bevy_asset::{AssetEvent, AssetId, Assets, Handle};
use bevy_ecs::{
    message::MessageReader,
    resource::Resource,
    system::{Res, ResMut},
};
use bevy_log::error;
use bevy_platform::collections::{HashMap, HashSet};
use bevy_shader::{
    CachedPipelineId, Shader, ShaderCache, ShaderCacheError, ShaderCacheSource, ShaderDefVal,
    ValidateShader,
};
use bevy_tasks::Task;
use bevy_utils::default;
use core::{future::Future, mem};
use std::sync::{Mutex, PoisonError};
use wgpu::{PipelineCompilationOptions, VertexBufferLayout as RawVertexBufferLayout};

/// A pipeline defining the data layout and shader logic for a specific GPU task.
///
/// Used to store a heterogenous collection of render and compute pipelines together.
#[derive(Debug)]
pub enum Pipeline {
    RenderPipeline(RenderPipeline),
    ComputePipeline(ComputePipeline),
}

pub struct CachedPipeline {
    pub descriptor: PipelineDescriptor,
    pub state: CachedPipelineState,
}

/// State of a cached pipeline inserted into a [`PipelineCache`].
#[derive(Debug)]
pub enum CachedPipelineState {
    /// The pipeline GPU object is queued for creation.
    Queued,
    /// The pipeline GPU object is being created.
    Creating(Task<Result<Pipeline, ShaderCacheError>>),
    /// The pipeline GPU object was created successfully and is available (allocated on the GPU).
    Ok(Pipeline),
    /// An error occurred while trying to create the pipeline GPU object.
    Err(ShaderCacheError),
}

impl CachedPipelineState {
    /// Convenience method to "unwrap" a pipeline state into its underlying GPU object.
    ///
    /// # Returns
    ///
    /// The method returns the allocated pipeline GPU object.
    ///
    /// # Panics
    ///
    /// This method panics if the pipeline GPU object is not available, either because it is
    /// pending creation or because an error occurred while attempting to create GPU object.
    pub fn unwrap(&self) -> &Pipeline {
        match self {
            CachedPipelineState::Ok(pipeline) => pipeline,
            CachedPipelineState::Queued => {
                panic!("Pipeline has not been compiled yet. It is still in the 'Queued' state.")
            }
            CachedPipelineState::Creating(..) => {
                panic!("Pipeline has not been compiled yet. It is still in the 'Creating' state.")
            }
            CachedPipelineState::Err(err) => panic!("{}", err),
        }
    }
}

type ImmediateSize = u32;
type LayoutCacheKey = (Vec<BindGroupLayoutId>, ImmediateSize);
#[derive(Default)]
struct LayoutCache {
    layouts: HashMap<LayoutCacheKey, Arc<WgpuWrapper<PipelineLayout>>>,
}

impl LayoutCache {
    fn get(
        &mut self,
        render_device: &RenderDevice,
        bind_group_layouts: &[BindGroupLayout],
        immediate_size: u32,
    ) -> Arc<WgpuWrapper<PipelineLayout>> {
        let bind_group_ids = bind_group_layouts.iter().map(BindGroupLayout::id).collect();
        self.layouts
            .entry((bind_group_ids, immediate_size))
            .or_insert_with_key(|(_, immediate_size)| {
                let bind_group_layouts = bind_group_layouts
                    .iter()
                    .map(BindGroupLayout::value)
                    .map(Some)
                    .collect::<Vec<_>>();
                Arc::new(WgpuWrapper::new(render_device.create_pipeline_layout(
                    &PipelineLayoutDescriptor {
                        bind_group_layouts: &bind_group_layouts,
                        immediate_size: *immediate_size,
                        ..default()
                    },
                )))
            })
            .clone()
    }
}

fn load_module(
    render_device: &RenderDevice,
    shader_source: ShaderCacheSource,
    validate_shader: &ValidateShader,
) -> Result<WgpuWrapper<ShaderModule>, ShaderCacheError> {
    let shader_source = match shader_source {
        #[cfg(feature = "shader_format_spirv")]
        ShaderCacheSource::SpirV(data) => wgpu::util::make_spirv(data),
        #[cfg(not(feature = "shader_format_spirv"))]
        ShaderCacheSource::SpirV(_) => {
            unimplemented!("Enable feature \"shader_format_spirv\" to use SPIR-V shaders")
        }
        ShaderCacheSource::Wgsl(src) => ShaderSource::Wgsl(Cow::Owned(src)),
        #[cfg(not(feature = "decoupled_naga"))]
        ShaderCacheSource::Naga(src) => ShaderSource::Naga(Cow::Owned(src)),
    };
    let module_descriptor = ShaderModuleDescriptor {
        label: None,
        source: shader_source,
    };

    let scope = render_device
        .wgpu_device()
        .push_error_scope(wgpu::ErrorFilter::Validation);

    // OpenHL patch (shader-translate): wgpu's half of a module build (IR validation, SPIR-V, driver).
    let openhl_started = bevy_platform::time::Instant::now();
    let shader_module = WgpuWrapper::new(match validate_shader {
        ValidateShader::Enabled => {
            render_device.create_and_validate_shader_module(module_descriptor)
        }
        // SAFETY: we are interfacing with shader code, which may contain undefined behavior,
        // such as indexing out of bounds.
        // The checks required are prohibitively expensive and a poor default for game engines.
        ValidateShader::Disabled => unsafe {
            render_device.create_shader_module(module_descriptor)
        },
    });

    openhl_pipelines::translate::module_built(openhl_started.elapsed());

    let error = scope.pop();

    // `now_or_never` will return Some if the future is ready and None otherwise.
    // On native platforms, wgpu will yield the error immediately while on wasm it may take longer since the browser APIs are asynchronous.
    // So to keep the complexity of the ShaderCache low, we will only catch this error early on native platforms,
    // and on wasm the error will be handled by wgpu and crash the application.
    if let Some(Some(wgpu::Error::Validation { description, .. })) =
        bevy_tasks::futures::now_or_never(error)
    {
        return Err(ShaderCacheError::CreateShaderModule(description));
    }

    Ok(shader_module)
}

#[derive(Default)]
struct BindGroupLayoutCache {
    bgls: HashMap<BindGroupLayoutDescriptor, BindGroupLayout>,
}

impl BindGroupLayoutCache {
    fn get(
        &mut self,
        render_device: &RenderDevice,
        descriptor: BindGroupLayoutDescriptor,
    ) -> BindGroupLayout {
        self.bgls
            .entry(descriptor)
            .or_insert_with_key(|descriptor| {
                render_device
                    .create_bind_group_layout(descriptor.label.as_ref(), &descriptor.entries)
            })
            .clone()
    }
}

/// Cache for render and compute pipelines.
///
/// The cache stores existing render and compute pipelines allocated on the GPU, as well as
/// pending creation. Pipelines inserted into the cache are identified by a unique ID, which
/// can be used to retrieve the actual GPU object once it's ready. The creation of the GPU
/// pipeline object is deferred to the [`RenderSystems::Render`] step, just before the render
/// graph starts being processed, as this requires access to the GPU.
///
/// Note that the cache does not perform automatic deduplication of identical pipelines. It is
/// up to the user not to insert the same pipeline twice to avoid wasting GPU resources.
///
/// [`RenderSystems::Render`]: crate::RenderSystems::Render
#[derive(Resource)]
pub struct PipelineCache {
    layout_cache: Arc<Mutex<LayoutCache>>,
    bindgroup_layout_cache: Arc<Mutex<BindGroupLayoutCache>>,
    shader_cache: Arc<Mutex<ShaderCache<WgpuWrapper<ShaderModule>, RenderDevice>>>,
    device: RenderDevice,
    pipelines: Vec<CachedPipeline>,
    waiting_pipelines: HashSet<CachedPipelineId>,
    new_pipelines: Mutex<Vec<CachedPipeline>>,
    global_shader_defs: Vec<ShaderDefVal>,
    /// If `true`, disables asynchronous pipeline compilation.
    /// This has no effect on macOS, wasm, or without the `multi_threaded` feature.
    pub(crate) synchronous_pipeline_compilation: bool,
    /// If `true`, the shader cache needs to be repopulated from the main world's `Assets<Shader>`.
    needs_shader_reload: bool,
    /// OpenHL patch (render-139): the persistent driver pipeline cache (see [`openhl_pipelines`]),
    /// its file, and (compiles, time) at the last save.
    openhl_cache: Option<(wgpu::PipelineCache, std::path::PathBuf)>,
    openhl_saved: (u64, bevy_platform::time::Instant),
}

impl PipelineCache {
    /// Returns an iterator over the pipelines in the pipeline cache.
    pub fn pipelines(&self) -> impl Iterator<Item = &CachedPipeline> {
        self.pipelines.iter()
    }

    /// Returns a iterator of the IDs of all currently waiting pipelines.
    pub fn waiting_pipelines(&self) -> impl Iterator<Item = CachedPipelineId> + '_ {
        self.waiting_pipelines.iter().copied()
    }

    /// Create a new pipeline cache associated with the given render device.
    pub fn new(
        device: RenderDevice,
        render_adapter: RenderAdapter,
        synchronous_pipeline_compilation: bool,
    ) -> Self {
        let mut global_shader_defs = Vec::new();
        #[cfg(all(feature = "webgl", target_arch = "wasm32", not(feature = "webgpu")))]
        {
            global_shader_defs.push("NO_ARRAY_TEXTURES_SUPPORT".into());
            global_shader_defs.push("NO_CUBE_ARRAY_TEXTURES_SUPPORT".into());
            global_shader_defs.push("SIXTEEN_BYTE_ALIGNMENT".into());
        }

        if cfg!(target_abi = "sim") {
            global_shader_defs.push("NO_CUBE_ARRAY_TEXTURES_SUPPORT".into());
        }

        global_shader_defs.push(ShaderDefVal::UInt(
            String::from("AVAILABLE_STORAGE_BUFFER_BINDINGS"),
            device.limits().max_storage_buffers_per_shader_stage,
        ));

        let openhl_cache = openhl_open_cache(&device, &render_adapter);
        // OpenHL patch (shader-translate): composed shader modules are kept beside the pipeline
        // cache (vendor/bevy_shader `openhl_cache`; `OPENHL_SHADER_CACHE=0` = off).
        if let Some(dir) = openhl_pipelines::cache_dir() {
            bevy_shader::openhl_cache::set_dir(dir.join("shaders"));
        }
        Self {
            shader_cache: Arc::new(Mutex::new(ShaderCache::new(
                device.clone(),
                device.features(),
                render_adapter.get_downlevel_capabilities().flags,
                load_module,
            ))),
            device,
            layout_cache: default(),
            bindgroup_layout_cache: default(),
            waiting_pipelines: default(),
            new_pipelines: default(),
            pipelines: default(),
            global_shader_defs,
            synchronous_pipeline_compilation,
            needs_shader_reload: true,
            openhl_cache,
            openhl_saved: (0, bevy_platform::time::Instant::now()),
        }
    }

    /// OpenHL patch (render-139): rewrites the persistent pipeline cache file in the background
    /// once new pipelines compiled and at most every 15 s (never two writes at once).
    fn openhl_save_cache(&mut self) {
        use core::sync::atomic::Ordering::Relaxed;
        let Some((cache, path)) = &self.openhl_cache else { return };
        let done = openhl_pipelines::COMPILED.load(Relaxed);
        if done == self.openhl_saved.0 || self.openhl_saved.1.elapsed().as_secs() < 15 {
            return;
        }
        // OpenHL patch (RC36, research/mainthread-freeze.md theory C): `get_data` reads the one
        // VkPipelineCache every compile writes into; while a compile is in flight it is not
        // called (the save waits for a quiet moment, at most 120 s). `OPENHL_PIPELINE_SAVE_IDLE=0`
        // = the RC35 behaviour (save whenever due).
        if openhl_pipelines::save_waits_for_idle()
            && (openhl_pipelines::IN_FLIGHT.load(Relaxed) > 0 || openhl_pipelines::RENDER_STARTED.load(Relaxed) > 0)
            && self.openhl_saved.1.elapsed().as_secs() < 120
        {
            return;
        }
        if openhl_pipelines::SAVING.swap(true, Relaxed) {
            return;
        }
        self.openhl_saved = (done, bevy_platform::time::Instant::now());
        let (cache, path) = (cache.clone(), path.clone());
        // OpenHL patch (frames, diagnostics): the variants compiled so far go in the cache data
        // read below (it is read after this list), and are listed beside it for the next launch.
        let variants = openhl_pipelines::diag::variants_to_save();
        let spawned = std::thread::Builder::new().name("pipeline-cache-save".into()).spawn(move || {
            match cache.get_data() {
                Some(data) => {
                    match openhl_pipelines::exit::write_atomic(&path, &data) {
                        Ok(()) => {
                            openhl_pipelines::diag::saved(data.len() as u64, done, &path, &variants);
                            bevy_log::info!("{}", openhl_pipelines::summary("saved"));
                        }
                        Err(e) => bevy_log::warn!("pipeline cache: saving {} failed: {e}", path.display()),
                    }
                }
                None => bevy_log::warn!("pipeline cache: the driver gave no data to save"),
            }
            openhl_pipelines::SAVING.store(false, Relaxed);
        });
        if spawned.is_err() {
            openhl_pipelines::SAVING.store(false, Relaxed);
        }
    }

    /// Get the state of a cached render pipeline.
    ///
    /// See [`PipelineCache::queue_render_pipeline()`].
    #[inline]
    pub fn get_render_pipeline_state(&self, id: CachedRenderPipelineId) -> &CachedPipelineState {
        // If the pipeline id isn't in `pipelines`, it's queued in `new_pipelines`
        self.pipelines
            .get(id.id())
            .map_or(&CachedPipelineState::Queued, |pipeline| &pipeline.state)
    }

    /// Get the state of a cached compute pipeline.
    ///
    /// See [`PipelineCache::queue_compute_pipeline()`].
    #[inline]
    pub fn get_compute_pipeline_state(&self, id: CachedComputePipelineId) -> &CachedPipelineState {
        // If the pipeline id isn't in `pipelines`, it's queued in `new_pipelines`
        self.pipelines
            .get(id.id())
            .map_or(&CachedPipelineState::Queued, |pipeline| &pipeline.state)
    }

    /// Get the render pipeline descriptor a cached render pipeline was inserted from.
    ///
    /// See [`PipelineCache::queue_render_pipeline()`].
    ///
    /// **Note**: Be careful calling this method. It will panic if called with a pipeline that
    /// has been queued but has not yet been processed by [`PipelineCache::process_queue()`].
    #[inline]
    pub fn get_render_pipeline_descriptor(
        &self,
        id: CachedRenderPipelineId,
    ) -> &RenderPipelineDescriptor {
        match &self.pipelines[id.id()].descriptor {
            PipelineDescriptor::RenderPipelineDescriptor(descriptor) => descriptor,
            PipelineDescriptor::ComputePipelineDescriptor(_) => unreachable!(),
        }
    }

    /// Get the compute pipeline descriptor a cached render pipeline was inserted from.
    ///
    /// See [`PipelineCache::queue_compute_pipeline()`].
    ///
    /// **Note**: Be careful calling this method. It will panic if called with a pipeline that
    /// has been queued but has not yet been processed by [`PipelineCache::process_queue()`].
    #[inline]
    pub fn get_compute_pipeline_descriptor(
        &self,
        id: CachedComputePipelineId,
    ) -> &ComputePipelineDescriptor {
        match &self.pipelines[id.id()].descriptor {
            PipelineDescriptor::RenderPipelineDescriptor(_) => unreachable!(),
            PipelineDescriptor::ComputePipelineDescriptor(descriptor) => descriptor,
        }
    }

    /// Try to retrieve a render pipeline GPU object from a cached ID.
    ///
    /// # Returns
    ///
    /// This method returns a successfully created render pipeline if any, or `None` if the pipeline
    /// was not created yet or if there was an error during creation. You can check the actual creation
    /// state with [`PipelineCache::get_render_pipeline_state()`].
    #[inline]
    pub fn get_render_pipeline(&self, id: CachedRenderPipelineId) -> Option<&RenderPipeline> {
        if let CachedPipelineState::Ok(Pipeline::RenderPipeline(pipeline)) =
            &self.pipelines.get(id.id())?.state
        {
            Some(pipeline)
        } else {
            None
        }
    }

    /// Wait for a render pipeline to finish compiling.
    #[inline]
    pub fn block_on_render_pipeline(&mut self, id: CachedRenderPipelineId) {
        if self.pipelines.len() <= id.id() {
            self.process_queue();
        }

        // OpenHL patch (RC36): a pipeline held back by the compile cap
        // (`openhl_pipelines::render_cap`) starts now; the caller waits for it.
        if matches!(self.pipelines[id.id()].state, CachedPipelineState::Queued)
            && let PipelineDescriptor::RenderPipelineDescriptor(descriptor) = &self.pipelines[id.id()].descriptor
        {
            let descriptor = *descriptor.clone();
            self.pipelines[id.id()].state = self.start_create_render_pipeline(id.id(), descriptor);
        }

        let state = &mut self.pipelines[id.id()].state;
        if let CachedPipelineState::Creating(task) = state {
            *state = match bevy_tasks::block_on(task) {
                Ok(p) => CachedPipelineState::Ok(p),
                Err(e) => CachedPipelineState::Err(e),
            };
        }
    }

    /// Try to retrieve a compute pipeline GPU object from a cached ID.
    ///
    /// # Returns
    ///
    /// This method returns a successfully created compute pipeline if any, or `None` if the pipeline
    /// was not created yet or if there was an error during creation. You can check the actual creation
    /// state with [`PipelineCache::get_compute_pipeline_state()`].
    #[inline]
    pub fn get_compute_pipeline(&self, id: CachedComputePipelineId) -> Option<&ComputePipeline> {
        if let CachedPipelineState::Ok(Pipeline::ComputePipeline(pipeline)) =
            &self.pipelines.get(id.id())?.state
        {
            Some(pipeline)
        } else {
            None
        }
    }

    /// Insert a render pipeline into the cache, and queue its creation.
    ///
    /// The pipeline is always inserted and queued for creation. There is no attempt to deduplicate it with
    /// an already cached pipeline.
    ///
    /// # Returns
    ///
    /// This method returns the unique render shader ID of the cached pipeline, which can be used to query
    /// the caching state with [`get_render_pipeline_state()`] and to retrieve the created GPU pipeline once
    /// it's ready with [`get_render_pipeline()`].
    ///
    /// [`get_render_pipeline_state()`]: PipelineCache::get_render_pipeline_state
    /// [`get_render_pipeline()`]: PipelineCache::get_render_pipeline
    pub fn queue_render_pipeline(
        &self,
        descriptor: RenderPipelineDescriptor,
    ) -> CachedRenderPipelineId {
        let mut new_pipelines = self
            .new_pipelines
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let id = CachedRenderPipelineId::new(self.pipelines.len() + new_pipelines.len());
        // OpenHL patch (warmup2, `OPENHL_PIPELINE_LOG=1`): when it was queued, for the compile line.
        openhl_pipelines::note_queued(id.id());
        new_pipelines.push(CachedPipeline {
            descriptor: PipelineDescriptor::RenderPipelineDescriptor(Box::new(descriptor)),
            state: CachedPipelineState::Queued,
        });
        id
    }

    /// Insert a compute pipeline into the cache, and queue its creation.
    ///
    /// The pipeline is always inserted and queued for creation. There is no attempt to deduplicate it with
    /// an already cached pipeline.
    ///
    /// # Returns
    ///
    /// This method returns the unique compute shader ID of the cached pipeline, which can be used to query
    /// the caching state with [`get_compute_pipeline_state()`] and to retrieve the created GPU pipeline once
    /// it's ready with [`get_compute_pipeline()`].
    ///
    /// [`get_compute_pipeline_state()`]: PipelineCache::get_compute_pipeline_state
    /// [`get_compute_pipeline()`]: PipelineCache::get_compute_pipeline
    pub fn queue_compute_pipeline(
        &self,
        descriptor: ComputePipelineDescriptor,
    ) -> CachedComputePipelineId {
        let mut new_pipelines = self
            .new_pipelines
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let id = CachedComputePipelineId::new(self.pipelines.len() + new_pipelines.len());
        new_pipelines.push(CachedPipeline {
            descriptor: PipelineDescriptor::ComputePipelineDescriptor(Box::new(descriptor)),
            state: CachedPipelineState::Queued,
        });
        id
    }

    pub fn get_bind_group_layout(
        &self,
        bind_group_layout_descriptor: &BindGroupLayoutDescriptor,
    ) -> BindGroupLayout {
        self.bindgroup_layout_cache
            .lock()
            .unwrap()
            .get(&self.device, bind_group_layout_descriptor.clone())
    }

    /// Inserts a [`Shader`] into this cache with the provided [`AssetId`].
    pub fn set_shader(&mut self, id: AssetId<Shader>, shader: Shader) {
        let mut shader_cache = openhl_lock_shaders(&self.shader_cache, true);
        let pipelines_to_queue = shader_cache.set_shader(id, shader);
        for cached_pipeline in pipelines_to_queue {
            self.pipelines[cached_pipeline].state = CachedPipelineState::Queued;
            self.waiting_pipelines.insert(cached_pipeline);
        }
    }

    /// Removes a [`Shader`] from this cache if it exists.
    pub fn remove_shader(&mut self, shader: AssetId<Shader>) {
        let mut shader_cache = openhl_lock_shaders(&self.shader_cache, true);
        let pipelines_to_queue = shader_cache.remove(shader);
        for cached_pipeline in pipelines_to_queue {
            self.pipelines[cached_pipeline].state = CachedPipelineState::Queued;
            self.waiting_pipelines.insert(cached_pipeline);
        }
    }

    fn start_create_render_pipeline(
        &mut self,
        id: CachedPipelineId,
        descriptor: RenderPipelineDescriptor,
    ) -> CachedPipelineState {
        let device = self.device.clone();
        let shader_cache = self.shader_cache.clone();
        let layout_cache = self.layout_cache.clone();
        let mut bindgroup_layout_cache = self.bindgroup_layout_cache.lock().unwrap();
        let bind_group_layout = descriptor
            .layout
            .iter()
            .map(|bind_group_layout_descriptor| {
                bindgroup_layout_cache.get(&self.device, bind_group_layout_descriptor.clone())
            })
            .collect::<Vec<_>>();

        let wgpu_cache = self.openhl_cache.as_ref().map(|c| c.0.clone());
        let timing_label = openhl_label(
            &descriptor.label,
            &[&descriptor.vertex.shader]
                .into_iter()
                .chain(descriptor.fragment.as_ref().map(|f| &f.shader))
                .collect::<Vec<_>>(),
            descriptor.vertex.shader_defs.len(),
        );
        // OpenHL patch (RC36): counted against the compile cap from now (queued on the pool
        // too) until the task ends or is dropped; and the variant's identity for slow lines.
        let started = openhl_pipelines::Started::new();
        let variant = openhl_variant(&descriptor);
        let spawned = bevy_platform::time::Instant::now();
        create_pipeline_task(
            async move {
                let _started = started;
                // Timed from when a pool thread picks it up (queue wait excluded).
                let mut timing = openhl_pipelines::begin(timing_label);
                timing.pool_wait_us = spawned.elapsed().as_micros() as u64;
                timing.variant = variant;
                timing.id = id;
                let mut shader_cache = openhl_lock_shaders(&shader_cache, false);
                let mut layout_cache = layout_cache.lock().unwrap();

                let vertex_module = match shader_cache.get(
                    id,
                    descriptor.vertex.shader.id(),
                    &descriptor.vertex.shader_defs,
                ) {
                    Ok(module) => module,
                    Err(err) => return Err(err),
                };

                let fragment_module = match &descriptor.fragment {
                    Some(fragment) => {
                        match shader_cache.get(id, fragment.shader.id(), &fragment.shader_defs) {
                            Ok(module) => Some(module),
                            Err(err) => return Err(err),
                        }
                    }
                    None => None,
                };

                let layout = if descriptor.layout.is_empty() && descriptor.immediate_size == 0 {
                    None
                } else {
                    Some(layout_cache.get(&device, &bind_group_layout, descriptor.immediate_size))
                };

                drop((shader_cache, layout_cache));
                timing.shader_done();

                let vertex_buffer_layouts = descriptor
                    .vertex
                    .buffers
                    .iter()
                    .map(|layout| RawVertexBufferLayout {
                        array_stride: layout.array_stride,
                        attributes: &layout.attributes,
                        step_mode: layout.step_mode,
                    })
                    .collect::<Vec<_>>();

                let fragment_data = descriptor.fragment.as_ref().map(|fragment| {
                    (
                        fragment_module.unwrap(),
                        fragment.entry_point.as_deref(),
                        fragment.targets.as_slice(),
                    )
                });

                // TODO: Expose the rest of this somehow
                let compilation_options = PipelineCompilationOptions {
                    constants: &[],
                    zero_initialize_workgroup_memory: descriptor.zero_initialize_workgroup_memory,
                };

                let descriptor = RawRenderPipelineDescriptor {
                    multiview_mask: None,
                    depth_stencil: descriptor.depth_stencil.clone(),
                    label: descriptor.label.as_deref(),
                    layout: layout.as_ref().map(|layout| -> &PipelineLayout { layout }),
                    multisample: descriptor.multisample,
                    primitive: descriptor.primitive,
                    vertex: RawVertexState {
                        buffers: &vertex_buffer_layouts,
                        entry_point: descriptor.vertex.entry_point.as_deref(),
                        module: &vertex_module,
                        // TODO: Should this be the same as the fragment compilation options?
                        compilation_options: compilation_options.clone(),
                    },
                    fragment: fragment_data
                        .as_ref()
                        .map(|(module, entry_point, targets)| RawFragmentState {
                            entry_point: entry_point.as_deref(),
                            module,
                            targets,
                            // TODO: Should this be the same as the vertex compilation options?
                            compilation_options,
                        }),
                    cache: wgpu_cache.as_ref(),
                };

                let pipeline = Pipeline::RenderPipeline(device.create_render_pipeline(&descriptor));
                timing.finish();
                Ok(pipeline)
            },
            self.synchronous_pipeline_compilation,
        )
    }

    fn start_create_compute_pipeline(
        &mut self,
        id: CachedPipelineId,
        descriptor: ComputePipelineDescriptor,
    ) -> CachedPipelineState {
        let device = self.device.clone();
        let shader_cache = self.shader_cache.clone();
        let layout_cache = self.layout_cache.clone();
        let mut bindgroup_layout_cache = self.bindgroup_layout_cache.lock().unwrap();
        let bind_group_layout = descriptor
            .layout
            .iter()
            .map(|bind_group_layout_descriptor| {
                bindgroup_layout_cache.get(&self.device, bind_group_layout_descriptor.clone())
            })
            .collect::<Vec<_>>();

        let wgpu_cache = self.openhl_cache.as_ref().map(|c| c.0.clone());
        let timing_label = openhl_label(
            &descriptor.label,
            &[&descriptor.shader],
            descriptor.shader_defs.len(),
        );
        // OpenHL patch (warmup2): the compute variant's defs for the `OPENHL_PIPELINE_LOG` line.
        let compute_defs = if openhl_pipelines::log_enabled() { openhl_defs(&descriptor.shader_defs) } else { String::new() };
        let spawned = bevy_platform::time::Instant::now();
        create_pipeline_task(
            async move {
                // Timed from when a pool thread picks it up (queue wait excluded).
                let mut timing = openhl_pipelines::begin(timing_label);
                timing.pool_wait_us = spawned.elapsed().as_micros() as u64;
                timing.variant = (0, compute_defs);
                timing.id = id;
                let mut shader_cache = openhl_lock_shaders(&shader_cache, false);
                let mut layout_cache = layout_cache.lock().unwrap();

                let compute_module =
                    match shader_cache.get(id, descriptor.shader.id(), &descriptor.shader_defs) {
                        Ok(module) => module,
                        Err(err) => return Err(err),
                    };

                let layout = if descriptor.layout.is_empty() && descriptor.immediate_size == 0 {
                    None
                } else {
                    Some(layout_cache.get(&device, &bind_group_layout, descriptor.immediate_size))
                };

                drop((shader_cache, layout_cache));
                timing.shader_done();

                let descriptor = RawComputePipelineDescriptor {
                    label: descriptor.label.as_deref(),
                    layout: layout.as_ref().map(|layout| -> &PipelineLayout { layout }),
                    module: &compute_module,
                    entry_point: descriptor.entry_point.as_deref(),
                    // TODO: Expose the rest of this somehow
                    compilation_options: PipelineCompilationOptions {
                        constants: &[],
                        zero_initialize_workgroup_memory: descriptor
                            .zero_initialize_workgroup_memory,
                    },
                    cache: wgpu_cache.as_ref(),
                };

                let pipeline = Pipeline::ComputePipeline(device.create_compute_pipeline(&descriptor));
                timing.finish();
                Ok(pipeline)
            },
            self.synchronous_pipeline_compilation,
        )
    }

    /// Process the pipeline queue and create all pending pipelines if possible.
    ///
    /// This is generally called automatically during the [`RenderSystems::Render`] step, but can
    /// be called manually to force creation at a different time.
    ///
    /// [`RenderSystems::Render`]: crate::RenderSystems::Render
    pub fn process_queue(&mut self) {
        let mut waiting_pipelines = mem::take(&mut self.waiting_pipelines);
        let mut pipelines = mem::take(&mut self.pipelines);

        {
            let mut new_pipelines = self
                .new_pipelines
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for new_pipeline in new_pipelines.drain(..) {
                let id = pipelines.len();
                pipelines.push(new_pipeline);
                waiting_pipelines.insert(id);
            }
        }

        // OpenHL patch (RC36): with the compile cap on, pipelines start in the order they were
        // queued (the warm-up queues its slow blended keys first), not in hash-set order.
        if openhl_pipelines::render_cap() > 0 {
            let mut ids: Vec<usize> = waiting_pipelines.into_iter().collect();
            ids.sort_unstable();
            for id in ids {
                self.process_pipeline(&mut pipelines[id], id);
            }
        } else {
            for id in waiting_pipelines {
                self.process_pipeline(&mut pipelines[id], id);
            }
        }
        openhl_pipelines::WAITING.store(self.waiting_pipelines.len(), core::sync::atomic::Ordering::Relaxed);

        self.pipelines = pipelines;
    }

    fn process_pipeline(&mut self, cached_pipeline: &mut CachedPipeline, id: usize) {
        match &mut cached_pipeline.state {
            // OpenHL patch (RC36, research/mainthread-freeze.md): at most
            // `openhl_pipelines::render_cap` render pipelines compile at once; the rest stay
            // queued (retried next frame). The 15-17 s cold-cache freezes came while three
            // ~20 s driver compiles overlapped.
            CachedPipelineState::Queued
                if matches!(cached_pipeline.descriptor, PipelineDescriptor::RenderPipelineDescriptor(_))
                    && openhl_pipelines::render_at_cap() =>
            {
                openhl_pipelines::HELD.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            }
            CachedPipelineState::Queued => {
                cached_pipeline.state = match &cached_pipeline.descriptor {
                    PipelineDescriptor::RenderPipelineDescriptor(descriptor) => {
                        self.start_create_render_pipeline(id, *descriptor.clone())
                    }
                    PipelineDescriptor::ComputePipelineDescriptor(descriptor) => {
                        self.start_create_compute_pipeline(id, *descriptor.clone())
                    }
                };
            }

            CachedPipelineState::Creating(task) => match bevy_tasks::futures::check_ready(task) {
                Some(Ok(pipeline)) => {
                    cached_pipeline.state = CachedPipelineState::Ok(pipeline);
                    return;
                }
                Some(Err(err)) => cached_pipeline.state = CachedPipelineState::Err(err),
                _ => (),
            },

            CachedPipelineState::Err(err) => match err {
                // Retry
                ShaderCacheError::ShaderNotLoaded(_)
                | ShaderCacheError::ShaderImportNotYetAvailable => {
                    cached_pipeline.state = CachedPipelineState::Queued;
                }

                // Shader could not be processed ... retrying won't help
                ShaderCacheError::ProcessShaderError(err) => {
                    let error_detail =
                        err.emit_to_string(&self.shader_cache.lock().unwrap().composer);
                    if std::env::var("VERBOSE_SHADER_ERROR")
                        .is_ok_and(|v| !(v.is_empty() || v == "0" || v == "false"))
                    {
                        error!("{}", pipeline_error_context(cached_pipeline));
                    }
                    error!("failed to process shader error:\n{}", error_detail);
                    return;
                }
                ShaderCacheError::CreateShaderModule(description) => {
                    error!("failed to create shader module: {}", description);
                    return;
                }
            },

            CachedPipelineState::Ok(_) => return,
        }

        // Retry
        self.waiting_pipelines.insert(id);
    }

    pub(crate) fn process_pipeline_queue_system(mut cache: ResMut<Self>) {
        // OpenHL patch (warmup2): render-world frame count for the `OPENHL_PIPELINE_LOG` lines.
        openhl_pipelines::FRAME.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        cache.process_queue();
        openhl_pipelines::translate::report(cache.waiting_pipelines.is_empty());
        cache.openhl_save_cache();
    }

    pub(crate) fn extract_shaders(
        mut cache: ResMut<Self>,
        shaders: Extract<Res<Assets<Shader>>>,
        mut events: Extract<MessageReader<AssetEvent<Shader>>>,
    ) {
        if cache.needs_shader_reload {
            cache.needs_shader_reload = false;
            for (id, shader) in shaders.iter() {
                let mut shader = shader.clone();
                shader.shader_defs.extend(cache.global_shader_defs.clone());
                cache.set_shader(id, shader);
            }
            // Drain events so we don't double-process shaders we just loaded.
            for _ in events.read() {}
            return;
        }

        for event in events.read() {
            #[expect(
                clippy::match_same_arms,
                reason = "LoadedWithDependencies is marked as a TODO, so it's likely this will no longer lint soon."
            )]
            match event {
                // PERF: Instead of blocking waiting for the shader cache lock, try again next frame if the lock is currently held
                AssetEvent::Added { id } | AssetEvent::Modified { id } => {
                    if let Some(shader) = shaders.get(*id) {
                        let mut shader = shader.clone();
                        shader.shader_defs.extend(cache.global_shader_defs.clone());

                        cache.set_shader(*id, shader);
                    }
                }
                AssetEvent::Removed { id } => cache.remove_shader(*id),
                AssetEvent::Unused { .. } => {}
                AssetEvent::LoadedWithDependencies { .. } => {
                    // TODO: handle this
                }
            }
        }
    }
}

fn pipeline_error_context(cached_pipeline: &CachedPipeline) -> String {
    fn format(
        shader: &Handle<Shader>,
        entry: &Option<Cow<'static, str>>,
        shader_defs: &[ShaderDefVal],
    ) -> String {
        let source = match shader.path() {
            Some(path) => path.path().to_string_lossy().to_string(),
            None => String::new(),
        };
        let entry = match entry {
            Some(entry) => entry.to_string(),
            None => String::new(),
        };
        let shader_defs = shader_defs
            .iter()
            .flat_map(|def| match def {
                ShaderDefVal::Bool(k, v) if *v => Some(k.to_string()),
                ShaderDefVal::Int(k, v) => Some(format!("{k} = {v}")),
                ShaderDefVal::UInt(k, v) => Some(format!("{k} = {v}")),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(", ");
        format!("{source}:{entry}\nshader defs: {shader_defs}")
    }
    match &cached_pipeline.descriptor {
        PipelineDescriptor::RenderPipelineDescriptor(desc) => {
            let vert = &desc.vertex;
            let vert_str = format(&vert.shader, &vert.entry_point, &vert.shader_defs);
            let Some(frag) = desc.fragment.as_ref() else {
                return vert_str;
            };
            let frag_str = format(&frag.shader, &frag.entry_point, &frag.shader_defs);
            format!("vertex {vert_str}\nfragment {frag_str}")
        }
        PipelineDescriptor::ComputePipelineDescriptor(desc) => {
            format(&desc.shader, &desc.entry_point, &desc.shader_defs)
        }
    }
}

#[cfg(all(
    not(target_arch = "wasm32"),
    not(target_os = "macos"),
    feature = "multi_threaded"
))]
fn create_pipeline_task(
    task: impl Future<Output = Result<Pipeline, ShaderCacheError>> + Send + 'static,
    sync: bool,
) -> CachedPipelineState {
    if !sync {
        return CachedPipelineState::Creating(bevy_tasks::AsyncComputeTaskPool::get().spawn(task));
    }

    match bevy_tasks::block_on(task) {
        Ok(pipeline) => CachedPipelineState::Ok(pipeline),
        Err(err) => CachedPipelineState::Err(err),
    }
}

#[cfg(any(
    target_arch = "wasm32",
    target_os = "macos",
    not(feature = "multi_threaded")
))]
fn create_pipeline_task(
    task: impl Future<Output = Result<Pipeline, ShaderCacheError>> + Send + 'static,
    _sync: bool,
) -> CachedPipelineState {
    match bevy_tasks::block_on(task) {
        Ok(pipeline) => CachedPipelineState::Ok(pipeline),
        Err(err) => CachedPipelineState::Err(err),
    }
}

/// OpenHL patch (render-139, first-use pipeline stalls): compile timing and a persistent wgpu
/// pipeline cache. Every pipeline compile is timed (shader-module + driver `create_*_pipeline`
/// halves); one over `OPENHL_PIPELINE_SLOW_MS` (default 200) logs a WARN with its label, and
/// [`openhl_pipelines::status`] (in-flight count, oldest in-flight age and label, totals) is
/// appended to the client's stall lines, so a stall can be matched to a compile or ruled out.
/// The persistent cache (`VkPipelineCache` through wgpu's `PIPELINE_CACHE` feature; Vulkan only)
/// lives in the directory the client passes to [`openhl_pipelines::set_cache_dir`] (the game's
/// own cache folder) and is rewritten in the background after new pipelines compiled.
/// `OPENHL_PIPELINE_CACHE=0` turns the cache off (A/B). Remove when upgrading Bevy.
///
/// RC36 (research/mainthread-freeze.md): at most [`openhl_pipelines::render_cap`] render
/// pipelines compile at once (`OPENHL_PIPELINE_CONCURRENCY`, 0 = uncapped), started in queue
/// order; the cache file is not read back while a compile is in flight
/// (`OPENHL_PIPELINE_SAVE_IDLE=0` = RC35); slow lines name each variant by a cross-session hash
/// and path-less shaders by UUID, and compiles over 5 s log their defs once.
pub mod openhl_pipelines {
    use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
    use std::path::PathBuf;
    use std::sync::{Mutex, OnceLock};
    use bevy_platform::time::Instant;

    /// Compiles running on a pool thread now.
    pub static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
    /// Pipelines created so far.
    pub static COMPILED: AtomicU64 = AtomicU64::new(0);
    /// Of those, over [`slow_ms`].
    pub static SLOW: AtomicU64 = AtomicU64::new(0);
    /// Total / longest compile time (µs).
    pub static TOTAL_US: AtomicU64 = AtomicU64::new(0);
    /// See [`TOTAL_US`].
    pub static MAX_US: AtomicU64 = AtomicU64::new(0);
    static NEXT: AtomicU64 = AtomicU64::new(0);
    static ACTIVE: Mutex<Vec<(u64, Instant, String)>> = Mutex::new(Vec::new());
    static CACHE_DIR: OnceLock<PathBuf> = OnceLock::new();
    pub(super) static SAVING: AtomicBool = AtomicBool::new(false);

    /// OpenHL patch (RC36, research/mainthread-freeze.md): render pipeline compiles started and
    /// not finished, counted from the spawn (a task still queued on the pool counts).
    pub static RENDER_STARTED: AtomicUsize = AtomicUsize::new(0);
    /// Pipelines waiting (queued, held by the cap, or compiling) after the last `process_queue`.
    pub static WAITING: AtomicUsize = AtomicUsize::new(0);
    /// Times a queued render pipeline was held back by the cap (one per pipeline per frame).
    pub static HELD: AtomicU64 = AtomicU64::new(0);

    /// Render pipeline compiles at once at most: `OPENHL_PIPELINE_CONCURRENCY` (default
    /// [`DEFAULT_RENDER_CAP`]; `0` = no cap, Bevy's behaviour). Compute pipelines are not capped.
    pub fn render_cap() -> usize {
        static V: OnceLock<usize> = OnceLock::new();
        *V.get_or_init(|| std::env::var("OPENHL_PIPELINE_CONCURRENCY").ok().and_then(|v| v.parse().ok()).unwrap_or(DEFAULT_RENDER_CAP))
    }

    /// See [`render_cap`].
    pub const DEFAULT_RENDER_CAP: usize = 2;

    // OpenHL: (rc185-load, owner-approved 2026-11-30) a temporary higher cap the client sets while
    // nothing is played (launcher menus, loading screen, transit curtain); 0 = none ([`render_cap`]
    // applies). The client's `OPENHL_PIPELINE_LOAD_CONCURRENCY=0` never sets it.
    static LOAD_CAP: AtomicUsize = AtomicUsize::new(0);

    // OpenHL: see [`LOAD_CAP`].
    pub fn set_load_cap(n: usize) {
        LOAD_CAP.store(n, Relaxed);
    }

    // OpenHL: the load cap in force now (0 = none).
    pub fn load_cap() -> usize {
        LOAD_CAP.load(Relaxed)
    }

    // OpenHL: the cap in force: uncapped stays uncapped, else the larger of the two.
    pub fn effective_cap(cap: usize, load: usize) -> usize {
        match (cap, load) {
            (0, _) => 0,
            (c, 0) => c,
            (c, l) => c.max(l),
        }
    }

    pub(super) fn render_at_cap() -> bool {
        // OpenHL: was `render_cap()` alone (rc185-load).
        let cap = effective_cap(render_cap(), LOAD_CAP.load(Relaxed));
        cap > 0 && RENDER_STARTED.load(Relaxed) >= cap
    }

    /// `OPENHL_PIPELINE_SAVE_IDLE=0`: save the cache file whenever due, even mid-compile (RC35).
    pub(super) fn save_waits_for_idle() -> bool {
        static V: OnceLock<bool> = OnceLock::new();
        *V.get_or_init(|| !std::env::var("OPENHL_PIPELINE_SAVE_IDLE").is_ok_and(|v| v == "0"))
    }

    /// One render pipeline task alive (see [`RENDER_STARTED`]).
    pub struct Started(());

    impl Started {
        pub(super) fn new() -> Self {
            RENDER_STARTED.fetch_add(1, Relaxed);
            Started(())
        }
    }

    impl Drop for Started {
        fn drop(&mut self) {
            RENDER_STARTED.fetch_sub(1, Relaxed);
        }
    }

    /// OpenHL patch (warmup2, scratch/notes/warmup2-protocol.md): `OPENHL_PIPELINE_LOG=1` logs every
    /// pipeline compile (not only slow ones): its id (the `CachedPipelineId` the material passes log
    /// their sources against), the render-world frames it was queued / finished in, its time split,
    /// label, variant hash and shader defs. Off by default (one line per pipeline, 600-900 a session).
    pub fn log_enabled() -> bool {
        static V: OnceLock<bool> = OnceLock::new();
        *V.get_or_init(|| std::env::var("OPENHL_PIPELINE_LOG").is_ok_and(|v| v.trim() == "1"))
    }

    /// Render-world frames so far (`process_queue` calls), for the log lines.
    pub static FRAME: AtomicU64 = AtomicU64::new(0);
    static QUEUED: Mutex<Vec<(usize, u64)>> = Mutex::new(Vec::new());

    /// A render pipeline was queued (log only).
    pub(super) fn note_queued(id: usize) {
        if log_enabled()
            && let Ok(mut q) = QUEUED.lock()
        {
            q.push((id, FRAME.load(Relaxed)));
        }
    }

    fn take_queued(id: usize) -> Option<u64> {
        let mut q = QUEUED.lock().ok()?;
        let i = q.iter().position(|e| e.0 == id)?;
        Some(q.swap_remove(i).1)
    }

    /// A slow compile over this (ms) also logs its shader defs, once per variant.
    const DEFS_LOG_MS: u64 = 5000;
    static DEFS_LOGGED: Mutex<Vec<u64>> = Mutex::new(Vec::new());

    /// The slow-compile threshold (ms), `OPENHL_PIPELINE_SLOW_MS`, default 200.
    pub fn slow_ms() -> u64 {
        static V: OnceLock<u64> = OnceLock::new();
        *V.get_or_init(|| std::env::var("OPENHL_PIPELINE_SLOW_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(200))
    }

    /// Where the persistent pipeline cache lives (set once, before the render plugin builds).
    pub fn set_cache_dir(dir: PathBuf) {
        let _ = CACHE_DIR.set(dir);
    }

    pub(super) fn cache_dir() -> Option<&'static PathBuf> {
        if std::env::var("OPENHL_PIPELINE_CACHE").is_ok_and(|v| v == "0") {
            return None;
        }
        CACHE_DIR.get()
    }

    /// One compile in flight; dropped when it ends (also when the task is cancelled).
    pub struct Compile {
        token: u64,
        start: Instant,
        label: String,
        pub(super) shader_us: u64,
        ok: bool,
        /// OpenHL patch (RC36): (variant hash, its shader defs) for the slow line; the hash is
        /// stable across sessions, so a slow compile of a variant an earlier session compiled
        /// is a persistent-cache miss.
        pub(super) variant: (u64, String),
        /// OpenHL patch (warmup2): the pipeline's id and the frame its compile started (log only).
        pub(super) id: usize,
        started_frame: u64,
        /// OpenHL patch (frames, diagnostics): the wait for a pool thread before [`begin`] (µs),
        /// and this thread's CPU time at [`begin`] (µs; `None` where unknown).
        pub(super) pool_wait_us: u64,
        cpu0: Option<u64>,
    }

    /// Starts timing one compile.
    pub fn begin(label: String) -> Compile {
        let token = NEXT.fetch_add(1, Relaxed);
        let start = Instant::now();
        IN_FLIGHT.fetch_add(1, Relaxed);
        if let Ok(mut a) = ACTIVE.lock() {
            a.push((token, start, label.clone()));
        }
        Compile {
            token,
            start,
            label,
            shader_us: 0,
            ok: false,
            variant: (0, String::new()),
            id: usize::MAX,
            started_frame: FRAME.load(Relaxed),
            pool_wait_us: 0,
            cpu0: diag::thread_cpu_us(),
        }
    }

    impl Compile {
        pub(super) fn shader_done(&mut self) {
            self.shader_us = self.start.elapsed().as_micros() as u64;
        }

        /// The pipeline was created (an early shader error just leaves the in-flight list).
        pub(super) fn finish(mut self) {
            self.ok = true;
        }
    }

    impl Drop for Compile {
        fn drop(&mut self) {
            let us = self.start.elapsed().as_micros() as u64;
            IN_FLIGHT.fetch_sub(1, Relaxed);
            if let Ok(mut a) = ACTIVE.lock() {
                a.retain(|e| e.0 != self.token);
            }
            if !self.ok {
                return;
            }
            // OpenHL patch (frames, diagnostics): the split the summary lines report.
            let cpu_us = self.cpu0.zip(diag::thread_cpu_us()).map(|(a, b)| b.saturating_sub(a));
            let slow = us / 1000 >= slow_ms();
            let known = diag::compiled(self.variant.0, us, self.shader_us, cpu_us, self.pool_wait_us, slow);
            COMPILED.fetch_add(1, Relaxed);
            TOTAL_US.fetch_add(us, Relaxed);
            MAX_US.fetch_max(us, Relaxed);
            if log_enabled() {
                let now = FRAME.load(Relaxed);
                let queued = take_queued(self.id);
                bevy_log::info!(
                    "pipeline: compiled #{} in {:.0} ms ({:.0} shader, {:.0} driver) | frames queued {} start {} done {} | {} in flight | {} | variant {:016x} | defs {}",
                    self.id,
                    us as f64 / 1000.0,
                    self.shader_us as f64 / 1000.0,
                    us.saturating_sub(self.shader_us) as f64 / 1000.0,
                    queued.map_or("-".to_string(), |f| f.to_string()),
                    self.started_frame,
                    now,
                    IN_FLIGHT.load(Relaxed),
                    self.label,
                    self.variant.0,
                    self.variant.1
                );
            }
            if slow {
                SLOW.fetch_add(1, Relaxed);
                bevy_log::warn!(
                    "pipeline: slow compile {:.0} ms ({:.0} ms shader modules incl. cache lock, {:.0} ms driver create; on CPU {}, {:.0} ms waiting for a pool thread before) for {} variant {:016x}{}; {} still compiling",
                    us as f64 / 1000.0,
                    self.shader_us as f64 / 1000.0,
                    us.saturating_sub(self.shader_us) as f64 / 1000.0,
                    cpu_us.map_or("?".to_string(), |c| format!("{:.0} ms", c as f64 / 1000.0)),
                    self.pool_wait_us as f64 / 1000.0,
                    self.label,
                    self.variant.0,
                    match known {
                        Some(true) => " (in the cache file's variant list)",
                        Some(false) => " (not in the cache file's variant list)",
                        None => "",
                    },
                    IN_FLIGHT.load(Relaxed)
                );
                if us / 1000 >= DEFS_LOG_MS
                    && !self.variant.1.is_empty()
                    && DEFS_LOGGED.lock().is_ok_and(|mut l| !l.contains(&self.variant.0) && {
                        l.push(self.variant.0);
                        true
                    })
                {
                    bevy_log::warn!("pipeline: variant {:016x}: {}", self.variant.0, self.variant.1);
                }
            }
        }
    }

    /// OpenHL patch (shader-translate): where a compile's "shader modules incl. cache lock" time
    /// goes. Every shader module is built (naga_oil composition, then wgpu's
    /// `create_shader_module`) under the one shader cache lock; this splits the pipeline tasks'
    /// time there into waiting for the lock, composing (or reading the composed module an
    /// earlier launch kept on disk, vendor/bevy_shader `openhl_cache`) and creating, and logs one
    /// `shader translate:` line (totals since start) each time the pipeline queue drains after
    /// new modules were built, at most every 5 s.
    pub mod translate {
        use super::{Instant, IN_FLIGHT};
        use core::sync::atomic::{AtomicU64, Ordering::Relaxed};
        use core::time::Duration;
        use std::sync::{Mutex, OnceLock};

        /// Modules built / `ShaderCache::get` calls (the difference reused a built module).
        pub static MODULES: AtomicU64 = AtomicU64::new(0);
        /// See [`MODULES`].
        pub static GETS: AtomicU64 = AtomicU64::new(0);
        /// Pipeline tasks' total wait for the lock, total time holding it, and of that the time
        /// inside `ShaderCache::get` and inside `create_shader_module` (µs).
        pub static WAIT_US: AtomicU64 = AtomicU64::new(0);
        /// See [`WAIT_US`].
        pub static HELD_US: AtomicU64 = AtomicU64::new(0);
        /// See [`WAIT_US`].
        pub static GET_US: AtomicU64 = AtomicU64::new(0);
        /// See [`WAIT_US`].
        pub static CREATE_US: AtomicU64 = AtomicU64::new(0);
        /// The render world's own wait for the lock in `set_shader` / `remove_shader`: total and longest (µs).
        pub static EXTRACT_WAIT_US: AtomicU64 = AtomicU64::new(0);
        /// See [`EXTRACT_WAIT_US`].
        pub static EXTRACT_WAIT_MAX_US: AtomicU64 = AtomicU64::new(0);
        /// First lock request and last release by a pipeline task (µs since [`epoch`], first + 1).
        static FIRST_US: AtomicU64 = AtomicU64::new(0);
        static LAST_US: AtomicU64 = AtomicU64::new(0);
        /// (modules, time) at the last line.
        static REPORTED: Mutex<Option<(u64, Instant)>> = Mutex::new(None);

        fn epoch() -> Instant {
            static E: OnceLock<Instant> = OnceLock::new();
            *E.get_or_init(Instant::now)
        }

        pub(in super::super) fn locked(waited: Duration, extract: bool) {
            let us = waited.as_micros() as u64;
            if extract {
                EXTRACT_WAIT_US.fetch_add(us, Relaxed);
                EXTRACT_WAIT_MAX_US.fetch_max(us, Relaxed);
                return;
            }
            WAIT_US.fetch_add(us, Relaxed);
            let asked = (epoch().elapsed().as_micros() as u64).saturating_sub(us) + 1;
            let _ = FIRST_US.compare_exchange(0, asked, Relaxed, Relaxed);
        }

        pub(in super::super) fn released(held: Duration) {
            HELD_US.fetch_add(held.as_micros() as u64, Relaxed);
            LAST_US.fetch_max(epoch().elapsed().as_micros() as u64, Relaxed);
        }

        pub(in super::super) fn got(took: Duration) {
            GETS.fetch_add(1, Relaxed);
            GET_US.fetch_add(took.as_micros() as u64, Relaxed);
        }

        pub(in super::super) fn module_built(took: Duration) {
            MODULES.fetch_add(1, Relaxed);
            CREATE_US.fetch_add(took.as_micros() as u64, Relaxed);
        }

        /// The totals as one line.
        pub fn summary() -> String {
            let ms = |v: &AtomicU64| v.load(Relaxed) as f64 / 1000.0;
            let (modules, gets) = (MODULES.load(Relaxed), GETS.load(Relaxed));
            let disk = &bevy_shader::openhl_cache::HITS;
            format!(
                "shader translate: {modules} modules built ({} from disk, {} bad files), {} reused, compose {:.0} ms, create_module {:.0} ms, lock wait {:.0} ms, lock held {:.0} ms, wall span {:.0} ms, extract wait {:.0} ms (max {:.0} ms)",
                disk.load(Relaxed),
                bevy_shader::openhl_cache::REJECTED.load(Relaxed),
                gets.saturating_sub(modules),
                (ms(&GET_US) - ms(&CREATE_US)).max(0.0),
                ms(&CREATE_US),
                ms(&WAIT_US),
                ms(&HELD_US),
                (LAST_US.load(Relaxed) + 1).saturating_sub(FIRST_US.load(Relaxed).max(1)) as f64 / 1000.0,
                ms(&EXTRACT_WAIT_US),
                ms(&EXTRACT_WAIT_MAX_US),
            )
        }

        /// Called once a frame: logs [`summary`] when the queue has drained since new modules were built.
        pub(in super::super) fn report(drained: bool) {
            let modules = MODULES.load(Relaxed);
            if !drained || IN_FLIGHT.load(Relaxed) > 0 {
                return;
            }
            let Ok(mut reported) = REPORTED.lock() else { return };
            if reported.is_some_and(|(n, at)| n == modules || at.elapsed().as_secs() < 5) || (reported.is_none() && modules == 0) {
                return;
            }
            *reported = Some((modules, Instant::now()));
            bevy_log::info!("{}", summary());
        }
    }

    /// OpenHL patch (frames, 1.0.8 field reports): one `pipeline cache:` line saying where compile
    /// time went and what the persistent cache did: pipelines created, slow ones (and whether the
    /// cache file listed their variant at its last save), the time split (shader modules: lock
    /// wait / compose / create_module; driver create; on-CPU; pool-thread wait), the composed
    /// shader cache's hits and misses, the file's bytes loaded / kept by the driver / saved, and
    /// how many pipelines came after the last save. Logged at each save; the client also logs it
    /// at world ready and at exit. Cheap: atomics only.
    pub fn summary(when: &str) -> String {
        use diag::*;
        let s = |v: &AtomicU64| v.load(Relaxed) as f64 / 1_000_000.0;
        let kib = |v: u64| if v == u64::MAX { "?".to_string() } else { format!("{} KiB", v / 1024) };
        let done = COMPILED.load(Relaxed);
        let cpu = |v: &AtomicU64| if CPU_KNOWN.load(Relaxed) { format!("{:.1} s", s(v)) } else { "?".to_string() };
        let compose = (s(&translate::GET_US) - s(&translate::CREATE_US)).max(0.0);
        let saves = SAVES.load(Relaxed);
        let disk = &bevy_shader::openhl_cache::HITS;
        format!(
            "pipeline cache: {when}: {done} pipelines created, {} slow (over {} ms, longest {:.1} s; {} of them listed in the cache file at its last save, {} not); compile time {:.1} s: shader modules {:.1} s (lock wait {:.1} s, compose {compose:.1} s, create_module {:.1} s), driver create {:.1} s, on CPU {}; slow ones {:.1} s, driver create {:.1} s of it, on CPU {}; waited {:.1} s for a pool thread; shader modules {} from disk, {} composed, {} not cacheable, {} bad files; file seeded {}, driver kept {}; {}; {} created since",
            SLOW.load(Relaxed),
            slow_ms(),
            s(&MAX_US),
            SLOW_LISTED.load(Relaxed),
            SLOW_UNLISTED.load(Relaxed),
            s(&TOTAL_US),
            s(&SHADER_US),
            s(&translate::WAIT_US),
            s(&translate::CREATE_US),
            s(&DRIVER_US),
            cpu(&CPU_US),
            s(&SLOW_US),
            s(&SLOW_DRIVER_US),
            cpu(&SLOW_CPU_US),
            s(&POOL_WAIT_US),
            disk.load(Relaxed),
            bevy_shader::openhl_cache::STORED.load(Relaxed),
            bevy_shader::openhl_cache::UNKEYED.load(Relaxed),
            bevy_shader::openhl_cache::REJECTED.load(Relaxed),
            kib(SEED_BYTES.load(Relaxed)),
            kib(KEPT_BYTES.load(Relaxed)),
            if saves == 0 { "not saved yet".to_string() } else { format!("saved {saves} time(s), last {} holding the first {} pipelines", kib(SAVED_BYTES.load(Relaxed)), SAVED_COMPILED.load(Relaxed)) },
            done.saturating_sub(SAVED_COMPILED.load(Relaxed)),
        )
    }

    /// The bookkeeping behind [`summary`] and the cache file's variant list.
    pub(super) mod diag {
        use super::Relaxed;
        use core::sync::atomic::{AtomicBool, AtomicU64};
        use std::collections::HashSet;
        use std::path::{Path, PathBuf};
        use std::sync::Mutex;

        /// Created pipelines' time (µs): shader modules (lock included), driver create, on CPU,
        /// and the wait for a pool thread before they started.
        pub static SHADER_US: AtomicU64 = AtomicU64::new(0);
        pub static DRIVER_US: AtomicU64 = AtomicU64::new(0);
        pub static CPU_US: AtomicU64 = AtomicU64::new(0);
        pub static CPU_KNOWN: AtomicBool = AtomicBool::new(false);
        pub static POOL_WAIT_US: AtomicU64 = AtomicU64::new(0);
        /// The same for the slow ones.
        pub static SLOW_US: AtomicU64 = AtomicU64::new(0);
        pub static SLOW_DRIVER_US: AtomicU64 = AtomicU64::new(0);
        pub static SLOW_CPU_US: AtomicU64 = AtomicU64::new(0);
        /// Slow render pipelines whose variant the cache file listed at its last save / did not.
        pub static SLOW_LISTED: AtomicU64 = AtomicU64::new(0);
        pub static SLOW_UNLISTED: AtomicU64 = AtomicU64::new(0);
        /// The cache file's bytes read at start, what the driver held right after seeding (both
        /// `u64::MAX` = none / unknown), and at the last save: its bytes and the pipelines created by then.
        pub static SEED_BYTES: AtomicU64 = AtomicU64::new(u64::MAX);
        pub static KEPT_BYTES: AtomicU64 = AtomicU64::new(u64::MAX);
        pub static SAVES: AtomicU64 = AtomicU64::new(0);
        pub static SAVED_BYTES: AtomicU64 = AtomicU64::new(0);
        pub static SAVED_COMPILED: AtomicU64 = AtomicU64::new(0);
        /// Render variants created this launch, and the list read beside the cache file
        /// (`None` = no list: an older build wrote the file).
        static DONE: Mutex<Vec<u64>> = Mutex::new(Vec::new());
        static LISTED: Mutex<Option<HashSet<u64>>> = Mutex::new(None);
        /// The driver kept the seed (so its listed variants are still in the cache).
        static SEED_KEPT: AtomicBool = AtomicBool::new(true);

        /// The variant list beside a cache file.
        pub(crate) fn list_path(cache: &Path) -> PathBuf {
            cache.with_extension("variants")
        }

        /// Whether the driver kept a seed of `seed` bytes, holding `kept` right after (pure): a
        /// refused seed leaves only a header.
        pub(crate) fn seed_kept(seed: u64, kept: u64) -> bool {
            kept >= seed / 2
        }

        /// At start: the cache file's size, what the driver holds after seeding, and its list.
        pub(crate) fn opened(cache: &Path, seed: Option<u64>, kept: Option<u64>) {
            SEED_BYTES.store(seed.unwrap_or(u64::MAX), Relaxed);
            KEPT_BYTES.store(kept.unwrap_or(u64::MAX), Relaxed);
            let refused = seed.zip(kept).is_some_and(|(s, k)| !seed_kept(s, k));
            SEED_KEPT.store(seed.is_some() && !refused, Relaxed);
            // No seed: an empty cache lists nothing. A seed without a list: an older build wrote it.
            let list = if seed.is_none() { Some(HashSet::new()) } else { std::fs::read(list_path(cache)).ok().map(|b| decode(&b)) };
            if let Ok(mut l) = LISTED.lock() {
                *l = list;
            }
        }

        fn decode(b: &[u8]) -> HashSet<u64> {
            b.chunks_exact(8).map(|c| u64::from_le_bytes(c.try_into().unwrap_or_default())).collect()
        }

        fn encode(v: &[u64]) -> Vec<u8> {
            v.iter().flat_map(|x| x.to_le_bytes()).collect()
        }

        /// One pipeline created: adds its times; `Some(listed)` for a render variant when the
        /// cache file came with a list.
        pub(crate) fn compiled(variant: u64, us: u64, shader_us: u64, cpu_us: Option<u64>, pool_wait_us: u64, slow: bool) -> Option<bool> {
            let driver = us.saturating_sub(shader_us);
            SHADER_US.fetch_add(shader_us, Relaxed);
            DRIVER_US.fetch_add(driver, Relaxed);
            POOL_WAIT_US.fetch_add(pool_wait_us, Relaxed);
            if let Some(c) = cpu_us {
                CPU_US.fetch_add(c, Relaxed);
                CPU_KNOWN.store(true, Relaxed);
            }
            if variant == 0 {
                return None;
            }
            if let Ok(mut d) = DONE.lock() {
                d.push(variant);
            }
            let listed = LISTED.lock().ok().and_then(|l| l.as_ref().map(|l| l.contains(&variant)));
            if slow {
                SLOW_US.fetch_add(us, Relaxed);
                SLOW_DRIVER_US.fetch_add(driver, Relaxed);
                SLOW_CPU_US.fetch_add(cpu_us.unwrap_or(0), Relaxed);
                match listed {
                    Some(true) => SLOW_LISTED.fetch_add(1, Relaxed),
                    Some(false) => SLOW_UNLISTED.fetch_add(1, Relaxed),
                    None => 0,
                };
            }
            listed
        }

        /// The variants a save about to read the cache covers: this launch's so far, and the
        /// listed ones when the driver kept the seed.
        pub(crate) fn variants_to_save() -> Vec<u64> {
            let mut v = DONE.lock().map(|d| d.clone()).unwrap_or_default();
            if SEED_KEPT.load(Relaxed)
                && let Ok(l) = LISTED.lock()
                && let Some(l) = l.as_ref()
            {
                v.extend(l.iter().copied());
            }
            v.sort_unstable();
            v.dedup();
            v
        }

        /// A save wrote `bytes` holding the first `compiled` pipelines; its variant list goes beside it.
        pub(crate) fn saved(bytes: u64, compiled: u64, cache: &Path, variants: &[u64]) {
            SAVES.fetch_add(1, Relaxed);
            SAVED_BYTES.store(bytes, Relaxed);
            SAVED_COMPILED.store(compiled, Relaxed);
            let _ = super::exit::write_atomic(&list_path(cache), &encode(variants));
        }

        /// This thread's CPU time (µs, kernel + user), where the OS says.
        pub(crate) fn thread_cpu_us() -> Option<u64> {
            #[cfg(windows)]
            {
                #[link(name = "kernel32")]
                unsafe extern "system" {
                    fn GetCurrentThread() -> isize;
                    fn GetThreadTimes(thread: isize, creation: *mut u64, exit: *mut u64, kernel: *mut u64, user: *mut u64) -> i32;
                }
                let (mut c, mut e, mut k, mut u) = (0u64, 0u64, 0u64, 0u64);
                // SAFETY: the pseudo-handle of the calling thread, and four FILETIME-sized outputs.
                let ok = unsafe { GetThreadTimes(GetCurrentThread(), &mut c, &mut e, &mut k, &mut u) } != 0;
                ok.then(|| (k + u) / 10)
            }
            #[cfg(not(windows))]
            None
        }

        #[cfg(test)]
        mod tests {
            use super::*;

            /// A refused seed (wgpu's fallback, or the driver's own check) leaves only a header.
            #[test]
            fn a_refused_seed_is_told() {
                assert!(seed_kept(47_700_000, 47_690_000));
                assert!(!seed_kept(47_700_000, 32));
                assert!(seed_kept(0, 0));
            }

            /// The variant list survives its file round trip; a cut file loses only its tail.
            #[test]
            fn the_variant_list_round_trips() {
                let v = [1u64, 0xdead_beef_0bad_f00d, u64::MAX];
                let b = encode(&v);
                assert_eq!(decode(&b), v.into_iter().collect());
                assert_eq!(decode(&b[..12]).len(), 1);
                assert!(super::super::slow_ms() > 0);
            }

            #[test]
            fn this_thread_has_cpu_time() {
                let t0 = thread_cpu_us();
                let mut x = 0u64;
                for i in 0..20_000_000u64 {
                    x = x.wrapping_mul(31).wrapping_add(i);
                }
                assert!(x != 1);
                if cfg!(windows) {
                    assert!(thread_cpu_us().unwrap() >= t0.unwrap());
                }
            }
        }
    }

    /// OpenHL patch (frames, owner-approved 2026-12-05): saves the persistent cache once at exit
    /// (see [`exit`]) and logs one `pipeline cache: at exit:` line. Waits at most
    /// [`exit::TIMEOUT`]; past it the process may exit (the file on disk stays whole).
    pub fn save_now() -> exit::Outcome {
        let o = exit::save(exit::TIMEOUT);
        if let Some(line) = o.line() {
            bevy_log::info!("{line}");
        }
        o
    }

    /// OpenHL patch (frames, owner-approved 2026-12-05): the cache file at exit. Every exit (the
    /// watchdog's included) used to lose the pipelines compiled since the last periodic save (up to
    /// 120 s of them while compiles never stop), and a launch that spawns where the last one quit
    /// compiled exactly those again. `OPENHL_PIPELINE_SAVE_EXIT=0` = off.
    pub mod exit {
        use super::{COMPILED, Relaxed, SAVING, diag};
        use core::sync::atomic::AtomicBool;
        use core::time::Duration;
        use std::path::{Path, PathBuf};
        use std::sync::OnceLock;
        use std::time::Instant;

        /// Longest wait for the save (a periodic one in flight included).
        pub const TIMEOUT: Duration = Duration::from_secs(2);
        /// Commit (RAM + page file) the save leaves free beyond its two copies of the cache.
        const MEMORY_SLACK_MIB: u64 = 128;

        static CACHE: OnceLock<(wgpu::PipelineCache, PathBuf)> = OnceLock::new();
        static RAN: AtomicBool = AtomicBool::new(false);

        /// What the exit save did.
        #[derive(Debug, Clone, PartialEq, Eq)]
        pub enum Outcome {
            Saved { kib: u64, ms: u64 },
            /// `OPENHL_PIPELINE_SAVE_EXIT=0`.
            Off,
            /// An earlier exit path saved (or tried) already.
            AlreadyRan,
            NoCache,
            NothingNew,
            TimedOut,
            /// Not attempted: this little commit (MB) was left.
            LowMemory(u64),
            Failed(String),
        }

        impl Outcome {
            /// The log line (none for [`Outcome::AlreadyRan`]: the first exit path logged).
            pub fn line(&self) -> Option<String> {
                let not = |why: &str| Some(format!("pipeline cache: at exit: not saved ({why})"));
                match self {
                    Outcome::Saved { kib, ms } => Some(format!("pipeline cache: at exit: saved {kib} KiB in {ms} ms")),
                    Outcome::Off => not("OPENHL_PIPELINE_SAVE_EXIT=0"),
                    Outcome::AlreadyRan => None,
                    Outcome::NoCache => not("no cache"),
                    Outcome::NothingNew => not("nothing new"),
                    Outcome::TimedOut => not(&format!("timed out after {:.0} s; the file keeps its last save", TIMEOUT.as_secs_f32())),
                    Outcome::LowMemory(mb) => not(&format!("too little memory: {mb} MB of RAM and page file left")),
                    Outcome::Failed(e) => not(&format!("failed: {e}")),
                }
            }
        }

        /// The cache and its file (at open).
        pub(crate) fn keep(cache: &wgpu::PipelineCache, path: &Path) {
            let _ = CACHE.set((cache.clone(), path.to_path_buf()));
        }

        fn enabled() -> bool {
            !std::env::var("OPENHL_PIPELINE_SAVE_EXIT").is_ok_and(|v| v.trim() == "0")
        }

        /// Why not to save (pure): `first` = no exit path ran it yet.
        pub fn skip(enabled: bool, first: bool, has_cache: bool, compiled: u64, saved_compiled: u64) -> Option<Outcome> {
            if !first {
                Some(Outcome::AlreadyRan)
            } else if !enabled {
                Some(Outcome::Off)
            } else if !has_cache {
                Some(Outcome::NoCache)
            } else if compiled <= saved_compiled {
                Some(Outcome::NothingNew)
            } else {
                None
            }
        }

        /// Takes the one-writer `flag` (false -> true) before `deadline`: waits out a write in flight.
        pub fn wait_turn(flag: &AtomicBool, deadline: Instant) -> bool {
            loop {
                if flag.compare_exchange(false, true, Relaxed, Relaxed).is_ok() {
                    return true;
                }
                if Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        /// Room for the save (pure): `get_data`'s copy and the driver's own, plus slack, within the
        /// commit left (unknown: try). An allocation that fails aborts the process, so this is checked first.
        pub fn enough_memory(commit_left_mib: Option<u64>, cache_bytes: u64) -> bool {
            commit_left_mib.is_none_or(|left| left.saturating_mul(1 << 20) >= cache_bytes.saturating_mul(2).saturating_add(MEMORY_SLACK_MIB << 20))
        }

        /// Writes `path` whole or not at all: a `.tmp` beside it, then a rename over it.
        pub fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
            let ext = path.extension().map_or("tmp".to_string(), |e| format!("{}.tmp", e.to_string_lossy()));
            let tmp = path.with_extension(ext);
            let r = std::fs::write(&tmp, data).and_then(|_| std::fs::rename(&tmp, path));
            if r.is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
            r
        }

        /// RAM + page file left (MiB), where the OS says.
        fn commit_left_mib() -> Option<u64> {
            #[cfg(windows)]
            {
                #[repr(C)]
                struct MemoryStatusEx {
                    length: u32,
                    memory_load: u32,
                    total_phys: u64,
                    avail_phys: u64,
                    total_page_file: u64,
                    avail_page_file: u64,
                    total_virtual: u64,
                    avail_virtual: u64,
                    avail_extended_virtual: u64,
                }
                #[link(name = "kernel32")]
                unsafe extern "system" {
                    fn GlobalMemoryStatusEx(buffer: *mut MemoryStatusEx) -> i32;
                }
                // SAFETY: a zeroed plain-data struct with its length set, as the API requires.
                let mut m: MemoryStatusEx = unsafe { core::mem::zeroed() };
                m.length = size_of::<MemoryStatusEx>() as u32;
                (unsafe { GlobalMemoryStatusEx(&mut m) } != 0).then(|| m.avail_page_file >> 20)
            }
            #[cfg(not(windows))]
            None
        }

        /// The cache's size as last seen (bytes).
        fn cache_bytes() -> u64 {
            [diag::SAVED_BYTES.load(Relaxed), diag::KEPT_BYTES.load(Relaxed), diag::SEED_BYTES.load(Relaxed)].into_iter().filter(|b| *b != u64::MAX).max().unwrap_or(0)
        }

        /// Saves once, waiting at most `timeout` (on a side thread; past the timeout it is left to finish or be cut off).
        pub fn save(timeout: Duration) -> Outcome {
            let first = !RAN.swap(true, Relaxed);
            let cache = CACHE.get();
            if let Some(o) = skip(enabled(), first, cache.is_some(), COMPILED.load(Relaxed), diag::SAVED_COMPILED.load(Relaxed)) {
                return o;
            }
            let Some((cache, path)) = cache.cloned() else { return Outcome::NoCache };
            let start = Instant::now();
            let deadline = start + timeout;
            // Never two writes at once: a periodic save in flight is waited for.
            if !wait_turn(&SAVING, deadline) {
                return Outcome::TimedOut;
            }
            let done = COMPILED.load(Relaxed);
            if done <= diag::SAVED_COMPILED.load(Relaxed) {
                SAVING.store(false, Relaxed);
                return Outcome::NothingNew;
            }
            if let Some(left) = commit_left_mib().filter(|l| !enough_memory(Some(*l), cache_bytes())) {
                SAVING.store(false, Relaxed);
                return Outcome::LowMemory(left);
            }
            let variants = diag::variants_to_save();
            let (tx, rx) = std::sync::mpsc::channel();
            let spawned = std::thread::Builder::new().name("pipeline-cache-exit".into()).spawn(move || {
                let r = match cache.get_data() {
                    Some(data) => write_atomic(&path, &data).map(|()| {
                        diag::saved(data.len() as u64, done, &path, &variants);
                        data.len() as u64
                    }),
                    None => Err(std::io::Error::other("the driver gave no data")),
                };
                SAVING.store(false, Relaxed);
                let _ = tx.send(r.map_err(|e| e.to_string()));
            });
            if let Err(e) = spawned {
                SAVING.store(false, Relaxed);
                return Outcome::Failed(e.to_string());
            }
            match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(Ok(bytes)) => Outcome::Saved { kib: bytes / 1024, ms: start.elapsed().as_millis() as u64 },
                Ok(Err(e)) => Outcome::Failed(e),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Outcome::TimedOut,
                // (A panic in the driver call: the file keeps its last save.)
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Outcome::Failed("the save thread stopped".into()),
            }
        }
    }

    /// One line for stall reports.
    pub fn status() -> String {
        let (n, oldest) = ACTIVE.lock().map_or((0, None), |a| {
            (a.len(), a.iter().min_by_key(|e| e.1).map(|e| (e.1.elapsed().as_secs_f32(), e.2.clone())))
        });
        let done = COMPILED.load(Relaxed);
        format!(
            "pipelines: {n} compiling{}, {done} compiled (mean {:.0} ms, max {:.0} ms, {} over {} ms), {} waiting, cap {}",
            oldest.map_or(String::new(), |(s, l)| format!(" (oldest {s:.1} s: {l})")),
            if done > 0 { TOTAL_US.load(Relaxed) as f64 / done as f64 / 1000.0 } else { 0.0 },
            MAX_US.load(Relaxed) as f64 / 1000.0,
            SLOW.load(Relaxed),
            slow_ms(),
            WAITING.load(Relaxed),
            render_cap()
        )
    }
}

type OpenhlShaderCache = ShaderCache<WgpuWrapper<ShaderModule>, RenderDevice>;

/// OpenHL patch (shader-translate): the shader cache lock, timed. `extract` = taken by the render
/// world's own thread (`set_shader` / `remove_shader`), else by a pipeline task.
fn openhl_lock_shaders(cache: &Mutex<OpenhlShaderCache>, extract: bool) -> OpenhlShaderGuard<'_> {
    let asked = bevy_platform::time::Instant::now();
    let guard = cache.lock().unwrap();
    let since = bevy_platform::time::Instant::now();
    openhl_pipelines::translate::locked(since - asked, extract);
    OpenhlShaderGuard { guard, since, extract }
}

/// See [`openhl_lock_shaders`]: the held lock; dropping it records how long it was held.
struct OpenhlShaderGuard<'a> {
    guard: std::sync::MutexGuard<'a, OpenhlShaderCache>,
    since: bevy_platform::time::Instant,
    extract: bool,
}

impl OpenhlShaderGuard<'_> {
    /// [`ShaderCache::get`], timed (an inherent method, so the pipeline tasks' `get` calls land here).
    fn get(
        &mut self,
        pipeline: CachedPipelineId,
        id: AssetId<Shader>,
        shader_defs: &[ShaderDefVal],
    ) -> Result<Arc<WgpuWrapper<ShaderModule>>, ShaderCacheError> {
        use core::sync::atomic::Ordering::Relaxed;
        use openhl_pipelines::translate::{CREATE_US, MODULES};
        let (built, create_us) = (MODULES.load(Relaxed), CREATE_US.load(Relaxed));
        let started = bevy_platform::time::Instant::now();
        let module = self.guard.get(pipeline, id, shader_defs);
        let took = started.elapsed();
        openhl_pipelines::translate::got(took);
        // The lock is held, so a changed count is this call's own module.
        if openhl_pipelines::log_enabled() && MODULES.load(Relaxed) != built {
            let create = (CREATE_US.load(Relaxed) - create_us) as f64 / 1000.0;
            bevy_log::info!(
                "shader translate: built {id} ({} defs) for #{pipeline}: compose {:.0} ms, create_module {create:.0} ms",
                shader_defs.len(),
                (took.as_secs_f64() * 1000.0 - create).max(0.0)
            );
        }
        module
    }
}

impl core::ops::Deref for OpenhlShaderGuard<'_> {
    type Target = OpenhlShaderCache;

    fn deref(&self) -> &OpenhlShaderCache {
        &self.guard
    }
}

impl core::ops::DerefMut for OpenhlShaderGuard<'_> {
    fn deref_mut(&mut self) -> &mut OpenhlShaderCache {
        &mut self.guard
    }
}

impl Drop for OpenhlShaderGuard<'_> {
    fn drop(&mut self) {
        if !self.extract {
            openhl_pipelines::translate::released(self.since.elapsed());
        }
    }
}

/// OpenHL patch (render-139): the persistent pipeline cache, seeded from its file when there is
/// one (wgpu validates the header: another driver / adapter / wgpu version falls back to empty).
fn openhl_open_cache(
    device: &RenderDevice,
    adapter: &RenderAdapter,
) -> Option<(wgpu::PipelineCache, std::path::PathBuf)> {
    let dir = openhl_pipelines::cache_dir()?;
    if !device.features().contains(wgpu::Features::PIPELINE_CACHE) {
        bevy_log::info!("pipeline cache: off (the backend has no PIPELINE_CACHE feature; the driver's own cache still applies)");
        return None;
    }
    let key = wgpu::util::pipeline_cache_key(&adapter.get_info())?;
    let _ = std::fs::create_dir_all(dir);
    let path = dir.join(key + ".bin");
    let mut data = std::fs::read(&path).ok();
    // OpenHL patch (RC35, rc34-frames.md): the driver keeps every pipeline it was seeded with, so
    // the file only ever grows (74 → 121 → 160 → 188 MB over four sessions), mostly with
    // pipelines of shaders older RCs changed. Past `OPENHL_PIPELINE_CACHE_MAX_MIB` (default 512;
    // 0 = no cap) it starts over empty: one cold session, which the client's tier pre-warm covers.
    let cap_mib = std::env::var("OPENHL_PIPELINE_CACHE_MAX_MIB").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(512);
    if cap_mib > 0 && data.as_ref().is_some_and(|d| d.len() as u64 > cap_mib << 20) {
        bevy_log::info!(
            "pipeline cache: {} is {} MiB, over the {cap_mib} MiB cap (OPENHL_PIPELINE_CACHE_MAX_MIB); starting a new one",
            path.display(),
            data.as_ref().map_or(0, |d| d.len() >> 20)
        );
        data = None;
    }
    // SAFETY: the data is only ever what `get_data` wrote for this adapter key, and `fallback`
    // lets wgpu / the driver reject anything stale or corrupt.
    let cache = unsafe {
        device.wgpu_device().create_pipeline_cache(&wgpu::PipelineCacheDescriptor {
            label: Some("openhl persistent pipeline cache"),
            data: data.as_deref(),
            fallback: true,
        })
    };
    // OpenHL patch (frames, diagnostics): wgpu (another driver or wgpu version, a damaged file)
    // and the driver itself drop a seed they refuse without a word; what the driver holds right
    // after seeding says whether it was kept (read once, before any compile).
    let seed = data.as_ref().map(|d| d.len() as u64);
    let checked = bevy_platform::time::Instant::now();
    let kept = seed.and_then(|_| cache.get_data()).map(|d| d.len() as u64);
    openhl_pipelines::diag::opened(&path, seed, kept);
    // OpenHL patch (frames, owner-approved 2026-12-05): kept for the save at exit.
    openhl_pipelines::exit::keep(&cache, &path);
    bevy_log::info!(
        "pipeline cache: {} ({})",
        path.display(),
        match (seed, kept) {
            (None, _) => "new".to_string(),
            (Some(s), Some(k)) if !openhl_pipelines::diag::seed_kept(s, k) => format!(
                "seeded with {} KiB, but the driver kept only {} KiB: the seed was refused (another driver or wgpu version, or a damaged file); pipelines compile from scratch",
                s / 1024,
                k / 1024
            ),
            (Some(s), k) => format!(
                "seeded with {} KiB; the driver holds {} after seeding ({:.0} ms); variant list {}",
                s / 1024,
                k.map_or("?".to_string(), |k| format!("{} KiB", k / 1024)),
                checked.elapsed().as_secs_f64() * 1000.0,
                if openhl_pipelines::diag::list_path(&path).is_file() { "read" } else { "none yet" }
            ),
        }
    );
    Some((cache, path))
}

/// A short label for a pipeline's timing line: its debug label and shader paths.
fn openhl_label(label: &Option<Cow<'static, str>>, shaders: &[&Handle<Shader>], defs: usize) -> String {
    let paths = shaders.iter().map(|s| openhl_shader_name(s)).collect::<Vec<_>>().join(" + ");
    format!("{} [{paths}, {defs} defs]", label.as_deref().unwrap_or("unlabelled"))
}

/// OpenHL patch (RC36): a shader's asset path, or for a path-less (`uuid_handle!`) shader the
/// first 8 hex digits of its UUID (e.g. `uuid:541de642` = hlmaterial's layers.wgsl), never `?`.
fn openhl_shader_name(s: &Handle<Shader>) -> String {
    match (s.path(), s.id()) {
        (Some(p), _) => p.path().to_string_lossy().to_string(),
        (None, AssetId::Uuid { uuid }) => format!("uuid:{}", &uuid.simple().to_string()[..8]),
        _ => "?".to_string(),
    }
}

/// OpenHL patch (RC36): a render pipeline variant's identity — a hash of everything the driver
/// compiles (shaders by path / UUID, entry points, defs, vertex layout, primitive, depth,
/// multisample, targets, bind group layouts), stable across sessions (no asset indices) — and
/// its shader defs for the log.
fn openhl_variant(d: &RenderPipelineDescriptor) -> (u64, String) {
    use core::hash::{Hash, Hasher};
    let defs = |defs: &[ShaderDefVal]| {
        defs.iter()
            .filter_map(|v| match v {
                ShaderDefVal::Bool(k, true) => Some(k.to_string()),
                ShaderDefVal::Bool(_, false) => None,
                ShaderDefVal::Int(k, v) => Some(format!("{k}={v}")),
                ShaderDefVal::UInt(k, v) => Some(format!("{k}={v}")),
            })
            .collect::<Vec<_>>()
            .join(" ")
    };
    let vertex = format!("{} {:?} [{}] {:?}", openhl_shader_name(&d.vertex.shader), d.vertex.entry_point, defs(&d.vertex.shader_defs), d.vertex.buffers);
    let fragment = d.fragment.as_ref().map(|f| format!("{} {:?} [{}] {:?}", openhl_shader_name(&f.shader), f.entry_point, defs(&f.shader_defs), f.targets));
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (&vertex, &fragment, format!("{:?} {:?} {:?} {:?} {}", d.primitive, d.depth_stencil, d.multisample, d.layout, d.immediate_size)).hash(&mut h);
    let shown = d.fragment.as_ref().map_or_else(|| defs(&d.vertex.shader_defs), |f| defs(&f.shader_defs));
    (h.finish(), shown)
}

/// OpenHL patch (warmup2): a def list as the variant line shows it (`OPENHL_PIPELINE_LOG`).
fn openhl_defs(defs: &[ShaderDefVal]) -> String {
    defs.iter()
        .filter_map(|v| match v {
            ShaderDefVal::Bool(k, true) => Some(k.to_string()),
            ShaderDefVal::Bool(_, false) => None,
            ShaderDefVal::Int(k, v) => Some(format!("{k}={v}")),
            ShaderDefVal::UInt(k, v) => Some(format!("{k}={v}")),
        })
        .collect::<Vec<_>>()
        .join(" ")
}
