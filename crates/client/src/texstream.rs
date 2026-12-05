//! Texture streaming (UE-style): every GPU-ready KTX2 texture is resident only at
//! the mip level its on-screen use needs, inside a fixed pool.
//!
//! - **Requests** come from [`crate::hlmaterial`] ([`TexStream::request`] with the
//!   file path, sRGB flag and an optional size cap). The first load is the ≤64 px
//!   mip *tail* ([`TexStreamSettings::tail_px`]), so every material gets a texture
//!   quickly and nothing is ever blank; sharper chains follow.
//! - **Partial loads.** hlconv's KTX2 files hold the game's BCn blocks with every
//!   mip, no supercompression. A load of "mips `k..n`" reads the header once and
//!   then only those levels' byte ranges (background task), and builds a Bevy
//!   `Image` whose base is level `k`. Files the streamer can't cut (supercompressed,
//!   odd formats) go through Bevy's KTX2 decoder once, whole.
//! - **Wanted mip** (UE's heuristic): a time-sliced pass over every mesh entity
//!   using a `StandardMaterial` computes the screen pixels one UV unit covers:
//!   `f / d · (metres per UV unit) · scale`, with `f` the camera's focal length in
//!   pixels, `d` the distance to the instance's bounding sphere and the metres-per-UV
//!   texel density of the mesh (area-weighted, computed once per mesh). A material's
//!   demand is the max over its entities; a texture's the max over its materials.
//!   Wanted level = `floor(log2(texture size / demand) + mip_bias)`; alpha-masked /
//!   blended materials (hair and foliage cards) ask for two levels sharper.
//! - **Pool** ([`TexStreamSettings::pool_mib`], `--texture-pool` / env
//!   `OPENHL_TEXTURE_POOL_MIB`, default 3000 MiB): the plan keeps the wanted chains'
//!   bytes inside it by dropping one level at a time from the least important
//!   textures (lowest demand) first. Loads never start past the pool (resident +
//!   in flight); when an upgrade doesn't fit, over-resident textures are cut down
//!   first. Downgrades otherwise wait for a two-level gap (no flip-flop).
//! - **Swaps.** A new chain is a new `Handle<Image>`; once the render world has its
//!   `GpuImage` (feedback from a render-world system — so a material is never
//!   re-prepared against a texture that isn't on the GPU yet, which would hide it),
//!   every material referencing the old handle gets the new one, a bounded number
//!   of materials per frame. Dropping the old handle frees its GPU memory.
//! - **Hitch control**: uploads are capped per frame (bytes and count), file IO and
//!   KTX2 slicing run on the IO task pool, the demand pass and mesh-density work
//!   are time-sliced, material swaps are rate-limited.
//!
//! `OPENHL_TEXSTREAM=0` loads every texture's full chain (no demand, no pool) through
//! the same path.

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments)]

use std::{
    collections::HashMap,
    io::{Read, Seek, SeekFrom},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Instant,
};

use bevy::{
    asset::RenderAssetUsages,
    camera::{primitives::Aabb, visibility::VisibilityRange},
    image::{CompressedImageFormats, ImageSampler},
    mesh::{Indices, VertexAttributeValues},
    prelude::*,
    render::{
        Render, RenderApp, RenderSystems,
        render_asset::RenderAssets,
        render_resource::{Extent3d, TextureDimension, TextureFormat},
        texture::GpuImage,
    },
    tasks::{IoTaskPool, Task, block_on},
};

use crate::hlmaterial;

const MIB: f64 = 1024.0 * 1024.0;

/// Demand multiplier for alpha-masked / blended materials (4 = two mip levels sharper).
const ALPHA_DEMAND_SCALE: f32 = 4.0;

/// The plan and upgrades use the pool minus 1/16; the rest is the reserve that
/// downgrades (new smaller chain before the old one is freed) and mip tails use.
const POOL_RESERVE_DIV: u64 = 16;

// ---------------------------------------------------------------------------
// Settings / public API
// ---------------------------------------------------------------------------

#[derive(Resource, Clone, Debug)]
pub struct TexStreamSettings {
    /// Streaming on (else every texture loads its full chain, no pool).
    pub enabled: bool,
    /// Texture pool in MiB (resident chains + loads in flight).
    pub pool_mib: f32,
    /// Mip tail every texture keeps: the first level at most this many px per side.
    pub tail_px: u32,
    /// Added to every wanted level (positive = blurrier, negative = sharper).
    pub mip_bias: f32,
    /// No texture resident above this many px per side (0 = no cap): the 4 GB-card rule of
    /// hardware scaling (`crate::hw`), HL's `r.Streaming.MaxEffectiveScreenSize`-style cap.
    /// `OPENHL_TEXTURE_MAX_PX` overrides.
    pub max_texture_px: u32,
    /// Upload cap per frame.
    pub upload_mib_per_frame: f32,
    pub uploads_per_frame: usize,
    /// Main-thread time (ms) a frame's uploads may take after its first one. Infinite unless
    /// system memory is short (`hw::memory::Stage::upload_ms`).
    pub upload_ms: f32,
    /// Swaps per frame, weighted by the entities drawing each texture (re-pointing
    /// a material re-specializes every entity that uses it). At least one per frame.
    pub swap_entities_per_frame: usize,
    /// Background loads in flight (count and MiB).
    pub loads_in_flight: usize,
    pub load_mib_in_flight: f32,
    /// Main-thread time per frame for the demand pass / mesh texel densities.
    pub pass_ms: f32,
    pub density_ms: f32,
    /// Minimum time between demand passes.
    pub pass_interval_s: f32,
    /// Run each demand pass in one frame on the compute pool (default); `OPENHL_TEXSTREAM_PAR=0`
    /// = the time-sliced main-thread pass (A/B).
    pub parallel_pass: bool,
}

impl Default for TexStreamSettings {
    fn default() -> Self {
        let env_f = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<f32>().ok());
        TexStreamSettings {
            enabled: std::env::var("OPENHL_TEXSTREAM").map_or(true, |v| v != "0"),
            pool_mib: env_f("OPENHL_TEXTURE_POOL_MIB").filter(|v| *v > 0.0).unwrap_or(3000.0),
            tail_px: 64,
            mip_bias: env_f("OPENHL_TEXTURE_MIP_BIAS").unwrap_or(0.0),
            max_texture_px: env_f("OPENHL_TEXTURE_MAX_PX").map_or(0, |v| v.max(0.0) as u32),
            // Raised from 16/16/160 MiB: the wanted-mip target itself is correctly
            // computed and pool-capped (unchanged, so steady-state resident memory
            // doesn't regress), but a newly-visible tower/wall's whole mip chain used
            // to queue behind this modest throughput cap, reading as "blurry at mid
            // distance" for longer than the pool budget actually requires — it just
            // hadn't caught up to its own already-decided target yet.
            upload_mib_per_frame: 24.0,
            uploads_per_frame: 24,
            upload_ms: f32::INFINITY,
            swap_entities_per_frame: 3000,
            loads_in_flight: 24,
            load_mib_in_flight: 240.0,
            pass_ms: 1.0,
            density_ms: 0.75,
            pass_interval_s: 0.1,
            parallel_pass: std::env::var("OPENHL_TEXSTREAM_PAR").map_or(true, |v| v != "0"),
        }
    }
}

/// rc90 perf: bytes per frame [`pump`] uploads at most while the game is in steady play (0 = no
/// cap beyond `upload_mib_per_frame`); set by `world::stream::steady_upload_cap`.
pub static STEADY_UPLOAD_CAP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A streamed texture (index into [`TexStream`]; never reused).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TexId(u32);

/// System set of the streamer (Update); `hlmaterial`'s jobs run before it.
#[derive(SystemSet, Clone, Debug, PartialEq, Eq, Hash)]
pub struct TexStreamSystems;

/// On a prop held or ridden at the camera (the wand, the broom): every mesh below it asks for
/// the full mip chain whatever the heuristic's distance/texel-density estimate says (a wand's
/// UV islands are a sliver of a 2048 atlas, so the estimate stopped at the 64 px tail: blurry
/// close up). Put it on the prop's root; [`mark_full_mips`] passes it to the meshes.
#[derive(Component)]
pub struct FullMipsRoot;

/// On a mesh entity: its materials' textures want the full chain (see [`FullMipsRoot`]).
#[derive(Component)]
pub struct FullMips;

/// Pixels per UV unit a [`FullMips`] mesh asks for (any texture's top mip is below this).
const FULL_MIPS_DEMAND: f32 = 1.0e5;

fn mark_full_mips(mut commands: Commands, roots: Query<Entity, With<FullMipsRoot>>, children: Query<&Children>, meshes: Query<(), (With<Mesh3d>, Without<FullMips>)>) {
    for r in &roots {
        for d in children.iter_descendants(r) {
            if meshes.contains(d) {
                commands.entity(d).try_insert(FullMips);
            }
        }
    }
}

pub struct TexStreamPlugin;

impl Plugin for TexStreamPlugin {
    fn build(&self, app: &mut App) {
        let fb = Feedback::default();
        app.init_resource::<TexStreamSettings>()
            .init_resource::<TexStream>()
            .insert_resource(fb.clone())
            .add_systems(Update, (mark_full_mips, plan, pump).chain().in_set(TexStreamSystems));
        if let Some(render_app) = app.get_sub_app_mut(RenderApp) {
            render_app.insert_resource(fb).add_systems(Render, render_feedback.in_set(RenderSystems::PrepareResources));
            app.world_mut().resource_mut::<TexStream>().has_render_app = true;
        }
    }
}

/// Totals for logs / the overlay.
#[derive(Clone, Debug, Default)]
pub struct TexStreamStats {
    pub textures: usize,
    pub resident_bytes: u64,
    pub committed_bytes: u64,
    pub peak_committed_bytes: u64,
    /// Bytes the plan wants resident (after fitting the pool) / would want without a pool.
    pub plan_bytes: u64,
    pub want_bytes: u64,
    pub loads_in_flight: usize,
    pub uploads: u64,
    pub uploaded_bytes: u64,
    pub max_upload_frame_bytes: u64,
    pub swaps: u64,
    pub material_swaps: u64,
    pub downgrades: u64,
    pub released: u64,
    /// Textures whose resident chain differs from the plan (or still loading).
    pub outstanding: usize,
    /// Upgrades among them: textures resident coarser than the plan wants (still at their tail,
    /// or mid-chain), i.e. drawn blurrier than their on-screen size asks for.
    pub below_plan: usize,
    /// Textures only off-screen instances use (last pass; [`HIDDEN_PRIMITIVE_SCALE`]).
    pub offscreen_textures: usize,
    /// Complete demand passes so far.
    pub passes: u64,
    pub pass_ms: f32,
    pub pass_entities: usize,
    /// Main-thread ms of the streamer in the worst frame since the last log.
    pub worst_frame_ms: f32,
    /// This frame: uploads (count, bytes), materials re-pointed, streamer main-thread ms.
    pub frame_uploads: usize,
    pub frame_upload_bytes: u64,
    pub frame_material_swaps: usize,
    pub frame_ms: f32,
    /// Perf-2: [`pump`]'s own main-thread ms summed since the last log, and the frames.
    pub pump_ms_sum: f32,
    pub pump_frames: u32,
    /// rc175 near pop-in (last pass): on-screen textures an instance within [`near_keep_m`] uses,
    /// how many of them are resident coarser than their wanted level, how many of those because
    /// the pool cut them (target coarser than want), and the longest any near texture has stayed
    /// short since the last log (s).
    pub near_textures: usize,
    pub near_short: usize,
    pub near_short_pool: usize,
    pub near_worst_short_s: f32,
}

// ---------------------------------------------------------------------------
// KTX2
// ---------------------------------------------------------------------------

/// What the streamer needs from a KTX2 header.
#[derive(Clone, Debug)]
struct Ktx {
    format: TextureFormat,
    w: u32,
    h: u32,
    /// (file offset, byte length) per level, level 0 = full size.
    levels: Vec<(u64, u64)>,
    /// Bytes of the chain starting at each level.
    chain: Vec<u64>,
    /// How the levels are stored (cache v14: zstd, external top levels).
    store: Store,
}

/// Cache v14 storage of a [`Ktx`] (docs/release/RELEASE.md "Cache size"). Default: hlconv's
/// layout (uncompressed, every level in the file).
#[derive(Clone, Debug, Default)]
struct Store {
    /// KTX2 supercompression scheme (0 none, 2 zstd).
    scheme: u32,
    /// Stored (compressed) byte length per level; empty = `levels[i].1`.
    stored: Vec<u64>,
    /// Levels `0..count` are not in the file: they come from the install.
    ext: Option<Arc<ExtTop>>,
    /// (length, modified time) of the file the header was read from: a later read whose file has
    /// the same stamp skips re-parsing the header ([`current_layout`]).
    stamp: Option<(u64, std::time::SystemTime)>,
}

/// The top levels a v14 file leaves to the install (`ktx2::EXTERNAL_TOP_KEY`).
#[derive(Debug)]
struct ExtTop {
    count: u32,
    package: String,
    /// Derived variant (`__orm` / `__ao`): the per-level transform of the base package's levels
    /// (`ktx2::DERIVE_KEY`, applied by `export::texture::stream_levels`).
    derive: Option<String>,
    /// A hard failure (missing package, decode error, size mismatch after a game patch): the
    /// file's own levels are the sharpest for the rest of the session.
    failed: std::sync::atomic::AtomicBool,
    /// Timeouts so far; [`EXT_MAX_STRIKES`] of them count as a hard failure.
    strikes: std::sync::atomic::AtomicU32,
    /// After a timeout: no new fetch before this.
    retry_at: Mutex<Option<Instant>>,
}

/// Timeouts before a texture's top levels are given up for the session.
const EXT_MAX_STRIKES: u32 = 3;
/// Back-off after a timeout.
const EXT_RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(30);

impl ExtTop {
    fn new(count: u32, package: String, derive: Option<String>) -> Self {
        ExtTop { count, package, derive, failed: Default::default(), strikes: Default::default(), retry_at: Mutex::new(None) }
    }
    /// Not given up: the planner may still want these levels.
    fn usable(&self) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        !self.failed.load(Relaxed) && self.strikes.load(Relaxed) < EXT_MAX_STRIKES
    }
    /// Not given up and not backing off (the free-slot check is [`crate::texpool::has_room`]).
    fn ready_now(&self) -> bool {
        self.usable() && self.retry_at.lock().map_or(true, |r| r.is_none_or(|t| Instant::now() >= t))
    }
}

/// A fetch slower than this is a strike (back off, retry later). The levels it read are still used.
const EXT_FETCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(4);
/// Finished top fetches: count, total decode time (µs), total bytes (for the stats line).
static EXT_STATS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

enum FetchErr {
    /// Backing off after a slow read: try again later, load nothing now.
    NotNow,
    /// Will never work this session.
    Hard(String),
}

/// Levels `from..count` of `ext` from the install (`hlassets::export::texture::stream_levels`: only those
/// levels' byte ranges), read on the calling thread. Streamed loads (`blocking` false) run on
/// [`crate::texpool`] (dedicated, demand-ordered; slots are checked before submit): a read slower
/// than [`EXT_FETCH_TIMEOUT`] still returns its levels but counts a strike and backs off.
/// `blocking` (whole-texture loads, `load_capped`): never NotNow, never a strike; those callers
/// need the full image, never a fallback.
fn fetch_top(ext: &ExtTop, w: u32, h: u32, from: u32, blocking: bool) -> Result<Vec<Vec<u8>>, FetchErr> {
    use std::sync::atomic::Ordering;
    if blocking && !ext.usable() {
        return Err(FetchErr::Hard("failed before".into()));
    }
    if !blocking && !ext.ready_now() {
        return Err(FetchErr::NotNow);
    }
    let t = Instant::now();
    let r = crate::world::direct::shared_provider().and_then(|p| hlassets::export::texture::stream_levels(&p, &ext.package, ext.derive.as_deref(), from, ext.count, w, h)).map_err(|e| format!("{e:#}"));
    let took = t.elapsed();
    if let Ok(levels) = &r {
        EXT_STATS[0].fetch_add(1, Ordering::Relaxed);
        EXT_STATS[1].fetch_add(took.as_micros() as u64, Ordering::Relaxed);
        EXT_STATS[2].fetch_add(levels.iter().map(|l| l.len() as u64).sum(), Ordering::Relaxed);
    }
    if !blocking && took > EXT_FETCH_TIMEOUT {
        let n = ext.strikes.fetch_add(1, Ordering::Relaxed) + 1;
        if let Ok(mut at) = ext.retry_at.lock() {
            *at = Some(Instant::now() + EXT_RETRY_AFTER);
        }
        warn!("texstream: top mips of {}: {:.1} s read (strike {n}/{EXT_MAX_STRIKES}), next fetch in {} s", ext.package, took.as_secs_f32(), EXT_RETRY_AFTER.as_secs());
    }
    r.map_err(FetchErr::Hard)
}

impl Ktx {
    fn dim(&self, k: u32) -> u32 {
        (self.w >> k).max(self.h >> k).max(1)
    }
    /// Level `k` can be a texture's base: whole compression blocks (and, for a level left to the
    /// install, no failed fetch).
    fn valid(&self, k: u32) -> bool {
        let (bw, bh) = self.format.block_dimensions();
        if self.store.ext.as_ref().is_some_and(|e| k < e.count && !e.usable()) {
            return false;
        }
        (k as usize) < self.levels.len() && (k == 0 || ((self.w >> k).max(1).is_multiple_of(bw) && (self.h >> k).max(1).is_multiple_of(bh)))
    }
    fn n(&self) -> u32 {
        self.levels.len() as u32
    }
}

