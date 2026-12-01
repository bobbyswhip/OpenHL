//! BC6H (unsigned, `BC6H_UF16`) block decoder → half-float RGB. Used for HL's baked
//! reflection captures (docs/research/hl-render-pipeline.md §7), which have to be re-oriented
//! from UE's cube frame to Bevy's on the CPU. Integer-exact per the D3D11 specification;
//! the per-mode bit gathering follows CUE4Parse's `BC6H.cs` (Apache-2.0, THIRD_PARTY.md),
//! and the partition/anchor/weight tables are the BC7 ones (BC6H uses BC7's first 32
//! two-subset partitions).

use super::bc7::{ANCHOR2, P2, W3, W4};

/// Endpoint precision (bits of `w`) and delta precisions (r, g, b) per mode 0..13.
const BITS: [[u8; 14]; 4] = [
    [10, 7, 11, 11, 11, 9, 8, 8, 8, 6, 10, 11, 12, 16],
    [5, 6, 5, 4, 4, 5, 6, 5, 5, 6, 10, 9, 8, 4],
    [5, 6, 4, 5, 4, 5, 5, 6, 5, 6, 10, 9, 8, 4],
    [5, 6, 4, 4, 5, 5, 5, 5, 6, 6, 10, 9, 8, 4],
];

fn extend_sign(v: u32, bits: u8) -> u32 {
    (((v as i32) << (32 - bits as u32)) >> (32 - bits as u32)) as u32
}

fn transform_inverse(v: u32, a0: u32, bits: u8) -> u32 {
    ((v as i32).wrapping_add(a0 as i32) & ((1 << bits) - 1)) as u32
}

fn unquantize(v: u32, bits: u8) -> u32 {
    if bits >= 15 {
        v
    } else if v == 0 {
        0
    } else if v == (1 << bits) - 1 {
        0xFFFF
    } else {
        (((v as i32) << 16) + 0x8000) as u32 >> bits
    }
}

fn interpolate(a: u32, b: u32, w: u32) -> u32 {
    (((a as i32) << 6) + (b as i32 - a as i32) * w as i32 + 32) as u32 >> 6
}

fn finish(v: u32) -> u16 {
    // Scale the magnitude by 31/64 (unsigned half range).
    ((((v as i32) << 5) - v as i32) >> 6) as u16
}

fn rev6(v: u32) -> u32 {
    // The 6-bit field reversed into bits 10..15 (mode 14's high endpoint bits).
    (v.reverse_bits() >> 16) & 0xFC00
}

