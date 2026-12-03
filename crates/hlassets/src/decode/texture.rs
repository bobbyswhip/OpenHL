//! `UTexture2D` (cooked, UE4.27) → format, size, sRGB flag and every mip's bytes
//! (inline, `.ubulk`, or the optional containers for the top mips).
//!
//! Native layout after the tagged properties: UTexture strip flags · UTexture2D
//! strip flags · bCooked · { pixel-format FName · i64 skip offset ·
//! FTexturePlatformData }* · `None`. Reference: CUE4Parse `UTexture`,
//! `UTexture2D`, `FTexturePlatformData`, `FTexture2DMipMap` (Apache-2.0).

use anyhow::{Context, Result, bail, ensure};

use super::bulk;
use crate::provider::Provider;
use crate::reader::Reader;
use crate::zen::Object;

#[derive(Clone, Debug)]
pub struct Mip {
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    /// Empty when the payload is missing (not cooked / not installed).
    pub data: Vec<u8>,
    pub source: &'static str,
}

#[derive(Clone, Debug)]
pub struct Texture {
    pub path: String,
    pub name: String,
    pub class: String,
    /// `EPixelFormat` name, e.g. `PF_DXT1`.
    pub pixel_format: String,
    pub width: u32,
    pub height: u32,
    pub srgb: bool,
    pub compression_settings: String,
    pub lod_group: String,
    pub is_virtual: bool,
    pub is_cube: bool,
    pub slices: u32,
    pub mips: Vec<Mip>,
    /// A virtual texture's cooked `FVirtualTextureBuiltData` (its tiles live in the chunks'
    /// bulk data, not in `mips`): the raw bytes, see [`virtual_mip`].
    pub vt_raw: Vec<u8>,
    /// Where `vt_raw` starts in the export (bulk headers inside it are export-relative).
    pub vt_pos: usize,
}

impl Texture {
    pub fn is_normal_map(&self) -> bool {
        self.compression_settings == "TC_Normalmap"
    }
}

/// Decodes the main texture export of a package.
pub fn decode(p: &Provider, path: &str) -> Result<Texture> {
    let h = p.header_by_path(path)?;
    let idx = h.main_export().context("no exports")?;
    let o = Object::load(p, h, idx)?;
    decode_object(p, &o)
}

/// The `SRGB` flag of a texture package, from its tagged properties only (no mip is read).
pub fn srgb_of(p: &Provider, path: &str) -> Result<bool> {
    let h = p.header_by_path(path)?;
    let idx = h.main_export().context("no exports")?;
    Ok(p.export_properties(&h, idx)?.0.bool("SRGB").unwrap_or(true))
}

pub fn decode_object(p: &Provider, o: &Object) -> Result<Texture> {
    decode_inner(p, o, None, None)
}

/// [`decode_object`] for a cache writer that keeps only the levels up to `max_dim`
/// (`export::texture::export_tail`): a mip larger than that on either side is not read (no
/// install read, no Oodle decompression; a 4K chain's top level is ~3/4 of its bytes). Its payload
/// is that many zero bytes, or empty where [`decode_object`] would find none.
pub fn decode_object_tail(p: &Provider, o: &Object, max_dim: u32) -> Result<Texture> {
    decode_inner(p, o, None, Some(max_dim))
}

/// A mip [`decode_object_tail`] leaves unread.
pub fn skipped_by_tail(width: u32, height: u32, max_dim: u32) -> bool {
    width.max(height) > max_dim
}

/// Where one mip's payload lives in the install (cache v14: textures stream from the install,
/// `export::texture::stream_layout`; read back with [`read_mip`]).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum MipSrc {
    /// `len` bytes at `off` of IoStore chunk `chunk` (hex of the 12-byte key); `chunk_len` = the
    /// chunk's length when located (a different length = a patched install: re-locate).
    Chunk { chunk: String, chunk_len: u64, off: u64, len: u64 },
    /// `len` bytes at `off` of the package's own data (end-of-file bulk data).
    Package { off: u64, len: u64 },
    /// Stored in the export itself (always tiny): the bytes.
    Inline { bytes: Vec<u8> },
    /// No payload (not cooked / optional container missing).
    Empty,
}

/// One mip's size and location ([`locate`]).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MipLoc {
    pub w: u32,
    pub h: u32,
    pub src: MipSrc,
}