/// vkFormat → wgpu format for what hlconv writes; `None` = let Bevy's decoder handle it.
fn vk_format(vk: u32, srgb: bool) -> Option<TextureFormat> {
    use TextureFormat as F;
    let s = |a: F, b: F| Some(if srgb { b } else { a });
    match vk {
        9 if !srgb => Some(F::R8Unorm),
        37 | 43 => s(F::Rgba8Unorm, F::Rgba8UnormSrgb),
        44 | 50 => s(F::Bgra8Unorm, F::Bgra8UnormSrgb),
        97 => Some(F::Rgba16Float),
        131..=134 => s(F::Bc1RgbaUnorm, F::Bc1RgbaUnormSrgb),
        135 | 136 => s(F::Bc2RgbaUnorm, F::Bc2RgbaUnormSrgb),
        137 | 138 => s(F::Bc3RgbaUnorm, F::Bc3RgbaUnormSrgb),
        139 => Some(F::Bc4RUnorm),
        140 => Some(F::Bc4RSnorm),
        141 => Some(F::Bc5RgUnorm),
        142 => Some(F::Bc5RgSnorm),
        143 => Some(F::Bc6hRgbUfloat),
        144 => Some(F::Bc6hRgbFloat),
        145 | 146 => s(F::Bc7RgbaUnorm, F::Bc7RgbaUnormSrgb),
        _ => None,
    }
}

/// Reads the header + level index. `Ok(None)`: a file the streamer can't cut.
fn read_header(f: &mut std::fs::File, srgb: bool) -> Result<Option<Ktx>, String> {
    let mut head = [0u8; 80];
    f.read_exact(&mut head).map_err(|e| format!("header: {e}"))?;
    if &head[..12] != b"\xABKTX 20\xBB\r\n\x1A\n" {
        return Err("not a KTX2 file".into());
    }
    let u = |o: usize| u32::from_le_bytes([head[o], head[o + 1], head[o + 2], head[o + 3]]);
    let (vk, w, h, depth, layers, faces, levels, scheme) = (u(12), u(20), u(24), u(28), u(32), u(36), u(40).max(1), u(44));
    let Some(format) = vk_format(vk, srgb) else { return Ok(None) };
    if !matches!(scheme, 0 | 2) || depth > 1 || layers > 1 || faces > 1 || w == 0 || h == 0 || levels > 16 {
        return Ok(None);
    }
    let mut idx = vec![0u8; 24 * levels as usize];
    f.read_exact(&mut idx).map_err(|e| format!("level index: {e}"))?;
    let q = |o: usize| u64::from_le_bytes(idx[o..o + 8].try_into().unwrap_or([0; 8]));
    // (offset, decoded length): what the chain maths use; the stored length is kept apart.
    let mut lv: Vec<(u64, u64)> = (0..levels as usize).map(|l| (q(24 * l), if scheme == 0 { q(24 * l + 8) } else { q(24 * l + 16) })).collect();
    let mut stored: Vec<u64> = (0..levels as usize).map(|l| q(24 * l + 8)).collect();
    // Cache v14: top levels left to the install (key/value data). OPENHL_TEX_EXTERNAL_TOP=0: never fetch them.
    let (kvd_off, kvd_len) = (u(56) as u64, u(60) as usize);
    let mut ext = None;
    if kvd_len > 0 && kvd_len < 4096 && std::env::var("OPENHL_TEX_EXTERNAL_TOP").map_or(true, |v| v != "0") {
        let mut kvd = vec![0u8; kvd_len];
        f.seek(SeekFrom::Start(kvd_off)).map_err(|e| format!("seek: {e}"))?;
        f.read_exact(&mut kvd).map_err(|e| format!("key/value data: {e}"))?;
        ext = hlassets::export::ktx2::external_top(&kvd).filter(|(c, _)| *c > 0 && *c < 8).map(|(count, package)| Arc::new(ExtTop::new(count, package, hlassets::export::ktx2::kv_value(&kvd, hlassets::export::ktx2::DERIVE_KEY))));
    }
    let (w, h) = match &ext {
        Some(e) => {
            // Virtual levels on top (offset u64::MAX: not in the file), largest first.
            let (bw, bh) = format.block_dimensions();
            let block = format.block_copy_size(None).unwrap_or(0) as u64;
            for l in 1..=e.count {
                let (lw, lh) = (w << l, h << l);
                lv.insert(0, (u64::MAX, lw.div_ceil(bw) as u64 * lh.div_ceil(bh) as u64 * block));
                stored.insert(0, 0);
            }
            (w << e.count, h << e.count)
        }
        None => (w, h),
    };
    // Sanity: each level's length matches the block maths for its size.
    let (bw, bh) = format.block_dimensions();
    let bytes = format.block_copy_size(None).unwrap_or(0) as u64;
    for (l, (_, len)) in lv.iter().enumerate() {
        let (lw, lh) = ((w >> l).max(1), (h >> l).max(1));
        if *len != lw.div_ceil(bw) as u64 * lh.div_ceil(bh) as u64 * bytes {
            return Ok(None);
        }
    }
    let mut chain = vec![0u64; lv.len()];
    let mut acc = 0;
    for l in (0..lv.len()).rev() {
        acc += lv[l].1;
        chain[l] = acc;
    }
    let stamp = file_stamp(f);
    Ok(Some(Ktx { format, w, h, levels: lv, chain, store: Store { scheme, stored, ext, stamp } }))
}

/// The chain `k..` read straight from the file, and the level it actually starts at. Levels left
/// to the install are fetched together; when they can't be had right now, `skip` returns
/// `Ok(None)` (load nothing, the upgrade stays owed) and otherwise the file's sharpest level is
/// the base (the returned level says so).
fn read_chain(f: &mut std::fs::File, ktx: &Ktx, k: u32, skip: bool, blocking: bool) -> Result<Option<(Image, u32)>, String> {
    let mut k = k.min(ktx.n() - 1);
    let mut top: Vec<Vec<u8>> = vec![];
    if let Some(e) = &ktx.store.ext
        && k < e.count
    {
        match fetch_top(e, ktx.w, ktx.h, k, blocking) {
            Ok(levels) => top = levels,
            Err(FetchErr::NotNow) if skip => return Ok(None),
            Err(FetchErr::Hard(why)) => {
                warn!("texstream: top mips of {} from the install: {why}; using the cached {} px level", e.package, ktx.dim(e.count));
                e.failed.store(true, std::sync::atomic::Ordering::Relaxed);
                k = e.count;
            }
            Err(FetchErr::NotNow) => k = e.count,
        }
    }
    let mut data = vec![0u8; ktx.chain[k as usize] as usize];
    let mut pos = 0usize;
    for t in &top {
        if pos + t.len() > data.len() {
            return Err("top mips larger than expected".into());
        }
        data[pos..pos + t.len()].copy_from_slice(t);
        pos += t.len();
    }
    for (i, (off, len)) in ktx.levels.iter().enumerate().skip(k as usize + top.len()) {
        f.seek(SeekFrom::Start(*off)).map_err(|e| format!("seek: {e}"))?;
        if ktx.store.scheme == 0 {
            f.read_exact(&mut data[pos..pos + *len as usize]).map_err(|e| format!("level read: {e}"))?;
        } else {
            let mut raw = vec![0u8; ktx.store.stored.get(i).copied().unwrap_or(*len) as usize];
            f.read_exact(&mut raw).map_err(|e| format!("level read: {e}"))?;
            let d = hlassets::export::ktx2::decode_level(ktx.store.scheme, &raw, *len as usize).map_err(|e| format!("level {i}: {e:#}"))?;
            data[pos..pos + d.len()].copy_from_slice(&d);
        }
        pos += *len as usize;
    }
    if pos != data.len() {
        return Err(format!("chain from level {k}: {pos} of {} bytes", data.len()));
    }
    let mut img = Image::new_uninit(
        Extent3d { width: (ktx.w >> k).max(1), height: (ktx.h >> k).max(1), depth_or_array_layers: 1 },
        TextureDimension::D2,
        ktx.format,
        RenderAssetUsages::RENDER_WORLD,
    );
    img.data = Some(data);
    img.texture_descriptor.mip_level_count = ktx.n() - k;
    img.sampler = ImageSampler::Descriptor(hlmaterial::sampler());
    Ok(Some((img, k)))
}

/// Whether a load of `level` needs the install's top levels and can't start them now (backing
/// off, or the install-read pool is full).
fn top_not_now(ktx: &Ktx, level: u32) -> bool {
    ktx.store.ext.as_ref().is_some_and(|e| level < e.count && (!e.ready_now() || !crate::texpool::has_room()))
}

/// A background load: the Bevy IO pool (cache files only) or the install-read pool.
enum LoadTask {
    Io(Task<Result<Loaded, String>>),
    Install(crate::texpool::PoolTask<Result<Loaded, String>>),
}

impl LoadTask {
    fn is_finished(&self) -> bool {
        match self {
            LoadTask::Io(t) => t.is_finished(),
            LoadTask::Install(t) => t.is_finished(),
        }
    }
    /// The result of a finished task.
    fn finish(&mut self) -> Result<Loaded, String> {
        match self {
            LoadTask::Io(t) => block_on(t),
            LoadTask::Install(t) => t.take().unwrap_or_else(|| Err("install read lost".into())),
        }
    }
    /// Re-key a queued install read (demand: close-up / near-camera first).
    fn set_priority(&self, p: f32) {
        if let LoadTask::Install(t) = self {
            t.set_priority(p);
        }
    }
}

/// The level layout of the file `f` as it is now. A texture's header is read once (its first load)
/// but the file can be replaced afterwards (cache writers replace by rename: a world tier writing
/// its 64 px stub over a runtime export of the whole texture, or a cache rebuilt mid-session), and
/// the old offsets then point into another layout: render-124 logged 250 "Unknown frame descriptor"
/// for one file that decoded fine on the next launch. The same layout keeps `cached` (and its
/// install-fetch back-off state); another layout of the same texture is used as read; a different
/// texture (size / format / level count) is an error for this load.
fn current_layout(f: &mut std::fs::File, cached: Ktx) -> Result<Ktx, String> {
    // Unchanged file (one metadata call on the open handle): no header read at all.
    if cached.store.stamp.is_some() && file_stamp(f) == cached.store.stamp {
        return Ok(cached);
    }
    let fresh = read_header(f, cached.format.is_srgb())?.ok_or("the file changed on disk (no longer streamable)")?;
    let ext_count = |k: &Ktx| k.store.ext.as_ref().map_or(0, |e| e.count);
    if fresh.format != cached.format || fresh.w != cached.w || fresh.h != cached.h || fresh.levels.len() != cached.levels.len() {
        return Err(format!("the file changed on disk ({}x{} {:?} -> {}x{} {:?})", cached.w, cached.h, cached.format, fresh.w, fresh.h, fresh.format));
    }
    let same = fresh.levels == cached.levels && fresh.store.scheme == cached.store.scheme && fresh.store.stored == cached.store.stored && ext_count(&fresh) == ext_count(&cached);
    Ok(if same { cached } else { fresh })
}

/// (length, modified time) of an open file, for [`Store::stamp`]. Every cache writer replaces a
/// file by rename, so a replaced file has a new mtime (and almost always a new length).
fn file_stamp(f: &std::fs::File) -> Option<(u64, std::time::SystemTime)> {
    f.metadata().ok().and_then(|m| Some((m.len(), m.modified().ok()?)))
}

/// A chain load: on the dedicated install-read pool ([`crate::texpool`], ordered by `priority`)
/// when it fetches top levels from the install (a slow Oodle read never holds a Bevy IO thread
/// that glb loads need), else the IO pool (a cache file read).
fn spawn_chain(path: PathBuf, ktx: Ktx, level: u32, priority: f32) -> LoadTask {
    let fetches_top = ktx.store.ext.as_ref().is_some_and(|e| level < e.count);
    let job = move || -> Result<Loaded, String> {
        let mut f = std::fs::File::open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let ktx = current_layout(&mut f, ktx)?;
        Ok(match read_chain(&mut f, &ktx, level, true, false)? {
            Some((img, k)) => Loaded::Chain(img, k),
            None => Loaded::Skipped,
        })
    };
    if fetches_top { LoadTask::Install(crate::texpool::submit(priority, job)) } else { LoadTask::Io(IoTaskPool::get().spawn(async move { job() })) }
}

enum Loaded {
    /// First load: the header (None = not streamable) and an image.
    First(Option<Ktx>, Image, u32),
    /// A chain and the level it starts at (sharper levels from the install may have been unavailable).
    Chain(Image, u32),
    /// Nothing loaded: the install's top levels can't be fetched right now (the upgrade stays owed).
    Skipped,
}

/// First load of a texture: header, then the chain at `level_of(ktx)`; files the
/// streamer can't cut are decoded whole by Bevy's KTX2 loader.
fn load_first(path: PathBuf, srgb: bool, tail_px: u32, cap: Option<u32>) -> Result<Loaded, String> {
    let mut f = std::fs::File::open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    match read_header(&mut f, srgb)? {
        Some(ktx) => {
            let lv = Tex::levels_for(&ktx, tail_px, cap);
            let (img, k) = read_chain(&mut f, &ktx, lv.1, false, false)?.ok_or("no chain")?;
            Ok(Loaded::First(Some(ktx), img, k))
        }
        None => {
            let mut buf = vec![];
            f.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
            f.read_to_end(&mut buf).map_err(|e| e.to_string())?;
            let mut img = bevy::image::ktx2_buffer_to_image(&buf, CompressedImageFormats::all(), srgb).map_err(|e| format!("{e:?}"))?;
            img.sampler = ImageSampler::Descriptor(hlmaterial::sampler());
            img.asset_usage = RenderAssetUsages::RENDER_WORLD;
            Ok(Loaded::First(None, img, 0))
        }
    }
}

/// A KTX2 texture loaded whole from the first mip no larger than `max_dim` (files the streamer
/// can't cut are decoded whole). For textures outside the streamer (the avatar catalog's): HL
/// streams character textures by screen size; this is the fixed-budget equivalent
/// (docs/design/render-fidelity-plan.md §2.11).
pub fn load_capped(path: &std::path::Path, srgb: bool, max_dim: u32) -> Result<Image, String> {
    let mut f = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    match read_header(&mut f, srgb)? {
        Some(ktx) => {
            let k = (0..ktx.n()).find(|&l| (ktx.w >> l).max(ktx.h >> l) <= max_dim).unwrap_or(ktx.n() - 1);
            // Whole-texture loads (avatar catalog, fog cards, wetness): the install's levels are
            // read synchronously (never a lower-resolution fallback because the stream slots are busy).
            Ok(read_chain(&mut f, &ktx, k, false, true)?.ok_or("no chain")?.0)
        }
        None => match load_first(path.to_path_buf(), srgb, 64, None)? {
            Loaded::First(_, img, _) | Loaded::Chain(img, _) => Ok(img),
            Loaded::Skipped => Err("no chain".into()),
        },
    }
}

// ---------------------------------------------------------------------------
// Records
// ---------------------------------------------------------------------------

enum Stage {
    Loading(LoadTask),
    /// Loaded, waiting for an upload slot.
    Loaded(Box<Loaded>),
    /// Added to `Assets<Image>`; waiting for the render world's GpuImage.
    Uploaded(Handle<Image>, u32),
    /// On the GPU; waiting for the material swap.
    Ready(Handle<Image>),
}

struct Pending {
    level: u32,
    bytes: u64,
    stage: Stage,
}

struct Tex {
    path: PathBuf,
    srgb: bool,
    cap: Option<u32>,
    ktx: Option<Ktx>,
    /// Not streamable (decoded whole): fixed size.
    fixed_bytes: Option<u64>,
    /// Sharpest / coarsest base level allowed (cap / mip tail).
    min_level: u32,
    tail: u32,
    res: Option<u32>,
    handle: Option<Handle<Image>>,
    pending: Option<Pending>,
    /// Screen px per UV unit (max over users); 0 = unseen.
    demand: f32,
    want: u32,
    target: u32,
    handed_out: bool,
    error: Option<String>,
    /// Entities drawing it (last demand pass): what a swap re-specializes.
    users: u32,
    /// Last pass: only off-screen instances use it / an alpha-tested material uses it (diagnostics).
    offscreen: bool,
    alpha: bool,
    /// rc89: the demand of the last pass that saw it on screen, and when ([`seen_hold`]).
    seen_demand: f32,
    seen_at: Option<Instant>,
    /// A handle given out before the first chain existed ([`TexStream::request_reserved`]): the
    /// first upload fills it, so materials built from it draw as soon as the tail is on the GPU.
    reserved: Option<Handle<Image>>,
    /// rc175: an on-screen instance within [`near_keep_m`] uses it (last pass), and since when it
    /// has been resident coarser than wanted while near.
    near: bool,
    short_since: Option<Instant>,
}

impl Tex {
    /// (min level, tail level) of a KTX: cap → min; ≤ tail_px → tail (≥ min).
    fn levels_for(ktx: &Ktx, tail_px: u32, cap: Option<u32>) -> (u32, u32) {
        let valid: Vec<u32> = (0..ktx.n()).filter(|&k| ktx.valid(k)).collect();
        let last = *valid.last().unwrap_or(&0);
        let first_at = |px: u32| valid.iter().copied().find(|&k| ktx.dim(k) <= px).unwrap_or(last);
        let min = cap.filter(|c| *c > 0).map_or(0, first_at);
        (min, first_at(tail_px).max(min))
    }

