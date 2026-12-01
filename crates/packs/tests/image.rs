// SPDX-License-Identifier: AGPL-3.0-or-later
mod common;

use common::*;
use packs::{Deadline, Kind, Limits, Loaded, Rule, disarm, load_canonical};

const L: Limits = Limits::DEFAULT;

fn run(bytes: &[u8]) -> Result<packs::Canonical, packs::Reject> {
    disarm(Kind::Image, bytes, &L, &Deadline::none())
}

fn rule(bytes: &[u8]) -> Rule {
    match run(bytes) {
        Ok(_) => panic!("accepted a file that must be rejected"),
        Err(e) => e.rule,
    }
}

fn pixels(bytes: &[u8]) -> (u32, u32, Vec<u8>) {
    let c = run(bytes).unwrap_or_else(|e| panic!("rejected: {e}"));
    match load_canonical(Kind::Image, &c.bytes, &L).unwrap() {
        Loaded::Image(i) => (i.width, i.height, i.pixels),
        _ => unreachable!(),
    }
}

#[test]
fn rgba_round_trip_and_idempotence() {
    for (w, h) in [(1, 1), (16, 16), (7, 3)] {
        let src = png_rgba(w, h);
        let c = run(&src).unwrap();
        assert_eq!(c.info, packs::Info::Image { width: w, height: h });
        let (lw, lh, px) = pixels(&src);
        assert_eq!((lw, lh), (w, h));
        assert_eq!(px, rgba_pattern(w, h));
        // The canonical PNG is a fixed point of disarm.
        let again = run(c.payload()).unwrap();
        assert_eq!(again.bytes, c.bytes);
    }
}

#[test]
fn canonical_png_has_only_ihdr_idat_iend() {
    let mut src = png_rgba(4, 4);
    // Add text, time and gamma chunks before IEND; they must not survive.
    let iend = src.len() - 12;
    let extra = [chunk(b"tEXt", b"Comment\0hello"), chunk(b"gAMA", &45455u32.to_be_bytes()), chunk(b"tIME", &[7, 230, 1, 1, 0, 0, 0])];
    for c in extra.iter().rev() {
        src.splice(iend..iend, c.iter().copied());
    }
    let c = run(&src).unwrap();
    let p = c.payload();
    let mut types = Vec::new();
    let mut i = 8;
    while i < p.len() {
        let len = u32::from_be_bytes(p[i..i + 4].try_into().unwrap()) as usize;
        types.push(String::from_utf8_lossy(&p[i + 4..i + 8]).into_owned());
        i += 12 + len;
    }
    assert_eq!(types, ["IHDR", "IDAT", "IEND"]);
}

#[test]
fn every_colour_type_and_depth_expands_to_rgba8() {
    use png::{BitDepth as D, ColorType as C};
    // grey 8: value 0x80 -> (80,80,80,ff)
    let (_, _, px) = pixels(&png_encode(2, 1, C::Grayscale, D::Eight, &[0x80, 0x10], None, None));
    assert_eq!(px, [0x80, 0x80, 0x80, 0xFF, 0x10, 0x10, 0x10, 0xFF]);
    // grey 1/2/4 bit
    for (d, bits) in [(D::One, 1u32), (D::Two, 2), (D::Four, 4)] {
        let (w, _, px) = pixels(&png_encode(8, 1, C::Grayscale, d, &vec![0xFF; bits as usize], None, None));
        assert_eq!(w, 8);
        assert!(px.chunks(4).all(|p| p == [255, 255, 255, 255]), "{bits}-bit grey");
    }
    // grey 16 -> high byte
    let (_, _, px) = pixels(&png_encode(1, 1, C::Grayscale, D::Sixteen, &[0xAB, 0xCD], None, None));
    assert_eq!(px, [0xAB, 0xAB, 0xAB, 0xFF]);
    // grey + alpha 8 and 16
    let (_, _, px) = pixels(&png_encode(1, 1, C::GrayscaleAlpha, D::Eight, &[0x20, 0x40], None, None));
    assert_eq!(px, [0x20, 0x20, 0x20, 0x40]);
    let (_, _, px) = pixels(&png_encode(1, 1, C::GrayscaleAlpha, D::Sixteen, &[0x20, 0, 0x40, 0], None, None));
    assert_eq!(px, [0x20, 0x20, 0x20, 0x40]);
    // rgb 8 / 16, rgba 16
    let (_, _, px) = pixels(&png_encode(1, 1, C::Rgb, D::Eight, &[1, 2, 3], None, None));
    assert_eq!(px, [1, 2, 3, 255]);
    let (_, _, px) = pixels(&png_encode(1, 1, C::Rgb, D::Sixteen, &[1, 0, 2, 0, 3, 0], None, None));
    assert_eq!(px, [1, 2, 3, 255]);
    let (_, _, px) = pixels(&png_encode(1, 1, C::Rgba, D::Sixteen, &[1, 0, 2, 0, 3, 0, 4, 0], None, None));
    assert_eq!(px, [1, 2, 3, 4]);
    // palette 8 with tRNS, palette 1/2/4
    let pal = [10, 20, 30, 40, 50, 60];
    let (_, _, px) = pixels(&png_encode(2, 1, C::Indexed, D::Eight, &[0, 1], Some(&pal), Some(&[0x80])));
    assert_eq!(px, [10, 20, 30, 0x80, 40, 50, 60, 255]);
    for (d, row) in [(D::One, 1usize), (D::Two, 2), (D::Four, 4)] {
        let (_, _, px) = pixels(&png_encode(8, 1, C::Indexed, d, &vec![0; row], Some(&pal), None));
        assert!(px.chunks(4).all(|p| p == [10, 20, 30, 255]));
    }
    // grey with tRNS: the keyed value becomes transparent
    let (_, _, px) = pixels(&png_encode(2, 1, C::Grayscale, D::Eight, &[5, 6], None, Some(&[0, 5])));
    assert_eq!(px, [5, 5, 5, 0, 6, 6, 6, 255]);
}

