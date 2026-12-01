//! Block-compression helpers, ported from hlconv's `Bcn.cs` so repacked
//! variants are byte-identical: lossless BC1 channel permutation, BC3-alpha ↔
//! BC4 copies, hlconv's BC1/BC4 encoders and box-filter mip chain; plus
//! BC1/BC3/BC4/BC5 decoders for the (rare) non-lossless fallback.

/// RGBA8 image, straight alpha.
#[derive(Clone, Debug)]
pub struct Rgba {
    pub w: u32,
    pub h: u32,
    pub d: Vec<u8>,
}

impl Rgba {
    pub fn new(w: u32, h: u32) -> Rgba {
        Rgba { w, h, d: vec![0; (w * h * 4) as usize] }
    }
}

/// sRGB ↔ linear LUTs matching hlconv's `Srgb` (and the client's former bakes).
pub mod srgb {
    use std::sync::OnceLock;
    pub fn to_linear() -> &'static [f32; 256] {
        static T: OnceLock<[f32; 256]> = OnceLock::new();
        T.get_or_init(|| {
            let mut t = [0f32; 256];
            for (i, v) in t.iter_mut().enumerate() {
                let c = i as f32 / 255.0;
                *v = if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) };
            }
            t
        })
    }
    fn enc() -> &'static [u8; 4096] {
        static T: OnceLock<[u8; 4096]> = OnceLock::new();
        T.get_or_init(|| {
            let mut t = [0u8; 4096];
            for (i, v) in t.iter_mut().enumerate() {
                let l = i as f32 / 4095.0;
                let s = if l <= 0.003_130_8 { l * 12.92 } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 };
                *v = (s * 255.0 + 0.5) as u8;
            }
            t
        })
    }
    pub fn byte(linear: f32) -> u8 {
        enc()[(linear.clamp(0.0, 1.0) * 4095.0 + 0.5) as usize]
    }
}

/// One box-filtered level down (sRGB colour averaged in linear), as hlconv's `Half`.
pub fn half(s: &Rgba, srgb_color: bool) -> Rgba {
    let (nw, nh) = ((s.w / 2).max(1), (s.h / 2).max(1));
    let mut o = Rgba::new(nw, nh);
    let lut = srgb::to_linear();
    for y in 0..nh {
        for x in 0..nw {
            let mut acc = [0f32; 4];
            for k in 0..4u32 {
                let sx = (x * 2 + (k & 1)).min(s.w - 1);
                let sy = (y * 2 + (k >> 1)).min(s.h - 1);
                let i = ((sy * s.w + sx) * 4) as usize;
                for (c, a) in acc.iter_mut().enumerate() {
                    let b = s.d[i + c];
                    *a += if srgb_color && c < 3 { lut[b as usize] } else { b as f32 / 255.0 };
                }
            }
            let oi = ((y * nw + x) * 4) as usize;
            for (c, a) in acc.iter().enumerate() {
                let a = a * 0.25;
                o.d[oi + c] = if srgb_color && c < 3 { srgb::byte(a) } else { (a * 255.0 + 0.5) as u8 };
            }
        }
    }
    o
}

/// Full chain down to 1x1 (level 0 = input).
pub fn mips(top: Rgba, srgb_color: bool) -> Vec<Rgba> {
    let mut l = vec![top];
    while l.last().unwrap().w > 1 || l.last().unwrap().h > 1 {
        let n = half(l.last().unwrap(), srgb_color);
        l.push(n);
    }
    l
}

// ------------------------------------------------------------------ lossless repacks

/// Destination channel source: 0/1/2 = source R/G/B, or a constant.
#[derive(Clone, Copy, Debug)]
pub enum Src {
    Ch(usize),
    Const(u8),
}

fn expand565(c: u16) -> (i32, i32, i32) {
    let (r5, g6, b5) = (((c >> 11) & 31) as i32, ((c >> 5) & 63) as i32, (c & 31) as i32);
    ((r5 << 3) | (r5 >> 2), (g6 << 2) | (g6 >> 4), (b5 << 3) | (b5 >> 2))
}

fn pack565(r: i32, g: i32, b: i32) -> u16 {
    ((((r * 31 + 127) / 255) << 11) | (((g * 63 + 127) / 255) << 5) | ((b * 31 + 127) / 255)) as u16
}

