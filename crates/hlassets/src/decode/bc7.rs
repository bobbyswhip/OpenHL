//! BC7 (BPTC) block decoder, integer-exact per the D3D11 / KHR_texture_compression_bptc
//! specification (every conforming decoder produces the same bytes). Used for
//! the non-pass-through paths (per-material bakes of BC7 sources).

/// 2-subset partitions (64 × 16 texel subset indices).
pub(crate) const P2: [&str; 64] = [
    "0011001100110011", "0001000100010001", "0111011101110111", "0001001100110111", "0000000100010011", "0011011101111111", "0001001101111111", "0000000100110111",
    "0000000000010011", "0011011111111111", "0000000101111111", "0000000000010111", "0001011111111111", "0000000011111111", "0000111111111111", "0000000000001111",
    "0000100011101111", "0111000100000000", "0000000010001110", "0111001100010000", "0011000100000000", "0000100011001110", "0000000010001100", "0111001100110001",
    "0011000100010000", "0000100010001100", "0110011001100110", "0011011001101100", "0001011111101000", "0000111111110000", "0111000110001110", "0011100110011100",
    "0101010101010101", "0000111100001111", "0101101001011010", "0011001111001100", "0011110000111100", "0101010110101010", "0110100101101001", "0101101010100101",
    "0111001111001110", "0001001111001000", "0011001001001100", "0011101111011100", "0110100110010110", "0011110011000011", "0110011010011001", "0000011001100000",
    "0100111001000000", "0010011100100000", "0000001001110010", "0000010011100100", "0110110010010011", "0011011011001001", "0110001110011100", "0011100111000110",
    "0110110011001001", "0110001100111001", "0111111010000001", "0001100011100111", "0000111100110011", "0011001111110000", "0010001011101110", "0100010001110111",
];

/// 3-subset partitions.
const P3: [&str; 64] = [
    "0011001102212222", "0001001122112221", "0000200122112211", "0222002200110111", "0000000011221122", "0011001100220022", "0022002211111111", "0011001122112211",
    "0000000011112222", "0000111111112222", "0000111122222222", "0012001200120012", "0112011201120112", "0122012201220122", "0011011211221222", "0011200122002220",
    "0001001101121122", "0111001120012200", "0000112211221122", "0022002200221111", "0111011102220222", "0001000122212221", "0000001101220122", "0000110022102210",
    "0122012200110000", "0012001211222222", "0110122112210110", "0000011012211221", "0022110211020022", "0110011020022222", "0011012201220011", "0000200022112221",
    "0000000211221222", "0222002200120011", "0011001200220222", "0120012001200120", "0000111122220000", "0120120120120120", "0120201212010120", "0011220011220011",
    "0011112222000011", "0101010122222222", "0000000021212121", "0022112200221122", "0022001100220011", "0220122102201221", "0101222222220101", "0000212121212121",
    "0101010101012222", "0222011102220111", "0002111200021112", "0000211221122112", "0222011101110222", "0002111211120002", "0110011001102222", "0000000021122112",
    "0110011022222222", "0022001100110022", "0022112211220022", "0000000000002112", "0002000100020001", "0222122202221222", "0101222222222222", "0111201122012220",
];

pub(crate) const ANCHOR2: [u8; 64] = [
    15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 2, 8, 2, 2, 8, 8, 15, 2, 8, 2, 2, 8, 8, 2, 2, 15, 15, 6, 8, 2, 8, 15, 15, 2, 8, 2, 2, 2, 15, 15, 6, 6, 2,
    6, 8, 15, 15, 2, 2, 15, 15, 15, 15, 15, 2, 2, 15,
];
const ANCHOR3A: [u8; 64] = [
    3, 3, 15, 15, 8, 3, 15, 15, 8, 8, 6, 6, 6, 5, 3, 3, 3, 3, 8, 15, 3, 3, 6, 10, 5, 8, 8, 6, 8, 5, 15, 15, 8, 15, 3, 5, 6, 10, 8, 15, 15, 3, 15, 5, 15, 15, 15, 15, 3, 15, 5,
    5, 5, 8, 5, 10, 5, 10, 8, 13, 15, 12, 3, 3,
];
const ANCHOR3B: [u8; 64] = [
    15, 8, 8, 3, 15, 15, 3, 8, 15, 15, 15, 15, 15, 15, 15, 8, 15, 8, 15, 3, 15, 8, 15, 8, 3, 15, 6, 10, 15, 15, 10, 8, 15, 3, 15, 10, 10, 8, 9, 10, 6, 15, 8, 15, 3, 6, 6,
    8, 15, 3, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 3, 15, 15, 8,
];