/// A texture's format and where every mip lives, without reading any mip payload.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TexLocation {
    pub package: String,
    pub class: String,
    pub pixel_format: String,
    pub srgb: bool,
    pub is_virtual: bool,
    pub is_cube: bool,
    pub slices: u32,
    pub mips: Vec<MipLoc>,
}

/// [`decode`]'s parse, but every mip's payload is located instead of read (cheap: the package
/// header and the export only). Virtual textures come back with no mips (they can't be streamed).
pub fn locate(p: &Provider, path: &str) -> Result<TexLocation> {
    let h = p.header_by_path(path)?;
    let idx = h.main_export().context("no exports")?;
    let o = Object::load(p, h, idx)?;
    let mut locs = vec![];
    let t = decode_inner(p, &o, Some(&mut locs), None)?;
    Ok(TexLocation {
        package: t.path,
        class: t.class,
        pixel_format: t.pixel_format,
        srgb: t.srgb,
        is_virtual: t.is_virtual,
        is_cube: t.is_cube,
        slices: t.slices,
        mips: if t.is_virtual { vec![] } else { locs },
    })
}

/// One located mip's bytes. A chunk whose length changed since it was located is an error (the
/// install was patched: locate again).
pub fn read_mip(p: &Provider, package: &str, m: &MipLoc) -> Result<Vec<u8>> {
    match &m.src {
        MipSrc::Inline { bytes } => Ok(bytes.clone()),
        MipSrc::Empty => Ok(vec![]),
        MipSrc::Chunk { chunk, chunk_len, off, len } => {
            let raw = (0..12).map(|i| chunk.get(i * 2..i * 2 + 2).and_then(|b| u8::from_str_radix(b, 16).ok())).collect::<Option<Vec<u8>>>().context("bad chunk key")?;
            let key: crate::provider::ChunkKey = raw.try_into().map_err(|_| anyhow::anyhow!("bad chunk key"))?;
            let now = p.chunk_len(&key)?;
            ensure!(now == *chunk_len, "chunk length changed ({chunk_len} -> {now}): the install was patched");
            let data = p.read_chunk_range(&key, *off, *len)?;
            ensure!(data.len() as u64 == *len, "mip short: {} of {len} bytes", data.len());
            Ok(data)
        }
        MipSrc::Package { off, len } => {
            let h = p.header_by_path(package)?;
            let data = p.package_range(&h, *off, *len)?;
            ensure!(data.len() as u64 == *len, "mip short: {} of {len} bytes", data.len());
            Ok(data)
        }
    }
}

fn decode_inner(p: &Provider, o: &Object, mut locs: Option<&mut Vec<MipLoc>>, tail: Option<u32>) -> Result<Texture> {
    let h = &o.header;
    let class = p.class_name(h, o.index);
    let bytes = &o.bytes[..];
    let props = &o.props;
    let srgb = props.bool("SRGB").unwrap_or(true);
    let enum_tail = |n: &str, d: &str| props.name(n).map(|s| s.rsplit("::").next().unwrap_or(s).to_owned()).unwrap_or_else(|| d.to_owned());
    let compression_settings = enum_tail("CompressionSettings", "TC_Default");
    let lod_group = enum_tail("LODGroup", "TEXTUREGROUP_World");
    let mut t = Texture {
        path: h.path.clone(),
        name: o.name().to_owned(),
        class: class.clone(),
        pixel_format: "PF_Unknown".into(),
        width: 0,
        height: 0,
        srgb,
        compression_settings,
        lod_group,
        is_virtual: false,
        is_cube: false,
        slices: 1,
        mips: vec![],
        vt_raw: vec![],
        vt_pos: 0,
    };
    let mut r = Reader::at(bytes, o.native_pos);
    let (g, _c) = (r.u8()?, r.u8()?); // UTexture
    ensure!(g & 1 != 0, "texture has editor data (not a cooked texture)");
    // `CurveLinearColorAtlas` (the foliage season swatch atlas, export::foliage) is a `UTexture2D`
    // subclass with the same native cooked layout; its curve references are tagged properties,
    // already skipped before `native_pos`.
    if class != "Texture2D"
        && class != "LightMapTexture2D"
        && class != "ShadowMapTexture2D"
        && class != "TextureCube"
        && class != "VirtualTexture2D"
        && class != "CurveLinearColorAtlas"
        // UE4.27 `UVolumeTexture::Serialize`: the same strips · bCooked · cooked platform data;
        // `FTexturePlatformData` packs the depth as the slice count and each mip carries SizeZ
        // (`Mip::depth`), its payload the slices back to back.
        && class != "VolumeTexture"
    {
        bail!("unsupported texture class {class}");
    }
    let _strip2 = (r.u8()?, r.u8()?); // UTexture2D / UTextureCube
    let cooked = r.bool32()?;
    ensure!(cooked, "texture is not cooked");
    let serial = o.export().cooked_serial_offset;
    let mut first = true;
    loop {
        let fmt = crate::props::read_fname(&mut r, &h.names)?;
        if fmt == "None" {
            break;
        }
        let skip_abs = r.i64()?;
        let skip_local = usize::try_from(skip_abs as i128 - serial as i128).unwrap_or(usize::MAX);
        if first {
            first = false;
            read_platform_data(p, o, &mut r, &mut t, locs.as_deref_mut(), tail).with_context(|| format!("platform data {fmt}"))?;
            if !t.is_virtual {
                ensure!(r.pos == skip_local, "platform data size mismatch (at {}, skip to {skip_local})", r.pos);
            } else {
                t.vt_pos = r.pos;
                t.vt_raw = bytes.get(r.pos..skip_local.min(bytes.len())).unwrap_or_default().to_vec();
            }
        }
        r.seek(skip_local.min(bytes.len()))?;
        if t.pixel_format == "PF_Unknown" {
            t.pixel_format = fmt;
        }
    }
    Ok(t)
}