fn permute(c: u16, r: Src, g: Src, b: Src) -> u16 {
    let e = expand565(c);
    let pick = |s: Src| match s {
        Src::Ch(0) => e.0,
        Src::Ch(1) => e.1,
        Src::Ch(2) => e.2,
        Src::Ch(_) => 0,
        Src::Const(v) => v as i32,
    };
    pack565(pick(r), pick(g), pick(b))
}

/// BC1 (8-byte blocks) or BC3 (16, colour at +8) level → BC1 with channels
/// permuted; indices kept, endpoint order fixed up (hlconv `PermuteBc1`).
pub fn permute_bc1(src: &[u8], block_bytes: usize, r: Src, g: Src, b: Src) -> Vec<u8> {
    let bc3 = block_bytes == 16;
    let color_off = if bc3 { 8 } else { 0 };
    let n = src.len() / block_bytes;
    let mut dst = vec![0u8; n * 8];
    for i in 0..n {
        let s = &src[i * block_bytes + color_off..i * block_bytes + color_off + 8];
        let c0 = u16::from_le_bytes([s[0], s[1]]);
        let c1 = u16::from_le_bytes([s[2], s[3]]);
        let mut idx = u32::from_le_bytes([s[4], s[5], s[6], s[7]]);
        let (mut n0, mut n1) = (permute(c0, r, g, b), permute(c1, r, g, b));
        let four = bc3 || c0 > c1;
        if four {
            if n0 < n1 {
                std::mem::swap(&mut n0, &mut n1);
                idx ^= 0x5555_5555;
            } else if n0 == n1 {
                idx = 0;
            }
        } else if n0 > n1 {
            std::mem::swap(&mut n0, &mut n1);
            idx ^= !(idx >> 1) & 0x5555_5555;
        }
        let d = &mut dst[i * 8..i * 8 + 8];
        d[0..2].copy_from_slice(&n0.to_le_bytes());
        d[2..4].copy_from_slice(&n1.to_le_bytes());
        d[4..8].copy_from_slice(&idx.to_le_bytes());
    }
    dst
}

/// The alpha blocks of a BC3 level (bit-identical BC4 blocks).
pub fn bc3_alpha_as_bc4(src: &[u8]) -> Vec<u8> {
    let n = src.len() / 16;
    let mut dst = vec![0u8; n * 8];
    for i in 0..n {
        dst[i * 8..i * 8 + 8].copy_from_slice(&src[i * 16..i * 16 + 8]);
    }
    dst
}

/// BC3 level with the given BC4 blocks as alpha and constant white colour.
pub fn bc4_as_bc3_alpha_white(bc4: &[u8]) -> Vec<u8> {
    let n = bc4.len() / 8;
    let mut dst = vec![0u8; n * 16];
    for i in 0..n {
        dst[i * 16..i * 16 + 8].copy_from_slice(&bc4[i * 8..i * 8 + 8]);
        dst[i * 16 + 8..i * 16 + 12].copy_from_slice(&[0xFF; 4]);
    }
    dst
}

// ------------------------------------------------------------------ encoders (hlconv)

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Bc1,
    Bc3,
    Bc4R,
}

/// Encodes one RGBA8 level (hlconv `Bcn.Encode`).
pub fn encode(img: &Rgba, kind: Kind) -> Vec<u8> {
    let bx = img.w.div_ceil(4).max(1);
    let by = img.h.div_ceil(4).max(1);
    let bytes = if kind == Kind::Bc3 { 16 } else { 8 };
    let mut dst = vec![0u8; (bx * by) as usize * bytes];
    let mut px = [0u8; 64];
    let mut ch = [0u8; 16];
    for y in 0..by {
        for x in 0..bx {
            for i in 0..16u32 {
                let sx = (x * 4 + (i & 3)).min(img.w - 1);
                let sy = (y * 4 + (i >> 2)).min(img.h - 1);
                let si = ((sy * img.w + sx) * 4) as usize;
                px[i as usize * 4..i as usize * 4 + 4].copy_from_slice(&img.d[si..si + 4]);
            }
            let o = ((y * bx + x) as usize) * bytes;
            let out = &mut dst[o..o + bytes];
            match kind {
                Kind::Bc1 => bc1_block(&px, out),
                Kind::Bc3 => {
                    for i in 0..16 {
                        ch[i] = px[i * 4 + 3];
                    }
                    bc4_block(&ch, &mut out[..8]);
                    bc1_block(&px, &mut out[8..]);
                }
                Kind::Bc4R => {
                    for i in 0..16 {
                        ch[i] = px[i * 4];
                    }
                    bc4_block(&ch, out);
                }
            }
        }
    }
    dst
}

