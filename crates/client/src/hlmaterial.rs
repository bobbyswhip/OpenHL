//! Hogwarts Legacy materials for converted glbs.
//!
//! hlconv writes empty glTF materials whose names are the UE material-instance
//! names; the real data is in `<MI name>.json` (merged texture/scalar/vector
//! parameters + parent chain) next to `<texture>.png` files with `.json`
//! sidecars. This module:
//!
//! - **Mesh cleanup (generic, at load):** a glTF extension handler rebuilds every
//!   primitive without `COLOR_0` (UE vertex colours are masks, and Bevy would
//!   multiply albedo by them) and without the padding `TEXCOORD_2..7`, and
//!   regenerates tangents with mikktspace (hlconv's tangent `w` is always +1, so
//!   mirrored-UV halves would light inside-out). Meshes the handler skipped
//!   (morph targets) get the same cleanup after spawn.
//! - **Materials:** each spawned mesh with a `GltfMaterialName` gets a
//!   `StandardMaterial` built from that name's JSON. UE parameters are mapped to
//!   PBR by parameter name and texture suffix; packed masks are repacked into
//!   Bevy's layout; hair, eyes and heads (which UE composites in the shader) are
//!   baked into an albedo texture on a background task. Every material logs what
//!   mapped and what did not.
//!
//! Textures come in two cache generations, reached through per-directory asset
//! sources (`hlmatN://`):
//!
//! - **GPU-ready (current hlconv): `<texture>.ktx2`.** The game's own BCn blocks
//!   and full mip chain, plus hlconv's offline variants for anything Bevy can't
//!   sample as-is (`<tex>__orm` = packed mask in Bevy's R=AO/G=rough/B=metal
//!   layout, `<tex>__ao`, `<tex>__alpha`) and per-material composites
//!   (`<material>__hair|__eye|__head`). These are streamed by [`crate::texstream`]
//!   (mip tail first, then the chain the on-screen use needs, inside a texture pool)
//!   and assigned untouched: no CPU decode, bake or mip build. BC5 normal maps use
//!   Bevy's two-channel path (Z reconstructed in the shader).
//! - **Legacy PNG caches: `<texture>.png`.** Decoded as raw (non-sRGB) bytes,
//!   repacked/baked on a background task, and uploaded as RGBA8 with a CPU-built
//!   mip chain. Used only when no `.ktx2` exists for a texture.
//!
//! GPU-ready textures stream up to full resolution unless an explicit cap is set
//! ([`add_dir`]); legacy PNG textures of level dirs default to a 1024 px cap.

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments)]

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use bevy::{
    asset::{LoadContext, RenderAssetUsages, io::AssetSourceBuilder},
    gltf::{
        GltfLoaderSettings, GltfMaterialName,
        extensions::{ErasedGltfExtensionHandler, GltfExtensionHandler, GltfExtensionHandlers},
        vertex_attributes::convert_attribute,
    },
    image::{ImageAddressMode, ImageLoaderSettings, ImageSampler, ImageSamplerDescriptor},
    mesh::{Indices, MeshVertexAttribute, PrimitiveTopology},
    platform::collections::HashMap as BevyHashMap,
    prelude::*,
    render::render_resource::{Extent3d, TextureDimension, TextureFormat},
    tasks::{AsyncComputeTaskPool, ConditionalSendFuture, Task, block_on},
};
use serde_json::Value;

#[cfg(not(target_arch = "wasm32"))]
use crate::texstream;

/// HL material families `StandardMaterial` can't express (decals, glass/windows, water
/// meshes, waterfalls) and HL helper geometry that is hidden at rest — docs/design/visuals.md "HL material families".
#[cfg(not(target_arch = "wasm32"))]
pub mod surfaces;
#[cfg(not(target_arch = "wasm32"))]
use surfaces::{SurfaceParams, SurfaceSpec, SurfaceSpecs};

/// WP-A: HL's layered / adjusted environment masters (Basic adjusters, detail, moss, 2–3 layer
/// blends) as a bindless `StandardMaterial` extension — docs/research/render-gap-analysis.md §2.1.
#[cfg(not(target_arch = "wasm32"))]
pub mod layers;
#[cfg(not(target_arch = "wasm32"))]
use layers::LayerSpecs;
/// wasm32 (the character viewer): no layered materials.
#[cfg(target_arch = "wasm32")]
#[derive(Resource, Default)]
struct LayerSpecs;

/// `openhl::cloth` (`hlmaterial/cloth_lib.wgsl`): UE's ClothBxDF sheen lobe, shared by the world
/// cloth materials and WP-D's avatar shader. Registered on every target (the web viewer's avatar
/// shader imports it too).
pub const CLOTH_LIB: Handle<Shader> = bevy::asset::uuid_handle!("d96be3b9-305c-4a7f-afd8-a8796f2daac2");

/// wasm32 (the character viewer): no special surfaces.
#[cfg(target_arch = "wasm32")]
#[derive(Resource, Default)]
struct SurfaceSpecs;
#[cfg(target_arch = "wasm32")]
impl SurfaceSpecs {
    fn hidden(&self, _: &str) -> bool {
        false
    }
}

// ---------------------------------------------------------------------------
// Setup
// ---------------------------------------------------------------------------

/// Registers one asset source per material directory. Must run before
/// `DefaultPlugins` (the asset plugin reads sources when it builds). Returns the
/// plugin to add after `DefaultPlugins`.
#[cfg(not(target_arch = "wasm32"))]
pub fn register_sources(app: &mut App, dirs: &[PathBuf]) -> HlMaterialPlugin {
    let mut out = vec![];
    for (i, d) in dirs.iter().enumerate() {
        let name = format!("hlmat{i}");
        // (rc163-mem2: whole-file reads, `world::filesrc`.)
        app.register_asset_source(name.clone(), crate::world::filesrc::source(d));
        out.push((format!("{name}://"), d.clone()));
    }
    HlMaterialPlugin { dirs: out }
}

/// Default search dirs for a mesh file: `<glb dir>\materials`, then `<glb dir>\raw`.
#[cfg(not(target_arch = "wasm32"))]
pub fn default_dirs(mesh: &Path) -> Vec<PathBuf> {
    let Some(dir) = std::path::absolute(mesh).ok().and_then(|p| p.parent().map(Path::to_path_buf)) else {
        return vec![];
    };
    ["materials", "raw"].iter().map(|s| dir.join(s)).filter(|d| d.is_dir()).collect()
}

pub struct HlMaterialPlugin {
    /// (asset path prefix, directory), in lookup priority order.
    dirs: Vec<(String, PathBuf)>,
    /// wasm32 only (docs/design/web-client.md): the browser can't `std::fs::read_dir`
    /// a fetched/File-System-Access root, so its file list and JSON sidecar text are
    /// gathered up front (one manifest fetch + the `.json` files) and handed in here
    /// instead of discovered by scanning disk.
    #[cfg(target_arch = "wasm32")]
    wasm_manifest: Option<WasmManifest>,
}

/// wasm32 only: see [`HlMaterialPlugin::wasm_manifest`] / [`register_sources_wasm`].
#[cfg(target_arch = "wasm32")]
pub struct WasmManifest {
    /// File names present in `dirs[0]` (the single material dir the web viewer uses).
    pub names: Vec<String>,
    /// Lowercased file stem -> raw `.json` text, pre-fetched for every `.json` in `names`.
    pub json_text: HashMap<String, String>,
}

impl Plugin for HlMaterialPlugin {
    fn build(&self, app: &mut App) {
        // `write_blocking` (async-lock) is unavailable on wasm32 (nothing to block on in a
        // single-threaded runtime); `try_write` is the same uncontended lock at plugin-build
        // time on every target.
        app.world()
            .resource::<GltfExtensionHandlers>()
            .0
            .try_write()
            .expect("uncontended at plugin build time")
            .push(Box::new(PrimitiveCleanup::default()));
        #[cfg_attr(not(target_arch = "wasm32"), allow(unused_mut))]
        let mut lib = Library::index(&self.dirs);
        #[cfg(target_arch = "wasm32")]
        if let Some(m) = &self.wasm_manifest
            && let Some((prefix, dir)) = self.dirs.first()
        {
            lib.index_manifest(prefix.clone(), dir.clone(), &m.names);
            lib.json_text = m.json_text.clone();
        }
        app.insert_resource(lib).init_resource::<Progress>();
        if let Err(e) = app.world_mut().resource_mut::<Assets<Shader>>().insert(&CLOTH_LIB, Shader::from_wgsl(include_str!("hlmaterial/cloth_lib.wgsl"), "openhl/hlmaterial/cloth_lib.wgsl")) {
            error!("hlmaterial: could not register the cloth library: {e}");
        }
        #[cfg(not(target_arch = "wasm32"))]
        layers::build(app);
        #[cfg(target_arch = "wasm32")]
        app.init_resource::<LayerSpecs>();
        app.add_plugins(crate::meshmem::MeshMemPlugin);
        #[cfg(not(target_arch = "wasm32"))]
        app.add_plugins(texstream::TexStreamPlugin)
            .add_systems(Update, (apply_materials, painting_canvases, run_jobs, poll_exports).chain().before(texstream::TexStreamSystems))
            .add_systems(PostUpdate, keep_hidden.before(bevy::camera::visibility::VisibilitySystems::CheckVisibility));
        #[cfg(not(target_arch = "wasm32"))]
        surfaces::build(app);
        #[cfg(target_arch = "wasm32")]
        app.init_resource::<SurfaceSpecs>()
            .add_systems(Update, (apply_materials, run_jobs).chain())
            .add_systems(PostUpdate, keep_hidden.before(bevy::camera::visibility::VisibilitySystems::CheckVisibility));
    }
}

/// wasm32 only: like [`register_sources`], but for the single material directory the
/// character viewer needs, indexed from a pre-fetched [`WasmManifest`] instead of
/// `std::fs::read_dir` (see [`HlMaterialPlugin::wasm_manifest`]).
#[cfg(target_arch = "wasm32")]
pub fn register_sources_wasm(app: &mut App, dir: PathBuf, manifest: WasmManifest) -> HlMaterialPlugin {
    let name = "hlmat0".to_string();
    app.register_asset_source(name.clone(), AssetSourceBuilder::platform_default(&dir.to_string_lossy(), None));
    HlMaterialPlugin { dirs: vec![(format!("{name}://"), dir)], wasm_manifest: Some(manifest) }
}

/// wasm32 only: like [`register_sources_wasm`], but the material directory is read
/// through a picked File System Access handle (docs/design/web-client.md's
/// production path) instead of an HTTP root — same manifest-driven [`Library`],
/// different byte source underneath.
#[cfg(target_arch = "wasm32")]
pub fn register_sources_wasm_fsa(app: &mut App, dir: web_sys::FileSystemDirectoryHandle, manifest: WasmManifest) -> HlMaterialPlugin {
    let name = "hlmat0".to_string();
    let reader = crate::fsa::FsaAssetReader::new(dir);
    app.register_asset_source(name.clone(), AssetSourceBuilder::new(move || Box::new(reader.clone())));
    // No native path backs an FSA source; the dir field is display/log-only there.
    HlMaterialPlugin { dirs: vec![(format!("{name}://"), PathBuf::new())], wasm_manifest: Some(manifest) }
}

/// Default size cap for legacy PNG textures of level dirs: they upload as RGBA8,
/// and the courtyard's ~1000 textures would need ~24 GiB at full size.
pub const LEGACY_PNG_LEVEL_CAP: u32 = 1024;

/// Adds a material directory at runtime (e.g. a level's `materials/`), at the
/// lowest lookup priority. `asset_prefix` is how the asset server reaches files in
/// it: an already registered source plus sub path, e.g. `"hlworld0://courtyard/materials/"`.
/// `max_texture` caps the textures of materials whose JSON comes from this dir
/// (whole top mip levels are dropped): `None` = GPU-ready (KTX2) textures at full
/// size, legacy PNG ones at [`LEGACY_PNG_LEVEL_CAP`]; `Some(0)` = no cap at all;
/// `Some(n)` = at most `n` pixels per side for both.
/// Returns the number of material JSON files the library knows afterwards.
/// Requires [`HlMaterialPlugin`].
pub fn add_dir(world: &mut World, asset_prefix: impl Into<String>, dir: &Path, max_texture: Option<u32>) -> usize {
    let mut lib = world.resource_mut::<Library>();
    // A background scan (`scan_dir_background`) already listed this dir: classify its queue
    // instead of listing the dir here on the main thread.
    let scanned = KNOWN.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|k| k.contains_key(&dir_key(dir)));
    if !lib.dirs.iter().any(|(_, d)| d == dir) {
        if scanned {
            lib.dirs.push((asset_prefix.into(), dir.to_path_buf()));
            lib.drain_pending();
        } else {
            lib.index_dir(asset_prefix.into(), dir.to_path_buf());
        }
        let i = lib.dirs.len() - 1;
        lib.caps.resize(i + 1, DirCap::default());
        lib.caps[i] = match max_texture {
            None => DirCap { gpu: None, png: Some(LEGACY_PNG_LEVEL_CAP), face: false },
            Some(0) => DirCap::default(),
            Some(n) => DirCap { gpu: Some(n), png: Some(n), face: false },
        };
        info!(
            "hlmaterial: added {} ({} json, {} ktx2, {} png known; texture cap {:?})",
            dir.display(),
            lib.json.len(),
            lib.ktx.len(),
            lib.png.len(),
            lib.caps[i]
        );
    } else if scanned {
        // Already known: files written since (the `--direct` runtime path converts
        // materials/textures on demand) were queued by the tier's background scan.
        lib.drain_pending();
    } else if let Some(i) = lib.dirs.iter().position(|(_, d)| d == dir) {
        // Already known: pick up files written since (the `--direct` runtime path converts
        // materials/textures on demand, after the first tier indexed the dir).
        if let Ok(rd) = std::fs::read_dir(dir) {
            let names: Vec<String> = rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
            lib.classify(i, names.into_iter());
        }
    }
    lib.json.len()
}

/// Drops the library's own references to built materials and GPU-ready textures
/// that nothing else holds any more (e.g. after the world streamer unloaded tiers),
/// so their memory is freed. A released material is rebuilt on next use. Returns
/// (materials, textures) released; textures only become unreferenced once their
/// materials are gone, so call it again a few frames later.
pub fn release_unused(world: &mut World) -> (usize, usize) {
    fn unshared<A: Asset>(h: &Handle<A>) -> bool {
        matches!(h, Handle::Strong(a) if std::sync::Arc::strong_count(a) == 1)
    }
    let mut lib = world.resource_mut::<Library>();
    let m0 = lib.built.len();
    lib.built.retain(|_, h| !unshared(h));
    let m = m0 - lib.built.len();
    // GPU-ready textures belong to the streamer (native only; see `Job::tex`).
    #[cfg(not(target_arch = "wasm32"))]
    let t = world.get_resource_mut::<texstream::TexStream>().map_or(0, |mut s| s.release_unused());
    #[cfg(target_arch = "wasm32")]
    let t = 0;
    (m, t)
}

/// RAM census (`OPENHL_RAM_CENSUS`): the materials the library holds by name.
pub fn built_material_ids(world: &World) -> std::collections::HashSet<AssetId<StandardMaterial>> {
    world.get_resource::<Library>().map(|l| l.built.values().map(Handle::id).collect()).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Background prefetch (world streaming: no file IO on the main thread)
// ---------------------------------------------------------------------------

/// File names per material dir the library already knows or has queued (lowercase dir path).
static KNOWN: std::sync::Mutex<Option<HashMap<String, HashSet<String>>>> = std::sync::Mutex::new(None);
/// Files found by background scans, not yet classified by the library: (dir, file name).
static PENDING: std::sync::Mutex<Vec<(PathBuf, String)>> = std::sync::Mutex::new(Vec::new());
/// Prefetched JSON text by lowercase full path, and its total bytes.
type JsonCache = (HashMap<String, std::sync::Arc<str>>, usize);
/// JSON text read ahead on background tasks (see [`prefetch_json`]).
static JSON_CACHE: std::sync::Mutex<Option<JsonCache>> = std::sync::Mutex::new(None);
/// Prefetched JSON kept at most (bytes of text); the whole cache is dropped past it (misses read the disk).
const JSON_CACHE_MAX_BYTES: usize = 48 << 20;

/// rc90 light: `MF_Virtual_Texturing_Terrain_Blend` parameters of generically mapped instances that turn
/// it on, by material name (lowercase), for grass-placed meshes (`terrain::grass`). The Forbidden
/// Forest's moss mounds (`MI_MossMounds_01_A`, master `MM_MossLayered`: `Use_Virtual_Texturing_Terrain_Blend`
/// on) are landscape grass; drawn as their own moss green they sat 3-4 stops over the forest floor at
/// night and set the eye by how much moss was in front of the camera (owner's rc89 video).
static TERRAIN_BLEND: std::sync::LazyLock<std::sync::Mutex<HashMap<String, [f32; 7]>>> = std::sync::LazyLock::new(Default::default);

/// See [`TERRAIN_BLEND`]: `[Distance_Near, Distance_Far (m), Z_Offset_Near, Z_Offset_Far, Z_Contrast,
/// Value_Blend_Offset, Value_Blend_Range (m)]`, as `hlmaterial::layers::terrain_blend` reads them.
pub fn terrain_blend_params(name: &str) -> Option<[f32; 7]> {
    TERRAIN_BLEND.lock().ok()?.get(&name.to_ascii_lowercase()).copied()
}

/// An instance's terrain blend, when its switches turn it on (as `layers::terrain_blend`: on, not the
/// Sanctuary RVT, not Epic-only).
fn terrain_blend_of(m: &MatJson) -> Option<[f32; 7]> {
    if !m.switch("Use_Virtual_Texturing_Terrain_Blend").unwrap_or(false) || m.switch("Sanctuary/Overland").unwrap_or(true) || m.switch("Virtual_Texturing_Only_On_Epic_Settings").unwrap_or(false) {
        return None;
    }
    let s = |k: &str, d: f32| m.scalar(k).unwrap_or(d);
    Some([
        s("VirtualTextureMask_Distance_Near", 50.0) * 0.01,
        s("VirtualTextureMask_Distance_Far", 50.0) * 0.01,
        s("VirtualTextureMask_Z_Offset_Near", -0.25),
        s("VirtualTextureMask_Z_Offset_Far", 1.0),
        s("VirtualTextureMask_Z_Contrast", 1.0),
        s("VirtualTexture_Value_Blend_Offset", -3000.0) * 0.01,
        s("VirtualTexture_Value_Blend_Range", 7500.0) * 0.01,
    ])
}

/// rc90 light (owner's forest video): the albedo of an instance that leaves its master's `Base color`
/// sample at the graph's default. `MM_Moss_Fresnel_Fade` (the Creator Kit graph: TextureSampleParameter2D
/// `Base color`, default `T_MossCluster_Cards_01_D`, times the `Tint` vector) is the moss shell on the
/// Forbidden Forest's moss clumps (`SM_Mossclump_01/02`, landscape grass). `MI_Moss_Fresnel_Fade` sets no
/// `Base color`, so the generic mapping drew its HDR `Tint` (1.12, 2.0, 0.17) alone as the albedo
/// (clamped to ~1 in green, the forest floor is ~0.05) and took its opacity from the season noise mask:
/// each clump sat 3-4 stops over the floor at night and set the eye by how much moss was in view.
/// `OPENHL_MOSS_FRESNEL_ALBEDO=0`: as before. The season swatch recolour (`Use_Foliage_Swatch_Painting`)
/// is not applied (hlconv's foliage pass skips swatch materials without their own base texture).
fn master_default_albedo(m: &MatJson) -> Option<String> {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| !std::env::var("OPENHL_MOSS_FRESNEL_ALBEDO").is_ok_and(|v| v.trim() == "0" || v.eq_ignore_ascii_case("off"))) {
        return None;
    }
    let default = match m.master() {
        "MM_Moss_Fresnel_Fade" => "T_MossCluster_Cards_01_D",
        _ => return None,
    };
    m.referenced_paths.iter().find(|p| leaf(p).eq_ignore_ascii_case(default)).cloned()
}

fn dir_key(dir: &Path) -> String {
    dir.to_string_lossy().to_lowercase()
}

/// Background (the tier loader's parse task): lists `dir` and queues the files the library
/// doesn't know yet, so the main thread never lists a 30k-file materials pool (the
/// `--direct` runtime world converts materials on demand, so the pool grows while playing).
/// [`add_dir`] classifies the queue.
pub fn scan_dir_background(dir: &Path) {
    // Every tier parse calls this for the world's one shared pool (32k files: 17 ms a listing on a
    // fast disk, and each of the first load's ~670 tiers paid it on the 3 parse threads of the 1.0.8
    // laptop). A dir whose modification time has not moved since its last listing holds no new file.
    let key = dir_key(dir);
    let stamp = std::fs::metadata(dir).and_then(|m| m.modified()).ok();
    if scan_memo() && scan_unchanged(SCANNED.lock().unwrap_or_else(|e| e.into_inner()).get(&key).copied(), stamp) {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let names: Vec<String> = rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    {
        let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
        let set = known.get_or_insert_with(HashMap::new).entry(key.clone()).or_default();
        let fresh: Vec<(PathBuf, String)> = names.into_iter().filter(|n| set.insert(n.to_lowercase())).map(|n| (dir.to_path_buf(), n)).collect();
        if !fresh.is_empty() {
            PENDING.lock().unwrap_or_else(|e| e.into_inner()).extend(fresh);
        }
    }
    // Remembered only once the stamp is older than any file system's timestamp step (FAT: 2 s), so a
    // file written in the same step as the listing is never missed: a dir still being written to
    // (a first run converting materials) is listed on every call, as before.
    if let Some(s) = stamp.filter(|s| scan_settled(*s, std::time::SystemTime::now())) {
        SCANNED.lock().unwrap_or_else(|e| e.into_inner()).insert(key, s);
    }
}

/// The dir was listed at this very modification time: nothing was added since.
fn scan_unchanged(listed_at: Option<std::time::SystemTime>, stamp: Option<std::time::SystemTime>) -> bool {
    stamp.is_some() && listed_at == stamp
}

/// A listing made `now` of a dir last modified at `stamp` saw everything written under that stamp.
fn scan_settled(stamp: std::time::SystemTime, now: std::time::SystemTime) -> bool {
    now.duration_since(stamp).is_ok_and(|age| age.as_secs_f32() > SCAN_SETTLED_S)
}

#[cfg(test)]
mod scan_memo_tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    /// A dir is listed again whenever its modification time moved, and its listing is remembered
    /// only once that time is older than a timestamp step.
    #[test]
    fn a_dir_is_listed_again_only_after_it_changed() {
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        assert!(!scan_unchanged(None, Some(t)), "never listed");
        assert!(scan_unchanged(Some(t), Some(t)));
        assert!(!scan_unchanged(Some(t), Some(t + Duration::from_millis(1))), "a file was added");
        assert!(!scan_unchanged(Some(t), None), "no modification time: always listed");
        assert!(!scan_settled(t, t + Duration::from_secs(1)), "written in the listing's own timestamp step");
        assert!(scan_settled(t, t + Duration::from_secs(4)));
        assert!(!scan_settled(t, t - Duration::from_secs(4)), "a clock that went back");
    }

    /// A file written right after a listing is found by the next one (the fresh dir is not remembered).
    #[test]
    fn a_file_added_after_a_listing_is_queued() {
        let dir = std::env::temp_dir().join(format!("openhl-scan-memo-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("MI_First.json"), "{}").unwrap();
        scan_dir_background(&dir);
        std::fs::write(dir.join("MI_Second.json"), "{}").unwrap();
        scan_dir_background(&dir);
        let known = |n: &str| KNOWN.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|k| k.get(&dir_key(&dir))).is_some_and(|s| s.contains(n));
        assert!(known("mi_first.json") && known("mi_second.json"));
        PENDING.lock().unwrap_or_else(|e| e.into_inner()).retain(|(d, _)| d != &dir);
        let _ = std::fs::remove_file(dir.join("MI_First.json"));
        let _ = std::fs::remove_file(dir.join("MI_Second.json"));
        let _ = std::fs::remove_dir(&dir);
    }
}

/// Each material dir's modification time at its last full listing ([`scan_dir_background`]).
static SCANNED: std::sync::LazyLock<std::sync::Mutex<HashMap<String, std::time::SystemTime>>> = std::sync::LazyLock::new(Default::default);
/// A dir modified more recently than this is listed again on the next call (s).
const SCAN_SETTLED_S: f32 = 3.0;

/// `OPENHL_MATERIAL_SCAN_MEMO=0`: every tier parse lists its material dirs (1.0.8).
fn scan_memo() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_MATERIAL_SCAN_MEMO").is_ok_and(|v| v.trim() == "0"))
}

/// Files the native decoders wrote into a material dir after the library indexed it (a mesh's
/// material JSONs, a texture exported on demand — `skel_native`): (dir, file name).
#[cfg(not(target_arch = "wasm32"))]
static NOTED: std::sync::Mutex<Vec<(PathBuf, String)>> = std::sync::Mutex::new(Vec::new());

/// Tells the library about files just written into `dir` (any thread). They are classified
/// before the next material is built, so a mesh whose glb was served after its material JSONs
/// were written always finds them.
#[cfg(not(target_arch = "wasm32"))]
pub fn note_files(dir: &Path, files: &[String]) {
    NOTED.lock().unwrap_or_else(|e| e.into_inner()).extend(files.iter().map(|f| (dir.to_path_buf(), f.clone())));
}

fn cache_json(path: &Path) -> Option<std::sync::Arc<str>> {
    let key = path.to_string_lossy().to_lowercase();
    if let Some(t) = JSON_CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|c| c.0.get(&key).cloned()) {
        return Some(t);
    }
    let text: std::sync::Arc<str> = std::fs::read_to_string(path).ok()?.into();
    let mut c = JSON_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let (map, bytes) = c.get_or_insert_with(|| (HashMap::new(), 0));
    if *bytes > JSON_CACHE_MAX_BYTES {
        map.clear();
        *bytes = 0;
    }
    *bytes += text.len();
    map.insert(key, text.clone());
    Some(text)
}

/// Background: reads the JSON [`build_material`] will need for `names` (material JSON,
/// texture sidecars, the per-material bake / foliage sidecars) into a cache, so building
/// a material on the main thread costs no disk IO (UE loads a level's material
/// packages on the async loading thread the same way).
pub fn prefetch_json<'a>(mat_dir: &Path, names: impl Iterator<Item = &'a str>) {
    let mut seen: HashSet<String> = HashSet::new();
    for n in names {
        if !seen.insert(n.to_lowercase()) {
            continue;
        }
        let Some(text) = cache_json(&mat_dir.join(format!("{n}.json"))) else { continue };
        for kind in ["foliage", "imposter", "season", "head", "hair", "eye"] {
            let p = mat_dir.join(format!("{n}__{kind}.json"));
            if p.is_file() {
                cache_json(&p);
            }
        }
        let Ok(v) = serde_json::from_str::<Value>(&text) else { continue };
        let Some(texs) = v.get("textures").and_then(Value::as_object) else { continue };
        for t in texs.values() {
            let Some(p) = t.get("texture").and_then(Value::as_str) else { continue };
            let l = leaf(p);
            if !seen.insert(l.to_lowercase()) {
                continue;
            }
            for suffix in ["", "__orm", "__ao", "__alpha"] {
                let p = mat_dir.join(format!("{l}{suffix}.json"));
                if suffix.is_empty() || p.is_file() {
                    cache_json(&p);
                }
            }
        }
    }
}

/// Material work still in flight; the viewer waits for it before screenshots.
#[derive(Resource, Default)]
pub struct Progress {
    pub pending: usize,
    /// Materials with a texture job outstanding.
    pub waiting: HashSet<AssetId<StandardMaterial>>,
    /// The same, by material name (the world streamer's door check: a room counts as
    /// streamed in only once its materials have their first textures on the GPU).
    pub waiting_names: HashSet<String>,
    /// `Time::elapsed_secs` of the last job finishing (or starting).
    pub last_change: f32,
}

// ---------------------------------------------------------------------------
// Mesh cleanup
// ---------------------------------------------------------------------------

/// glTF extension handler: rebuilds every (non-morph-target) primitive without
/// vertex colours or padding UV sets, with mikktspace tangents. The retangent
/// step runs unconditionally (not only when an attribute needs dropping):
/// hlconv's exported tangent `w` is always +1, so a mesh with a mirrored UV
/// shell but no vertex colours / extra UV sets would otherwise never get
/// retangented, and its mirrored half lights inside-out (bright, washed-out
/// patches — seen on rug/robe cloth and on head/neck seams).
#[derive(Clone, Default)]
struct PrimitiveCleanup {
    /// The loader was asked to rotate meshes; we can't reproduce that, so we skip.
    rotate_meshes: bool,
}

/// Attributes hlconv writes that we drop: vertex colours other than the first (UE masks; the
/// first one is kept as [`layers::ATTRIBUTE_HL_VC`], see [`keep_vertex_colors`]) and UV sets past 1.
fn dropped_attribute(semantic: &str) -> bool {
    if semantic.starts_with("COLOR_") {
        return !(semantic == "COLOR_0" && keep_vertex_colors());
    }
    semantic.strip_prefix("TEXCOORD_").and_then(|n| n.parse::<u32>().ok()).is_some_and(|n| n >= 2)
}

/// HL's vertex colours (the layer / moss masks) are kept as `ATTRIBUTE_HL_VC`, never as Bevy's
/// `ATTRIBUTE_COLOR` (a `StandardMaterial` would multiply its albedo by them); only the layers
/// extension reads them. `OPENHL_VERTEX_COLORS=0` drops them as before (A/B).
fn keep_vertex_colors() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| !std::env::var("OPENHL_VERTEX_COLORS").is_ok_and(|v| v == "0"))
    }
    #[cfg(target_arch = "wasm32")]
    false
}