    fn bytes(&self, level: u32) -> u64 {
        match (&self.ktx, self.fixed_bytes) {
            (_, Some(b)) => b,
            (Some(k), None) => k.chain[(level as usize).min(k.levels.len() - 1)],
            _ => 0,
        }
    }
    fn resident_bytes(&self) -> u64 {
        self.res.map_or(0, |r| self.bytes(r))
    }
    /// Largest valid level ≤ `x` within [min, tail] (sharper on doubt).
    fn snap(&self, x: u32) -> u32 {
        let Some(k) = &self.ktx else { return 0 };
        let x = x.clamp(self.min_level, self.tail);
        (self.min_level..=x).rev().find(|&l| k.valid(l)).unwrap_or(self.min_level)
    }
    /// Next valid coarser level, up to the tail.
    fn coarser(&self, l: u32) -> Option<u32> {
        let k = self.ktx.as_ref()?;
        (l + 1..=self.tail).find(|&x| k.valid(x))
    }
    fn full_dim(&self) -> u32 {
        self.ktx.as_ref().map_or(1, |k| k.dim(0))
    }
    fn streamable(&self) -> bool {
        self.ktx.is_some() && self.fixed_bytes.is_none()
    }
}

/// Render world → main world: which uploaded images have a `GpuImage`.
#[derive(Resource, Clone, Default)]
struct Feedback(Arc<Mutex<FeedbackInner>>);

#[derive(Default)]
struct FeedbackInner {
    waiting: Vec<AssetId<Image>>,
    ready: Vec<AssetId<Image>>,
}

fn render_feedback(fb: Res<Feedback>, images: Res<RenderAssets<GpuImage>>) {
    let Ok(mut f) = fb.0.lock() else { return };
    let mut i = 0;
    while i < f.waiting.len() {
        if images.get(f.waiting[i]).is_some() {
            let id = f.waiting.swap_remove(i);
            f.ready.push(id);
        } else {
            i += 1;
        }
    }
}

/// Demand pass state.
#[derive(Default)]
struct Pass {
    entities: Vec<Entity>,
    cursor: usize,
    started: Option<Instant>,
    /// Camera: position, focal length in px.
    cam: Option<(Vec3, f32)>,
    /// Material → (demand, entities drawing it).
    demand: HashMap<AssetId<StandardMaterial>, MatDemand>,
    /// This pass's scale for instances not drawn last frame ([`hidden_scale`]; 1 = none).
    hidden: f32,
    /// rc89: the real camera position (LOD draw ranges) and how far demand distances are pulled
    /// in when `cam` is the orbit pivot ([`orbit_demand`]); `slack` 0 = `cam` is the camera.
    real: Vec3,
    slack: f32,
    work_ms: f32,
    last_done: Option<Instant>,
    last_dump: Option<Instant>,
}

/// See [`TexStream::view_readiness`]. For the transit reveal gate (docs/design/transitions.md);
/// unused until the transitions owner wires it in.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ViewReadiness {
    pub pass_done: bool,
    /// Textures on screen (demand > 0).
    pub wanted: usize,
    /// Of those, at their planned mip (nothing loading).
    pub sharp: usize,
    /// Bytes still to stream for the rest.
    pub missing_bytes: u64,
}

#[derive(Resource, Default)]
pub struct TexStream {
    texs: Vec<Option<Tex>>,
    by_key: HashMap<String, u32>,
    by_image: HashMap<AssetId<Image>, u32>,
    /// Mesh → metres per UV unit (local space); 0 = no usable UVs.
    density: HashMap<AssetId<Mesh>, f32>,
    density_queue: Vec<AssetId<Mesh>>,
    pass: Pass,
    /// Last request (a pass started after it covers every requested texture).
    last_request: Option<Instant>,
    /// Start of the last completed pass.
    last_pass_start: Option<Instant>,
    has_render_app: bool,
    frame: u32,
    pub stats: TexStreamStats,
    next_log: f32,
    last_outstanding: usize,
    plan_frame_ms: f32,
    /// Entities drawing each material (last demand pass): the cost of re-pointing it.
    mat_entities: HashMap<AssetId<StandardMaterial>, u32>,
    /// Demand from materials other than `StandardMaterial` ([`StreamedTextures`]), per material
    /// type, by *texture index* (resolved when computed): merged into the plan when a pass
    /// completes (one pass behind). Keyed by image id it went stale at every swap (the material
    /// moves to the new chain, the merge no longer finds the old id): demand 0, a downgrade, an
    /// upgrade at the next pass, and so on (parity2 run B: 45k downgrades, 30 GB of uploads).
    ext_demand: HashMap<std::any::TypeId, HashMap<u32, ExtImg>>,
    /// The pass each material type's demand was last computed for.
    ext_pass: HashMap<std::any::TypeId, u64>,
    /// Images held by each [`StreamedTextures`] material type (as of its last demand pass).
    ext_images: HashMap<std::any::TypeId, std::collections::HashSet<AssetId<Image>>>,
    /// This frame's swaps (old image → new chain), for [`StreamedTextures`] materials.
    frame_swaps: HashMap<AssetId<Image>, Handle<Image>>,
    /// Images that stood for a texture recently (replaced chains, reserved handles merged into an
    /// existing texture): image → (texture, frame it expires). A material built from one of them
    /// is re-pointed to the current chain ([`ext_retarget`]).
    aliases: HashMap<AssetId<Image>, (u32, u32)>,
    /// Perf-2: image -> the standard materials sampling it, kept from the materials' asset
    /// events ([`TexStream::index_material`]), so a swap re-points only those materials instead
    /// of scanning all ~20k every frame a swap is pending. `OPENHL_TEXSTREAM_MAT_INDEX=0` = scan.
    img_mats: HashMap<AssetId<Image>, Vec<AssetId<StandardMaterial>>>,
    /// The reverse (what to unlink when a material changes or goes).
    mat_imgs: HashMap<AssetId<StandardMaterial>, [Option<AssetId<Image>>; 6]>,
    /// The index was built from every material once (later kept by events).
    index_ready: bool,
    /// Perf-2: textures requested but not loaded yet (their first load starts from this list, not
    /// a pass over every texture each frame).
    fresh: Vec<u32>,
}

/// `OPENHL_TEXSTREAM_MAT_INDEX=0`: swaps scan every material for users (the pre-perf-2 way).
fn mat_index_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_TEXSTREAM_MAT_INDEX").map_or(true, |v| v.trim() != "0"))
}

/// `OPENHL_TEXSTREAM_PUMP_INCREMENTAL=0`: [`pump`] makes its old full passes over every texture
/// per step (perf-2 visits only the loading ones and fuses the pool-total and candidate passes).
fn pump_incremental() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_TEXSTREAM_PUMP_INCREMENTAL").map_or(true, |v| v.trim() != "0"))
}

/// One image's demand from [`StreamedTextures`] materials in a pass.
#[derive(Clone, Copy, Debug, Default)]
struct ExtImg {
    demand: f32,
    seen: f32,
    users: u32,
    alpha: bool,
}

/// Frames an alias of a replaced chain stays resolvable ([`TexStream::aliases`]).
const ALIAS_FRAMES: u32 = 600;

/// A material type besides `StandardMaterial` whose textures the streamer manages, so that one
/// pool budgets every texture as in UE (docs/design/hl-pipeline-parity.md §7.3). Register it
/// with [`stream_material`].
pub trait StreamedTextures: Asset {
    /// The image handles the material samples.
    fn streamed(&self) -> Vec<&Handle<Image>>;
    /// The same slots, mutable (re-pointed to new chains).
    fn streamed_mut(&mut self) -> Vec<&mut Option<Handle<Image>>>;
    /// Alpha-tested / blended (hair cards): two levels sharper, as for `StandardMaterial`s.
    fn alpha_masked(&self) -> bool;
}

/// Adds the demand pass and swap re-pointing for material type `M` (see [`StreamedTextures`]).
pub fn stream_material<M: StreamedTextures + Material>(app: &mut App) {
    app.add_systems(Update, (ext_demand::<M>.before(plan), ext_retarget::<M>.after(pump)).in_set(TexStreamSystems));
}

/// Demand of `M`'s entities, computed once per completed pass with that pass's camera.
fn ext_demand<M: StreamedTextures + Material>(
    mut ts: ResMut<TexStream>,
    settings: Res<TexStreamSettings>,
    mats: Res<Assets<M>>,
    q: Query<(&Mesh3d, &MeshMaterial3d<M>, &GlobalTransform, Option<&Aabb>, Option<&FullMips>, Option<&VisibilityRange>, Option<&ViewVisibility>)>,
) {
    if !settings.enabled {
        return;
    }
    let ts = &mut *ts;
    let ty = std::any::TypeId::of::<M>();
    let passes = ts.stats.passes;
    if ts.ext_pass.get(&ty) == Some(&passes) {
        return;
    }
    let Some((cam, focal)) = ts.pass.cam else { return };
    ts.ext_pass.insert(ty, passes);
    let hidden = ts.pass.hidden;
    let mut per_mat: HashMap<AssetId<M>, MatDemand> = HashMap::new();
    for (mesh, mat, gt, aabb, full, range, vis) in &q {
        let slot = per_mat.entry(mat.id()).or_default();
        slot.n += 1;
        let dens = match ts.density.get(&mesh.id()) {
            Some(d) => *d,
            None => {
                ts.density.insert(mesh.id(), -1.0);
                ts.density_queue.push(mesh.id());
                continue;
            }
        };
        if dens <= 0.0 {
            continue;
        }
        if full.is_some() {
            slot.add(FULL_MIPS_DEMAND, true);
            continue;
        }
        let (demand, seen) = instance_demand(cam, focal, dens, gt, aabb, range, vis.is_none_or(|v| v.get()), hidden, (ts.pass.real, ts.pass.slack));
        slot.add(demand, seen);
    }
    let mut out: HashMap<u32, ExtImg> = HashMap::new();
    // Every material's images (drawn or not): `ext_retarget` scans materials only when a swap
    // touches one of them.
    let mut images: std::collections::HashSet<AssetId<Image>> = std::collections::HashSet::new();
    for (_, m) in mats.iter() {
        images.extend(m.streamed().into_iter().map(Handle::id));
    }
    ts.ext_images.insert(ty, images);
    for (id, d) in per_mat {
        let Some(m) = mats.get(id) else { continue };
        let masked = m.alpha_masked();
        let md = d.total() * if masked { ALPHA_DEMAND_SCALE } else { 1.0 };
        for h in m.streamed() {
            // The texture this image is (a current or pending chain, or a recent alias).
            let Some(i) = ts.by_image.get(&h.id()).copied().or_else(|| ts.aliases.get(&h.id()).map(|a| a.0)) else { continue };
            let e = out.entry(i).or_default();
            e.demand = e.demand.max(md);
            e.seen = e.seen.max(d.seen);
            e.users += d.n;
            e.alpha |= masked && d.n > 0;
        }
    }
    ts.ext_demand.insert(ty, out);
}

/// Re-points `M`'s texture slots to the streamer's current chains: this frame's swaps, and any
/// material added holding a recently replaced chain (an alias).
fn ext_retarget<M: StreamedTextures + Material>(ts: Res<TexStream>, mut mats: ResMut<Assets<M>>, mut added: MessageReader<AssetEvent<M>>) {
    let new: Vec<AssetId<M>> = added.read().filter_map(|e| if let AssetEvent::Added { id } = e { Some(*id) } else { None }).collect();
    let ty = std::any::TypeId::of::<M>();
    // Unknown image sets (before the first pass) count as touched.
    let touched = !ts.frame_swaps.is_empty() && ts.ext_images.get(&ty).is_none_or(|set| ts.frame_swaps.keys().any(|k| set.contains(k)));
    if !touched && new.is_empty() {
        return;
    }
    let target = |id: AssetId<Image>| -> Option<Handle<Image>> {
        if let Some(h) = ts.frame_swaps.get(&id) {
            return Some(h.clone());
        }
        let &(i, _) = ts.aliases.get(&id)?;
        ts.texs.get(i as usize)?.as_ref()?.handle.clone().filter(|h| h.id() != id)
    };
    let check: Vec<AssetId<M>> = if touched { mats.ids().collect() } else { new };
    for id in check {
        let Some(m) = mats.get(id) else { continue };
        if !m.streamed().into_iter().any(|h| target(h.id()).is_some()) {
            continue;
        }
        let Some(mut m) = mats.get_mut(id) else { continue };
        for slot in m.streamed_mut() {
            if let Some(h) = slot.as_ref().and_then(|h| target(h.id())) {
                *slot = Some(h);
            }
        }
    }
}

impl TexStream {
    /// Meshes the demand pass met whose texel density isn't computed yet (budgeted per frame):
    /// their entities add no demand, so the plan can't count their textures yet (transit gate:
    /// the plan is only complete once this is 0 and a pass has run since).
    pub fn densities_pending(&self) -> usize {
        self.density_queue.len()
    }

    /// Arrival readiness for the transit gate (docs/design/transitions.md): over the textures
    /// that the last completed demand pass saw on screen, how many have their planned mips
    /// resident. `pass_done` is false until a pass that started at or after `since` (e.g. the
    /// teleport) has finished; until then the counts describe the old view.
    #[allow(dead_code)]
    pub fn view_readiness(&self, since: Instant) -> ViewReadiness {
        let mut r = ViewReadiness { pass_done: self.last_pass_start.is_some_and(|t| t >= since), ..Default::default() };
        for t in self.texs.iter().flatten() {
            if t.demand <= 0.0 || t.error.is_some() {
                continue;
            }
            r.wanted += 1;
            let sharp = t.pending.is_none() && t.res.is_some_and(|l| l <= t.target);
            if sharp {
                r.sharp += 1;
            } else {
                r.missing_bytes += t.bytes(t.target).saturating_sub(t.resident_bytes());
            }
        }
        r
    }

    /// Whether `id` is one of the streamer's images (VRAM breakdown: pool vs everything else).
    pub fn owns(&self, id: AssetId<Image>) -> bool {
        self.by_image.contains_key(&id)
    }

    /// Starts streaming `path` (KTX2) sampled as sRGB or not, at most `max_dim` px per
    /// side (`None` = full size). Shared per (path, srgb, cap).
    pub fn request(&mut self, path: PathBuf, srgb: bool, max_dim: Option<u32>) -> TexId {
        let key = format!("{}|{srgb}|{max_dim:?}", path.display());
        self.last_request = Some(Instant::now());
        if let Some(&i) = self.by_key.get(&key)
            && let Some(t) = self.texs[i as usize].as_mut()
        {
            t.handed_out = false;
            return TexId(i);
        }
        let i = self.texs.len() as u32;
        self.texs.push(Some(Tex {
            path,
            srgb,
            cap: max_dim.filter(|c| *c > 0),
            ktx: None,
            fixed_bytes: None,
            min_level: 0,
            tail: 0,
            res: None,
            handle: None,
            pending: None,
            demand: 0.0,
            want: 0,
            target: 0,
            handed_out: false,
            error: None,
            users: 0,
            offscreen: false,
            seen_demand: 0.0,
            seen_at: None,
            alpha: false,
            reserved: None,
            near: false,
            short_since: None,
        }));
        self.by_key.insert(key, i);
        self.fresh.push(i);
        TexId(i)
    }

    /// [`Self::request`] for a caller that needs an image handle *now* (the avatar materials):
    /// `reserved` (from `Assets<Image>`'s handle provider, no asset yet) becomes the texture's
    /// first chain when it uploads. If the texture already has a chain, `reserved` is an alias of
    /// it: materials built from it are re-pointed ([`stream_material`]). Marks the texture handed
    /// out (released once nothing but the streamer holds it).
    pub fn request_reserved(&mut self, path: PathBuf, srgb: bool, max_dim: Option<u32>, reserved: Handle<Image>) -> TexId {
        let id = self.request(path, srgb, max_dim);
        let frame = self.frame;
        if let Some(t) = self.texs[id.0 as usize].as_mut() {
            t.handed_out = true;
            if t.handle.is_none() && t.reserved.is_none() && t.pending.as_ref().is_none_or(|p| !matches!(p.stage, Stage::Uploaded(..) | Stage::Ready(_))) {
                t.reserved = Some(reserved);
            } else {
                self.aliases.insert(reserved.id(), (id.0, frame.wrapping_add(ALIAS_FRAMES)));
            }
        }
        id
    }

    /// (current chain, failed) of a texture; `None` once it was released.
    pub fn state(&self, id: TexId) -> Option<(Option<Handle<Image>>, bool)> {
        let t = self.texs.get(id.0 as usize)?.as_ref()?;
        Some((t.handle.clone(), t.error.is_some()))
    }

    /// The texture's current image once its first chain is on the GPU.
    pub fn take_handle(&mut self, id: TexId) -> Option<Handle<Image>> {
        let t = self.texs.get_mut(id.0 as usize)?.as_mut()?;
        let h = t.handle.clone()?;
        t.handed_out = true;
        Some(h)
    }

    pub fn error(&self, id: TexId) -> Option<&str> {
        self.texs.get(id.0 as usize)?.as_ref()?.error.as_deref()
    }

