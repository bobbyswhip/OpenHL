//! Native skeletal files for the character, creature and lip-sync consumers (phase 3 of
//! docs/design/runtime-assets.md): skeletal meshes, skeletons and clips decoded straight
//! from the install ([`hlassets::export::skelcache`]) instead of read from hlconv's output.
//!
//! Two kinds of directories are served:
//!
//! - **hlconv mirrors.** A consumer that still names an hlconv file (under
//!   `%LOCALAPPDATA%\OpenHL\...`) gets its native twin, written on first use at the same
//!   relative path under `<cache>\<build>\rt_v<N>\skel\` (the "mirror"). The hlconv file
//!   itself never has to exist: its package is found by name.
//! - **Native dirs** inside the runtime cache (`<rt>\avatar\assets`, `<rt>\props`): files are
//!   decoded in place on first use, by the package [`hint_mesh`] registered for them (or by
//!   name). A skeletal mesh decoded there also gets its material JSONs written next to it, and
//!   a missing `.ktx2` there is exported from the install when asked for ([`ensure_texture`]),
//!   so these dirs need nothing from hlconv at all (docs/design/portability.md).
//!
//! - [`overlay_source`]: an asset source over a directory that serves the native file for
//!   every glb it can decode (and the hlconv file otherwise) — players' `player://`,
//!   `scratch://`, `avatar://`, `props://` (broom / wand / mounts / creatures), `voiceclip://`,
//!   the viewer's.
//! - [`prepare_clip_dir`]: an anim set's clips, all or nothing, into the mirror (the set then
//!   loads from there).
//! - [`prop`] / [`prop_named`] / [`ensure_prop_file`]: a skeletal package as a `props://` asset.
//!
//! **Rigs are all-or-nothing** (one `USkeleton` = one rig): the first time a rig is needed
//! it is decided native or hlconv. A rig whose files fail to decode stays on hlconv as a
//! whole; once native, a file of that rig that later fails to decode is not served at all
//! rather than mixed in from hlconv. Anim sets are prepared before anything loads, so they
//! decide their rig first. `OPENHL_SKEL=hlconv` keeps every rig on hlconv.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use bevy::asset::io::{AssetReader, AssetReaderError, AssetSourceBuilder, PathStream, Reader, VecReader};
use bevy::prelude::*;
use bevy::tasks::futures_lite::Stream;
use hlassets::export::skelcache::{self, RigFile};
use hlassets::provider::Provider;

/// Name of the asset source over [`props_dir`].
pub const PROPS: &str = "props";

/// Where a package is looked for by name, in preference order (characters and creatures first).
const PREFER: [&str; 3] = ["/Game/RiggedObjects/Characters/", "/Game/RiggedObjects/", "/Game/"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rig {
    Native,
    Hlconv,
}

struct Ctx {
    /// Opened on first decode (knowing where files live needs no provider).
    provider: OnceLock<Option<Arc<Provider>>>,
    /// `%LOCALAPPDATA%\OpenHL`
    home: PathBuf,
    /// The runtime cache dir (`<cache>\<build>\rt_v<N>`).
    rt: PathBuf,
    /// `<rt>\skel`
    mirror: PathBuf,
    rigs: Mutex<HashMap<String, Rig>>,
    /// Resolved files (hlconv path → result).
    files: Mutex<HashMap<PathBuf, Resolved>>,
}

/// What to serve for an hlconv file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolved {
    /// The native file (glb; its sidecar is next to it).
    Native(PathBuf),
    /// Not a skeletal asset we decode, or its rig is on hlconv: the file itself.
    Fallback,
    /// Its rig is native but this file failed to decode: serve nothing (never mix).
    Missing,
}

