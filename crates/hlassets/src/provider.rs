//! One read-only package namespace over the install's IoStore containers
//! (`.utoc`/`.ucas`) and legacy `.pak` files.
//!
//! - Containers are the top-level `*.utoc` in the Paks dir; mods (`~mods`,
//!   `LogicMods`, `*_P`) are skipped exactly as [`crate::iostore`] and
//!   [`crate::pak`] do.
//! - Chunks are addressed by `FIoChunkId` (package id + index + type). Reads are
//!   positional (`seek_read`/`read_at`, no shared cursor), so a [`Provider`] is
//!   `Sync` and can be shared by any number of decode threads.
//! - `.ucas` compression blocks are decompressed with Oodle (via
//!   [`crate::oodle`]), zlib, or copied; recently used small blocks are kept in a
//!   size-capped cache (headers and property data are re-read often, bulk mips
//!   are not cached).
//!
//! Format reference: CUE4Parse `IoStoreReader` / `FIoStoreTocResource`
//! (Apache-2.0), reimplemented; see THIRD_PARTY.md.

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{Context, Result, bail, ensure};

use crate::iostore::{self, ChunkId, CompressedBlock, chunk_type};

/// Cache budget for decompressed blocks (headers, property data, small chunks).
const BLOCK_CACHE_BYTES: usize = 96 << 20;
/// Reads touching more blocks than this bypass the cache (bulk mip / vertex data).
const CACHE_MAX_BLOCKS_PER_READ: usize = 8;

/// `FIoChunkId` key without the (always zero) padding byte.
pub type ChunkKey = [u8; 12];

pub fn chunk_key(id: u64, index: u16, ty: u8) -> ChunkKey {
    let mut k = [0u8; 12];
    k[..8].copy_from_slice(&id.to_le_bytes());
    k[8..10].copy_from_slice(&index.to_be_bytes());
    k[11] = ty;
    k
}

/// RC63 diagnostic (`OPENHL_ASSET_READS=1`): prints each install file the first time its data is read
/// (a container's `.ucas` block, a legacy `.pak`'s index or entry), to find what a server needs.
pub fn note_read(path: &Path, what: &str) {
    static ON: OnceLock<bool> = OnceLock::new();
    static SEEN: Mutex<Option<std::collections::HashSet<(PathBuf, String)>>> = Mutex::new(None);
    if !*ON.get_or_init(|| std::env::var("OPENHL_ASSET_READS").is_ok_and(|v| v == "1")) {
        return;
    }
    let mut seen = SEEN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if seen.get_or_insert_with(Default::default).insert((path.to_path_buf(), what.to_owned())) {
        eprintln!("asset-reads: first {what} read from {}", path.display());
    }
}

/// One `.ucas` partition. RC63: opened on its first read (a server box can leave out containers it never
/// reads); `OPENHL_LAZY_UCAS=0`: every partition is opened with the provider, as before (a missing one fails then).
struct Partition {
    path: PathBuf,
    file: OnceLock<std::result::Result<File, String>>,
}

impl Partition {
    fn new(path: PathBuf) -> Result<Self> {
        let p = Partition { path, file: OnceLock::new() };
        if !lazy_ucas() {
            let f = File::open(&p.path).with_context(|| format!("opening {}", p.path.display()))?;
            let _ = p.file.set(Ok(f));
        }
        Ok(p)
    }

    fn file(&self) -> Result<&File> {
        self.file
            .get_or_init(|| File::open(&self.path).map_err(|e| format!("opening {}: {e}", self.path.display())))
            .as_ref()
            .map_err(|e| anyhow::anyhow!("{e}"))
    }
}

fn lazy_ucas() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("OPENHL_LAZY_UCAS").map_or(true, |v| v != "0"))
}