    /// Drops textures nothing but the streamer holds any more. Returns how many.
    pub fn release_unused(&mut self) -> usize {
        fn unshared(h: &Handle<Image>) -> bool {
            matches!(h, Handle::Strong(a) if Arc::strong_count(a) == 1)
        }
        let mut n = 0;
        for slot in &mut self.texs {
            let Some(t) = slot else { continue };
            let idle = t.handed_out && t.handle.as_ref().is_some_and(unshared) && (t.pending.is_none() || t.error.is_some());
            if idle {
                if let Some(h) = &t.handle {
                    self.by_image.remove(&h.id());
                }
                self.by_key.remove(&format!("{}|{}|{:?}", t.path.display(), t.srgb, t.cap));
                *slot = None;
                n += 1;
            }
        }
        self.stats.released += n as u64;
        n
    }

    /// Re-links material `id` in the image -> material index (`m` None: it was removed).
    fn index_material(&mut self, id: AssetId<StandardMaterial>, m: Option<&StandardMaterial>) {
        let new: Option<[Option<AssetId<Image>>; 6]> = m.map(|m| tex_fields(m).map(|h| h.map(Handle::id)));
        let old = match new {
            Some(n) => self.mat_imgs.insert(id, n),
            None => self.mat_imgs.remove(&id),
        };
        if old.is_some() && old == new {
            return;
        }
        for img in old.iter().flatten().flatten() {
            if let Some(v) = self.img_mats.get_mut(img) {
                v.retain(|x| *x != id);
                if v.is_empty() {
                    self.img_mats.remove(img);
                }
            }
        }
        for img in new.iter().flatten().flatten() {
            let v = self.img_mats.entry(*img).or_default();
            if !v.contains(&id) {
                v.push(id);
            }
        }
    }

    fn live(&self) -> impl Iterator<Item = &Tex> {
        self.texs.iter().flatten()
    }
}

// ---------------------------------------------------------------------------
// Demand pass + plan
// ---------------------------------------------------------------------------

/// Whether a mesh's vertex data stays in the main world (false: it moved to the render world).
fn readable(mesh: &Mesh) -> bool {
    mesh.asset_usage.contains(bevy::asset::RenderAssetUsages::MAIN_WORLD)
}

/// Metres per UV unit of a mesh (area-weighted over UV_0); 0 when it has no usable UVs.
pub(crate) fn mesh_density(mesh: &Mesh) -> f32 {
    let Some(VertexAttributeValues::Float32x3(p)) = mesh.attribute(Mesh::ATTRIBUTE_POSITION) else {
        return 0.0;
    };
    // UV0 is f32 or (packed, `vpack`) exact halves.
    let decoded;
    let uv: &[[f32; 2]] = match mesh.attribute(Mesh::ATTRIBUTE_UV_0) {
        Some(VertexAttributeValues::Float32x2(uv)) => uv,
        Some(v) => match crate::vpack::decode_f2(v) {
            Some(d) => {
                decoded = d;
                &decoded
            }
            None => return 0.0,
        },
        None => return 0.0,
    };
    let (mut area, mut uv_area) = (0.0f64, 0.0f64);
    let mut tri = |a: usize, b: usize, c: usize| {
        let (Some(pa), Some(pb), Some(pc)) = (p.get(a), p.get(b), p.get(c)) else { return };
        let (Some(ua), Some(ub), Some(uc)) = (uv.get(a), uv.get(b), uv.get(c)) else { return };
        let (pa, pb, pc) = (Vec3::from(*pa), Vec3::from(*pb), Vec3::from(*pc));
        let wa = (pb - pa).cross(pc - pa).length() as f64;
        let ta = ((ub[0] - ua[0]) * (uc[1] - ua[1]) - (uc[0] - ua[0]) * (ub[1] - ua[1])).abs() as f64;
        if wa.is_finite() && ta.is_finite() && ta > 1e-12 {
            area += wa;
            uv_area += ta;
        }
    };
    match mesh.indices() {
        Some(Indices::U32(ix)) => ix.as_chunks::<3>().0.iter().for_each(|t| tri(t[0] as usize, t[1] as usize, t[2] as usize)),
        Some(Indices::U16(ix)) => ix.as_chunks::<3>().0.iter().for_each(|t| tri(t[0] as usize, t[1] as usize, t[2] as usize)),
        None => (0..p.len() / 3).for_each(|i| tri(i * 3, i * 3 + 1, i * 3 + 2)),
    }
    if uv_area <= 0.0 { 0.0 } else { (area / uv_area).sqrt() as f32 }
}

/// Texture handles of a material (the fields hlmaterial / the look may set).
pub(crate) fn tex_fields(m: &StandardMaterial) -> [Option<&Handle<Image>>; 6] {
    [
        m.base_color_texture.as_ref(),
        m.normal_map_texture.as_ref(),
        m.metallic_roughness_texture.as_ref(),
        m.occlusion_texture.as_ref(),
        m.emissive_texture.as_ref(),
        m.depth_map.as_ref(),
    ]
}

fn tex_fields_mut(m: &mut StandardMaterial) -> [&mut Option<Handle<Image>>; 6] {
    [
        &mut m.base_color_texture,
        &mut m.normal_map_texture,
        &mut m.metallic_roughness_texture,
        &mut m.occlusion_texture,
        &mut m.emissive_texture,
        &mut m.depth_map,
    ]
}

type Drawn = (
    &'static Mesh3d,
    &'static MeshMaterial3d<StandardMaterial>,
    &'static GlobalTransform,
    Option<&'static Aabb>,
    Option<&'static FullMips>,
    Option<&'static VisibilityRange>,
    Option<&'static ViewVisibility>,
    Has<DemandProxy>,
);

/// On a hidden stand-in entity that draws nothing but asks for another material's textures at
/// that material's nearest instance (`hlmaterial::layers` / `surfaces` texture proxies): it
/// always counts as on screen ([`HIDDEN_PRIMITIVE_SCALE`] does not apply).
#[derive(Component)]
pub struct DemandProxy;

/// UE `r.Streaming.HiddenPrimitiveScale` (0.5, BaseEngine.ini): an instance no view drew last
/// frame (off screen, hidden, or outside its LOD's draw range) asks for half the resolution, and
/// a texture only such instances use is the first to lose levels when the pool is short
/// ([`fit_pool`]). Owner report 2026-10-12 (blurry forest): the pool was cut to 500 MiB against a
/// 1646 MiB plan and the cut fell on the textures in front of the camera as much as on the ones
/// behind it. `OPENHL_TEXSTREAM_HIDDEN_SCALE=1` = old behaviour (every instance as if on screen).
const HIDDEN_PRIMITIVE_SCALE: f32 = 0.5;

/// rc89: seconds a texture seen on screen keeps its on-screen demand (`OPENHL_TEXSTREAM_SEEN_HOLD_S`,
/// default 8; 0 = the rc88 behaviour, off screen from the first pass that did not draw it).
fn seen_hold() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_TEXSTREAM_SEEN_HOLD_S").ok().and_then(|v| v.trim().parse::<f32>().ok()).map_or(8.0, |v| v.max(0.0)))
}

/// Remembers each on-screen texture's demand and lends it to the passes within `hold` s after it
/// left the view (still in use: `demand > 0`), as if still on screen (see [`seen_hold`]).
fn apply_seen_hold(texs: &mut [Option<Tex>], demand: &mut [f32], seen: &mut [f32], now: Instant, hold: f32) {
    if hold <= 0.0 {
        return;
    }
    for (i, slot) in texs.iter_mut().enumerate() {
        let Some(t) = slot else { continue };
        if seen[i] > 0.0 {
            t.seen_demand = demand[i];
            t.seen_at = Some(now);
        } else if demand[i] > 0.0 && t.seen_at.is_some_and(|at| now.saturating_duration_since(at).as_secs_f32() < hold) {
            demand[i] = demand[i].max(t.seen_demand);
            seen[i] = t.seen_demand;
        }
    }
}

fn hidden_scale() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| {
        std::env::var("OPENHL_TEXSTREAM_HIDDEN_SCALE").ok().and_then(|v| v.parse::<f32>().ok()).map_or(HIDDEN_PRIMITIVE_SCALE, |v| v.clamp(0.05, 1.0))
    })
}

/// One material's demand in a pass: the highest of an instance drawn last frame, the highest of
/// one not drawn (already scaled by [`hidden_scale`]), and the entities drawing it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct MatDemand {
    seen: f32,
    hidden: f32,
    n: u32,
    /// rc175: an on-screen instance within [`near_keep_m`].
    near: bool,
}

impl MatDemand {
    fn add(&mut self, demand: f32, seen: bool) {
        let slot = if seen { &mut self.seen } else { &mut self.hidden };
        *slot = slot.max(demand);
    }
    fn merge(&mut self, o: &MatDemand) {
        self.seen = self.seen.max(o.seen);
        self.hidden = self.hidden.max(o.hidden);
        self.n += o.n;
        self.near |= o.near;
    }
    fn total(&self) -> f32 {
        self.seen.max(self.hidden)
    }
}

/// Screen px per UV unit one instance asks for, and whether it counts as on screen.
/// - `d`: camera to the instance's bounding sphere (0.25 m minimum), `dens` metres per UV unit;
/// - a [`VisibilityRange`] the camera is short of (a far LOD, an HLOD proxy, an imposter) is
///   measured from where it starts drawing (UE's texture-instance `MinDistance`), and like one
///   past its range it is not on screen;
/// - `drawn`: some view drew it last frame (`ViewVisibility`), or it is a [`DemandProxy`].
fn instance_demand(cam: Vec3, focal: f32, dens: f32, gt: &GlobalTransform, aabb: Option<&Aabb>, range: Option<&VisibilityRange>, drawn: bool, hidden: f32, (real, slack): (Vec3, f32)) -> (f32, bool) {
    let m3 = gt.affine().matrix3;
    let scale = m3.x_axis.length().max(m3.y_axis.length()).max(m3.z_axis.length());
    let mut d = instance_dist(cam, gt, aabb, slack);
    let mut seen = drawn;
    if let Some(r) = range {
        let pos = match (r.use_aabb, aabb) {
            (true, Some(a)) => gt.transform_point(Vec3::from(a.center)),
            _ => gt.translation(),
        };
        // LOD draw ranges are the real camera's.
        let rd = pos.distance(if slack > 0.0 { real } else { cam });
        if rd < r.start_margin.start {
            d += r.start_margin.start - rd;
            seen = false;
        } else if rd > r.end_margin.end {
            seen = false;
        }
    }
    let demand = focal / d * dens * scale;
    (if seen { demand } else { demand * hidden }, seen)
}

/// Camera to an instance's bounding sphere, less `slack` (0.25 m minimum; see [`instance_demand`]).
fn instance_dist(cam: Vec3, gt: &GlobalTransform, aabb: Option<&Aabb>, slack: f32) -> f32 {
    let m3 = gt.affine().matrix3;
    let scale = m3.x_axis.length().max(m3.y_axis.length()).max(m3.z_axis.length());
    let (center, radius) = match aabb {
        Some(a) => (gt.transform_point(Vec3::from(a.center)), Vec3::from(a.half_extents).length() * scale),
        None => (gt.translation(), 0.0),
    };
    ((center - cam).length() - radius - slack).max(0.25)
}

/// rc175 near pop-in: textures an on-screen instance within this many metres uses are cut by the
/// pool only after every other texture has given [`NEAR_FIRST_LEVELS`] levels
/// (`OPENHL_TEX_NEAR_KEEP_M`, default 8; 0 = off, the old shared sweep). Returns the near
/// distance (8 m when off: the `near` metric still counts) and whether the pool keeps them.
fn near_keep_m() -> (f32, bool) {
    static V: std::sync::OnceLock<(f32, bool)> = std::sync::OnceLock::new();
    *V.get_or_init(|| match std::env::var("OPENHL_TEX_NEAR_KEEP_M").ok().and_then(|v| v.trim().parse::<f32>().ok()) {
        Some(v) if v <= 0.0 => (NEAR_KEEP_M, false),
        Some(v) => (v, true),
        None => (NEAR_KEEP_M, true),
    })
}

const NEAR_KEEP_M: f32 = 8.0;

/// Per-thread results of the parallel demand pass: material → demand, meshes without a texel
/// density yet.
type PassLocal = (HashMap<AssetId<StandardMaterial>, MatDemand>, Vec<AssetId<Mesh>>);

/// Demand pass over every mesh entity (in parallel, or time-sliced with
/// `OPENHL_TEXSTREAM_PAR=0`); when a pass completes, each texture's wanted level and the
/// pool-fitted plan are recomputed.
#[allow(clippy::too_many_arguments)]
fn plan(
    mut ts: ResMut<TexStream>,
    settings: Res<TexStreamSettings>,
    meshes: Res<Assets<Mesh>>,
    materials: Res<Assets<StandardMaterial>>,
    all: Query<Entity, (With<Mesh3d>, With<MeshMaterial3d<StandardMaterial>>)>,
    drawn: Query<Drawn>,
    cams: Query<(&Camera, &GlobalTransform, &Projection, Option<&bevy::camera::RenderTarget>), With<Camera3d>>,
    windows: Query<&Window, With<bevy::window::PrimaryWindow>>,
    over: Option<Res<crate::world::stream::StreamOverride>>,
    orbits: Query<(&Camera, &GlobalTransform, &crate::camera::OrbitCam)>,
    mut par: Local<bevy::utils::Parallel<PassLocal>>,
    mesh_mem: Option<Res<crate::meshmem::MeshMem>>,
) {
    let t0 = Instant::now();
    let view = DemandView {
        window_h: windows.iter().next().map(|w| w.physical_height() as f32).filter(|h| *h > 0.0),
        arrival: over.as_ref().filter(|o| o.covered).and_then(|o| o.focus),
        // The camera looks at its pivot from `arm` metres back.
        orbit: orbits.iter().find(|(c, ..)| c.is_active).map(|(_, gt, o)| (gt.translation() + gt.forward() * o.arm, o.arm)),
    };
    plan_step(&mut ts, &settings, (&meshes, mesh_mem.as_deref()), &materials, &all, &drawn, &cams, view, &mut par, t0);
    ts.plan_frame_ms = t0.elapsed().as_secs_f32() * 1000.0;
}

/// Pool-fit importance bonus for chains already resident at (or sharper than) their want.
const RESIDENT_BONUS: f32 = 1.5;
/// A resident chain goes coarser only once the wanted level is this far past its own (in mip
/// levels): HL-style hysteresis, so demand jitter (camera bob, LOD parts parking and unparking)
/// does not drop and re-raise a mip. Going sharper is immediate.
const DOWNGRADE_HYSTERESIS: f32 = 0.5;

/// Levels a texture that only off-screen instances use gives up before any on-screen texture
/// loses one (UE's budget pass trims non-visible textures first, `UpdateBudgetedMips`).
const OFFSCREEN_FIRST_LEVELS: u32 = 2;

/// rc175: levels every texture that is not near gives up before a near one loses any.
const NEAR_FIRST_LEVELS: u32 = 3;

/// Fits the plan (`texs[..].target`, `total` bytes) into `pool` bytes: first up to
/// [`OFFSCREEN_FIRST_LEVELS`] levels from the `offscreen` textures, then (rc175) up to
/// [`NEAR_FIRST_LEVELS`] from every texture that is not `near`, then a level at a time from
/// every texture, lowest `key` first in each round. Returns the fitted total.
fn fit_pool(texs: &mut [Option<Tex>], key: &[f32], offscreen: &[bool], near: &[bool], pool: u64, mut total: u64) -> u64 {
    if total <= pool {
        return total;
    }
    let mut order: Vec<usize> = (0..texs.len()).filter(|&i| texs[i].as_ref().is_some_and(Tex::streamable)).collect();
    order.sort_by(|&a, &b| key[a].total_cmp(&key[b]));
    // 0 = every texture, 1 = off-screen only, 2 = not near only.
    let mut sweep = |only: u8, rounds: u32, total: &mut u64| {
        for _ in 0..rounds {
            let mut changed = false;
            for &i in &order {
                if *total <= pool {
                    return;
                }
                if only == 1 && !offscreen.get(i).copied().unwrap_or(false) {
                    continue;
                }
                if only == 2 && near.get(i).copied().unwrap_or(false) {
                    continue;
                }
                let Some(t) = texs[i].as_mut() else { continue };
                if let Some(n) = t.coarser(t.target) {
                    *total -= t.bytes(t.target) - t.bytes(n);
                    t.target = n;
                    changed = true;
                }
            }
            if !changed {
                return;
            }
        }
    };
    sweep(1, OFFSCREEN_FIRST_LEVELS, &mut total);
    if near.iter().any(|n| *n) {
        sweep(2, NEAR_FIRST_LEVELS, &mut total);
    }
    sweep(0, u32::MAX, &mut total);
    total
}

/// `lf` (a fractional wanted level), no sharper than the level at which a `full_dim`-px texture
/// is `max_px` per side (0 = no cap): the top mips of a 4096 texture never load on a 4 GB card.
pub fn min_level_for_cap(lf: f32, full_dim: u32, max_px: u32) -> f32 {
    if max_px == 0 || full_dim <= max_px {
        return lf;
    }
    lf.max((full_dim as f32 / max_px as f32).log2())
}

/// The wanted level for fractional level `lf`, given the resident level.
fn keep_resident_level(lf: f32, res: Option<u32>) -> u32 {
    let want = lf.floor().max(0.0) as u32;
    match res {
        Some(r) if r < want && lf < r as f32 + 1.0 + DOWNGRADE_HYSTERESIS => r,
        _ => want,
    }
}