fn ctx() -> Option<&'static Ctx> {
    static C: OnceLock<Option<Ctx>> = OnceLock::new();
    C.get_or_init(|| {
        if std::env::var("OPENHL_SKEL").is_ok_and(|v| v.eq_ignore_ascii_case("hlconv")) {
            info!("skel: OPENHL_SKEL=hlconv, native skeletal decoding off");
            return None;
        }
        let home = shared::paths::openhl_home()?;
        let rt = || -> anyhow::Result<PathBuf> {
            if let Some(rt) = crate::world::direct::rt_root() {
                return Ok(rt);
            }
            let install = hlassets::locate::find_install()?;
            hlassets::export::world::rt_dir(&hlassets::locate::cache_dir(&install.build_id)?)
        };
        match rt() {
            Ok(rt) => Some(Ctx { provider: OnceLock::new(), home, mirror: rt.join("skel"), rt, rigs: Default::default(), files: Default::default() }),
            Err(e) => {
                error!("skel: game install unavailable ({e:#}); no character, prop or creature can be decoded from it");
                None
            }
        }
    })
    .as_ref()
}

/// The install's provider (one per process, shared with direct mode and the UI theme).
fn provider(c: &Ctx) -> Option<&Arc<Provider>> {
    c.provider
        .get_or_init(|| match crate::world::direct::provider().map_or_else(crate::world::direct::shared_provider, Ok) {
            Ok(p) => Some(p),
            Err(e) => {
                error!("skel: cannot open the game install ({e:#}); skeletal assets come from hlconv's files, if any");
                None
            }
        })
        .as_ref()
}

/// The runtime cache dir native files are written under (None: no install, or `OPENHL_SKEL=hlconv`).
pub fn rt_root() -> Option<PathBuf> {
    ctx().map(|c| c.rt.clone())
}

/// `<rt>\props`: the broom, wand, mounts, creatures and the viewer's default rig, each a
/// skeletal package decoded on first use with its material JSONs (textures on demand).
pub fn props_dir() -> Option<PathBuf> {
    let d = ctx()?.rt.join("props");
    std::fs::create_dir_all(&d).ok()?;
    Some(d)
}

/// Where the native twin of an hlconv file lives (a file already inside the runtime cache is
/// its own twin).
fn mirror_of(c: &Ctx, file: &Path) -> PathBuf {
    let abs = std::path::absolute(file).unwrap_or_else(|_| file.to_path_buf());
    if abs.starts_with(&c.rt) {
        return abs;
    }
    match abs.strip_prefix(&c.home) {
        Ok(rel) => c.mirror.join(rel),
        Err(_) => {
            let dir = abs.parent().map(|d| d.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
            c.mirror.join("ext").join(format!("{:08x}", hlassets::export::fnv(&dir))).join(abs.file_name().unwrap_or_default())
        }
    }
}

fn rig_state(c: &Ctx, skeleton: &str) -> Option<Rig> {
    c.rigs.lock().unwrap().get(&skeleton.to_ascii_lowercase()).copied()
}

fn set_rig(c: &Ctx, skeleton: &str, r: Rig) {
    let mut m = c.rigs.lock().unwrap();
    let e = m.entry(skeleton.to_ascii_lowercase()).or_insert(r);
    if *e != r {
        warn!("skel: rig {skeleton} already {e:?}, not switching to {r:?}");
    } else {
        info!("skel: rig {skeleton} → {r:?}");
    }
}

// ---------------------------------------------------------------------------
// Package hints (native dirs)
// ---------------------------------------------------------------------------

fn path_key(p: &Path) -> String {
    std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf()).to_string_lossy().to_ascii_lowercase()
}

/// glb (lower-cased absolute path) → the package it decodes from.
static MESH_HINTS: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);
/// `<dir>\<stem>` (lower-cased absolute) → the texture package for `<stem>.ktx2` in `dir`.
static TEX_HINTS: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

/// The file `glb` decodes from `package` (a native dir's file has no hlconv sidecar to say so,
/// and package names alone can be ambiguous).
pub fn hint_mesh(glb: &Path, package: &str) {
    MESH_HINTS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(path_key(glb), package.to_owned());
}