/// glTF `COLOR_0` (any of its component types, as Bevy's converter decoded it) as RGBA8 unorm.
#[cfg(not(target_arch = "wasm32"))]
fn hl_vertex_colors(values: bevy::mesh::VertexAttributeValues) -> Option<bevy::mesh::VertexAttributeValues> {
    use bevy::mesh::VertexAttributeValues as V;
    let q = |x: f32| (x.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    let out: Vec<[u8; 4]> = match values {
        V::Float32x4(v) => v.into_iter().map(|c| [q(c[0]), q(c[1]), q(c[2]), q(c[3])]).collect(),
        V::Float32x3(v) => v.into_iter().map(|c| [q(c[0]), q(c[1]), q(c[2]), 255]).collect(),
        V::Unorm8x4(v) => v,
        _ => return None,
    };
    Some(V::Unorm8x4(out))
}

impl GltfExtensionHandler for PrimitiveCleanup {
    fn dyn_clone(&self) -> Box<dyn ErasedGltfExtensionHandler> {
        Box::new(self.clone())
    }

    fn on_root(&mut self, _: &mut LoadContext<'_>, _: &bevy::gltf::gltf::Gltf, settings: &GltfLoaderSettings) {
        self.rotate_meshes = settings.convert_coordinates.is_some_and(|c| c.rotate_meshes);
    }

    fn on_gltf_primitive(
        &mut self,
        _: &mut LoadContext<'_>,
        _: &bevy::gltf::gltf::Gltf,
        _: &bevy::gltf::gltf::Mesh,
        primitive: &bevy::gltf::gltf::Primitive,
        buffer_data: &[Vec<u8>],
        custom: &BevyHashMap<Box<str>, MeshVertexAttribute>,
        on_skinned_nodes: bool,
        _: bool,
        user_mesh: &mut Option<Mesh>,
    ) -> impl ConditionalSendFuture<Output = ()> {
        if user_mesh.is_none() && !self.rotate_meshes {
            *user_mesh = rebuild_primitive(primitive, buffer_data, custom, on_skinned_nodes);
        }
        async {}
    }
}

/// `None` = leave the primitive to Bevy's loader (unsupported case).
/// (Also how `meshmem` reads a released pool mesh from its glb again: one code path, same mesh.)
pub(crate) fn rebuild_primitive(
    primitive: &bevy::gltf::gltf::Primitive,
    buffer_data: &[Vec<u8>],
    custom: &BevyHashMap<Box<str>, MeshVertexAttribute>,
    on_skinned_nodes: bool,
) -> Option<Mesh> {
    let triangles = format!("{:?}", primitive.mode()) == "Triangles";
    if !triangles || primitive.morph_targets().len() > 0 {
        return None;
    }
    // Every attribute we keep as-is; `dropped_attribute` ones are stripped below.
    // (Previously this bailed here when nothing needed dropping, which also
    // skipped `retangent` below — see the struct doc.)
    let attrs: Vec<_> = primitive.attributes().collect();
    let buffers: Vec<Vec<u8>> = buffer_data.to_vec();
    let mut mesh = Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::default());
    // HL river surfaces (`MI_River*`): UV set 2 (MM_RiverDefault's MF_FoamMask band, TEXCOORD_2.y)
    // takes UV 1's slot, which the water shader never reads otherwise; without a set 2 the river
    // has no UV 1 at all, so `VERTEX_UVS_B` means "foam band present" (surfaces.wgsl `water`).
    let river_uv2 = primitive.material().name().is_some_and(|n| n.starts_with("MI_River"));
    // (bevy_gltf doesn't re-export `gltf::Semantic`: borrow UV 1's own.)
    let uv1_semantic = attrs.iter().find(|(s, _)| s.to_string() == "TEXCOORD_1").map(|(s, _)| s.clone());
    for (semantic, accessor) in attrs {
        let name = semantic.to_string();
        if river_uv2 && (name == "TEXCOORD_1" || name == "TEXCOORD_2") {
            if name == "TEXCOORD_2"
                && let Some(uv1) = uv1_semantic.clone()
            {
                match convert_attribute(uv1, accessor, &buffers, custom, false) {
                    Ok((attr, values)) => mesh.insert_attribute(attr, values),
                    Err(e) => warn!("{e}"),
                }
            }
            continue;
        }
        if dropped_attribute(&name) {
            continue;
        }
        if (name == "JOINTS_0" || name == "WEIGHTS_0") && !on_skinned_nodes {
            continue;
        }
        match convert_attribute(semantic, accessor, &buffers, custom, false) {
            #[cfg(not(target_arch = "wasm32"))]
            Ok((attr, values)) if attr.id == Mesh::ATTRIBUTE_COLOR.id => {
                if let Some(vc) = hl_vertex_colors(values) {
                    mesh.insert_attribute(layers::ATTRIBUTE_HL_VC, vc);
                }
            }
            Ok((attr, values)) => mesh.insert_attribute(attr, values),
            Err(e) => warn!("{e}"),
        }
    }
    let reader = primitive.reader(|b| Some(buffer_data[b.index()].as_slice()));
    let indices = reader.read_indices()?.into_u32().collect::<Vec<u32>>();
    mesh.insert_indices(Indices::U32(indices));
    // v14 caches write mikktspace tangents at export and flag each such primitive (hlassets
    // export::glb `TANGENTS_KEY`): ~1.4 of the ~2 ms a world glb costs the loader (v18 bench).
    let exported = primitive.extras().as_ref().is_some_and(|x| has_exported_tangents(x.get()));
    if !(exported && mesh.contains_attribute(Mesh::ATTRIBUTE_TANGENT)) || force_retangent() {
        retangent(&mut mesh);
    }
    // Last: UE-style packed formats (snorm frame, exact half UVs; `vpack`, OPENHL_PACKED_VERTICES).
    // Everything above (mikktspace) needs the f32 attributes.
    crate::vpack::pack(&mut mesh);
    Some(mesh)
}

/// The primitive's `extras` say its TANGENT is Bevy's own mikktspace (`{"openhl_tangents": "mikk1"}`).
fn has_exported_tangents(extras: &str) -> bool {
    serde_json::from_str::<Value>(extras).ok().and_then(|v| v.get("openhl_tangents").and_then(|t| t.as_str().map(|s| s == "mikk1"))).unwrap_or(false)
}

/// `OPENHL_RETANGENT=1`: regenerate tangents even where the cache already has them.
fn force_retangent() -> bool {
    static F: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *F.get_or_init(|| std::env::var("OPENHL_RETANGENT").is_ok_and(|v| v == "1"))
}

/// mikktspace tangents; keeps the file's tangents if generation fails.
/// rc93 perf: `OPENHL_MESH_FIX_ASYNC` (see `perf::rc93_switch`). On: a mesh that still needs its
/// after-spawn fix (vertex colours dropped, mikktspace tangents: morph-target heads and the like)
/// gets it on a background task, and the entities drawing it get their material once it lands (a
/// frame or two later). Off (rc92): the fix runs in `apply_materials` on the main thread (14 heads
/// took 265 ms in one frame flying past Hogsmeade; 20-50 ms frames were common).
pub fn mesh_fix_async() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::perf::rc93_switch("OPENHL_MESH_FIX_ASYNC", false))
}

/// rc93: after-spawn mesh fixes in flight, by mesh.
#[derive(Default)]
struct MeshFixJobs(HashMap<AssetId<Mesh>, Task<(Mesh, bool)>>);

/// Whether a mesh still needs [`apply_materials`]' after-spawn fix (the loader's cleanup skipped it).
pub(crate) fn needs_fix(m: &Mesh) -> bool {
    m.contains_attribute(Mesh::ATTRIBUTE_COLOR) || m.has_morph_targets() || (!m.contains_attribute(Mesh::ATTRIBUTE_TANGENT) && m.contains_attribute(Mesh::ATTRIBUTE_NORMAL) && m.contains_attribute(Mesh::ATTRIBUTE_UV_0))
}

/// The after-spawn fix of [`apply_materials`]: vertex colours dropped, tangents regenerated.
/// Returns the mesh and whether it had colours.
fn fix_mesh(mut m: Mesh) -> (Mesh, bool) {
    let had_color = m.contains_attribute(Mesh::ATTRIBUTE_COLOR);
    if had_color {
        m.remove_attribute(Mesh::ATTRIBUTE_COLOR);
    }
    retangent(&mut m);
    (m, had_color)
}

fn retangent(mesh: &mut Mesh) {
    if mesh.contains_attribute(Mesh::ATTRIBUTE_NORMAL)
        && mesh.contains_attribute(Mesh::ATTRIBUTE_UV_0)
        && let Err(e) = mesh.generate_tangents()
    {
        warn!("tangent generation failed ({e}); keeping file tangents");
    }
}

// ---------------------------------------------------------------------------
// Material JSON
// ---------------------------------------------------------------------------

/// The parts of an hlconv material JSON we use.
#[derive(Debug, Default)]
struct MatJson {
    name: String,
    /// Lookup name (= JSON file stem = glTF material name); hlconv's per-material
    /// bakes are `<stem>__<kind>.ktx2`.
    stem: String,
    /// Chain names, child first; the last is the base `Material`.
    chain: Vec<String>,
    blend: String,
    two_sided: bool,
    /// (parameter, texture object name)
    textures: Vec<(String, String)>,
    scalars: Vec<(String, f32)>,
    vectors: Vec<(String, [f32; 4])>,
    /// Textures the base material references internally (not parameters).
    referenced: Vec<String>,
    /// The same, full package paths (runtime export of master-default textures).
    referenced_paths: Vec<String>,
    /// Texture parameter values as full package paths (`textures` keeps leaf names).
    texture_paths: Vec<(String, String)>,
    /// Effective `ShadingModel` (instance override first) and the base `MaterialDomain`.
    shading: String,
    domain: String,
    /// Static switch parameters.
    switches: Vec<(String, bool)>,
}

/// Kit-graph defaults of the texture parameters of masters that the generic mapping renders: an
/// instance that leaves one alone samples the master's own texture in HL. Without them the
/// generic path found no albedo and drew the StandardMaterial default, pure white (v28: trailer QA
/// #3/#9, the far `*_tech` LOD rocks with `MI_OL_CliffRock_B3_New`, which sets no `Albedo_Base`).
const MASTER_TEXTURE_DEFAULTS: &[(&str, &[(&str, &str)])] = &[(
    // Kit graph (niagara_probe kitmat): Albedo_Base / Normal_Base / MROH_Base defaults.
    "MM_CliffRocks_ObjectDistanceBlend_Moss_New",
    &[("Albedo_Base", "T_RockTillable_01_D"), ("Normal_Base", "T_RockTillable_01_N"), ("MROH_Base", "T_RockTillable_01_MROH")],
)];

/// Linear albedo for an opaque world surface whose albedo couldn't be resolved at all (a grey
/// near HL's rock/stone average): a far LOD must never read as a white placeholder.
const NEUTRAL_ALBEDO: f32 = 0.18;

/// Surface multiplier at full opacity for black-tinted wet / grunge decals (wet stone ≈ 0.6 of dry).
const WET_DARKEN: f32 = 0.6;
/// `MP_EnvironmentalGlobals.WindowGroupLightsOffMask` (the collection default; HL's native light
/// rig may change it at runtime): one byte per component, bit n = window light group n is off.
const WINDOW_GROUP_LIGHTS_OFF_MASK: [f32; 4] = [1.0, 0.0, 0.0, 0.0];

fn leaf(path: &str) -> String {
    let last = path.rsplit('/').next().unwrap_or(path);
    last.split('.').next().unwrap_or(last).to_owned()
}

impl MatJson {
    fn parse(v: &Value) -> Option<Self> {
        let chain = v.get("chain")?.as_array()?;
        let mut m = MatJson {
            name: v.get("path").and_then(Value::as_str).map(leaf).unwrap_or_default(),
            ..default()
        };
        let mut blend = None;
        let mut two_sided = None;
        let mut shading = None;
        let mut domain = None;
        for c in chain {
            m.chain.push(c.get("name").and_then(Value::as_str).unwrap_or("?").to_owned());
            // Overrides on an instance win over its parents' settings.
            let ov = c.get("overrides");
            let pick = |key: &str| {
                ov.and_then(|o| o.get(key)).or_else(|| c.get(key)).and_then(|x| match x {
                    Value::String(s) => Some(s.clone()),
                    Value::Bool(b) => Some(b.to_string()),
                    _ => None,
                })
            };
            blend = blend.or_else(|| pick("BlendMode"));
            two_sided = two_sided.or_else(|| pick("TwoSided").filter(|s| !s.is_empty()));
            shading = shading.or_else(|| pick("ShadingModel"));
            domain = domain.or_else(|| pick("MaterialDomain"));
            if let Some(r) = c.get("referenced_textures").and_then(Value::as_array) {
                m.referenced.extend(r.iter().filter_map(Value::as_str).map(leaf));
                m.referenced_paths.extend(r.iter().filter_map(Value::as_str).map(str::to_owned));
            }
        }
        m.shading = shading.unwrap_or_default();
        m.domain = domain.unwrap_or_default();
        for (k, s) in v.get("static_switches").and_then(Value::as_object).into_iter().flatten() {
            if let Some(b) = s.get("value").and_then(Value::as_bool) {
                m.switches.push((k.clone(), b));
            }
        }
        m.blend = blend.unwrap_or_else(|| "BLEND_Opaque".into());
        m.two_sided = two_sided.is_some_and(|s| s.eq_ignore_ascii_case("true"));
        let obj = |k: &str| v.get(k).and_then(Value::as_object).cloned().unwrap_or_default();
        for (k, t) in obj("textures") {
            if let Some(p) = t.get("texture").and_then(Value::as_str) {
                m.textures.push((k.clone(), leaf(p)));
                m.texture_paths.push((k, p.to_owned()));
            }
        }
        for (k, s) in obj("scalars") {
            if let Some(x) = s.get("value").and_then(Value::as_f64) {
                m.scalars.push((k, x as f32));
            }
        }
        for (k, s) in obj("vectors") {
            if let Some(a) = s.get("value").and_then(Value::as_array) {
                let f = |i: usize| a.get(i).and_then(Value::as_f64).unwrap_or(1.0) as f32;
                m.vectors.push((k, [f(0), f(1), f(2), f(3)]));
            }
        }
        m.apply_master_defaults();
        Some(m)
    }

    /// Texture parameters the instance chain leaves at the master's own default (HL samples the
    /// master's texture there; the export writes only overrides). See [`MASTER_TEXTURE_DEFAULTS`].
    fn apply_master_defaults(&mut self) {
        let master = self.master().to_owned();
        let Some((_, defaults)) = MASTER_TEXTURE_DEFAULTS.iter().find(|(m, _)| *m == master) else { return };
        for (param, tex) in *defaults {
            if self.tex(param).is_some() {
                continue;
            }
            // The master's referenced textures hold the full package path; the leaf is enough when absent.
            let path = self.referenced_paths.iter().find(|p| leaf(p).eq_ignore_ascii_case(tex)).cloned().unwrap_or_else(|| (*tex).to_owned());
            self.textures.push(((*param).to_owned(), (*tex).to_owned()));
            self.texture_paths.push(((*param).to_owned(), path));
        }
    }

    fn master(&self) -> &str {
        self.chain.last().map_or("?", String::as_str)
    }
    fn tex(&self, param: &str) -> Option<&str> {
        self.textures.iter().find(|(k, _)| k.eq_ignore_ascii_case(param)).map(|(_, t)| t.as_str())
    }
    fn scalar(&self, param: &str) -> Option<f32> {
        self.scalars.iter().find(|(k, _)| k.eq_ignore_ascii_case(param)).map(|(_, v)| *v)
    }
    fn vector(&self, param: &str) -> Option<[f32; 4]> {
        self.vectors.iter().find(|(k, _)| k.eq_ignore_ascii_case(param)).map(|(_, v)| *v)
    }
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn switch(&self, param: &str) -> Option<bool> {
        self.switches.iter().find(|(k, _)| k.eq_ignore_ascii_case(param)).map(|(_, v)| *v)
    }
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn tex_path(&self, param: &str) -> Option<&str> {
        self.texture_paths.iter().find(|(k, _)| k.eq_ignore_ascii_case(param)).map(|(_, t)| t.as_str())
    }
}

/// Channel letters of a packed mask from its texture suffix, e.g. `T_X_MRO` ->
/// `MRO`, `T_X_SRXO` -> `SRXO`. `None` if the suffix isn't a packed-mask code.
/// `H` (height, e.g. `MROH`, `SROH`, `HRO`) is a channel too: its texture is a packed mask, the
/// height itself is ignored by the plain mapping (layers.wgsl reads it).
fn packed_letters(tex: &str) -> Option<Vec<char>> {
    let suf = tex.rsplit('_').next()?.to_ascii_uppercase();
    let ok = (2..=4).contains(&suf.len())
        && suf.chars().all(|c| "MROASXH".contains(c))
        && (suf.contains('R') || suf.contains('O'))
        && suf != "MSK";
    ok.then(|| suf.chars().collect())
}

// ---------------------------------------------------------------------------
// Library: file index + built materials + jobs
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    Base,
    Normal,
    MetalRough,
    Occlusion,
    /// Also a free slot for `surfaces` (second mask / interior picture / water normals).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    Emissive,
}

/// Turns decoded source textures into one output texture (runs off-thread).
type Op = Box<dyn FnOnce(Vec<Px>) -> Px + Send + Sync>;

enum JobKind {
    /// A GPU-ready `.ktx2` (lowercase stem), streamed by [`texstream`] and
    /// assigned as is once its first mips are on the GPU.
    Gpu { key: String, srgb: bool },
    /// Legacy: decode PNG sources (lowercase stems), run `op` off-thread, upload RGBA8 + mips.
    Bake { srcs: Vec<String>, srgb: bool, op: Option<Op> },
}

struct Job {
    label: String,
    material: Handle<StandardMaterial>,
    slots: Vec<Slot>,
    kind: JobKind,
    /// Source handles, only while the job is active (loads start when it is).
    handles: Vec<Handle<Image>>,
    /// Max output size per side (None = full size).
    max_dim: Option<u32>,
    task: Option<Task<Image>>,
    /// GPU-ready: the streamed texture, once requested.
    #[cfg(not(target_arch = "wasm32"))]
    tex: Option<texstream::TexId>,
    /// Native, [`DirectDirs`] only: the whole KTX2 chain loading through the `AssetServer`.
    #[cfg(not(target_arch = "wasm32"))]
    direct: Option<Handle<Image>>,
    /// wasm32 (docs/design/web-client.md): no [`texstream`] (it needs `std::time::Instant`,
    /// which panics on wasm32-unknown-unknown, and raw partial-file reads); the texture
    /// loads its full KTX2 chain through the ordinary `AssetServer` instead.
    #[cfg(target_arch = "wasm32")]
    tex: Option<Handle<Image>>,
}

impl Job {
    fn srcs(&self) -> &[String] {
        match &self.kind {
            JobKind::Bake { srcs, .. } => srcs,
            JobKind::Gpu { .. } => &[],
        }
    }
}

/// Texture size caps of a material dir (see [`add_dir`]).
#[derive(Clone, Copy, Debug, Default)]
struct DirCap {
    /// GPU-ready textures (the streamer never loads mips above it).
    gpu: Option<u32>,
    /// Legacy PNG bakes.
    png: Option<u32>,
    /// OpenHL texture-protocol pass: the material being built is a character skin / hair / eye
    /// master (`appearance::is_face_master`); its textures join [`Library::face_keys`].
    face: bool,
}

#[derive(Resource)]
struct Library {
    /// (asset path prefix such as `hlmat0://` or `src://sub/dir/`, directory).
    dirs: Vec<(String, PathBuf)>,
    /// lowercase file stem -> (dir index, file name), first dir wins.
    json: HashMap<String, (usize, String)>,
    ktx: HashMap<String, (usize, String)>,
    png: HashMap<String, (usize, String)>,
    built: HashMap<String, Handle<StandardMaterial>>,
    /// [`DirectDirs`] textures loaded capped at `appearance::avatar_tex_max` (key, sRGB), shared
    /// between materials (`AssetServer::add_async` does not dedupe like `load`).
    #[cfg(not(target_arch = "wasm32"))]
    capped: HashMap<(String, bool), Handle<Image>>,
    /// `Time::elapsed_secs` a not-yet-[`built`](Self::built) material was first found not
    /// [`Self::material_ready`] (lowercase name): [`apply_materials`] keeps deferring it until
    /// either it becomes ready or [`READY_GRACE_S`] passes, so a material that genuinely has
    /// no JSON still gets `build_material`'s neutral fallback (once) instead of waiting forever.
    pending_since: HashMap<String, f32>,
    /// Material JSONs (lowercase stems) that appeared after their dir was first indexed (written
    /// on demand with their textures): only these can race [`Self::material_ready`]. A JSON
    /// that was on disk at index time has every exportable texture beside it already, so a
    /// texture it still lacks (UE cube maps such as the windows' `*_HDR`, exported at build
    /// time by `tex_or_export`) will never appear by waiting (audit #7: ~45 window MIs waited
    /// the full grace, 545 warnings, night glow 5 s late).
    late_json: HashSet<String>,
    jobs: Vec<Job>,
    /// PNG texture handles by lowercase stem (one load per texture while any active
    /// job needs it; released after decoding so source pixels don't stay in RAM).
    loaded: HashMap<String, Handle<Image>>,
    /// Texture size caps per dir index (missing = none).
    caps: Vec<DirCap>,
    /// Caps of the material currently being built (set by `build_material`).
    current_cap: DirCap,
    /// wasm32 only (docs/design/web-client.md): lowercase file stem -> raw JSON text,
    /// pre-fetched because the browser can't `std::fs::read_to_string` a sidecar on
    /// demand. Checked before the disk read in [`Self::read_json`]; empty natively.
    json_text: HashMap<String, String>,
    /// Native: texture jobs waiting for a runtime export of a texture the cache doesn't hold
    /// (master-default textures such as the river normal map; see [`Library::tex_or_export`]).
    #[cfg(not(target_arch = "wasm32"))]
    deferred: Vec<Deferred>,
    /// Native: running exports (dir index, files written).
    #[cfg(not(target_arch = "wasm32"))]
    exports: Vec<Task<(usize, Vec<String>)>>,
    /// Native: texture keys a character skin / hair / eye material binds (face normal, SRXO /
    /// ORM, hair masks): streamed at `appearance::face_tex_max` when
    /// `appearance::face_tex_stream` (`OPENHL_AVATAR_FACE_STREAM`), not capped whole chains.
    #[cfg(not(target_arch = "wasm32"))]
    face_keys: HashSet<String>,
}

/// A texture job waiting for its texture to be exported (see [`Library::tex_or_export`]).
#[cfg(not(target_arch = "wasm32"))]
struct Deferred {
    label: String,
    material: Handle<StandardMaterial>,
    slots: Vec<Slot>,
    /// Lowercase leaf name (the KTX2 stem once written).
    key: String,
    srgb: bool,
    since: f32,
}

/// Textures being exported at runtime (lowercase leaf names), so each is exported once.
#[cfg(not(target_arch = "wasm32"))]
static EXPORTING: std::sync::Mutex<Option<HashSet<String>>> = std::sync::Mutex::new(None);

impl Library {
    fn index(dirs: &[(String, PathBuf)]) -> Self {
        let mut lib = Library {
            dirs: vec![],
            json: HashMap::new(),
            ktx: HashMap::new(),
            png: HashMap::new(),
            built: HashMap::new(),
            #[cfg(not(target_arch = "wasm32"))]
            capped: HashMap::new(),
            pending_since: HashMap::new(),
            late_json: HashSet::new(),
            jobs: vec![],
            loaded: HashMap::new(),
            caps: vec![],
            current_cap: DirCap::default(),
            json_text: HashMap::new(),
            #[cfg(not(target_arch = "wasm32"))]
            deferred: vec![],
            #[cfg(not(target_arch = "wasm32"))]
            exports: vec![],
            #[cfg(not(target_arch = "wasm32"))]
            face_keys: HashSet::new(),
        };
        for (prefix, d) in dirs {
            lib.index_dir(prefix.clone(), d.clone());
        }
        info!(
            "hlmaterial: {} dirs, {} json, {} ktx2, {} png ({})",
            lib.dirs.len(),
            lib.json.len(),
            lib.ktx.len(),
            lib.png.len(),
            lib.dirs.iter().map(|(_, d)| d.display().to_string()).collect::<Vec<_>>().join("; ")
        );
        lib
    }

