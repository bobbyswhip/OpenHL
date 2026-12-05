use crate::shader::*;
use alloc::sync::Arc;
use bevy_asset::AssetId;
use bevy_platform::collections::{hash_map::EntryRef, HashMap, HashSet};
use core::hash::Hash;
use thiserror::Error;
use tracing::debug;
use wgpu_types::{DownlevelFlags, Features};

/// Fully composed source code of a shader module, with all shader defs applied.
///
/// This is roughly equivalent to [`wgpu::ShaderSource`](https://docs.rs/wgpu/latest/wgpu/enum.ShaderSource.html),
/// but with less variants and more concrete types instead of [`Cow`](alloc::borrow::Cow).
///
/// This source will be parsed and validated by the renderer.
///
/// Any necessary shader translation (e.g. from WGSL to SPIR-V or vice versa)
/// must be done internally by the renderer.
#[cfg_attr(
    not(feature = "decoupled_naga"),
    expect(
        clippy::large_enum_variant,
        reason = "naga modules are the most common use, and are large"
    )
)]
#[derive(Clone, Debug)]
pub enum ShaderCacheSource<'a> {
    /// SPIR-V module represented as a slice of words.
    SpirV(&'a [u8]),
    /// WGSL module as a string slice.
    Wgsl(String),
    /// Naga module.
    #[cfg(not(feature = "decoupled_naga"))]
    Naga(naga::Module),
}

/// An id of a pipeline, typically in the [`PipelineCache`](https://docs.rs/bevy/latest/bevy/render/render_resource/struct.PipelineCache.html)
/// Typically corresponds to a unique combination of [`Shader`] and [`ShaderDefVal`]s.
pub type CachedPipelineId = usize;

struct ShaderData<ShaderModule> {
    pipelines: HashSet<CachedPipelineId>,
    processed_shaders: HashMap<Box<[ShaderDefVal]>, Arc<ShaderModule>>,
    resolved_imports: HashMap<ShaderImport, AssetId<Shader>>,
    dependents: HashSet<AssetId<Shader>>,
}

impl<T> Default for ShaderData<T> {
    fn default() -> Self {
        Self {
            pipelines: Default::default(),
            processed_shaders: Default::default(),
            resolved_imports: Default::default(),
            dependents: Default::default(),
        }
    }
}

/// A cache for shaders and shader imports, with asset state-tracking for
/// waiting to load shaders until all imports are resolved.
///
/// Note that the `RenderDevice` generic parameter is a means by which
/// to avoid a cyclic dependency with `bevy_render`, while also permitting
/// alternative rendering implementations. The actual processing of the
/// shader source into a usable compiled module is left to the renderer.
pub struct ShaderCache<ShaderModule, RenderDevice> {
    device: RenderDevice,
    data: HashMap<AssetId<Shader>, ShaderData<ShaderModule>>,
    load_module: fn(
        &RenderDevice,
        ShaderCacheSource,
        &ValidateShader,
    ) -> Result<ShaderModule, ShaderCacheError>,
    #[cfg(feature = "shader_format_wesl")]
    module_path_to_asset_id: HashMap<wesl::syntax::ModulePath, AssetId<Shader>>,
    shaders: HashMap<AssetId<Shader>, Shader>,
    import_path_shaders: HashMap<ShaderImport, AssetId<Shader>>,
    waiting_on_import: HashMap<ShaderImport, Vec<AssetId<Shader>>>,
    /// OpenHL patch (shader-translate): each shader's part of a disk cache key, hashed once.
    openhl_digests: HashMap<AssetId<Shader>, [u8; 32]>,
    // The naga composer is only public for providing error messages and should not be touched.
    #[doc(hidden)]
    pub composer: naga_oil::compose::Composer,
}

/// A compile time shader value definition to be inlined into the shader source.
/// Variant tuples contain the name of the definition, and the value.
#[expect(missing_docs, reason = "Enum variants are self-explanatory")]
#[derive(serde::Serialize, serde::Deserialize, Clone, PartialEq, Eq, Debug, Hash)]
pub enum ShaderDefVal {
    Bool(String, bool),
    Int(String, i32),
    UInt(String, u32),
}

impl From<&str> for ShaderDefVal {
    fn from(key: &str) -> Self {
        ShaderDefVal::Bool(key.to_string(), true)
    }
}