/// `<dir>\<stem>.ktx2` exports from texture `package` (see [`ensure_texture`]).
pub fn hint_textures<'a>(dir: &Path, textures: impl IntoIterator<Item = (&'a String, &'a String)>) {
    let base = path_key(dir);
    let mut m = TEX_HINTS.lock().unwrap_or_else(|e| e.into_inner());
    let m = m.get_or_insert_with(HashMap::new);
    for (stem, package) in textures {
        m.insert(format!("{base}{}{}", std::path::MAIN_SEPARATOR, stem.to_ascii_lowercase()), package.clone());
    }
}

fn mesh_hint(glb: &Path) -> Option<String> {
    MESH_HINTS.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.get(&path_key(glb)).cloned()
}

/// The texture package `<dir>\<stem>.ktx2` (a native dir) would export from: its hint, else
/// the package of that name (characters' folders first). Opens the install on first use.
/// None outside the runtime cache (an hlconv dir has what it has).
pub fn texture_package(dir: &Path, stem: &str) -> Option<String> {
    let c = ctx()?;
    if !std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf()).starts_with(&c.rt) {
        return None;
    }
    let key = format!("{}{}{}", path_key(dir), std::path::MAIN_SEPARATOR, stem.to_ascii_lowercase());
    if let Some(p) = TEX_HINTS.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(&key).cloned()) {
        return Some(p);
    }
    skelcache::find_package(provider(c)?, stem, &PREFER)
}

/// UE's sRGB flag of `<dir>\<stem>.ktx2`: its sidecar's, else read from the install.
pub fn texture_srgb(dir: &Path, stem: &str) -> Option<bool> {
    if let Some(v) = std::fs::read(dir.join(format!("{stem}.json"))).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()) {
        return v.get("srgb")?.as_bool();
    }
    let package = texture_package(dir, stem)?;
    hlassets::decode::texture::srgb_of(provider(ctx()?)?, &package).ok()
}

/// A cached texture an exporter fix changed since it was written (render lead v29: the BC1 teeth
/// mask's `__orm` without occlusion), re-exported once. Only `..XO` masks' sidecars are read
/// (`OPENHL_STALE_TEXTURES=0` keeps every cached texture).
fn stale_texture(dir: &Path, stem: &str) -> bool {
    if !stem.to_ascii_uppercase().ends_with("XO") || std::env::var("OPENHL_STALE_TEXTURES").is_ok_and(|v| v == "0") {
        return false;
    }
    std::fs::read(dir.join(format!("{stem}.json")))
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .is_some_and(|v| hlassets::export::texture::sidecar_predates_dxt1_ao(&v))
}

/// Makes sure `<dir>\<stem>.ktx2` (+ sidecar) exists, exporting it from the install if needed.
/// Blocking (call it off the main thread); one export per texture at a time.
pub fn ensure_texture(dir: &Path, stem: &str) -> bool {
    let ktx = dir.join(format!("{stem}.ktx2"));
    if ktx.is_file() && dir.join(format!("{stem}.json")).is_file() && !stale_texture(dir, stem) {
        return true;
    }
    static BUSY: Mutex<Option<HashMap<String, Arc<Mutex<()>>>>> = Mutex::new(None);
    let key = path_key(&ktx);
    let lock = BUSY.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).entry(key).or_default().clone();
    let _g = lock.lock().unwrap_or_else(|e| e.into_inner());
    if ktx.is_file() && dir.join(format!("{stem}.json")).is_file() && !stale_texture(dir, stem) {
        return true;
    }
    let (Some(c), Some(package)) = (ctx(), texture_package(dir, stem)) else {
        warn!("skel: no texture {stem} in the install (asked for {})", ktx.display());
        return false;
    };
    let Some(p) = provider(c) else { return false };
    let t = std::time::Instant::now();
    match skelcache::write_texture(p, &package, dir) {
        Ok(files) => {
            debug!("skel: texture {package} exported in {:.0} ms ({} files)", t.elapsed().as_secs_f32() * 1000.0, files.len());
            crate::hlmaterial::note_files(dir, &files);
            ktx.is_file()
        }
        Err(e) => {
            warn!("skel: texture {package}: {e:#}");
            false
        }
    }
}