/// What the demand pass sees when the play camera can't tell it (transit-11: hundreds of
/// textures fell below plan the moment the curtain lifted, and the plaza ground sharpened 1–6 s
/// after reveal while the gate counted 0 below plan).
/// - `window_h`: the primary window's height. A camera that is off has no viewport, and the old
///   720 px fallback halved the demand on a 1440p window (one mip level coarser everywhere).
/// - `arrival`: behind a transition's curtain with no active camera, the arrival point.
#[derive(Clone, Copy, Default)]
struct DemandView {
    window_h: Option<f32>,
    arrival: Option<Vec3>,
    /// rc89: the play camera's orbit pivot and arm length ([`orbit_demand`]).
    orbit: Option<(Vec3, f32)>,
}

/// rc89 perf (owner: frame lag turning the camera fast): demand is measured from the third-person
/// camera's orbit pivot with distances shortened by the arm, i.e. for every position the camera
/// can swing to around the player, instead of from the camera itself. A fast turn swings the
/// camera ~2 × the arm across the pivot, which halved or doubled the distance to everything near
/// the player and re-planned its mips every pass (courtyard spin: ~1200 uploads and ~1500
/// material swaps per 5 s, the same churn with the pool short or not). `OPENHL_TEXSTREAM_ORBIT=0`
/// = from the camera (rc88).
fn orbit_demand() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_TEXSTREAM_ORBIT").map_or(true, |v| v != "0"))
}

/// Longest arm the orbit demand pulls distances in by (m).
const ORBIT_SLACK_MAX_M: f32 = 8.0;

/// The demand pass's eye and focal length (px): the active camera, else (curtain, launcher
/// menus) the first play camera with the arrival point as the eye while covered.
fn demand_eye(active: bool, cam_pos: Vec3, viewport_h: Option<f32>, fov: f32, view: DemandView) -> (Vec3, f32) {
    let h = viewport_h.or(view.window_h).unwrap_or(720.0);
    let eye = if active { cam_pos } else { view.arrival.unwrap_or(cam_pos) };
    (eye, h * 0.5 / (fov * 0.5).tan())
}

/// `OPENHL_TEXSTREAM_IDLE=0`: demand passes at the full rate even while the camera stands still.
fn idle_backoff() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_TEXSTREAM_IDLE").map_or(true, |v| v != "0"))
}

#[allow(clippy::too_many_arguments)]
fn plan_step(
    ts: &mut TexStream,
    settings: &TexStreamSettings,
    (meshes, mesh_mem): (&Assets<Mesh>, Option<&crate::meshmem::MeshMem>),
    materials: &Assets<StandardMaterial>,
    all: &Query<Entity, (With<Mesh3d>, With<MeshMaterial3d<StandardMaterial>>)>,
    drawn: &Query<Drawn>,
    cams: &Query<(&Camera, &GlobalTransform, &Projection, Option<&bevy::camera::RenderTarget>), With<Camera3d>>,
    view: DemandView,
    par: &mut bevy::utils::Parallel<PassLocal>,
    t0: Instant,
) {
    // Mesh texel densities (budgeted).
    while let Some(id) = ts.density_queue.pop() {
        // A mesh kept only for the render world has no vertex data to read here (reading it
        // panics). A world mesh released after its upload (`meshmem`) left its density behind;
        // the others (content pack props) carry no streamed textures: density 0.
        let d = match meshes.get(id) {
            Some(m) if readable(m) => mesh_density(m),
            Some(_) => mesh_mem.and_then(|x| x.facts(id)).map_or(0.0, |f| f.density),
            None => 0.0,
        };
        ts.density.insert(id, d);
        if t0.elapsed().as_secs_f32() * 1000.0 > settings.density_ms {
            break;
        }
    }
    if !settings.enabled {
        return;
    }
    let pass = &mut ts.pass;
    if pass.started.is_none() {
        // A whole demand pass walks every textured mesh (~170k in the Great Hall: a 15–20 ms burst,
        // perf-1 trace ~3 ms/frame averaged). Demand is distance-based, so while the camera stays
        // within a metre of the last pass, passes run 5× less often (`OPENHL_TEXSTREAM_IDLE=0` off).
        // Only window cameras plan demand. The HUD minimap camera (an image target at 1/3 size,
        // on for one frame in six) made the plan flip 812 <-> 1216 MiB every second with focal
        // 869 <-> 290 px, re-uploading ~23 MiB bursts each time (atmos-3/4, r42).
        let play = |rt: Option<&bevy::camera::RenderTarget>| !matches!(rt, Some(bevy::camera::RenderTarget::Image(_))) || crate::cine::is_capture_target(rt);
        let orbit = view.orbit.filter(|_| orbit_demand());
        let moved = match (pass.cam, cams.iter().find(|(c, _, _, rt)| c.is_active && play(*rt))) {
            (Some((p, _)), Some((_, gt, ..))) => orbit.map_or(gt.translation(), |o| o.0).distance_squared(p) > 1.0,
            _ => true,
        };
        let idle_k = if moved || !idle_backoff() { 1.0 } else { 5.0 };
        if pass.last_done.is_some_and(|t| t.elapsed().as_secs_f32() < settings.pass_interval_s * idle_k) {
            return;
        }
        // The active camera; else (the player launcher's menus, whose play camera is off
        // until the game starts) the play camera anyway, so the textures of the spawn view
        // stream in behind the menus.
        let Some((cam, gt, proj, _)) =
            cams.iter().find(|(c, _, _, rt)| c.is_active && play(*rt)).or_else(|| cams.iter().find(|(.., rt)| play(*rt)))
        else {
            return;
        };
        let Projection::Perspective(pp) = proj else { return };
        let vh = cam.physical_viewport_size().map(|s| s.y as f32).filter(|h| *h > 0.0);
        let (eye, focal) = demand_eye(cam.is_active, gt.translation(), vh, crate::camera::streaming_fov(pp.fov), view);
        pass.real = gt.translation();
        pass.slack = 0.0;
        let eye = match orbit {
            Some((pivot, arm)) if cam.is_active => {
                pass.slack = arm.clamp(0.0, ORBIT_SLACK_MAX_M);
                pivot
            }
            _ => eye,
        };
        pass.cam = Some((eye, focal));
        // With no active play camera (curtain, launcher menus) nothing was drawn last frame:
        // count every instance as on screen, or the reveal would start one level short.
        pass.hidden = if cam.is_active { hidden_scale() } else { 1.0 };
        pass.entities.clear();
        if !settings.parallel_pass {
            pass.entities.extend(all.iter());
        }
        pass.cursor = 0;
        pass.demand.clear();
        pass.work_ms = 0.0;
        pass.started = Some(Instant::now());
    }
    let Some((cam, focal)) = pass.cam else { return };
    let hidden = pass.hidden;
    let eye_slack = (pass.real, pass.slack);
    let near_m = near_keep_m().0;
    if settings.parallel_pass {
        // The whole pass in one frame on the compute pool (docs/design/render-performance.md
        // round 5): a linear walk of the query instead of ~175k random `get`s time-sliced at
        // 1 ms per frame, which kept the streamer at ~1.4 ms of every frame's main thread.
        let t = Instant::now();
        let density = &ts.density;
        drawn.par_iter().for_each_init(
            || par.borrow_local_mut(),
            |local, (mesh, mat, gt, aabb, full, range, vis, proxy)| {
                let slot = local.0.entry(mat.id()).or_default();
                slot.n += 1;
                let dens = match density.get(&mesh.id()) {
                    Some(d) => *d,
                    None => {
                        local.1.push(mesh.id());
                        return;
                    }
                };
                if dens <= 0.0 {
                    return;
                }
                if full.is_some() {
                    slot.add(FULL_MIPS_DEMAND, true);
                    return;
                }
                let drawn = proxy || vis.is_none_or(|v| v.get());
                let (demand, seen) = instance_demand(cam, focal, dens, gt, aabb, range, drawn, hidden, eye_slack);
                slot.add(demand, seen);
                if seen && near_m > 0.0 && !slot.near && instance_dist(cam, gt, aabb, eye_slack.1) <= near_m {
                    slot.near = true;
                }
            },
        );
        let mut n = 0usize;
        for (demand, unknown) in par.iter_mut() {
            for (id, d) in demand.drain() {
                n += d.n as usize;
                pass.demand.entry(id).or_default().merge(&d);
            }
            for id in unknown.drain(..) {
                let mut new = false;
                ts.density.entry(id).or_insert_with(|| {
                    new = true;
                    -1.0
                });
                if new {
                    ts.density_queue.push(id);
                }
            }
        }
        pass.entities.clear();
        pass.cursor = n;
        pass.work_ms = t.elapsed().as_secs_f32() * 1000.0;
    }
    let budget = settings.pass_ms / 1000.0;
    while !settings.parallel_pass && pass.cursor < pass.entities.len() {
        if pass.cursor % 256 == 255 && t0.elapsed().as_secs_f32() > budget {
            break;
        }
        let e = pass.entities[pass.cursor];
        pass.cursor += 1;
        let Ok((mesh, mat, gt, aabb, full, range, vis, proxy)) = drawn.get(e) else { continue };
        // Entities drawing the material (a swap re-specializes each of them).
        pass.demand.entry(mat.id()).or_default().n += 1;
        let dens = match ts.density.get(&mesh.id()) {
            Some(d) => *d,
            None => {
                ts.density.insert(mesh.id(), -1.0);
                ts.density_queue.push(mesh.id());
                continue;
            }
        };
        if dens <= 0.0 {
            continue;
        }
        let slot = pass.demand.entry(mat.id()).or_default();
        if full.is_some() {
            slot.add(FULL_MIPS_DEMAND, true);
            continue;
        }
        let drawn = proxy || vis.is_none_or(|v| v.get());
        let (demand, seen) = instance_demand(cam, focal, dens, gt, aabb, range, drawn, hidden, eye_slack);
        slot.add(demand, seen);
        if seen && near_m > 0.0 && !slot.near && instance_dist(cam, gt, aabb, eye_slack.1) <= near_m {
            slot.near = true;
        }
    }
    if !settings.parallel_pass {
        pass.work_ms += t0.elapsed().as_secs_f32() * 1000.0;
        if pass.cursor < pass.entities.len() {
            return;
        }
    }
    // Pass complete: material demand → texture demand → wanted level → plan.
    let started = pass.started.take();
    pass.last_done = Some(Instant::now());
    ts.stats.passes += 1;
    ts.stats.pass_ms = pass.work_ms;
    // (The parallel pass leaves its entity count in `cursor`.)
    ts.stats.pass_entities = if settings.parallel_pass { pass.cursor } else { pass.entities.len() };
    ts.mat_entities.clear();
    ts.mat_entities.extend(pass.demand.iter().map(|(id, d)| (*id, d.n)));
    let mut demand = vec![0.0f32; ts.texs.len()];
    let mut seen = vec![0.0f32; ts.texs.len()];
    let mut users = vec![0u32; ts.texs.len()];
    let mut alpha = vec![false; ts.texs.len()];
    let mut near = vec![false; ts.texs.len()];
    for (id, m) in materials.iter() {
        let d = pass.demand.get(&id).copied().unwrap_or_default();
        // Alpha-tested cards (hair, foliage) turn to blobs on coarse mips: two levels sharper.
        let masked = matches!(m.alpha_mode, AlphaMode::Mask(_) | AlphaMode::Blend);
        let md = d.total() * if masked { ALPHA_DEMAND_SCALE } else { 1.0 };
        for h in tex_fields(m).into_iter().flatten() {
            if let Some(&i) = ts.by_image.get(&h.id()) {
                demand[i as usize] = demand[i as usize].max(md);
                seen[i as usize] = seen[i as usize].max(d.seen);
                users[i as usize] += d.n;
                alpha[i as usize] |= masked && d.n > 0;
                near[i as usize] |= d.near;
            }
        }
    }
    // Materials other than `StandardMaterial` (`StreamedTextures`: avatars), from their last pass.
    for map in ts.ext_demand.values() {
        for (&i, e) in map {
            let i = i as usize;
            if i < demand.len() {
                demand[i] = demand[i].max(e.demand);
                seen[i] = seen[i].max(e.seen);
                users[i] += e.users;
                alpha[i] |= e.alpha;
            }
        }
    }
    // rc89 perf (owner: frame lag turning the camera fast): a texture seen on screen keeps that
    // demand, and counts as on screen, for [`seen_hold`] after it leaves the view. Without it a
    // fast 360° turn re-planned everything behind the camera at half resolution (UE's hidden
    // primitive scale) and, with the pool short, cut it first, so every turn back reloaded,
    // re-uploaded and re-bound it (courtyard spin: 700-1000 texture jobs in flight, 24 uploads
    // and ~15 material swaps a frame, frame time doubled).
    apply_seen_hold(&mut ts.texs, &mut demand, &mut seen, Instant::now(), seen_hold());
    let bias = settings.mip_bias;
    let max_px = settings.max_texture_px;
    let mut want_total = 0u64;
    for (i, slot) in ts.texs.iter_mut().enumerate() {
        let Some(t) = slot else { continue };
        t.demand = demand[i];
        t.users = users[i];
        t.offscreen = demand[i] > 0.0 && seen[i] <= 0.0;
        t.alpha = alpha[i];
        t.want = if !t.streamable() {
            0
        } else if t.demand <= 0.0 {
            t.tail
        } else {
            let lf = min_level_for_cap((t.full_dim() as f32 / t.demand).log2() + bias, t.full_dim(), max_px);
            t.snap(keep_resident_level(lf, t.res))
        };
        t.target = t.want;
        want_total += t.bytes(t.want);
    }
    ts.stats.want_bytes = want_total;
    // Fit the pool: drop a level from the least important textures first, repeatedly.
    let pool = (settings.pool_mib as f64 * MIB) as u64;
    let pool = pool - pool / POOL_RESERVE_DIV;
    let mut total = want_total;
    if total > pool {
        // Resident chains count 1.5x (RESIDENT_BONUS) so the cut falls on newcomers first and the
        // cut line does not move with every pass (owner play-test: terrain flickering between high
        // and low quality while walking; play build1 logged ~15k downgrades in 10 min with the pool
        // only 10-20 % short).
        let key: Vec<f32> = (0..ts.texs.len())
            .map(|i| demand[i] * if ts.texs[i].as_ref().is_some_and(|t| t.res.is_some_and(|r| r <= t.want)) { RESIDENT_BONUS } else { 1.0 })
            .collect();
        let offscreen: Vec<bool> = (0..ts.texs.len()).map(|i| demand[i] > 0.0 && seen[i] <= 0.0 && hidden < 1.0).collect();
        total = fit_pool(&mut ts.texs, &key, &offscreen, if near_keep_m().1 { &near } else { &[] }, pool, total);
    }
    // rc175: near textures short of their wanted level (the `near` part of the status line).
    let now = Instant::now();
    let (mut n_near, mut n_short, mut n_pool) = (0usize, 0usize, 0usize);
    let mut worst = ts.stats.near_worst_short_s;
    for (i, slot) in ts.texs.iter_mut().enumerate() {
        let Some(t) = slot else { continue };
        t.near = near[i] && t.demand > 0.0;
        let short = t.near && t.streamable() && t.res.is_none_or(|r| r > t.want);
        if !short {
            t.short_since = None;
            continue;
        }
        let since = *t.short_since.get_or_insert(now);
        worst = worst.max(now.saturating_duration_since(since).as_secs_f32());
        n_short += 1;
        n_pool += usize::from(t.target > t.want);
    }
    n_near += ts.texs.iter().flatten().filter(|t| t.near).count();
    ts.stats.near_textures = n_near;
    ts.stats.near_short = n_short;
    ts.stats.near_short_pool = n_pool;
    ts.stats.near_worst_short_s = worst;
    ts.stats.offscreen_textures = (0..ts.texs.len()).filter(|&i| demand[i] > 0.0 && seen[i] <= 0.0).count();
    // Diagnostic (transit-16: the plan doubled within 0.7 s of a reveal with no new entities, no
    // unparks, the pool unchanged): say what the pass saw whenever the plan moves by > 25 %.
    let old = ts.stats.plan_bytes;
    let (lo, hi) = (old.min(total) as f64, old.max(total) as f64);
    if hi > 64.0 * MIB && (lo <= 0.0 || hi / lo > 1.25) {
        let (eye, focal) = ts.pass.cam.unwrap_or((Vec3::NAN, f32::NAN));
        info!(
            "texstream: plan {:.0} -> {:.0} MiB (pass {}): eye ({:.1}, {:.1}, {:.1}), focal {:.0} px, {} entities, {} densities pending",
            old as f64 / MIB,
            total as f64 / MIB,
            ts.stats.passes,
            eye.x,
            eye.y,
            eye.z,
            focal,
            ts.stats.pass_entities,
            ts.density_queue.len()
        );
    }
    ts.stats.plan_bytes = total;
    ts.last_pass_start = started;
    debug_dump(ts);
}