impl From<String> for ShaderDefVal {
    fn from(key: String) -> Self {
        ShaderDefVal::Bool(key, true)
    }
}

impl ShaderDefVal {
    /// Returns the value of the define as a string.
    pub fn value_as_string(&self) -> String {
        match self {
            ShaderDefVal::Bool(_, def) => def.to_string(),
            ShaderDefVal::Int(_, def) => def.to_string(),
            ShaderDefVal::UInt(_, def) => def.to_string(),
        }
    }
}

impl<ShaderModule, RenderDevice> ShaderCache<ShaderModule, RenderDevice> {
    /// Creates a new [`ShaderCache`] with the given features and shader
    /// module loading function. `load_module` is responsible for actually
    /// compiling shader source into a module usable by the render device.
    pub fn new(
        device: RenderDevice,
        features: Features,
        downlevel: DownlevelFlags,
        load_module: fn(
            &RenderDevice,
            ShaderCacheSource,
            &ValidateShader,
        ) -> Result<ShaderModule, ShaderCacheError>,
    ) -> Self {
        let capabilities = wgpu_naga_bridge::features_to_naga_capabilities(features, downlevel);
        #[cfg(debug_assertions)]
        let composer = naga_oil::compose::Composer::default();
        #[cfg(not(debug_assertions))]
        let composer = naga_oil::compose::Composer::non_validating();

        let composer = composer.with_capabilities(capabilities);

        Self {
            device,
            composer,
            load_module,
            data: Default::default(),
            #[cfg(feature = "shader_format_wesl")]
            module_path_to_asset_id: Default::default(),
            shaders: Default::default(),
            import_path_shaders: Default::default(),
            waiting_on_import: Default::default(),
            openhl_digests: Default::default(),
        }
    }

    /// OpenHL patch (shader-translate): the disk cache key of `shader` composed with
    /// `shader_defs`: the shader, every shader it can import (whatever the defs select) and the
    /// defs. `None` (not cached) while an import is missing or one names extra imports.
    fn openhl_key(
        digests: &mut HashMap<AssetId<Shader>, [u8; 32]>,
        import_path_shaders: &HashMap<ShaderImport, AssetId<Shader>>,
        shaders: &HashMap<AssetId<Shader>, Shader>,
        capabilities: naga::valid::Capabilities,
        id: AssetId<Shader>,
        shader: &Shader,
        shader_defs: &std::collections::HashMap<String, naga_oil::compose::ShaderDefValue>,
    ) -> Option<crate::openhl_cache::Key> {
        use crate::openhl_cache::{shader_digest, KeyHasher};
        if !crate::openhl_cache::enabled() || !shader.additional_imports.is_empty() {
            return None;
        }
        let root = *digests.entry(id).or_insert_with(|| shader_digest(shader));
        let mut seen: HashSet<AssetId<Shader>> = HashSet::default();
        seen.insert(id);
        let mut imported = Vec::new();
        let mut pending: Vec<&ShaderImport> = shader.imports.iter().collect();
        while let Some(import) = pending.pop() {
            let import_id = *import_path_shaders.get(import)?;
            if !seen.insert(import_id) {
                continue;
            }
            let import = shaders.get(&import_id)?;
            if !import.additional_imports.is_empty() {
                return None;
            }
            imported.push(*digests.entry(import_id).or_insert_with(|| shader_digest(import)));
            pending.extend(import.imports.iter());
        }
        // Neither the order shaders were found in nor the order of the defs changes the result.
        imported.sort_unstable();
        let mut defs: Vec<String> = shader_defs.iter().map(|(k, v)| alloc::format!("{k}={v:?}")).collect();
        defs.sort_unstable();
        let mut key = KeyHasher::new(capabilities.bits(), cfg!(debug_assertions));
        key.bytes(&root);
        key.bytes(&(imported.len() as u64).to_le_bytes());
        for digest in &imported {
            key.bytes(digest);
        }
        for def in &defs {
            key.bytes(def.as_bytes());
        }
        Some(key.finish())
    }