// ---------------------------------------------------------------------------
// Resolution
// ---------------------------------------------------------------------------

/// The native twin of the hlconv glb `file` (decoded and written on first use).
pub fn resolve(file: &Path) -> Resolved {
    let Some(c) = ctx() else { return Resolved::Fallback };
    if let Some(r) = c.files.lock().unwrap().get(file) {
        return r.clone();
    }
    // One decode at a time (the launcher's background preload and the asset readers may
    // ask for the same file at once; it is written once, then served from the mirror).
    static DECODE: Mutex<()> = Mutex::new(());
    let _guard = DECODE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(r) = c.files.lock().unwrap().get(file) {
        return r.clone();
    }
    let r = resolve_uncached(c, file);
    if let Resolved::Native(glb) = &r {
        materials_for(c, glb);
    }
    c.files.lock().unwrap().insert(file.to_path_buf(), r.clone());
    r
}

/// A mesh decoded into a native dir gets its material JSONs next to it (once per process;
/// existing JSONs are kept), and hlmaterial is told about them.
fn materials_for(c: &Ctx, glb: &Path) {
    if !glb.starts_with(&c.rt) || glb.starts_with(&c.mirror) {
        return; // hlconv mirrors: their consumers keep hlconv's own material dirs
    }
    let (Some(dir), Some(p)) = (glb.parent(), provider(c)) else { return };
    match skelcache::write_materials(p, glb, dir) {
        Ok((written, failed)) => {
            if !written.is_empty() {
                debug!("skel: {} material JSONs for {}", written.len(), glb.display());
                crate::hlmaterial::note_files(dir, &written);
            }
            for f in failed {
                warn!("skel: material {f}");
            }
        }
        Err(e) => warn!("skel: materials of {}: {e:#}", glb.display()),
    }
}

/// Makes sure the material JSON `<dir>\<leaf>.json` of the material `package` (one no mesh slot
/// names, e.g. HL's `MI_HouseBroom_Gryffindor` set on the house broom at run time) exists in a
/// native dir, with its textures, exporting it from the install if needed; hlmaterial is told.
/// Blocking (call it off the main thread).
pub fn ensure_material(dir: &Path, package: &str) -> bool {
    let name = leaf(package);
    if dir.join(format!("{name}.json")).is_file() {
        return true;
    }
    let Some(p) = ctx().and_then(provider) else { return false };
    let (mut written, mut failed) = (vec![], vec![]);
    if let Err(e) = skelcache::write_material(p, name, package, dir, &mut written, &mut failed) {
        warn!("skel: material {package}: {e:#}");
    }
    for f in failed {
        warn!("skel: material {f}");
    }
    if !written.is_empty() {
        crate::hlmaterial::note_files(dir, &written);
    }
    dir.join(format!("{name}.json")).is_file()
}