/// Adam7 scanlines for an RGBA8 image (filter type 0 everywhere).
fn adam7(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    let passes = [(0, 0, 8, 8), (4, 0, 8, 8), (0, 4, 4, 8), (2, 0, 4, 4), (0, 2, 2, 4), (1, 0, 2, 2), (0, 1, 1, 2)];
    let mut out = Vec::new();
    for (x0, y0, dx, dy) in passes {
        if x0 >= w || y0 >= h {
            continue;
        }
        for y in (y0..h).step_by(dy as usize) {
            out.push(0);
            for x in (x0..w).step_by(dx as usize) {
                let i = ((y * w + x) * 4) as usize;
                out.extend_from_slice(&rgba[i..i + 4]);
            }
        }
    }
    out
}

#[test]
fn interlaced_is_accepted_and_deinterlaced() {
    for (w, h) in [(1, 1), (9, 5), (16, 16)] {
        let rgba = rgba_pattern(w, h);
        let src = png_raw(ihdr(w, h, 8, 6, 1), &[], &adam7(w, h, &rgba), &[]);
        let (_, _, px) = pixels(&src);
        assert_eq!(px, rgba, "{w}x{h}");
    }
}

#[test]
fn split_idat_is_accepted() {
    let rgba = rgba_pattern(4, 4);
    let mut lines = Vec::new();
    for row in rgba.chunks(16) {
        lines.push(0);
        lines.extend_from_slice(row);
    }
    let z = zlib_stored(&lines);
    let (a, b) = z.split_at(z.len() / 2);
    let mut src = PNG_SIG.to_vec();
    src.extend(ihdr(4, 4, 8, 6, 0));
    src.extend(chunk(b"IDAT", a));
    src.extend(chunk(b"IDAT", b));
    src.extend(chunk(b"IEND", &[]));
    assert_eq!(pixels(&src).2, rgba);
}

#[test]
fn truncated_at_every_prefix_is_rejected() {
    let src = png_rgba(4, 4);
    for n in 0..src.len() {
        let e = run(&src[..n]).expect_err("prefix accepted");
        assert!(matches!(e.rule, Rule::PngSignature | Rule::Truncated), "prefix {n}: {e}");
    }
}

