//! `FByteBulkData` (UE4.27, IoStore): header parsing and payload lookup.
//!
//! Payload location by flag (CUE4Parse `TBulkData.GetBulkArchive`):
//! inline (`ForceInlinePayload`, or no location flag) · `OptionalPayload` →
//! the package's `OptionalBulkData` chunk · `PayloadInSeperateFile` (+
//! `MemoryMappedPayload`) → `BulkData` / `MemoryMappedBulkData` chunk ·
//! `PayloadAtEndOfFile` → the package chunk itself after the exports.

use anyhow::{Result, bail};

use crate::iostore::chunk_type;
use crate::provider::{Provider, chunk_key};
use crate::reader::Reader;
use crate::zen::PackageHeader;

pub mod flags {
    pub const PAYLOAD_AT_END_OF_FILE: u32 = 1 << 0;
    pub const SERIALIZE_COMPRESSED_ZLIB: u32 = 1 << 1;
    pub const UNUSED: u32 = 1 << 5;
    pub const FORCE_INLINE_PAYLOAD: u32 = 1 << 6;
    pub const PAYLOAD_IN_SEPERATE_FILE: u32 = 1 << 8;
    pub const OPTIONAL_PAYLOAD: u32 = 1 << 11;
    pub const MEMORY_MAPPED_PAYLOAD: u32 = 1 << 12;
    pub const SIZE_64BIT: u32 = 1 << 13;
    pub const DUPLICATE_NON_OPTIONAL_PAYLOAD: u32 = 1 << 14;
    pub const BAD_DATA_VERSION: u32 = 1 << 15;
    pub const NO_OFFSET_FIX_UP: u32 = 1 << 16;
    pub const LAZY_LOADABLE: u32 = 1 << 18;
}

#[derive(Clone, Copy, Debug)]
pub struct BulkHeader {
    pub flags: u32,
    pub element_count: u64,
    pub size_on_disk: u64,
    /// Offset in the payload's chunk (fixed up like CUE4Parse).
    pub offset: u64,
    /// Position of inline data in the export bytes (when inline).
    pub inline_pos: usize,
}

impl BulkHeader {
    /// Payload follows the header in the export itself.
    pub fn is_inline(&self) -> bool {
        let f = self.flags;
        f & flags::FORCE_INLINE_PAYLOAD != 0
            || f & (flags::PAYLOAD_AT_END_OF_FILE | flags::OPTIONAL_PAYLOAD | flags::PAYLOAD_IN_SEPERATE_FILE) == 0
    }
    pub fn is_empty(&self) -> bool {
        self.size_on_disk == 0 || self.flags & flags::UNUSED != 0
    }
    pub fn where_(&self) -> &'static str {
        let f = self.flags;
        if self.is_empty() {
            "empty"
        } else if f & flags::FORCE_INLINE_PAYLOAD != 0 {
            "inline"
        } else if f & flags::OPTIONAL_PAYLOAD != 0 {
            "optional"
        } else if f & flags::PAYLOAD_IN_SEPERATE_FILE != 0 && f & flags::MEMORY_MAPPED_PAYLOAD != 0 {
            "mmap_bulk"
        } else if f & flags::PAYLOAD_IN_SEPERATE_FILE != 0 {
            "bulk"
        } else if f & flags::PAYLOAD_AT_END_OF_FILE != 0 {
            "end_of_file"
        } else {
            "inline"
        }
    }
}

/// Reads an `FByteBulkData` header and skips inline payload bytes.
pub fn read_header(r: &mut Reader, h: &PackageHeader) -> Result<BulkHeader> {
    let f = r.u32()?;
    let (count, size) = if f & flags::SIZE_64BIT != 0 { (r.i64()? as u64, r.i64()? as u64) } else { (r.i32()? as u32 as u64, r.u32()? as u64) };
    let mut offset = r.i64()? as u64;
    if f & flags::NO_OFFSET_FIX_UP == 0 {
        offset = offset.wrapping_add(h.bulk_data_start);
    }
    if f & flags::BAD_DATA_VERSION != 0 {
        r.skip(2)?;
    }
    if f & flags::DUPLICATE_NON_OPTIONAL_PAYLOAD != 0 {
        r.skip(4)?;
        r.skip(if f & flags::SIZE_64BIT != 0 { 8 } else { 4 })?;
        r.skip(8)?;
    }
    let mut b = BulkHeader { flags: f & !flags::BAD_DATA_VERSION, element_count: count, size_on_disk: size, offset, inline_pos: r.pos };
    if !b.is_empty() && b.is_inline() {
        r.skip(usize::try_from(size)?)?;
    }
    if b.is_empty() {
        b.size_on_disk = 0;
    }
    Ok(b)
}