fn resolve_uncached(c: &Ctx, file: &Path) -> Resolved {
    let native = mirror_of(c, file);
    if native.is_file() && skelcache::is_native(&native.with_extension("json")) {
        // Written earlier (this run or a previous one): its rig was native then.
        if let Some(sk) = std::fs::read(native.with_extension("json")).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()).and_then(|v| v["skeleton"].as_str().map(str::to_owned)) {
            match rig_state(c, &sk) {
                Some(Rig::Hlconv) => return Resolved::Fallback,
                None => set_rig(c, &sk, Rig::Native),
                _ => {}
            }
        }
        return Resolved::Native(native);
    }
    let Some(p) = provider(c) else { return Resolved::Fallback };
    let p = &**p;
    let Some(package) = mesh_hint(file).or_else(|| skelcache::package_for(p, file, None)) else { return Resolved::Fallback };
    let Some(skeleton) = skelcache::skeleton_of(p, &package) else { return Resolved::Fallback };
    if rig_state(c, &skeleton) == Some(Rig::Hlconv) {
        return Resolved::Fallback;
    }
    let t = std::time::Instant::now();
    // `<mesh>__nm.glb` (`prop_named_no_morphs`): the same mesh without its morph targets.
    // `<mesh>__nm.glb` / `<mesh>__nm__lod<k>.glb` (`prop_named_no_morphs`): without morph
    // targets, and a lower LOD.
    let stem = file.file_stem().and_then(|x| x.to_str()).unwrap_or("");
    let (stem, lod) = match stem.rsplit_once("__lod") {
        Some((s, k)) if k.parse::<usize>().is_ok() => (s, k.parse().unwrap_or(0)),
        _ => (stem, 0),
    };
    let morphs = !stem.ends_with(NO_MORPHS);
    match skelcache::decode_file_opts(p, &package, None, morphs, lod).and_then(|d| skelcache::write_decoded(&native, &d)) {
        Ok(bytes) => {
            if rig_state(c, &skeleton).is_none() {
                set_rig(c, &skeleton, Rig::Native);
            }
            info!("skel: {package} decoded natively in {:.0} ms ({:.1} MiB)", t.elapsed().as_secs_f32() * 1000.0, bytes as f64 / 1048576.0);
            Resolved::Native(native)
        }
        Err(e) if rig_state(c, &skeleton).is_none() => {
            warn!("skel: {package}: {e:#}; rig {skeleton} stays on hlconv");
            set_rig(c, &skeleton, Rig::Hlconv);
            Resolved::Fallback
        }
        Err(e) => {
            warn!("skel: {package}: {e:#}; its rig is native, so the file is not served");
            Resolved::Missing
        }
    }
}

/// The directory an anim set's clips should load from: the mirror of `clip_dir` when every
/// clip of the set decodes natively (and its rig isn't on hlconv), else `clip_dir` itself.
pub fn prepare_clip_dir(set: &str, clip_dir: &Path, files: &[String], skeleton: &str) -> PathBuf {
    let Some(c) = ctx() else { return clip_dir.to_path_buf() };
    if rig_state(c, skeleton) == Some(Rig::Hlconv) {
        return clip_dir.to_path_buf();
    }
    let dir = mirror_of(c, &clip_dir.join("x")).parent().map(Path::to_path_buf).unwrap_or_default();
    // Every clip already written natively (a previous launch): nothing to decode, no install needed.
    if files.iter().all(|f| skelcache::is_native(&dir.join(f).with_extension("json")) && dir.join(f).is_file()) {
        if rig_state(c, skeleton).is_none() {
            set_rig(c, skeleton, Rig::Native);
        }
        return dir;
    }
    let Some(p) = provider(c) else { return clip_dir.to_path_buf() };
    let prefer = skeleton.rsplit_once('/').map(|(d, _)| d.to_owned());
    let mut rig = vec![];
    for f in files {
        let src = clip_dir.join(f);
        let Some(package) = skelcache::package_for(p, &src, prefer.as_deref()) else {
            // rc95: one clip the install lacks costs only that clip (`anim::prepare` drops it and its
            // states); the rest of the set stays native.
            warn!("skel: anim set {set}: no package for {f}; that clip is skipped");
            continue;
        };
        rig.push(RigFile { package, glb: dir.join(f), skeleton: Some(skeleton.to_owned()) });
    }
    if rig.is_empty() {
        warn!("skel: anim set {set}: no clip found in the install; the set stays on hlconv");
        if rig_state(c, skeleton).is_none() {
            set_rig(c, skeleton, Rig::Hlconv);
        }
        return clip_dir.to_path_buf();
    }
    let t = std::time::Instant::now();
    // rc95: a clip that fails to decode is retried alone and skipped, not the whole set.
    let exported = skelcache::export_rig(p, &rig).or_else(|e| {
        warn!("skel: anim set {set}: {e:#}; decoding its clips one by one");
        let mut bytes = 0;
        let mut ok = 0;
        for f in &rig {
            match skelcache::export_rig(p, std::slice::from_ref(f)) {
                Ok(b) => {
                    bytes += b;
                    ok += 1;
                }
                Err(e) => warn!("skel: anim set {set}: {} skipped: {e:#}", f.glb.display()),
            }
        }
        if ok == 0 { Err(e) } else { Ok(bytes) }
    });
    match exported {
        Ok(bytes) => {
            if rig_state(c, skeleton).is_none() {
                set_rig(c, skeleton, Rig::Native);
            }
            info!("skel: anim set {set}: {} clips native in {:.0} ms ({:.1} MiB written) → {}", rig.len(), t.elapsed().as_secs_f32() * 1000.0, bytes as f64 / 1048576.0, dir.display());
            dir
        }
        Err(e) => {
            warn!("skel: anim set {set}: {e:#}; the set stays on hlconv");
            if rig_state(c, skeleton).is_none() {
                set_rig(c, skeleton, Rig::Hlconv);
            }
            clip_dir.to_path_buf()
        }
    }
}