const W2: [u32; 4] = [0, 21, 43, 64];
pub(crate) const W3: [u32; 8] = [0, 9, 18, 27, 37, 46, 55, 64];
pub(crate) const W4: [u32; 16] = [0, 4, 9, 13, 17, 21, 26, 30, 34, 38, 43, 47, 51, 55, 60, 64];

struct Mode {
    ns: usize,
    pb: u32,
    rb: u32,
    isb: u32,
    cb: u32,
    ab: u32,
    epb: bool,
    spb: bool,
    ib: u32,
    ib2: u32,
}

const MODES: [Mode; 8] = [
    Mode { ns: 3, pb: 4, rb: 0, isb: 0, cb: 4, ab: 0, epb: true, spb: false, ib: 3, ib2: 0 },
    Mode { ns: 2, pb: 6, rb: 0, isb: 0, cb: 6, ab: 0, epb: false, spb: true, ib: 3, ib2: 0 },
    Mode { ns: 3, pb: 6, rb: 0, isb: 0, cb: 5, ab: 0, epb: false, spb: false, ib: 2, ib2: 0 },
    Mode { ns: 2, pb: 6, rb: 0, isb: 0, cb: 7, ab: 0, epb: true, spb: false, ib: 2, ib2: 0 },
    Mode { ns: 1, pb: 0, rb: 2, isb: 1, cb: 5, ab: 6, epb: false, spb: false, ib: 2, ib2: 3 },
    Mode { ns: 1, pb: 0, rb: 2, isb: 0, cb: 7, ab: 8, epb: false, spb: false, ib: 2, ib2: 2 },
    Mode { ns: 1, pb: 0, rb: 0, isb: 0, cb: 7, ab: 7, epb: true, spb: false, ib: 4, ib2: 0 },
    Mode { ns: 2, pb: 6, rb: 0, isb: 0, cb: 5, ab: 5, epb: true, spb: false, ib: 2, ib2: 0 },
];

struct Bits {
    lo: u64,
    hi: u64,
    pos: u32,
}

impl Bits {
    fn read(&mut self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        let v = if self.pos >= 64 {
            (self.hi >> (self.pos - 64)) as u32
        } else if self.pos + n <= 64 {
            (self.lo >> self.pos) as u32
        } else {
            ((self.lo >> self.pos) | (self.hi << (64 - self.pos))) as u32
        };
        self.pos += n;
        v & ((1u32 << n) - 1)
    }
}

fn weights(bits: u32) -> &'static [u32] {
    match bits {
        2 => &W2,
        3 => &W3,
        _ => &W4,
    }
}

fn subset_of(ns: usize, partition: usize, texel: usize) -> usize {
    match ns {
        2 => (P2[partition].as_bytes()[texel] - b'0') as usize,
        3 => (P3[partition].as_bytes()[texel] - b'0') as usize,
        _ => 0,
    }
}

fn is_anchor(ns: usize, partition: usize, texel: usize) -> bool {
    texel == 0
        || match ns {
            2 => texel == ANCHOR2[partition] as usize,
            3 => texel == ANCHOR3A[partition] as usize || texel == ANCHOR3B[partition] as usize,
            _ => false,
        }
}