/// Decodes one 16-byte block: 16 texels (row-major) of half-float bits `[r, g, b]`.
pub fn decode_block(block: &[u8; 16]) -> [[u16; 3]; 16] {
    let d1 = u64::from_le_bytes(block[..8].try_into().expect("8 bytes"));
    let d2 = u64::from_le_bytes(block[8..].try_into().expect("8 bytes"));
    let m = (d1 & 0x1F) as u32;
    let x = ((d1 >> 5) & 0x3FFF_FFFF) as u32;
    let y = ((d1 >> 35) as u32) | (((d2 & 1) as u32) << 29);
    let z = ((d2 >> 1) & 0x1FFFF) as u32;
    let r0 = x & 0x3FF;
    let g0 = (x >> 10) & 0x3FF;
    let b0 = (x >> 20) & 0x3FF;
    let gy03 = (y >> 6) & 0x0F;
    let gz03 = (y >> 16) & 0x0F;
    let by03 = (y >> 26) & 0x0F;
    let (mut r, mut g, mut b) = ([0u32; 4], [0u32; 4], [0u32; 4]);
    let modebits = if m & 2 == 0 { m & 3 } else { m };
    let mode: usize = match modebits {
        0b00 => {
            r = [r0, y & 0x1F, z & 0x1F, (z >> 6) & 0x1F];
            g = [g0, (y >> 10) & 0x1F, ((m & 0x04) << 2) | gy03, ((y >> 1) & 0x10) | gz03];
            b = [b0, (y >> 20) & 0x1F, ((m & 0x8) << 1) | by03, (m & 0x10) | ((y >> 15) & 0x01) | ((y >> 24) & 0x02) | ((z >> 3) & 0x04) | ((z >> 8) & 0x08)];
            0
        }
        0b01 => {
            r = [x & 0x7F, y & 0x3F, z & 0x3F, (z >> 6) & 0x3F];
            g = [(x >> 10) & 0x7F, (y >> 10) & 0x3F, ((m & 0x04) << 3) | ((x >> 15) & 0x10) | gy03, ((m << 1) & 0x30) | gz03];
            b = [
                (x >> 20) & 0x7F,
                (y >> 20) & 0x3F,
                ((x >> 12) & 0x20) | ((x >> 5) & 0x10) | ((y >> 26) & 0x0F),
                ((x >> 23) & 0x20) | ((x >> 25) & 0x10) | ((x >> 24) & 0x08) | ((x >> 16) & 0x04) | ((x >> 7) & 0x03),
            ];
            1
        }
        0b00010 => {
            r = [r0 | ((y << 5) & 0x400), y & 0x1F, z & 0x1F, (z >> 6) & 0x1F];
            g = [g0 | ((y >> 4) & 0x400), (y >> 10) & 0x0F, gy03, gz03];
            b = [b0 | ((y >> 14) & 0x400), (y >> 20) & 0x0F, by03, ((y >> 15) & 0x01) | ((y >> 24) & 0x02) | ((z >> 3) & 0x04) | ((z >> 8) & 0x08)];
            2
        }
        0b00110 => {
            r = [r0 | ((y << 6) & 0x400), y & 0x0F, z & 0x0F, (z >> 6) & 0x0F];
            g = [g0 | ((y >> 5) & 0x400), (y >> 10) & 0x1F, gy03 | ((z >> 6) & 0x10), ((y >> 1) & 0x10) | gz03];
            b = [b0 | ((y >> 14) & 0x400), (y >> 20) & 0x0F, by03, ((y >> 24) & 0x02) | ((z >> 4) & 0x01) | ((z >> 3) & 0x04) | ((z >> 8) & 0x08)];
            3
        }
        0b01010 => {
            r = [r0 | ((y << 6) & 0x400), y & 0x0F, z & 0x0F, (z >> 6) & 0x0F];
            g = [g0 | ((y >> 4) & 0x400), (y >> 10) & 0x0F, gy03, gz03];
            b = [b0 | ((y >> 15) & 0x400), (y >> 20) & 0x1F, ((y >> 1) & 0x10) | by03, ((y >> 15) & 0x01) | ((z >> 3) & 0x06) | ((z >> 6) & 0x10) | ((z >> 8) & 0x08)];
            4
        }
        0b01110 => {
            r = [x & 0x1FF, y & 0x1F, z & 0x1F, (z >> 6) & 0x1F];
            g = [(x >> 10) & 0x1FF, (y >> 10) & 0x1F, ((x >> 15) & 0x10) | gy03, ((y >> 1) & 0x10) | gz03];
            b = [
                (x >> 20) & 0x1FF,
                (y >> 20) & 0x1F,
                ((x >> 5) & 0x10) | ((y >> 26) & 0x0F),
                ((x >> 25) & 0x10) | ((y >> 15) & 0x01) | ((y >> 24) & 0x02) | ((z >> 3) & 0x04) | ((z >> 8) & 0x08),
            ];
            5
        }
        0b10010 => {
            r = [x & 0xFF, y & 0x3F, z & 0x3F, (z >> 6) & 0x3F];
            g = [(x >> 10) & 0xFF, (y >> 10) & 0x1F, ((x >> 15) & 0x10) | ((y >> 6) & 0x0F), ((x >> 4) & 0x10) | gz03];
            b = [(x >> 20) & 0xFF, (y >> 20) & 0x1F, ((x >> 5) & 0x10) | by03, ((x >> 16) & 0x04) | ((x >> 25) & 0x18) | ((y >> 15) & 0x01) | ((y >> 24) & 0x02)];
            6
        }
        0b10110 => {
            r = [x & 0xFF, y & 0x1F, z & 0x1F, (z >> 6) & 0x1F];
            g = [(x >> 10) & 0xFF, (y >> 10) & 0x3F, ((x >> 13) & 0x20) | ((x >> 15) & 0x10) | gy03, ((x >> 23) & 0x20) | ((y >> 1) & 0x10) | gz03];
            b = [
                (x >> 20) & 0xFF,
                (y >> 20) & 0x1F,
                ((x >> 5) & 0x10) | by03,
                ((x >> 8) & 0x01) | ((y >> 24) & 0x02) | ((z >> 3) & 0x04) | ((z >> 8) & 0x08) | ((x >> 25) & 0x10),
            ];
            7
        }
        0b11010 => {
            r = [x & 0xFF, y & 0x1F, z & 0x1F, (z >> 6) & 0x1F];
            g = [(x >> 10) & 0xFF, (y >> 10) & 0x1F, ((x >> 15) & 0x10) | gy03, ((y >> 1) & 0x10) | gz03];
            b = [
                (x >> 20) & 0xFF,
                (y >> 20) & 0x3F,
                ((x >> 13) & 0x20) | ((x >> 5) & 0x10) | by03,
                ((x >> 7) & 0x02) | ((x >> 23) & 0x20) | ((x >> 25) & 0x10) | ((y >> 15) & 0x01) | ((z >> 3) & 0x04) | ((z >> 8) & 0x08),
            ];
            8
        }
        0b11110 => {
            r = [x & 0x3F, y & 0x3F, z & 0x3F, (z >> 6) & 0x3F];
            g = [(x >> 10) & 0x3F, (y >> 10) & 0x3F, ((x >> 11) & 0x20) | ((x >> 15) & 0x10) | gy03, ((x >> 2) & 0x10) | ((x >> 21) & 0x20) | gz03];
            b = [
                (x >> 20) & 0x3F,
                (y >> 20) & 0x3F,
                ((x >> 5) & 0x10) | ((x >> 12) & 0x20) | by03,
                ((x >> 7) & 0x03) | ((x >> 16) & 0x04) | ((x >> 24) & 0x08) | ((x >> 25) & 0x10) | ((x >> 23) & 0x20),
            ];
            9
        }
        0b00011 => {
            r[..2].copy_from_slice(&[r0, y & 0x3FF]);
            g[..2].copy_from_slice(&[g0, (y >> 10) & 0x3FF]);
            b[..2].copy_from_slice(&[b0, (y >> 20) & 0x3FF]);
            10
        }
        0b00111 => {
            r[..2].copy_from_slice(&[r0 | ((y << 1) & 0x400), y & 0x1FF]);
            g[..2].copy_from_slice(&[g0 | ((y >> 9) & 0x400), (y >> 10) & 0x1FF]);
            b[..2].copy_from_slice(&[b0 | ((y >> 19) & 0x400), (y >> 20) & 0x1FF]);
            11
        }
        0b01011 => {
            r[..2].copy_from_slice(&[r0 | ((y << 1) & 0x400) | ((y << 3) & 0x800), y & 0xFF]);
            g[..2].copy_from_slice(&[g0 | ((y >> 9) & 0x400) | ((y >> 7) & 0x800), (y >> 10) & 0xFF]);
            b[..2].copy_from_slice(&[b0 | ((y >> 19) & 0x400) | ((y >> 17) & 0x800), (y >> 20) & 0xFF]);
            12
        }
        0b01111 => {
            r[..2].copy_from_slice(&[r0 | rev6((y >> 4) & 0x3F), y & 0xF]);
            g[..2].copy_from_slice(&[g0 | rev6((y >> 14) & 0x3F), (y >> 10) & 0xF]);
            b[..2].copy_from_slice(&[b0 | rev6((y >> 24) & 0x3F), (y >> 20) & 0xF]);
            13
        }
        // Reserved modes decode to black.
        _ => return [[0; 3]; 16],
    };
    let two = mode < 10;
    let n = if two { 4 } else { 2 };
    let wb = BITS[0][mode];
    if mode != 9 && mode != 10 {
        for i in 1..n {
            r[i] = transform_inverse(extend_sign(r[i], BITS[1][mode]), r[0], wb);
            g[i] = transform_inverse(extend_sign(g[i], BITS[2][mode]), g[0], wb);
            b[i] = transform_inverse(extend_sign(b[i], BITS[3][mode]), b[0], wb);
        }
    }
    for i in 0..n {
        r[i] = unquantize(r[i], wb);
        g[i] = unquantize(g[i], wb);
        b[i] = unquantize(b[i], wb);
    }
    let mut out = [[0u16; 3]; 16];
    let px = |e: usize, w: u32| [finish(interpolate(r[e], r[e + 1], w)), finish(interpolate(g[e], g[e + 1], w)), finish(interpolate(b[e], b[e + 1], w))];
    if two {
        let part = ((z >> 12) & 0x1F) as usize;
        let subsets = P2[part].as_bytes();
        let anchor = ANCHOR2[part] as usize;
        let mut bits = d2 >> 18;
        for (t, o) in out.iter_mut().enumerate() {
            let fix = t == 0 || t == anchor;
            let nb = if fix { 2 } else { 3 };
            let idx = (bits & ((1 << nb) - 1)) as usize;
            bits >>= nb;
            let s = (subsets[t] - b'0') as usize;
            *o = px(s * 2, W3[idx]);
        }
    } else {
        let mut bits = d2 >> 1;
        for (t, o) in out.iter_mut().enumerate() {
            let nb = if t == 0 { 3 } else { 4 };
            let idx = (bits & ((1 << nb) - 1)) as usize;
            bits >>= nb;
            *o = px(0, W4[idx]);
        }
    }
    out
}

