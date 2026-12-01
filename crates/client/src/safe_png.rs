//! Untrusted images (docs/design/security.md "Images"): a PNG from a server or the directory is
//! never handed to `Image::from_buffer` (bevy decodes with `no_limits()`, so a tiny file claiming
//! 100000 x 100000 pixels aborts the process). Here: PNG only, a byte cap, the header read and
//! the size checked before any pixel allocation, APNG refused, then a decode with explicit
//! memory limits into RGBA8, and the Bevy image built from those pixels.
//!
//! TODO(packs): switch to `packs::image::decode` (the content-pack validator's strict PNG walk)
//! once that crate is a workspace member; the rules here are a subset of its rules.

use std::io::Cursor;

use bevy::{
    asset::RenderAssetUsages,
    image::{Image, ImageSampler},
    render::render_resource::{Extent3d, TextureDimension, TextureFormat},
};

const SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];

/// What an image may be.
#[derive(Clone, Copy, Debug)]
pub struct PngLimits {
    pub max_bytes: usize,
    pub max_side: u32,
    pub max_pixels: u64,
}

/// A server banner: `shared::account::MAX_BANNER_BYTES`, at most 2048 x 1024 pixels' worth.
pub const BANNER: PngLimits = PngLimits { max_bytes: shared::account::MAX_BANNER_BYTES, max_side: shared::account::MAX_BANNER_SIDE, max_pixels: 2048 * 1024 };

/// Decoded pixels, RGBA8 sRGB, rows top to bottom.
#[derive(Debug, PartialEq, Eq)]
pub struct Rgba8 {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// The IHDR's width and height after checking the signature, the chunk layout up to the first
/// IDAT (lengths in bounds, no APNG chunks) and the limits. Nothing is allocated from the header.
fn header(bytes: &[u8], lim: &PngLimits) -> Result<(u32, u32), String> {
    if bytes.len() > lim.max_bytes {
        return Err(format!("{} bytes (at most {})", bytes.len(), lim.max_bytes));
    }
    if bytes.get(..8) != Some(&SIGNATURE[..]) {
        return Err("not a PNG".into());
    }
    let be = |at: usize| -> Option<u32> { Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?)) };
    if be(8) != Some(13) || bytes.get(12..16) != Some(&b"IHDR"[..]) {
        return Err("PNG does not start with its header".into());
    }
    let (w, h) = (be(16).unwrap_or(0), be(20).unwrap_or(0));
    if w == 0 || h == 0 || w > lim.max_side || h > lim.max_side || u64::from(w) * u64::from(h) > lim.max_pixels {
        return Err(format!("{w} x {h} pixels is too large"));
    }
    let mut at = 8usize;
    loop {
        let len = be(at).ok_or("truncated PNG")? as usize;
        let ty = bytes.get(at + 4..at + 8).ok_or("truncated PNG")?;
        let end = at.checked_add(12).and_then(|v| v.checked_add(len)).filter(|e| *e <= bytes.len()).ok_or("truncated PNG")?;
        match ty {
            b"acTL" | b"fcTL" | b"fdAT" => return Err("animated PNG".into()),
            b"IDAT" => return Ok((w, h)),
            b"IEND" => return Err("PNG has no pixel data".into()),
            _ => {}
        }
        at = end;
    }
}

/// Validates and decodes an untrusted PNG to RGBA8 within `lim`.
pub fn decode(bytes: &[u8], lim: &PngLimits) -> Result<Rgba8, String> {
    let (w, h) = header(bytes, lim)?;
    let pixels = u64::from(w) * u64::from(h);
    // The decoder's own buffers: 16-bit RGBA rows at most, plus slack.
    let budget = usize::try_from(pixels * 8 + (1 << 20)).map_err(|_| "too large")?;
    let mut dec = png::Decoder::new_with_limits(Cursor::new(bytes), png::Limits { bytes: budget });
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16 | png::Transformations::ALPHA);
    dec.set_ignore_text_chunk(true);
    dec.set_ignore_iccp_chunk(true);
    let mut reader = dec.read_info().map_err(|e| format!("PNG header: {e}"))?;
    if (reader.info().width, reader.info().height) != (w, h) || reader.info().animation_control().is_some() {
        return Err("PNG header mismatch".into());
    }
    let (color, depth) = reader.output_color_type();
    let channels: usize = match (color, depth) {
        (png::ColorType::Rgba, png::BitDepth::Eight) => 4,
        (png::ColorType::GrayscaleAlpha, png::BitDepth::Eight) => 2,
        other => return Err(format!("unexpected PNG format {other:?}")),
    };
    let expect = usize::try_from(pixels).map_err(|_| "too large")? * channels;
    if reader.output_buffer_size() != Some(expect) {
        return Err("PNG size mismatch".into());
    }
    let mut buf = vec![0u8; expect];
    reader.next_frame(&mut buf).map_err(|e| format!("PNG pixels: {e}"))?;
    reader.finish().map_err(|e| format!("PNG end: {e}"))?;
    let pixels = if channels == 4 { buf } else { buf.chunks_exact(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect() };
    Ok(Rgba8 { width: w, height: h, pixels })
}