/// `OPENHL_TEXSTREAM_DEBUG=<path substring>` (or `*`): every ~3 s, the matching
/// textures' demand and levels (the 25 most demanding).
fn debug_dump(ts: &mut TexStream) {
    static FILTER: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let Some(f) = FILTER.get_or_init(|| std::env::var("OPENHL_TEXSTREAM_DEBUG").ok().map(|s| s.to_lowercase())) else { return };
    if ts.pass.last_dump.is_some_and(|t| t.elapsed().as_secs_f32() < 3.0) {
        return;
    }
    ts.pass.last_dump = Some(Instant::now());
    if f == "bytes" {
        // Where the plan's bytes go (texture sharpness 2026-10-12): wanted (unconstrained) and
        // planned (pool-fitted) MiB by class, and the 25 biggest planned chains.
        let m = |b: u64| b as f64 / MIB;
        let mut cls = [(0u64, 0u64, 0usize); 4]; // opaque on screen, alpha on screen, opaque off, alpha off
        for t in ts.live().filter(|t| t.demand > 0.0) {
            let c = &mut cls[t.alpha as usize + 2 * t.offscreen as usize];
            c.0 += t.bytes(t.want);
            c.1 += t.bytes(t.target);
            c.2 += 1;
        }
        let mut s = format!("texstream bytes (camera {:.1}): want/plan MiB (textures)", ts.pass.cam.map_or(Vec3::ZERO, |c| c.0));
        for (name, c) in ["opaque on screen", "alpha on screen", "opaque off screen", "alpha off screen"].iter().zip(cls) {
            s.push_str(&format!(" | {name} {:.0}/{:.0} ({})", m(c.0), m(c.1), c.2));
        }
        let mut rows: Vec<&Tex> = ts.live().filter(|t| t.demand > 0.0).collect();
        rows.sort_by_key(|t| std::cmp::Reverse(t.bytes(t.target)));
        let dim = |t: &Tex, l: u32| t.ktx.as_ref().map_or(0, |k| k.dim(l));
        for t in rows.iter().take(25) {
            s.push_str(&format!(
                "\n  {:<48} {:>5}px {:>6.1} MiB demand {:>7.1} users {:>4} want {} target {}{}{}",
                t.path.file_stem().map_or_else(String::new, |x| x.to_string_lossy().into_owned()),
                t.full_dim(),
                m(t.bytes(t.target)),
                t.demand,
                t.users,
                dim(t, t.want),
                dim(t, t.target),
                if t.alpha { " alpha" } else { "" },
                if t.offscreen { " offscreen" } else { "" }
            ));
        }
        info!("{s}");
        return;
    }
    let mut rows: Vec<&Tex> = ts
        .live()
        .filter(|t| f == "*" || t.path.to_string_lossy().to_lowercase().contains(f.as_str()))
        .collect();
    rows.sort_by(|a, b| b.demand.total_cmp(&a.demand));
    let cam = ts.pass.cam.map_or(Vec3::ZERO, |c| c.0);
    let mut s = format!("texstream debug (camera {cam:.1}):");
    for t in rows.iter().take(25) {
        let dim = |l: Option<u32>| l.map_or("-".into(), |l| t.ktx.as_ref().map_or(0, |k| k.dim(l)).to_string());
        s.push_str(&format!(
            "\n  {:<48} {:>5}px demand {:>7.1} px/uv users {} | want {} target {} res {}{}",
            t.path.file_stem().map_or_else(String::new, |x| x.to_string_lossy().into_owned()),
            t.full_dim(),
            t.demand,
            t.users,
            dim(Some(t.want)),
            dim(Some(t.target)),
            dim(t.res),
            if t.pending.is_some() { " (loading)" } else { "" }
        ));
    }
    info!("{s}");
}

// ---------------------------------------------------------------------------
// Loads, uploads, swaps
// ---------------------------------------------------------------------------

/// Install-read priority of a downgrade under pool pressure (it frees memory upgrades wait on).
const DOWNGRADE_PRIORITY: f32 = 1.0e7;

/// Install-read priority of a load: its demand (screen px per UV unit; close-ups and near-camera
/// surfaces are the largest), doubled per level of blur still showing so a texture at its tail
/// beats one a level short; a downgrade (level coarser than resident) waits behind upgrades.
fn load_priority(demand: f32, level: u32, res: Option<u32>) -> f32 {
    match res {
        Some(r) if level >= r => demand * 0.01,
        Some(r) => demand * (1u32 << (r - level).min(8)) as f32,
        None => demand * 256.0,
    }
}

fn pump(
    mut ts: ResMut<TexStream>,
    settings: Res<TexStreamSettings>,
    fb: Res<Feedback>,
    mut images: ResMut<Assets<Image>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut progress: ResMut<hlmaterial::Progress>,
    time: Res<Time>,
    mut mat_events: MessageReader<AssetEvent<StandardMaterial>>,
) {
    let t0 = Instant::now();
    let ts = &mut *ts;
    ts.frame = ts.frame.wrapping_add(1);
    let pool = if settings.enabled { (settings.pool_mib as f64 * MIB) as u64 } else { u64::MAX };
    let upgrade_pool = pool - pool / POOL_RESERVE_DIV;
    // Perf-2: the textures with a load in progress (steps 1-4 visit only these; the old code made
    // a pass over every texture for each step).
    let incremental = pump_incremental();
    let pend: Vec<usize> = if incremental {
        ts.texs.iter().enumerate().filter(|(_, s)| s.as_ref().is_some_and(|t| t.pending.is_some())).map(|(i, _)| i).collect()
    } else {
        (0..ts.texs.len()).collect()
    };

    // 1. Finished loads.
    let mut by_image_new = vec![];
    let mut refresh: Vec<u32> = vec![];
    for &i in &pend {
        let Some(t) = ts.texs[i].as_mut() else { continue };
        let Some(p) = t.pending.as_mut() else { continue };
        let Stage::Loading(task) = &mut p.stage else { continue };
        if !task.is_finished() {
            // Queued install reads follow the latest demand (the camera moved).
            task.set_priority(load_priority(t.demand, p.level, t.res));
            continue;
        }
        match task.finish() {
            Ok(l) => {
                if let Loaded::First(ktx, img, level) = &l {
                    match ktx {
                        Some(k) => {
                            let (min, tail) = Tex::levels_for(k, settings.tail_px, t.cap);
                            (t.min_level, t.tail) = (min, tail);
                            t.ktx = Some(k.clone());
                            p.bytes = k.chain[*level as usize];
                        }
                        None => {
                            let b = img.data.as_ref().map_or(0, |d| d.len() as u64);
                            t.fixed_bytes = Some(b);
                            t.ktx = Some(Ktx {
                                format: img.texture_descriptor.format,
                                w: img.width(),
                                h: img.height(),
                                levels: vec![(0, b)],
                                chain: vec![b],
                                store: Store::default(),
                            });
                            p.bytes = b;
                        }
                    }
                    t.want = t.tail;
                    t.target = if settings.enabled { t.tail } else { t.min_level };
                }
                if matches!(l, Loaded::Skipped) {
                    t.pending = None;
                    if t.ktx.is_none() {
                        refresh.push(i as u32);
                    }
                    continue;
                }
                // The chain may start coarser than asked (the install's top levels unavailable):
                // record what is really resident, so the upgrade stays owed.
                if let Loaded::Chain(_, k) = &l
                    && *k != p.level
                {
                    p.level = *k;
                    p.bytes = t.ktx.as_ref().map_or(p.bytes, |kx| kx.chain[(*k as usize).min(kx.chain.len() - 1)]);
                }
                p.stage = Stage::Loaded(Box::new(l));
            }
            Err(e) => {
                warn!("texstream: {}: {e}", t.path.display());
                t.error = Some(e);
                t.pending = None;
            }
        }
    }

    // 2. Uploads (capped per frame, bytes and count; rc90: in steady play also by the steady
    //    upload cap, `world::stream::steady_upload_cap`).
    let byte_cap = (settings.upload_mib_per_frame as f64 * MIB) as u64;
    let byte_cap = match STEADY_UPLOAD_CAP.load(std::sync::atomic::Ordering::Relaxed) {
        0 => byte_cap,
        s => byte_cap.min(s),
    };
    let (mut up_bytes, mut up_n) = (0u64, 0usize);
    let up_t0 = Instant::now();
    for &i in &pend {
        if up_n >= settings.uploads_per_frame || (up_n > 0 && (up_bytes >= byte_cap || up_t0.elapsed().as_secs_f32() * 1000.0 > settings.upload_ms)) {
            break;
        }
        let Some(t) = ts.texs[i].as_mut() else { continue };
        let Some(p) = t.pending.as_mut() else { continue };
        if !matches!(p.stage, Stage::Loaded(_)) {
            continue;
        }
        if up_n > 0 && up_bytes + p.bytes > byte_cap {
            continue;
        }
        let Stage::Loaded(l) = std::mem::replace(&mut p.stage, Stage::Uploaded(Handle::default(), 0)) else { unreachable!() };
        let img = match *l {
            Loaded::First(_, img, _) | Loaded::Chain(img, _) => img,
            Loaded::Skipped => unreachable!("skipped loads never reach Loaded"),
        };
        // The first chain fills a reserved handle (`request_reserved`) if one was given out.
        let h = match t.reserved.take() {
            Some(r) if t.handle.is_none() => {
                let _ = images.insert(r.id(), img);
                r
            }
            _ => images.add(img),
        };
        by_image_new.push((h.id(), i as u32));
        p.stage = Stage::Uploaded(h, ts.frame);
        up_bytes += p.bytes;
        up_n += 1;
    }
    ts.stats.frame_uploads = up_n;
    ts.stats.frame_upload_bytes = up_bytes;
    ts.stats.frame_material_swaps = 0;
    if up_n > 0 {
        ts.stats.uploads += up_n as u64;
        ts.stats.uploaded_bytes += up_bytes;
        ts.stats.max_upload_frame_bytes = ts.stats.max_upload_frame_bytes.max(up_bytes);
    }

    // 3. Render-world feedback: which uploads are on the GPU.
    {
        let ready: Vec<AssetId<Image>> = match fb.0.lock() {
            Ok(mut f) => {
                f.waiting.extend(by_image_new.iter().map(|(id, _)| *id));
                std::mem::take(&mut f.ready)
            }
            Err(_) => vec![],
        };
        let ready: std::collections::HashSet<AssetId<Image>> = ready.into_iter().collect();
        let frame = ts.frame;
        let headless = !ts.has_render_app;
        for &i in &pend {
            let Some(t) = ts.texs[i].as_mut() else { continue };
            let Some(p) = t.pending.as_mut() else { continue };
            if let Stage::Uploaded(h, f) = &p.stage
                && (ready.contains(&h.id()) || (headless && frame.wrapping_sub(*f) >= 2))
            {
                p.stage = Stage::Ready(h.clone());
            }
        }
    }

    // 4. Swaps: textures whose new chain is on the GPU. Materials are re-pointed one by
    //    one inside a per-frame budget of the entities drawing them (each is
    //    re-specialized); a texture keeps both chains until its last material moved.
    let mut batch: HashMap<AssetId<Image>, Handle<Image>> = HashMap::new();
    let mut ready_ix: Vec<usize> = vec![];
    for &i in &pend {
        let Some(t) = ts.texs[i].as_ref() else { continue };
        let Some(p) = &t.pending else { continue };
        let Stage::Ready(h) = &p.stage else { continue };
        ts.by_image.insert(h.id(), i as u32);
        if let Some(old) = &t.handle {
            batch.insert(old.id(), h.clone());
        }
        ready_ix.push(i);
    }
    // `StreamedTextures` materials follow the same swaps (`ext_retarget`, after this system).
    ts.frame_swaps.clone_from(&batch);
    let frame = ts.frame;
    let mut first_chains: Vec<(u32, Handle<Image>)> = vec![];
    ts.aliases.retain(|_, (_, until)| until.wrapping_sub(frame) <= ALIAS_FRAMES);
    // Old ids still referenced after this frame's re-pointing.
    let mut still: std::collections::HashSet<AssetId<Image>> = std::collections::HashSet::new();
    // Perf-2: keep the image -> material index (asset events since last frame).
    let use_index = mat_index_enabled();
    if use_index {
        if !ts.index_ready {
            mat_events.clear();
            for (id, m) in materials.iter() {
                ts.index_material(id, Some(m));
            }
            ts.index_ready = true;
        } else {
            for ev in mat_events.read() {
                match *ev {
                    AssetEvent::Added { id } | AssetEvent::Modified { id } | AssetEvent::LoadedWithDependencies { id } => {
                        // A material made from a chain that was swapped out before its Added event
                        // reached us (made earlier in the frame of the swap) follows the texture.
                        let current = |h: &Handle<Image>| -> Option<Handle<Image>> {
                            let &(i, _) = ts.aliases.get(&h.id())?;
                            ts.texs.get(i as usize)?.as_ref()?.handle.clone().filter(|c| c.id() != h.id())
                        };
                        let stale = matches!(ev, AssetEvent::Added { .. }) && materials.get(id).is_some_and(|m| tex_fields(m).into_iter().flatten().any(|h| current(h).is_some()));
                        if stale && let Some(mut m) = materials.get_mut(id) {
                            for f in tex_fields_mut(&mut m) {
                                if let Some(c) = f.as_ref().and_then(current) {
                                    *f = Some(c);
                                }
                            }
                        }
                        ts.index_material(id, materials.get(id));
                    }
                    AssetEvent::Removed { id } => ts.index_material(id, None),
                    AssetEvent::Unused { .. } => {}
                }
            }
        }
    } else {
        mat_events.clear();
    }
    if !batch.is_empty() {
        let mut users: Vec<(AssetId<StandardMaterial>, u32)> = if use_index {
            let mut ids: Vec<AssetId<StandardMaterial>> = batch.keys().filter_map(|k| ts.img_mats.get(k)).flatten().copied().collect();
            ids.sort_unstable();
            ids.dedup();
            ids.into_iter().filter(|id| materials.contains(*id)).map(|id| (id, ts.mat_entities.get(&id).copied().unwrap_or(1))).collect()
        } else {
            materials
                .iter()
                .filter(|(_, m)| tex_fields(m).into_iter().flatten().any(|h| batch.contains_key(&h.id())))
                .map(|(id, _)| (id, ts.mat_entities.get(&id).copied().unwrap_or(1)))
                .collect()
        };
        // Cheapest first: most textures finish soon; a heavily shared material still goes alone.
        users.sort_by_key(|u| u.1);
        let mut budget = settings.swap_entities_per_frame as u32;
        let mut n = 0usize;
        for (id, cost) in users {
            if n > 0 && cost > budget {
                if let Some(m) = materials.get(id) {
                    still.extend(tex_fields(m).into_iter().flatten().map(Handle::id).filter(|x| batch.contains_key(x)));
                }
                continue;
            }
            if let Some(mut m) = materials.get_mut(id) {
                for f in tex_fields_mut(&mut m) {
                    if let Some(new) = f.as_ref().and_then(|h| batch.get(&h.id())) {
                        *f = Some(new.clone());
                    }
                }
            }
            if use_index {
                ts.index_material(id, materials.get(id));
            }
            budget = budget.saturating_sub(cost);
            n += 1;
        }
        ts.stats.material_swaps += n as u64;
        ts.stats.frame_material_swaps = n;
    }
    let swapped: Vec<usize> = ready_ix
        .into_iter()
        .filter(|&i| ts.texs[i].as_ref().is_some_and(|t| t.handle.as_ref().is_none_or(|h| !still.contains(&h.id()))))
        .collect();
    for i in swapped {
        let Some(t) = ts.texs[i].as_mut() else { continue };
        let Some(p) = t.pending.take() else { continue };
        let Stage::Ready(h) = p.stage else { continue };
        if let Some(old) = t.handle.take() {
            ts.by_image.remove(&old.id());
            ts.aliases.insert(old.id(), (i as u32, ts.frame.wrapping_add(ALIAS_FRAMES)));
            if t.res.is_some_and(|r| p.level > r) {
                ts.stats.downgrades += 1;
            }
        }
        ts.by_image.insert(h.id(), i as u32);
        if t.res.is_none() {
            first_chains.push((i as u32, h.clone()));
        }
        t.handle = Some(h);
        t.res = Some(p.level);
        ts.stats.swaps += 1;
    }
    // Aliases handed out before a texture's first chain existed (`request_reserved` racing an
    // upload) follow it now.
    if !first_chains.is_empty() && !ts.aliases.is_empty() {
        for (i, h) in first_chains {
            for (alias, _) in ts.aliases.iter().filter(|(_, (t, _))| *t == i) {
                ts.frame_swaps.insert(*alias, h.clone());
            }
        }
    }

    // 5. New loads: first loads (mip tail), then downgrades and upgrades by importance, inside the pool.
    let mut committed: u64 = 0;
    let mut in_flight = 0usize;
    let mut flight_bytes = 0u64;
    let account = |t: &Tex, committed: &mut u64, in_flight: &mut usize, flight_bytes: &mut u64| {
        *committed += t.resident_bytes();
        if let Some(p) = &t.pending {
            *committed += p.bytes;
            if matches!(p.stage, Stage::Loading(_) | Stage::Loaded(_)) {
                *in_flight += 1;
                *flight_bytes += p.bytes;
            }
        }
    };
    if incremental {
        // The first loads below only need the count in flight: the loads of `pend`.
        for &i in &pend {
            if let Some(p) = ts.texs[i].as_ref().and_then(|t| t.pending.as_ref())
                && matches!(p.stage, Stage::Loading(_) | Stage::Loaded(_))
            {
                in_flight += 1;
            }
        }
    } else {
        for t in ts.live() {
            account(t, &mut committed, &mut in_flight, &mut flight_bytes);
        }
    }
    let flight_cap = (settings.load_mib_in_flight as f64 * MIB) as u64;
    let io = IoTaskPool::get();
    let tail_px = settings.tail_px;
    // First loads (perf-2: from the list of new requests, not a pass over every texture).
    let order: Vec<usize> = if incremental {
        ts.fresh.extend(refresh);
        ts.fresh.sort_unstable();
        ts.fresh.dedup();
        ts.fresh.iter().map(|&i| i as usize).collect()
    } else {
        (0..ts.texs.len()).collect()
    };
    let mut started: Vec<u32> = vec![];
    for i in order {
        if in_flight >= settings.loads_in_flight * 2 {
            break;
        }
        let Some(t) = ts.texs.get_mut(i).and_then(Option::as_mut) else {
            started.push(i as u32);
            continue;
        };
        if t.ktx.is_some() || t.error.is_some() {
            started.push(i as u32);
            continue;
        }
        if t.pending.is_none() {
            started.push(i as u32);
            let (path, srgb, cap) = (t.path.clone(), t.srgb, t.cap);
            t.pending = Some(Pending {
                level: 0,
                bytes: 0,
                stage: Stage::Loading(LoadTask::Io(io.spawn(async move { load_first(path, srgb, tail_px, cap) }))),
            });
            // Level fixed up when the header is known (the tail).
            in_flight += 1;
        }
    }
    if incremental {
        started.sort_unstable();
        ts.fresh.retain(|i| started.binary_search(i).is_err());
    }
    // The first load's level is the tail; record it once known.
    for &i in &pend {
        let Some(t) = ts.texs[i].as_mut() else { continue };
        if let Some(p) = t.pending.as_mut()
            && t.res.is_none()
            && t.ktx.is_some()
        {
            p.level = if t.fixed_bytes.is_some() { 0 } else { t.tail };
        }
    }
    // Downgrades: any gap near the pool limit; with headroom only when the resident
    // chain is 8x+ sharper than needed (drop as you leave, without flip-flop churn).
    // Perf-2: one pass gathers the pool totals (incremental) and the candidates (they needed two).
    let mut raw: Vec<(f32, usize, u32, u32)> = vec![];
    if incremental {
        in_flight = 0;
    }
    for (i, slot) in ts.texs.iter().enumerate() {
        let Some(t) = slot else { continue };
        if incremental {
            account(t, &mut committed, &mut in_flight, &mut flight_bytes);
        }
        let (Some(r), None, true) = (t.res, &t.pending, t.streamable()) else { continue };
        if t.error.is_none() && t.target != r {
            raw.push((t.demand, i, t.target, r));
        }
    }
    let pressure = committed > upgrade_pool.saturating_sub(pool / 16);
    let gap = if committed > pool / 2 { 2 } else { 3 };
    let mut cand: Vec<(f32, usize, u32, bool)> = vec![];
    for (demand, i, target, r) in raw {
        if target < r {
            cand.push((demand, i, target, true));
        } else if target >= r + gap || pressure {
            cand.push((-1.0 - demand, i, target, false));
        }
    }
    // Downgrades first (they free memory), then upgrades by demand.
    cand.sort_by(|a, b| a.3.cmp(&b.3).then(b.0.total_cmp(&a.0)));
    let mut blocked = false;
    for (_, i, level, up) in cand {
        if in_flight >= settings.loads_in_flight || flight_bytes >= flight_cap {
            break;
        }
        let Some(t) = ts.texs[i].as_mut() else { continue };
        let need = t.bytes(level);
        // Upgrades stay out of the reserve; downgrades may use it (they free more than they take).
        if up && committed + need > upgrade_pool {
            blocked = true;
            continue;
        }
        // Downgrades always go: they free more than they take. Blocking them past the pool (as
        // before) left a pool cut by the VRAM guard unable to shrink anything (render-1 soak:
        // pool 2000 → 1000 MiB, resident stayed at 1.22 GB).
        if up && committed + need > pool {
            continue;
        }
        let (path, ktx) = (t.path.clone(), t.ktx.clone().expect("streamable"));
        if top_not_now(&ktx, level) {
            continue;
        }
        let prio = if !up && pressure { DOWNGRADE_PRIORITY } else { load_priority(t.demand, level, t.res) };
        t.pending = Some(Pending { level, bytes: need, stage: Stage::Loading(spawn_chain(path, ktx, level, prio)) });
        committed += need;
        in_flight += 1;
        flight_bytes += need;
    }
    // An upgrade didn't fit: cut over-resident textures (least important first) to their plan.
    if blocked && in_flight < settings.loads_in_flight {
        let mut victims: Vec<(f32, usize)> = ts
            .texs
            .iter()
            .enumerate()
            .filter_map(|(i, s)| s.as_ref().map(|t| (i, t)))
            .filter(|(_, t)| t.pending.is_none() && t.streamable() && t.res.is_some_and(|r| r < t.target))
            .map(|(i, t)| (t.demand, i))
            .collect();
        victims.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (_, i) in victims.into_iter().take(settings.loads_in_flight - in_flight) {
            let Some(t) = ts.texs[i].as_mut() else { continue };
            let level = t.target;
            let need = t.bytes(level);
            if committed + need > pool {
                continue;
            }
            let (path, ktx) = (t.path.clone(), t.ktx.clone().expect("streamable"));
            if top_not_now(&ktx, level) {
                continue;
            }
            t.pending = Some(Pending { level, bytes: need, stage: Stage::Loading(spawn_chain(path, ktx, level, DOWNGRADE_PRIORITY)) });
            committed += need;
        }
    }

    // 6. Stats + progress.
    let mut outstanding = 0usize;
    let mut below_plan = 0usize;
    let mut resident = 0u64;
    let mut n = 0usize;
    let mut flights = 0usize;
    for t in ts.live() {
        n += 1;
        resident += t.resident_bytes();
        if t.error.is_some() {
            continue;
        }
        if t.pending.is_some() {
            flights += 1;
        }
        if t.pending.is_some() || t.res.is_none() || (t.streamable() && t.res.is_some_and(|r| t.target < r)) {
            outstanding += 1;
        }
        if t.res.is_none() || (t.streamable() && t.res.is_some_and(|r| t.target < r)) {
            below_plan += 1;
        }
    }
    // Requests newer than the last complete demand pass: their wanted level isn't known yet.
    if settings.enabled && ts.last_request.is_some_and(|r| ts.last_pass_start.is_none_or(|p| p < r)) {
        outstanding += 1;
    }
    let st = &mut ts.stats;
    st.textures = n;
    st.resident_bytes = resident;
    st.committed_bytes = committed;
    st.peak_committed_bytes = st.peak_committed_bytes.max(committed);
    st.loads_in_flight = flights;
    st.outstanding = outstanding;
    st.below_plan = below_plan;
    progress.pending += outstanding;
    let now = time.elapsed_secs();
    if outstanding != ts.last_outstanding {
        ts.last_outstanding = outstanding;
        progress.last_change = now;
    }
    let pump_ms = t0.elapsed().as_secs_f32() * 1000.0;
    st.pump_ms_sum += pump_ms;
    st.pump_frames += 1;
    let ms = pump_ms + ts.plan_frame_ms;
    st.frame_ms = ms;
    st.worst_frame_ms = st.worst_frame_ms.max(ms);
    if now >= ts.next_log && n > 0 {
        ts.next_log = now + 5.0;
        info!("texstream: {} | {}", summary(st, &settings), crate::texpool::summary());
        st.worst_frame_ms = 0.0;
        st.pump_ms_sum = 0.0;
        st.pump_frames = 0;
        st.near_worst_short_s = 0.0;
    }
}