struct Container {
    utoc: PathBuf,
    partitions: Vec<Partition>,
    partition_size: u64,
    block_size: u64,
    blocks: Vec<CompressedBlock>,
    methods: Vec<Method>,
    offsets: Vec<(u64, u64)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Method {
    None,
    Oodle,
    Zlib,
    Unknown,
}

#[derive(Clone, Copy, Debug)]
struct Loc {
    container: u16,
    entry: u32,
}

/// Where a package or file lives.
#[derive(Clone, Debug)]
pub enum FileSource {
    /// IoStore package (chunk type ExportBundleData).
    Package(u64),
    /// Legacy pak entry: (pak index, entry name as stored).
    Pak(usize, String),
}

struct LegacyIndex {
    paks: Vec<PathBuf>,
    /// Lowercased mounted path (`../../../Phoenix/Content/...`) → (pak, stored name).
    files: HashMap<String, (usize, String)>,
}

/// Global script objects + global name map (`global.utoc`).
pub struct GlobalData {
    pub names: Vec<String>,
    /// FPackageObjectIndex (script import) → entry.
    pub script_objects: HashMap<u64, ScriptObject>,
}

#[derive(Clone, Debug)]
pub struct ScriptObject {
    pub name: String,
    pub outer: u64,
    pub cdo_class: u64,
}

pub struct Provider {
    pub paks_dir: PathBuf,
    containers: Vec<Container>,
    chunks: HashMap<ChunkKey, Loc>,
    /// Lowercased game path (`/game/foo/bar`, no extension) → package id.
    by_path: HashMap<String, u64>,
    /// Package id → game path (original case) + whether it is a map.
    paths: HashMap<u64, (String, bool)>,
    pub global: GlobalData,
    cache: Mutex<BlockCache>,
    legacy: OnceLock<Result<LegacyIndex, String>>,
    /// Parsed package headers + global import index (see [`crate::zen`]).
    pub(crate) zen: crate::zen::ZenCache,
    /// Stats for diagnostics.
    pub stats: ProviderStats,
}

/// Result of [`Provider::oodle_crosscheck`].
#[derive(Default, Debug, Clone)]
pub struct OodleCrosscheck {
    pub containers: usize,
    pub blocks: usize,
    pub mismatches: usize,
    pub bytes_in: u64,
    pub bytes_out: u64,
    /// Summed per-block decode time (CPU seconds across threads).
    pub pure_secs: f64,
    pub dll_secs: f64,
    /// SHA256 over the per-block SHA256s of the decoded bytes, in block order.
    pub digest: String,
    pub first_mismatches: Vec<String>,
}

#[derive(Default, Debug, Clone)]
pub struct ProviderStats {
    pub containers: usize,
    pub chunks: usize,
    pub packages: usize,
    pub open_ms: f32,
}

impl Provider {
    /// Opens every base-game container in `paks_dir` (mods skipped). Loads Oodle
    /// when a container needs it.
    pub fn open(paks_dir: &Path) -> Result<Provider> {
        let t0 = std::time::Instant::now();
        let mut utocs: Vec<PathBuf> = std::fs::read_dir(paks_dir)
            .with_context(|| format!("listing {}", paks_dir.display()))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("utoc")))
            .filter(|p| !iostore::is_user_mod(p))
            .collect();
        utocs.sort();
        ensure!(!utocs.is_empty(), "no .utoc containers in {}", paks_dir.display());