/// A Bevy image from [`decode`]'s pixels (linear sampling, for UI).
pub fn image(bytes: &[u8], lim: &PngLimits) -> Result<Image, String> {
    let d = decode(bytes, lim)?;
    let mut img = Image::new(Extent3d { width: d.width, height: d.height, depth_or_array_layers: 1 }, TextureDimension::D2, d.pixels, TextureFormat::Rgba8UnormSrgb, RenderAssetUsages::default());
    img.sampler = ImageSampler::linear();
    Ok(img)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A valid PNG (`w` x `h`, RGBA8) from the `png` encoder.
    pub(crate) fn png_bytes(w: u32, h: u32) -> Vec<u8> {
        let mut out = vec![];
        let mut e = png::Encoder::new(&mut out, w, h);
        e.set_color(png::ColorType::Rgba);
        e.set_depth(png::BitDepth::Eight);
        let mut wr = e.write_header().unwrap();
        wr.write_image_data(&vec![200u8; (w * h * 4) as usize]).unwrap();
        wr.finish().unwrap();
        out
    }

    fn with_ihdr_size(mut b: Vec<u8>, w: u32, h: u32) -> Vec<u8> {
        b[16..20].copy_from_slice(&w.to_be_bytes());
        b[20..24].copy_from_slice(&h.to_be_bytes());
        b
    }

    #[test]
    fn valid_png_decodes() {
        let d = decode(&png_bytes(64, 18), &BANNER).unwrap();
        assert_eq!((d.width, d.height, d.pixels.len()), (64, 18, 64 * 18 * 4));
        let img = image(&png_bytes(8, 4), &BANNER).unwrap();
        assert_eq!(img.size(), bevy::math::UVec2::new(8, 4));
    }

    #[test]
    fn huge_header_is_refused_before_any_allocation() {
        let b = with_ihdr_size(png_bytes(4, 4), 100_000, 100_000);
        assert!(decode(&b, &BANNER).unwrap_err().contains("too large"));
        assert!(decode(&with_ihdr_size(png_bytes(4, 4), 30_000, 64), &BANNER).is_err(), "over the side limit");
        assert!(decode(&with_ihdr_size(png_bytes(4, 4), 2048, 2048), &BANNER).is_err(), "over the pixel limit");
    }

    #[test]
    fn truncated_non_png_and_oversized_are_refused() {
        let b = png_bytes(32, 32);
        for cut in [0, 7, 20, 33, b.len() / 2, b.len() - 13] {
            assert!(decode(&b[..cut], &BANNER).is_err(), "cut at {cut}");
        }
        assert!(decode(&[0xFF, 0xD8, 0xFF, 0xE0, 0, 16, b'J', b'F', b'I', b'F'], &BANNER).is_err(), "JPEG");
        assert!(decode(b"GIF89a....", &BANNER).is_err());
        let mut big = b.clone();
        big.resize(BANNER.max_bytes + 1, 0);
        assert!(decode(&big, &BANNER).is_err());
    }

    #[test]
    fn apng_is_refused() {
        let b = png_bytes(4, 4);
        // Insert an acTL chunk after IHDR (8 + 25 bytes).
        let mut a = b[..33].to_vec();
        let mut chunk = 8u32.to_be_bytes().to_vec();
        chunk.extend_from_slice(b"acTL");
        chunk.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 0]);
        chunk.extend_from_slice(&[0, 0, 0, 0]);
        a.extend_from_slice(&chunk);
        a.extend_from_slice(&b[33..]);
        assert_eq!(decode(&a, &BANNER).unwrap_err(), "animated PNG");
    }
}