fn bc4_block(v: &[u8; 16], o: &mut [u8]) {
    let (mut lo, mut hi) = (255u8, 0u8);
    for &x in v {
        lo = lo.min(x);
        hi = hi.max(x);
    }
    o[0] = hi;
    o[1] = lo;
    let mut bits: u64 = 0;
    if hi > lo {
        let mut pal = [0i32; 8];
        pal[0] = hi as i32;
        pal[1] = lo as i32;
        for k in 1..=6 {
            pal[k + 1] = ((7 - k as i32) * hi as i32 + k as i32 * lo as i32) / 7;
        }
        for (i, &x) in v.iter().enumerate() {
            let (mut best, mut best_err) = (0u64, i32::MAX);
            for (p, &pv) in pal.iter().enumerate() {
                let e = (pv - x as i32).abs();
                if e < best_err {
                    best_err = e;
                    best = p as u64;
                }
            }
            bits |= best << (3 * i);
        }
    }
    for i in 0..6 {
        o[2 + i] = (bits >> (8 * i)) as u8;
    }
}

fn quant(r: f32, g: f32, b: f32) -> u16 {
    pack565((r + 0.5).clamp(0.0, 255.0) as i32, (g + 0.5).clamp(0.0, 255.0) as i32, (b + 0.5).clamp(0.0, 255.0) as i32)
}

fn fit(p: &[f32; 48], c0: u16, c1: u16, idx: &mut [u8; 16]) -> f32 {
    let a = expand565(c0);
    let b = expand565(c1);
    let pal = [
        [a.0 as f32, a.1 as f32, a.2 as f32],
        [b.0 as f32, b.1 as f32, b.2 as f32],
        [((2 * a.0 + b.0) / 3) as f32, ((2 * a.1 + b.1) / 3) as f32, ((2 * a.2 + b.2) / 3) as f32],
        [((a.0 + 2 * b.0) / 3) as f32, ((a.1 + 2 * b.1) / 3) as f32, ((a.2 + 2 * b.2) / 3) as f32],
    ];
    let mut total = 0f32;
    for i in 0..16 {
        let (mut best, mut bi) = (f32::MAX, 0u8);
        for (k, c) in pal.iter().enumerate() {
            let (dr, dg, db) = (p[i * 3] - c[0], p[i * 3 + 1] - c[1], p[i * 3 + 2] - c[2]);
            let e = dr * dr + dg * dg + db * db;
            if e < best {
                best = e;
                bi = k as u8;
            }
        }
        idx[i] = bi;
        total += best;
    }
    total
}

fn least_squares(p: &[f32; 48], idx: &[u8; 16]) -> Option<(u16, u16)> {
    let w0 = [1f32, 0.0, 2.0 / 3.0, 1.0 / 3.0];
    let (mut aa, mut ab, mut bb) = (0f32, 0f32, 0f32);
    let (mut ar, mut ag, mut abl, mut br, mut bg, mut bbl) = (0f32, 0f32, 0f32, 0f32, 0f32, 0f32);
    for i in 0..16 {
        let a = w0[idx[i] as usize];
        let b = 1.0 - a;
        aa += a * a;
        ab += a * b;
        bb += b * b;
        ar += a * p[i * 3];
        ag += a * p[i * 3 + 1];
        abl += a * p[i * 3 + 2];
        br += b * p[i * 3];
        bg += b * p[i * 3 + 1];
        bbl += b * p[i * 3 + 2];
    }
    let det = aa * bb - ab * ab;
    if det.abs() < 1e-6 {
        return None;
    }
    let f = 1.0 / det;
    Some((
        quant((ar * bb - br * ab) * f, (ag * bb - bg * ab) * f, (abl * bb - bbl * ab) * f),
        quant((br * aa - ar * ab) * f, (bg * aa - ag * ab) * f, (bbl * aa - abl * ab) * f),
    ))
}