/// Half-float bits → f32.
pub fn half_to_f32(h: u16) -> f32 {
    let e = ((h >> 10) & 0x1F) as u32;
    let m = (h & 0x3FF) as u32;
    let s = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    s * match e {
        0 => m as f32 * 2f32.powi(-24),
        31 => f32::INFINITY,
        _ => f32::from_bits(((e + 112) << 23) | (m << 13)),
    }
}

/// Decodes a `w × h` BC6H image (whole 4×4 blocks; images smaller than a block decode their
/// top-left texels) into linear RGB floats, row-major.
pub fn decode_image(data: &[u8], w: usize, h: usize) -> Vec<[f32; 3]> {
    let (bw, bh) = (w.div_ceil(4), h.div_ceil(4));
    let mut out = vec![[0.0f32; 3]; w * h];
    for by in 0..bh {
        for bx in 0..bw {
            let o = (by * bw + bx) * 16;
            let Some(block) = data.get(o..o + 16) else { return out };
            let texels = decode_block(block.try_into().expect("16 bytes"));
            for (t, px) in texels.iter().enumerate() {
                let (x, y) = (bx * 4 + t % 4, by * 4 + t / 4);
                if x < w && y < h {
                    out[y * w + x] = [half_to_f32(px[0]), half_to_f32(px[1]), half_to_f32(px[2])];
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_conversion() {
        assert_eq!(half_to_f32(0x3C00), 1.0);
        assert_eq!(half_to_f32(0x0000), 0.0);
        assert_eq!(half_to_f32(0x4000), 2.0);
        assert!((half_to_f32(0x3555) - 0.333).abs() < 1e-3);
        assert!(half_to_f32(0x0001) > 0.0);
    }

    /// Mode 11 (one region, 10-bit raw endpoints): endpoints 0 and max with all indices 0
    /// give endpoint 0 everywhere; with index 15 (except the 3-bit anchor) endpoint 1.
    #[test]
    fn mode11_endpoints() {
        // m = 0b00011; r0 = g0 = b0 = 0; r1 = g1 = b1 = 0x3FF (max → unquantised 0xFFFF).
        let mut d1: u64 = 0b00011;
        // y bits start at bit 35 of d1: r1 (10) g1 (10) b1 (10) — 29 bits in d1, the last in d2.
        let y: u64 = 0x3FF | (0x3FF << 10) | (0x3FF << 20);
        d1 |= (y & ((1 << 29) - 1)) << 35;
        let mut d2: u64 = y >> 29;
        let mut b = [0u8; 16];
        b[..8].copy_from_slice(&d1.to_le_bytes());
        b[8..].copy_from_slice(&d2.to_le_bytes());
        let out = decode_block(&b);
        assert_eq!(out[5], [0, 0, 0]);
        // All indices max: anchor 3 bits (7) then 4 bits (15) each.
        d2 |= 0x7 << 1;
        for t in 1..16 {
            d2 |= 0xF << (1 + 3 + (t - 1) * 4);
        }
        b[8..].copy_from_slice(&d2.to_le_bytes());
        let out = decode_block(&b);
        // 0xFFFF × 31/64 = 0x7BFF, the largest finite half.
        assert_eq!(out[7], [0x7BFF; 3]);
        assert_eq!(out[0][0], finish(interpolate(0, 0xFFFF, W4[7])));
    }

    #[test]
    fn reserved_mode_is_black() {
        let mut b = [0xFFu8; 16];
        b[0] = 0b10011;
        assert_eq!(decode_block(&b), [[0; 3]; 16]);
    }
}