/// The payload bytes of a bulk header read from `export_bytes` of package `h`.
pub fn read_payload(p: &Provider, h: &PackageHeader, b: &BulkHeader, export_bytes: &[u8]) -> Result<Vec<u8>> {
    if b.is_empty() {
        return Ok(vec![]);
    }
    if b.flags & flags::SERIALIZE_COMPRESSED_ZLIB != 0 {
        bail!("zlib-compressed bulk data is not supported");
    }
    let f = b.flags;
    let from_chunk = |ty: u8| -> Result<Vec<u8>> {
        let key = chunk_key(h.id, 0, ty);
        let len = p.chunk_len(&key)?;
        let off = if len == b.size_on_disk { 0 } else { b.offset };
        let data = p.read_chunk_range(&key, off, b.size_on_disk)?;
        if data.len() as u64 != b.size_on_disk {
            bail!("bulk payload short: {} of {} bytes at {off} (chunk len {len})", data.len(), b.size_on_disk);
        }
        Ok(data)
    };
    if f & flags::FORCE_INLINE_PAYLOAD != 0 || b.is_inline() {
        let s = b.inline_pos;
        let e = s + b.size_on_disk as usize;
        return export_bytes.get(s..e).map(<[u8]>::to_vec).ok_or_else(|| anyhow::anyhow!("inline bulk data out of range"));
    }
    if f & flags::OPTIONAL_PAYLOAD != 0 {
        return from_chunk(chunk_type::OPTIONAL_BULK_DATA);
    }
    if f & flags::PAYLOAD_IN_SEPERATE_FILE != 0 && f & flags::MEMORY_MAPPED_PAYLOAD != 0 {
        return from_chunk(chunk_type::MEMORY_MAPPED_BULK_DATA);
    }
    if f & flags::PAYLOAD_IN_SEPERATE_FILE != 0 {
        return from_chunk(chunk_type::BULK_DATA);
    }
    if f & flags::PAYLOAD_AT_END_OF_FILE != 0 {
        let data = p.package_range(h, b.offset, b.size_on_disk)?;
        if data.len() as u64 != b.size_on_disk {
            bail!("end-of-file bulk payload short");
        }
        return Ok(data);
    }
    bail!("unhandled bulk data flags {f:#x}")
}

/// Where [`read_payload`] would read the payload from, without reading it (cache v14: textures
/// stream from the install). Same resolution rules, including the whole-chunk offset fix-up.
pub fn locate_payload(p: &Provider, h: &PackageHeader, b: &BulkHeader, export_bytes: &[u8]) -> Result<crate::decode::texture::MipSrc> {
    use crate::decode::texture::MipSrc;
    if b.is_empty() {
        return Ok(MipSrc::Empty);
    }
    if b.flags & flags::SERIALIZE_COMPRESSED_ZLIB != 0 {
        bail!("zlib-compressed bulk data is not supported");
    }
    let f = b.flags;
    let in_chunk = |ty: u8| -> Result<MipSrc> {
        let key = chunk_key(h.id, 0, ty);
        let len = p.chunk_len(&key)?;
        let off = if len == b.size_on_disk { 0 } else { b.offset };
        anyhow::ensure!(off + b.size_on_disk <= len, "bulk payload past its chunk ({off} + {} > {len})", b.size_on_disk);
        Ok(MipSrc::Chunk { chunk: key.iter().map(|x| format!("{x:02x}")).collect(), chunk_len: len, off, len: b.size_on_disk })
    };
    if f & flags::FORCE_INLINE_PAYLOAD != 0 || b.is_inline() {
        let s = b.inline_pos;
        let e = s + b.size_on_disk as usize;
        return export_bytes.get(s..e).map(|x| MipSrc::Inline { bytes: x.to_vec() }).ok_or_else(|| anyhow::anyhow!("inline bulk data out of range"));
    }
    if f & flags::OPTIONAL_PAYLOAD != 0 {
        return in_chunk(chunk_type::OPTIONAL_BULK_DATA);
    }
    if f & flags::PAYLOAD_IN_SEPERATE_FILE != 0 && f & flags::MEMORY_MAPPED_PAYLOAD != 0 {
        return in_chunk(chunk_type::MEMORY_MAPPED_BULK_DATA);
    }
    if f & flags::PAYLOAD_IN_SEPERATE_FILE != 0 {
        return in_chunk(chunk_type::BULK_DATA);
    }
    if f & flags::PAYLOAD_AT_END_OF_FILE != 0 {
        return Ok(MipSrc::Package { off: b.offset, len: b.size_on_disk });
    }
    bail!("unhandled bulk data flags {f:#x}")
}