fn bc1_block(px: &[u8; 64], o: &mut [u8]) {
    let mut p = [0f32; 48];
    let (mut mr, mut mg, mut mb) = (0f32, 0f32, 0f32);
    for i in 0..16 {
        p[i * 3] = px[i * 4] as f32;
        p[i * 3 + 1] = px[i * 4 + 1] as f32;
        p[i * 3 + 2] = px[i * 4 + 2] as f32;
        mr += p[i * 3];
        mg += p[i * 3 + 1];
        mb += p[i * 3 + 2];
    }
    mr /= 16.0;
    mg /= 16.0;
    mb /= 16.0;
    let (mut crr, mut crg, mut crb, mut cgg, mut cgb, mut cbb) = (0f32, 0f32, 0f32, 0f32, 0f32, 0f32);
    for i in 0..16 {
        let (r, g, b) = (p[i * 3] - mr, p[i * 3 + 1] - mg, p[i * 3 + 2] - mb);
        crr += r * r;
        crg += r * g;
        crb += r * b;
        cgg += g * g;
        cgb += g * b;
        cbb += b * b;
    }
    let (mut ar, mut ag, mut ab) = (1f32, 1f32, 1f32);
    for _ in 0..8 {
        let nr = crr * ar + crg * ag + crb * ab;
        let ng = crg * ar + cgg * ag + cgb * ab;
        let nb = crb * ar + cgb * ag + cbb * ab;
        let len = (nr * nr + ng * ng + nb * nb).sqrt();
        if len < 1e-6 {
            break;
        }
        ar = nr / len;
        ag = ng / len;
        ab = nb / len;
    }
    let (mut tmin, mut tmax) = (f32::MAX, f32::MIN);
    for i in 0..16 {
        let t = (p[i * 3] - mr) * ar + (p[i * 3 + 1] - mg) * ag + (p[i * 3 + 2] - mb) * ab;
        tmin = tmin.min(t);
        tmax = tmax.max(t);
    }
    let e0 = quant(mr + ar * tmax, mg + ag * tmax, mb + ab * tmax);
    let e1 = quant(mr + ar * tmin, mg + ag * tmin, mb + ab * tmin);
    let mut idx = [0u8; 16];
    let mut best_idx;
    let mut best_err = fit(&p, e0, e1, &mut idx);
    best_idx = idx;
    let (mut b0, mut b1) = (e0, e1);
    for _ in 0..2 {
        let Some((n0, n1)) = least_squares(&p, &idx) else { break };
        let err = fit(&p, n0, n1, &mut idx);
        if err >= best_err {
            break;
        }
        best_err = err;
        best_idx = idx;
        b0 = n0;
        b1 = n1;
    }
    let mut bits = 0u32;
    if b0 != b1 {
        let swap = b0 < b1;
        if swap {
            std::mem::swap(&mut b0, &mut b1);
        }
        for (i, &v) in best_idx.iter().enumerate() {
            let v = v as u32 ^ swap as u32;
            bits |= v << (2 * i);
        }
    }
    o[0..2].copy_from_slice(&b0.to_le_bytes());
    o[2..4].copy_from_slice(&b1.to_le_bytes());
    o[4..8].copy_from_slice(&bits.to_le_bytes());
}

// ------------------------------------------------------------------ decoders

// Decoders follow bcdec's integer rules (what AssetRipper.TextureDecoder, and so
// hlconv's decoded paths, use): exact-rounding 565 expansion and "+1" biased
// interpolation. Verified byte-exact against hlconv on BC4 masks (imposter bakes).

fn expand565_bcdec(c: u16) -> (i32, i32, i32) {
    let (r, g, b) = (((c >> 11) & 31) as i32, ((c >> 5) & 63) as i32, (c & 31) as i32);
    ((r * 527 + 23) >> 6, (g * 259 + 33) >> 6, (b * 527 + 23) >> 6)
}

fn decode_color_block(b: &[u8], out: &mut [[u8; 4]; 16], force_four: bool) {
    let c0 = u16::from_le_bytes([b[0], b[1]]);
    let c1 = u16::from_le_bytes([b[2], b[3]]);
    let e0 = expand565_bcdec(c0);
    let e1 = expand565_bcdec(c1);
    let mut pal = [[e0.0, e0.1, e0.2, 255], [e1.0, e1.1, e1.2, 255], [0; 4], [0; 4]];
    if force_four || c0 > c1 {
        pal[2] = [(2 * e0.0 + e1.0 + 1) / 3, (2 * e0.1 + e1.1 + 1) / 3, (2 * e0.2 + e1.2 + 1) / 3, 255];
        pal[3] = [(e0.0 + 2 * e1.0 + 1) / 3, (e0.1 + 2 * e1.1 + 1) / 3, (e0.2 + 2 * e1.2 + 1) / 3, 255];
    } else {
        pal[2] = [(e0.0 + e1.0 + 1) >> 1, (e0.1 + e1.1 + 1) >> 1, (e0.2 + e1.2 + 1) >> 1, 255];
        pal[3] = [0, 0, 0, 0];
    }
    let idx = u32::from_le_bytes([b[4], b[5], b[6], b[7]]);
    for (i, px) in out.iter_mut().enumerate() {
        let c = pal[((idx >> (2 * i)) & 3) as usize];
        *px = [c[0] as u8, c[1] as u8, c[2] as u8, c[3] as u8];
    }
}