        let mut containers = vec![];
        let mut chunks: HashMap<ChunkKey, Loc> = HashMap::new();
        let mut by_path = HashMap::new();
        let mut paths = HashMap::new();
        let mut need_oodle = false;
        for utoc in utocs {
            let toc = iostore::read_toc(&utoc)?;
            ensure!(!toc.is_encrypted(), "{} is encrypted; refusing", utoc.display());
            let ci = u16::try_from(containers.len())?;
            let methods: Vec<Method> = std::iter::once(Method::None)
                .chain(toc.compression_methods.iter().map(|m| match m.to_ascii_lowercase().as_str() {
                    "oodle" => Method::Oodle,
                    "zlib" => Method::Zlib,
                    "none" | "" => Method::None,
                    _ => Method::Unknown,
                }))
                .collect();
            need_oodle |= methods.contains(&Method::Oodle);
            for (i, id) in toc.chunk_ids.iter().enumerate() {
                let mut k = id.0;
                k[10] = 0;
                chunks.entry(k).or_insert(Loc { container: ci, entry: i as u32 });
            }
            for f in &toc.files {
                let Some(id) = toc.chunk_ids.get(f.chunk_index as usize) else { continue };
                let lower = f.path.to_ascii_lowercase();
                let is_map = lower.ends_with(".umap");
                if id.chunk_type() != chunk_type::EXPORT_BUNDLE_DATA || !(is_map || lower.ends_with(".uasset")) {
                    continue;
                }
                if let Some(gp) = game_path_of_file(&f.path) {
                    by_path.entry(gp.to_ascii_lowercase()).or_insert(id.id());
                    paths.entry(id.id()).or_insert((gp, is_map));
                }
            }
            let stem = utoc.with_extension("");
            let parts = toc.header.partition_count.max(1);
            let mut partitions = vec![];
            for p in 0..parts {
                let ucas = if p == 0 {
                    stem.with_extension("ucas")
                } else {
                    PathBuf::from(format!("{}_s{p}.ucas", stem.display()))
                };
                partitions.push(Partition::new(ucas)?);
            }
            let partition_size = if toc.header.version < iostore::version::PARTITION_SIZE || toc.header.partition_size == 0 {
                u64::MAX
            } else {
                toc.header.partition_size
            };
            containers.push(Container {
                utoc,
                partitions,
                partition_size,
                block_size: toc.header.compression_block_size.max(1) as u64,
                blocks: toc.blocks,
                methods,
                offsets: toc.offsets,
            });
        }
        if need_oodle {
            crate::oodle::load().context("Oodle is required to read the containers")?;
        }
        let mut p = Provider {
            paks_dir: paks_dir.to_path_buf(),
            stats: ProviderStats { containers: containers.len(), chunks: chunks.len(), packages: paths.len(), open_ms: 0.0 },
            containers,
            chunks,
            by_path,
            paths,
            global: GlobalData { names: vec![], script_objects: HashMap::new() },
            cache: Mutex::new(BlockCache::default()),
            legacy: OnceLock::new(),
            zen: Default::default(),
        };
        p.global = p.load_global().context("reading global.utoc (script objects / global names)")?;
        p.stats.open_ms = t0.elapsed().as_secs_f32() * 1000.0;
        Ok(p)
    }

    /// Opens the provider for a located install.
    pub fn for_install(install: &crate::locate::Install) -> Result<Provider> {
        Provider::open(&install.paks_dir)
    }

    fn load_global(&self) -> Result<GlobalData> {
        let hashes = self.chunk_len(&chunk_key(0, 0, chunk_type::LOADER_GLOBAL_NAME_HASHES)).context("no global name hashes")?;
        let count = (hashes / 8).saturating_sub(1) as usize;
        let names_buf = self.read_chunk(&chunk_key(0, 0, chunk_type::LOADER_GLOBAL_NAMES))?;
        let names = crate::zen::load_name_batch(&names_buf, 0, count)?;
        let meta = self.read_chunk(&chunk_key(0, 0, chunk_type::LOADER_INITIAL_LOAD_META))?;
        let mut r = crate::reader::Reader::new(&meta);
        let n = r.count(32)?;
        let mut script_objects = HashMap::with_capacity(n);
        for _ in 0..n {
            let name = r.u32()?;
            let _extra = r.u32()?;
            let global = r.u64()?;
            let outer = r.u64()?;
            let cdo_class = r.u64()?;
            let idx = (name & 0x3FFF_FFFF) as usize;
            let nm = names.get(idx).cloned().unwrap_or_else(|| format!("name#{idx}"));
            script_objects.insert(global, ScriptObject { name: nm, outer, cdo_class });
        }
        Ok(GlobalData { names, script_objects })
    }

    // ------------------------------------------------------------------ namespace

    /// Package id for a game path (`/Game/Foo/Bar`, `/Game/Foo/Bar.Bar`, or
    /// `Phoenix/Content/Foo/Bar.uasset`); case-insensitive.
    pub fn package_id(&self, path: &str) -> Option<u64> {
        self.by_path.get(&normalize_game_path(path).to_ascii_lowercase()).copied()
    }

    /// Game path (`/Game/...`, original case) of a package id.
    pub fn package_path(&self, id: u64) -> Option<&str> {
        self.paths.get(&id).map(|(p, _)| p.as_str())
    }

    pub fn is_map(&self, id: u64) -> bool {
        self.paths.get(&id).is_some_and(|(_, m)| *m)
    }

    pub fn has_package(&self, id: u64) -> bool {
        self.chunks.contains_key(&chunk_key(id, 0, chunk_type::EXPORT_BUNDLE_DATA))
    }

    /// Every IoStore package: (id, game path, is map).
    pub fn packages(&self) -> impl Iterator<Item = (u64, &str, bool)> {
        self.paths.iter().map(|(id, (p, m))| (*id, p.as_str(), *m))
    }

    /// Resolves a path to an IoStore package or a legacy pak file.
    pub fn find(&self, path: &str) -> Option<FileSource> {
        if let Some(id) = self.package_id(path) {
            return Some(FileSource::Package(id));
        }
        let legacy = self.legacy().ok()?;
        let mounted = mounted_path(path).to_ascii_lowercase();
        legacy.files.get(&mounted).map(|(i, n)| FileSource::Pak(*i, n.clone()))
    }

    // ------------------------------------------------------------------ chunks

    pub fn has_chunk(&self, key: &ChunkKey) -> bool {
        self.chunks.contains_key(key)
    }

    pub fn chunk_len(&self, key: &ChunkKey) -> Result<u64> {
        let loc = self.loc(key)?;
        Ok(self.containers[loc.container as usize].offsets[loc.entry as usize].1)
    }

    fn loc(&self, key: &ChunkKey) -> Result<Loc> {
        self.chunks.get(key).copied().with_context(|| {
            let id = ChunkId(*key);
            format!("chunk {:016x}/{}/type {} not found", id.id(), id.index(), id.chunk_type())
        })
    }

    /// Whole chunk.
    pub fn read_chunk(&self, key: &ChunkKey) -> Result<Vec<u8>> {
        let len = self.chunk_len(key)?;
        self.read_chunk_range(key, 0, len)
    }

    /// `len` bytes of a chunk from `offset` (clamped to the chunk's end).
    pub fn read_chunk_range(&self, key: &ChunkKey, offset: u64, len: u64) -> Result<Vec<u8>> {
        let loc = self.loc(key)?;
        let c = &self.containers[loc.container as usize];
        let (base, clen) = c.offsets[loc.entry as usize];
        ensure!(offset <= clen, "range start {offset} past chunk end {clen}");
        let len = len.min(clen - offset);
        self.read_stream(loc.container, base + offset, len)
    }

    /// Reads `len` bytes at `offset` of a container's uncompressed stream.
    fn read_stream(&self, ci: u16, offset: u64, len: u64) -> Result<Vec<u8>> {
        let c = &self.containers[ci as usize];
        let mut out = vec![0u8; usize::try_from(len)?];
        if len == 0 {
            return Ok(out);
        }
        let first = offset / c.block_size;
        let last = (offset + len - 1) / c.block_size;
        let nblocks = (last - first + 1) as usize;
        let use_cache = nblocks <= CACHE_MAX_BLOCKS_PER_READ;
        let fill = |bi: u64, dst: &mut [u8]| -> Result<()> {
            let block_start = bi * c.block_size;
            let from = offset.max(block_start);
            let to = (offset + len).min(block_start + c.block_size);
            let data = if use_cache { self.block_cached(ci, bi as u32)? } else { Arc::new(self.decode_block(ci, bi as u32)?) };
            let s = (from - block_start) as usize;
            let e = (to - block_start) as usize;
            ensure!(e <= data.len(), "block {bi} of {} is short ({} < {e})", c.utoc.display(), data.len());
            dst.copy_from_slice(&data[s..e]);
            Ok(())
        };
        // Split the output into per-block slices.
        let mut slices: Vec<(u64, &mut [u8])> = Vec::with_capacity(nblocks);
        let mut rest: &mut [u8] = &mut out;
        for bi in first..=last {
            let block_start = bi * c.block_size;
            let from = offset.max(block_start);
            let to = (offset + len).min(block_start + c.block_size);
            let (a, b) = rest.split_at_mut((to - from) as usize);
            slices.push((bi, a));
            rest = b;
        }
        if nblocks >= 4 {
            use rayon::prelude::*;
            slices.into_par_iter().try_for_each(|(bi, dst)| fill(bi, dst))?;
        } else {
            for (bi, dst) in slices {
                fill(bi, dst)?;
            }
        }
        Ok(out)
    }

    fn block_cached(&self, ci: u16, bi: u32) -> Result<Arc<Vec<u8>>> {
        if let Some(b) = self.cache.lock().unwrap().get((ci, bi)) {
            return Ok(b);
        }
        let b = Arc::new(self.decode_block(ci, bi)?);
        self.cache.lock().unwrap().put((ci, bi), b.clone());
        Ok(b)
    }

    fn decode_block(&self, ci: u16, bi: u32) -> Result<Vec<u8>> {
        let c = &self.containers[ci as usize];
        let b = *c.blocks.get(bi as usize).with_context(|| format!("block {bi} out of range in {}", c.utoc.display()))?;
        let part = (b.offset / c.partition_size) as usize;
        let poff = b.offset % c.partition_size;
        let file = c.partitions.get(part).with_context(|| format!("partition {part} missing for {}", c.utoc.display()))?.file()?;
        note_read(&if part == 0 { c.utoc.with_extension("ucas") } else { PathBuf::from(format!("{}_s{part}.ucas", c.utoc.with_extension("").display())) }, "data");
        let mut raw = vec![0u8; b.compressed_size as usize];
        read_at(file, poff, &mut raw).with_context(|| format!("reading block {bi} of {}", c.utoc.display()))?;
        let method = *c.methods.get(b.method as usize).unwrap_or(&Method::Unknown);
        match method {
            Method::None => Ok(raw),
            Method::Oodle => {
                let o = oodle_loader::oodle().map_err(|e| anyhow::anyhow!("{e}"))?;
                let mut out = vec![0u8; b.uncompressed_size as usize];
                let n = o.decompress(&raw, &mut out);
                ensure!(n as usize == out.len(), "Oodle block {bi} of {}: got {n} of {} bytes", c.utoc.display(), out.len());
                Ok(out)
            }
            Method::Zlib => {
                let mut out = Vec::with_capacity(b.uncompressed_size as usize);
                flate2::read::ZlibDecoder::new(&raw[..]).read_to_end(&mut out)?;
                ensure!(out.len() == b.uncompressed_size as usize, "zlib block {bi}: size mismatch");
                Ok(out)
            }
            Method::Unknown => bail!("unknown compression method #{} in {}", b.method, c.utoc.display()),
        }
    }

    /// Decodes a sample of the install's Oodle blocks with the built-in pure-Rust decoder and
    /// with `dll` (an Oodle core DLL), and compares them byte for byte (docs/design/
    /// portability.md). `every`: take every Nth Oodle block of each container (1 = all), at
    /// most `limit` in total. Blocks are processed in parallel; timings are summed CPU time.
    pub fn oodle_crosscheck(&self, dll: &oodle_loader::OodleDll, every: usize, limit: usize) -> Result<OodleCrosscheck> {
        use rayon::prelude::*;
        use sha2::{Digest, Sha256};
        let every = every.max(1);
        let mut jobs: Vec<(u16, u32)> = vec![];
        'outer: for (ci, c) in self.containers.iter().enumerate() {
            let mut n = 0usize;
            for (bi, b) in c.blocks.iter().enumerate() {
                if c.methods.get(b.method as usize) != Some(&Method::Oodle) {
                    continue;
                }
                if n.is_multiple_of(every) {
                    if jobs.len() >= limit {
                        break 'outer;
                    }
                    jobs.push((ci as u16, bi as u32));
                }
                n += 1;
            }
        }
        struct One {
            ok: bool,
            bytes_in: u64,
            bytes_out: u64,
            pure_ns: u128,
            dll_ns: u128,
            digest: [u8; 32],
            what: String,
        }
        let results: Vec<One> = jobs
            .par_iter()
            .map(|&(ci, bi)| -> Result<One> {
                let c = &self.containers[ci as usize];
                let b = c.blocks[bi as usize];
                let part = (b.offset / c.partition_size) as usize;
                let file = c.partitions.get(part).context("partition missing")?.file()?;
                let mut raw = vec![0u8; b.compressed_size as usize];
                read_at(file, b.offset % c.partition_size, &mut raw)?;
                let mut a = vec![0u8; b.uncompressed_size as usize];
                let mut d = vec![0u8; b.uncompressed_size as usize];
                let t = std::time::Instant::now();
                let na = oodle_loader::decompress_pure(&raw, &mut a);
                let pure_ns = t.elapsed().as_nanos();
                let t = std::time::Instant::now();
                let nd = dll.decompress(&raw, &mut d);
                let dll_ns = t.elapsed().as_nanos();
                let ok = na as usize == a.len() && nd as usize == d.len() && a == d;
                // Dev aid: `OPENHL_OODLE_DUMP=<dir>` keeps each failing block (input + DLL output).
                if !ok && let Some(dir) = std::env::var_os("OPENHL_OODLE_DUMP") {
                    let dir = PathBuf::from(dir);
                    let stem = format!("{}_{bi}", c.utoc.file_stem().unwrap_or_default().to_string_lossy());
                    let _ = std::fs::create_dir_all(&dir);
                    let _ = std::fs::write(dir.join(format!("{stem}.in")), &raw);
                    let _ = std::fs::write(dir.join(format!("{stem}.out")), &d);
                }
                Ok(One {
                    ok,
                    bytes_in: raw.len() as u64,
                    bytes_out: a.len() as u64,
                    pure_ns,
                    dll_ns,
                    digest: Sha256::digest(&a).into(),
                    what: format!("{} block {bi} (pure {na}, dll {nd}, want {})", c.utoc.display(), a.len()),
                })
            })
            .collect::<Result<_>>()?;
        // Order-independent of scheduling: results are in job order.
        let mut all = Sha256::new();
        let mut r = OodleCrosscheck { containers: self.containers.len(), ..Default::default() };
        for o in &results {
            r.blocks += 1;
            r.bytes_in += o.bytes_in;
            r.bytes_out += o.bytes_out;
            r.pure_secs += o.pure_ns as f64 * 1e-9;
            r.dll_secs += o.dll_ns as f64 * 1e-9;
            all.update(o.digest);
            if !o.ok {
                r.mismatches += 1;
                if r.first_mismatches.len() < 10 {
                    r.first_mismatches.push(o.what.clone());
                }
            }
        }
        r.digest = all.finalize().iter().map(|b| format!("{b:02x}")).collect();
        Ok(r)
    }

    // ------------------------------------------------------------------ legacy paks

    fn legacy(&self) -> Result<&LegacyIndex> {
        self.legacy
            .get_or_init(|| {
                let build = || -> Result<LegacyIndex> {
                    let paks = crate::pak::retail_paks(&self.paks_dir)?;
                    let mut files = HashMap::new();
                    for (i, p) in paks.iter().enumerate() {
                        note_read(p, "index");
                        let mut r = std::io::BufReader::new(File::open(p)?);
                        let pak = repak::PakBuilder::new().reader(&mut r).with_context(|| format!("pak index {}", p.display()))?;
                        let mount = pak.mount_point().to_owned();
                        for f in pak.files() {
                            files.entry(format!("{mount}{f}").to_ascii_lowercase()).or_insert((i, f));
                        }
                    }
                    Ok(LegacyIndex { paks, files })
                };
                build().map_err(|e| format!("{e:#}"))
            })
            .as_ref()
            .map_err(|e| anyhow::anyhow!("legacy pak index: {e}"))
    }

    /// Reads a legacy pak file by path (`Phoenix/Content/...` or mounted `../../../...`).
    pub fn read_pak_file(&self, path: &str) -> Result<Vec<u8>> {
        let legacy = self.legacy()?;
        let key = mounted_path(path).to_ascii_lowercase();
        let (i, name) = legacy.files.get(&key).with_context(|| format!("{path} not in any retail pak"))?;
        let p = &legacy.paks[*i];
        note_read(p, "data");
        let mut r = std::io::BufReader::new(File::open(p)?);
        let pak = repak::PakBuilder::new().reader(&mut r)?;
        pak.get(name, &mut r).with_context(|| format!("extracting {name} from {}", p.display()))
    }

    /// Streams a legacy pak file's (decompressed) bytes into `out` — for files too large to
    /// hold (the shader archives, `crate::shaderlib`); `out` may abort the read with an error.
    pub fn read_pak_file_to(&self, path: &str, out: &mut dyn std::io::Write) -> Result<()> {
        let legacy = self.legacy()?;
        let key = mounted_path(path).to_ascii_lowercase();
        let (i, name) = legacy.files.get(&key).with_context(|| format!("{path} not in any retail pak"))?;
        let p = &legacy.paks[*i];
        note_read(p, "data");
        let mut r = std::io::BufReader::new(File::open(p)?);
        let pak = repak::PakBuilder::new().reader(&mut r)?;
        pak.read_file(name, &mut r, &mut &mut *out).with_context(|| format!("streaming {name} from {}", p.display()))
    }

    /// Number of legacy pak files indexed (builds the index on first use).
    pub fn legacy_file_count(&self) -> Result<usize> {
        Ok(self.legacy()?.files.len())
    }

    /// Legacy pak paths (mounted, lowercased) matching a predicate.
    pub fn legacy_files(&self) -> Result<impl Iterator<Item = &str>> {
        Ok(self.legacy()?.files.keys().map(String::as_str))
    }
}

