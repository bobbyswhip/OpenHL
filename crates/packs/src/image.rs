// SPDX-License-Identifier: AGPL-3.0-or-later
//! `image`: PNG only (§1.2). Our own chunk walk runs first (signature, CRCs, order, IHDR limits,
//! APNG, unknown critical chunks, trailing bytes); the `png` decoder then sees a rebuilt stream
//! of IHDR, PLTE, tRNS, IDAT and IEND only, so ancillary chunks are never parsed. The canonical
//! form is a PNG this crate writes: IHDR (RGBA8, non-interlaced), one IDAT, IEND.

use std::io::Cursor;

use crate::bytes::Cur;
use crate::{Deadline, Info, Limits, Reject, Rule, crc, reject};

/// Decoded pixels: `width * height * 4` bytes, rows top to bottom, sRGB RGBA8.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rgba8 {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

const SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
const IEND_CHUNK: [u8; 12] = [0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82];

#[derive(Clone, Copy, Debug)]
struct Ihdr {
    width: u32,
    height: u32,
    bit_depth: u8,
    color_type: u8,
    interlace: u8,
}

/// The structure our walk accepted: raw chunk slices (length, type, data, CRC) to rebuild from.
struct Walked<'a> {
    ihdr: Ihdr,
    ihdr_raw: &'a [u8],
    plte_raw: Option<&'a [u8]>,
    trns_raw: Option<&'a [u8]>,
    idat_raw: Vec<&'a [u8]>,
    /// Chunk types in file order (for the canonical-form check).
    order: Vec<[u8; 4]>,
}

pub(crate) fn disarm(bytes: &[u8], limits: &Limits, deadline: &Deadline) -> Result<(Vec<u8>, Info), Reject> {
    let img = decode(bytes, limits, deadline)?;
    let png = encode(&img)?;
    Ok((png, Info::Image { width: img.width, height: img.height }))
}

/// Validates a PNG and decodes it to RGBA8 (also used for a model's embedded images, and fit for
/// any other untrusted PNG such as a server banner).
pub fn decode(bytes: &[u8], limits: &Limits, deadline: &Deadline) -> Result<Rgba8, Reject> {
    if bytes.len() as u64 > limits.image_file_max {
        return reject(Rule::FileTooLarge, format!("{} bytes: an image is at most {} bytes", bytes.len(), limits.image_file_max));
    }
    let w = walk(bytes, limits, deadline)?;
    let h = w.ihdr;

    // Rebuild the stream the decoder sees: nothing but the chunks that define pixels.
    let mut clean = Vec::with_capacity(bytes.len().min(64 << 20));
    clean.extend_from_slice(&SIGNATURE);
    clean.extend_from_slice(w.ihdr_raw);
    if let Some(p) = w.plte_raw {
        clean.extend_from_slice(p);
    }
    if let Some(t) = w.trns_raw {
        clean.extend_from_slice(t);
    }
    for i in &w.idat_raw {
        clean.extend_from_slice(i);
    }
    clean.extend_from_slice(&IEND_CHUNK);
    deadline.check()?;

    let pixels = u64::from(h.width) * u64::from(h.height);
    // Worst case inside the decoder: 16-bit RGBA rows plus its own buffers.
    let budget = usize::try_from(pixels * 8 + (1 << 20)).unwrap_or(usize::MAX);
    let mut dec = png::Decoder::new_with_limits(Cursor::new(&clean[..]), png::Limits { bytes: budget });
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16 | png::Transformations::ALPHA);
    dec.set_ignore_text_chunk(true);
    dec.set_ignore_iccp_chunk(true);
    let mut reader = dec.read_info().map_err(|e| Reject::new(Rule::PngDecode, format!("PNG header: {e}")))?;
    let (info_w, info_h) = (reader.info().width, reader.info().height);
    if (info_w, info_h) != (h.width, h.height) {
        return reject(Rule::PngDecode, "PNG decoder disagrees with the IHDR dimensions");
    }
    let (color, depth) = reader.output_color_type();
    let channels: u64 = match (color, depth) {
        (png::ColorType::Rgba, png::BitDepth::Eight) => 4,
        (png::ColorType::GrayscaleAlpha, png::BitDepth::Eight) => 2,
        (png::ColorType::Rgb, png::BitDepth::Eight) => 3,
        (png::ColorType::Grayscale, png::BitDepth::Eight) => 1,
        other => return reject(Rule::PngDecode, format!("unexpected decoded format {other:?}")),
    };
    let expect = pixels * channels;
    let size = reader.output_buffer_size().map(|s| s as u64);
    if size != Some(expect) {
        return reject(Rule::PngDecode, format!("decoded size {size:?} does not match {expect} bytes"));
    }
    // `expect` is at most 4 Mpx x 4 bytes: checked by the walk before this allocation.
    let mut buf = vec![0u8; expect as usize];
    reader.next_frame(&mut buf).map_err(|e| Reject::new(Rule::PngDecode, format!("PNG pixel data: {e}")))?;
    reader.finish().map_err(|e| Reject::new(Rule::PngDecode, format!("PNG end: {e}")))?;
    deadline.check()?;

    let rgba = if channels == 4 {
        buf
    } else {
        let mut out = Vec::with_capacity((pixels * 4) as usize);
        for px in buf.chunks_exact(channels as usize) {
            match *px {
                [g] => out.extend_from_slice(&[g, g, g, 255]),
                [g, a] => out.extend_from_slice(&[g, g, g, a]),
                [r, g, b] => out.extend_from_slice(&[r, g, b, 255]),
                _ => return reject(Rule::PngDecode, "bad pixel stride"),
            }
        }
        out
    };
    Ok(Rgba8 { width: h.width, height: h.height, pixels: rgba })
}

