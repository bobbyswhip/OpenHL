//! UE4.27 shader code libraries (`ShaderArchive-<Lib>-PCD3D_SM5.ushaderbytecode`, legacy pak
//! files) — read to run HL's GPU Niagara emitters (docs/design/spell-vfx.md): a cooked GPU
//! script carries only its shader map's resource hash; the compiled compute shader (DXBC) lives
//! here.
//!
//! Layout: `u32 version (2)` · `FSerializedShaderArchive` { ShaderMapHashes: [FSHAHash],
//! ShaderHashes: [FSHAHash], ShaderMapEntries: [{u32 ShaderIndicesOffset, u32 NumShaders,
//! u32 FirstPreloadIndex, u32 NumPreloadEntries}], ShaderEntries: [{u64 Offset, u32 Size,
//! u32 UncompressedSize, u8 Frequency}], PreloadEntries: [{i64, i64}], ShaderIndices: [u32] } ·
//! shader code (entry offsets are relative to the end of the header).
//!
//! The archives are hundreds of MB, so they are **streamed** through repak's `read_file`: one
//! pass reads the header, a second keeps only the wanted shaders' byte ranges.
//!
//! Format reference: UE4.27 `ShaderCodeArchive.h/.cpp` (reimplemented).

use std::collections::HashMap;
use std::io::Write;

use anyhow::{Context, Result, bail, ensure};

use crate::provider::Provider;
use crate::reader::Reader;

pub const SF_COMPUTE: u8 = 5;

#[derive(Clone, Debug)]
pub struct ShaderEntry {
    pub offset: u64,
    pub size: u32,
    pub uncompressed: u32,
    pub frequency: u8,
}

#[derive(Debug, Default)]
pub struct Archive {
    pub file: String,
    pub map_hashes: Vec<[u8; 20]>,
    pub map_index: HashMap<[u8; 20], usize>,
    /// (shader indices offset, count)
    pub maps: Vec<(u32, u32)>,
    pub shaders: Vec<ShaderEntry>,
    pub shader_hashes: Vec<[u8; 20]>,
    pub indices: Vec<u32>,
    /// Byte offset of the code region in the file.
    pub code_start: u64,
}

impl Archive {
    /// Shaders of one shader map: (shader index, entry).
    pub fn map_shaders(&self, map: usize) -> Vec<(usize, &ShaderEntry)> {
        let Some(&(off, n)) = self.maps.get(map) else { return vec![] };
        (off..off + n).filter_map(|k| self.indices.get(k as usize)).filter_map(|&i| self.shaders.get(i as usize).map(|e| (i as usize, e))).collect()
    }
}

/// Aborts a streaming read early (repak propagates the writer's error).
#[derive(Debug)]
struct Enough;
impl std::fmt::Display for Enough {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("enough")
    }
}
impl std::error::Error for Enough {}