/// Positional read that fills `buf` completely.
fn read_at(file: &File, mut offset: u64, mut buf: &mut [u8]) -> std::io::Result<()> {
    while !buf.is_empty() {
        #[cfg(windows)]
        let n = std::os::windows::fs::FileExt::seek_read(file, buf, offset)?;
        #[cfg(unix)]
        let n = std::os::unix::fs::FileExt::read_at(file, buf, offset)?;
        if n == 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "short read"));
        }
        offset += n as u64;
        buf = &mut buf[n..];
    }
    Ok(())
}

/// `../../../Phoenix/Content/X/Y.uasset` → `/Game/X/Y`; engine and plugin content likewise.
pub fn game_path_of_file(file: &str) -> Option<String> {
    let mut p = file.replace('\\', "/");
    while let Some(s) = p.strip_prefix("../") {
        p = s.to_owned();
    }
    let p = p.trim_start_matches('/');
    let stem = match p.rfind('.') {
        Some(d) if d > p.rfind('/').unwrap_or(0) => &p[..d],
        _ => p,
    };
    let lower = stem.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("phoenix/content/") {
        return Some(format!("/Game/{}", &stem[stem.len() - rest.len()..]));
    }
    if let Some(rest) = lower.strip_prefix("engine/content/") {
        return Some(format!("/Engine/{}", &stem[stem.len() - rest.len()..]));
    }
    // .../Plugins/<...>/<Plugin>/Content/<rest> → /<Plugin>/<rest>
    if let Some(ci) = lower.find("/content/")
        && lower[..ci].contains("plugins/")
    {
        let plugin = &stem[..ci];
        let plugin = plugin.rsplit('/').next()?;
        return Some(format!("/{plugin}/{}", &stem[ci + "/content/".len()..]));
    }
    Some(format!("/{stem}"))
}