    /// OpenHL patch (shader-translate): Bevy's composition of `shader` with `shader_defs`, as it
    /// stood inline in [`ShaderCache::get`].
    fn openhl_compose(
        composer: &mut naga_oil::compose::Composer,
        import_path_shaders: &HashMap<ShaderImport, AssetId<Shader>>,
        shaders: &HashMap<AssetId<Shader>, Shader>,
        shader: &Shader,
        shader_defs: std::collections::HashMap<String, naga_oil::compose::ShaderDefValue>,
    ) -> Result<naga::Module, ShaderCacheError> {
        for import in shader.imports.iter() {
            Self::add_import_to_composer(composer, import_path_shaders, shaders, import)?;
        }
        Ok(composer
            .make_naga_module(naga_oil::compose::NagaModuleDescriptor {
                shader_defs,
                ..shader.into()
            })
            .map_err(Box::new)?)
    }

    /// OpenHL patch (shader-translate): a composed module as the renderer takes it, as it stood
    /// inline in [`ShaderCache::get`].
    fn openhl_source(
        naga: naga::Module,
        #[cfg_attr(not(feature = "decoupled_naga"), expect(unused_variables, reason = "only the decoupled path validates here"))]
        composer: &naga_oil::compose::Composer,
    ) -> ShaderCacheSource<'static> {
        #[cfg(not(feature = "decoupled_naga"))]
        {
            ShaderCacheSource::Naga(naga)
        }