/// Decodes one 16-byte block into 16 RGBA texels (row-major).
pub fn decode_block(b: &[u8; 16]) -> [[u8; 4]; 16] {
    let mode = b[0].trailing_zeros() as usize;
    if mode >= 8 {
        return [[0; 4]; 16];
    }
    let m = &MODES[mode];
    let mut r = Bits { lo: u64::from_le_bytes(b[..8].try_into().unwrap()), hi: u64::from_le_bytes(b[8..].try_into().unwrap()), pos: mode as u32 + 1 };
    let partition = r.read(m.pb) as usize;
    let rotation = r.read(m.rb);
    let idx_mode = r.read(m.isb);
    // Endpoints [subset][endpoint][channel] as raw values.
    let mut ep = [[[0u32; 4]; 2]; 3];
    for c in 0..3 {
        for s in ep.iter_mut().take(m.ns) {
            for e in s.iter_mut() {
                e[c] = r.read(m.cb);
            }
        }
    }
    for s in ep.iter_mut().take(m.ns) {
        for e in s.iter_mut() {
            e[3] = if m.ab > 0 { r.read(m.ab) } else { 255 };
        }
    }
    let (mut cbits, mut abits) = (m.cb, m.ab);
    if m.epb {
        for s in ep.iter_mut().take(m.ns) {
            for e in s.iter_mut() {
                let p = r.read(1);
                for (c, v) in e.iter_mut().enumerate() {
                    if c < 3 || m.ab > 0 {
                        *v = (*v << 1) | p;
                    }
                }
            }
        }
        cbits += 1;
        if m.ab > 0 {
            abits += 1;
        }
    } else if m.spb {
        for s in ep.iter_mut().take(m.ns) {
            let p = r.read(1);
            for e in s.iter_mut() {
                for (c, v) in e.iter_mut().enumerate() {
                    if c < 3 || m.ab > 0 {
                        *v = (*v << 1) | p;
                    }
                }
            }
        }
        cbits += 1;
        if m.ab > 0 {
            abits += 1;
        }
    }
    let expand = |v: u32, bits: u32| -> u32 { (v << (8 - bits)) | (v >> (2 * bits - 8)) };
    for s in ep.iter_mut().take(m.ns) {
        for e in s.iter_mut() {
            for (c, v) in e.iter_mut().enumerate() {
                if c < 3 {
                    *v = expand(*v, cbits);
                } else if m.ab > 0 {
                    *v = expand(*v, abits);
                }
            }
        }
    }
    // Indices.
    let mut idx1 = [0u32; 16];
    for (t, i) in idx1.iter_mut().enumerate() {
        let n = if is_anchor(m.ns, partition, t) { m.ib - 1 } else { m.ib };
        *i = r.read(n);
    }
    let mut idx2 = [0u32; 16];
    if m.ib2 > 0 {
        for (t, i) in idx2.iter_mut().enumerate() {
            let n = if t == 0 { m.ib2 - 1 } else { m.ib2 };
            *i = r.read(n);
        }
    }
    let mut out = [[0u8; 4]; 16];
    for t in 0..16 {
        let s = subset_of(m.ns, partition, t);
        let (e0, e1) = (ep[s][0], ep[s][1]);
        let interp = |a: u32, b: u32, w: u32| ((64 - w) * a + w * b + 32) >> 6;
        let (ci, cb, ai, ab) = if m.ib2 == 0 {
            (idx1[t], m.ib, idx1[t], m.ib)
        } else if idx_mode == 0 {
            (idx1[t], m.ib, idx2[t], m.ib2)
        } else {
            (idx2[t], m.ib2, idx1[t], m.ib)
        };
        let wc = weights(cb)[ci as usize];
        let wa = weights(ab)[ai as usize];
        let mut px = [interp(e0[0], e1[0], wc), interp(e0[1], e1[1], wc), interp(e0[2], e1[2], wc), if m.ab > 0 { interp(e0[3], e1[3], wa) } else { 255 }];
        match rotation {
            1 => px.swap(0, 3),
            2 => px.swap(1, 3),
            3 => px.swap(2, 3),
            _ => {}
        }
        out[t] = [px[0] as u8, px[1] as u8, px[2] as u8, px[3] as u8];
    }
    out
}

/// Table consistency problems (empty = fine); run by `openhl assets selftest`.
pub fn self_check() -> Vec<String> {
    let mut bad = vec![];
    for (i, p) in P2.iter().enumerate() {
        if p.len() != 16 || p.as_bytes()[ANCHOR2[i] as usize] != b'1' {
            bad.push(format!("P2[{i}]"));
        }
    }
    for (i, p) in P3.iter().enumerate() {
        if p.len() != 16 || p.as_bytes()[ANCHOR3A[i] as usize] != b'1' || p.as_bytes()[ANCHOR3B[i] as usize] != b'2' {
            bad.push(format!("P3[{i}]"));
        }
    }
    bad
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_are_well_formed() {
        assert!(self_check().is_empty(), "{:?}", self_check());
        for p in P2 {
            assert_eq!(p.len(), 16);
            assert!(p.bytes().all(|c| c == b'0' || c == b'1'));
            assert_eq!(p.as_bytes()[0], b'0');
        }
        for (i, p) in P3.iter().enumerate() {
            assert_eq!(p.len(), 16);
            assert_eq!(p.as_bytes()[ANCHOR3A[i] as usize], b'1', "P3[{i}] anchor A");
            assert_eq!(p.as_bytes()[ANCHOR3B[i] as usize], b'2', "P3[{i}] anchor B");
        }
        for (i, p) in P2.iter().enumerate() {
            assert_eq!(p.as_bytes()[ANCHOR2[i] as usize], b'1', "P2[{i}] anchor");
        }
    }

    #[test]
    fn mode6_solid_block() {
        // Mode 6 (bit 6 set): endpoints all 127 (7 bits) + p-bit 1 → 255; indices 0.
        let mut b = [0u8; 16];
        let mut bits: u128 = 1 << 6;
        let mut pos = 7;
        for _ in 0..8 {
            bits |= 127u128 << pos;
            pos += 7;
        }
        bits |= 1u128 << pos; // p0
        bits |= 1u128 << (pos + 1); // p1
        b.copy_from_slice(&bits.to_le_bytes());
        let px = decode_block(&b);
        assert!(px.iter().all(|p| *p == [255, 255, 255, 255]));
    }
}