/// Accepts `/Game/A/B`, `/Game/A/B.B`, `Phoenix/Content/A/B.uasset`, `../../../Phoenix/...`.
pub fn normalize_game_path(path: &str) -> String {
    let p = path.replace('\\', "/");
    let p = p.trim();
    if p.starts_with("../") || p.to_ascii_lowercase().starts_with("phoenix/") || p.to_ascii_lowercase().starts_with("engine/") {
        return game_path_of_file(p).unwrap_or_else(|| p.to_owned());
    }
    // Strip an object suffix in the last segment ("/Game/A/B.B", "/Game/A/B.B:Sub").
    let last = p.rfind('/').map_or(0, |i| i + 1);
    let tail = &p[last..];
    match tail.find('.') {
        Some(d) => format!("{}{}", &p[..last], &tail[..d]),
        None => p.to_owned(),
    }
}

/// `/Game/X` or `Phoenix/Content/X.ext` → `../../../Phoenix/Content/X.ext` (legacy pak key; keeps the extension given).
fn mounted_path(path: &str) -> String {
    let p = path.replace('\\', "/");
    if p.starts_with("../") {
        return p;
    }
    let p = p.trim_start_matches('/');
    if let Some(rest) = p.strip_prefix("Game/") {
        return format!("../../../Phoenix/Content/{rest}");
    }
    format!("../../../{p}")
}