        #[cfg(feature = "decoupled_naga")]
        {
            let mut validator = naga::valid::Validator::new(
                naga::valid::ValidationFlags::all(),
                composer.capabilities,
            );
            let module_info = validator.validate(&naga).unwrap();
            let wgsl = naga::back::wgsl::write_string(
                &naga,
                &module_info,
                naga::back::wgsl::WriterFlags::empty(),
            )
            .unwrap();
            ShaderCacheSource::Wgsl(wgsl)
        }
    }

    fn add_import_to_composer(
        composer: &mut naga_oil::compose::Composer,
        import_path_shaders: &HashMap<ShaderImport, AssetId<Shader>>,
        shaders: &HashMap<AssetId<Shader>, Shader>,
        import: &ShaderImport,
    ) -> Result<(), ShaderCacheError> {
        // Early out if we've already imported this module
        if composer.contains_module(&import.module_name()) {
            return Ok(());
        }

        // Check if the import is available (this handles the recursive import case)
        let shader = import_path_shaders
            .get(import)
            .and_then(|handle| shaders.get(handle))
            .ok_or(ShaderCacheError::ShaderImportNotYetAvailable)?;

        // Recurse down to ensure all import dependencies are met
        for import in &shader.imports {
            Self::add_import_to_composer(composer, import_path_shaders, shaders, import)?;
        }

        composer
            .add_composable_module(shader.into())
            .map_err(Box::new)?;
        // if we fail to add a module the composer will tell us what is missing

        Ok(())
    }

    /// Attempts to retrieve or create a compiled shader module for the given
    /// shader id and shader definitions.
    ///
    /// The provided `pipeline` is tracked so it may later be reported "dirty"
    /// when a shader is removed or replaced.
    ///
    /// Note that the cache is keyed by `id` and `shader_defs`, meaning providing
    /// the same `shader_defs` in a different order, or with redundancies, will
    /// not result in cache hits, and thus require re-composing the module and
    /// calling `load_module` again.
    pub fn get(
        &mut self,
        pipeline: CachedPipelineId,
        id: AssetId<Shader>,
        shader_defs: &[ShaderDefVal],
    ) -> Result<Arc<ShaderModule>, ShaderCacheError> {
        let shader = self
            .shaders
            .get(&id)
            .ok_or(ShaderCacheError::ShaderNotLoaded(id))?;

        let data = self.data.entry(id).or_default();
        let n_asset_imports = shader
            .imports
            .iter()
            .filter(|import| matches!(import, ShaderImport::AssetPath(_)))
            .count();
        let n_resolved_asset_imports = data
            .resolved_imports
            .keys()
            .filter(|import| matches!(import, ShaderImport::AssetPath(_)))
            .count();
        if n_asset_imports != n_resolved_asset_imports {
            return Err(ShaderCacheError::ShaderImportNotYetAvailable);
        }

        data.pipelines.insert(pipeline);

        let module = match data.processed_shaders.entry_ref(shader_defs) {
            EntryRef::Occupied(entry) => entry.into_mut(),
            EntryRef::Vacant(entry) => {
                debug!(
                    "processing shader {}, with shader defs {:?}",
                    id, shader_defs
                );
                // OpenHL patch (shader-translate): set when the module below came from disk
                // (its key and the defs to compose it with, should the renderer refuse it).
                let mut openhl_from_disk = None;
                let shader_source = match &shader.source {
                    Source::SpirV(data) => ShaderCacheSource::SpirV(data.as_ref()),
                    #[cfg(feature = "shader_format_wesl")]
                    Source::Wesl(_) => {
                        if let ShaderImport::AssetPath(path) = &shader.import_path {
                            let shader_resolver =
                                ShaderResolver::new(&self.module_path_to_asset_id, &self.shaders);
                            let module_path = wesl::syntax::ModulePath::from_path(path);
                            let mut compiler_options = wesl::CompileOptions {
                                imports: true,
                                condcomp: true,
                                lower: true,
                                ..Default::default()
                            };

                            for shader_def in shader_defs {
                                match shader_def {
                                    ShaderDefVal::Bool(key, value) => {
                                        compiler_options.features.flags.insert(key.clone(), (*value).into());
                                    }
                                    _ => debug!(
                                        "ShaderDefVal::Int and ShaderDefVal::UInt are not supported in wesl",
                                    ),
                                }
                            }

                            let compiled = wesl::compile(
                                &module_path,
                                &shader_resolver,
                                &wesl::EscapeMangler,
                                &compiler_options,
                            )
                            .unwrap();

                            ShaderCacheSource::Wgsl(compiled.to_string())
                        } else {
                            panic!("Wesl shaders must be imported from a file");
                        }
                    }
                    _ => {
                        let shader_defs = shader_defs
                            .iter()
                            .chain(shader.shader_defs.iter())
                            .map(|def| match def.clone() {
                                ShaderDefVal::Bool(k, v) => {
                                    (k, naga_oil::compose::ShaderDefValue::Bool(v))
                                }
                                ShaderDefVal::Int(k, v) => {
                                    (k, naga_oil::compose::ShaderDefValue::Int(v))
                                }
                                ShaderDefVal::UInt(k, v) => {
                                    (k, naga_oil::compose::ShaderDefValue::UInt(v))
                                }
                            })
                            .collect::<std::collections::HashMap<_, _>>();

                        // OpenHL patch (shader-translate): the module an earlier launch composed
                        // from the same sources and defs, else composed now and kept for the next.
                        let key = Self::openhl_key(
                            &mut self.openhl_digests,
                            &self.import_path_shaders,
                            &self.shaders,
                            self.composer.capabilities,
                            id,
                            shader,
                            &shader_defs,
                        );
                        if key.is_none() && crate::openhl_cache::enabled() {
                            crate::openhl_cache::UNKEYED.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                        }
                        let naga = match key.as_ref().and_then(crate::openhl_cache::load) {
                            Some(naga) => {
                                openhl_from_disk = key.map(|key| (key, shader_defs));
                                naga
                            }
                            None => {
                                let naga = Self::openhl_compose(
                                    &mut self.composer,
                                    &self.import_path_shaders,
                                    &self.shaders,
                                    shader,
                                    shader_defs,
                                )?;
                                if let Some(key) = &key {
                                    crate::openhl_cache::store(key, &naga);
                                }
                                naga
                            }
                        };
                        Self::openhl_source(naga, &self.composer)
                    }
                };

                let shader_module =
                    match (self.load_module)(&self.device, shader_source, &shader.validate_shader) {
                        // OpenHL patch (shader-translate): the renderer refused a module read from
                        // disk: the file goes, and the shader is composed as if it had never been there.
                        Err(_) if openhl_from_disk.is_some() => {
                            let (key, shader_defs) = openhl_from_disk.take().unwrap();
                            crate::openhl_cache::reject(&key);
                            let naga = Self::openhl_compose(
                                &mut self.composer,
                                &self.import_path_shaders,
                                &self.shaders,
                                shader,
                                shader_defs,
                            )?;
                            crate::openhl_cache::store(&key, &naga);
                            (self.load_module)(
                                &self.device,
                                Self::openhl_source(naga, &self.composer),
                                &shader.validate_shader,
                            )?
                        }
                        module => {
                            if openhl_from_disk.is_some() {
                                crate::openhl_cache::hit();
                            }
                            module?
                        }
                    };

                entry.insert(Arc::new(shader_module))
            }
        };

        Ok(module.clone())
    }

    fn clear(&mut self, id: AssetId<Shader>) -> Vec<CachedPipelineId> {
        let mut shaders_to_clear = vec![id];
        let mut pipelines_to_queue = Vec::new();
        while let Some(handle) = shaders_to_clear.pop() {
            if let Some(data) = self.data.get_mut(&handle) {
                data.processed_shaders.clear();
                pipelines_to_queue.extend(data.pipelines.iter().copied());
                shaders_to_clear.extend(data.dependents.iter().copied());

                if let Some(Shader { import_path, .. }) = self.shaders.get(&handle) {
                    self.composer
                        .remove_composable_module(&import_path.module_name());
                }
            }
        }

        pipelines_to_queue
    }

    /// Inserts and possibly replaces a shader at the given asset id.
    ///
    /// Returns a vec of which cached pipelines depended on it
    /// (directly or indirectly via a shader import) and thus must be recompiled.
    pub fn set_shader(&mut self, id: AssetId<Shader>, shader: Shader) -> Vec<CachedPipelineId> {
        // OpenHL patch (shader-translate): the shader's source may have changed.
        self.openhl_digests.remove(&id);
        let pipelines_to_queue = self.clear(id);
        let path = &shader.import_path;
        self.import_path_shaders.insert(path.clone(), id);
        if let Some(waiting_shaders) = self.waiting_on_import.get_mut(path) {
            for waiting_shader in waiting_shaders.drain(..) {
                // resolve waiting shader import
                let data = self.data.entry(waiting_shader).or_default();
                data.resolved_imports.insert(path.clone(), id);
                // add waiting shader as dependent of this shader
                let data = self.data.entry(id).or_default();
                data.dependents.insert(waiting_shader);
            }
        }

        for import in shader.imports.iter() {
            if let Some(import_id) = self.import_path_shaders.get(import).copied() {
                // resolve import because it is currently available
                let data = self.data.entry(id).or_default();
                data.resolved_imports.insert(import.clone(), import_id);
                // add this shader as a dependent of the import
                let data = self.data.entry(import_id).or_default();
                data.dependents.insert(id);
            } else {
                let waiting = self.waiting_on_import.entry(import.clone()).or_default();
                waiting.push(id);
            }
        }

        #[cfg(feature = "shader_format_wesl")]
        if let Source::Wesl(_) = shader.source
            && let ShaderImport::AssetPath(path) = &shader.import_path
        {
            self.module_path_to_asset_id
                .insert(wesl::syntax::ModulePath::from_path(path), id);
        }
        self.shaders.insert(id, shader);
        pipelines_to_queue
    }

    /// Removes the shader with the given asset id.
    ///
    /// Returns a vec of which cached pipelines depended on it
    /// (directly or indirectly via a shader import) and thus must be recompiled.
    pub fn remove(&mut self, id: AssetId<Shader>) -> Vec<CachedPipelineId> {
        self.openhl_digests.remove(&id);
        let pipelines_to_queue = self.clear(id);
        if let Some(shader) = self.shaders.remove(&id) {
            self.import_path_shaders.remove(&shader.import_path);
        }

        pipelines_to_queue
    }
}