/// Experiment switch for single-channel block decoding (0 = spec, 1 = always 8-value, 2 = float rounding).
/// BC3-alpha / BC4 / BC5 channel block (bcdec rules: `+1` biased interpolation).
fn decode_alpha_block(b: &[u8], out: &mut [u8; 16]) {
    let (a0, a1) = (b[0] as i32, b[1] as i32);
    let mut pal = [a0, a1, 0, 0, 0, 0, 0, 0];
    if a0 > a1 {
        for k in 1..=6 {
            pal[k + 1] = ((7 - k as i32) * a0 + k as i32 * a1 + 1) / 7;
        }
    } else {
        for k in 1..=4 {
            pal[k + 1] = ((5 - k as i32) * a0 + k as i32 * a1 + 1) / 5;
        }
        pal[6] = 0;
        pal[7] = 255;
    }
    let mut bits = 0u64;
    for i in 0..6 {
        bits |= (b[2 + i] as u64) << (8 * i);
    }
    for (i, a) in out.iter_mut().enumerate() {
        *a = pal[((bits >> (3 * i)) & 7) as usize] as u8;
    }
}

/// Decodes a BC1/BC3/BC4/BC5 level (or raw BGRA8/RGBA8/G8) to RGBA8. `None` for other formats.
pub fn decode_level(pixel_format: &str, w: u32, h: u32, data: &[u8]) -> Option<Rgba> {
    let mut img = Rgba::new(w, h);
    let put = |img: &mut Rgba, x: u32, y: u32, c: [u8; 4]| {
        if x < img.w && y < img.h {
            let i = ((y * img.w + x) * 4) as usize;
            img.d[i..i + 4].copy_from_slice(&c);
        }
    };
    match pixel_format {
        "PF_DXT1" | "PF_DXT5" | "PF_BC4" | "PF_BC5" => {
            let bs = if pixel_format == "PF_DXT1" || pixel_format == "PF_BC4" { 8 } else { 16 };
            let (bx, by) = (w.div_ceil(4), h.div_ceil(4));
            if data.len() < (bx * by) as usize * bs {
                return None;
            }
            for yb in 0..by {
                for xb in 0..bx {
                    let b = &data[((yb * bx + xb) as usize) * bs..][..bs];
                    let mut px = [[0u8; 4]; 16];
                    match pixel_format {
                        "PF_DXT1" => decode_color_block(b, &mut px, false),
                        "PF_DXT5" => {
                            decode_color_block(&b[8..], &mut px, true);
                            let mut a = [0u8; 16];
                            decode_alpha_block(&b[..8], &mut a);
                            for (p, a) in px.iter_mut().zip(a) {
                                p[3] = a;
                            }
                        }
                        "PF_BC4" => {
                            let mut a = [0u8; 16];
                            decode_alpha_block(b, &mut a);
                            for (p, a) in px.iter_mut().zip(a) {
                                *p = [a, a, a, 255];
                            }
                        }
                        _ => {
                            let (mut r, mut g) = ([0u8; 16], [0u8; 16]);
                            decode_alpha_block(&b[..8], &mut r);
                            decode_alpha_block(&b[8..], &mut g);
                            for i in 0..16 {
                                px[i] = [r[i], g[i], 0, 255];
                            }
                        }
                    }
                    for (i, c) in px.iter().enumerate() {
                        put(&mut img, xb * 4 + (i as u32 & 3), yb * 4 + (i as u32 >> 2), *c);
                    }
                }
            }
        }
        "PF_BC7" => {
            let (bx, by) = (w.div_ceil(4), h.div_ceil(4));
            if data.len() < (bx * by) as usize * 16 {
                return None;
            }
            for yb in 0..by {
                for xb in 0..bx {
                    let o = ((yb * bx + xb) as usize) * 16;
                    let px = super::bc7::decode_block(data[o..o + 16].try_into().unwrap());
                    for (i, c) in px.iter().enumerate() {
                        put(&mut img, xb * 4 + (i as u32 & 3), yb * 4 + (i as u32 >> 2), *c);
                    }
                }
            }
        }
        "PF_B8G8R8A8" | "PF_R8G8B8A8" => {
            let n = (w * h) as usize;
            if data.len() < n * 4 {
                return None;
            }
            for i in 0..n {
                let s = &data[i * 4..i * 4 + 4];
                img.d[i * 4..i * 4 + 4].copy_from_slice(&if pixel_format == "PF_B8G8R8A8" { [s[2], s[1], s[0], s[3]] } else { [s[0], s[1], s[2], s[3]] });
            }
        }
        "PF_G8" | "PF_R8" | "PF_L8" => {
            let n = (w * h) as usize;
            if data.len() < n {
                return None;
            }
            for (px, &g) in img.d.as_chunks_mut::<4>().0.iter_mut().zip(&data[..n]) {
                *px = [g, g, g, 255];
            }
        }
        "PF_FloatRGBA" => {
            // Half-float RGBA (curve atlases, HDR data): clamped to 0..1, linear → sRGB 8-bit.
            let n = (w * h) as usize;
            if data.len() < n * 8 {
                return None;
            }
            for i in 0..n {
                let mut c = [0u8; 4];
                for (k, v) in c.iter_mut().enumerate() {
                    let f = half_to_f32(u16::from_le_bytes([data[i * 8 + k * 2], data[i * 8 + k * 2 + 1]])).clamp(0.0, 1.0);
                    let e = if k < 3 { linear_to_srgb(f) } else { f };
                    *v = (e * 255.0 + 0.5) as u8;
                }
                img.d[i * 4..i * 4 + 4].copy_from_slice(&c);
            }
        }
        _ => return None,
    }
    Some(img)
}