fn read_platform_data(p: &Provider, o: &Object, r: &mut Reader, t: &mut Texture, mut locs: Option<&mut Vec<MipLoc>>, tail: Option<u32>) -> Result<()> {
    let h = &o.header;
    let _sx = r.i32()?;
    let _sy = r.i32()?;
    let packed = r.u32()?;
    t.pixel_format = r.fstring()?;
    t.is_cube = packed & (1 << 31) != 0;
    t.slices = packed & ((1 << 30) - 1);
    if packed & (1 << 30) != 0 {
        r.skip(8)?; // FOptTexturePlatformData
    }
    let _first_mip = r.i32()?;
    let n = r.count(20)?;
    for _ in 0..n {
        let _cooked = r.bool32()?;
        let b = bulk::read_header(r, h)?;
        let width = r.i32()? as u32;
        let height = r.i32()? as u32;
        let depth = r.i32()? as u32;
        // A missing payload (e.g. an optional container not installed) leaves the mip empty.
        // Locating (cache v14) records where it is instead of reading it.
        let data = match locs.as_deref_mut() {
            Some(l) => {
                l.push(MipLoc { w: width, h: height, src: bulk::locate_payload(p, h, &b, &o.bytes).unwrap_or(MipSrc::Empty) });
                vec![]
            }
            // Same outcome as reading it, without the read: empty where there is no payload.
            None if tail.is_some_and(|m| skipped_by_tail(width, height, m)) => match bulk::locate_payload(p, h, &b, &o.bytes) {
                Ok(MipSrc::Empty) | Err(_) => vec![],
                Ok(_) => vec![0; usize::try_from(b.size_on_disk)?],
            },
            None => bulk::read_payload(p, h, &b, &o.bytes).unwrap_or_default(),
        };
        t.mips.push(Mip { width, height, depth, data, source: b.where_() });
    }
    t.is_virtual = r.bool32()?;
    if let Some(m) = t.mips.first() {
        t.width = m.width;
        t.height = m.height;
    }
    Ok(())
}

/// Block geometry of a pass-through pixel format: (block w, block h, bytes per block).
pub fn block_of(pixel_format: &str) -> Option<(u32, u32, u32)> {
    Some(match pixel_format {
        "PF_DXT1" | "PF_BC4" => (4, 4, 8),
        "PF_DXT3" | "PF_DXT5" | "PF_BC5" | "PF_BC6H" | "PF_BC7" => (4, 4, 16),
        "PF_B8G8R8A8" | "PF_R8G8B8A8" => (1, 1, 4),
        "PF_G8" | "PF_R8" | "PF_L8" => (1, 1, 1),
        "PF_FloatRGBA" => (1, 1, 8),
        _ => return None,
    })
}

pub fn level_size(pixel_format: &str, w: u32, h: u32) -> Option<usize> {
    let (bw, bh, bytes) = block_of(pixel_format)?;
    Some((w.div_ceil(bw).max(1) * h.div_ceil(bh).max(1) * bytes) as usize)
}