// ------------------------------------------------------------------ block cache

/// (container index, block index) → (decompressed block, last-use tick).
type BlockMap = HashMap<(u16, u32), (Arc<Vec<u8>>, u64)>;

#[derive(Default)]
struct BlockCache {
    map: BlockMap,
    bytes: usize,
    tick: u64,
}

impl BlockCache {
    fn get(&mut self, k: (u16, u32)) -> Option<Arc<Vec<u8>>> {
        self.tick += 1;
        let t = self.tick;
        self.map.get_mut(&k).map(|(b, used)| {
            *used = t;
            b.clone()
        })
    }
    fn put(&mut self, k: (u16, u32), b: Arc<Vec<u8>>) {
        self.tick += 1;
        self.bytes += b.len();
        if let Some((old, _)) = self.map.insert(k, (b, self.tick)) {
            self.bytes -= old.len();
        }
        if self.bytes > BLOCK_CACHE_BYTES {
            // Evict the oldest quarter in one pass (amortised O(1) per put).
            let mut ages: Vec<(u64, (u16, u32))> = self.map.iter().map(|(k, (_, t))| (*t, *k)).collect();
            ages.sort_unstable();
            for (_, k) in ages.iter().take(ages.len() / 4 + 1) {
                if let Some((b, _)) = self.map.remove(k) {
                    self.bytes -= b.len();
                }
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// RC63: a `.ucas` partition is opened on its first read, so a missing one only fails a read from it
    /// (`OPENHL_LAZY_UCAS=0`: at open, as before).
    #[test]
    fn a_missing_partition_fails_only_when_read() {
        let missing = std::env::temp_dir().join("openhl-rc63-no-such-container.ucas");
        let p = Partition::new(missing.clone());
        if !lazy_ucas() {
            assert!(p.is_err());
            return;
        }
        let p = p.expect("lazy: opening the provider doesn't touch the file");
        let e = p.file().unwrap_err().to_string();
        assert!(e.contains("openhl-rc63-no-such-container.ucas"), "{e}");
        let here = Partition::new(std::env::current_exe().unwrap()).unwrap();
        assert!(here.file().is_ok() && here.file().is_ok(), "opened once, then reused");
    }

    #[test]
    fn game_paths() {
        assert_eq!(game_path_of_file("../../../Phoenix/Content/A/B.uasset").unwrap(), "/Game/A/B");
        assert_eq!(game_path_of_file("../../../Engine/Content/BasicShapes/Cube.uasset").unwrap(), "/Engine/BasicShapes/Cube");
        assert_eq!(
            game_path_of_file("../../../Phoenix/Plugins/Foo/Bar/Content/X/Y.umap").unwrap(),
            "/Bar/X/Y"
        );
        assert_eq!(normalize_game_path("/Game/A/B.B"), "/Game/A/B");
        assert_eq!(normalize_game_path("Phoenix/Content/A/B.uasset"), "/Game/A/B");
        assert_eq!(normalize_game_path("/Game/A.x/B"), "/Game/A.x/B");
        assert_eq!(mounted_path("/Game/A/B.bnk"), "../../../Phoenix/Content/A/B.bnk");
    }

    #[test]
    fn chunk_keys() {
        let k = chunk_key(0x0102030405060708, 1, 3);
        let id = ChunkId(k);
        assert_eq!(id.id(), 0x0102030405060708);
        assert_eq!(id.index(), 1);
        assert_eq!(id.chunk_type(), 3);
    }

    /// Opens the real install (`OPENHL_PAKS_DIR` or the Steam default).
    pub(crate) fn real() -> Provider {
        let dir = std::env::var("OPENHL_PAKS_DIR")
            .unwrap_or_else(|_| r"C:\Program Files (x86)\Steam\steamapps\common\Hogwarts Legacy\Phoenix\Content\Paks".into());
        Provider::open(Path::new(&dir)).unwrap()
    }

    #[test]
    #[ignore]
    fn real_provider() {
        let p = real();
        println!("{:?}", p.stats);
        println!("global names {} script objects {}", p.global.names.len(), p.global.script_objects.len());
        let id = p.package_id("/Engine/BasicShapes/Cube").expect("cube");
        let hdr = p.read_chunk_range(&chunk_key(id, 0, chunk_type::EXPORT_BUNDLE_DATA), 0, 64).unwrap();
        assert_eq!(hdr.len(), 64);
        assert!(p.global.script_objects.values().any(|s| s.name == "StaticMesh"));
    }
}