// ---------------------------------------------------------------------------
// Props (`props://`)
// ---------------------------------------------------------------------------

fn leaf(package: &str) -> &str {
    let s = package.rsplit('/').next().unwrap_or(package);
    s.split('.').next().unwrap_or(s)
}

/// `props://<Name>.glb` for the skeletal mesh `package` (decoded with its materials on first
/// load). None without an install.
pub fn prop(package: &str) -> Option<String> {
    let dir = props_dir()?;
    let name = leaf(package);
    hint_mesh(&dir.join(format!("{name}.glb")), package);
    Some(format!("{PROPS}://{name}.glb"))
}

/// [`prop`] for a mesh known by name only (`SK_TimberWolf` or `SK_TimberWolf.glb`): the
/// package of that name, characters' and creatures' folders first. Opens the install once if
/// the file isn't decoded yet.
pub fn prop_named(name: &str) -> Option<String> {
    let name = name.strip_suffix(".glb").unwrap_or(name);
    let dir = props_dir()?;
    let glb = dir.join(format!("{name}.glb"));
    if glb.is_file() && skelcache::is_native(&glb.with_extension("json")) {
        return Some(format!("{PROPS}://{name}.glb"));
    }
    let package = skelcache::find_package(provider(ctx()?)?, name, &PREFER)?;
    prop(&package)
}

/// File-name suffix of a skeletal mesh decoded without morph targets.
const NO_MORPHS: &str = "__nm";

/// [`prop_named`] without the mesh's morph targets (`<name>__nm.glb`): NPC heads drawn in
/// crowds, whose facial morphs cost hundreds of MB of VRAM each (docs/design/npc-schedules.md).
/// `lod` > 0: that HL LOD (`<name>__nm__lod<k>.glb`, crowd tiers).
pub fn prop_named_no_morphs(name: &str, lod: usize) -> Option<String> {
    let name = name.strip_suffix(".glb").unwrap_or(name);
    let dir = props_dir()?;
    let file = if lod == 0 { format!("{name}{NO_MORPHS}") } else { format!("{name}{NO_MORPHS}__lod{lod}") };
    let glb = dir.join(format!("{file}.glb"));
    if glb.is_file() && skelcache::is_native(&glb.with_extension("json")) {
        return Some(format!("{PROPS}://{file}.glb"));
    }
    let package = skelcache::find_package(provider(ctx()?)?, name, &PREFER)?;
    hint_mesh(&glb, &package);
    Some(format!("{PROPS}://{file}.glb"))
}

/// The skeletal `package` decoded into [`props_dir`] now (blocking), for consumers that need
/// a file path (the viewer). Its material JSONs are written next to it.
pub fn ensure_prop_file(package: &str) -> anyhow::Result<PathBuf> {
    use anyhow::Context;
    let dir = props_dir().context("no game install (native decoding unavailable)")?;
    let glb = dir.join(format!("{}.glb", leaf(package)));
    hint_mesh(&glb, package);
    match resolve(&glb) {
        Resolved::Native(p) => Ok(p),
        r => anyhow::bail!("{package} could not be decoded natively ({r:?})"),
    }
}