#[cfg(test)]
mod tests {
    /// HL's ground-fog noise (`MM_VolFog_3D`): a cooked `VolumeTexture` decodes with its depth and
    /// whole-slice payloads. Needs a local install: `cargo test -p hlassets -- --ignored
    /// texture::tests::volume_texture_decodes --nocapture`.
    #[test]
    #[ignore]
    fn volume_texture_decodes() {
        use crate::{locate, provider::Provider};
        let install = locate::find_install().expect("no OpenHL install found");
        let p = Provider::for_install(&install).expect("provider");
        // Also Disillusionment's caustic volume (`VFX_MF_SkinFX_Disillusionment`).
        for path in ["/Game/VFX/Textures/Volume/VFX_T_WorleyNoiseVolume01_VT", "/Game/VFX/Textures/Volume/VFX_T_CausticNoiseVolume01_VT"] {
            let t = super::decode(&p, path).expect("decode");
            assert_eq!(t.class, "VolumeTexture");
            let m = t.mips.first().expect("mip 0");
            eprintln!("{path}: {} {}x{}x{} slices {} {} mips, mip0 {} B from {}", t.pixel_format, m.width, m.height, m.depth, t.slices, t.mips.len(), m.data.len(), m.source);
            assert!(m.depth > 1, "depth {}", m.depth);
            let slice = super::level_size(&t.pixel_format, m.width, m.height).expect("known format");
            assert_eq!(m.data.len(), slice * m.depth as usize);
        }
    }
}