/// One-line state for logs.
pub fn summary(st: &TexStreamStats, settings: &TexStreamSettings) -> String {
    let m = |b: u64| b as f64 / MIB;
    format!(
        "{} textures, resident {:.0} MiB, committed {:.0} (peak {:.0}) / pool {:.0} MiB, plan {:.0} MiB (unconstrained {:.0}), \
{} off screen only, {} outstanding, {} loading | uploads {} ({:.0} MiB, max {:.1} MiB/frame), swaps {} ({} material updates, {} downgrades), released {} | \
demand pass {:.1} ms over {} entities, worst frame {:.2} ms, pump mean {:.3} ms | near (<= {:.0} m): {} textures, {} short of wanted ({} by the pool), longest short {:.1} s | top mips from the install: {} fetches, {:.0} MiB, avg {:.1} ms",
        st.textures,
        m(st.resident_bytes),
        m(st.committed_bytes),
        m(st.peak_committed_bytes),
        if settings.enabled { settings.pool_mib } else { f32::INFINITY },
        m(st.plan_bytes),
        m(st.want_bytes),
        st.offscreen_textures,
        st.outstanding,
        st.loads_in_flight,
        st.uploads,
        m(st.uploaded_bytes),
        m(st.max_upload_frame_bytes),
        st.swaps,
        st.material_swaps,
        st.downgrades,
        st.released,
        st.pass_ms,
        st.pass_entities,
        st.worst_frame_ms,
        st.pump_ms_sum / st.pump_frames.max(1) as f32,
        near_keep_m().0,
        st.near_textures,
        st.near_short,
        st.near_short_pool,
        st.near_worst_short_s,
        EXT_STATS[0].load(std::sync::atomic::Ordering::Relaxed),
        m(EXT_STATS[2].load(std::sync::atomic::Ordering::Relaxed)),
        EXT_STATS[1].load(std::sync::atomic::Ordering::Relaxed) as f64 / 1000.0 / EXT_STATS[0].load(std::sync::atomic::Ordering::Relaxed).max(1) as f64
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_render_world_only_mesh_is_not_read() {
        use bevy::asset::RenderAssetUsages;
        let topo = bevy::mesh::PrimitiveTopology::TriangleList;
        assert!(!super::readable(&Mesh::new(topo, RenderAssetUsages::RENDER_WORLD)));
        assert!(super::readable(&Mesh::new(topo, RenderAssetUsages::default())));
    }


    fn ktx(w: u32, h: u32, fmt: TextureFormat) -> Ktx {
        let (bw, bh) = fmt.block_dimensions();
        let b = fmt.block_copy_size(None).unwrap() as u64;
        let mut levels = vec![];
        let (mut x, mut y, mut off) = (w, h, 0u64);
        loop {
            let len = x.div_ceil(bw) as u64 * y.div_ceil(bh) as u64 * b;
            levels.push((off, len));
            off += len;
            if x <= bw && y <= bh {
                break;
            }
            (x, y) = ((x / 2).max(1), (y / 2).max(1));
        }
        let mut chain = vec![0; levels.len()];
        let mut acc = 0;
        for l in (0..levels.len()).rev() {
            acc += levels[l].1;
            chain[l] = acc;
        }
        Ktx { format: fmt, w, h, levels, chain, store: Store::default() }
    }

    /// render-124: a texture's header was read once, then the file was replaced by another layout of
    /// the same texture (zstd vs plain, as the tier exporter and a runtime export write it) and every
    /// later read used the old offsets ("Unknown frame descriptor"). Hammer: one thread keeps
    /// replacing the file (atomic rename) while readers stream chains with the header from the
    /// first read; every read must give the texture's exact bytes.
    #[test]
    fn chain_reads_survive_the_file_being_replaced_by_another_layout() {
        use hlassets::export::ktx2::{self, VkFormat, WriteOpts};
        let dir = std::env::temp_dir().join(format!("openhl-texstream-replace-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("T_Cairn_RockDetail_N.ktx2");
        // 64 px BC1, 5 levels (64 .. 4), varied bytes so zstd output differs per level.
        let levels: Vec<Vec<u8>> = (0..5u32).map(|i| (0..VkFormat::Bc1RgbaUnorm.level_size(64 >> i, 64 >> i)).map(|b| ((b as u32).wrapping_mul(2654435761u32) >> (i + 3)) as u8).collect()).collect();
        let plain = ktx2::write(VkFormat::Bc1RgbaUnorm, 64, 64, &levels).unwrap();
        let zstd = ktx2::write_ext(VkFormat::Bc1RgbaUnorm, 64, 64, &levels, &WriteOpts { zstd: Some(3), ..Default::default() }).unwrap();
        assert_ne!(plain.len(), zstd.len());
        hlassets::export::world::write_atomic(&path, &plain).unwrap();
        let cached = read_header(&mut std::fs::File::open(&path).unwrap(), false).unwrap().unwrap();
        let want: Vec<u8> = levels.concat();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let writer = {
            let (path, stop) = (path.clone(), stop.clone());
            std::thread::spawn(move || {
                let mut n = 0;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    hlassets::export::world::write_atomic(&path, if n % 2 == 0 { &zstd } else { &plain }).unwrap();
                    n += 1;
                }
                n
            })
        };
        let readers: Vec<_> = (0..4)
            .map(|_| {
                let (path, cached, want) = (path.clone(), cached.clone(), want.clone());
                std::thread::spawn(move || {
                    for _ in 0..400 {
                        // `spawn_chain`'s job, with the header from the first read.
                        let mut f = loop {
                            // A rename can briefly hold the name on Windows: retry the open only.
                            match std::fs::File::open(&path) {
                                Ok(f) => break f,
                                Err(_) => std::thread::yield_now(),
                            }
                        };
                        let ktx = current_layout(&mut f, cached.clone()).unwrap();
                        let (img, k) = read_chain(&mut f, &ktx, 0, false, false).unwrap().unwrap();
                        assert_eq!(k, 0);
                        assert!(img.data.as_deref() == Some(&want[..]), "a chain read gave other bytes");
                    }
                })
            })
            .collect();
        for r in readers {
            r.join().unwrap();
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(writer.join().unwrap() > 1, "the file was replaced while it was read");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tail_and_cap_levels() {
        let k = ktx(4096, 4096, TextureFormat::Bc7RgbaUnorm);
        assert_eq!(k.n(), 11); // 4096 .. 4
        assert_eq!(Tex::levels_for(&k, 64, None), (0, 6)); // 64 px
        assert_eq!(Tex::levels_for(&k, 64, Some(1024)), (2, 6));
        // Non-square: 2048x512 → tail at 64x16.
        let k = ktx(2048, 512, TextureFormat::Bc1RgbaUnorm);
        assert_eq!(Tex::levels_for(&k, 64, None).1, 5);
        // Small textures are their own tail.
        let k = ktx(32, 32, TextureFormat::Bc1RgbaUnorm);
        assert_eq!(Tex::levels_for(&k, 64, None), (0, 0));
    }

    /// Startup-conflict rule: `plan` (new window / override params) initialises in a bare World.
    #[test]
    fn plan_runs_in_a_world() {
        use bevy::ecs::system::RunSystemOnce;
        let mut world = World::new();
        world.insert_resource(TexStream::default());
        world.insert_resource(TexStreamSettings::default());
        world.init_resource::<Assets<Mesh>>();
        world.init_resource::<Assets<StandardMaterial>>();
        world.run_system_once(plan).expect("plan params valid");
    }

    #[test]
    fn downgrade_needs_half_a_level_of_margin() {
        // Resident at level 2: wanted 2.9 or 3.4 keeps 2; 3.6 drops to 3.
        assert_eq!(keep_resident_level(2.9, Some(2)), 2);
        assert_eq!(keep_resident_level(3.4, Some(2)), 2);
        assert_eq!(keep_resident_level(3.6, Some(2)), 3);
        // Sharper is immediate.
        assert_eq!(keep_resident_level(1.2, Some(2)), 1);
        // Nothing resident: plain floor.
        assert_eq!(keep_resident_level(3.4, None), 3);
        assert_eq!(keep_resident_level(-0.5, None), 0);
    }

    #[test]
    fn demand_eye_uses_window_and_arrival_when_camera_is_off() {
        let fov = std::f32::consts::FRAC_PI_2;
        let view = DemandView { window_h: Some(1440.0), arrival: Some(Vec3::new(100.0, 0.0, 0.0)), orbit: None };
        // Active camera with a viewport: its own position and height.
        let (e, f) = demand_eye(true, Vec3::ZERO, Some(1080.0), fov, view);
        assert_eq!(e, Vec3::ZERO);
        assert!((f - 540.0).abs() < 0.01);
        // Camera off behind the curtain: the window's height (not 720) and the arrival point.
        let (e, f) = demand_eye(false, Vec3::ZERO, None, fov, view);
        assert_eq!(e, Vec3::new(100.0, 0.0, 0.0));
        assert!((f - 720.0).abs() < 0.01);
        // Nothing known: the old 720 px fallback.
        let (_, f) = demand_eye(false, Vec3::ZERO, None, fov, DemandView::default());
        assert!((f - 360.0).abs() < 0.01);
    }

    #[test]
    fn install_reads_go_close_up_first() {
        // A close-up (high demand) beats a distant wall at the same blur.
        assert!(load_priority(4000.0, 0, Some(1)) > load_priority(50.0, 0, Some(1)));
        // A texture still at its tail beats one a level short at equal demand.
        assert!(load_priority(100.0, 0, Some(5)) > load_priority(100.0, 0, Some(1)));
        // A first load beats an upgrade; downgrades wait behind both.
        assert!(load_priority(100.0, 2, None) > load_priority(100.0, 2, Some(3)));
        assert!(load_priority(100.0, 3, Some(2)) < load_priority(1.0, 0, Some(1)));
    }

    #[test]
    fn chain_bytes() {
        let k = ktx(4096, 4096, TextureFormat::Bc3RgbaUnorm);
        assert_eq!(k.chain[0], 22369616); // the dragon leaves texture: 16 MiB + mips
        assert_eq!(k.chain[10], 16);
    }

    #[test]
    fn hidden_and_out_of_range_instances_ask_for_less() {
        let gt = GlobalTransform::from_translation(Vec3::new(0.0, 0.0, -20.0));
        let cam = Vec3::ZERO;
        // On screen: f / d · dens.
        let (on, seen) = instance_demand(cam, 1000.0, 1.0, &gt, None, None, true, 0.5, (cam, 0.0));
        assert!(seen && (on - 50.0).abs() < 1e-3);
        // Not drawn last frame: UE's HiddenPrimitiveScale.
        let (off, seen) = instance_demand(cam, 1000.0, 1.0, &gt, None, None, false, 0.5, (cam, 0.0));
        assert!(!seen && (off - 25.0).abs() < 1e-3);
        // A far LOD / HLOD the camera is short of: measured from where it starts drawing (100 m),
        // and not on screen.
        let far = VisibilityRange { start_margin: 100.0..110.0, end_margin: 1.0e7..1.0e7, use_aabb: false };
        let (d, seen) = instance_demand(cam, 1000.0, 1.0, &gt, None, Some(&far), true, 0.5, (cam, 0.0));
        assert!(!seen && (d - 1000.0 / 100.0 * 0.5).abs() < 1e-3);
        // Past its range: not on screen, distance unchanged.
        let near = VisibilityRange { start_margin: 0.0..0.0, end_margin: 10.0..12.0, use_aabb: false };
        let (d, seen) = instance_demand(cam, 1000.0, 1.0, &gt, None, Some(&near), true, 0.5, (cam, 0.0));
        assert!(!seen && (d - 25.0).abs() < 1e-3);
        // Inside its range: as without one.
        let inr = VisibilityRange { start_margin: 0.0..0.0, end_margin: 40.0..44.0, use_aabb: false };
        assert_eq!(instance_demand(cam, 1000.0, 1.0, &gt, None, Some(&inr), true, 0.5, (cam, 0.0)), (on, true));
        // Scale 1 (OPENHL_TEXSTREAM_HIDDEN_SCALE=1): the old demand.
        assert_eq!(instance_demand(cam, 1000.0, 1.0, &gt, None, None, false, 1.0, (cam, 0.0)).0, on);
    }

    #[test]
    fn mat_demand_keeps_on_and_off_screen_apart() {
        let mut a = MatDemand::default();
        a.add(10.0, true);
        a.add(40.0, false);
        a.n = 2;
        let mut b = MatDemand { seen: 20.0, hidden: 5.0, n: 3, near: false };
        b.merge(&a);
        assert_eq!(b, MatDemand { seen: 20.0, hidden: 40.0, n: 5, near: false });
        assert_eq!(b.total(), 40.0);
    }

    fn tex(k: Ktx, target: u32) -> Tex {
        let tail = k.n() - 1;
        Tex {
            path: PathBuf::new(),
            srgb: false,
            cap: None,
            ktx: Some(k),
            fixed_bytes: None,
            min_level: 0,
            tail,
            res: None,
            handle: None,
            pending: None,
            demand: 1.0,
            want: target,
            target,
            handed_out: false,
            error: None,
            users: 1,
            offscreen: false,
            seen_demand: 0.0,
            seen_at: None,
            alpha: false,
            reserved: None,
            near: false,
            short_since: None,
        }
    }

    /// rc89: demand from the orbit pivot with the arm as slack is the same wherever the camera
    /// swings around the pivot, and never below the demand from the camera itself; LOD draw
    /// ranges still use the real camera.
    #[test]
    fn orbit_demand_is_stable_as_the_camera_swings() {
        let pivot = Vec3::new(0.0, 1.5, 0.0);
        let arm = 4.0;
        let gt = GlobalTransform::from_translation(Vec3::new(3.0, 1.0, 0.0));
        let from_pivot = instance_demand(pivot, 1000.0, 1.0, &gt, None, None, true, 0.5, (pivot, arm)).0;
        for yaw in [0.0f32, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0] {
            let cam = pivot + Vec3::new(yaw.sin(), 0.0, yaw.cos()) * arm;
            assert_eq!(instance_demand(pivot, 1000.0, 1.0, &gt, None, None, true, 0.5, (cam, arm)).0, from_pivot);
            let own = instance_demand(cam, 1000.0, 1.0, &gt, None, None, true, 0.5, (cam, 0.0)).0;
            assert!(from_pivot >= own * 0.999, "yaw {yaw}: pivot demand {from_pivot} below the camera's own {own}");
        }
        // Out of its draw range from the real camera (12 m away) although the pivot is 3 m off.
        let range = VisibilityRange { start_margin: 0.0..0.0, end_margin: 5.0..6.0, use_aabb: false };
        let cam = Vec3::new(-9.0, 1.0, 0.0);
        assert!(!instance_demand(pivot, 1000.0, 1.0, &gt, None, Some(&range), true, 0.5, (cam, arm)).1);
    }

    /// rc89: a texture turned away from keeps its on-screen demand for the hold, then drops to
    /// the hidden demand; one never seen is never lent anything; hold 0 changes nothing.
    #[test]
    fn seen_hold_lends_on_screen_demand_for_a_while() {
        let k = || ktx(1024, 1024, TextureFormat::Bc1RgbaUnorm);
        let mut texs = vec![Some(tex(k(), 0)), Some(tex(k(), 0))];
        let t0 = Instant::now();
        // Pass 1: texture 0 on screen (demand 400), texture 1 only behind the camera (100).
        let (mut d, mut s) = (vec![400.0, 100.0], vec![400.0, 0.0]);
        apply_seen_hold(&mut texs, &mut d, &mut s, t0, 8.0);
        assert_eq!((d.clone(), s.clone()), (vec![400.0, 100.0], vec![400.0, 0.0]));
        // Pass 2, 2 s later: texture 0 now behind (hidden demand 200): still planned as seen at 400.
        let (mut d, mut s) = (vec![200.0, 100.0], vec![0.0, 0.0]);
        apply_seen_hold(&mut texs, &mut d, &mut s, t0 + std::time::Duration::from_secs(2), 8.0);
        assert_eq!(d, vec![400.0, 100.0]);
        assert!(s[0] > 0.0 && s[1] == 0.0);
        // Pass 3, past the hold: the hidden demand again.
        let (mut d, mut s) = (vec![200.0, 100.0], vec![0.0, 0.0]);
        apply_seen_hold(&mut texs, &mut d, &mut s, t0 + std::time::Duration::from_secs(9), 8.0);
        assert_eq!((d, s), (vec![200.0, 100.0], vec![0.0, 0.0]));
        // Unused now (demand 0): nothing lent, so its chain can go.
        let mut texs = vec![Some(tex(k(), 0))];
        apply_seen_hold(&mut texs, &mut [400.0], &mut [400.0], t0, 8.0);
        let (mut d, mut s) = (vec![0.0], vec![0.0]);
        apply_seen_hold(&mut texs, &mut d, &mut s, t0 + std::time::Duration::from_secs(1), 8.0);
        assert_eq!((d, s), (vec![0.0], vec![0.0]));
        // Hold 0 (`OPENHL_TEXSTREAM_SEEN_HOLD_S=0`): untouched.
        let (mut d, mut s) = (vec![200.0], vec![0.0]);
        apply_seen_hold(&mut texs, &mut d, &mut s, t0 + std::time::Duration::from_secs(1), 0.0);
        assert_eq!((d, s), (vec![200.0], vec![0.0]));
    }

    /// Test-only: `StandardMaterial` through the external-material path (parity §7.3).
    impl StreamedTextures for StandardMaterial {
        fn streamed(&self) -> Vec<&Handle<Image>> {
            tex_fields(self).into_iter().flatten().collect()
        }
        fn streamed_mut(&mut self) -> Vec<&mut Option<Handle<Image>>> {
            tex_fields_mut(self).into_iter().collect()
        }
        fn alpha_masked(&self) -> bool {
            false
        }
    }

    fn ext_world() -> World {
        let mut w = World::new();
        w.init_resource::<TexStream>();
        w.init_resource::<TexStreamSettings>();
        w.init_resource::<Assets<Image>>();
        w.init_resource::<Assets<StandardMaterial>>();
        w.init_resource::<Messages<AssetEvent<StandardMaterial>>>();
        w
    }

    /// Perf-2: a ready chain re-points exactly the materials sampling the old one (through the
    /// image -> material index kept from asset events), and a material made from a chain swapped
    /// out before its `Added` event was read follows the texture.
    #[test]
    fn pump_swaps_through_the_material_index() {
        use bevy::ecs::system::RunSystemOnce;
        bevy::tasks::IoTaskPool::get_or_init(bevy::tasks::TaskPool::new);
        let mut w = ext_world();
        w.init_resource::<Feedback>();
        w.init_resource::<hlmaterial::Progress>();
        w.init_resource::<Time>();
        w.resource_mut::<TexStream>().has_render_app = false;
        let (old, new, other) = {
            let mut images = w.resource_mut::<Assets<Image>>();
            (images.add(Image::default()), images.add(Image::default()), images.add(Image::default()))
        };
        let (m1, m2) = {
            let mut mats = w.resource_mut::<Assets<StandardMaterial>>();
            (
                mats.add(StandardMaterial { base_color_texture: Some(old.clone()), normal_map_texture: Some(old.clone()), ..default() }),
                mats.add(StandardMaterial { base_color_texture: Some(other.clone()), ..default() }),
            )
        };
        {
            let mut ts = w.resource_mut::<TexStream>();
            let mut t = tex(ktx(256, 256, TextureFormat::Bc1RgbaUnorm), 1);
            t.handle = Some(old.clone());
            t.res = Some(2);
            t.pending = Some(Pending { level: 1, bytes: 0, stage: Stage::Ready(new.clone()) });
            ts.texs.push(Some(t));
        }
        w.run_system_once(pump).unwrap();
        let mats = w.resource::<Assets<StandardMaterial>>();
        let m = mats.get(&m1).unwrap();
        assert_eq!(m.base_color_texture.as_ref().map(Handle::id), Some(new.id()));
        assert_eq!(m.normal_map_texture.as_ref().map(Handle::id), Some(new.id()));
        assert_eq!(mats.get(&m2).unwrap().base_color_texture.as_ref().map(Handle::id), Some(other.id()));
        let ts = w.resource::<TexStream>();
        assert_eq!(ts.texs[0].as_ref().unwrap().handle.as_ref().map(Handle::id), Some(new.id()));
        assert_eq!(ts.img_mats.get(&new.id()).map(Vec::len), Some(1), "m1 indexed under the new chain once");
        assert!(!ts.img_mats.contains_key(&old.id()));
        // A material built from the replaced chain, its Added event read only now.
        let m3 = w.resource_mut::<Assets<StandardMaterial>>().add(StandardMaterial { emissive_texture: Some(old.clone()), ..default() });
        w.write_message(AssetEvent::Added { id: m3.id() });
        w.run_system_once(pump).unwrap();
        assert_eq!(w.resource::<Assets<StandardMaterial>>().get(&m3).unwrap().emissive_texture.as_ref().map(Handle::id), Some(new.id()));
        assert_eq!(w.resource::<TexStream>().img_mats.get(&new.id()).map(Vec::len), Some(2));
        // Removed: unlinked.
        w.write_message(AssetEvent::<StandardMaterial>::Removed { id: m3.id() });
        w.run_system_once(pump).unwrap();
        assert_eq!(w.resource::<TexStream>().img_mats.get(&new.id()).map(Vec::len), Some(1));
    }

    /// The external-material systems initialise in a World (no conflicting queries) and do
    /// nothing without a pass / swaps.
    #[test]
    fn ext_systems_initialise() {
        use bevy::ecs::system::RunSystemOnce;
        let mut w = ext_world();
        w.run_system_once(ext_demand::<StandardMaterial>).unwrap();
        w.run_system_once(ext_retarget::<StandardMaterial>).unwrap();
        assert!(w.resource::<TexStream>().ext_demand.is_empty());
    }

    /// A swap re-points an external material's slot; a material added later holding a replaced
    /// chain (an alias) is re-pointed to the texture's current chain.
    #[test]
    fn ext_retarget_follows_swaps_and_aliases() {
        use bevy::ecs::system::RunSystemOnce;
        let mut w = ext_world();
        let (old, new, reserved) = {
            let mut images = w.resource_mut::<Assets<Image>>();
            (images.add(Image::default()), images.add(Image::default()), images.reserve_handle())
        };
        let m1 = w.resource_mut::<Assets<StandardMaterial>>().add(StandardMaterial { base_color_texture: Some(old.clone()), ..default() });
        w.resource_mut::<TexStream>().frame_swaps.insert(old.id(), new.clone());
        w.run_system_once(ext_retarget::<StandardMaterial>).unwrap();
        assert_eq!(w.resource::<Assets<StandardMaterial>>().get(&m1).unwrap().base_color_texture.as_ref().map(Handle::id), Some(new.id()));
        // Alias: texture 0's current chain is `new`; `reserved` stood for it.
        {
            let mut ts = w.resource_mut::<TexStream>();
            ts.frame_swaps.clear();
            let mut t = tex(ktx(256, 256, TextureFormat::Bc1RgbaUnorm), 0);
            t.handle = Some(new.clone());
            ts.texs.push(Some(t));
            let f = ts.frame.wrapping_add(ALIAS_FRAMES);
            ts.aliases.insert(reserved.id(), (0, f));
        }
        let m2 = w.resource_mut::<Assets<StandardMaterial>>().add(StandardMaterial { normal_map_texture: Some(reserved.clone()), ..default() });
        w.write_message(AssetEvent::Added { id: m2.id() });
        w.run_system_once(ext_retarget::<StandardMaterial>).unwrap();
        assert_eq!(w.resource::<Assets<StandardMaterial>>().get(&m2).unwrap().normal_map_texture.as_ref().map(Handle::id), Some(new.id()));
    }

    /// `request_reserved`: the reserved handle becomes the first chain; a second caller's
    /// reserved handle for the same texture is an alias.
    #[test]
    fn request_reserved_keeps_the_first_and_aliases_the_rest() {
        let mut w = ext_world();
        let (a, b) = {
            let images = w.resource::<Assets<Image>>();
            (images.reserve_handle(), images.reserve_handle())
        };
        let mut ts = w.resource_mut::<TexStream>();
        let i = ts.request_reserved(PathBuf::from("x.ktx2"), true, Some(1024), a.clone());
        let j = ts.request_reserved(PathBuf::from("x.ktx2"), true, Some(1024), b.clone());
        assert_eq!(i, j);
        let t = ts.texs[i.0 as usize].as_ref().unwrap();
        assert_eq!(t.reserved.as_ref().map(Handle::id), Some(a.id()));
        assert!(t.handed_out);
        assert_eq!(ts.aliases.get(&b.id()).map(|x| x.0), Some(i.0));
        assert_eq!(ts.state(i).map(|(h, failed)| (h.is_none(), failed)), Some((true, false)));
    }

    #[test]
    fn pool_cut_falls_on_off_screen_textures_first() {
        // Two 2048 BC1 textures at full res (2.67 MiB each): one on screen, one only behind the
        // camera. A pool that needs ~2 levels gone takes them from the off-screen one alone.
        let k = || ktx(2048, 2048, TextureFormat::Bc1RgbaUnorm);
        let mut texs = vec![Some(tex(k(), 0)), Some(tex(k(), 0))];
        let total: u64 = texs.iter().flatten().map(|t| t.bytes(0)).sum();
        let one = texs[0].as_ref().unwrap().bytes(0);
        let pool = one + one / 8;
        let fitted = fit_pool(&mut texs, &[1.0, 100.0], &[false, true], &[], pool, total);
        assert!(fitted <= pool);
        assert_eq!(texs[0].as_ref().unwrap().target, 0, "the on-screen texture keeps its full chain");
        assert_eq!(texs[1].as_ref().unwrap().target, 2);
        // Past the off-screen texture's allowance the cut is shared again, lowest key first.
        let mut texs = vec![Some(tex(k(), 0)), Some(tex(k(), 0))];
        let fitted = fit_pool(&mut texs, &[1.0, 100.0], &[false, true], &[], one / 2, total);
        assert!(fitted <= one / 2);
        assert!(texs[0].as_ref().unwrap().target >= 1);
        assert!(texs[1].as_ref().unwrap().target >= 2);
        // Nothing off screen: the old level-by-level sweep.
        let mut texs = vec![Some(tex(k(), 0)), Some(tex(k(), 0))];
        fit_pool(&mut texs, &[1.0, 100.0], &[false, false], &[], pool, total);
        assert_eq!(texs[0].as_ref().unwrap().target, 1);
        assert_eq!(texs[1].as_ref().unwrap().target, 1);
    }

    /// rc175: a near texture keeps its chain while the others give up to NEAR_FIRST_LEVELS
    /// levels, even when its key is the lowest; past that the shared sweep resumes.
    #[test]
    fn pool_cut_spares_near_textures_first() {
        let k = || ktx(2048, 2048, TextureFormat::Bc1RgbaUnorm);
        let mut texs = vec![Some(tex(k(), 0)), Some(tex(k(), 0))];
        let total: u64 = texs.iter().flatten().map(|t| t.bytes(0)).sum();
        let one = texs[0].as_ref().unwrap().bytes(0);
        let pool = one + one / 8;
        // Texture 0 is near but has the lower key: without the near rule it would lose a level first.
        fit_pool(&mut texs, &[1.0, 100.0], &[false, false], &[true, false], pool, total);
        assert_eq!(texs[0].as_ref().unwrap().target, 0, "the near texture keeps its full chain");
        assert_eq!(texs[1].as_ref().unwrap().target, 2);
        // A pool too small for the near chain alone: the near texture is cut too.
        let mut texs = vec![Some(tex(k(), 0)), Some(tex(k(), 0))];
        let fitted = fit_pool(&mut texs, &[1.0, 100.0], &[false, false], &[true, false], one / 2, total);
        assert!(fitted <= one / 2);
        assert!(texs[0].as_ref().unwrap().target >= 1);
        assert!(texs[1].as_ref().unwrap().target >= NEAR_FIRST_LEVELS);
    }
}
