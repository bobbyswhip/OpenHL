//! IoStore (.utoc/.ucas) container index.
//!
//! Parses only the `.utoc` table of contents (header, chunk ids, directory
//! index). No `.ucas` data is read and nothing is decompressed.

use anyhow::{Context, Result, bail, ensure};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const MAGIC: &[u8; 16] = b"-==--==--==--==-";
const INVALID: u32 = u32::MAX;

/// `EIoStoreTocVersion` values we care about.
pub mod version {
    pub const DIRECTORY_INDEX: u8 = 2;
    pub const PARTITION_SIZE: u8 = 3;
    pub const PERFECT_HASH: u8 = 4;
    pub const PERFECT_HASH_WITH_OVERFLOW: u8 = 5;
}

/// `EIoContainerFlags` bits.
pub mod flags {
    pub const COMPRESSED: u8 = 1;
    pub const ENCRYPTED: u8 = 2;
    pub const SIGNED: u8 = 4;
    pub const INDEXED: u8 = 8;
}

/// `FIoStoreTocHeader` (144 bytes on disk).
#[derive(Debug, Clone)]
pub struct TocHeader {
    pub version: u8,
    pub header_size: u32,
    pub entry_count: u32,
    pub compressed_block_count: u32,
    pub compressed_block_entry_size: u32,
    pub compression_method_count: u32,
    pub compression_method_len: u32,
    pub compression_block_size: u32,
    pub directory_index_size: u32,
    pub partition_count: u32,
    pub container_id: u64,
    pub encryption_key_guid: [u8; 16],
    pub flags: u8,
    pub perfect_hash_seeds_count: u32,
    pub partition_size: u64,
    pub chunks_without_perfect_hash_count: u32,
}

/// `FIoChunkId`: 8-byte id, 2-byte index, 1 pad, 1 type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ChunkId(pub [u8; 12]);

impl ChunkId {
    pub fn id(&self) -> u64 {
        u64::from_le_bytes(self.0[..8].try_into().unwrap())
    }
    /// Stored in network (big-endian) order (`NETWORK_ORDER16`).
    pub fn index(&self) -> u16 {
        u16::from_be_bytes([self.0[8], self.0[9]])
    }
    pub fn chunk_type(&self) -> u8 {
        self.0[11]
    }
}

/// `FIoStoreTocCompressedBlockEntry` (12 bytes): 40-bit offset, 24-bit compressed
/// size, 24-bit uncompressed size, 8-bit method index (0 = none).
#[derive(Debug, Clone, Copy)]
pub struct CompressedBlock {
    pub offset: u64,
    pub compressed_size: u32,
    pub uncompressed_size: u32,
    pub method: u8,
}

/// `EIoChunkType` (UE4.26/4.27 values).
pub mod chunk_type {
    pub const EXPORT_BUNDLE_DATA: u8 = 2;
    pub const BULK_DATA: u8 = 3;
    pub const OPTIONAL_BULK_DATA: u8 = 4;
    pub const MEMORY_MAPPED_BULK_DATA: u8 = 5;
    pub const LOADER_GLOBAL_META: u8 = 6;
    pub const LOADER_INITIAL_LOAD_META: u8 = 7;
    pub const LOADER_GLOBAL_NAMES: u8 = 8;
    pub const LOADER_GLOBAL_NAME_HASHES: u8 = 9;
    pub const CONTAINER_HEADER: u8 = 10;
}

/// A file from the directory index; `chunk_index` indexes `Toc::chunk_ids`.
#[derive(Debug, Clone)]
pub struct TocFile {
    pub path: String,
    pub chunk_index: u32,
}

/// Parsed `.utoc`.
#[derive(Debug, Clone)]
pub struct Toc {
    pub header: TocHeader,
    pub chunk_ids: Vec<ChunkId>,
    /// `FIoOffsetAndLength` per chunk: (offset, length) in the uncompressed stream.
    pub offsets: Vec<(u64, u64)>,
    pub blocks: Vec<CompressedBlock>,
    /// Method names; block `method` indexes this list minus one (0 = uncompressed).
    pub compression_methods: Vec<String>,
    /// Empty when the container carries no directory index (e.g. `global.utoc`).
    pub mount_point: String,
    pub files: Vec<TocFile>,
}

impl Toc {
    pub fn is_encrypted(&self) -> bool {
        self.header.flags & flags::ENCRYPTED != 0
    }
}

/// Per-extension counts across all indexed containers.
#[derive(Debug, Default, Clone)]
pub struct IoStats {
    pub by_ext: BTreeMap<String, usize>,
    /// Containers that had no directory index.
    pub unindexed_containers: usize,
}