/// Collects the first `limit` bytes, then aborts.
struct Head {
    buf: Vec<u8>,
    limit: usize,
}
impl Write for Head {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        let room = self.limit.saturating_sub(self.buf.len());
        self.buf.extend_from_slice(&b[..b.len().min(room)]);
        if self.buf.len() >= self.limit {
            return Err(std::io::Error::other(Enough));
        }
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Keeps only bytes inside sorted, non-overlapping `ranges`, aborting after the last.
struct Ranges {
    ranges: Vec<(u64, u64)>,
    out: Vec<Vec<u8>>,
    pos: u64,
    next: usize,
}
impl Write for Ranges {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        let (start, end) = (self.pos, self.pos + b.len() as u64);
        let mut k = self.next;
        while k < self.ranges.len() && self.ranges[k].0 < end {
            let (rs, re) = self.ranges[k];
            let (s, e) = (rs.max(start), re.min(end));
            if s < e {
                self.out[k].extend_from_slice(&b[(s - start) as usize..(e - start) as usize]);
            }
            if re <= end {
                k += 1;
                self.next = k;
            } else {
                break;
            }
        }
        self.pos = end;
        if self.next >= self.ranges.len() {
            return Err(std::io::Error::other(Enough));
        }
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn hashes(r: &mut Reader) -> Result<Vec<[u8; 20]>> {
    let n = r.count(20)?;
    (0..n).map(|_| r.arr::<20>()).collect()
}

fn parse_header(file: &str, b: &[u8]) -> Result<Archive> {
    let mut r = Reader::new(b);
    let version = r.u32()?;
    ensure!(version == 2, "{file}: unsupported shader archive version {version}");
    let map_hashes = hashes(&mut r)?;
    let shader_hashes = hashes(&mut r)?;
    let n = r.count(16)?;
    let mut maps = Vec::with_capacity(n);
    for _ in 0..n {
        let off = r.u32()?;
        let num = r.u32()?;
        r.skip(8)?;
        maps.push((off, num));
    }
    let n = r.count(17)?;
    let mut shaders = Vec::with_capacity(n);
    for _ in 0..n {
        shaders.push(ShaderEntry { offset: r.u64()?, size: r.u32()?, uncompressed: r.u32()?, frequency: r.u8()? });
    }
    let n = r.count(16)?;
    r.skip(n * 16)?;
    let n = r.count(4)?;
    let indices = (0..n).map(|_| r.u32()).collect::<Result<Vec<_>>>()?;
    let map_index = map_hashes.iter().enumerate().map(|(i, h)| (*h, i)).collect();
    Ok(Archive { file: file.to_owned(), map_hashes, map_index, maps, shaders, shader_hashes, indices, code_start: r.pos as u64 })
}

/// Streams `file` (a legacy pak path) into `sink` until it aborts.
fn stream(p: &Provider, file: &str, sink: &mut dyn Write) -> Result<()> {
    match p.read_pak_file_to(file, sink) {
        Ok(()) => Ok(()),
        Err(e) if format!("{e:#}").contains("enough") => Ok(()),
        Err(e) => Err(e),
    }
}

/// The game's shader archives (legacy pak paths), largest library first.
pub fn archive_files(p: &Provider) -> Result<Vec<String>> {
    let mut v: Vec<String> = p.legacy_files()?.filter(|f| f.ends_with(".ushaderbytecode") && f.contains("shaderarchive-phoenix")).map(str::to_owned).collect();
    v.sort();
    Ok(v)
}

/// Reads an archive's header (streams only its first few MB).
pub fn open_archive(p: &Provider, file: &str) -> Result<Archive> {
    let mut limit = 16 << 20;
    loop {
        let mut head = Head { buf: Vec::with_capacity(limit), limit };
        stream(p, file, &mut head)?;
        match parse_header(file, &head.buf) {
            Ok(a) => return Ok(a),
            Err(e) if head.buf.len() >= limit && limit < (256 << 20) => {
                let _ = e;
                limit *= 4;
            }
            Err(e) => return Err(e),
        }
    }
}

/// Reads the given shaders' raw (possibly compressed) bytes from `archive`, in one pass.
pub fn read_shaders(p: &Provider, archive: &Archive, wanted: &[usize]) -> Result<HashMap<usize, Vec<u8>>> {
    let mut items: Vec<(u64, u64, usize)> = wanted
        .iter()
        .filter_map(|&i| archive.shaders.get(i).map(|e| (archive.code_start + e.offset, archive.code_start + e.offset + e.size as u64, i)))
        .collect();
    items.sort();
    items.dedup();
    if items.is_empty() {
        return Ok(HashMap::new());
    }
    let mut sink = Ranges { ranges: items.iter().map(|x| (x.0, x.1)).collect(), out: vec![vec![]; items.len()], pos: 0, next: 0 };
    stream(p, &archive.file, &mut sink)?;
    let mut out = HashMap::new();
    for (k, (_, _, i)) in items.iter().enumerate() {
        let raw = std::mem::take(&mut sink.out[k]);
        let e = &archive.shaders[*i];
        ensure!(raw.len() == e.size as usize, "shader {i}: got {} of {} bytes", raw.len(), e.size);
        out.insert(*i, decompress(&raw, e.uncompressed as usize).with_context(|| format!("shader {i}"))?);
    }
    Ok(out)
}

/// LZ4 block format (UE4.27's default `ShaderCompressionFormat`): sequences of
/// token · literal length ext · literals · u16 offset · match length ext.
pub fn lz4_block(src: &[u8], out_len: usize) -> Result<Vec<u8>> {
    let mut out: Vec<u8> = Vec::with_capacity(out_len);
    let mut i = 0usize;
    let ext = |i: &mut usize, mut n: usize| -> Result<usize> {
        loop {
            let b = *src.get(*i).context("lz4: truncated length")?;
            *i += 1;
            n += b as usize;
            if b != 255 {
                return Ok(n);
            }
        }
    };
    while i < src.len() {
        let token = src[i];
        i += 1;
        let mut lit = (token >> 4) as usize;
        if lit == 15 {
            lit = ext(&mut i, lit)?;
        }
        let lits = src.get(i..i + lit).context("lz4: truncated literals")?;
        out.extend_from_slice(lits);
        i += lit;
        if i >= src.len() {
            break; // the last sequence has no match
        }
        let off = u16::from_le_bytes([src[i], *src.get(i + 1).context("lz4: truncated offset")?]) as usize;
        i += 2;
        ensure!(off > 0 && off <= out.len(), "lz4: bad offset {off} at {}", out.len());
        let mut len = (token & 15) as usize;
        if len == 15 {
            len = ext(&mut i, len)?;
        }
        len += 4;
        let start = out.len() - off;
        for k in 0..len {
            let b = out[start + k];
            out.push(b);
        }
    }
    ensure!(out.len() == out_len, "lz4: produced {} of {out_len} bytes", out.len());
    Ok(out)
}

/// Shader code is stored raw, LZ4 (UE4.27's default) or Oodle-compressed.
pub fn decompress(raw: &[u8], uncompressed: usize) -> Result<Vec<u8>> {
    if raw.len() == uncompressed {
        return Ok(raw.to_vec());
    }
    if let Ok(v) = lz4_block(raw, uncompressed) {
        return Ok(v);
    }
    let mut out = vec![0u8; uncompressed];
    let o = oodle_loader::oodle().map_err(|e| anyhow::anyhow!("{e}"))?;
    let n = o.decompress(raw, &mut out) as usize;
    if n != uncompressed {
        bail!("oodle produced {n} of {uncompressed} bytes");
    }
    Ok(out)
}

/// The DXBC container inside D3D11 shader code (after UE's resource table, before its
/// optional data).
pub fn dxbc(code: &[u8]) -> Option<&[u8]> {
    let start = code.windows(4).position(|w| w == b"DXBC")?;
    let size = u32::from_le_bytes(code.get(start + 24..start + 28)?.try_into().ok()?) as usize;
    code.get(start..start + size)
}

/// Finds which shader map a cooked object's native bytes reference: scans every 20-byte
/// window for a hash present in `archive`.
pub fn find_map(archive: &Archive, native: &[u8]) -> Option<usize> {
    if native.len() < 20 {
        return None;
    }
    (0..=native.len() - 20).find_map(|o| {
        let h: [u8; 20] = native[o..o + 20].try_into().ok()?;
        archive.map_index.get(&h).copied()
    })
}