/// Writes the canonical PNG for decoded pixels.
pub fn encode(img: &Rgba8) -> Result<Vec<u8>, Reject> {
    let expect = u64::from(img.width) * u64::from(img.height) * 4;
    if img.width == 0 || img.height == 0 || img.pixels.len() as u64 != expect {
        return reject(Rule::PngDecode, "pixel buffer does not match its dimensions");
    }
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, img.width, img.height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    let err = |e: png::EncodingError| Reject::new(Rule::PngDecode, format!("PNG encode: {e}"));
    let mut w = enc.write_header().map_err(err)?;
    w.write_image_data(&img.pixels).map_err(err)?;
    w.finish().map_err(err)?;
    Ok(out)
}

/// The cache read path: the payload must be exactly what [`encode`] writes.
pub(crate) fn load_canonical(payload: &[u8], limits: &Limits) -> Result<Rgba8, Reject> {
    let deadline = Deadline::none();
    let w = walk(payload, limits, &deadline)?;
    let h = w.ihdr;
    if h.bit_depth != 8 || h.color_type != 6 || h.interlace != 0 || w.order != [*b"IHDR", *b"IDAT", *b"IEND"] {
        return reject(Rule::CanonicalHeader, "canonical image is not IHDR (RGBA8) + one IDAT + IEND");
    }
    decode(payload, limits, &deadline)
}

/// Validates a canonical image record's payload and returns its pixels (models embed records).
pub(crate) fn load_canonical_record(record: &[u8], limits: &Limits) -> Result<Rgba8, Reject> {
    let payload = crate::canon::unwrap(crate::Kind::Image, record)?;
    load_canonical(payload, limits)
}