pub struct IoIndex {
    pub containers: usize,
    /// Directory-index files ending in `.uasset` / `.umap`.
    pub packages: usize,
    pub entries: Vec<IoEntry>,
    pub stats: IoStats,
}

pub struct IoEntry {
    /// Mount point + directory-index path, e.g. `../../../Phoenix/Content/...`.
    pub path: String,
    pub container: PathBuf,
    pub chunk_index: u32,
}

struct Cur<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Cur<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.pos.checked_add(n).filter(|&e| e <= self.buf.len());
        let Some(end) = end else {
            bail!("truncated at offset {} (wanted {n} bytes)", self.pos)
        };
        let s = &self.buf[self.pos..end];
        self.pos = end;
        Ok(s)
    }
    fn skip(&mut self, n: u64) -> Result<()> {
        self.take(usize::try_from(n)?).map(|_| ())
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into()?))
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into()?))
    }
    /// `TArray` count prefix, sanity-bounded by remaining bytes.
    fn count(&mut self, elem: usize) -> Result<usize> {
        let n = self.u32()? as i32;
        ensure!(n >= 0, "negative array count {n}");
        let n = n as usize;
        ensure!(n.saturating_mul(elem) <= self.buf.len() - self.pos, "array count {n} exceeds data");
        Ok(n)
    }
    /// `FString`: i32 length incl. NUL; negative = UTF-16.
    fn fstring(&mut self) -> Result<String> {
        let n = self.u32()? as i32;
        let mut s = if n >= 0 {
            String::from_utf8_lossy(self.take(n as usize)?).into_owned()
        } else {
            let raw = self.take(n.unsigned_abs() as usize * 2)?;
            let units: Vec<u16> = raw.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
            String::from_utf16_lossy(&units)
        };
        if s.ends_with('\0') {
            s.pop();
        }
        Ok(s)
    }
    fn u32s<const N: usize>(&mut self) -> Result<Vec<[u32; N]>> {
        let n = self.count(N * 4)?;
        (0..n).map(|_| {
            let mut a = [0; N];
            for v in &mut a {
                *v = self.u32()?;
            }
            Ok(a)
        })
        .collect()
    }
}

fn read_header(c: &mut Cur) -> Result<TocHeader> {
    ensure!(c.take(16)? == MAGIC, "not an IoStore TOC (bad magic)");
    let version = c.u8()?;
    c.skip(3)?;
    let h = TocHeader {
        version,
        header_size: c.u32()?,
        entry_count: c.u32()?,
        compressed_block_count: c.u32()?,
        compressed_block_entry_size: c.u32()?,
        compression_method_count: c.u32()?,
        compression_method_len: c.u32()?,
        compression_block_size: c.u32()?,
        directory_index_size: c.u32()?,
        partition_count: c.u32()?,
        container_id: c.u64()?,
        encryption_key_guid: c.take(16)?.try_into()?,
        flags: { let f = c.u8()?; c.skip(3)?; f },
        perfect_hash_seeds_count: c.u32()?,
        partition_size: c.u64()?,
        chunks_without_perfect_hash_count: c.u32()?,
    };
    ensure!((1..=8).contains(&h.version), "unknown TOC version {}", h.version);
    ensure!(h.header_size >= 104, "bad TOC header size {}", h.header_size);
    Ok(h)
}

/// Parses a `.utoc`: header, chunk ids and (if present) the directory index.
pub fn read_toc(utoc: &Path) -> Result<Toc> {
    let buf = std::fs::read(utoc).with_context(|| format!("reading {}", utoc.display()))?;
    parse_toc(&buf).with_context(|| format!("parsing {}", utoc.display()))
}