/// A Wesl import resolver. Maps module paths to actual Wesl shader source.
#[cfg(feature = "shader_format_wesl")]
pub struct ShaderResolver<'a> {
    module_path_to_asset_id: &'a HashMap<wesl::syntax::ModulePath, AssetId<Shader>>,
    shaders: &'a HashMap<AssetId<Shader>, Shader>,
}

#[cfg(feature = "shader_format_wesl")]
impl<'a> ShaderResolver<'a> {
    /// Creates a shader resolver with the given map of module paths to shader asset ids,
    /// and map of shader asset ids to shader source. This resolver is not meant to be
    /// long living.
    pub fn new(
        module_path_to_asset_id: &'a HashMap<wesl::syntax::ModulePath, AssetId<Shader>>,
        shaders: &'a HashMap<AssetId<Shader>, Shader>,
    ) -> Self {
        Self {
            module_path_to_asset_id,
            shaders,
        }
    }
}

#[cfg(feature = "shader_format_wesl")]
impl<'a> wesl::Resolver for ShaderResolver<'a> {
    fn resolve_source(
        &self,
        module_path: &wesl::syntax::ModulePath,
    ) -> Result<alloc::borrow::Cow<'_, str>, wesl::ResolveError> {
        let asset_id = self
            .module_path_to_asset_id
            .get(module_path)
            .ok_or_else(|| {
                wesl::ResolveError::ModuleNotFound(
                    module_path.clone(),
                    "Invalid asset id".to_string(),
                )
            })?;