#[test]
fn oversized_dimensions_in_tiny_files() {
    let small = [0u8; 5];
    assert_eq!(rule(&png_raw(ihdr(65535, 65535, 8, 6, 0), &[], &small, &[])), Rule::PngDimensions);
    assert_eq!(rule(&png_raw(ihdr(2049, 1, 8, 6, 0), &[], &small, &[])), Rule::PngDimensions);
    assert_eq!(rule(&png_raw(ihdr(0, 1, 8, 6, 0), &[], &small, &[])), Rule::PngDimensions);
    assert_eq!(rule(&png_raw(ihdr(u32::MAX, u32::MAX, 16, 6, 1), &[], &small, &[])), Rule::PngDimensions);
    // 2048 x 2048 is exactly 4 Mpx: allowed; 2048 x 2048 + 1 row is not.
    assert_eq!(rule(&png_raw(ihdr(2048, 2049, 8, 0, 0), &[], &small, &[])), Rule::PngDimensions);
}

#[test]
fn inflate_bomb_within_limits_is_bounded_and_short_data_rejected() {
    // 2048 x 2048 RGBA of zeros: 16 MiB of pixels from a few KiB of IDAT. Legal, decoded once.
    let zeros = vec![0u8; 2048 * 2048 * 4];
    let bomb = png_encode(2048, 2048, png::ColorType::Rgba, png::BitDepth::Eight, &zeros, None, None);
    assert!(bomb.len() < 200_000, "bomb is {} bytes", bomb.len());
    let c = run(&bomb).unwrap();
    assert_eq!(c.info, packs::Info::Image { width: 2048, height: 2048 });
    // Same header, IDAT holding only one row: the decoder runs out of data.
    let short = png_raw(ihdr(2048, 2048, 8, 6, 0), &[], &[0u8; 8193], &[]);
    assert_eq!(rule(&short), Rule::PngDecode);
}

#[test]
fn apng_is_rejected() {
    let actl = chunk(b"acTL", &[0, 0, 0, 1, 0, 0, 0, 0]);
    assert_eq!(rule(&png_raw(ihdr(1, 1, 8, 6, 0), &[actl], &[0, 1, 2, 3, 4], &[])), Rule::PngApng);
    let fctl = chunk(b"fcTL", &[0; 26]);
    assert_eq!(rule(&png_raw(ihdr(1, 1, 8, 6, 0), &[], &[0, 1, 2, 3, 4], &[fctl])), Rule::PngApng);
    let e = run(&png_raw(ihdr(1, 1, 8, 6, 0), &[chunk(b"acTL", &[0; 8])], &[0, 1, 2, 3, 4], &[])).unwrap_err();
    assert!(e.to_string().contains("APNG"), "{e}");
}

#[test]
fn trailing_data_and_polyglots_are_rejected() {
    let mut src = png_rgba(2, 2);
    src.push(0);
    assert_eq!(rule(&src), Rule::TrailingBytes);
    // PNG + ZIP (local file header + end of central directory).
    let mut zip = png_rgba(2, 2);
    zip.extend_from_slice(b"PK\x03\x04\x14\x00\x00\x00\x00\x00");
    zip.extend_from_slice(&[0; 20]);
    zip.extend_from_slice(b"PK\x05\x06");
    zip.extend_from_slice(&[0; 18]);
    assert_eq!(rule(&zip), Rule::TrailingBytes);
    // PNG + GLB tail.
    let mut glb_tail = png_rgba(2, 2);
    glb_tail.extend(triangle().build());
    assert_eq!(rule(&glb_tail), Rule::TrailingBytes);
}