fn parse_toc(buf: &[u8]) -> Result<Toc> {
    let mut c = Cur { buf, pos: 0 };
    let h = read_header(&mut c)?;
    c.pos = h.header_size as usize;

    let n = h.entry_count as usize;
    let chunk_ids = c.take(n * 12)?.as_chunks::<12>().0.iter().map(|b| ChunkId(*b)).collect();
    // FIoOffsetAndLength: 5-byte big-endian offset + 5-byte big-endian length.
    let be40 = |b: &[u8]| b.iter().fold(0u64, |a, &x| (a << 8) | x as u64);
    let offsets = c.take(n * 10)?.as_chunks::<10>().0.iter().map(|b| (be40(&b[..5]), be40(&b[5..]))).collect();
    if h.version >= version::PERFECT_HASH {
        c.skip(h.perfect_hash_seeds_count as u64 * 4)?;
    }
    if h.version >= version::PERFECT_HASH_WITH_OVERFLOW {
        c.skip(h.chunks_without_perfect_hash_count as u64 * 4)?;
    }
    ensure!(h.compressed_block_entry_size >= 12, "bad block entry size {}", h.compressed_block_entry_size);
    let mut blocks = Vec::with_capacity(h.compressed_block_count as usize);
    for _ in 0..h.compressed_block_count {
        let e = c.take(h.compressed_block_entry_size as usize)?;
        let lo = u64::from_le_bytes(e[..8].try_into()?);
        let hi = u32::from_le_bytes(e[8..12].try_into()?);
        blocks.push(CompressedBlock {
            offset: lo & ((1 << 40) - 1),
            compressed_size: ((lo >> 40) & 0xFF_FFFF) as u32,
            uncompressed_size: hi & 0xFF_FFFF,
            method: (hi >> 24) as u8,
        });
    }
    let compression_methods = (0..h.compression_method_count)
        .map(|_| {
            let raw = c.take(h.compression_method_len as usize)?;
            let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
            Ok(String::from_utf8_lossy(&raw[..end]).into_owned())
        })
        .collect::<Result<_>>()?;
    if h.flags & flags::SIGNED != 0 {
        let hash = c.u32()? as u64;
        c.skip(hash * 2 + h.compressed_block_count as u64 * 20)?; // toc+block sigs, per-block SHA1
    }

    let (mut mount_point, mut files) = (String::new(), Vec::new());
    if h.directory_index_size > 0 {
        ensure!(
            h.flags & flags::ENCRYPTED == 0,
            "directory index is encrypted (key guid {:02x?}); refusing to decrypt",
            h.encryption_key_guid
        );
        let di = c.take(h.directory_index_size as usize)?;
        (mount_point, files) = parse_dir_index(di).context("directory index")?;
    }
    Ok(Toc { header: h, chunk_ids, offsets, blocks, compression_methods, mount_point, files })
}

/// `FIoDirectoryIndexResource` → (mount point, flattened file list).
fn parse_dir_index(buf: &[u8]) -> Result<(String, Vec<TocFile>)> {
    let mut c = Cur { buf, pos: 0 };
    let mount = c.fstring()?;
    let dirs = c.u32s::<4>()?; // name, first child, next sibling, first file
    let file_entries = c.u32s::<3>()?; // name, next file, user data
    let nstr = c.count(4)?;
    let strings: Vec<String> = (0..nstr).map(|_| c.fstring()).collect::<Result<_>>()?;
    let name = |i: u32| strings.get(i as usize).map(String::as_str).context("bad string index");

    let mut files = Vec::with_capacity(file_entries.len());
    if dirs.is_empty() {
        return Ok((mount, files));
    }
    // Iterative DFS from root (dir 0, unnamed). Budget guards against cycles.
    let mut budget = dirs.len() + file_entries.len() + 1;
    let mut stack = vec![(0u32, String::new())];
    while let Some((d, prefix)) = stack.pop() {
        let [_, mut child, _, mut file] = *dirs.get(d as usize).context("bad dir index")?;
        while file != INVALID {
            budget = budget.checked_sub(1).context("directory index cycle")?;
            let [n, next, data] = *file_entries.get(file as usize).context("bad file index")?;
            files.push(TocFile { path: format!("{mount}{prefix}{}", name(n)?), chunk_index: data });
            file = next;
        }
        while child != INVALID {
            budget = budget.checked_sub(1).context("directory index cycle")?;
            let [n, _, sib, _] = *dirs.get(child as usize).context("bad dir index")?;
            stack.push((child, format!("{prefix}{}/", name(n)?)));
            child = sib;
        }
    }
    Ok((mount, files))
}

pub(crate) fn is_user_mod(p: &Path) -> bool {
    let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase();
    name.ends_with("_p.utoc")
        || p.components().any(|c| {
            let c = c.as_os_str().to_string_lossy().to_ascii_lowercase();
            c == "~mods" || c == "logicmods"
        })
}