        let shader = self.shaders.get(asset_id).unwrap();
        Ok(alloc::borrow::Cow::Borrowed(shader.source.as_str()))
    }
}

/// Type of error returned by a `PipelineCache` when the creation of a GPU pipeline object failed.
#[expect(missing_docs, reason = "Enum variants are self-explanatory")]
#[derive(Error, Debug)]
pub enum ShaderCacheError {
    #[error(
        "Pipeline could not be compiled because the following shader could not be loaded: {0:?}"
    )]
    ShaderNotLoaded(AssetId<Shader>),
    #[error(transparent)]
    ProcessShaderError(#[from] Box<naga_oil::compose::ComposerError>),
    #[error("Shader import not yet available.")]
    ShaderImportNotYetAvailable,
    #[error("Could not create shader module: {0}")]
    CreateShaderModule(String),
}

/// OpenHL patch (shader-translate): the disk cache seen through [`ShaderCache::get`].
#[cfg(test)]
mod openhl_tests {
    use super::*;
    use crate::openhl_cache::{self, HITS, REJECTED, STORED};
    use core::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
    use std::sync::Mutex;

    /// The cache folder and its counters are one per process: these tests take turns.
    static TURN: Mutex<()> = Mutex::new(());
    static LOADED: AtomicU64 = AtomicU64::new(0);
    static REFUSE_NEXT: AtomicBool = AtomicBool::new(false);

    /// The renderer's half: a function count per module, or a refusal when asked for one.
    fn load_module(_: &(), source: ShaderCacheSource, _: &ValidateShader) -> Result<usize, ShaderCacheError> {
        LOADED.fetch_add(1, Relaxed);
        if REFUSE_NEXT.swap(false, Relaxed) {
            return Err(ShaderCacheError::CreateShaderModule("refused".into()));
        }
        match source {
            ShaderCacheSource::Naga(module) => Ok(module.functions.len() + module.entry_points.len()),
            _ => panic!("composition hands the renderer a naga module"),
        }
    }

    fn id(n: u128) -> AssetId<Shader> {
        AssetId::Uuid { uuid: bevy_asset::uuid::Uuid::from_u128(n) }
    }

    const LIB: &str = "#define_import_path openhl::lib
fn tint(c: vec4<f32>) -> vec4<f32> {
#ifdef WARM
    return c * vec4<f32>(1.0, 0.9, 0.8, 1.0);
#else
    return c;
#endif
}";
    const MAIN: &str = "#import openhl::lib::tint
@fragment fn fs() -> @location(0) vec4<f32> { return tint(vec4<f32>(1.0)); }";

    /// A fresh cache (a new launch) holding the library and the shader that imports it.
    fn launch(lib: &str) -> ShaderCache<usize, ()> {
        let mut cache = ShaderCache::new((), Features::empty(), DownlevelFlags::empty(), load_module);
        cache.set_shader(id(1), Shader::from_wgsl(lib.to_string(), "lib.wgsl"));
        cache.set_shader(id(2), Shader::from_wgsl(MAIN, "main.wgsl"));
        cache
    }