    /// Appends a directory at the lowest priority (earlier dirs win on name clashes).
    fn index_dir(&mut self, prefix: String, d: PathBuf) {
        let i = self.dirs.len();
        if let Ok(rd) = std::fs::read_dir(&d) {
            let names = rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned());
            self.classify(i, names);
        }
        self.dirs.push((prefix, d));
    }

    /// Classifies the files background scans queued for dirs the library has (see
    /// [`scan_dir_background`]); files of dirs not added yet stay queued.
    fn drain_pending(&mut self) {
        let mut q = PENDING.lock().unwrap_or_else(|e| e.into_inner());
        if q.is_empty() {
            return;
        }
        let mut by_dir: HashMap<usize, Vec<String>> = HashMap::new();
        q.retain(|(d, n)| match self.dirs.iter().position(|(_, x)| x == d) {
            Some(i) => {
                by_dir.entry(i).or_default().push(n.clone());
                false
            }
            None => true,
        });
        drop(q);
        for (i, names) in by_dir {
            self.classify(i, names.into_iter());
        }
    }

    /// Classifies [`note_files`]' queue for the dirs the library has (others stay queued).
    #[cfg(not(target_arch = "wasm32"))]
    fn drain_noted(&mut self) {
        let mut q = NOTED.lock().unwrap_or_else(|e| e.into_inner());
        if q.is_empty() {
            return;
        }
        let mut by_dir: HashMap<usize, Vec<String>> = HashMap::new();
        q.retain(|(d, n)| match self.dirs.iter().position(|(_, x)| x == d) {
            Some(i) => {
                by_dir.entry(i).or_default().push(n.clone());
                false
            }
            None => true,
        });
        drop(q);
        for (i, names) in by_dir {
            self.classify(i, names.into_iter());
        }
    }

    /// wasm32 only: like [`Self::index_dir`], but from a pre-fetched file-name list
    /// (see [`WasmManifest`]) instead of `std::fs::read_dir`.
    #[cfg(target_arch = "wasm32")]
    fn index_manifest(&mut self, prefix: String, d: PathBuf, names: &[String]) {
        let i = self.dirs.len();
        self.classify(i, names.iter().cloned());
        self.dirs.push((prefix, d));
    }

    /// Buckets file names into `json`/`ktx`/`png` by extension, dir index `i`.
    fn classify(&mut self, i: usize, names: impl Iterator<Item = String>) {
        // `index_dir` classifies before pushing the dir: `i < dirs.len()` means a later batch.
        let late = i < self.dirs.len();
        for file in names {
            let p = Path::new(&file);
            let (Some(stem), Some(ext)) = (p.file_stem(), p.extension()) else { continue };
            let key = stem.to_string_lossy().to_lowercase();
            match ext.to_string_lossy().to_lowercase().as_str() {
                "json" => {
                    if late && !self.json.contains_key(&key) {
                        self.late_json.insert(key.clone());
                    }
                    self.json.entry(key).or_insert((i, file))
                }
                "ktx2" => self.ktx.entry(key).or_insert((i, file)),
                "png" => self.png.entry(key).or_insert((i, file)),
                _ => continue,
            };
        }
    }

    fn read_json(&self, stem: &str) -> Option<Value> {
        let key = stem.to_lowercase();
        // wasm32: pre-fetched text (see `json_text`); std::fs has nothing to read.
        if let Some(text) = self.json_text.get(&key) {
            return serde_json::from_str(text).ok();
        }
        let (i, file) = self.json.get(&key)?;
        // Prefetched on a background task when a world tier was parsed (else read now).
        let text = cache_json(&self.dirs[*i].1.join(file))?;
        serde_json::from_str(&text).ok()
    }

    /// Render lead v29: a cached BC1 `..XO` mask (HL's teeth, `T_HUM_Head_Teeth_SRXO`) exported
    /// before its occlusion moved into `__orm` (hlassets `dxt1_ao_slot`) is re-exported once, so
    /// existing caches get the teeth AO too. Native caches only; `OPENHL_STALE_TEXTURES=0` = off.
    fn refresh_if_stale(&self, tex: &str) {
        let Some(v) = self.read_json(tex) else { return };
        if !hlassets::export::texture::sidecar_predates_dxt1_ao(&v) {
            return;
        }
        let Some((i, file)) = self.json.get(&tex.to_lowercase()) else { return };
        let path = self.dirs[*i].1.join(file);
        let Some(dir) = path.parent() else { return };
        if crate::skel_native::ensure_texture(dir, tex) {
            if let Some(c) = JSON_CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                c.0.remove(&path.to_string_lossy().to_lowercase());
            }
            info!("{tex}: re-exported (its cached occlusion variant predated the BC1 X-slot AO)");
        }
    }

    /// A texture exists on disk in either cache generation.
    fn has_tex(&self, tex: &str) -> bool {
        let k = tex.to_lowercase();
        self.ktx.contains_key(&k) || self.png.contains_key(&k)
    }

    /// Whether `name`'s material JSON is known *and* every texture parameter it lists is
    /// itself known (docs/design/portability.md "wand white"): `skel_native::write_materials`
    /// always writes a material's own parameter textures before its JSON, and reports the
    /// whole batch to [`note_files`] together, but that batch only becomes visible here once
    /// [`Self::drain_noted`] classifies it — which can lose a race against the very
    /// `GltfMaterialName` entity the decode unblocked (the mesh glb and the material's files
    /// are produced by the same call, but the mesh's Scene can finish spawning before this
    /// resource's `Update`-scheduled drain runs again). Building a material before that
    /// finishes used to cache "no textures" into [`Library::built`] forever — this lets
    /// [`apply_materials`] defer instead of ever doing that. A material whose textures
    /// (correctly) don't exist on disk at all keeps reporting `false`, but that's harmless:
    /// `build_material`'s own "no material JSON" neutral fallback only ever triggers when
    /// `name` isn't known at all, not when it has unresolved texture parameters, so deferring
    /// here costs nothing once they do exist, and nothing deferred here depends only on
    /// `referenced_textures` fallbacks (those already retry through `tex_or_export`/`deferred`).
    fn material_ready(&self, name: &str) -> bool {
        let Some(v) = self.read_json(name) else { return false };
        if !self.late_json.contains(&name.to_lowercase()) {
            return true;
        }
        let Some(textures) = v.get("textures").and_then(Value::as_object) else { return true };
        textures.values().all(|t| t.get("texture").and_then(Value::as_str).is_none_or(|p| self.has_tex(&leaf(p))))
    }

    /// Lowercase key of a GPU-ready `<stem>.ktx2`, if there is one.
    fn ktx_key(&self, stem: &str) -> Option<String> {
        let k = stem.to_lowercase();
        self.ktx.contains_key(&k).then_some(k)
    }

    /// Texture sidecar flag (`is_normal_map`, `srgb`).
    fn sidecar_flag(&self, tex: &str, key: &str) -> Option<bool> {
        self.read_json(tex)?.get(key)?.as_bool()
    }

    /// Texture sidecar string (`gpu_format`, ...).
    fn sidecar_str(&self, tex: &str, key: &str) -> Option<String> {
        self.read_json(tex)?.get(key)?.as_str().map(str::to_owned)
    }

    /// `<stem>__<kind>.ktx2` (an hlconv per-material bake) when its recorded
    /// sources are exactly `want` (what this module would composite); otherwise
    /// `None`, with a warning if a bake exists but disagrees.
    fn bake_key(&self, stem: &str, kind: &str, want: &[&str]) -> Option<String> {
        let key = self.ktx_key(&format!("{stem}__{kind}"))?;
        let got: Vec<String> = self
            .read_json(&key)
            .and_then(|v| v.get("sources")?.as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(|s| s.as_str().map(str::to_lowercase))
            .collect();
        let want_l: Vec<String> = want.iter().map(|s| s.to_lowercase()).collect();
        if got == want_l {
            Some(key)
        } else {
            warn!("{stem}: ignoring bake {key} (built from {got:?}, this mapping wants {want_l:?})");
            None
        }
    }

    /// A PNG texture source for a legacy job (`None` = no such PNG). Loading starts
    /// only when the job becomes active (see `run_jobs`), so big material sets
    /// stream through memory a few textures at a time.
    fn load(&mut self, _server: &AssetServer, tex: &str) -> Option<String> {
        let key = tex.to_lowercase();
        self.png.contains_key(&key).then_some(key)
    }

    /// File of a GPU-ready texture (`key` from [`Self::ktx_key`]), for the streamer.
    #[cfg(not(target_arch = "wasm32"))]
    fn ktx_path(&self, key: &str) -> Option<PathBuf> {
        let (i, file) = self.ktx.get(key)?;
        Some(self.dirs[*i].1.join(file))
    }

    /// `AssetServer` path (`hlmat0://Foo.ktx2`) of a GPU-ready texture, for a plain
    /// `server.load()` (wasm32: no streamer, see [`Job::tex`]; native: [`DirectDirs`]).
    fn ktx_asset_path(&self, key: &str) -> Option<String> {
        let (i, file) = self.ktx.get(key)?;
        let (prefix, _) = &self.dirs[*i];
        Some(format!("{prefix}{file}"))
    }

    fn start_load(&mut self, server: &AssetServer, key: &str) -> Option<Handle<Image>> {
        let key = key.to_owned();
        if let Some(h) = self.loaded.get(&key) {
            return Some(h.clone());
        }
        let (i, file) = self.png.get(&key)?;
        let path = format!("{}{file}", self.dirs[*i].0);
        let h: Handle<Image> = server
            .load_builder()
            .with_settings(|s: &mut ImageLoaderSettings| {
                s.is_srgb = false; // raw bytes; the output image decides
            })
            .load(path);
        self.loaded.insert(key, h.clone());
        Some(h)
    }

    /// Legacy PNG bake job.
    fn job(&mut self, label: String, material: &Handle<StandardMaterial>, slots: &[Slot], srcs: Vec<String>, srgb: bool, op: Op) {
        self.jobs.push(Job {
            label,
            material: material.clone(),
            slots: slots.to_vec(),
            kind: JobKind::Bake { srcs, srgb, op: Some(op) },
            handles: vec![],
            max_dim: self.current_cap.png,
            task: None,
            tex: None,
            #[cfg(not(target_arch = "wasm32"))]
            direct: None,
        });
    }

    /// GPU-ready texture job (`key` from [`Self::ktx_key`]).
    fn gpu_job(&mut self, label: String, material: &Handle<StandardMaterial>, slots: &[Slot], key: String, srgb: bool) {
        #[cfg(not(target_arch = "wasm32"))]
        if self.current_cap.face {
            self.face_keys.insert(key.clone());
        }
        self.jobs.push(Job {
            label,
            material: material.clone(),
            slots: slots.to_vec(),
            kind: JobKind::Gpu { key, srgb },
            handles: vec![],
            max_dim: self.current_cap.gpu,
            task: None,
            tex: None,
            #[cfg(not(target_arch = "wasm32"))]
            direct: None,
        });
    }

    /// `gpu_format` of a KTX2 texture for logs.
    fn fmt_of(&self, key: &str) -> String {
        self.sidecar_str(key, "gpu_format").unwrap_or_else(|| "ktx2".into())
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Library {
    /// A GPU-ready texture job for `slots` from the texture at package `path` (leaf = its
    /// object name). When the cache doesn't hold it yet (e.g. a master-default texture HL's
    /// graph samples but no parameter names, which the world exporter never writes), it is
    /// exported from the install on a background task into the dir `dir` (the material's
    /// own), and the job starts once it's there. Returns false when it can't be had at all.
    fn tex_or_export(&mut self, label: String, material: &Handle<StandardMaterial>, slots: &[Slot], path: &str, dir: usize, srgb: bool) -> bool {
        self.variant_or_export(label, material, slots, path, None, dir, srgb)
    }

    /// [`Self::tex_or_export`] for one of the texture's exporter variants (`Some("orm")` =
    /// `<leaf>__orm.ktx2`, the packed mask in Bevy's R=AO/G=rough/B=metal layout): the export
    /// writes the variants with the texture, and the job waits for the variant's file. False when
    /// the texture is on disk without that variant (nothing would ever write it).
    fn variant_or_export(&mut self, label: String, material: &Handle<StandardMaterial>, slots: &[Slot], path: &str, variant: Option<&str>, dir: usize, srgb: bool) -> bool {
        let leaf_name = leaf(path);
        let want = variant.map_or_else(|| leaf_name.clone(), |v| format!("{leaf_name}__{v}"));
        if let Some(key) = self.ktx_key(&want) {
            self.gpu_job(label, material, slots, key, srgb);
            return true;
        }
        if variant.is_some() && self.has_tex(&leaf_name) {
            return false;
        }
        if std::env::var("OPENHL_EXPORT_REFERENCED").is_ok_and(|v| v == "0") {
            return false;
        }
        let Some((_, dir_path)) = self.dirs.get(dir).cloned() else { return false };
        let fresh = EXPORTING.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashSet::new).insert(leaf_name.to_lowercase());
        if fresh {
            let path = path.to_owned();
            let name = leaf_name.clone();
            self.exports.push(AsyncComputeTaskPool::get().spawn(async move {
                match export_texture(&path, &name, &dir_path) {
                    Ok(files) => (dir, files),
                    Err(e) => {
                        warn!("hlmaterial: runtime export of {path} failed: {e:#}");
                        (dir, vec![])
                    }
                }
            }));
        }
        if self.current_cap.face {
            self.face_keys.insert(want.to_lowercase());
        }
        self.deferred.push(Deferred { label, material: material.clone(), slots: slots.to_vec(), key: want.to_lowercase(), srgb, since: 0.0 });
        true
    }
}

/// Moving paintings (`objects::painting_canvas`): MF_BrushStroke's `BrushNormal` / `BrushMap` (the
/// parent MI's, else the master's defaults) into the canvas material's normal / metallic-roughness
/// slots, and its layers twin (mode PAINTING) with the MID-over-MI parameters.
#[cfg(not(target_arch = "wasm32"))]
fn painting_canvases(
    mut lib: ResMut<Library>,
    mut specs: ResMut<LayerSpecs>,
    mut paint_mats: ResMut<Assets<layers::PaintingMaterial>>,
    std_mats: Res<Assets<StandardMaterial>>,
    mut q: Query<&mut layers::PaintingCanvas, Added<layers::PaintingCanvas>>,
) {
    for mut c in &mut q {
        let m = lib.read_json(&c.parent).as_ref().and_then(MatJson::parse);
        let dir = lib.json.get(&c.parent.to_lowercase()).map_or(0, |(i, _)| *i);
        let params = {
            let get = |k: &str| c.scalars.get(k).copied().or_else(|| m.as_ref().and_then(|m| m.scalar(k)));
            layers::painting_params(&get, c.cell)
        };
        if let Some(m) = &m {
            for (param, def, slot) in [("BrushNormal", "T_PaintingTextures_N", Slot::Normal), ("BrushMap", "T_PaintingTextures_MSK", Slot::MetalRough)] {
                let path = m.tex_path(param).map(str::to_owned).or_else(|| m.referenced_paths.iter().find(|p| leaf(p).eq_ignore_ascii_case(def)).cloned());
                if let Some(path) = path {
                    let label = format!("{}: {param}", c.parent);
                    lib.tex_or_export(label, &c.material, &[slot], &path, dir, false);
                }
            }
        } else {
            warn!("hlmaterial: painting canvas parent {} has no material JSON; brush strokes skipped", c.parent);
        }
        let twin = layers::canvas_twin(&mut specs, &mut paint_mats, &std_mats, &c.material, params);
        c.twin = twin;
    }
}

/// Decodes `path` from the install and writes its KTX2 (+ variants) and sidecar into `dir`
/// like the world exporter does (sidecar last, each file via a temp name + rename).
#[cfg(not(target_arch = "wasm32"))]
fn export_texture(path: &str, name: &str, dir: &Path) -> anyhow::Result<Vec<String>> {
    let p = crate::world::direct::shared_provider()?;
    let mut t = hlassets::decode::texture::decode(&p, path)?;
    t.name = name.to_owned();
    let out = hlassets::export::texture::export_with(&t, &hlassets::export::texture::cache_opts(false))?;
    // A file already there was written by the world exporter (or the server, or another thread)
    // while this decode ran: keep it. Its encoding differs (the tier exporter keeps a 64 px stub and
    // streams the rest from the install; this one is whole), and replacing it under texstream, which
    // keeps a file's level offsets, made every later read of it fail (render-124: 250 "Unknown frame
    // descriptor"). New files go through a unique temp + rename, never a shared temp name.
    let write = |file: &str, bytes: &[u8]| -> anyhow::Result<()> {
        let path = dir.join(file);
        if !path.is_file() {
            hlassets::export::world::write_atomic(&path, bytes)?;
        }
        Ok(())
    };
    let mut files = vec![];
    for (f, b) in &out.files {
        write(f, b)?;
        files.push(f.clone());
    }
    let side = format!("{name}.json");
    write(&side, &serde_json::to_vec_pretty(&out.sidecar)?)?;
    files.push(side);
    info!("hlmaterial: exported {path} at runtime ({} files) into {}", files.len(), dir.display());
    Ok(files)
}

/// Finished runtime exports → classified into the library; deferred jobs whose texture is
/// now there start (the rest give up after a minute).
#[cfg(not(target_arch = "wasm32"))]
fn poll_exports(mut lib: ResMut<Library>, time: Res<Time>) {
    if lib.exports.is_empty() && lib.deferred.is_empty() {
        return;
    }
    lib.drain_noted();
    let mut done = vec![];
    lib.exports.retain_mut(|t| match block_on(futures_lite_poll(t)) {
        Some(r) => {
            done.push(r);
            false
        }
        None => true,
    });
    for (dir, files) in done {
        lib.classify(dir, files.into_iter());
    }
    let now = time.elapsed_secs();
    let mut i = 0;
    while i < lib.deferred.len() {
        if lib.deferred[i].since == 0.0 {
            lib.deferred[i].since = now;
        }
        if let Some(key) = lib.ktx_key(&lib.deferred[i].key) {
            let d = lib.deferred.swap_remove(i);
            // Its face-ness was recorded when it was deferred, not that of the last material built.
            lib.current_cap.face = false;
            lib.gpu_job(d.label, &d.material, &d.slots, key, d.srgb);
            continue;
        }
        if now - lib.deferred[i].since > 60.0 && lib.exports.is_empty() {
            let d = lib.deferred.swap_remove(i);
            warn!("{}: texture {} never arrived", d.label, d.key);
            continue;
        }
        i += 1;
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn futures_lite_poll<T>(t: &mut Task<T>) -> impl std::future::Future<Output = Option<T>> + '_ {
    bevy::tasks::futures_lite::future::poll_once(t)
}

impl Library {
    /// Drops cached source handles no active job still holds (frees the decoded image).
    fn release(&mut self, keys: &[String]) {
        for k in keys {
            let in_use = self.jobs.iter().any(|j| !j.handles.is_empty() && j.srcs().contains(k));
            if !in_use {
                self.loaded.remove(k);
            }
        }
    }
}

/// Repeat addressing, trilinear + anisotropic sampling (all HL textures tile).
pub(crate) fn sampler() -> ImageSamplerDescriptor {
    ImageSamplerDescriptor {
        address_mode_u: ImageAddressMode::Repeat,
        address_mode_v: ImageAddressMode::Repeat,
        anisotropy_clamp: 8,
        ..ImageSamplerDescriptor::linear()
    }
}

/// Texture jobs allowed to hold decoded sources / bake at once.
const MAX_ACTIVE_JOBS: usize = 8;

// ---------------------------------------------------------------------------
// Systems
// ---------------------------------------------------------------------------

/// On a mesh once its material came from here (the M4 `appearance` module waits
/// for it before extending that material per character).
#[derive(Component)]
pub(crate) struct HlApplied;

/// On meshes whose material is HL helper geometry hidden at rest (docs/design/visuals.md "HL material families");
/// keeps them hidden when something else (the area visibility toggles) restores visibility.
#[derive(Component)]
pub(crate) struct HlHidden;

fn keep_hidden(mut q: Query<&mut Visibility, (With<HlHidden>, Changed<Visibility>)>) {
    for mut v in &mut q {
        if *v != Visibility::Hidden {
            *v = Visibility::Hidden;
        }
    }
}

/// Material dirs whose GPU-ready textures load whole through the `AssetServer` instead of the
/// texture streamer (the character catalog's: a handful of textures that must show at full
/// quality at once, never queued behind the world's thousands). Absent = every dir streams.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Resource, Clone, Debug, Default)]
pub struct DirectDirs(pub Vec<PathBuf>);

#[cfg(not(target_arch = "wasm32"))]
impl DirectDirs {
    fn contains(&self, file: &Path) -> bool {
        self.0.iter().any(|d| file.starts_with(d))
    }
}

/// Main-thread time (ms) [`apply_materials`] may use per frame. Absent (every mode but the
/// player launcher's menus) = unlimited: every new mesh gets its material the frame it appears.
/// The launcher sets it while its menus are up so the world loading behind them never stalls
/// a frame (the rest carry over to the next frames; they lack `HlApplied` until then).
#[derive(Resource, Clone, Copy, Debug)]
pub struct ApplyBudget(pub f32);

/// How long [`apply_materials`] defers a material whose own parameter textures aren't all
/// known yet (see [`Library::material_ready`]) before giving up and building it anyway. Well
/// past the ~0.3 s a prop's on-demand decode+export actually takes (docs/design/portability.md
/// "wand white"), so this only ever bites a material that truly has no texture on disk.
const READY_GRACE_S: f32 = 5.0;

/// Meshes whose vertex colours a layers mode reads (kept), and meshes already checked.
type VcMeshes = (HashSet<AssetId<Mesh>>, HashSet<AssetId<Mesh>>);

/// `MM_MaskedProxies` (the castle's / Hogsmeade's far-LOD proxy atlases): materials known to use
/// it (or not), and each proxy mesh's texture-array index.
#[derive(Default)]
struct ProxyState {
    is_proxy: HashMap<String, bool>,
    index: HashMap<AssetId<Mesh>, u32>,
}

/// The material a mesh really draws with: `MM_MaskedProxies` samples `Base Color / Normal / MRO
/// Array[VertexColor.R × 255.1]` (kit graph), so each proxy mesh gets the variant `<name>@<index>`
/// whose textures are that array element. `None` = not ready (mesh still loading).
fn proxy_variant(lib: &Library, meshes: &Assets<Mesh>, mem: Option<&crate::meshmem::MeshMem>, st: &mut ProxyState, name: &str, mesh: &Handle<Mesh>) -> Option<String> {
    let is_proxy = *st.is_proxy.entry(name.to_owned()).or_insert_with(|| lib.read_json(name).as_ref().and_then(MatJson::parse).is_some_and(|m| m.master() == "MM_MaskedProxies"));
    if !is_proxy {
        return Some(name.to_owned());
    }
    let idx = match st.index.get(&mesh.id()) {
        Some(i) => *i,
        None => {
            let m = meshes.get(mesh)?;
            // (A released mesh, `meshmem`: its first vertex colour was kept.)
            #[cfg(not(target_arch = "wasm32"))]
            let vc0 = if crate::meshmem::readable(m) {
                match m.attribute(layers::ATTRIBUTE_HL_VC) {
                    Some(bevy::mesh::VertexAttributeValues::Unorm8x4(v)) => v.first().map(|c| c[0]),
                    _ => None,
                }
            } else {
                mem.and_then(|x| x.facts(mesh.id())).and_then(|f| f.vc0)
            };
            #[cfg(not(target_arch = "wasm32"))]
            let i = vc0.map_or(0, |r| ((r as f32 / 255.0) * 255.1).floor() as u32);
            #[cfg(target_arch = "wasm32")]
            let i = {
                let _ = (m, mem);
                0
            };
            st.index.insert(mesh.id(), i);
            i
        }
    };
    Some(format!("{name}@{idx}"))
}

fn apply_materials(
    mut commands: Commands,
    mut lib: ResMut<Library>,
    server: Res<AssetServer>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut meshes: ResMut<Assets<Mesh>>,
    new: Query<(Entity, &GltfMaterialName, &Mesh3d), Without<HlApplied>>,
    mut done_meshes: Local<HashSet<AssetId<Mesh>>>,
    mut vc_meshes: Local<VcMeshes>,
    mut proxies: Local<ProxyState>,
    budget: Option<Res<ApplyBudget>>,
    mut specs: ResMut<SurfaceSpecs>,
    mut layer_specs: ResMut<LayerSpecs>,
    time: Res<Time>,
    mut fix_jobs: Local<MeshFixJobs>,
    mut mesh_mem: Option<ResMut<crate::meshmem::MeshMem>>,
) {
    let t0 = bevy::platform::time::Instant::now();
    // rc93 perf (diagnostic, `OPENHL_PERF_HITCH`): where a slow frame's time went
    // [drain, mesh fixes, proxy variant, material builds, readiness, vertex colours + commands] ms
    // and [entities, mesh fixes, builds].
    let diag = crate::perf::hitch_threshold();
    let mut ms = [0f32; 6];
    let mut n = [0u32; 3];
    let lap = |t: &mut bevy::platform::time::Instant| {
        let now = bevy::platform::time::Instant::now();
        let d = (now - *t).as_secs_f32() * 1000.0;
        *t = now;
        d
    };
    let mut t = t0;
    #[cfg(not(target_arch = "wasm32"))]
    if !new.is_empty() {
        lib.drain_noted();
    }
    ms[0] += lap(&mut t);
    for (e, name, mesh) in &new {
        n[0] += 1;
        if let Some(b) = &budget
            && t0.elapsed().as_secs_f32() * 1000.0 > b.0
        {
            break;
        }
        // A material not yet cached whose own parameter textures aren't all known yet lost
        // its race against `note_files`/`drain_noted` (docs/design/portability.md "wand
        // white"): skip it this frame rather than building-and-caching it bald (`lib.built`
        // is permanent, so that used to be forever). Retried every frame until it's ready or
        // `READY_GRACE_S` passes (a material with genuinely no textures still gets
        // `build_material`'s neutral fallback exactly once, not an infinite wait).
        if !lib.built.contains_key(&name.0) {
            if lib.material_ready(&name.0) {
                lib.pending_since.remove(&name.0);
            } else {
                let now = time.elapsed_secs();
                let first = *lib.pending_since.entry(name.0.clone()).or_insert(now);
                if now - first < READY_GRACE_S {
                    continue;
                }
                warn!("material {}: still missing a parameter texture after {READY_GRACE_S:.0}s; building anyway", name.0);
                lib.pending_since.remove(&name.0);
            }
        }
        // Meshes the load-time cleanup skipped (morph targets, e.g. character heads):
        // still needs retangenting (hlconv's tangent `w` is always +1; a mirrored UV
        // shell — common on symmetric heads — lights inside-out otherwise, the white/blue
        // blobs at heads and necks), and still needs its vertex-colour mask dropped.
        // Only those: every other glb mesh was already rebuilt and retangented by the loader
        // (off the main thread). Redoing mikktspace here for every new mesh — and marking it
        // modified, which re-uploads it — cost ~30 ms per streaming frame in the world.
        ms[4] += lap(&mut t);
        if !done_meshes.contains(&mesh.id()) {
            // (`meshmem::layout`: a mesh already released to the render world needed no fix.)
            let needs = crate::meshmem::layout(&meshes, mesh_mem.as_deref(), mesh.id()).is_some_and(needs_fix);
            if !needs {
                done_meshes.insert(mesh.id());
            } else if mesh_fix_async() {
                // rc93 perf: the fix runs on a background task; the entity waits for it (no material
                // yet, so not drawn) and joins a frame or two later with the fixed mesh.
                let Some(task) = fix_jobs.0.get_mut(&mesh.id()) else {
                    if let Some(m) = meshes.get(&mesh.0).cloned() {
                        fix_jobs.0.insert(mesh.id(), AsyncComputeTaskPool::get().spawn(async move { fix_mesh(m) }));
                    }
                    continue;
                };
                let Some((fixed, had_color)) = block_on(bevy::tasks::futures_lite::future::poll_once(task)) else { continue };
                fix_jobs.0.remove(&mesh.id());
                if let Some(mut m) = meshes.get_mut(&mesh.0) {
                    *m = fixed;
                }
                if had_color {
                    info!("mesh cleanup after spawn (vertex colours dropped) for {}", name.0);
                }
                done_meshes.insert(mesh.id());
                n[1] += 1;
            } else if let Some(mut m) = meshes.get_mut(&mesh.0) {
                done_meshes.insert(mesh.id());
                let had_color = m.contains_attribute(Mesh::ATTRIBUTE_COLOR);
                if had_color {
                    m.remove_attribute(Mesh::ATTRIBUTE_COLOR);
                }
                retangent(&mut m);
                if had_color {
                    info!("mesh cleanup after spawn (vertex colours dropped) for {}", name.0);
                }
                n[1] += 1;
            } else {
                done_meshes.insert(mesh.id());
            }
        }
        ms[1] += lap(&mut t);
        let Some(key) = proxy_variant(&lib, &meshes, mesh_mem.as_deref(), &mut proxies, &name.0, &mesh.0) else { continue };
        ms[2] += lap(&mut t);
        let handle = match lib.built.get(&key) {
            Some(h) => h.clone(),
            None => {
                let h = build_material(&mut lib, &server, &mut materials, &key, &mut specs, &mut layer_specs);
                lib.built.insert(key.clone(), h.clone());
                n[2] += 1;
                h
            }
        };
        ms[3] += lap(&mut t);
        // HL's vertex colours only matter to the layers modes that read them: every other mesh
        // drops the attribute (4 B a vertex, and one fewer vertex layout splitting the mesh slabs;
        // wpA-1 ran out of GPU memory). A mesh any VC material uses keeps it for good.
        #[cfg(not(target_arch = "wasm32"))]
        {
            let (keep, checked) = &mut *vc_meshes;
            if layers::reads_vertex_colors(layer_specs.mode_of(&name.0)) || specs.reads_vertex_colors(&name.0) {
                keep.insert(mesh.id());
            } else if !keep.contains(&mesh.id())
                && checked.insert(mesh.id())
                && meshes.get(&mesh.0).is_some_and(|m| crate::meshmem::readable(m) && m.contains_attribute(layers::ATTRIBUTE_HL_VC))
                && let Some(mut m) = meshes.get_mut(&mesh.0)
            {
                m.remove_attribute(layers::ATTRIBUTE_HL_VC);
            }
        }
        #[cfg(target_arch = "wasm32")]
        let _ = &mut vc_meshes;
        // The mesh's fix and its vertex-colour decision are made: its main-world copy may go.
        if let Some(mm) = mesh_mem.as_mut() {
            mm.material_applied(mesh.id());
        }
        // try_: the mesh may be despawned before this applies (a prop removed mid-load).
        commands.entity(e).try_insert((MeshMaterial3d(handle), HlApplied));
        // HL helper geometry that is never visible at rest (docs/design/visuals.md "HL material families").
        if specs.hidden(&name.0) {
            commands.entity(e).try_insert((Visibility::Hidden, HlHidden));
        }
        ms[5] += lap(&mut t);
    }
    let total = t0.elapsed().as_secs_f32() * 1000.0;
    if diag.is_some_and(|thr| total > thr * 0.3) {
        info!(
            "perf apply_materials: {total:.1} ms, {} entities | drain {:.1} ms, readiness {:.1} ms, mesh fixes {} in {:.1} ms, proxy {:.1} ms, builds {} in {:.1} ms, vertex colours + commands {:.1} ms",
            n[0], ms[0], ms[4], n[1], ms[1], ms[2], n[2], ms[3], ms[5]
        );
    }
}

fn run_jobs(
    mut lib: ResMut<Library>,
    server: Res<AssetServer>,
    mut images: ResMut<Assets<Image>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut progress: ResMut<Progress>,
    #[cfg(not(target_arch = "wasm32"))] mut stream: ResMut<texstream::TexStream>,
    time: Res<Time>,
    #[cfg(not(target_arch = "wasm32"))] direct: Option<Res<DirectDirs>>,
    mut names_at: Local<(usize, f32)>,
) {
    let before = lib.jobs.len();
    let pool = AsyncComputeTaskPool::get();
    // Legacy bake jobs loading sources or baking; bounds decoded pixels held in memory.
    let mut active = lib
        .jobs
        .iter()
        .filter(|j| matches!(j.kind, JobKind::Bake { .. }) && (!j.handles.is_empty() || j.task.is_some()))
        .count();
    let mut i = 0;
    while i < lib.jobs.len() {
        // GPU-ready textures. Native: the streamer loads them (mip tail first, the
        // rest by on-screen need), assigned once their first chain is on the GPU.
        // wasm32: no streamer (see `Job::tex`); the whole KTX2 loads through the
        // ordinary `AssetServer`, assigned once it's loaded.
        // Native, a [`DirectDirs`] texture (the character's): its whole chain through the
        // `AssetServer`, assigned once loaded — never queued behind the world's streaming.
        #[cfg(not(target_arch = "wasm32"))]
        if let JobKind::Gpu { key, srgb } = &lib.jobs[i].kind
            && lib.jobs[i].tex.is_none()
            && (lib.jobs[i].direct.is_some()
                || (!crate::appearance::avatar_tex_stream()
                    && !(crate::appearance::face_tex_stream() && lib.face_keys.contains(key))
                    && lib.ktx_path(key).is_some_and(|p| direct.as_ref().is_some_and(|d| d.contains(&p)))))
        {
            let h = match &lib.jobs[i].direct {
                Some(h) => h.clone(),
                None => {
                    let (key, srgb) = (key.clone(), *srgb);
                    let Some(path) = lib.ktx_asset_path(&key) else {
                        lib.jobs.swap_remove(i);
                        continue;
                    };
                    // Capped like the avatar's own textures (`OPENHL_AVATAR_TEX_MAX`, default 1024):
                    // the catalog's full 4096² chains were the "4096x4096 Bc3" rows outside the
                    // texture pool in render-4's VRAM breakdown.
                    let file = lib.ktx_path(&key).filter(|f| f.is_file());
                    if let (Some(max), Some(file)) = (crate::appearance::avatar_tex_max(), file) {
                        let h = lib
                            .capped
                            .entry((key.clone(), srgb))
                            .or_insert_with(|| {
                                server.add_async(async move {
                                    let mut img = texstream::load_capped(&file, srgb, max).map_err(std::io::Error::other)?;
                                    img.sampler = ImageSampler::Descriptor(sampler());
                                    Ok::<_, std::io::Error>(img)
                                })
                            })
                            .clone();
                        lib.jobs[i].direct = Some(h.clone());
                        h
                    } else {
                    let h: Handle<Image> = server
                        .load_builder()
                        .with_settings(move |s: &mut ImageLoaderSettings| {
                            s.sampler = ImageSampler::Descriptor(sampler());
                            s.is_srgb = srgb;
                        })
                        .load(path);
                    lib.jobs[i].direct = Some(h.clone());
                    h
                    }
                }
            };
            if server.load_state(&h).is_failed() {
                error!("{}: texture failed to load", lib.jobs[i].label);
                lib.jobs.swap_remove(i);
                continue;
            }
            if !server.is_loaded_with_dependencies(&h) {
                i += 1;
                continue;
            }
            let job = lib.jobs.swap_remove(i);
            assign(&mut materials, &job, h);
            continue;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let JobKind::Gpu { key, srgb } = &lib.jobs[i].kind {
            let id = match lib.jobs[i].tex {
                Some(id) => id,
                None => {
                    let (key, srgb, cap) = (key.clone(), *srgb, lib.jobs[i].max_dim);
                    let Some(path) = lib.ktx_path(&key) else {
                        error!("{}: no file for {key}", lib.jobs[i].label);
                        lib.jobs.swap_remove(i);
                        continue;
                    };
                    // A character texture streamed (`OPENHL_AVATAR_TEX_STREAM`) keeps the avatar cap
                    // it had as a whole chain (`OPENHL_AVATAR_TEX_MAX`).
                    // A character skin / hair / eye texture streams at the face cap (texture-protocol pass).
                    let in_direct = direct.as_ref().is_some_and(|d| d.contains(&path));
                    let cap = if in_direct && crate::appearance::face_tex_stream() && lib.face_keys.contains(&key) {
                        crate::appearance::face_tex_max()
                    } else if crate::appearance::avatar_tex_stream() && in_direct {
                        cap.or(crate::appearance::avatar_tex_max())
                    } else {
                        cap
                    };
                    let id = stream.request(path, srgb, cap);
                    lib.jobs[i].tex = Some(id);
                    id
                }
            };
            if let Some(e) = stream.error(id) {
                error!("{}: texture failed to load: {e}", lib.jobs[i].label);
                lib.jobs.swap_remove(i);
                continue;
            }
            let Some(h) = stream.take_handle(id) else {
                i += 1;
                continue;
            };
            let job = lib.jobs.swap_remove(i);
            assign(&mut materials, &job, h);
            continue;
        }
        #[cfg(target_arch = "wasm32")]
        if let JobKind::Gpu { key, .. } = &lib.jobs[i].kind {
            let h = match &lib.jobs[i].tex {
                Some(h) => h.clone(),
                None => {
                    let Some(path) = lib.ktx_asset_path(key) else {
                        error!("{}: no file for {key}", lib.jobs[i].label);
                        lib.jobs.swap_remove(i);
                        continue;
                    };
                    let h: Handle<Image> = server.load(path);
                    lib.jobs[i].tex = Some(h.clone());
                    h
                }
            };
            if server.load_state(&h).is_failed() {
                error!("{}: texture failed to load", lib.jobs[i].label);
                lib.jobs.swap_remove(i);
                continue;
            }
            if !server.is_loaded_with_dependencies(&h) {
                i += 1;
                continue;
            }
            let job = lib.jobs.swap_remove(i);
            assign(&mut materials, &job, h);
            continue;
        }
        if lib.jobs[i].task.is_none() && lib.jobs[i].handles.is_empty() {
            if active >= MAX_ACTIVE_JOBS {
                i += 1;
                continue;
            }
            let keys = lib.jobs[i].srcs().to_vec();
            let handles: Vec<Handle<Image>> = keys.iter().filter_map(|k| lib.start_load(&server, k)).collect();
            lib.jobs[i].handles = handles;
            active += 1;
        }
        let job = &mut lib.jobs[i];
        if job.task.is_none() {
            if let Some(bad) = job.handles.iter().find(|h| server.load_state(*h).is_failed()) {
                error!("{}: texture failed to load: {:?}", job.label, server.load_state(bad));
                let job = lib.jobs.swap_remove(i);
                lib.release(job.srcs());
                continue;
            }
            if job.handles.iter().all(|h| images.contains(h)) {
                let srcs: Vec<Px> = job.handles.iter().map(|h| Px::from_image(images.get(h).unwrap())).collect();
                let JobKind::Bake { srgb, op, srcs: keys } = &mut job.kind else { unreachable!() };
                let op = op.take().expect("op");
                let (srgb, max_dim, keys) = (*srgb, job.max_dim, keys.clone());
                job.task = Some(pool.spawn(async move { finish_image(op(srcs), srgb, max_dim) }));
                job.handles.clear();
                lib.release(&keys);
            }
            i += 1;
            continue;
        }
        if !job.task.as_ref().is_some_and(Task::is_finished) {
            i += 1;
            continue;
        }
        let mut job = lib.jobs.swap_remove(i);
        let img = block_on(job.task.take().expect("task"));
        let h = images.add(img);
        assign(&mut materials, &job, h);
        debug!("{} ready", job.label);
    }
    let now = time.elapsed_secs();
    if lib.jobs.len() != before {
        progress.last_change = now;
        if lib.jobs.is_empty() {
            #[cfg(not(target_arch = "wasm32"))]
            info!("hlmaterial: all textures assigned at {now:.2} s ({} streamed textures)", stream.stats.textures);
            #[cfg(target_arch = "wasm32")]
            info!("hlmaterial: all textures assigned at {now:.2} s");
        }
    }
    progress.pending = lib.jobs.len();
    // Which materials still wait for a texture (the avatar builder reveals a new look only
    // once none of its materials does).
    progress.waiting.clear();
    progress.waiting.extend(lib.jobs.iter().map(|j| j.material.id()));
    // By name: rebuilt when the job list changed size, else at most 4× a second.
    if lib.jobs.len() != names_at.0 || now - names_at.1 > 0.25 {
        *names_at = (lib.jobs.len(), now);
        progress.waiting_names.clear();
        if !lib.jobs.is_empty() {
            let waiting = &progress.waiting;
            let names: Vec<String> = lib.built.iter().filter(|(_, h)| waiting.contains(&h.id())).map(|(n, _)| n.clone()).collect();
            progress.waiting_names.extend(names);
        }
    }
}

fn assign(materials: &mut Assets<StandardMaterial>, job: &Job, h: Handle<Image>) {
    if let Some(mut m) = materials.get_mut(&job.material) {
        for s in &job.slots {
            match s {
                Slot::Base => m.base_color_texture = Some(h.clone()),
                Slot::Normal => m.normal_map_texture = Some(h.clone()),
                Slot::MetalRough => m.metallic_roughness_texture = Some(h.clone()),
                Slot::Occlusion => m.occlusion_texture = Some(h.clone()),
                Slot::Emissive => m.emissive_texture = Some(h.clone()),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Mapping
// ---------------------------------------------------------------------------

/// Words that mark a texture parameter as a layer/overlay, not the main surface.
const OVERLAY: &[&str] = &[
    "feature", "complexion", "freckle", "cavity", "comp_", "makeup", "detail", "eyebrow", "haircap", "beardcap", "dirt",
    "wet", "snow", "blood",
];

fn is_overlay(param: &str) -> bool {
    let p = param.to_lowercase();
    OVERLAY.iter().any(|w| p.contains(w))
}

/// Picks the texture param for a role: exact names first, then substring matches
/// (skipping overlay layers), then texture-name suffix.
fn pick<'a>(m: &'a MatJson, exact: &[&str], contains: &[&str], suffix: &str) -> Option<(&'a str, &'a str)> {
    for e in exact {
        if let Some((k, t)) = m.textures.iter().find(|(k, _)| k.eq_ignore_ascii_case(e)) {
            return Some((k, t));
        }
    }
    let by_name = m.textures.iter().find(|(k, _)| {
        let l = k.to_lowercase();
        !is_overlay(k) && contains.iter().any(|c| l.contains(c))
    });
    if let Some((k, t)) = by_name {
        return Some((k, t));
    }
    m.textures
        .iter()
        .find(|(k, t)| !is_overlay(k) && t.to_uppercase().ends_with(suffix))
        .map(|(k, t)| (k.as_str(), t.as_str()))
}

fn lin(c: [f32; 4]) -> [f32; 3] {
    [c[0], c[1], c[2]]
}

struct Log {
    mapped: Vec<String>,
    used: HashSet<String>,
}

impl Log {
    fn map(&mut self, what: impl Into<String>, params: &[&str]) {
        self.mapped.push(what.into());
        self.used.extend(params.iter().map(|p| p.to_lowercase()));
    }
}

fn build_material(
    lib: &mut Library,
    server: &AssetServer,
    materials: &mut Assets<StandardMaterial>,
    name: &str,
    specs: &mut SurfaceSpecs,
    layer_specs: &mut LayerSpecs,
) -> Handle<StandardMaterial> {
    // `<name>@<i>`: an `MM_MaskedProxies` variant (`proxy_variant`), element i of its arrays.
    let (base_name, element) = match name.split_once('@') {
        Some((b, i)) => (b, i.parse::<u32>().ok()),
        None => (name, None),
    };
    lib.current_cap = lib.json.get(&base_name.to_lowercase()).and_then(|(i, _)| lib.caps.get(*i).copied()).unwrap_or_default();
    let Some(mut m) = lib.read_json(base_name).as_ref().and_then(MatJson::parse) else {
        lib.current_cap.face = false;
        warn!("material {name}: no material JSON in the material dirs; using neutral fallback");
        return materials.add(StandardMaterial {
            base_color: Color::srgb(0.6, 0.6, 0.6),
            perceptual_roughness: 0.8,
            ..default()
        });
    };
    m.stem = name.to_owned();
    lib.current_cap.face = crate::appearance::is_face_master(m.master());
    if let Some(i) = element {
        let suffix = format!("[{i}]");
        let pick = |v: &mut Vec<(String, String)>| {
            v.retain(|(k, _)| !k.ends_with(']') || k.ends_with(&suffix));
            for (k, _) in v.iter_mut() {
                if let Some(b) = k.strip_suffix(&suffix) {
                    *k = b.to_owned();
                }
            }
        };
        pick(&mut m.textures);
        pick(&mut m.texture_paths);
    }
    let mut mat = StandardMaterial {
        base_color: Color::WHITE,
        perceptual_roughness: 0.7,
        metallic: 0.0,
        // UE normal maps are DirectX-style (green = down); Bevy expects OpenGL-style.
        // Checked visually on the Biped heads: unflipped, creases light inside-out.
        flip_normal_map_y: true,
        ..default()
    };
    if m.two_sided {
        mat.double_sided = true;
        mat.cull_mode = None;
    }
    mat.alpha_mode = match m.blend.as_str() {
        "BLEND_Masked" => AlphaMode::Mask(0.5),
        "BLEND_Translucent" => AlphaMode::Blend,
        "BLEND_Additive" => AlphaMode::Add,
        "BLEND_Modulate" => AlphaMode::Multiply,
        _ => AlphaMode::Opaque,
    };
    let handle = materials.add(mat);
    let mut log = Log {
        mapped: vec![],
        used: HashSet::new(),
    };
    // World-motion pass: HL's tree / shrub wind set drives `objects::wind`'s tree sway (kind 4).
    if crate::objects::wind::note_hl_material(&m.stem, m.master(), |k| m.scalar(k), |k| m.switch(k)) {
        log.map("tree wind (objects::wind kind 4: whole-plant sway, leaf flutter)", crate::objects::wind::TREE_WIND_PARAMS);
    }
    // UE's per-material refraction depth bias (every material lists it; nothing here refracts).
    log.used.insert("refractiondepthbias".into());
    let kind = if m.tex("DAO Mask").is_some() || (m.master().contains("Hair") && m.vector("RootColor").is_some()) {
        "hair"
    } else if m.tex("Iris Pattern").is_some() || m.master() == "MM_Eye" {
        "eye"
    } else {
        "generic"
    };
    let mat = materials.get_mut(&handle).map(|mut x| std::mem::take(&mut *x)).unwrap_or_default();
    let mat = match kind {
        "hair" => map_hair(lib, server, &handle, &m, mat, &mut log),
        "eye" => map_eye(lib, server, &handle, &m, mat, &mut log),
        _ => map_world(lib, server, materials, &handle, &m, mat, &mut log, specs, layer_specs, name),
    };
    // Character shading (skin/hair/eye/teeth) — owned by the visuals pass, see render/shading.rs.
    let mut mat = crate::render::shading::tune(kind, m.master(), &m.name, mat);
    // UE TwoSidedFoliage / Subsurface: light through thin leaves and cloth (render/shading.rs).
    crate::render::shading::transmission(&m.shading, &mut mat);
    // Foliage season tint (hlconv `foliage` sidecar) — visuals pass, see render/foliage.rs.
    if let Some(v) = lib.read_json(&format!("{}__foliage", m.stem))
        && let Some(what) = crate::render::foliage::apply(&v, &mut mat)
    {
        log.map(what, &["Swatch", "Foliage_General_Colour", "Season_Swatch_Location", "Roughness Adjustment", "Leaf Color Tint"]);
    }
    if let Some(mut slot) = materials.get_mut(&handle) {
        *slot = mat;
    }

    let unmapped: Vec<String> = m
        .textures
        .iter()
        .map(|(k, t)| format!("{k}={t}"))
        .chain(m.vectors.iter().map(|(k, v)| format!("{k}=({:.3},{:.3},{:.3},{:.3})", v[0], v[1], v[2], v[3])))
        .chain(m.scalars.iter().map(|(k, v)| format!("{k}={v}")))
        .filter(|s| !log.used.contains(&s.split('=').next().unwrap_or("").to_lowercase()))
        .collect();
    info!(
        "material {} [{} < {}, {}{}] {kind}\n    mapped:   {}\n    unmapped: {}",
        m.name,
        m.chain.first().map_or("?", String::as_str),
        m.master(),
        m.blend,
        if m.two_sided { ", two-sided" } else { "" },
        if log.mapped.is_empty() { "(nothing)".into() } else { log.mapped.join("; ") },
        if unmapped.is_empty() { "(none)".into() } else { unmapped.join("; ") },
    );
    handle
}

/// Alpha cutoff for imposter bakes (hlconv `MaterialBake.ImposterCutoff`: its mips preserve coverage at this value).
const IMPOSTER_CUTOFF: f32 = 0.5;

/// `(opacity texture, bake key)` of a crosshatch imposter's hlconv `__imposter` composite (albedo + 1 − Opacity.R,
/// coverage-preserving mips), when the material is one and the bake exists; warns once if it doesn't.
fn imposter_bake(lib: &Library, m: &MatJson, base: &str) -> Option<(String, String)> {
    let opacity = m.tex("Opacity").filter(|_| m.master().to_lowercase().contains("crosshatch"))?;
    // `OPENHL_IMPOSTER_BAKE=0`: the old (opaque-card) path, for before/after checks.
    if std::env::var("OPENHL_IMPOSTER_BAKE").is_ok_and(|v| v == "0") {
        return None;
    }
    match lib.bake_key(&m.stem, "imposter", &[base, opacity]) {
        Some(key) => Some((opacity.to_owned(), key)),
        None => {
            warn!("{}: crosshatch imposter without an hlconv imposter bake; its cards render opaque (run `hlconv rebake <materials dir> --match Crosshatch`)", m.name);
            None
        }
    }
}

/// `hlconv foliage`'s per-texel season bake (`<stem>__season.ktx2`) for mixed leaf/bark sheets, if there is one.
fn season_bake(lib: &Library, m: &MatJson, base: &str) -> Option<String> {
    if !crate::render::foliage::enabled() {
        return None;
    }
    let mroa = m.tex("MROA")?;
    lib.ktx_key(&format!("{}__season", m.stem))?;
    lib.bake_key(&m.stem, "season", &[base, mroa])
}

/// Generic UE master (MM_BasicMRO, MM_Skin*, MM_Teeth, translucent overlays...).
fn map_generic(
    lib: &mut Library,
    server: &AssetServer,
    h: &Handle<StandardMaterial>,
    m: &MatJson,
    mut mat: StandardMaterial,
    log: &mut Log,
) -> StandardMaterial {
    // Tint: "<x> Tint" or plain "Base Color"/"Color" vectors (UE vectors are linear).
    let tint = m
        .vectors
        .iter()
        .find(|(k, _)| {
            let l = k.to_lowercase();
            (l.ends_with("tint") && !l.contains("iris")) || l == "base color" || l == "basecolor" || l == "color"
        })
        .map(|(k, v)| (k.clone(), *v));
    if let Some((k, v)) = &tint {
        mat.base_color = Color::linear_rgb(v[0], v[1], v[2]);
        log.map(format!("base_color<-{k}"), &[k]);
    }

    // Cloth/rug-style recolour: a "Color Mask" texture (UE blends `color1`/`color2`/
    // `color3` per pixel by its channels — MM_Cloth's `WorldAlignedColorMask`) picks
    // which of a small palette of dye colours paints each texel over an otherwise
    // near-neutral diffuse (e.g. `MI_HW_RugDEF`, a woven-cloth pattern meant to be
    // tinted, not shown as-is). We don't sample the mask per pixel (its diffuse is a
    // GPU-only KTX2, not something this pipeline decodes on the CPU), so as a
    // generally-applicable approximation: when the tint above wasn't already set from
    // an explicit "Tint"/"Base Color" vector, average the `colorN` vectors into one
    // flat tint. Without this the diffuse renders with no colour at all (`base_color`
    // stays white), which on a desaturated pattern texture is the checkerboard look
    // this exists to fix (docs/design/M4a-population.md's Transfiguration rug).
    if tint.is_none() && m.tex("Color Mask").is_some() {
        // Naming varies by master: `MM_Cloth` uses "color1".."color3"; `MM_HW_Rugs`
        // uses "Color 1"/"color 2".."color 6" (a space, and only the first capitalised).
        let is_palette_key = |k: &str| {
            let rest = k.to_lowercase();
            let rest = rest.strip_prefix("color").unwrap_or_default().trim_start();
            !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit())
        };
        let palette: Vec<(String, [f32; 4])> = m.vectors.iter().filter(|(k, _)| is_palette_key(k)).cloned().collect();
        if !palette.is_empty() {
            let n = palette.len() as f32;
            let avg = palette.iter().fold([0.0; 3], |a, (_, v)| [a[0] + v[0] / n, a[1] + v[1] / n, a[2] + v[2] / n]);
            mat.base_color = Color::linear_rgb(avg[0], avg[1], avg[2]);
            let used: Vec<&str> = palette.iter().map(|(k, _)| k.as_str()).chain(["Color Mask"]).collect();
            log.map(format!("base_color<-avg({})  [approx: no per-pixel Color Mask blend]", palette.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(",")), &used);
        }
    }

    // Albedo.
    let base = pick(
        m,
        &["Base Color", "BaseColor", "Diffuse Map", "Diffuse", "Skin Diffuse", "Albedo", "Base Color Map"],
        // "difuse": HL's own misspelling (`Difuse_1` in MM_CoastRocks_ObjectDistanceBlend_Moss; its
        // boulders rendered white in render-37 E).
        &["diffuse", "difuse", "basecolor", "base color", "albedo"],
        "_D",
    )
    .filter(|(_, t)| lib.has_tex(t));
    // rc90 light: an albedo the instance leaves at its master's default (see [`master_default_albedo`]).
    let default_albedo = if base.is_none() { master_default_albedo(m) } else { None };
    if let Some(path) = &default_albedo {
        let dir = lib.json.get(&m.name.to_lowercase()).map_or(0, |(i, _)| *i);
        if lib.tex_or_export(format!("{}: albedo (master default)", m.name), h, &[Slot::Base], path, dir, true) {
            log.map(format!("base<-Base color(master default {}) x Tint", leaf(path)), &["Base color", "Tint"]);
        }
    }
    let head_layers = m.tex("Eyebrows MSK").is_some() || m.tex("HairCap MSK").is_some();
    if let Some((k, t)) = base {
        if head_layers {
            // Skin with painted-on hair cap and eyebrows (UE layers them in the shader).
            let mut want = vec![t];
            let mut layers = vec![];
            let mut layer_log = vec![];
            for (msk, a, b) in [("HairCap MSK", "Hair Color A", "Hair Color B"), ("Eyebrows MSK", "Brow Color A", "Brow Color B")] {
                if let (Some(tm), Some(ca), Some(cb)) = (m.tex(msk), m.vector(a), m.vector(b))
                    && lib.has_tex(tm)
                {
                    want.push(tm);
                    layers.push((lin(ca), lin(cb)));
                    layer_log.push((format!("base+={msk}({tm}) G=coverage R=mix {a}/{b}"), [msk, a, b]));
                }
            }
            let pngs: Option<Vec<String>> = want.iter().map(|t| lib.load(server, t)).collect();
            if let Some(key) = lib.bake_key(&m.stem, "head", &want) {
                let what = format!("base<-{k}({t}) + painted layers [hlconv bake {key}, {}]", lib.fmt_of(&key));
                lib.gpu_job(format!("{}: head albedo", m.name), h, &[Slot::Base], key, true);
                log.map(what, &[k]);
                layer_log.into_iter().for_each(|(w, p)| log.map(w, &p));
            } else if let Some(srcs) = pngs {
                lib.job(format!("{}: head albedo", m.name), h, &[Slot::Base], srcs, true, Box::new(move |s| bake_head(s, &layers)));
                log.map(format!("base<-{k}({t}) + painted layers"), &[k]);
                layer_log.into_iter().for_each(|(w, p)| log.map(w, &p));
            } else if let Some(key) = lib.ktx_key(t) {
                let srgb = lib.sidecar_flag(t, "srgb").unwrap_or(true);
                lib.gpu_job(format!("{}: albedo", m.name), h, &[Slot::Base], key, srgb);
                log.map(format!("base<-{k}({t}) (painted layers skipped: no hlconv bake)"), &[k]);
            }
        } else if let Some(key) = season_bake(lib, m, t) {
            // Foliage sheet mixing leaves with bark/lichen: HL's season swatch recolour baked per leaf texel by
            // `hlconv foliage` (render/foliage.rs; a uniform tint would recolour the bark too).
            let what = format!("base<-{k}({t}) + season swatch on leaf texels [hlconv bake {key}, {}]", lib.fmt_of(&key));
            lib.gpu_job(format!("{}: season albedo", m.name), h, &[Slot::Base], key, true);
            log.map(what, &[k]);
        } else if let Some((opacity, key)) = imposter_bake(lib, m, t) {
            // Crosshatch imposter (far-LOD tree cards): the albedo's alpha is solid and coverage is the separate,
            // inverted Opacity mask, so without hlconv's composite the cards render as opaque planes.
            let what = format!("base<-{k}({t}) + alpha<-1-Opacity({opacity}) [hlconv bake {key}, {}]", lib.fmt_of(&key));
            lib.gpu_job(format!("{}: imposter albedo", m.name), h, &[Slot::Base], key, true);
            mat.alpha_mode = AlphaMode::Mask(IMPOSTER_CUTOFF);
            log.map(what, &[k, "Opacity"]);
        } else if let Some(key) = lib.ktx_key(t) {
            // UE's own sRGB flag decides how the albedo is sampled.
            let srgb = lib.sidecar_flag(t, "srgb").unwrap_or(true);
            let what = format!("base<-{k}({t}) [{}]", lib.fmt_of(&key));
            lib.gpu_job(format!("{}: albedo", m.name), h, &[Slot::Base], key, srgb);
            log.map(what, &[k]);
        } else if let Some(src) = lib.load(server, t) {
            lib.job(format!("{}: albedo", m.name), h, &[Slot::Base], vec![src], true, Box::new(|mut s| s.remove(0)));
            log.map(format!("base<-{k}({t})"), &[k]);
        }
    }

    // Normal.
    let normal = pick(m, &["Normal Map", "Normal", "Skin Normal", "NormalMap"], &["normal"], "_N")
        .filter(|(_, t)| lib.has_tex(t) && lib.sidecar_flag(t, "is_normal_map") != Some(false));
    if let Some((k, t)) = normal {
        if let Some(key) = lib.ktx_key(t) {
            // BC5 → Bevy's two-channel path (Z reconstructed in the shader).
            let what = format!("normal<-{k}({t}) [{}, Y flipped]", lib.fmt_of(&key));
            lib.gpu_job(format!("{}: normal", m.name), h, &[Slot::Normal], key, false);
            log.map(what, &[k]);
        } else if let Some(src) = lib.load(server, t) {
            lib.job(format!("{}: normal", m.name), h, &[Slot::Normal], vec![src], false, Box::new(|mut s| rebuild_normal_z(s.remove(0))));
            log.map(format!("normal<-{k}({t}) [RG, Z rebuilt, Y flipped]"), &[k]);
        }
    }

    // Packed metal/rough/AO: channel order from the texture suffix.
    let packed = m.textures.iter().find_map(|(k, t)| {
        let letters = packed_letters(t)?;
        (!is_overlay(k) && lib.has_tex(t)).then(|| (k.clone(), t.clone(), letters))
    });
    if let Some((_, t, _)) = &packed {
        lib.refresh_if_stale(t);
    }
    let rough_scale = m.scalar("Skin Roughness Scale").or_else(|| m.scalar("Roughness Scale"));
    let orm = packed.as_ref().and_then(|(_, t, _)| lib.ktx_key(&format!("{t}__orm")));
    let packed_png = match (&packed, &orm) {
        (Some((_, t, _)), None) => lib.load(server, t),
        _ => None,
    };
    if let Some((k, t, letters)) = &packed
        && (orm.is_some() || packed_png.is_some())
    {
        let find = |c: char| letters.iter().position(|&x| x == c);
        // 'O' is occlusion; 'A' only when there is no 'O' (e.g. MRA).
        let ao = find('O').or_else(|| find('A'));
        let (r, mt) = (find('R'), find('M'));
        mat.perceptual_roughness = if r.is_some() { rough_scale.unwrap_or(1.0) } else { 0.7 };
        mat.metallic = if mt.is_some() { 1.0 } else { 0.0 };
        let ignored: String = letters
            .iter()
            .enumerate()
            .filter(|(i, _)| Some(*i) != ao && Some(*i) != r && Some(*i) != mt)
            .map(|(_, c)| *c)
            .collect();
        let label = format!("{}: packed {}", m.name, letters.iter().collect::<String>());
        let mut gpu_note = String::new();
        if let Some(orm) = orm {
            // hlconv's variant is already R=AO, G=rough, B=metal. Occlusion comes from
            // a separate BC4 (`__ao`, when UE kept it in BC3 alpha), else from the
            // variant's R if the source had it in RGB, else none (= 1).
            let ao_in_r = lib
                .read_json(t)
                .and_then(|v| v.get("variants")?.get("orm")?.get("ao_in_r")?.as_bool())
                .unwrap_or(false);
            match lib.ktx_key(&format!("{t}__ao")) {
                Some(ao_key) => {
                    gpu_note = format!(" [{orm} + {ao_key}]");
                    lib.gpu_job(label.clone(), h, &[Slot::MetalRough], orm, false);
                    lib.gpu_job(label, h, &[Slot::Occlusion], ao_key, false);
                }
                None if ao_in_r => {
                    gpu_note = format!(" [{orm}]");
                    lib.gpu_job(label, h, &[Slot::MetalRough, Slot::Occlusion], orm, false);
                }
                None => {
                    gpu_note = format!(" [{orm}, no occlusion data]");
                    lib.gpu_job(label, h, &[Slot::MetalRough], orm, false);
                }
            }
        } else if let Some(src) = packed_png {
            lib.job(label, h, &[Slot::MetalRough, Slot::Occlusion], vec![src], false, Box::new(move |mut s| repack(s.remove(0), ao, r, mt)));
        }
        let mut used = vec![k.as_str()];
        let mut what = format!(
            "packed {k}({t}) {}: rough={:?} metal={:?} ao={:?}{gpu_note}",
            letters.iter().collect::<String>(),
            r.map(|i| "RGBA".as_bytes()[i] as char),
            mt.map(|i| "RGBA".as_bytes()[i] as char),
            ao.map(|i| "RGBA".as_bytes()[i] as char)
        );
        if !ignored.is_empty() {
            what.push_str(&format!(" (ignored {ignored})"));
        }
        if rough_scale.is_some() {
            used.extend(["Skin Roughness Scale", "Roughness Scale"]);
            what.push_str(&format!(" x{}", mat.perceptual_roughness));
        }
        log.map(what, &used);
    } else {
        if let Some(r) = m.scalar("Roughness") {
            mat.perceptual_roughness = r;
            log.map(format!("roughness<-Roughness={r}"), &["Roughness"]);
        }
        if let Some(x) = m.scalar("Metallic").or_else(|| m.scalar("Metalness")) {
            mat.metallic = x;
            log.map(format!("metallic={x}"), &["Metallic", "Metalness"]);
        }
    }
    // rc90 light: the instance's terrain blend, for when it is placed as landscape grass (`terrain::grass`).
    if let Some(p) = terrain_blend_of(m) {
        if let Ok(mut t) = TERRAIN_BLEND.lock() {
            t.insert(m.name.to_ascii_lowercase(), p);
        }
        log.map(
            format!("terrain blend (as grass) D {:.2}..{:.2} m, z offset {:.2}..{:.2}, contrast {:.2}", p[0], p[1], p[2], p[3], p[4]),
            &["Use_Virtual_Texturing_Terrain_Blend", "Sanctuary/Overland", "VirtualTextureMask_Distance_Near", "VirtualTextureMask_Distance_Far", "VirtualTextureMask_Z_Offset_Near", "VirtualTextureMask_Z_Offset_Far", "VirtualTextureMask_Z_Contrast", "VirtualTexture_Value_Blend_Offset", "VirtualTexture_Value_Blend_Range"],
        );
    }

    // Translucent/masked with no albedo texture: alpha from an `_A` texture
    // parameter, else from an `_A` texture the master references (e.g. eyelashes).
    if matches!(mat.alpha_mode, AlphaMode::Blend | AlphaMode::Mask(_)) && base.is_none() && default_albedo.is_none() {
        let opacity = m.scalar("Opacity Scale").or_else(|| m.scalar("Opacity")).unwrap_or(1.0);
        let color = tint.as_ref().map_or([1.0; 3], |(_, v)| lin(*v));
        // The overlay's own colour: "Shadow Color", or `MM_Eye_Occlusion`'s "Tint Color" (a near-black
        // brown that darkens the lids and eye corners). Unmapped, the eye-occlusion shell was WHITE at
        // up to half opacity: a pale ring painted around every NPC's eyes (owner report, RC13:
        // "weird face makeup").
        let color = m.vector("Shadow Color").or_else(|| m.vector("Tint Color")).filter(|_| tint.is_none()).map_or(color, lin);
        let param = m.textures.iter().find(|(_, t)| t.to_uppercase().ends_with("_A") && lib.has_tex(t)).cloned();
        let from_master = m.referenced.iter().find(|t| t.to_uppercase().ends_with("_A") && lib.has_tex(t)).cloned();
        let alpha_tex = param.as_ref().map(|(k, t)| (Some(k.clone()), t.clone())).or(from_master.map(|t| (None, t)));
        // Occlusion overlays (eye occlusion: "AO Texture" + "Shadow Color") darken
        // softly in UE; full-strength black reads as a bruise ring.
        let is_ao = param.as_ref().is_some_and(|(k, _)| k.to_lowercase().contains("ao"));
        let opacity = if is_ao { opacity * 0.5 } else { opacity };
        mat.base_color = Color::WHITE;
        // GPU-ready: hlconv's `__alpha` variant is white with A = the mask's R; the
        // colour and opacity go into base_color (Bevy multiplies them in).
        let gpu = alpha_tex.as_ref().and_then(|(_, t)| lib.ktx_key(&format!("{t}__alpha")));
        let png = match (&alpha_tex, &gpu) {
            (Some((_, t)), None) => lib.load(server, t),
            _ => None,
        };
        if let Some((k, t)) = alpha_tex.filter(|_| gpu.is_some() || png.is_some()) {
            if let Some(key) = gpu {
                mat.base_color = Color::linear_rgba(color[0], color[1], color[2], opacity.clamp(0.0, 1.0));
                lib.gpu_job(format!("{}: alpha", m.name), h, &[Slot::Base], key, true);
            } else if let Some(src) = png {
                lib.job(
                    format!("{}: alpha", m.name),
                    h,
                    &[Slot::Base],
                    vec![src],
                    true,
                    Box::new(move |mut s| alpha_from_r(s.remove(0), color, opacity)),
                );
            }
            let what = match &k {
                Some(k) => format!("alpha<-{k}({t}).R x{opacity}"),
                None => format!("alpha<-master's {t}.R x{opacity}"),
            };
            log.map(what, &[k.as_deref().unwrap_or(""), "Opacity Scale", "Opacity", "Shadow Color", "Tint Color"]);
        } else if let Some(l) = coverage_export(lib, h, m) {
            // The coverage mask isn't in the cache (a cache written before the exporter wrote
            // master coverage masks, `skelcache::coverage_textures`): exported now, its `__alpha`
            // variant bound once written (texture-protocol pass; `OPENHL_EXPORT_COVERAGE=0` = film).
            mat.base_color = Color::linear_rgba(color[0], color[1], color[2], opacity.clamp(0.0, 1.0));
            log.map(format!("alpha<-master's {l}.R x{opacity} (runtime export)"), &["Opacity Scale", "Opacity", "Shadow Color", "Tint Color"]);
        } else {
            // No coverage texture on disk: a faint uniform film is the least wrong.
            let a = (opacity * 0.25).clamp(0.0, 1.0);
            mat.base_color = Color::linear_rgba(color[0], color[1], color[2], a);
            let wanted: Vec<&String> = m.referenced.iter().filter(|t| t.to_uppercase().ends_with("_A")).collect();
            log.map(
                format!("alpha={a:.2} uniform (no coverage texture on disk; master wants {wanted:?})"),
                &["Opacity Scale", "Opacity", "Shadow Color", "Tint Color"],
            );
        }
    }
    mat
}

/// A translucent / masked material's coverage mask (`_A`) that isn't on disk: its parameter's,
/// else the first its master references, exported from the install on a background task and
/// bound to the base colour as the `__alpha` variant (white, A = the mask's R) once written.
/// None when there is none to export or `OPENHL_EXPORT_COVERAGE=0`. Returns the texture's leaf.
#[cfg(not(target_arch = "wasm32"))]
fn coverage_export(lib: &mut Library, h: &Handle<StandardMaterial>, m: &MatJson) -> Option<String> {
    if std::env::var("OPENHL_EXPORT_COVERAGE").is_ok_and(|v| v.trim() == "0") {
        return None;
    }
    let is_a = |p: &str| leaf(p).to_uppercase().ends_with("_A") && p.starts_with("/Game/");
    let path = m.texture_paths.iter().map(|(_, p)| p).find(|p| is_a(p)).or_else(|| m.referenced_paths.iter().find(|p| is_a(p)))?.clone();
    let stem = m.stem.split('@').next().unwrap_or(&m.stem).to_lowercase();
    let dir = lib.json.get(&stem).map_or(0, |(i, _)| *i);
    lib.variant_or_export(format!("{}: alpha", m.name), h, &[Slot::Base], &path, Some("alpha"), dir, true).then(|| leaf(&path))
}

#[cfg(target_arch = "wasm32")]
fn coverage_export(_lib: &mut Library, _h: &Handle<StandardMaterial>, _m: &MatJson) -> Option<String> {
    None
}

/// World materials: the generic mapping, or (native) one of HL's special families
/// ([`surfaces`], docs/design/visuals.md "HL material families").
#[cfg(target_arch = "wasm32")]
fn map_world(lib: &mut Library, server: &AssetServer, _materials: &mut Assets<StandardMaterial>, h: &Handle<StandardMaterial>, m: &MatJson, mat: StandardMaterial, log: &mut Log, _specs: &mut SurfaceSpecs, _layer_specs: &mut LayerSpecs, _name: &str) -> StandardMaterial {
    map_generic(lib, server, h, m, mat, log)
}

/// HL material families with their own mapping (see [`surfaces`]).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Family {
    /// Helper geometry HL never shows at rest.
    Hidden,
    Decal(DecalKind),
    Glass,
    Window,
    FakeExt,
    Water,
    Waterfall,
    /// The Great Hall's enchanted-ceiling dome masters (surfaces MODE_SKYDOME).
    SkyDome,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DecalKind {
    /// `M_P_Decal_TexCoords(_Stain)`: atlas cell (`Param` cols×rows, `Grid Number`), CheapContrast alpha.
    TexCoords,
    /// `M_P_Decal_Simple`: `BaseOpacity` rgb + a.
    Simple,
    /// `M_P_Decal_MRO`: diffuse + MRO + normal, alpha × `Opacity`.
    Mro,
    /// `M_P_Decal_Moss`: tiled, red-channel mask × radial gradient, lerped with a packed grunge mask.
    Moss,
    /// `M_P_Decal_Stain` (`DBM_Stain`): constant colour multiplied in through `OpacityMap` × radial gradient.
    Stain,
    /// `M_P_Decal_Diffuse_Opacity`: greyscale channel colour, separate opacity texture × sphere mask.
    DiffOpacity,
    /// `MM_P_Decal_Wetness_drips` (DBM_Stain): multiplies the surface by `BaseColor` and wets it
    /// (roughness lerp(Min, Max, mask)) through a RadialGradientExponential.
    Wetness,
    /// `MM_Sanc_Decal_Atlas` (DBM_Stain, the Sanctuary/coast wet sand): an atlas quarter
    /// (`UV scale` + `UV_Offset`) multiplied into the surface through CheapContrast × RadialGradient
    /// lerped with a packed grunge mask.
    Atlas,
    /// rc87: `VFX_MM_Decal_Stain` with an `AlphaChannel` mask (the Sanctuary damp patches HL lays
    /// on courtyard cobbles as mesh decals): `Diffuse Texture` at a 2x2 SubUV frame multiplied
    /// in by `Base Color`, opacity = the `AlphaChannel` channel x `Opacity Amount`.
    VfxStain,
}

/// rc87 owner playtest (the black rectangle with white cloud blotches on the Bell Tower garden
/// fountain's cobbles): HL places planes carrying `MD_DeferredDecal` materials as *mesh decals*
/// (UE draws them in the decal pass: they blend into the surface under them). A decal master with
/// no surface family fell to the generic mapping and was drawn as an ordinary surface:
/// `VFX_MM_Decal_Stain`'s damp-patch mask (white shapes on black, its opacity in R) became an
/// opaque black plane with white blotches, `M_P_Decal_Wet`'s puddle a uniform 25 % rectangle.
/// `VFX_MM_Decal_Stain` with an `AlphaChannel` mask is now the stain multiply it is
/// ([`DecalKind::VfxStain`]); `M_P_Decal_Wet` (no mask on disk, the master wants none: nothing to
/// shape it) is not drawn. `OPENHL_MESH_DECAL_FIX=0` = both drawn generically, as before.
fn mesh_decal_fix() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_MESH_DECAL_FIX").is_ok_and(|v| v.trim() == "0" || v.eq_ignore_ascii_case("off")))
}

#[cfg(not(target_arch = "wasm32"))]
impl Family {
    fn of(m: &MatJson) -> Option<Family> {
        let master = m.master();
        if master == "MM_WaterOccluder" || master.starts_with("VFX_M_DragonForceField") {
            return Some(Family::Hidden);
        }
        if m.domain == "MD_DeferredDecal" {
            return Some(Family::Decal(match master {
                "M_P_Decal_TexCoords" | "M_P_Decal_TexCoords_Stain" => DecalKind::TexCoords,
                "M_P_Decal_Simple" => DecalKind::Simple,
                "M_P_Decal_MRO" => DecalKind::Mro,
                "M_P_Decal_Moss" => DecalKind::Moss,
                "M_P_Decal_Stain" => DecalKind::Stain,
                "M_P_Decal_Diffuse_Opacity" => DecalKind::DiffOpacity,
                "MM_P_Decal_Wetness_drips" => DecalKind::Wetness,
                "MM_Sanc_Decal_Atlas" => DecalKind::Atlas,
                // World-motion pass: `MM_DecalBasic` (the accidental-magic blast, the world events'
                // picnic blanket: `Base Color` [+ `Normal`] x `Opacity`) is the MRO decal's shape
                // with no MRO. `OPENHL_DECAL_BASIC=0`: not drawn, as before.
                "MM_DecalBasic" if std::env::var("OPENHL_DECAL_BASIC").map_or(true, |v| v != "0") => DecalKind::Mro,
                "VFX_MM_Decal_Stain" if mesh_decal_fix() && m.vector("AlphaChannel").is_some() => DecalKind::VfxStain,
                "M_P_Decal_Wet" if mesh_decal_fix() => return Some(Family::Hidden),
                _ => return None,
            }));
        }
        match master {
            "MM_Glass_Textured_OpaqueCubeMap" => Some(Family::Glass),
            "MM_Window_Opaque" => Some(Family::Window),
            "MM_Glass_Emiss_Int_Cube" => Some(Family::FakeExt),
            "VFX_GH_MM_SkyDome_Day" | "VFX_MM_GH_SkyDome_StarsMask" | "VFX_MM_GH_SkyDome_CloudsDay" | "VFX_MM_GH_SkyDome_Clouds" => Some(Family::SkyDome),
            _ if master.starts_with("MM_waterfall") => Some(Family::Waterfall),
            _ if m.shading == "MSM_SingleLayerWater" => Some(Family::Water),
            _ => None,
        }
    }
}

/// A texture parameter (or, `referenced`, a texture the master samples by default) into
/// `slots`, exporting it at runtime when the cache lacks it. Returns whether it is (or will be) bound.
#[cfg(not(target_arch = "wasm32"))]
fn surface_tex(lib: &mut Library, h: &Handle<StandardMaterial>, m: &MatJson, param: &str, referenced: Option<&str>, slots: &[Slot], srgb: bool, dir: usize, log: &mut Log) -> bool {
    let path = m.tex_path(param).map(str::to_owned).or_else(|| {
        let want = referenced?;
        m.referenced_paths.iter().find(|p| leaf(p).eq_ignore_ascii_case(want)).cloned()
    });
    let Some(path) = path else { return false };
    let l = leaf(&path);
    // UE's own sRGB flag when the texture is already on disk.
    let srgb = lib.sidecar_flag(&l, "srgb").unwrap_or(srgb);
    let ok = lib.tex_or_export(format!("{}: {param}", m.name), h, slots, &path, dir, srgb);
    if ok {
        let via = if lib.ktx_key(&l).is_some() { "" } else { " (runtime export)" };
        log.map(format!("{slots:?}<-{param}({l}){via}"), &[param]);
    }
    ok
}

/// UE `MF_SubUV_Function_SeperateTexcoords` "Current" (frame 0-based, row-major, wraps) after a
/// UV scale: `uv' = (uv * scale + cell) / grid`.
#[cfg(not(target_arch = "wasm32"))]
fn sub_uv(scale: f32, grid: [f32; 2], frame: f32) -> bevy::math::Affine2 {
    let (c, r) = (grid[0].max(1.0), grid[1].max(1.0));
    let f = frame.max(0.0).floor();
    let cell = Vec2::new(f % c, (f / c).floor());
    bevy::math::Affine2::from_scale_angle_translation(Vec2::new(scale / c, scale / r), 0.0, cell / Vec2::new(c, r))
}

/// A master whose diffuse / MRO / normal are its own tiling textures, sampled at UV0 × a tiling
/// (texture parameters whose kit-graph defaults no instance overrides, or plain samples): the
/// export writes only the instances' overrides, so the generic mapping found nothing and drew
/// StandardMaterial white. (render-128: every Devil's Snare vine in Herbology_Forgotten_Dungeon
/// white, and saturated blue-green / black under the dungeon's coloured lights.)
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug)]
struct TiledMaster {
    master: &'static str,
    /// (texture parameter, master default texture) for BaseColor, the MRO mask, Normal.
    diffuse: (&'static str, &'static str),
    mro: (&'static str, &'static str),
    normal: (&'static str, &'static str),
    /// (scalar parameter, kit default) of the U and V tiling.
    tiling: [(&'static str, f32); 2],
    /// BaseColor multiplier vector parameter (kit default white).
    tint: Option<&'static str>,
    /// Constant `Specular` of the graph (UE F0 = 0.08 × Specular).
    specular: f32,
}

/// Kit graphs (niagara_probe kitmat), checked against the cooked masters' `ReferencedTextures`.
#[cfg(not(target_arch = "wasm32"))]
const TILED_MASTERS: &[TiledMaster] = &[
    // VFX_MM_VAT_Basic01 (Devil's Snare vines, VAT): BaseColor = Diffuse(UV0 × (MaterialTilingU,
    // MaterialTilingV)) × DiffuseTint; Metallic = MRO.r, Roughness = MRO.g, AO = MRO.b; Normal =
    // BlendAngleCorrectedNormals(VAT normal, Normal map); Specular 0.5. The VAT world-position
    // offset (and its normal) is not played: the mesh draws its rest pose.
    TiledMaster {
        master: "VFX_MM_VAT_Basic01",
        diffuse: ("Diffuse", "T_DevilsSnare_Tiling_D"),
        mro: ("MRO", "T_DevilsSnare_Tiling_MRO"),
        normal: ("Normal", "T_DevilsSnare_Tiling_N"),
        tiling: [("MaterialTilingU", 1.0), ("MaterialTilingV", 1.0)],
        tint: Some("DiffuseTint"),
        specular: 0.5,
    },
    // M_DevilsSnare_Panning (a base Material, no texture parameters): the same three textures at
    // UV0 × `Tiling` (5) + `PanAbsolute` (0); Specular 0.7. Not drawn: the bark detail normal
    // (UV1 × 15, height 0.5) and the SimpleGrassWind writhe.
    TiledMaster {
        master: "M_DevilsSnare_Panning",
        diffuse: ("", "T_DevilsSnare_Tiling_D"),
        mro: ("", "T_DevilsSnare_Tiling_MRO"),
        normal: ("", "T_DevilsSnare_Tiling_N"),
        tiling: [("Tiling", 5.0), ("Tiling", 5.0)],
        tint: None,
        specular: 0.7,
    },
];

#[cfg(not(target_arch = "wasm32"))]
fn tiled_master(m: &MatJson) -> Option<&'static TiledMaster> {
    TILED_MASTERS.iter().find(|t| t.master == m.master())
}

/// Package path of `(param, default)`: the instance's texture, else the master's own reference.
#[cfg(not(target_arch = "wasm32"))]
fn tiled_tex_path(m: &MatJson, (param, default): (&str, &str)) -> Option<String> {
    (!param.is_empty())
        .then(|| m.tex_path(param).map(str::to_owned))
        .flatten()
        .or_else(|| m.referenced_paths.iter().find(|p| leaf(p).eq_ignore_ascii_case(default)).cloned())
}

/// The UV0 scale / offset of a [`TiledMaster`].
#[cfg(not(target_arch = "wasm32"))]
fn tiled_uv(m: &MatJson, t: &TiledMaster) -> bevy::math::Affine2 {
    let s = |(k, d): (&str, f32)| m.scalar(k).unwrap_or(d);
    let pan = if t.master == "M_DevilsSnare_Panning" { m.scalar("PanAbsolute").unwrap_or(0.0) } else { 0.0 };
    bevy::math::Affine2::from_scale_angle_translation(Vec2::new(s(t.tiling[0]), s(t.tiling[1])), 0.0, Vec2::splat(pan))
}

#[cfg(not(target_arch = "wasm32"))]
fn map_tiled(lib: &mut Library, h: &Handle<StandardMaterial>, m: &MatJson, t: &TiledMaster, mut mat: StandardMaterial, dir: usize, log: &mut Log) -> StandardMaterial {
    mat.uv_transform = tiled_uv(m, t);
    log.map(format!("uv0 x ({}, {}) + {}", mat.uv_transform.matrix2.x_axis.x, mat.uv_transform.matrix2.y_axis.y, mat.uv_transform.translation.x), &[t.tiling[0].0, t.tiling[1].0, "PanAbsolute"]);
    if let Some(k) = t.tint
        && let Some(c) = m.vector(k)
    {
        mat.base_color = Color::linear_rgb(c[0], c[1], c[2]);
        log.map(format!("base_color<-{k}"), &[k]);
    }
    // UE F0 = 0.08 × Specular; Bevy F0 = 0.16 × reflectance².
    mat.reflectance = (0.5 * t.specular).sqrt();
    let label = |what: &str| format!("{}: {what}", m.name);
    let bind = |lib: &mut Library, param: &str, slots: &[Slot], path: Option<String>, variant: Option<&str>, srgb: bool, log: &mut Log| {
        let what = if param.is_empty() { "(master)" } else { param };
        let Some(path) = path else { return false };
        let l = leaf(&path);
        // UE's own sRGB flag when the texture is already on disk.
        let srgb = lib.sidecar_flag(&l, "srgb").unwrap_or(srgb);
        let ok = lib.variant_or_export(label(what), h, slots, &path, variant, dir, srgb);
        if ok {
            let via = if lib.has_tex(&l) { "" } else { " (runtime export)" };
            log.map(format!("{slots:?}<-{what}({l}{}){via}", variant.map(|v| format!("__{v}")).unwrap_or_default()), &[what]);
        }
        ok
    };
    if !bind(lib, t.diffuse.0, &[Slot::Base], tiled_tex_path(m, t.diffuse), None, true, log) {
        // Never a white placeholder.
        mat.base_color = Color::linear_rgb(NEUTRAL_ALBEDO, NEUTRAL_ALBEDO, NEUTRAL_ALBEDO);
        log.map(format!("base_color<-neutral {NEUTRAL_ALBEDO} ({} not found)", t.diffuse.1), &[]);
    }
    bind(lib, t.normal.0, &[Slot::Normal], tiled_tex_path(m, t.normal), None, false, log);
    // The MRO's `__orm` variant (R = AO, G = roughness, B = metallic); occlusion from its R unless
    // the sidecar says the source kept AO elsewhere.
    let mro = tiled_tex_path(m, t.mro);
    let ao_in_r = mro.as_deref().and_then(|p| lib.read_json(&leaf(p))).and_then(|v| v.get("variants")?.get("orm")?.get("ao_in_r")?.as_bool()).unwrap_or(true);
    let slots: &[Slot] = if ao_in_r { &[Slot::MetalRough, Slot::Occlusion] } else { &[Slot::MetalRough] };
    if bind(lib, t.mro.0, slots, mro, Some("orm"), false, log) {
        mat.perceptual_roughness = 1.0;
        mat.metallic = 1.0;
    }
    mat
}

#[cfg(not(target_arch = "wasm32"))]
fn map_world(
    lib: &mut Library,
    server: &AssetServer,
    materials: &mut Assets<StandardMaterial>,
    h: &Handle<StandardMaterial>,
    m: &MatJson,
    mat: StandardMaterial,
    log: &mut Log,
    specs: &mut SurfaceSpecs,
    layer_specs: &mut LayerSpecs,
    name: &str,
) -> StandardMaterial {
    if let Some(t) = tiled_master(m) {
        let dir = lib.json.get(&name.to_lowercase()).map_or(0, |(i, _)| *i);
        return map_tiled(lib, h, m, t, mat, dir, log);
    }
    // `OPENHL_MATERIAL_FAMILIES=0`: the old generic mapping only (A/B).
    let family = Family::of(m).filter(|_| !std::env::var("OPENHL_MATERIAL_FAMILIES").is_ok_and(|v| v == "0"));
    let Some(family) = family else {
        // WP-A: the Basic masters' plain parameters (Diffuse Brightness, UV scale, emissive), then
        // the layers extension for whatever needs HL's shader math (docs/research/render-gap-analysis.md §2.1).
        let mut mat = map_generic(lib, server, h, m, mat, log);
        layers::plain_adjusters(lib, h, m, &mut mat, log);
        let mut mat = layers::map(lib, materials, h, m, mat, log, layer_specs);
        // A layers mode reads `base_color` as a multiplier of its own result: only the plain mapping.
        if !layer_specs.by_name.contains_key(&m.stem) {
            neutral_albedo_fallback(lib, h, m, &mut mat, log);
        }
        return mat;
    };
    let dir = lib.json.get(&name.to_lowercase()).map_or(0, |(i, _)| *i);
    let (mat, spec) = map_family(lib, server, h, m, mat, log, family, dir);
    specs.by_name.insert(name.to_owned(), spec);
    mat
}

/// Never a white placeholder (v28, trailer QA #3/#9): an opaque/masked world surface whose master
/// samples an albedo (`*_D`) but for which no albedo texture, colour or tint was resolved gets a
/// neutral grey instead of the StandardMaterial default white.
#[cfg(not(target_arch = "wasm32"))]
fn neutral_albedo_fallback(lib: &Library, h: &Handle<StandardMaterial>, m: &MatJson, mat: &mut StandardMaterial, log: &mut Log) {
    if !needs_neutral_albedo(m) || mat.base_color_texture.is_some() || mat.base_color != Color::WHITE {
        return;
    }
    let base_pending = |slots: &[Slot], mh: &Handle<StandardMaterial>| mh == h && slots.contains(&Slot::Base);
    if lib.jobs.iter().any(|j| base_pending(&j.slots, &j.material)) || lib.deferred.iter().any(|d| base_pending(&d.slots, &d.material)) {
        return;
    }
    mat.base_color = Color::linear_rgb(NEUTRAL_ALBEDO, NEUTRAL_ALBEDO, NEUTRAL_ALBEDO);
    log.map(format!("base_color<-neutral {NEUTRAL_ALBEDO} (no albedo resolved; never a white placeholder)"), &[]);
}

/// Whether `m` is a material that would draw a white placeholder without an albedo: an opaque or
/// masked surface (not VFX / decal / UI) whose master samples a `*_D` texture of its own and that
/// sets no colour vector.
fn needs_neutral_albedo(m: &MatJson) -> bool {
    let master = m.master();
    let surface = matches!(m.domain.as_str(), "" | "MD_Surface");
    let opaque = matches!(m.blend.as_str(), "BLEND_Opaque" | "BLEND_Masked");
    let fx = master.starts_with("VFX") || master.contains("Decal") || master.contains("Invisible") || m.shading == "MSM_Unlit";
    let samples_albedo = m.referenced.iter().any(|t| {
        let u = t.to_ascii_uppercase();
        u.ends_with("_D") && u != "DEFAULTDIFFUSE" && !u.starts_with("VFX_") && !u.contains("NOISE")
    });
    let colour_vector = m.vectors.iter().any(|(k, _)| {
        let l = k.to_ascii_lowercase();
        l.contains("color") || l.contains("colour") || l.contains("tint")
    });
    surface && opaque && !fx && samples_albedo && !colour_vector
}

#[cfg(not(target_arch = "wasm32"))]
fn map_family(lib: &mut Library, server: &AssetServer, h: &Handle<StandardMaterial>, m: &MatJson, mut mat: StandardMaterial, log: &mut Log, family: Family, dir: usize) -> (StandardMaterial, SurfaceSpec) {
    let s = |k: &str, d: f32| m.scalar(k).unwrap_or(d);
    let vec = |k: &str, d: [f32; 4]| m.vector(k).unwrap_or(d);
    let v3 = |c: [f32; 4]| Vec3::new(c[0], c[1], c[2]);
    let mut p = SurfaceParams::default();
    match family {
        Family::Hidden => {
            log.map(format!("hidden: {} is HL helper geometry, not drawn at rest", m.master()), &[]);
            return (mat, SurfaceSpec { hidden: true, params: None });
        }
        Family::Decal(kind) => {
            p.mode = surfaces::MODE_DECAL;
            // Defaults below are the masters' own (Creator Kit graphs).
            let tint = |k: &str| v3(vec(k, [1.0; 4]));
            p.v[0] = (tint("D_Tint") * s("D_Brightness", 1.0)).extend(s("D_Desaturation", 0.0));
            // CheapContrast(0.75 * mask * Opacity Global, Opacity Contrast); channel 0 = A, 1 = R.
            p.v[1] = Vec4::new(0.75 * s("Opacity Global", 1.0), s("Opacity Contrast", 0.0), 0.0, 1.0);
            p.v[4] = Vec4::new(0.0, -1.0, 0.0, 0.0);
            match kind {
                DecalKind::TexCoords => {
                    surface_tex(lib, h, m, "Diffuse with alpha", None, &[Slot::Base], true, dir, log);
                    surface_tex(lib, h, m, "Normal", None, &[Slot::Normal], false, dir, log);
                    let grid = vec("Param", [4.0, 4.0, 0.0, 0.0]);
                    mat.uv_transform = sub_uv(1.0, [grid[0], grid[1]], s("Grid Number", 0.0));
                    // Roughness = diffuse.r + Roughness Bias; Metallic constant.
                    p.v[4] = Vec4::new(s("Roughness Bias", 0.7), s("Metallic", 0.0), 1.0, 0.0);
                    log.map(format!("atlas cell {} of {}x{}", s("Grid Number", 0.0), grid[0], grid[1]), &["Param", "Grid Number", "D_Tint", "D_Brightness", "D_Desaturation", "Opacity Global", "Opacity Contrast", "Roughness Bias", "Metallic"]);
                }
                DecalKind::Simple => {
                    surface_tex(lib, h, m, "BaseOpacity", None, &[Slot::Base], true, dir, log);
                    p.v[0] = Vec4::new(1.0, 1.0, 1.0, 0.0);
                    p.v[1] = Vec4::new(1.0, 0.0, 0.0, 1.0);
                }
                DecalKind::Mro => {
                    mat = map_generic(lib, server, h, m, mat, log);
                    p.v[0] = Vec4::new(1.0, 1.0, 1.0, 0.0) * s("Diffuse Brightness", 1.0);
                    p.v[0].w = 0.0;
                    p.v[1] = Vec4::new(s("Opacity", 1.0), 0.0, 0.0, 1.0);
                    if m.switch("Use UV Scaling") == Some(true) {
                        mat.uv_transform = bevy::math::Affine2::from_scale(Vec2::splat(s("UV scale", 1.0)));
                    }
                    log.map("decal MRO: Diffuse Brightness, Opacity, UV scale", &["Diffuse Brightness", "Opacity", "UV scale"]);
                }
                DecalKind::Moss => {
                    surface_tex(lib, h, m, "D_with alpha Texture", None, &[Slot::Base], true, dir, log);
                    surface_tex(lib, h, m, "Normal", None, &[Slot::Normal], false, dir, log);
                    let grunge = surface_tex(lib, h, m, "Mask Texture (packed)", None, &[Slot::Emissive], false, dir, log);
                    let scale = s("UV scale", 10.0);
                    mat.uv_transform = if m.switch("Separate_Texcoords") == Some(true) {
                        let g = vec("Grid_amount", [1.0, 1.0, 0.0, 0.0]);
                        sub_uv(scale, [g[0], g[1]], s("Grid Number", 0.0))
                    } else {
                        bevy::math::Affine2::from_scale(Vec2::splat(scale))
                    };
                    let alpha_mask = m.switch("Use_alpha_as_mask") == Some(true);
                    p.v[1] = Vec4::new(0.75 * s("Opacity Global", 4.0), s("Opacity Contrast", 3.0), if alpha_mask { 0.0 } else { 1.0 }, 1.0);
                    if !alpha_mask {
                        p.flags |= surfaces::F_RADIAL;
                        let c = s("Radial Center Position", 0.5);
                        p.v[2] = Vec4::new(c, c, s("Radial size", 0.5), s("Radial_gradient_contrast", 0.0));
                        if grunge {
                            p.flags |= surfaces::F_GRUNGE;
                            if m.switch("Invert Grunge") == Some(true) {
                                p.flags |= surfaces::F_GRUNGE_INVERT;
                            }
                            p.v[3] = Vec4::new(s("Opacity Grunge UV scale", 1.0), s("Opacity of Grunge", -1.0), 3.0, 0.0);
                        }
                    }
                    // (diffuse.r * 0.75 * Roughness Flattening + Roughness Bias) * MasterRoughness, at a mid diffuse.
                    mat.perceptual_roughness = ((0.35 * 0.75 * s("Roughness Flattening", 0.75) + s("Roughness Bias", 0.7)) * s("MasterRoughness", 1.0)).clamp(0.089, 1.0);
                    log.map(
                        format!("moss decal: UV scale {scale}, mask {}, radial {}, grunge {grunge}", if alpha_mask { "A" } else { "R" }, !alpha_mask),
                        &["UV scale", "Grid_amount", "Grid Number", "D_Tint", "D_Brightness", "D_Desaturation", "Opacity Global", "Opacity Contrast", "Radial Center Position", "Radial size", "Radial_gradient_contrast", "Opacity Grunge UV scale", "Opacity of Grunge", "Roughness Flattening", "Roughness Bias", "MasterRoughness"],
                    );
                }
                DecalKind::Stain => {
                    // HL's decal blend mode DBM_Stain: modulates the surface's colour.
                    surface_tex(lib, h, m, "OpacityMap", None, &[Slot::Base], false, dir, log);
                    p.flags |= surfaces::F_STAIN | surfaces::F_CONST_COLOR;
                    p.v[5] = Vec4::from(vec("Param", [0.5, 0.473161, 0.401041, 1.0]));
                    let use_tex = m.switch("Use_texture_mask") != Some(false);
                    let adjust = m.switch("Use Opacity Adjusters") != Some(false);
                    // OpacityMap.r [* CheapContrast(RadialGradient)].
                    p.v[1] = Vec4::new(if use_tex { 1.0 } else { 0.0 }, if use_tex { 0.0 } else { -1.0 }, 1.0, 1.0);
                    if adjust || !use_tex {
                        p.flags |= surfaces::F_RADIAL;
                        let c = vec("Radial_gradient_position", [0.494282, 0.514348, 1.0, 1.0]);
                        p.v[2] = Vec4::new(c[0], c[1], s("Radial size", 0.9), s("Radial_gradient_contrast", 3.0));
                    }
                    mat.alpha_mode = AlphaMode::Multiply;
                    mat.unlit = true;
                    log.map("stain decal (DBM_Stain): multiply by Param colour through OpacityMap x radial gradient", &["Param", "Radial size", "Radial_gradient_position", "Radial_gradient_contrast", "Roughness"]);
                }
                DecalKind::Wetness => {
                    // Kit graph (MM_P_Decal_Wetness_drips, DBM_Stain): BaseColor multiplies the
                    // surface; Roughness = lerp(Roughness Override Min, Max, Invert Roughness ? 1 - R : R)
                    // of `Opacity` (R) at UV0 [* UV scale]; Opacity = [CheapContrast(R * Opacity Global,
                    // Opacity Contrast) *] RadialGradientExponential(UV0, Radial Density). The waterline /
                    // Z masks are off by default and set by no MI.
                    surface_tex(lib, h, m, "Opacity", Some("T_Cairn_WaterTextures_MSK"), &[Slot::Base], false, dir, log);
                    if m.switch("Use UV Scaling") != Some(false) {
                        mat.uv_transform = bevy::math::Affine2::from_scale(Vec2::splat(s("UV scale", 0.6)));
                    }
                    p.flags |= surfaces::F_WET;
                    p.v[0] = v3(vec("BaseColor", [0.5, 0.5, 0.5, 1.0])).extend(0.0);
                    p.v[1] = Vec4::new(s("Opacity Global", 1.0), s("Opacity Contrast", 0.0), 1.0, 1.0);
                    let use_mask = m.switch("Use Mask for Opacity") != Some(false);
                    p.v[2] = Vec4::new(s("Radial Density", 3.0), if use_mask { 1.0 } else { 0.0 }, s("Roughness Override Min", 0.0), s("Roughness Override Max", 0.5));
                    p.v[3].x = if m.switch("Invert Roughness") != Some(false) { 1.0 } else { 0.0 };
                    // The stain colour multiplied in per channel (its hue kept), the wet specular in
                    // the additive F_SHEEN pass (surfaces.wgsl `wet_decal`).
                    p.flags |= surfaces::F_SHEEN;
                    mat.alpha_mode = AlphaMode::Multiply;
                    mat.unlit = true;
                    log.map(
                        format!("wetness decal (DBM_Stain): mask {use_mask}, roughness {}..{}", s("Roughness Override Min", 0.0), s("Roughness Override Max", 0.5)),
                        &["BaseColor", "Opacity Global", "Opacity Contrast", "Radial Density", "Roughness Override Min", "Roughness Override Max", "UV scale"],
                    );
                }
                DecalKind::Atlas => {
                    // Kit graph (MM_Sanc_Decal_Atlas, DBM_Stain): UV = UV0 * UV scale + (UV_Offset_X, _Y);
                    // BaseColor = D_Brightness * D_Tint * Desaturation(tex, D_Desaturation), multiplied in;
                    // Opacity = lerp(CheapContrast(tex.R * Opacity Global, Opacity Contrast) *
                    // RadialGradient(UV0, Radial Center Position, Radial size), mask.B at UV0 * Opacity
                    // Grunge UV scale, Opacity of Grunge). Roughness / Specular / Normal are not modelled
                    // under a multiply blend.
                    surface_tex(lib, h, m, "D_with alpha Texture", None, &[Slot::Base], true, dir, log);
                    let grunge = surface_tex(lib, h, m, "Mask Texture (packed)", Some("T_Cairn_WaterTextures_MSK"), &[Slot::Emissive], false, dir, log);
                    let scale = s("UV scale", 1.0);
                    mat.uv_transform = bevy::math::Affine2::from_scale_angle_translation(Vec2::splat(scale), 0.0, Vec2::new(s("UV_Offset_X", 0.0), s("UV_Offset_Y", 0.0)));
                    p.v[1] = Vec4::new(s("Opacity Global", 4.0), s("Opacity Contrast", 3.0), 1.0, 1.0);
                    p.flags |= surfaces::F_RADIAL | surfaces::F_STAIN;
                    // The wet layer (F_SHEEN pass): Roughness = tex.R * 0.75 * Roughness Flattening +
                    // Roughness Bias, Specular = Specular Bias + 0.5, Normal (at the atlas UVs). `Normal
                    // Power` (xy scale) is 1 in every MI and not modelled.
                    surface_tex(lib, h, m, "Normal", None, &[Slot::Normal], false, dir, log);
                    p.flags |= surfaces::F_SHEEN;
                    p.v[4] = Vec4::new(0.75 * s("Roughness Flattening", 0.75), s("Roughness Bias", 0.7), s("Specular Bias", 0.0) + 0.5, s("Normal Power", 1.0));
                    let c = s("Radial Center Position", 0.5);
                    p.v[2] = Vec4::new(c, c, s("Radial size", 1.0), 0.0);
                    if grunge {
                        p.flags |= surfaces::F_GRUNGE;
                        // `Channel select` (StaticComponentMaskParameter) defaults to B.
                        p.v[3] = Vec4::new(s("Opacity Grunge UV scale", 1.0), s("Opacity of Grunge", -1.0), 3.0, 0.0);
                    }
                    mat.alpha_mode = AlphaMode::Multiply;
                    mat.unlit = true;
                    log.map(
                        format!("atlas stain decal: UV scale {scale}, grunge {grunge}, wet specular pass"),
                        &["UV scale", "UV_Offset_X", "UV_Offset_Y", "D_Tint", "D_Brightness", "D_Desaturation", "Opacity Global", "Opacity Contrast", "Radial size", "Radial Center Position", "Opacity Grunge UV scale", "Opacity of Grunge", "Roughness Flattening", "Roughness Bias", "Specular Bias", "Normal", "Normal Power"],
                    );
                }
                DecalKind::VfxStain => {
                    surface_tex(lib, h, m, "Diffuse Texture", None, &[Slot::Base], true, dir, log);
                    // `AlphaChannel` (a channel mask): the opacity's channel (shader: 0 A, 1 R, 2 G, 3 B).
                    let a = vec("AlphaChannel", [0.0, 0.0, 0.0, 1.0]);
                    let ch = [(1.0, a[0]), (2.0, a[1]), (3.0, a[2]), (0.0, a[3])].into_iter().fold((0.0, f32::MIN), |b, c| if c.1 > b.1 { c } else { b }).0;
                    p.v[0] = v3(vec("Base Color", [1.0; 4])).extend(0.0);
                    p.v[1] = Vec4::new(s("Opacity Amount", 1.0), 0.0, ch, 1.0);
                    // `Use SubUVs`: the four Sanctuary damp shapes sit in a 2x2 atlas (MIs Frame 0..3).
                    if m.switch("Use SubUVs") == Some(true) {
                        mat.uv_transform = sub_uv(1.0, [2.0, 2.0], s("Frame", 0.0));
                    }
                    p.flags |= surfaces::F_STAIN;
                    mat.alpha_mode = AlphaMode::Multiply;
                    mat.unlit = true;
                    log.map(
                        format!("damp stain decal: multiply by Base Color x texture through channel {ch} (mesh decal), frame {}", s("Frame", 0.0)),
                        &["AlphaChannel", "Base Color", "Opacity Amount", "Frame", "Diffuse Texture"],
                    );
                }
                DecalKind::DiffOpacity => {
                    surface_tex(lib, h, m, "Diffuse/SRO", None, &[Slot::Base], false, dir, log);
                    surface_tex(lib, h, m, "Normal", None, &[Slot::Normal], false, dir, log);
                    if surface_tex(lib, h, m, "Opacity", None, &[Slot::Emissive], false, dir, log) {
                        p.flags |= surfaces::F_OPACITY_TEX;
                    }
                    p.flags |= surfaces::F_GREY_BASE | surfaces::F_SPHERE;
                    p.v[0] = (v3(vec("Tint", [1.0; 4])) * s("D_Brightness", 1.0)).extend(0.0);
                    p.v[1] = Vec4::new(0.75 * s("Opacity Global", 1.0), s("Opacity Contrast", 0.0), 1.0, 1.0);
                    let c = s("Radial Center Position", 0.5);
                    p.v[2] = Vec4::new(c, c, s("Radial size", 0.5), 0.0);
                    p.v[3].w = s("Radial Edge Softness", 4.0);
                    p.v[4] = Vec4::new(s("Roughness Bias", 0.0), s("Metallic", 0.0), 1.0, s("Radial Hardness", 0.0));
                    p.v[6] = Vec4::new(s("Diffuse Intensify", 1.0), 1.0, 0.0, 0.0);
                    mat.uv_transform = bevy::math::Affine2::from_scale(Vec2::splat(s("UV scale", 1.0)));
                    // Wet / grunge floor decals (`M_HW_Decal_Grunge2`, `grunge3`, `M_Cav_Decal_Wet_*`,
                    // Tint ≈ black over the Cairn water masks): drawn as opaque-ish black paint they
                    // were the black splotches on the Great Hall floor (tester living-2 / layers).
                    // UE blends them into the GBuffer as darkened, wet stone, not paint: multiply
                    // the surface towards wet-stone darkening instead (`OPENHL_WET_DECALS=0` = old).
                    if v3(vec("Tint", [1.0; 4])).max_element() < 0.1 && !std::env::var("OPENHL_WET_DECALS").is_ok_and(|v| v == "0") {
                        p.flags |= surfaces::F_STAIN | surfaces::F_CONST_COLOR;
                        p.v[5] = Vec4::new(WET_DARKEN, WET_DARKEN, WET_DARKEN, 1.0);
                        mat.alpha_mode = AlphaMode::Multiply;
                        mat.unlit = true;
                        log.map("wet decal (black tint): multiply towards wet stone", &["Tint"]);
                    }
                }
            }
            // The shader applies colour and opacity itself.
            mat.base_color = Color::WHITE;
            if !matches!(mat.alpha_mode, AlphaMode::Multiply | AlphaMode::Premultiplied) {
                mat.alpha_mode = AlphaMode::Blend;
            }
        }
        Family::Glass => {
            // MM_Glass_Textured_OpaqueCubeMap: the kit graph, whose parameter set is the retail
            // master's (its cooked name table; `Interior_Cube_Map`, `Bluriness Cube`, `Daytime /
            // Nighttime Min / Max`, `Refract Ratio` and `AdjustForDayNight` in the MIs are stale,
            // from an older parent), and whose maths matches HL's compiled base pass (`material_shader`
            // example). Layout: surfaces.wgsl mode 2.
            mat = map_generic(lib, server, h, m, mat, log);
            p.mode = surfaces::MODE_GLASS;
            // Color Glass is the albedo; HL's `ColorTint*` vectors tint the emissive only.
            mat.base_color = Color::WHITE;
            // UE F0 = 0.08 × Specular; Bevy F0 = 0.16 × reflectance².
            mat.reflectance = (0.5 * s("Specular", 0.5)).max(0.0).sqrt();
            let (int_ext, lock, fake_ext, use_hdr, use_fake_int) = (s("Int Ext Switch", 1.0), s("LockSwitch", 1.0), s("FakeExtSwitch", -1.0), s("UseHDR", -1.0), s("UseFakeInt", -1.0));
            p.v[0] = (v3(vec("ColorTint_Locked", [1.0; 4])) * s("EmissiveIntensity_Locked", 1.0)).extend(0.0);
            p.v[1] = Vec4::new(int_ext, lock, fake_ext, s("UseMaskSwitch", 1.0));
            p.v[2] = Vec4::new(use_hdr, use_fake_int, s("Opacity", 0.0), s("FakeIntStrength", 1.0));
            p.v[3] = v3(vec("NightTimeColor", [1.0; 4])).extend(s("Day Value", 10.0));
            p.v[4] = v3(vec("FakeExtColorTint", [1.0; 4])).extend(s("RealExtBrightness", 10.0));
            // MF_BitwiseMasking: the light group's bit in MP_EnvironmentalGlobals'
            // WindowGroupLightsOffMask (4 bytes; its collection default [1, 0, 0, 0]).
            let group = s("WindowLightGroup", 0.0).clamp(0.0, 31.0) as u32;
            let mask = WINDOW_GROUP_LIGHTS_OFF_MASK.iter().enumerate().fold(0u32, |a, (i, b)| a | ((*b as u32 & 0xff) << (8 * i)));
            let off = if mask & (1 << group) != 0 { 1.0 } else { 0.0 };
            p.v[5] = Vec4::new(s("Parallax Depth", 0.0), s("Height Ratio", 0.0), s("Fake Ext Blur", 0.0), off);
            p.v[6] = v3(vec("Center Offset (V3)", [0.0, 0.0, 400000.0, 0.0])).extend(s("Night Intensity ON", 25.0));
            p.v[7] = v3(vec("Max Parallax Size", [1e6, 1e6, 1e6, 1.0])).extend(s("Night Intensity OFF", 1.0));
            if fake_ext >= 0.0 {
                mat.emissive_texture = None;
                let ok = if use_hdr >= 0.0 {
                    // A TextureCube: exported as its six faces in one strip (hlassets `cube_strip`).
                    surface_tex(lib, h, m, "RealExtCube", Some("T_BlankCubemap_HDR"), &[Slot::Emissive], false, dir, log)
                } else {
                    surface_tex(lib, h, m, "FakeExtDiffuse", None, &[Slot::Emissive], true, dir, log)
                };
                if ok {
                    p.flags |= surfaces::F_TEX_A;
                }
            }
            if int_ext < 0.0 && use_fake_int >= 0.0 {
                mat.occlusion_texture = None;
                if surface_tex(lib, h, m, "NightMask", Some("T_HW_EXT_Window_Mask16_D"), &[Slot::Occlusion], true, dir, log) {
                    p.flags |= surfaces::F_TEX_B;
                }
            }
            log.map(
                "glass: kit graph (R3 fake exterior / cube parallax, locked / day-value / day-night window emissive, mask) ; reflectance <- Specular",
                &[
                    "ColorTint_Locked", "EmissiveIntensity_Locked", "Specular", "Int Ext Switch", "LockSwitch", "FakeExtSwitch", "UseMaskSwitch", "UseHDR", "UseFakeInt", "Opacity", "FakeIntStrength",
                    "NightTimeColor", "Day Value", "FakeExtColorTint", "RealExtBrightness", "WindowLightGroup", "Parallax Depth", "Height Ratio", "Fake Ext Blur", "Center Offset (V3)", "Max Parallax Size",
                    "Night Intensity ON", "Night Intensity OFF", "Color Glass", "MRO", "Normal", "RealExtCube", "FakeExtDiffuse", "NightMask",
                ],
            );
        }
        Family::Window => {
            p.mode = surfaces::MODE_WINDOW;
            surface_tex(lib, h, m, "WindowDiffuse", None, &[Slot::Base], true, dir, log);
            surface_tex(lib, h, m, "Window_Surface_Normal", None, &[Slot::Normal], false, dir, log);
            if surface_tex(lib, h, m, "InteriorDiffuse", None, &[Slot::Emissive], true, dir, log) {
                p.flags |= surfaces::F_TEX_A;
            }
            if surface_tex(lib, h, m, "InteriorEmissive", None, &[Slot::Occlusion], true, dir, log) {
                p.flags |= surfaces::F_TEX_B;
            }
            mat.base_color = Color::WHITE;
            mat.perceptual_roughness = 0.15;
            mat.metallic = 0.0;
            // The interior lights flicker between these (UE nits); their geometric mean.
            let brightness = (s("Flicker Low Brightness", 1.0).max(0.01) * s("Flicker High Brightness", 10.0).max(0.01)).sqrt();
            p.v[0] = v3(vec("Interior Color Tint", [1.0; 4])).extend(0.0);
            p.v[1] = v3(vec("Interior Color", [1.0; 4])).extend(0.0);
            p.v[2] = Vec4::new(s("Parallax Depth", 0.0), s("Height Ratio", 0.0), brightness, 0.0);
            log.map(
                "window: interior picture (UV1, BumpOffset) under the glass, night glow",
                &["Interior Color Tint", "Interior Color", "Parallax Depth", "Height Ratio", "Flicker Low Brightness", "Flicker High Brightness", "MRO Map", "exterior_Cube_Map"],
            );
        }
        Family::FakeExt => {
            p.mode = surfaces::MODE_FAKE_EXT;
            surface_tex(lib, h, m, "Window_Surface_Diffuse", None, &[Slot::Base], true, dir, log);
            surface_tex(lib, h, m, "Window_Surface_Normal", None, &[Slot::Normal], false, dir, log);
            if surface_tex(lib, h, m, "FakeExtDiffuse", None, &[Slot::Emissive], true, dir, log) {
                p.flags |= surfaces::F_TEX_A;
            }
            mat.base_color = Color::WHITE;
            mat.perceptual_roughness = 0.15;
            mat.metallic = 0.0;
            p.v[0] = v3(vec("Day_FakeExt_ColorTint", [1.0; 4])).extend(0.0);
            p.v[1] = v3(vec("Night_FakeExt_ColorTint", [0.214489, 0.238756, 0.282552, 1.0])).extend(0.0);
            p.v[2] = Vec4::new(s("Parallax Depth", 0.0), s("Height Ratio", 0.0), s("Opacity", 1.0), s("Blur Factor", 3.0));
            p.v[3] = Vec4::new(
                s("Day_FakeExt_ScatteredLight_Transmission", 1.0),
                s("Night_FakeExt_ScatteredLight_Transmission", 10.0),
                s("Day_Diffuse_ScatteredLight_Transmission", 0.1),
                s("Night_Diffuse_ScatteredLight_Transmission", 1.0),
            );
            log.map(
                "fake exterior: picture (UV1, BumpOffset, blurred) lit by the scene's light",
                &["Day_FakeExt_ColorTint", "Night_FakeExt_ColorTint", "Parallax Depth", "Height Ratio", "Opacity", "Blur Factor", "Day_FakeExt_ScatteredLight_Transmission", "Night_FakeExt_ScatteredLight_Transmission", "Day_Diffuse_ScatteredLight_Transmission", "Night_Diffuse_ScatteredLight_Transmission"],
            );
        }
        Family::Water => {
            p.mode = surfaces::MODE_WATER;
            p.flags |= surfaces::debug_flags();
            if surfaces::water_probes() {
                p.flags |= surfaces::F_WATER_PROBES;
            }
            let master = m.master();
            let (abs, sca) = if master == "MM_CavDungeon_OptimisedWater_01" {
                surfaces::slw_from_coefficients(vec("Absorption Coefficients", [0.6, 0.05, 0.005, 1.0]), vec("Scattering Coefficients", [1.0, 1.0, 1.0, 0.0]))
            } else {
                surfaces::slw_from_distance(vec("Absorption", [40.0, 90.0, 130.0, 3.0]), vec("Scattering", [1.1, 1.1, 1.0, 0.75]))
            };
            let river = master.starts_with("MM_River");
            // Detail normals: (texture, tile m, intensity) per master.
            let (tex, tile, intensity) = if river {
                (surface_tex(lib, h, m, "Normal Texture", Some("VFX_T_RiverNormal_N"), &[Slot::Emissive], false, dir, log), s("Normal tiling", 1500.0) * 0.01, s("Normal intensity", 0.4))
            } else if master == "MM_CavDungeon_OptimisedWater_01" {
                (surface_tex(lib, h, m, "Normal", Some("T_Waves_N"), &[Slot::Emissive], false, dir, log), 0.01 / s("Normal Scale", 0.005).max(1e-4), s("Normal Intensity", 0.07) * 2.0)
            } else {
                (surface_tex(lib, h, m, "Detail Normal Texture", None, &[Slot::Emissive], false, dir, log), s("Detail Normal Tiling", 1500.0) * 0.01, s("detail normal intensity", 0.13))
            };
            if tex {
                p.flags |= surfaces::F_TEX_A;
            }
            p.v[0] = abs.extend(tile.max(0.05));
            p.v[1] = sca.extend(intensity);
            // Water F0 0.02 (Bevy reflectance: f0 = 0.16 r²).
            p.v[2] = Vec4::new(0.0, 0.0, (0.02f32 / 0.16).sqrt(), 1.0);
            if river {
                p.flags |= surfaces::F_RIVER;
                if surface_tex(lib, h, m, "Foam Texture", Some("VFX_T_RiverDetail_D"), &[Slot::Occlusion], false, dir, log) {
                    p.flags |= surfaces::F_TEX_B;
                }
                // Flow (MF_GetFlowNormalized): the shader reads the flow vector from the mesh's UV0 and
                // vertex colours × the High / Low Frequency Multipliers and clamps its length to
                // [Minimum, Maximum Flow Speed] (cm/s, MF defaults 0 / 800); × Global Speed.
                // Packed: x = round(Maximum) × 10 + min(Global Speed, 9.99).
                let max_flow = s("Maximum Flow Speed", 800.0).round().max(0.0);
                p.v[2].x = max_flow * 10.0 + s("Global Speed", 0.75).clamp(0.0, 9.99);
                p.v[2].y = s("Foam Intensity", 1.0);
                p.v[3] = v3(vec("Foam Tint", [0.833333, 0.833333, 0.833333, 1.0])).extend(s("Foam/scattering/vertex displacement tiling", 500.0) * 0.01);
                // MM_RiverDefault foam / scattering / lake (surfaces.wgsl `water`); master defaults
                // as fallbacks. The static switches the river MIs set:
                for (sw, f) in [("Blend River To Lake", surfaces::F_LAKE), ("Use texture for time offset", surfaces::F_FOAM_OFFSET), ("Brightenfoam", surfaces::F_BRIGHTEN_FOAM), ("Foam scattering and absorption controls", surfaces::F_FOAM_CTRL)] {
                    let default = sw == "Use texture for time offset";
                    if m.switch(sw).unwrap_or(default) {
                        p.flags |= f;
                    }
                }
                let scat = vec("Scattering", [1.1, 1.1, 1.0, 0.75]);
                let scat_foam = vec("Scattering foam", [1.1, 1.1, 1.0, 7.5]);
                // Scattering B = Scattering.rgb × lerp(1, G, contrast) × Scattering foam.rgb × .a (per cm / 1000 → per m).
                p.v[4] = Vec3::new(scat[0] * scat_foam[0], scat[1] * scat_foam[1], scat[2] * scat_foam[2]).extend(0.0) * scat_foam[3] * 0.1;
                p.v[4].w = s("Scattering/absorption foam contrast detail", 0.5);
                let (abs_foam, _) = surfaces::slw_from_distance(vec("Absorption foam", [40.0, 90.0, 130.0, 3.0]), [0.0; 4]);
                p.v[5] = abs_foam.extend(s("Brighten Foam", 10.0));
                let (lake_abs, lake_sca) = surfaces::slw_from_distance(vec("Absorption lake body", [75.0, 85.0, 100.0, 1.75]), vec("Scattering lake body", [0.75, 1.0, 1.0, 0.1]));
                let h = surfaces::halves;
                // .w: MF_FoamMask (TEXCOORD_2 band) controls for the foam and the scattering masks.
                p.v[6] = lake_sca.extend(h(s("Foam Mask Sharpness", 0.3), s("Foam Mask Intensity", 2.0)));
                p.v[7] = lake_abs.extend(h(s("Scattering/absorption - mask sharpness", 0.3), s("Scattering/absorption - mask intensity", 2.0)));
                p.v[8] = Vec4::new(
                    h(s("Edge scattering/absorption - mask sharpness", 5.0), s("Edge scattering/absorption - Mask Intensity", 10.0)),
                    h(s("Scattering/absoprtion - Angle Sensitivity Mask", 20.0), s("foam depth fade", 100.0) * 0.01),
                    h(s("Edge Foam Mask Sharpness", 5.0), s("Edge Foam Msk Intensity", 10.0)),
                    h(s("Foam Mask - Angle Sensitivity", 20.0), s("Foam flow intensity", 0.002)),
                );
                p.v[9] = Vec4::new(
                    h(s("High Frequency Multiplier", 1.0), s("Low Frequency Multiplier", 1.0)),
                    h(s("Foam Offset - tiling", 500.0) * 0.01, s("Foam offset - flow intensity", 0.06)),
                    h(s("Foam Offset large - tiling", 1200.0) * 0.01, s("Foam offset large - flow intensity", 0.35)),
                    h(s("Minimum Flow Speed", 0.0), s("Foam Speed", 0.5)),
                );
            }
            mat.base_color = Color::WHITE;
            mat.alpha_mode = AlphaMode::Premultiplied;
            mat.perceptual_roughness = 0.08;
            // One-sided like HL's: river splines carry a second, downward-facing surface for the
            // view from under water, which seen from above stacks a mirrored layer on top.
            mat.double_sided = false;
            mat.cull_mode = Some(bevy::render::render_resource::Face::Back);
            log.map(
                format!("single layer water: absorption {:.3}/m, scattering {:.4}/m{}", abs, sca, if river { ", river flow + foam" } else { "" }),
                &["Absorption", "Scattering", "Absorption Coefficients", "Scattering Coefficients", "Normal tiling", "Normal intensity", "Detail Normal Tiling", "detail normal intensity", "Normal Scale", "Normal Intensity", "Minimum Flow Speed", "Maximum Flow Speed", "Global Speed", "Foam Intensity", "Foam Tint", "Foam/scattering/vertex displacement tiling", "High Frequency Multiplier", "Low Frequency Multiplier", "Scattering foam", "Absorption foam", "Scattering lake body", "Absorption lake body", "Scattering/absorption foam contrast detail", "Brighten Foam", "Edge scattering/absorption - mask sharpness", "Edge scattering/absorption - Mask Intensity", "Scattering/absoprtion - Angle Sensitivity Mask", "foam depth fade", "Edge Foam Mask Sharpness", "Edge Foam Msk Intensity", "Foam Mask - Angle Sensitivity", "Foam flow intensity", "Foam Offset - tiling", "Foam offset - flow intensity", "Foam Offset large - tiling", "Foam offset large - flow intensity", "Foam Speed", "Foam Mask Sharpness", "Foam Mask Intensity", "Scattering/absorption - mask sharpness", "Scattering/absorption - mask intensity"],
            );
        }
        Family::Waterfall => {
            p.mode = surfaces::MODE_WATERFALL;
            let master = m.master();
            let tex = match master {
                "MM_waterfall" => surface_tex(lib, h, m, "Whitewater Texture", None, &[Slot::Emissive], true, dir, log),
                "MM_waterfallBase" => surface_tex(lib, h, m, "Param", None, &[Slot::Emissive], true, dir, log),
                _ => surface_tex(lib, h, m, "Diffuse/Tessellation Texture", Some("VFX_T_WaterfallFoam_Packed_D"), &[Slot::Emissive], true, dir, log),
            };
            if tex {
                p.flags |= surfaces::F_TEX_A;
            }
            let deep = v3(vec("Deep Water Color", [0.016165, 0.022865, 0.029167, 0.0]));
            let foam = v3(vec("Foam Color", [1.0; 4]));
            match master {
                "MM_waterfall" => {
                    let t1 = s("T1Tiling", 0.24);
                    let stretch = s("UV Stretch", 2.46);
                    p.v[0] = deep.extend(0.05);
                    p.v[1] = foam.extend(s("Whitewater Strength", 0.6) * 2.0);
                    p.v[2] = Vec4::new(t1, t1 / stretch.max(0.1), s("T1ScrollSpeed1", 0.0), s("T1ScrollSpeed2", 2.0));
                    p.v[3] = Vec4::new(s("T2Tiling", 0.39) / t1.max(1e-3), s("T2ScrollSpeed2", 2.0) / s("T1ScrollSpeed2", 2.0).max(1e-3), 1.0, 0.0);
                }
                "MM_waterfallBase" => {
                    p.v[0] = deep.extend(0.0);
                    p.v[1] = foam.extend(s("T1 Alpha", 1.6));
                    p.v[2] = Vec4::new(s("T1TilingX", 0.71), s("T1TilingY", 0.52), s("T1ScrollSpeed1", 0.0), s("T1ScrollSpeed2", 1.46));
                    p.v[3] = Vec4::new(s("T2TilingX", 0.33) / s("T1TilingX", 0.71).max(1e-3), s("T2ScrollSpeed2", 0.43) / s("T1ScrollSpeed2", 1.46).max(1e-3), 0.5, 0.0);
                    // Creator Kit graph: BaseColor = Spray Color x m, opacity = DepthFade(m x VC.r) with
                    // m = saturate(max(T1.r x T1 Alpha, T2.r x T2 Alpha) x VC.g^Exp_1 x B_1): the painted
                    // vertex colours shape the plunge-pool spray. Without them the whole half-disc card
                    // showed as a flat brown parallelogram at the fall's foot (trailer f10, v24).
                    p.v[1] = v3(vec("Spray Color", [0.651931, 0.695235, 0.7125, 0.0])).extend(s("T1 Alpha", 1.0));
                    p.v[4] = Vec4::new(2.0, s("Exp_1", 2.0), s("B_1", 2.0), 0.0);
                }
                "MM_waterfall_Proxy" => {
                    // The distant stand-ins (Creator Kit graph): streaks M = max(foam.r x blob.b) of two
                    // panners; BaseColor = lerp(lerp(Shallow, Deep, M x 0.8), white, M x 0.55), opacity =
                    // OpacityFloor + M x 0.8. At most 55 % white over the water colour: through the
                    // whitewater branch below (pure white foam x 1.5) every distant fall was a solid white
                    // sheet (trailer f10, render lead v24).
                    let shallow = v3(vec("Shallow Water Color", [0.090704, 0.134881, 0.141667, 0.0]));
                    let mult = s("Base Color Multiplier", 0.8);
                    let (t1, t2) = (s("Tiling1", 0.4), s("Tiling2", 0.606752));
                    let speed_y = s("SpeedY", 1.0);
                    p.v[0] = shallow.extend(s("OpacityFloor", 0.25));
                    p.v[1] = (deep.lerp(shallow, 0.2) * 0.45 + Vec3::splat(0.55)).extend(mult);
                    p.v[2] = Vec4::new(s("Global Tiling Width", 1.866666) * t1, s("Global Tiling Length", 4.0) * t1, 0.0, speed_y * 0.9);
                    p.v[3] = Vec4::new(t2 / t1.max(1e-3), 1.15 / 0.9, 0.2, 0.0);
                }
                _ => {
                    let speed = s("Speed Large", 0.39) * s("Global Speed", 1.0);
                    p.v[0] = deep.extend(s("Base Opacity", 0.08));
                    p.v[1] = foam.extend(s("Foam Multiplier", 1.0) * 1.5);
                    p.v[2] = Vec4::new(s("Global Tiling Width", 1.87) * s("Tiling Large", 0.31), s("Global Tiling Length", 4.0) * s("Tiling Large", 0.31), 0.0, speed);
                    p.v[3] = Vec4::new(s("Tiling Large2", 0.48) / s("Tiling Large", 0.31).max(1e-3), s("Speed Large2", 0.76) / s("Speed Large", 0.39).max(1e-3), s("FadeDistance", 20.0) * 0.01, 0.0);
                    if master == "MM_waterfall_Whitewater" {
                        // Creator Kit graph: the foam is eroded by the mesh's painted vertex colours,
                        // foam = (M - 1 + (VC.g + VC.b) x Foam Multiplier + Alpha Erosion Amount) x M with
                        // M = streaks x Base Color Multiplier, and opacity = max(depth (>= Depth
                        // Transparency Min) + foam, Base Opacity) x VC.a. Without the vertex colours
                        // every fall was a uniform white card with hard edges (trailer f10, v24).
                        p.v[1].w = s("Base Color Multiplier", 0.8);
                        p.v[4] = Vec4::new(1.0, s("Foam Multiplier", 1.0), s("Alpha Erosion Amount", 0.5), s("Depth Transparency Min", 0.2));
                    }
                }
            }
            mat.base_color = Color::WHITE;
            mat.alpha_mode = AlphaMode::Blend;
            mat.double_sided = true;
            mat.cull_mode = None;
            log.map(format!("waterfall: two panned foam layers ({master})"), &["Deep Water Color", "Foam Color", "Whitewater Strength", "T1Tiling", "UV Stretch", "T1ScrollSpeed1", "T1ScrollSpeed2", "T2Tiling", "T2ScrollSpeed2", "Base Opacity", "Foam Multiplier", "Global Tiling Width", "Global Tiling Length", "Tiling Large", "Speed Large", "Tiling Large2", "Speed Large2", "FadeDistance", "Global Speed", "T1 Alpha", "T1TilingX", "T1TilingY", "T2TilingX"]);
        }
        Family::SkyDome => {
            sky_dome(lib, h, m, &mut mat, &mut p, dir, log);
        }
    }
    (mat, SurfaceSpec { hidden: false, params: Some(p) })
}

/// The Great Hall's enchanted ceiling (`VFX_BP_GH_MagicalCeiling_Stars_Constant`, objects::magic
/// `Ceiling`): its four unlit dome masters from the Creator Kit graphs (surfaces.wgsl mode 7 has the
/// maths and the `v` layouts). Every emissive goes through MF_BloomAdaptation /
/// MF_EmissiveAdaptation (display-referred: no exposure gain, the runtime multipliers taken as 1,
/// the layers.rs convention). The masked skies' DitherTemporalAA is drawn as its TAA-resolved
/// coverage (alpha blend) instead of a screen-door pattern, so the clouds on the same dome are
/// sorted after them (depth bias).
#[cfg(not(target_arch = "wasm32"))]
fn sky_dome(lib: &mut Library, h: &Handle<StandardMaterial>, m: &MatJson, mat: &mut StandardMaterial, p: &mut SurfaceParams, dir: usize, log: &mut Log) {
    let s = |k: &str, d: f32| m.scalar(k).unwrap_or(d);
    let vec = |k: &str, d: [f32; 4]| m.vector(k).unwrap_or(d);
    let v3 = |c: [f32; 4]| Vec3::new(c[0], c[1], c[2]);
    p.mode = surfaces::MODE_SKYDOME;
    p.gain = 1.0;
    let master = m.master();
    match master {
        "VFX_GH_MM_SkyDome_Day" => {
            // Emissive = BloomAdaptation(Blend_Screen(SunGlow * SunGlow Brightness,
            //   PartialSaturation(lerp(Emissive Map * Emissive Brightness, Emissive Fresnel Color,
            //   saturate(Fresnel(Fresnel Emissive Power) * Fresnel Emissive Strength)))))
            //   * DitherTemporalAA(VertexColor.G * Vertex_Mult) * Opacity; OpacityMask = the same
            // mask (clip 1/3). The Diffuse / Sun Glow samples are unwired in the graph; `Use
            // Distrotion` (MF_Distort_Texture) is off in the only MI.
            p.flags |= surfaces::F_SKY_DAY;
            surface_tex(lib, h, m, "Emissive Map", Some("base_black_d"), &[Slot::Base], true, dir, log);
            p.v[0] = (v3(vec("SunGlow", [1.0; 4])) * s("SunGlow Brightness", 1.0)).extend(s("Emissive Brightness", 0.0));
            p.v[1] = v3(vec("Emissive Fresnel Color", [0.0, 0.0, 0.0, 1.0])).extend(s("Fresnel Emissive Strength", 0.0));
            let desat = if m.switch("Use Partial Desaturation") == Some(true) { (1.0 - s("Saturation", 1.0)).min(1.0) } else { 0.0 };
            p.v[2] = Vec4::new(s("Fresnel Emissive Power", 1.0), desat, s("Vertex_Mult", 1.2), s("Opacity", 1.0));
            if m.switch("Use Distrotion") == Some(true) {
                log.map("sky dome day: `Use Distrotion` (MF_Distort_Texture) not modelled", &["Use Distrotion"]);
            }
            log.map(
                "sky dome day (kit graph): screen(sun glow, desaturated emissive) x resolved DitherTemporalAA(VC.G x Vertex_Mult) x Opacity",
                &["SunGlow", "SunGlow Brightness", "Emissive Brightness", "Emissive Fresnel Color", "Fresnel Emissive Strength", "Fresnel Emissive Power", "Saturation", "Use Partial Desaturation", "Vertex_Mult", "Opacity"],
            );
        }
        "VFX_MM_GH_SkyDome_StarsMask" => {
            // Emissive = EmissiveAdaptation(Blend_Screen(lerp(MoonGlow Low, High, saturate(Moon
            //   Glow.R at UV0 + offset)) * MoonGlow Brightness, CloudTexture(UV0 x (1, 2)) * CloudColor
            //   * (Sky Mask.R(BumpOffset(UV0 x (10, 8), FarStar)) * 3 + Sky Mask.R(BumpOffset(UV0 x
            //   (7, 5.5), NearStar))) * Stars_Mult)) * VertexColor; OpacityMask = DitherTemporalAA(
            //   VertexColor.R * Vertex_Mult * TransparencyRampFade_Inverse). `Emissive Intensity` is
            // unwired in the graph.
            p.flags |= surfaces::F_SKY_STARS;
            surface_tex(lib, h, m, "CloudTexture", Some("VFX_T_GH_Skydome_Skynight_NoColor_D"), &[Slot::Base], true, dir, log);
            surface_tex(lib, h, m, "Sky Mask", Some("VFX_T_GH_Skydome_Stars_2_MSK"), &[Slot::Emissive], false, dir, log);
            surface_tex(lib, h, m, "Moon Glow", Some("T_CM_Moon_Atmosphere_O"), &[Slot::Occlusion], false, dir, log);
            let b = s("MoonGlow Brightness", 1.0);
            p.v[0] = v3(vec("CloudColor", [1.0; 4])).extend(s("Stars_Mult", 3.0));
            p.v[1] = (v3(vec("MoonGlow Low", [1.0; 4])) * b).extend(s("FarStar_BumpOffset", -1.0));
            p.v[2] = (v3(vec("MoonGlow High", [1.0; 4])) * b).extend(s("NearStar_BumpOffset", -6.0));
            p.v[3] = Vec4::new(s("MoonGlow Offset U", 0.0), s("MoonGlow Offset V", 0.0), s("Vertex_Mult", 1.2) * s("TransparencyRampFade_Inverse", 1.0), 0.0);
            log.map(
                "sky dome stars (kit graph): screen(moon glow, night clouds x parallax stars) x VC, resolved DitherTemporalAA mask",
                &["CloudColor", "Stars_Mult", "MoonGlow Low", "MoonGlow High", "MoonGlow Brightness", "MoonGlow Offset U", "MoonGlow Offset V", "FarStar_BumpOffset", "NearStar_BumpOffset", "Vertex_Mult", "TransparencyRampFade_Inverse"],
            );
        }
        _ => {
            // VFX_MM_GH_SkyDome_Clouds (night) / _CloudsDay: A = Cloud.R(near UV) [* Cloud Near
            // Opacity + saturate(1 - smoothstep(0, 0.5, that)) * CloudFar.R(far UV, mip bias 1) *
            // CloudFar Opacity]; Emissive = BloomAdaptation(lerp(lerp(Shadow Low, High, A),
            // lerp(Rim Low, High, A) * Cloud Edge Emissive Intensity, saturate(A) * |1 - A|^Edge
            // Softness * Cloud Edge.R(near UV) * Cloude Edge Mask.R(UV0 + offset) * k)) * Emissive
            // Opacity (k = CloudEdgeMash Intensity / CloudEdge Opacity); Opacity = VertexColor.R *
            // VertexMesh_Mask * saturate(A) * Opacity Intensity. near UV = Panner(TileUV(1 - (1 - D) *
            // (1 - UV0)), Time * Cloud Speed, (0.003, 0.005)), D = (1, -1) * DistortionTexture.GR(
            // TileAndPan) * DistortionStrength / 1000; far UV the same with the far parameters
            // over BumpOffset(UV0, CloudFar_BumpOffset).
            let day = master == "VFX_MM_GH_SkyDome_CloudsDay";
            p.flags |= surfaces::F_SKY_CLOUDS;
            surface_tex(lib, h, m, "Cloud Texture", Some("T_GreatHallClouds_D"), &[Slot::Base], true, dir, log);
            surface_tex(lib, h, m, "Cloud Edge", Some("T_GreatHallCloudsEdge_D"), &[Slot::Emissive], true, dir, log);
            surface_tex(lib, h, m, "Cloude Edge Mask", Some("T_GreatHallCloudsEmissiveMask_D"), &[Slot::Occlusion], true, dir, log);
            surface_tex(lib, h, m, "DistortionTexture", Some("VFX_T_Swirl_FlowMapDiffTile_Warp_FM"), &[Slot::MetalRough], false, dir, log);
            if day && surface_tex(lib, h, m, "Cloud Far Texture", Some("T_GreatHallClouds_D"), &[Slot::Normal], true, dir, log) {
                p.flags |= surfaces::F_SKY_FAR;
            }
            let eo = s("Emissive Opacity", 1.0);
            let rim = s("Cloud Edge Emissive Intensity", 1.0) * eo;
            p.v[0] = Vec4::new(s("Cloud Tile X", 1.0), s("Cloud Tile Y", 1.0), s("Cloud Speed", 0.0), if day { s("Cloud Near Opacity", 1.0) } else { 1.0 });
            p.v[1] = Vec4::new(s("Cloud Far Tile X", 6.0), s("Cloud Far Tile Y", 4.5), s("Cloud Far Speed", 1.0), s("CloudFar Opacity", 1.0));
            p.v[2] = Vec4::new(s("DistortionTileX", 1.0), s("DistortionTileY", 1.0), s("DistortionPanX", 0.0), s("DistortionPanY", 0.2));
            p.v[3] = Vec4::new(s("DistortionTileFarX", 1.0), s("DistortionTileFarY", 1.0), s("DistortionPanFarX", 0.0), s("DistortionPanFarY", 0.2));
            p.v[4] = Vec4::new(s("DistortionStrength", 0.1) * 0.001, s("DistortionFarStrength", 0.1) * 0.001, s("CloudFar_BumpOffset", -1.0), s("Edge Softness", 0.8));
            p.v[5] = (v3(vec("Shadow Color Low", [0.049707, 0.122139, 0.194618, 1.0])) * eo).extend(s("CloudEdge Offset U", 0.0));
            p.v[6] = (v3(vec("Shadow Color High", [0.015209, 0.016807, 0.030713, 1.0])) * eo).extend(s("CloudEdge Offset V", 0.0));
            p.v[7] = (v3(vec("Rim Color Low", [1.95, 3.1, 5.0, 1.0])) * rim).extend(s("VertexMesh_Mask", 1.2) * s("Opacity Intensity", 1.0));
            let k = if day { s("CloudEdgeMash Intensity", 1.0) } else { s("CloudEdge Opacity", 1.0) };
            p.v[8] = (v3(vec("Rim Color High", [0.0, 1.33, 1.0, 1.0])) * rim).extend(k);
            // Sorted after the dome's sky (the same mesh, the same centre) in the transparent pass.
            mat.depth_bias = 50.0;
            log.map(
                format!("sky dome clouds (kit graph, {}): shadow/rim lerps by cloud density, panned + flow-distorted", if day { "day, near + far layers" } else { "night" }),
                &[
                    "Cloud Tile X", "Cloud Tile Y", "Cloud Speed", "Cloud Near Opacity", "Cloud Far Tile X", "Cloud Far Tile Y", "Cloud Far Speed", "CloudFar Opacity", "DistortionTileX", "DistortionTileY", "DistortionPanX",
                    "DistortionPanY", "DistortionTileFarX", "DistortionTileFarY", "DistortionPanFarX", "DistortionPanFarY", "DistortionStrength", "DistortionFarStrength", "CloudFar_BumpOffset", "Edge Softness", "Shadow Color Low",
                    "Shadow Color High", "Rim Color Low", "Rim Color High", "Cloud Edge Emissive Intensity", "Emissive Opacity", "CloudEdge Offset U", "CloudEdge Offset V", "VertexMesh_Mask", "Opacity Intensity",
                    "CloudEdgeMash Intensity", "CloudEdge Opacity",
                ],
            );
        }
    }
    mat.base_color = Color::WHITE;
    mat.unlit = true;
    mat.alpha_mode = AlphaMode::Blend;
    mat.uv_transform = bevy::math::Affine2::IDENTITY;
}

fn map_hair(
    lib: &mut Library,
    server: &AssetServer,
    h: &Handle<StandardMaterial>,
    m: &MatJson,
    mut mat: StandardMaterial,
    log: &mut Log,
) -> StandardMaterial {
    let root = m.vector("RootColor").map_or([0.05, 0.03, 0.02], lin);
    let tip = m.vector("TipColor").map_or(root, lin);
    let dye = m.vector("Dye Color").map(lin);
    let dye_opacity = m.scalar("Dye Opacity").unwrap_or(0.0);
    let variation = m.scalar("Value Variation").unwrap_or(0.5);
    let params = HairParams {
        root,
        tip,
        dye,
        dye_opacity,
        variation,
    };
    mat.perceptual_roughness = m.scalar("Hair Roughness").unwrap_or(0.45);
    // UE hair spec is weak; map "Spec Multiplier" (0..1) onto reflectance.
    let spec = m.scalar("Spec Multiplier").unwrap_or(0.5);
    mat.reflectance = (spec * 0.5).clamp(0.05, 0.5);
    mat.double_sided = true;
    mat.cull_mode = None;
    mat.alpha_mode = AlphaMode::Mask(0.4);
    log.map(
        format!("roughness<-Hair Roughness={}; reflectance<-Spec Multiplier x0.5", mat.perceptual_roughness),
        &["Hair Roughness", "Spec Multiplier"],
    );
    let dao = m.tex("DAO Mask").filter(|t| lib.has_tex(t)).map(str::to_owned);
    let thv = m.tex("THV Mask").filter(|t| lib.has_tex(t)).map(str::to_owned);
    let mut want: Vec<&str> = dao.iter().map(String::as_str).collect();
    want.extend(thv.as_deref().filter(|_| dao.is_some()));
    let bake = dao.as_ref().and_then(|_| lib.bake_key(&m.stem, "hair", &want));
    let pngs: Option<Vec<String>> = if bake.is_some() || dao.is_none() {
        None
    } else {
        want.iter().map(|t| lib.load(server, t)).collect()
    };
    let (Some(dao), true) = (dao.clone(), bake.is_some() || pngs.is_some()) else {
        mat.base_color = Color::linear_rgb(root[0], root[1], root[2]);
        mat.alpha_mode = AlphaMode::Opaque;
        log.map("base_color<-RootColor (no DAO mask / hair bake on disk)", &["RootColor"]);
        return mat;
    };
    let has_thv = want.len() == 2;
    let mut via = String::new();
    if let Some(key) = bake {
        via = format!(" [hlconv bake {key}, {}]", lib.fmt_of(&key));
        lib.gpu_job(format!("{}: hair albedo", m.name), h, &[Slot::Base], key, true);
    } else if let Some(srcs) = pngs {
        lib.job(format!("{}: hair albedo", m.name), h, &[Slot::Base], srcs, true, Box::new(move |s| bake_hair(s, &params)));
    }
    log.map(
        format!(
            "base<-bake{via}: DAO({dao}) R=dye G=alpha B=AO; {} R=root->tip B=value; lerp(RootColor,TipColor){}; alpha mask 0.4, two-sided",
            if has_thv { format!("THV({})", thv.unwrap_or_default()) } else { "no THV".into() },
            if dye.is_some() { " + Dye Color by dye mask x Dye Opacity" } else { "" },
        ),
        &["DAO Mask", "THV Mask", "RootColor", "TipColor", "Dye Color", "Dye Opacity", "Value Variation"],
    );
    mat
}

fn map_eye(
    lib: &mut Library,
    server: &AssetServer,
    h: &Handle<StandardMaterial>,
    m: &MatJson,
    mut mat: StandardMaterial,
    log: &mut Log,
) -> StandardMaterial {
    let params = EyeParams {
        iris_a: m.vector("Iris Color A").map_or([0.15, 0.08, 0.03], lin),
        iris_b: m.vector("Iris Color B").or(m.vector("Iris Color A")).map_or([0.15, 0.08, 0.03], lin),
        sclera: m.scalar("Sclera Brightness").unwrap_or(1.0),
        iris_size: m.scalar("Iris Size").unwrap_or(1.0),
    };
    mat.perceptual_roughness = 0.15;
    mat.reflectance = 0.5;
    // Sclera-toned, not the StandardMaterial default (pure white): the baked sclera+iris
    // texture (`Slot::Base`) loads asynchronously (`gpu_job`/`job` below), and until it lands
    // `base_color_texture` stays `None` — a glossy, reflectance-0.5 sphere tinted pure white
    // reads as a blown-out glow under any reasonably bright light, worst on eyes (small,
    // round, always catching a highlight) of everything this module bakes. A near-white
    // sclera tint keeps that loading window plausible without visibly changing the final look
    // once the texture lands (it multiplies an already near-white texture).
    mat.base_color = Color::srgb(0.85, 0.85, 0.82);
    log.map(
        "roughness=0.15 (wet eye); iris colours A/B, Sclera Brightness, Iris Size",
        &["Iris Color A", "Iris Color B", "Sclera Brightness", "Iris Size"],
    );
    let sclera = m.tex("Eye Ball Diffuse").filter(|t| lib.has_tex(t)).map(str::to_owned);
    let iris = m.tex("Iris Pattern").filter(|t| lib.has_tex(t)).map(str::to_owned);
    let mut want: Vec<&str> = sclera.iter().map(String::as_str).collect();
    want.extend(iris.as_deref().filter(|_| sclera.is_some()));
    let bake = sclera.as_ref().and_then(|_| lib.bake_key(&m.stem, "eye", &want));
    let pngs: Option<Vec<String>> = if bake.is_some() || sclera.is_none() {
        None
    } else {
        want.iter().map(|t| lib.load(server, t)).collect()
    };
    let (Some(sclera), true) = (sclera.clone(), bake.is_some() || pngs.is_some()) else {
        // No bake source at all: the sclera tint set above is the final look, not just interim.
        return mat;
    };
    let radius = IRIS_UV_RADIUS * params.iris_size;
    let mut via = String::new();
    if let Some(key) = bake {
        via = format!(" [hlconv bake {key}, {}]", lib.fmt_of(&key));
        lib.gpu_job(format!("{}: eye albedo", m.name), h, &[Slot::Base], key, true);
    } else if let Some(srcs) = pngs {
        lib.job(format!("{}: eye albedo", m.name), h, &[Slot::Base], srcs, true, Box::new(move |s| bake_eye(s, &params)));
    }
    log.map(
        format!(
            "base<-bake{via}: sclera {sclera} + iris {} (R=pattern, B=colour A->B) inside UV r={radius:.3} around (0.5,0.5)",
            iris.unwrap_or_else(|| "(missing)".into()),
        ),
        &["Eye Ball Diffuse", "Iris Pattern"],
    );
    mat
}

// ---------------------------------------------------------------------------
// Pixels
// ---------------------------------------------------------------------------

/// Decoded RGBA8 pixels (raw bytes, whatever colour space the file used).
struct Px {
    w: u32,
    h: u32,
    d: Vec<u8>,
}

impl Px {
    fn new(w: u32, h: u32) -> Self {
        Px {
            w,
            h,
            d: vec![0; (w * h * 4) as usize],
        }
    }

    fn from_image(img: &Image) -> Self {
        let (w, h) = (img.width(), img.height());
        let n = (w * h) as usize;
        let data = img.data.as_deref().unwrap_or(&[]);
        let fmt = img.texture_descriptor.format;
        let d = match fmt {
            TextureFormat::Rgba8Unorm | TextureFormat::Rgba8UnormSrgb if data.len() >= n * 4 => data[..n * 4].to_vec(),
            TextureFormat::R8Unorm if data.len() >= n => data[..n].iter().flat_map(|&v| [v, v, v, 255]).collect(),
            TextureFormat::Rg8Unorm if data.len() >= n * 2 => data[..n * 2].as_chunks::<2>().0.iter().flat_map(|c| [c[0], c[1], 0, 255]).collect(),
            _ => {
                // Uncommon PNG layouts (16-bit...): slow generic path, raw values.
                let mut out = Vec::with_capacity(n * 4);
                for y in 0..h {
                    for x in 0..w {
                        let c = img.get_color_at(x, y).unwrap_or(Color::BLACK);
                        let a = if fmt.is_srgb() { c.to_srgba().to_f32_array() } else { c.to_linear().to_f32_array() };
                        out.extend(a.map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8));
                    }
                }
                out
            }
        };
        Px { w, h, d }
    }

    #[inline]
    fn at(&self, x: u32, y: u32) -> [u8; 4] {
        let i = ((y.min(self.h - 1) * self.w + x.min(self.w - 1)) * 4) as usize;
        [self.d[i], self.d[i + 1], self.d[i + 2], self.d[i + 3]]
    }

    /// Nearest texel for normalised UV (clamped).
    #[inline]
    fn uv(&self, u: f32, v: f32) -> [f32; 4] {
        let x = (u.clamp(0.0, 1.0) * self.w as f32) as u32;
        let y = (v.clamp(0.0, 1.0) * self.h as f32) as u32;
        self.at(x, y).map(|b| b as f32 / 255.0)
    }

    #[inline]
    fn put(&mut self, x: u32, y: u32, c: [u8; 4]) {
        let i = ((y * self.w + x) * 4) as usize;
        self.d[i..i + 4].copy_from_slice(&c);
    }
}

/// sRGB byte -> linear.
fn srgb_lut() -> [f32; 256] {
    std::array::from_fn(|i| {
        let c = i as f32 / 255.0;
        if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    })
}

/// Linear (quantised to 1/4095) -> sRGB byte.
struct Encode(Vec<u8>);

impl Encode {
    fn new() -> Self {
        Encode(
            (0..4096)
                .map(|i| {
                    let l = i as f32 / 4095.0;
                    let s = if l <= 0.003_130_8 { l * 12.92 } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 };
                    (s * 255.0 + 0.5) as u8
                })
                .collect(),
        )
    }
    #[inline]
    fn byte(&self, l: f32) -> u8 {
        self.0[(l.clamp(0.0, 1.0) * 4095.0 + 0.5) as usize]
    }
}

fn mix3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Rebuilds Z from RG (hlconv's BC5 PNGs have an unreliable blue channel).
fn rebuild_normal_z(mut p: Px) -> Px {
    for c in p.d.as_chunks_mut::<4>().0 {
        let x = c[0] as f32 / 127.5 - 1.0;
        let y = c[1] as f32 / 127.5 - 1.0;
        let z = (1.0 - x * x - y * y).max(0.0).sqrt();
        c[2] = ((z * 0.5 + 0.5) * 255.0 + 0.5) as u8;
        c[3] = 255;
    }
    p
}

/// Packed mask -> Bevy layout: R = occlusion, G = roughness, B = metallic.
fn repack(mut p: Px, ao: Option<usize>, rough: Option<usize>, metal: Option<usize>) -> Px {
    for c in p.d.as_chunks_mut::<4>().0 {
        let src = [c[0], c[1], c[2], c[3]];
        c[0] = ao.map_or(255, |i| src[i]);
        c[1] = rough.map_or(255, |i| src[i]);
        c[2] = metal.map_or(0, |i| src[i]);
        c[3] = 255;
    }
    p
}

fn alpha_from_r(mut p: Px, color: [f32; 3], opacity: f32) -> Px {
    let enc = Encode::new();
    let rgb = color.map(|c| enc.byte(c));
    for c in p.d.as_chunks_mut::<4>().0 {
        let a = (c[0] as f32 * opacity).clamp(0.0, 255.0) as u8;
        c.copy_from_slice(&[rgb[0], rgb[1], rgb[2], a]);
    }
    p
}

struct HairParams {
    root: [f32; 3],
    tip: [f32; 3],
    dye: Option<[f32; 3]>,
    dye_opacity: f32,
    variation: f32,
}

/// Hair sheet albedo from DAO (R dye mask, G alpha, B AO) and THV (R root->tip,
/// B per-strand value) masks. Colours are linear.
fn bake_hair(srcs: Vec<Px>, p: &HairParams) -> Px {
    let dao = &srcs[0];
    let thv = srcs.get(1);
    let enc = Encode::new();
    let mut out = Px::new(dao.w, dao.h);
    for y in 0..dao.h {
        for x in 0..dao.w {
            let [d, a, mut o, _] = dao.at(x, y).map(|b| b as f32 / 255.0);
            let (t, mut v) = thv.map_or((0.5, 1.0), |t| {
                let s = t.uv((x as f32 + 0.5) / dao.w as f32, (y as f32 + 0.5) / dao.h as f32);
                (s[0], s[2])
            });
            // Cut-out texels would be black (AO/value are 0 there) and bleed dark
            // fringes into the card edges through filtering and mips: keep them
            // plain hair colour instead.
            if a < 0.5 {
                (o, v) = (1.0, 1.0);
            }
            let mut c = mix3(p.root, p.tip, t);
            // Per-strand value variation darkens by up to half the variation amount.
            let k = 1.0 - p.variation * (1.0 - v) * 0.5;
            c = c.map(|x| x * k);
            if let Some(dye) = p.dye {
                c = mix3(c, dye, d * p.dye_opacity);
            }
            c = c.map(|x| x * o);
            out.put(x, y, [enc.byte(c[0]), enc.byte(c[1]), enc.byte(c[2]), (a * 255.0 + 0.5) as u8]);
        }
    }
    out
}

/// Iris radius in eyeball UV for Iris Size 1 (measured on the Biped eye mesh:
/// ~5.8 mm from the corneal apex).
const IRIS_UV_RADIUS: f32 = 0.11;

struct EyeParams {
    iris_a: [f32; 3],
    iris_b: [f32; 3],
    sclera: f32,
    iris_size: f32,
}

/// Sclera texture with the iris pattern composited at the UV centre (UE does this
/// in the MM_Eye shader).
/// HL's iris colour from the iris pattern texel `i` (linear 0..1 RGB): MM_Eye's `Use Iris Color`
/// branch, `Iris Diffuse.rgb x lerp(lerp(1, A, pattern.g), B, pattern.b)`, where HL's grey
/// `T_Eye_Iris_D` equals the pattern's R channel.
fn iris_colour(i: [f32; 4], a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    let inner = [1.0 + (a[0] - 1.0) * i[1], 1.0 + (a[1] - 1.0) * i[1], 1.0 + (a[2] - 1.0) * i[1]];
    mix3(inner, b, i[2]).map(|x| x * i[0])
}

fn bake_eye(srcs: Vec<Px>, p: &EyeParams) -> Px {
    let sclera = &srcs[0];
    let iris = srcs.get(1);
    let lut = srgb_lut();
    let enc = Encode::new();
    let r = IRIS_UV_RADIUS * p.iris_size;
    let mut out = Px::new(sclera.w, sclera.h);
    for y in 0..sclera.h {
        for x in 0..sclera.w {
            let s = sclera.at(x, y);
            let mut c = [lut[s[0] as usize], lut[s[1] as usize], lut[s[2] as usize]].map(|v| v * p.sclera);
            let (u, v) = ((x as f32 + 0.5) / sclera.w as f32, (y as f32 + 0.5) / sclera.h as f32);
            let d = ((u - 0.5).powi(2) + (v - 0.5).powi(2)).sqrt();
            if let Some(iris) = iris
                && d < r * 1.05
            {
                let i = iris.uv(0.5 + (u - 0.5) * 0.5 / r, 0.5 + (v - 0.5) * 0.5 / r);
                // MM_Eye: Iris Diffuse (grey, = the pattern's R) x lerp(lerp(1, A, G), B, B)
                // (avatar.wgsl `eye`, render lead v29).
                let col = iris_colour(i, p.iris_a, p.iris_b);
                // Dark limbal ring, then a soft blend into the sclera.
                let limbus = 1.0 - 0.6 * smoothstep(0.8 * r, r, d);
                let col = col.map(|x| x * limbus);
                c = mix3(col, c, smoothstep(0.97 * r, 1.05 * r, d));
            }
            out.put(x, y, [enc.byte(c[0]), enc.byte(c[1]), enc.byte(c[2]), 255]);
        }
    }
    out
}

/// Skin albedo with painted layers: each layer mask's G = coverage, R = mix
/// between its two colours (hair cap, then eyebrows).
fn bake_head(srcs: Vec<Px>, layers: &[([f32; 3], [f32; 3])]) -> Px {
    let skin = &srcs[0];
    let lut = srgb_lut();
    let enc = Encode::new();
    let mut out = Px::new(skin.w, skin.h);
    for y in 0..skin.h {
        for x in 0..skin.w {
            let s = skin.at(x, y);
            let mut c = [lut[s[0] as usize], lut[s[1] as usize], lut[s[2] as usize]];
            let (u, v) = ((x as f32 + 0.5) / skin.w as f32, (y as f32 + 0.5) / skin.h as f32);
            for (mask, (a, b)) in srcs[1..].iter().zip(layers) {
                let m = mask.uv(u, v);
                if m[1] > 0.0 {
                    c = mix3(c, mix3(*a, *b, m[0]), m[1]);
                }
            }
            out.put(x, y, [enc.byte(c[0]), enc.byte(c[1]), enc.byte(c[2]), s[3]]);
        }
    }
    out
}

/// One box-filtered mip level down (sRGB averaged in linear).
fn half(cur: &[u8], w: u32, h: u32, srgb: bool, lut: &[f32; 256], enc: &Encode) -> (Vec<u8>, u32, u32) {
    let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
    let mut next = vec![0u8; (nw * nh * 4) as usize];
    for y in 0..nh {
        for x in 0..nw {
            let mut acc = [0f32; 4];
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let sx = (x * 2 + dx).min(w - 1);
                let sy = (y * 2 + dy).min(h - 1);
                let i = ((sy * w + sx) * 4) as usize;
                for k in 0..4 {
                    let b = cur[i + k];
                    acc[k] += if srgb && k < 3 { lut[b as usize] } else { b as f32 / 255.0 };
                }
            }
            let o = ((y * nw + x) * 4) as usize;
            for k in 0..4 {
                let a = acc[k] * 0.25;
                next[o + k] = if srgb && k < 3 { enc.byte(a) } else { (a * 255.0 + 0.5) as u8 };
            }
        }
    }
    (next, nw, nh)
}

/// Final GPU image: full mip chain (box filter; sRGB averaged in linear), repeat
/// addressing, trilinear + anisotropic sampling. `max_dim` drops top mip levels
/// until the image fits.
fn finish_image(px: Px, srgb: bool, max_dim: Option<u32>) -> Image {
    let lut = srgb_lut();
    let enc = Encode::new();
    let (mut w, mut h) = (px.w.max(1), px.h.max(1));
    let mut cur = px.d;
    if let Some(m) = max_dim {
        while w.max(h) > m.max(1) {
            (cur, w, h) = half(&cur, w, h, srgb, &lut, &enc);
        }
    }
    let (top_w, top_h) = (w, h);
    let mut levels = 1;
    let mut all = cur.clone();
    while w > 1 || h > 1 {
        let next;
        (next, w, h) = half(&cur, w, h, srgb, &lut, &enc);
        all.extend_from_slice(&next);
        cur = next;
        levels += 1;
    }
    let format = if srgb { TextureFormat::Rgba8UnormSrgb } else { TextureFormat::Rgba8Unorm };
    let mut img = Image::new_uninit(
        Extent3d {
            width: top_w,
            height: top_h,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        format,
        RenderAssetUsages::RENDER_WORLD,
    );
    img.data = Some(all);
    img.texture_descriptor.mip_level_count = levels;
    img.sampler = ImageSampler::Descriptor(sampler());
    img
}

#[cfg(test)]
mod iris_tests {
    use super::*;

    /// v29: MM_Eye's iris = pattern.r x lerp(lerp(1, A, g), B, b): colour A on the inner ring,
    /// B on the outer, never brighter than the grey iris diffuse (the old 0.3 + 1.4 r was ~1.9x).
    #[test]
    fn iris_follows_mm_eye() {
        let (a, b) = ([0.4, 0.6, 0.2], [0.1, 0.3, 0.1]);
        let inner = iris_colour([0.6, 1.0, 0.0, 1.0], a, b);
        assert!((inner[1] - 0.36).abs() < 1e-6, "{inner:?}");
        let outer = iris_colour([0.5, 0.0, 1.0, 1.0], a, b);
        assert!((outer[1] - 0.15).abs() < 1e-6, "{outer:?}");
        // No tint at all (g = b = 0): HL's grey iris diffuse.
        assert_eq!(iris_colour([0.5, 0.0, 0.0, 1.0], a, b), [0.5, 0.5, 0.5]);
    }
}

#[cfg(test)]
mod readiness_tests {
    use super::*;

    /// Audit #7: a material JSON indexed at startup never waits for a texture that isn't on disk
    /// (window cube maps are exported at build time); one written later with its textures does.
    #[test]
    fn only_late_materials_wait_for_textures() {
        let mut lib = Library::index(&[]);
        let json = r#"{"textures": {"exterior_Cube_Map": {"texture": "/Game/Env/T_Sunny_HDR"}}}"#;
        lib.json_text.insert("mi_window".into(), json.into());
        assert!(lib.material_ready("MI_Window"), "indexed at startup: build now");
        lib.late_json.insert("mi_window".into());
        assert!(!lib.material_ready("MI_Window"), "written later: wait for its textures");
        lib.ktx.insert("t_sunny_hdr".into(), (0, "T_Sunny_HDR.ktx2".into()));
        assert!(lib.material_ready("MI_Window"));
    }

    /// rc93 perf: the off-thread after-spawn fix does what the main-thread one did: vertex colours
    /// dropped (reported), tangents generated.
    #[test]
    fn mesh_fix_drops_colours_and_adds_tangents() {
        use bevy::{asset::RenderAssetUsages, mesh::PrimitiveTopology};
        let mesh = Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::default())
            .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, vec![[0.0f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]])
            .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0f32, 1.0, 0.0]; 3])
            .with_inserted_attribute(Mesh::ATTRIBUTE_UV_0, vec![[0.0f32, 0.0], [1.0, 0.0], [0.0, 1.0]])
            .with_inserted_attribute(Mesh::ATTRIBUTE_COLOR, vec![[1.0f32, 0.0, 0.0, 1.0]; 3])
            .with_inserted_indices(bevy::mesh::Indices::U32(vec![0, 2, 1]));
        let (fixed, had_color) = fix_mesh(mesh);
        assert!(had_color);
        assert!(!fixed.contains_attribute(Mesh::ATTRIBUTE_COLOR));
        assert!(fixed.contains_attribute(Mesh::ATTRIBUTE_TANGENT));
    }

    #[test]
    fn exported_tangent_flag_is_recognised() {
        assert!(has_exported_tangents(r#"{"openhl_tangents": "mikk1"}"#));
        assert!(has_exported_tangents(r#"{"other": 1, "openhl_tangents": "mikk1"}"#));
        assert!(!has_exported_tangents(r#"{"openhl_tangents": "mikk2"}"#));
        assert!(!has_exported_tangents(r#"{}"#));
        assert!(!has_exported_tangents("not json"));
    }

    /// Diagnostic (ignored): what one world glb costs the loader's primitive rebuild, on real cache
    /// files. `OPENHL_BENCH_GLBS=<dir> cargo test --release -p client bench_rebuild -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn bench_rebuild_primitives() {
        let Ok(dir) = std::env::var("OPENHL_BENCH_GLBS") else { return };
        let n: usize = std::env::var("OPENHL_BENCH_N").ok().and_then(|v| v.parse().ok()).unwrap_or(400);
        let mut files: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "glb")).collect();
        files.sort();
        let step = (files.len() / n).max(1);
        let custom = BevyHashMap::default();
        let (mut t_parse, mut t_clone, mut t_rebuild, mut t_tan, mut prims, mut bytes, mut verts) = (0.0, 0.0, 0.0, 0.0, 0usize, 0usize, 0usize);
        for p in files.iter().step_by(step).take(n) {
            let data = std::fs::read(p).unwrap();
            bytes += data.len();
            let t0 = std::time::Instant::now();
            let g = bevy::gltf::gltf::Gltf::from_slice(&data).unwrap();
            let buffers: Vec<Vec<u8>> = vec![g.blob.clone().unwrap_or_default()];
            t_parse += t0.elapsed().as_secs_f64();
            for m in g.document.meshes() {
                for prim in m.primitives() {
                    prims += 1;
                    let t1 = std::time::Instant::now();
                    let c = buffers.to_vec();
                    std::hint::black_box(&c);
                    t_clone += t1.elapsed().as_secs_f64();
                    let t2 = std::time::Instant::now();
                    let mesh = rebuild_primitive(&prim, &buffers, &custom, false);
                    t_rebuild += t2.elapsed().as_secs_f64();
                    if let Some(mut mesh) = mesh {
                        verts += mesh.count_vertices();
                        let t3 = std::time::Instant::now();
                        let _ = mesh.generate_tangents();
                        t_tan += t3.elapsed().as_secs_f64();
                    }
                }
            }
        }
        bench_report(&files, step, n, bytes, prims, verts, t_parse, t_clone, t_rebuild, t_tan);
    }

    /// Census (ignored; docs/design/hl-pipeline-parity.md §7.1): real cache glbs through the
    /// load-time rebuild with packed vertices (`vpack`, the `OPENHL_PACKED_VERTICES` mode): vertex
    /// bytes against the f32 layout (with the unified UV1 the world tiers add), how many meshes kept
    /// f32 UVs, and the worst normal / tangent error against the file's own f32 normals.
    /// `OPENHL_BENCH_GLBS=<dir> [OPENHL_BENCH_N=400]`.
    #[test]
    #[ignore]
    fn vpack_census() {
        use bevy::mesh::VertexAttributeValues as V;
        let Ok(dir) = std::env::var("OPENHL_BENCH_GLBS") else { return };
        let n: usize = std::env::var("OPENHL_BENCH_N").ok().and_then(|v| v.parse().ok()).unwrap_or(400);
        let mut files: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "glb")).collect();
        files.sort();
        let step = (files.len() / n).max(1);
        let custom = BevyHashMap::default();
        let (mut verts, mut f32_bytes, mut packed_bytes, mut prims, mut f32_uv, mut max_dot_err) = (0u64, 0u64, 0u64, 0usize, 0usize, 0f32);
        let mut strides: std::collections::BTreeMap<u64, usize> = Default::default();
        for p in files.iter().step_by(step).take(n) {
            let data = std::fs::read(p).unwrap();
            let g = bevy::gltf::gltf::Gltf::from_slice(&data).unwrap();
            let buffers: Vec<Vec<u8>> = vec![g.blob.clone().unwrap_or_default()];
            for m in g.document.meshes() {
                for prim in m.primitives() {
                    let Some(mut mesh) = rebuild_primitive(&prim, &buffers, &custom, false) else { continue };
                    // The world tiers' unified UV1 (tier.rs `prepare_mesh`).
                    if !mesh.contains_attribute(Mesh::ATTRIBUTE_UV_1)
                        && let Some(uv) = mesh.attribute(Mesh::ATTRIBUTE_UV_0).cloned()
                    {
                        crate::vpack::insert_as(&mut mesh, Mesh::ATTRIBUTE_UV_1, uv);
                    }
                    prims += 1;
                    let nv = mesh.count_vertices() as u64;
                    verts += nv;
                    let f32_stride: u64 = mesh
                        .attributes()
                        .map(|(a, _)| match a.id {
                            id if id == Mesh::ATTRIBUTE_NORMAL.id => 12,
                            id if id == Mesh::ATTRIBUTE_TANGENT.id => 16,
                            id if id == Mesh::ATTRIBUTE_UV_0.id || id == Mesh::ATTRIBUTE_UV_1.id => 8,
                            _ => a.format.size(),
                        })
                        .sum();
                    let s = crate::vpack::stride(&mesh);
                    *strides.entry(s).or_default() += 1;
                    f32_bytes += nv * f32_stride;
                    packed_bytes += nv * s;
                    f32_uv += matches!(mesh.attribute(Mesh::ATTRIBUTE_UV_0), Some(V::Float32x2(_))) as usize;
                    let reader = prim.reader(|b| Some(buffers[b.index()].as_slice()));
                    if let (Some(src), Some(got)) = (reader.read_normals(), crate::vpack::read_f3(&mesh, Mesh::ATTRIBUTE_NORMAL)) {
                        for (a, b) in src.zip(got) {
                            let (a, b) = (Vec3::from(a).normalize_or_zero(), Vec3::from(b).normalize_or_zero());
                            if a != Vec3::ZERO {
                                max_dot_err = max_dot_err.max(1.0 - a.dot(b));
                            }
                        }
                    }
                }
            }
        }
        println!(
            "vpack census ({:?}): {prims} primitives, {verts} vertices: f32 layout {:.1} MiB -> packed {:.1} MiB ({:.1} -> {:.1} B/vertex, {:.0} % saved); {f32_uv} primitives kept f32 UVs; worst normal error {:.4} deg; strides {strides:?}",
            crate::vpack::frame(),
            f32_bytes as f64 / 1048576.0,
            packed_bytes as f64 / 1048576.0,
            f32_bytes as f64 / verts.max(1) as f64,
            packed_bytes as f64 / verts.max(1) as f64,
            100.0 * (1.0 - packed_bytes as f64 / f32_bytes.max(1) as f64),
            (1.0 - max_dot_err).clamp(-1.0, 1.0).acos().to_degrees()
        );
    }

    fn bench_report(files: &[PathBuf], step: usize, n: usize, bytes: usize, prims: usize, verts: usize, t_parse: f64, t_clone: f64, t_rebuild: f64, t_tan: f64) {
        let k = files.iter().step_by(step).take(n).count().max(1) as f64;
        println!(
            "bench: {k} glbs ({:.0} KiB avg, {:.1} prims avg, {:.0} verts avg): parse {:.2} ms, per-primitive buffer clones {:.2} ms, rebuild (incl. clone + tangents) {:.2} ms, tangents alone {:.2} ms per glb",
            bytes as f64 / k / 1024.0,
            prims as f64 / k,
            verts as f64 / k,
            t_parse * 1e3 / k,
            t_clone * 1e3 / k,
            t_rebuild * 1e3 / k,
            t_tan * 1e3 / k
        );
    }

    /// Diagnostic (ignored): world glbs through a real `AssetServer` + `GltfLoader` (with the
    /// game's primitive rebuild) on N IO threads, headless; wall time until all are loaded.
    /// `OPENHL_BENCH_GLBS=<dir> [OPENHL_BENCH_N=2000] [OPENHL_BENCH_IO=7]`.
    #[test]
    #[ignore]
    fn bench_asset_server_glbs() {
        use bevy::asset::{AssetMetaCheck, AssetPlugin};
        let Ok(dir) = std::env::var("OPENHL_BENCH_GLBS") else { return };
        let n: usize = std::env::var("OPENHL_BENCH_N").ok().and_then(|v| v.parse().ok()).unwrap_or(2000);
        let io: usize = std::env::var("OPENHL_BENCH_IO").ok().and_then(|v| v.parse().ok()).unwrap_or(7);
        let mut files: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().filter_map(|e| e.file_name().into_string().ok()).filter(|f| f.ends_with(".glb")).collect();
        files.sort();
        let step = (files.len() / n).max(1);
        let mut tp = bevy::app::TaskPoolOptions::default();
        tp.io = bevy::app::TaskPoolThreadAssignmentPolicy { min_threads: io, max_threads: io, percent: 1.0, ..tp.io };
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins.set(bevy::app::TaskPoolPlugin { task_pool_options: tp }),
            AssetPlugin { file_path: dir.clone(), meta_check: AssetMetaCheck::Never, ..default() },
            bevy::image::ImagePlugin::default(),
            bevy::mesh::MeshPlugin,
            bevy::scene::ScenePlugin,
            bevy::world_serialization::WorldSerializationPlugin,
            bevy::animation::AnimationPlugin,
            bevy::gltf::GltfPlugin::default(),
        ));
        app.init_asset::<StandardMaterial>();
        app.world()
            .resource::<GltfExtensionHandlers>()
            .0
            .try_write()
            .expect("uncontended")
            .push(Box::new(PrimitiveCleanup::default()));
        app.finish();
        app.cleanup();
        let server = app.world().resource::<AssetServer>().clone();
        let t0 = std::time::Instant::now();
        let handles: Vec<Handle<bevy::gltf::Gltf>> = files.iter().step_by(step).take(n).map(|f| server.load(f.clone())).collect();
        let mut frames = 0;
        loop {
            app.update();
            frames += 1;
            let left = handles.iter().filter(|h| !server.is_loaded_with_dependencies(*h) && !server.load_state(*h).is_failed()).count();
            if left == 0 || t0.elapsed().as_secs() > 300 {
                break;
            }
        }
        let wall = t0.elapsed().as_secs_f64();
        let failed = handles.iter().filter(|h| server.load_state(*h).is_failed()).count();
        println!(
            "bench: {} glbs through the AssetServer on {io} IO threads: {:.2} s wall ({frames} updates), {:.2} ms per glb per thread, {failed} failed",
            handles.len(),
            wall,
            wall * 1e3 * io as f64 / handles.len().max(1) as f64
        );
    }
}