fn walk<'a>(bytes: &'a [u8], limits: &Limits, deadline: &Deadline) -> Result<Walked<'a>, Reject> {
    let mut c = Cur::new(bytes, Rule::Truncated, "PNG");
    match bytes.get(..8) {
        Some(s) if s == SIGNATURE => {}
        _ => return reject(Rule::PngSignature, "not a PNG file (bad signature)"),
    }
    c.take(8)?;

    let mut ihdr: Option<(Ihdr, &[u8])> = None;
    let mut plte: Option<(&[u8], usize)> = None;
    let mut trns: Option<&[u8]> = None;
    let mut idat: Vec<&[u8]> = Vec::new();
    let mut idat_closed = false;
    let mut order = Vec::new();
    let mut n = 0u32;

    loop {
        n = n.wrapping_add(1);
        if n.is_multiple_of(1024) {
            deadline.check()?;
        }
        let start = c.pos();
        let len = c.u32be()?;
        if len > 0x7FFF_FFFF {
            return reject(Rule::PngChunk, format!("chunk length {len} at offset {start} is over 2^31-1"));
        }
        let ty = c.arr::<4>()?;
        let data = c.take(len as usize)?;
        let crc_stored = c.u32be()?;
        let raw = bytes.get(start..c.pos()).unwrap_or(&[]);
        let name = String::from_utf8_lossy(&ty).into_owned();
        if !ty.iter().all(u8::is_ascii_alphabetic) {
            return reject(Rule::PngChunk, format!("chunk type {:?} at offset {start} is not four letters", name));
        }
        if crc::png(&[&ty, data]) != crc_stored {
            return reject(Rule::PngCrc, format!("{name} chunk at offset {start} has a bad CRC"));
        }
        if order.len() < 64 {
            order.push(ty);
        }

        if ihdr.is_none() {
            if &ty != b"IHDR" {
                return reject(Rule::PngChunk, format!("first chunk is {name}, not IHDR"));
            }
            let h = parse_ihdr(data, limits)?;
            ihdr = Some((h, raw));
            continue;
        }
        let Some((h, _)) = ihdr else { return unreachable_reject(); };
        if !idat.is_empty() && &ty != b"IDAT" {
            idat_closed = true;
        }
        match &ty {
            b"IHDR" => return reject(Rule::PngChunk, "second IHDR chunk"),
            b"acTL" | b"fcTL" | b"fdAT" => {
                return reject(Rule::PngApng, format!("APNG ({name} chunk): animated PNG is not allowed"));
            }
            b"PLTE" => {
                if plte.is_some() || !idat.is_empty() || trns.is_some() {
                    return reject(Rule::PngChunk, "PLTE is repeated or comes after tRNS/IDAT");
                }
                if h.color_type == 0 || h.color_type == 4 {
                    return reject(Rule::PngChunk, "PLTE in a greyscale PNG");
                }
                let entries = data.len() / 3;
                if data.len() % 3 != 0 || entries == 0 || entries > 256 {
                    return reject(Rule::PngChunk, format!("PLTE of {} bytes is not 1..=256 RGB entries", data.len()));
                }
                if h.color_type == 3 && entries > (1usize << h.bit_depth) {
                    return reject(Rule::PngChunk, format!("PLTE has {entries} entries, more than bit depth {} allows", h.bit_depth));
                }
                plte = Some((raw, entries));
            }
            b"tRNS" => {
                if trns.is_some() || !idat.is_empty() {
                    return reject(Rule::PngChunk, "tRNS is repeated or comes after IDAT");
                }
                let ok = match h.color_type {
                    0 => data.len() == 2,
                    2 => data.len() == 6,
                    3 => matches!(plte, Some((_, e)) if data.len() <= e),
                    _ => false,
                };
                if !ok {
                    return reject(Rule::PngChunk, format!("tRNS of {} bytes does not fit colour type {}", data.len(), h.color_type));
                }
                trns = Some(raw);
            }
            b"IDAT" => {
                if idat_closed {
                    return reject(Rule::PngChunk, "IDAT chunks are not consecutive");
                }
                if h.color_type == 3 && plte.is_none() {
                    return reject(Rule::PngChunk, "palette PNG without PLTE before IDAT");
                }
                idat.push(raw);
            }
            b"IEND" => {
                if !data.is_empty() {
                    return reject(Rule::PngChunk, "IEND chunk has data");
                }
                if idat.is_empty() {
                    return reject(Rule::PngChunk, "no IDAT chunk");
                }
                if !c.is_empty() {
                    return reject(Rule::TrailingBytes, format!("{} bytes after IEND", c.remaining()));
                }
                break;
            }
            _ => {
                if ty[0].is_ascii_uppercase() {
                    return reject(Rule::PngCriticalChunk, format!("unknown critical chunk {name}"));
                }
                if !ty[2].is_ascii_uppercase() {
                    return reject(Rule::PngChunk, format!("chunk {name} sets the reserved bit"));
                }
                // Ancillary (text, ICC, gamma, time, ...): skipped unread, never kept.
            }
        }
    }
    let Some((h, ihdr_raw)) = ihdr else { return unreachable_reject(); };
    Ok(Walked { ihdr: h, ihdr_raw, plte_raw: plte.map(|p| p.0), trns_raw: trns, idat_raw: idat, order })
}

fn unreachable_reject<T>() -> Result<T, Reject> {
    reject(Rule::PngChunk, "internal: chunk state")
}

fn parse_ihdr(data: &[u8], limits: &Limits) -> Result<Ihdr, Reject> {
    if data.len() != 13 {
        return reject(Rule::PngHeader, format!("IHDR has {} bytes, not 13", data.len()));
    }
    let mut c = Cur::new(data, Rule::PngHeader, "IHDR");
    let width = c.u32be()?;
    let height = c.u32be()?;
    let bit_depth = c.u8()?;
    let color_type = c.u8()?;
    let compression = c.u8()?;
    let filter = c.u8()?;
    let interlace = c.u8()?;
    let max = limits.image_dim_max;
    if width == 0 || height == 0 || width > max || height > max {
        return reject(Rule::PngDimensions, format!("{width}x{height}: width and height must be 1..={max}"));
    }
    let px = u64::from(width) * u64::from(height);
    if px > limits.image_pixels_max {
        return reject(Rule::PngDimensions, format!("{width}x{height} is {px} pixels: at most {}", limits.image_pixels_max));
    }
    let depth_ok = match color_type {
        0 => matches!(bit_depth, 1 | 2 | 4 | 8 | 16),
        3 => matches!(bit_depth, 1 | 2 | 4 | 8),
        2 | 4 | 6 => matches!(bit_depth, 8 | 16),
        _ => false,
    };
    if !depth_ok {
        return reject(Rule::PngHeader, format!("colour type {color_type} with bit depth {bit_depth} is not valid PNG"));
    }
    if compression != 0 || filter != 0 || interlace > 1 {
        return reject(Rule::PngHeader, "unknown compression, filter or interlace method");
    }
    Ok(Ihdr { width, height, bit_depth, color_type, interlace })
}