    fn folder() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(alloc::format!("openhl-shader-cache-e2e-{}", std::process::id()));
        openhl_cache::set_dir(dir.clone());
        dir
    }

    fn files(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
        let mut files: Vec<_> = std::fs::read_dir(dir).map(|d| d.flatten().map(|e| e.path()).collect()).unwrap_or_default();
        files.sort();
        files
    }

    fn empty(dir: &std::path::Path) {
        for file in files(dir) {
            std::fs::remove_file(file).unwrap();
        }
    }

    fn counts() -> (u64, u64, u64) {
        (HITS.load(Relaxed), STORED.load(Relaxed), REJECTED.load(Relaxed))
    }

    /// The second launch reads the module the first composed, and never loads the import into
    /// the composer; other defs or a changed import are composed again.
    #[test]
    fn the_next_launch_reads_what_this_one_composed() {
        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        let dir = folder();
        empty(&dir);
        let before = counts();

        let mut first = launch(LIB);
        let composed = *first.get(0, id(2), &[]).unwrap();
        assert!(first.composer.contains_module("openhl::lib"));
        assert_eq!(counts(), (before.0, before.1 + 1, before.2));
        assert_eq!(files(&dir).len(), 1);

        let mut second = launch(LIB);
        assert_eq!(*second.get(0, id(2), &[]).unwrap(), composed);
        assert!(!second.composer.contains_module("openhl::lib"), "a stored module needs no composition");
        assert_eq!(counts(), (before.0 + 1, before.1 + 1, before.2));

        // Other defs: another module, composed and stored beside the first.
        second.get(0, id(2), &["WARM".into()]).unwrap();
        assert!(second.composer.contains_module("openhl::lib"));
        assert_eq!(counts(), (before.0 + 1, before.1 + 2, before.2));
        // The same defs in another order, with a redundant one: the module already stored.
        let mut third = launch(LIB);
        third.get(0, id(2), &[ShaderDefVal::Bool("X".into(), false), "WARM".into()]).unwrap();
        let after_x = counts();
        let mut fourth = launch(LIB);
        fourth.get(0, id(2), &["WARM".into(), ShaderDefVal::Bool("X".into(), false)]).unwrap();
        assert_eq!(counts(), (after_x.0 + 1, after_x.1, after_x.2));

        // An import whose source changed (only a comment): composed again, not read.
        let mut edited = launch(&LIB.replace("return c;", "return c; // same result"));
        let stored = counts();
        edited.get(0, id(2), &[]).unwrap();
        assert_eq!(counts(), (stored.0, stored.1 + 1, stored.2));

        // A shader replaced during the session is hashed again.
        let mut reloaded = launch(LIB);
        reloaded.get(0, id(2), &[]).unwrap();
        reloaded.set_shader(id(1), Shader::from_wgsl(LIB.replace("return c;", "return c * 0.5;"), "lib.wgsl"));
        let stored = counts();
        reloaded.get(0, id(2), &[]).unwrap();
        assert_eq!(counts(), (stored.0, stored.1 + 1, stored.2));
        empty(&dir);
    }

    /// A truncated or altered file, and a module the renderer refuses, fall back to composition.
    #[test]
    fn a_bad_file_is_composed_again() {
        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        let dir = folder();
        empty(&dir);
        let composed = *launch(LIB).get(0, id(2), &[]).unwrap();
        let file = files(&dir).pop().expect("one module stored");
        let whole = std::fs::read(&file).unwrap();

        for damaged in [whole[..whole.len() / 2].to_vec(), Vec::new(), whole.iter().map(|b| b ^ 0x55).collect()] {
            std::fs::write(&file, &damaged).unwrap();
            let before = counts();
            let mut cache = launch(LIB);
            assert_eq!(*cache.get(0, id(2), &[]).unwrap(), composed);
            assert!(cache.composer.contains_module("openhl::lib"));
            assert_eq!(counts(), (before.0, before.1 + 1, before.2 + 1));
            assert_eq!(std::fs::read(&file).unwrap(), whole, "the file is written again, whole");
        }

        // A sound file whose module the renderer refuses: deleted, composed, loaded again.
        let (before, loaded) = (counts(), LOADED.load(Relaxed));
        REFUSE_NEXT.store(true, Relaxed);
        let mut cache = launch(LIB);
        assert_eq!(*cache.get(0, id(2), &[]).unwrap(), composed);
        assert_eq!(LOADED.load(Relaxed), loaded + 2);
        assert_eq!(counts(), (before.0, before.1 + 1, before.2 + 1));
        // A refusal of a module composed just now is still the caller's error.
        REFUSE_NEXT.store(true, Relaxed);
        assert!(matches!(cache.get(0, id(2), &["WARM".into()]), Err(ShaderCacheError::CreateShaderModule(_))));
        // A shader whose import has not arrived is not looked up at all.
        let mut waiting = ShaderCache::new((), Features::empty(), DownlevelFlags::empty(), load_module);
        waiting.set_shader(id(2), Shader::from_wgsl(MAIN, "main.wgsl"));
        assert!(matches!(waiting.get(0, id(2), &[]), Err(ShaderCacheError::ShaderImportNotYetAvailable)));
        empty(&dir);
        let _ = std::fs::remove_dir(&dir);
    }
}