/// IEEE 754 half → f32.
pub fn half_to_f32(h: u16) -> f32 {
    let s = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let e = ((h >> 10) & 0x1f) as i32;
    let m = (h & 0x3ff) as f32;
    match e {
        0 => s * m * 2f32.powi(-24),
        31 => {
            if m == 0.0 {
                s * f32::INFINITY
            } else {
                f32::NAN
            }
        }
        _ => s * (1.0 + m / 1024.0) * 2f32.powi(e - 15),
    }
}

fn linear_to_srgb(x: f32) -> f32 {
    if x <= 0.003_130_8 { x * 12.92 } else { 1.055 * x.powf(1.0 / 2.4) - 0.055 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_floats() {
        assert_eq!(half_to_f32(0x3c00), 1.0);
        assert_eq!(half_to_f32(0xc000), -2.0);
        assert_eq!(half_to_f32(0x0000), 0.0);
        assert!((half_to_f32(0x3555) - 0.333_25).abs() < 1e-4);
        let px = decode_level("PF_FloatRGBA", 1, 1, &[0x00, 0x3c, 0x00, 0x00, 0x00, 0x00, 0x00, 0x3c]).unwrap();
        assert_eq!(px.d, vec![255, 0, 0, 255]);
    }

    #[test]
    fn permute_swap_rb_is_lossless() {
        // One BC1 block: c0 = pure red, c1 = pure blue, 4-colour mode.
        let c0 = pack565(255, 0, 0);
        let c1 = pack565(0, 0, 255);
        let mut b = vec![];
        b.extend_from_slice(&c0.to_le_bytes());
        b.extend_from_slice(&c1.to_le_bytes());
        b.extend_from_slice(&0x1B1B_1B1Bu32.to_le_bytes());
        let swapped = permute_bc1(&b, 8, Src::Ch(2), Src::Ch(1), Src::Ch(0));
        let back = permute_bc1(&swapped, 8, Src::Ch(2), Src::Ch(1), Src::Ch(0));
        let a = decode_level("PF_DXT1", 4, 4, &b).unwrap();
        let z = decode_level("PF_DXT1", 4, 4, &back).unwrap();
        assert_eq!(a.d, z.d);
    }

    #[test]
    fn bc4_roundtrip_constant() {
        let img = Rgba { w: 4, h: 4, d: [77u8, 0, 0, 255].repeat(16) };
        let enc = encode(&img, Kind::Bc4R);
        let dec = decode_level("PF_BC4", 4, 4, &enc).unwrap();
        assert!(dec.d.chunks(4).all(|p| p[0] == 77));
    }

    #[test]
    fn mip_chain_reaches_1x1() {
        let m = mips(Rgba::new(8, 2), true);
        assert_eq!(m.len(), 4);
        assert_eq!((m[3].w, m[3].h), (1, 1));
    }
}