/// A virtual texture (`VirtualTexture2D` / `virtual=true`: UE4.27 `FVirtualTextureBuiltData`)
/// reassembled into ordinary BCn mips: the first level no larger than `max_dim` down to the
/// tile size, tile borders cropped. Single-layer textures with `RawGPU` / `ZippedGPU` tiles (the
/// UI's VTs, e.g. HL's 8K overland minimap art); anything else is an error.
///
/// Cooked layout after `bIsVirtual` (HL, read off `UI_T_MiniMap_Overland_8192_D`): NumLayers ·
/// WidthInBlocks · HeightInBlocks · (u32, 1) · TileSize · TileBorderSize · NumMips · Width ·
/// Height (u32 each) · TileIndexPerChunk · TileIndexPerMip · TileOffsetInChunk (u32 arrays) ·
/// per layer its pixel-format FString · chunk count · per chunk { SizeInBytes u32 ·
/// CodecPayloadSize u32 · per layer { codec u8 · codec payload offset u32 } · bulk data }.
/// A mip's tiles are `TileIndexPerMip[mip] + morton(x, y)`; a tile's bytes run from its
/// `TileOffsetInChunk` to the next tile's (or the chunk's end).
pub fn decode_virtual(p: &Provider, path: &str, max_dim: u32) -> Result<Texture> {
    let h = p.header_by_path(path)?;
    let idx = h.main_export().context("no exports")?;
    let o = Object::load(p, h, idx)?;
    let mut t = decode_object(p, &o)?;
    ensure!(t.is_virtual, "{path} is not a virtual texture");
    let mut r = Reader::at(&o.bytes[..], t.vt_pos);
    let layers = r.u32()?;
    ensure!(layers == 1, "{layers} VT layers (only single-layer VTs are supported)");
    let (_wb, _hb, _unk) = (r.u32()?, r.u32()?, r.u32()?);
    let (tile, border, num_mips, width, height) = (r.u32()?, r.u32()?, r.u32()?, r.u32()?, r.u32()?);
    ensure!(tile >= 4 && tile % 4 == 0 && border % 4 == 0 && width > 0 && height > 0 && num_mips > 0 && num_mips < 20, "implausible VT header (tile {tile}, border {border}, {num_mips} mips, {width}x{height})");
    let arr = |r: &mut Reader| -> Result<Vec<u32>> {
        let n = r.count(4)?;
        (0..n).map(|_| r.u32()).collect()
    };
    let per_chunk = arr(&mut r)?;
    let per_mip = arr(&mut r)?;
    let offsets = arr(&mut r)?;
    let format = r.fstring()?;
    let (bw, bh, bb) = block_of(&format).with_context(|| format!("VT layer format {format}"))?;
    ensure!(bw == 4 && bh == 4, "VT layer format {format}");
    let n_chunks = r.count(9)?;
    let mut chunks = Vec::with_capacity(n_chunks);
    for _ in 0..n_chunks {
        let size = r.u32()? as usize;
        let payload = r.u32()? as usize;
        let codec = r.u8()?;
        let _codec_off = r.u32()?;
        let b = bulk::read_header(&mut r, &o.header)?;
        chunks.push((size, payload, codec, b));
    }
    ensure!(per_chunk.len() == chunks.len() + 1, "VT chunk table mismatch ({} entries, {} chunks)", per_chunk.len(), chunks.len());
    // The first level that fits, then down to one tile.
    let first = (0..num_mips).find(|&m| (width >> m).max(1).max((height >> m).max(1)) <= max_dim).context("no VT level fits")?;
    let mut loaded: std::collections::HashMap<usize, Vec<u8>> = Default::default();
    let mut mips = vec![];
    let padded = (tile + 2 * border) / 4;
    let tb = (tile / 4) as usize;
    let skip = (border / 4) as usize;
    for m in first..num_mips {
        let (w, hgt) = ((width >> m).max(1), (height >> m).max(1));
        if w < tile || hgt < tile || m as usize + 1 >= per_mip.len() {
            break;
        }
        let (tx, ty) = (w.div_ceil(tile), hgt.div_ceil(tile));
        let (mbw, mbh) = ((w / 4) as usize, (hgt / 4) as usize);
        let mut data = vec![0u8; mbw * mbh * bb as usize];
        for y in 0..ty {
            for x in 0..tx {
                let ti = per_mip[m as usize] as usize + morton2(x, y) as usize;
                let Some(c) = (0..chunks.len()).find(|&c| (per_chunk[c] as usize..per_chunk[c + 1] as usize).contains(&ti)) else { continue };
                let (size, payload, codec, b) = &chunks[c];
                if !loaded.contains_key(&c) {
                    loaded.insert(c, bulk::read_payload(p, &o.header, b, &o.bytes).with_context(|| format!("VT chunk {c}"))?);
                }
                let bytes = &loaded[&c];
                let start = payload + *offsets.get(ti).context("VT tile offset")? as usize;
                let end = payload + if ti + 1 < per_chunk[c + 1] as usize { offsets[ti + 1] as usize } else { size - payload };
                let raw = bytes.get(start..end.min(bytes.len())).context("VT tile out of its chunk")?;
                if raw.is_empty() {
                    continue;
                }
                let tile_bytes = match codec {
                    4 => raw.to_vec(),
                    5 => {
                        use std::io::Read;
                        let mut v = Vec::with_capacity((padded * padded * bb) as usize);
                        flate2::read::ZlibDecoder::new(raw).read_to_end(&mut v).context("VT tile zlib")?;
                        v
                    }
                    c => bail!("VT codec {c} not supported (RawGPU 4 / ZippedGPU 5)"),
                };
                let row = padded as usize * bb as usize;
                ensure!(tile_bytes.len() >= row * padded as usize, "VT tile too short ({} bytes)", tile_bytes.len());
                for by in 0..tb {
                    let (dy, sy) = (y as usize * tb + by, by + skip);
                    if dy >= mbh {
                        break;
                    }
                    let cols = tb.min(mbw.saturating_sub(x as usize * tb));
                    let src = &tile_bytes[sy * row + skip * bb as usize..][..cols * bb as usize];
                    let d0 = (dy * mbw + x as usize * tb) * bb as usize;
                    data[d0..d0 + cols * bb as usize].copy_from_slice(src);
                }
            }
        }
        mips.push(Mip { width: w, height: hgt, depth: 1, data, source: "virtual" });
    }
    ensure!(!mips.is_empty(), "no VT level assembled");
    t.pixel_format = format;
    t.width = mips[0].width;
    t.height = mips[0].height;
    t.mips = mips;
    t.is_virtual = false;
    t.vt_raw = vec![];
    Ok(t)
}

/// UE's `FMath::MortonCode2(x) | MortonCode2(y) << 1`.
fn morton2(x: u32, y: u32) -> u32 {
    let spread = |mut v: u32| {
        v &= 0x0000_ffff;
        v = (v | (v << 8)) & 0x00ff_00ff;
        v = (v | (v << 4)) & 0x0f0f_0f0f;
        v = (v | (v << 2)) & 0x3333_3333;
        (v | (v << 1)) & 0x5555_5555
    };
    spread(x) | (spread(y) << 1)
}

#[cfg(test)]
mod vt_tests {
    #[test]
    fn morton_interleaves_x_even_y_odd() {
        assert_eq!(super::morton2(0, 0), 0);
        assert_eq!(super::morton2(1, 0), 1);
        assert_eq!(super::morton2(0, 1), 2);
        assert_eq!(super::morton2(3, 3), 15);
        assert_eq!(super::morton2(63, 63), 4095);
    }
}