#[cfg(test)]
mod mesh_decal_tests {
    use super::*;

    fn decal_mi(master: &str, vectors: &str) -> MatJson {
        let json = format!(
            r#"{{"path": "/Game/X/MI_Test_Decal", "chain": [
                {{"name": "MI_Test_Decal", "class": "MaterialInstanceConstant"}},
                {{"name": "{master}", "class": "Material", "BlendMode": "BLEND_Translucent", "MaterialDomain": "MD_DeferredDecal"}}],
                "vectors": {vectors}}}"#
        );
        MatJson::parse(&serde_json::from_str(&json).unwrap()).unwrap()
    }

    /// rc90 light: the forest moss mounds' instance switches the terrain blend on; its HL values are read as
    /// layers.rs reads them (cm -> m); the Sanctuary RVT and switch-off instances take none.
    #[test]
    fn terrain_blend_of_generic_instances() {
        let mi = |switches: &str, scalars: &str| {
            let json = format!(r#"{{"path": "/Game/X/MI_MossMounds_01_A", "chain": [{{"name": "MI_MossMounds_01_A", "class": "MaterialInstanceConstant"}}, {{"name": "MM_MossLayered", "class": "Material", "BlendMode": "BLEND_Masked"}}], "static_switches": {switches}, "scalars": {scalars}}}"#);
            MatJson::parse(&serde_json::from_str(&json).unwrap()).unwrap()
        };
        let on = r#"{"Use_Virtual_Texturing_Terrain_Blend": {"value": true}, "Sanctuary/Overland": {"value": false}}"#;
        let sc = r#"{"VirtualTextureMask_Distance_Near": {"value": 6.0}, "VirtualTextureMask_Distance_Far": {"value": 20.0}, "VirtualTextureMask_Z_Offset_Near": {"value": 2.0}, "VirtualTexture_Value_Blend_Offset": {"value": -1400.0}, "VirtualTexture_Value_Blend_Range": {"value": 2500.0}}"#;
        let p = terrain_blend_of(&mi(on, sc)).expect("on");
        assert!((p[0] - 0.06).abs() < 1e-6 && (p[1] - 0.2).abs() < 1e-6 && p[2] == 2.0 && p[3] == 1.0 && p[4] == 1.0, "{p:?}");
        assert!((p[5] + 14.0).abs() < 1e-4 && (p[6] - 25.0).abs() < 1e-4);
        assert!(terrain_blend_of(&mi(r#"{"Use_Virtual_Texturing_Terrain_Blend": {"value": true}}"#, sc)).is_none(), "Sanctuary RVT by default");
        assert!(terrain_blend_of(&mi("{}", sc)).is_none());
    }

    /// rc90 light: the forest moss shell's albedo is its master's default `Base color` sample (from the
    /// master's referenced textures), not its HDR Tint alone; other masters keep the generic mapping.
    #[test]
    fn moss_shell_takes_the_master_default_albedo() {
        let mi = |master: &str| {
            let json = format!(r#"{{"path": "/Game/X/MI_Moss_Fresnel_Fade", "chain": [{{"name": "MI_Moss_Fresnel_Fade", "class": "MaterialInstanceConstant"}}, {{"name": "{master}", "class": "Material", "BlendMode": "BLEND_Masked", "referenced_textures": ["/Game/Environment/Overland_Common/Textures/T_Seasons_Mask_A", "/Game/Environment/Overland_Common/Objects/Moss_Fungus/Textures/T_MossCluster_Cards_01_D"]}}]}}"#);
            MatJson::parse(&serde_json::from_str(&json).unwrap()).unwrap()
        };
        assert_eq!(master_default_albedo(&mi("MM_Moss_Fresnel_Fade")).as_deref(), Some("/Game/Environment/Overland_Common/Objects/Moss_Fungus/Textures/T_MossCluster_Cards_01_D"));
        assert_eq!(master_default_albedo(&mi("MM_Foliage_Master")), None);
    }

    /// rc87: the Sanctuary damp-patch mesh decals are a stain multiply (not a generic surface that
    /// showed their mask as black + white blotches); the shapeless puddle decal is not drawn; other
    /// unported decal masters (no `AlphaChannel`) keep the generic mapping.
    #[test]
    fn unported_mesh_decals_get_a_family_or_are_hidden() {
        let damp = decal_mi("VFX_MM_Decal_Stain", r#"{"AlphaChannel": {"value": [1.0, 0.0, 0.0, 0.0]}}"#);
        assert!(matches!(Family::of(&damp), Some(Family::Decal(DecalKind::VfxStain))));
        assert!(matches!(Family::of(&decal_mi("M_P_Decal_Wet", "{}")), Some(Family::Hidden)));
        assert!(Family::of(&decal_mi("VFX_MM_Decal_Stain", "{}")).is_none(), "no mask channel: generic as before");
        assert!(Family::of(&decal_mi("VFX_MM_DecalFlipbook", "{}")).is_none());
    }

    /// rc88 (owner's rc87 playtest: "my character is now invisible"; the cause was the loading
    /// screen lifting with the player's pipelines still queued, see loadscreen.rs): the mesh-decal
    /// rule only ever touches the two decal masters in the deferred-decal domain. Character, robe,
    /// hair, eye and eyelash masters (surface domain, any blend, even with an `AlphaChannel` vector)
    /// are never hidden, never a decal, and get no special family.
    #[test]
    fn character_masters_are_never_decals_or_hidden() {
        let character = ["MM_Skin", "MM_Skin_Simple", "MM_Eye", "MM_Eyelashes", "MM_HairSheet", "MM_Hair", "MM_ClothSwatch", "MM_Cloth_Robe", "MM_Char_Teeth"];
        for master in character {
            for blend in ["BLEND_Opaque", "BLEND_Masked", "BLEND_Translucent"] {
                let json = format!(
                    r#"{{"path": "/Game/X/MI_Test_Char", "chain": [
                        {{"name": "MI_Test_Char", "class": "MaterialInstanceConstant"}},
                        {{"name": "{master}", "class": "Material", "BlendMode": "{blend}", "MaterialDomain": "MD_Surface"}}],
                        "vectors": {{"AlphaChannel": {{"value": [1.0, 0.0, 0.0, 0.0]}}}}}}"#
                );
                let m = MatJson::parse(&serde_json::from_str(&json).unwrap()).unwrap();
                assert!(Family::of(&m).is_none(), "{master} {blend}: no special family");
            }
            // Even if one were tagged a deferred decal, only the named decal masters map.
            let tagged = decal_mi(master, r#"{"AlphaChannel": {"value": [1.0, 0.0, 0.0, 0.0]}}"#);
            assert!(Family::of(&tagged).is_none(), "{master} in the decal domain: generic, not hidden or a stain");
        }
    }
}

#[cfg(test)]
mod master_default_tests {
    use super::*;

    fn cliff_mi(textures: &str) -> MatJson {
        let json = format!(
            r#"{{"path": "/Game/X/MI_OL_CliffRock_B3_New", "chain": [
                {{"name": "MI_OL_CliffRock_B3_New", "class": "MaterialInstanceConstant"}},
                {{"name": "MM_CliffRocks_ObjectDistanceBlend_Moss_New", "class": "Material",
                  "referenced_textures": ["/Engine/EngineMaterials/DefaultDiffuse", "/Game/Env/Rocks/Textures/T_RockTillable_01_D"]}}],
                "textures": {textures}}}"#
        );
        MatJson::parse(&serde_json::from_str(&json).unwrap()).unwrap()
    }

    /// v28 (trailer QA #3/#9): an MI that leaves `Albedo_Base` at the master default samples the
    /// master's texture, as in HL, instead of rendering the generic path's white.
    #[test]
    fn unset_texture_params_take_the_master_default() {
        let m = cliff_mi(r#"{"Object_Normal": {"texture": "/Game/Env/T_CliffRock_B3_N"}}"#);
        assert_eq!(m.tex("Albedo_Base"), Some("T_RockTillable_01_D"));
        assert_eq!(m.tex_path("Albedo_Base"), Some("/Game/Env/Rocks/Textures/T_RockTillable_01_D"));
        assert_eq!(m.tex("Object_Normal"), Some("T_CliffRock_B3_N"));
        assert_eq!(pick(&m, &["Albedo"], &["albedo"], "_D").map(|p| p.1), Some("T_RockTillable_01_D"));
        // An instance override wins.
        let m = cliff_mi(r#"{"Albedo_Base": {"texture": "/Game/Env/T_Other_D"}}"#);
        assert_eq!(m.tex("Albedo_Base"), Some("T_Other_D"));
    }

    /// render-128: the Devil's Snare VAT vines (`VFX_MM_VAT_Basic01` MIs set only the VAT textures
    /// and the tiling) sample the master's own tiling diffuse / MRO / normal at UV0 × tiling.
    #[test]
    fn vat_vines_take_the_masters_tiling_textures() {
        let json = r#"{"path": "/Game/Pawn/NPC/Creature/DevilsSnare/MaterialInstances/VFX_MI_DevilsSnareFloorA01", "chain": [
            {"name": "VFX_MI_DevilsSnareFloorA01", "class": "MaterialInstanceConstant"},
            {"name": "VFX_MM_VAT_Basic01", "class": "Material", "referenced_textures": [
                "/Game/Pawn/NPC/Creature/DevilsSnare/Textures/T_DevilsSnare_Tiling_MRO",
                "/Game/Pawn/NPC/Creature/DevilsSnare/Textures/T_DevilsSnare_Tiling_D",
                "/Game/Pawn/NPC/Creature/DevilsSnare/Textures/T_DevilsSnare_Tiling_N",
                "/Game/Pawn/NPC/Creature/DevilsSnare/Textures/VFX_T_DevilsSnareFloorA01_VP"]}],
            "textures": {"VATNormal": {"texture": "/Game/Pawn/NPC/Creature/DevilsSnare/Textures/VFX_T_DevilsSnareFloorA01_VN"},
                         "VATOffset": {"texture": "/Game/Pawn/NPC/Creature/DevilsSnare/Textures/VFX_T_DevilsSnareFloorA01_VP"}},
            "scalars": {"MaterialTilingU": {"value": 7.0}, "MaterialTilingV": {"value": 5.0}}}"#;
        let m = MatJson::parse(&serde_json::from_str(json).unwrap()).unwrap();
        let t = tiled_master(&m).expect("VAT master is mapped");
        assert_eq!(tiled_tex_path(&m, t.diffuse).as_deref(), Some("/Game/Pawn/NPC/Creature/DevilsSnare/Textures/T_DevilsSnare_Tiling_D"));
        assert_eq!(tiled_tex_path(&m, t.mro).as_deref(), Some("/Game/Pawn/NPC/Creature/DevilsSnare/Textures/T_DevilsSnare_Tiling_MRO"));
        assert_eq!(tiled_tex_path(&m, t.normal).as_deref(), Some("/Game/Pawn/NPC/Creature/DevilsSnare/Textures/T_DevilsSnare_Tiling_N"));
        let uv = tiled_uv(&m, t);
        assert_eq!((uv.matrix2.x_axis.x, uv.matrix2.y_axis.y), (7.0, 5.0));
        // An instance that sets its own Diffuse wins over the master's.
        let mut over = m;
        over.texture_paths.push(("Diffuse".into(), "/Game/X/T_Other_D".into()));
        assert_eq!(tiled_tex_path(&over, t.diffuse).as_deref(), Some("/Game/X/T_Other_D"));
        // M_DevilsSnare_Panning: plain samples (no parameters), Tiling 5 by default.
        let json = r#"{"path": "/Game/Pawn/NPC/Creature/DevilsSnare/MaterialInstances/M_DevilsSnare_Panning", "chain": [
            {"name": "M_DevilsSnare_Panning", "class": "Material", "referenced_textures": ["/Game/Pawn/NPC/Creature/DevilsSnare/Textures/T_DevilsSnare_Tiling_D"]}]}"#;
        let m = MatJson::parse(&serde_json::from_str(json).unwrap()).unwrap();
        let t = tiled_master(&m).expect("panning master is mapped");
        assert_eq!(tiled_tex_path(&m, t.diffuse).as_deref(), Some("/Game/Pawn/NPC/Creature/DevilsSnare/Textures/T_DevilsSnare_Tiling_D"));
        assert_eq!(tiled_tex_path(&m, t.normal), None, "not referenced: left unbound");
        assert_eq!(tiled_uv(&m, t).matrix2.x_axis.x, 5.0);
        assert!(tiled_master(&cliff_mi("{}")).is_none());
    }

    #[test]
    fn neutral_albedo_only_for_plain_surfaces_that_sample_an_albedo() {
        let m = cliff_mi("{}");
        assert!(needs_neutral_albedo(&m));
        let mut decal = cliff_mi("{}");
        decal.chain.push("M_P_Decal_Simple".into());
        assert!(!needs_neutral_albedo(&decal), "decals are never filled");
        let mut translucent = cliff_mi("{}");
        translucent.blend = "BLEND_Translucent".into();
        assert!(!needs_neutral_albedo(&translucent));
        let mut tinted = cliff_mi("{}");
        tinted.vectors.push(("Base Color".into(), [1.0; 4]));
        assert!(!needs_neutral_albedo(&tinted), "a colour vector is the intended albedo");
        let mut no_albedo = cliff_mi("{}");
        no_albedo.referenced = vec!["DefaultDiffuse".into(), "T_Noise_N".into()];
        assert!(!needs_neutral_albedo(&no_albedo), "masters that sample no albedo keep their colour");
    }
}