#[test]
fn structural_errors() {
    let px = [0u8, 1, 2, 3, 4];
    let mut bad_crc = png_rgba(2, 2);
    bad_crc[29] ^= 0xFF; // inside IHDR's CRC
    assert_eq!(rule(&bad_crc), Rule::PngCrc);
    assert_eq!(rule(b"\xFF\xD8\xFF\xE0\x00\x10JFIF\x00"), Rule::PngSignature);
    assert_eq!(rule(&[]), Rule::PngSignature);
    // Unknown critical chunk.
    assert_eq!(rule(&png_raw(ihdr(1, 1, 8, 6, 0), &[chunk(b"ABCD", b"x")], &px, &[])), Rule::PngCriticalChunk);
    // Unknown ancillary chunk: skipped.
    assert!(run(&png_raw(ihdr(1, 1, 8, 6, 0), &[chunk(b"abCd", b"x")], &px, &[])).is_ok());
    // Reserved bit set on an ancillary chunk.
    assert_eq!(rule(&png_raw(ihdr(1, 1, 8, 6, 0), &[chunk(b"abcd", b"x")], &px, &[])), Rule::PngChunk);
    // First chunk not IHDR.
    let mut s = PNG_SIG.to_vec();
    s.extend(chunk(b"tEXt", b"a\0b"));
    s.extend(ihdr(1, 1, 8, 6, 0));
    assert_eq!(rule(&s), Rule::PngChunk);
    // Bad depth / colour combinations and methods.
    assert_eq!(rule(&png_raw(ihdr(1, 1, 4, 6, 0), &[], &px, &[])), Rule::PngHeader);
    assert_eq!(rule(&png_raw(ihdr(1, 1, 16, 3, 0), &[], &px, &[])), Rule::PngHeader);
    assert_eq!(rule(&png_raw(ihdr(1, 1, 8, 7, 0), &[], &px, &[])), Rule::PngHeader);
    assert_eq!(rule(&png_raw(ihdr(1, 1, 8, 6, 2), &[], &px, &[])), Rule::PngHeader);
    // Palette rules.
    assert_eq!(rule(&png_raw(ihdr(1, 1, 8, 3, 0), &[], &[0, 0], &[])), Rule::PngChunk);
    assert_eq!(rule(&png_raw(ihdr(1, 1, 8, 0, 0), &[chunk(b"PLTE", &[1, 2, 3])], &[0, 0], &[])), Rule::PngChunk);
    assert_eq!(rule(&png_raw(ihdr(1, 1, 1, 3, 0), &[chunk(b"PLTE", &[0; 9])], &[0, 0], &[])), Rule::PngChunk);
    // Non-consecutive IDAT.
    let mut s = png_raw(ihdr(1, 1, 8, 6, 0), &[], &px, &[chunk(b"tEXt", b"a\0b")]);
    let iend = s.len() - 12;
    s.splice(iend..iend, chunk(b"IDAT", &[]));
    assert_eq!(rule(&s), Rule::PngChunk);
    // No IEND.
    let full = png_rgba(1, 1);
    assert_eq!(rule(&full[..full.len() - 12]), Rule::Truncated);
    // A second IHDR.
    assert_eq!(rule(&png_raw(ihdr(1, 1, 8, 6, 0), &[ihdr(1, 1, 8, 6, 0)], &px, &[])), Rule::PngChunk);
    // Over the file limit.
    assert_eq!(rule(&vec![0u8; (L.image_file_max + 1) as usize]), Rule::FileTooLarge);
}

#[test]
fn huge_text_and_icc_chunks_are_skipped_unread() {
    // 1 MiB of compressed text claiming to inflate to much more: skipped, never inflated, stripped.
    let mut ztxt = b"Comment\0\0".to_vec();
    ztxt.extend(zlib_stored(&vec![b'A'; 1 << 20]));
    let mut iccp = b"icc\0\0".to_vec();
    iccp.extend(zlib_stored(&vec![0; 1 << 16]));
    let src = png_raw(ihdr(1, 1, 8, 6, 0), &[chunk(b"iCCP", &iccp), chunk(b"zTXt", &ztxt)], &[0, 9, 9, 9, 9], &[]);
    let c = run(&src).unwrap();
    assert!(c.bytes.len() < 200);
}

#[test]
fn cache_reader_is_strict() {
    let c = run(&png_rgba(3, 3)).unwrap();
    assert!(load_canonical(Kind::Image, &c.bytes, &L).is_ok());
    let mut b = c.bytes.clone();
    b[0] = b'X';
    assert_eq!(load_canonical(Kind::Image, &b, &L).unwrap_err().rule, Rule::CanonicalHeader);
    let mut b = c.bytes.clone();
    b[4] = 99; // disarm version
    assert_eq!(load_canonical(Kind::Image, &b, &L).unwrap_err().rule, Rule::CanonicalHeader);
    assert_eq!(load_canonical(Kind::Sound, &c.bytes, &L).unwrap_err().rule, Rule::CanonicalHeader);
    let mut b = c.bytes.clone();
    b.push(0);
    assert_eq!(load_canonical(Kind::Image, &b, &L).unwrap_err().rule, Rule::CanonicalHeader);
    // A valid PNG that is not in canonical form (palette) inside a correct header.
    let pal = png_encode(1, 1, png::ColorType::Indexed, png::BitDepth::Eight, &[0], Some(&[1, 2, 3]), None);
    let rec = packs::canon::wrap(Kind::Image, &pal);
    assert_eq!(load_canonical(Kind::Image, &rec, &L).unwrap_err().rule, Rule::CanonicalHeader);
}