/// Indexes every base-game `.utoc` directly in `paks_dir` (mods skipped).
pub fn index_install(paks_dir: &Path) -> Result<IoIndex> {
    let mut utocs: Vec<PathBuf> = std::fs::read_dir(paks_dir)
        .with_context(|| format!("listing {}", paks_dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("utoc")))
        .filter(|p| !is_user_mod(p))
        .collect();
    utocs.sort();

    let mut idx = IoIndex { containers: 0, packages: 0, entries: Vec::new(), stats: IoStats::default() };
    for utoc in utocs {
        let toc = read_toc(&utoc)?;
        idx.containers += 1;
        if toc.header.directory_index_size == 0 {
            idx.stats.unindexed_containers += 1;
        }
        for f in toc.files {
            let ext = f.path.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
            if ext == "uasset" || ext == "umap" {
                idx.packages += 1;
            }
            *idx.stats.by_ext.entry(ext).or_default() += 1;
            idx.entries.push(IoEntry { path: f.path, container: utoc.clone(), chunk_index: f.chunk_index });
        }
    }
    Ok(idx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_bad_magic() {
        assert!(parse_toc(&[0u8; 200]).is_err());
    }

    #[test]
    fn skips_user_mods() {
        let paks = Path::new("x").join("Paks");
        assert!(is_user_mod(&paks.join("zzzFoo_P.utoc")));
        assert!(is_user_mod(&paks.join("~mods").join("a.utoc")));
        assert!(is_user_mod(&paks.join("LogicMods").join("a.utoc")));
        assert!(!is_user_mod(&paks.join("pakchunk0-WindowsNoEditor.utoc")));
    }

    fn describe(toc: &Toc) {
        let h = &toc.header;
        println!(
            "v{} flags={:#x} entries={} blocks={} block_size={} methods={:?} dir_index={}B partitions={} mount={:?} files={}",
            h.version, h.flags, h.entry_count, h.compressed_block_count, h.compression_block_size,
            toc.compression_methods, h.directory_index_size, h.partition_count, toc.mount_point, toc.files.len()
        );
    }

    /// A small IoStore container named by `OPENHL_TEST_UTOC` (skipped when unset).
    #[test]
    #[ignore]
    fn small_container() {
        let Ok(p) = std::env::var("OPENHL_TEST_UTOC") else {
            eprintln!("OPENHL_TEST_UTOC not set; skipping");
            return;
        };
        let toc = read_toc(Path::new(&p)).unwrap();
        describe(&toc);
        assert!(!toc.files.is_empty());
        for f in toc.files.iter().take(5) {
            assert!((f.chunk_index as usize) < toc.chunk_ids.len());
            println!("  {} -> #{}", f.path, f.chunk_index);
        }
    }

    /// Indexes the real install; path overridable via `OPENHL_PAKS_DIR`.
    #[test]
    #[ignore]
    fn real_install() {
        let dir = std::env::var("OPENHL_PAKS_DIR").unwrap_or_else(|_| {
            r"C:\Program Files (x86)\Steam\steamapps\common\Hogwarts Legacy\Phoenix\Content\Paks".into()
        });
        let t = std::time::Instant::now();
        let idx = index_install(Path::new(&dir)).unwrap();
        println!(
            "containers={} packages={} entries={} unindexed={} in {:?}",
            idx.containers, idx.packages, idx.entries.len(), idx.stats.unindexed_containers, t.elapsed()
        );
        println!("by ext: {:?}", idx.stats.by_ext);
        let mut per: BTreeMap<String, usize> = BTreeMap::new();
        for e in &idx.entries {
            *per.entry(e.container.file_name().unwrap().to_string_lossy().into()).or_default() += 1;
        }
        println!("per container: {per:#?}");
        for toc in per.keys().map(|n| read_toc(&Path::new(&dir).join(n)).unwrap()) {
            describe(&toc);
        }
        let is_pkg = |p: &str| p.ends_with(".uasset") || p.ends_with(".umap");
        let unique: std::collections::HashSet<_> =
            idx.entries.iter().filter(|e| is_pkg(&e.path)).map(|e| e.path.as_str()).collect();
        let chunk0 = idx
            .entries
            .iter()
            .filter(|e| is_pkg(&e.path) && e.container.ends_with("pakchunk0-WindowsNoEditor.utoc"))
            .count();
        println!("unique package paths={} chunk0 packages={chunk0}", unique.len());
        let biped = idx.entries.iter().filter(|e| e.path.contains("Biped") && e.path.ends_with(".uasset"));
        let player = idx.entries.iter().filter(|e| e.path.contains("Player") && e.path.ends_with(".uasset"));
        for e in biped.take(8).chain(player.take(7)) {
            println!("  {} [{} #{}]", e.path, e.container.file_name().unwrap().to_string_lossy(), e.chunk_index);
        }
        assert!(idx.packages > 50_000);
    }
}