// ---------------------------------------------------------------------------
// Asset source
// ---------------------------------------------------------------------------

/// An asset source over `dir` that serves native skeletal files in place of hlconv's (and, in
/// a native dir, exports a missing texture from the install when it is asked for).
pub fn overlay_source(dir: &Path) -> AssetSourceBuilder {
    let dir = dir.to_path_buf();
    AssetSourceBuilder::new(move || Box::new(OverlayReader { dir: dir.clone() }))
}

struct EmptyPathStream;
impl Stream for EmptyPathStream {
    type Item = PathBuf;
    fn poll_next(self: std::pin::Pin<&mut Self>, _cx: &mut std::task::Context<'_>) -> std::task::Poll<Option<Self::Item>> {
        std::task::Poll::Ready(None)
    }
}

struct OverlayReader {
    dir: PathBuf,
}

impl AssetReader for OverlayReader {
    async fn read<'a>(&'a self, path: &'a Path) -> Result<impl Reader + 'a, AssetReaderError> {
        let full = self.dir.join(path);
        let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        // Sidecars follow their glb; other JSON (materials) and textures pass through.
        let skeletal = ext == "glb" || (ext == "json" && full.with_extension("glb").is_file());
        let file = if skeletal {
            match resolve(&full.with_extension("glb")) {
                Resolved::Native(p) => p.with_extension(&ext),
                Resolved::Fallback => full,
                Resolved::Missing => return Err(AssetReaderError::NotFound(path.to_path_buf())),
            }
        } else {
            // A native dir's texture is exported from the install the first time it's asked for.
            if ext == "ktx2"
                && !full.is_file()
                && rt_root().is_some_and(|rt| full.starts_with(rt))
                && let (Some(dir), Some(stem)) = (full.parent(), full.file_stem())
            {
                ensure_texture(dir, &stem.to_string_lossy());
            }
            full
        };
        match std::fs::read(&file) {
            Ok(b) => Ok(VecReader::new(b)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(AssetReaderError::NotFound(path.to_path_buf())),
            Err(e) => Err(AssetReaderError::Io(Arc::new(e))),
        }
    }

    async fn read_meta<'a>(&'a self, path: &'a Path) -> Result<VecReader, AssetReaderError> {
        Err(AssetReaderError::NotFound(path.to_path_buf()))
    }

    async fn read_directory<'a>(&'a self, _path: &'a Path) -> Result<Box<PathStream>, AssetReaderError> {
        Ok(Box::new(EmptyPathStream))
    }

    async fn is_directory<'a>(&'a self, path: &'a Path) -> Result<bool, AssetReaderError> {
        Ok(self.dir.join(path).is_dir())
    }
}

/// The install's provider and the package of the skeletal mesh named `name` (a glb stem or HL leaf
/// name; characters' folders first). For readers of a piece's other data (`animdyn`'s AnimBP).
pub fn mesh_package(name: &str) -> Option<(Arc<Provider>, String)> {
    let p = provider(ctx()?)?.clone();
    let name = name.strip_suffix(".glb").unwrap_or(name);
    let name = name.split("__").next().unwrap_or(name);
    let package = skelcache::find_package(&p, name, &PREFER)?;
    Some((p, package))
}

/// [`ensure_prop_file`] for a mesh known by name only (`SK_WPN_GOB_SmallSword`): finds its
/// package, decodes it now (blocking) and returns the glb. For checks that need the file
/// itself (`openhl assets weapons`).
pub fn ensure_prop_named(name: &str) -> anyhow::Result<PathBuf> {
    use anyhow::Context;
    let name = name.strip_suffix(".glb").unwrap_or(name);
    let package = skelcache::find_package(provider(ctx().context("no game install")?).context("no game install")?, name, &PREFER).with_context(|| format!("no package named {name}"))?;
    ensure_prop_file(&package)
}
