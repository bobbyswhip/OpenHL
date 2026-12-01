// SPDX-License-Identifier: AGPL-3.0-or-later
//! Test-side generators: every input is built here at test time (no committed binaries).
#![allow(dead_code)]

use serde_json::{Value, json};

// ---------------------------------------------------------------------------------------------
// Seeded RNG (no dependency)

pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed ^ 0x9E37_79B9_7F4A_7C15)
    }
    pub fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    pub fn below(&mut self, n: usize) -> usize {
        if n == 0 { 0 } else { (self.next() % n as u64) as usize }
    }
    pub fn byte(&mut self) -> u8 {
        self.next() as u8
    }
}

/// One random mutation: flip, overwrite, insert, delete, truncate, duplicate a span, or set an
/// "interesting" value (0, 0xFF, 0x7F, 0x80) at a random position.
pub fn mutate(rng: &mut Rng, input: &[u8]) -> Vec<u8> {
    let mut v = input.to_vec();
    let rounds = 1 + rng.below(4);
    for _ in 0..rounds {
        if v.is_empty() {
            v.push(rng.byte());
            continue;
        }
        let at = rng.below(v.len());
        match rng.below(8) {
            0 => v[at] ^= 1 << rng.below(8),
            1 => v[at] = rng.byte(),
            2 => v.insert(at, rng.byte()),
            3 => {
                v.remove(at);
            }
            4 => v.truncate(at),
            5 => {
                let len = 1 + rng.below(16.min(v.len() - at));
                let span: Vec<u8> = v[at..at + len].to_vec();
                let to = rng.below(v.len());
                v.splice(to..to, span);
            }
            6 => {
                let vals = [0u8, 0xFF, 0x7F, 0x80, 1];
                let n = 1 + rng.below(4);
                for k in 0..n {
                    if let Some(b) = v.get_mut(at + k) {
                        *b = vals[rng.below(vals.len())];
                    }
                }
            }
            _ => {
                let n = 1 + rng.below(8);
                for _ in 0..n {
                    v.push(rng.byte());
                }
            }
        }
    }
    v
}

// ---------------------------------------------------------------------------------------------
// CRCs (independent re-implementations, bitwise)

pub fn crc_png(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c ^= u32::from(b);
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    c ^ 0xFFFF_FFFF
}

pub fn crc_ogg(data: &[u8]) -> u32 {
    let mut c = 0u32;
    for &b in data {
        c ^= u32::from(b) << 24;
        for _ in 0..8 {
            c = if c & 0x8000_0000 != 0 { (c << 1) ^ 0x04C1_1DB7 } else { c << 1 };
        }
    }
    c
}

// ---------------------------------------------------------------------------------------------
// PNG

pub const PNG_SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];

pub fn chunk(ty: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(12 + data.len());
    v.extend_from_slice(&(data.len() as u32).to_be_bytes());
    v.extend_from_slice(ty);
    v.extend_from_slice(data);
    let mut c = ty.to_vec();
    c.extend_from_slice(data);
    v.extend_from_slice(&crc_png(&c).to_be_bytes());
    v
}

pub fn ihdr(w: u32, h: u32, depth: u8, color: u8, interlace: u8) -> Vec<u8> {
    let mut d = Vec::new();
    d.extend_from_slice(&w.to_be_bytes());
    d.extend_from_slice(&h.to_be_bytes());
    d.extend_from_slice(&[depth, color, 0, 0, interlace]);
    chunk(b"IHDR", &d)
}

/// zlib stream of stored (uncompressed) deflate blocks.
pub fn zlib_stored(raw: &[u8]) -> Vec<u8> {
    let mut v = vec![0x78, 0x01];
    let mut chunks = raw.chunks(65535).peekable();
    if raw.is_empty() {
        v.extend_from_slice(&[1, 0, 0, 0xFF, 0xFF]);
    }
    while let Some(c) = chunks.next() {
        let last = chunks.peek().is_none();
        v.push(u8::from(last));
        v.extend_from_slice(&(c.len() as u16).to_le_bytes());
        v.extend_from_slice(&(!(c.len() as u16)).to_le_bytes());
        v.extend_from_slice(c);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &x in raw {
        a = (a + u32::from(x)) % 65521;
        b = (b + a) % 65521;
    }
    v.extend_from_slice(&((b << 16) | a).to_be_bytes());
    v
}

/// A PNG through the `png` crate's encoder (any colour type / depth).
pub fn png_encode(w: u32, h: u32, color: png::ColorType, depth: png::BitDepth, data: &[u8], palette: Option<&[u8]>, trns: Option<&[u8]>) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut e = png::Encoder::new(&mut out, w, h);
        e.set_color(color);
        e.set_depth(depth);
        if let Some(p) = palette {
            e.set_palette(p.to_vec());
        }
        if let Some(t) = trns {
            e.set_trns(t.to_vec());
        }
        let mut wr = e.write_header().unwrap();
        wr.write_image_data(data).unwrap();
        wr.finish().unwrap();
    }
    out
}

pub fn rgba_pattern(w: u32, h: u32) -> Vec<u8> {
    let mut v = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            v.extend_from_slice(&[(x * 16) as u8, (y * 16) as u8, ((x + y) * 8) as u8, (255 - x) as u8]);
        }
    }
    v
}

pub fn png_rgba(w: u32, h: u32) -> Vec<u8> {
    png_encode(w, h, png::ColorType::Rgba, png::BitDepth::Eight, &rgba_pattern(w, h), None, None)
}

/// Hand-built PNG from raw scanlines (filter byte included), with chosen chunks.
pub fn png_raw(ihdr_chunk: Vec<u8>, extra_before_idat: &[Vec<u8>], scanlines: &[u8], extra_after: &[Vec<u8>]) -> Vec<u8> {
    let mut v = PNG_SIG.to_vec();
    v.extend(ihdr_chunk);
    for c in extra_before_idat {
        v.extend_from_slice(c);
    }
    v.extend(chunk(b"IDAT", &zlib_stored(scanlines)));
    for c in extra_after {
        v.extend_from_slice(c);
    }
    v.extend(chunk(b"IEND", &[]));
    v
}

/// Rewrites every chunk CRC that can be located (mutation helper).
pub fn png_fix_crcs(b: &mut [u8]) {
    let mut p = 8usize;
    while p + 12 <= b.len() {
        let len = u32::from_be_bytes([b[p], b[p + 1], b[p + 2], b[p + 3]]) as usize;
        let Some(end) = (p + 8).checked_add(len) else { return };
        if end + 4 > b.len() {
            return;
        }
        let crc = crc_png(&b[p + 4..end]);
        b[end..end + 4].copy_from_slice(&crc.to_be_bytes());
        p = end + 4;
    }
}

// ---------------------------------------------------------------------------------------------
// Ogg / Vorbis

pub struct BitW {
    pub bytes: Vec<u8>,
    bit: u32,
}

impl BitW {
    pub fn new() -> BitW {
        BitW { bytes: Vec::new(), bit: 0 }
    }
    pub fn put(&mut self, v: u32, n: u32) {
        for i in 0..n {
            if self.bit == 0 {
                self.bytes.push(0);
            }
            if (v >> i) & 1 == 1 {
                *self.bytes.last_mut().unwrap() |= 1 << self.bit;
            }
            self.bit = (self.bit + 1) % 8;
        }
    }
}

pub fn vorbis_ident(channels: u8, rate: u32, bs0: u8, bs1: u8) -> Vec<u8> {
    let mut v = b"\x01vorbis".to_vec();
    v.extend_from_slice(&0u32.to_le_bytes());
    v.push(channels);
    v.extend_from_slice(&rate.to_le_bytes());
    v.extend_from_slice(&[0; 12]);
    v.push((bs1 << 4) | bs0);
    v.push(1);
    v
}

pub fn vorbis_comment(vendor: &[u8], comments: &[&[u8]]) -> Vec<u8> {
    let mut v = b"\x03vorbis".to_vec();
    v.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    v.extend_from_slice(vendor);
    v.extend_from_slice(&(comments.len() as u32).to_le_bytes());
    for c in comments {
        v.extend_from_slice(&(c.len() as u32).to_le_bytes());
        v.extend_from_slice(c);
    }
    v.push(1);
    v
}

fn vfloat(neg: bool, mantissa: u32, exp: u32) -> u32 {
    (if neg { 0x8000_0000 } else { 0 }) | (exp << 21) | mantissa
}

/// A minimal valid setup header: a 2-entry classbook and a 2-entry VQ codebook (-1 / +1), floor 1 with no
/// partitions, residue 1 over bins 0..64 in two partitions, one mapping, one short-block mode.
/// `codebooks_extra` appends extra copies of a codebook with the given (entries, dims, lookup)
/// to probe the codebook budget.
pub fn vorbis_setup_with(extra_books: &[(u32, u32, u32)]) -> Vec<u8> {
    vorbis_setup_custom(extra_books.len() as u32, |w| {
        for &(entries, dims, lookup) in extra_books {
            w.put(0x564342, 24);
            w.put(dims, 16);
            w.put(entries, 24);
            // Ordered: one run of equal lengths, log2(entries), a complete tree for powers of two.
            w.put(1, 1);
            let len = (32 - entries.saturating_sub(1).leading_zeros()).max(1);
            w.put(len - 1, 5);
            // one run covering all entries: ilog(entries) bits
            let bits = 32 - entries.leading_zeros();
            w.put(entries, bits);
            w.put(lookup, 4);
            if lookup == 1 || lookup == 2 {
                w.put(vfloat(false, 1, 788), 32);
                w.put(vfloat(false, 1, 788), 32);
                w.put(0, 4);
                w.put(0, 1);
                let values: u64 = if lookup == 1 { lookup1(entries, dims) } else { u64::from(entries) * u64::from(dims) };
                for _ in 0..values {
                    w.put(0, 1);
                }
            }
        }
    })
}

/// The minimal setup with `n_extra` codebooks written by `extra` after the two real ones.
pub fn vorbis_setup_custom(n_extra: u32, extra: impl Fn(&mut BitW)) -> Vec<u8> {
    let mut w = BitW::new();
    w.put(n_extra + 1, 8); // codebook count - 1
    // codebook 0: the residue classbook (scalar, 2 entries of length 1)
    w.put(0x564342, 24);
    w.put(1, 16);
    w.put(2, 24);
    w.put(0, 1);
    w.put(0, 1);
    w.put(0, 5);
    w.put(0, 5);
    w.put(0, 4); // no lookup
    // codebook 1: the residue VQ book
    w.put(0x564342, 24);
    w.put(1, 16);
    w.put(2, 24);
    w.put(0, 1); // not ordered
    w.put(0, 1); // not sparse
    w.put(0, 5);
    w.put(0, 5); // both length 1
    w.put(1, 4); // lookup type 1
    w.put(vfloat(true, 1, 788), 32); // min -1.0
    w.put(vfloat(false, 1, 789), 32); // delta 2.0
    w.put(0, 4); // value bits 1
    w.put(0, 1); // sequence_p
    w.put(0, 1);
    w.put(1, 1); // multiplicands 0, 1
    extra(&mut w);
    w.put(0, 6);
    w.put(0, 16); // time domain
    w.put(0, 6); // 1 floor
    w.put(1, 16); // floor type 1
    w.put(0, 5); // no partitions
    w.put(0, 2); // multiplier 1
    w.put(8, 4); // rangebits
    w.put(0, 6); // 1 residue
    w.put(1, 16); // type 1
    w.put(0, 24);
    w.put(64, 24);
    w.put(31, 24); // partition size 32
    w.put(0, 6); // 1 classification
    w.put(0, 8); // classbook 0
    w.put(1, 3);
    w.put(0, 1); // cascade: pass 0
    w.put(1, 8); // book 1 (symphonia refuses book 0 for residue passes)
    w.put(0, 6); // 1 mapping
    w.put(0, 16);
    w.put(0, 1);
    w.put(0, 1);
    w.put(0, 2);
    w.put(0, 8);
    w.put(0, 8);
    w.put(0, 8);
    w.put(0, 6); // 1 mode
    w.put(0, 1); // short block
    w.put(0, 16);
    w.put(0, 16);
    w.put(0, 8);
    w.put(1, 1); // framing
    let mut v = b"\x05vorbis".to_vec();
    v.extend(w.bytes);
    v
}

fn lookup1(entries: u32, dims: u32) -> u64 {
    let mut r = 0u64;
    while (r + 1).checked_pow(dims).is_some_and(|p| p <= u64::from(entries)) {
        r += 1;
    }
    r
}

pub fn vorbis_setup() -> Vec<u8> {
    vorbis_setup_with(&[])
}

/// One audio packet: floors at level `y` for each channel, then random residue bits.
pub fn vorbis_audio_packet(rng: &mut Rng, channels: u8, y: u32) -> Vec<u8> {
    let mut w = BitW::new();
    w.put(0, 1);
    for _ in 0..channels {
        w.put(1, 1);
        w.put(y, 8);
        w.put(y, 8);
    }
    for _ in 0..(u32::from(channels) * 2 * 33 + 8) {
        w.put((rng.next() & 1) as u32, 1);
    }
    w.bytes
}

/// Ogg page with explicit fields; `packets` are laced into this one page (each must fit).
/// `continued_tail`: bytes of a packet that continues onto the next page (lacing all 255s).
pub fn ogg_page(flags: u8, granule: u64, serial: u32, seq: u32, packets: &[&[u8]]) -> Vec<u8> {
    let mut lacing = Vec::new();
    let mut body = Vec::new();
    for p in packets {
        let mut n = p.len();
        while n >= 255 {
            lacing.push(255);
            n -= 255;
        }
        lacing.push(n as u8);
        body.extend_from_slice(p);
    }
    ogg_page_raw(flags, granule, serial, seq, &lacing, &body)
}

pub fn ogg_page_raw(flags: u8, granule: u64, serial: u32, seq: u32, lacing: &[u8], body: &[u8]) -> Vec<u8> {
    let mut v = b"OggS".to_vec();
    v.push(0);
    v.push(flags);
    v.extend_from_slice(&granule.to_le_bytes());
    v.extend_from_slice(&serial.to_le_bytes());
    v.extend_from_slice(&seq.to_le_bytes());
    v.extend_from_slice(&[0; 4]);
    v.push(lacing.len() as u8);
    v.extend_from_slice(lacing);
    v.extend_from_slice(body);
    let crc = crc_ogg(&v);
    v[22..26].copy_from_slice(&crc.to_le_bytes());
    v
}

pub fn ogg_fix_crcs(b: &mut [u8]) {
    let mut p = 0usize;
    while p + 27 <= b.len() {
        let nseg = b[p + 26] as usize;
        if p + 27 + nseg > b.len() {
            return;
        }
        let body: usize = b[p + 27..p + 27 + nseg].iter().map(|&x| x as usize).sum();
        let end = p + 27 + nseg + body;
        if end > b.len() {
            return;
        }
        b[p + 22..p + 26].copy_from_slice(&[0; 4]);
        let crc = crc_ogg(&b[p..end]);
        b[p + 22..p + 26].copy_from_slice(&crc.to_le_bytes());
        p = end;
    }
}

pub struct VorbisSpec {
    pub channels: u8,
    pub rate: u32,
    pub bs: u8,
    pub packets: usize,
    /// Frames trimmed from the end via the final granule.
    pub trim: u64,
    pub serial: u32,
    pub per_page: usize,
    pub seed: u64,
}

impl Default for VorbisSpec {
    fn default() -> Self {
        VorbisSpec { channels: 2, rate: 22050, bs: 8, packets: 40, trim: 0, serial: 0x1234_5678, per_page: 8, seed: 7 }
    }
}

/// A valid Ogg Vorbis file in libvorbis's layout. Short blocks only: the first audio packet
/// yields 0 frames, every later one `2^bs / 2`.
pub fn vorbis_file(s: &VorbisSpec) -> Vec<u8> {
    let mut rng = Rng::new(s.seed);
    let audio: Vec<Vec<u8>> = (0..s.packets).map(|_| vorbis_audio_packet(&mut rng, s.channels, 200)).collect();
    vorbis_file_from(s, &vorbis_ident(s.channels, s.rate, s.bs, s.bs), &vorbis_comment(b"test", &[b"TITLE=x"]), &vorbis_setup(), &audio)
}

pub fn vorbis_file_from(s: &VorbisSpec, ident: &[u8], comment: &[u8], setup: &[u8], audio: &[Vec<u8>]) -> Vec<u8> {
    let half = 1u64 << (s.bs - 1);
    let mut out = ogg_page(0x02, 0, s.serial, 0, &[ident]);
    out.extend(ogg_page(0, 0, s.serial, 1, &[comment, setup]));
    let mut pos = 0u64;
    let total = half * (audio.len() as u64).saturating_sub(1);
    let chunks: Vec<&[Vec<u8>]> = audio.chunks(s.per_page.max(1)).collect();
    for (seq, (ci, ch)) in (2..).zip(chunks.iter().enumerate()) {
        for (k, _) in ch.iter().enumerate() {
            let global = ci * s.per_page.max(1) + k;
            if global > 0 {
                pos += half;
            }
        }
        let last = ci == chunks.len() - 1;
        let gran = if last { total - s.trim } else { pos };
        let refs: Vec<&[u8]> = ch.iter().map(|p| &p[..]).collect();
        out.extend(ogg_page(if last { 0x04 } else { 0 }, gran, s.serial, seq, &refs));
    }
    out
}

/// Frames the generated file decodes to (before trim).
pub fn vorbis_frames(s: &VorbisSpec) -> u64 {
    (1u64 << (s.bs - 1)) * (s.packets as u64).saturating_sub(1)
}

// ---------------------------------------------------------------------------------------------
// GLB

pub fn glb(json: &Value, bin: &[u8]) -> Vec<u8> {
    let mut j = serde_json::to_vec(json).unwrap();
    while !j.len().is_multiple_of(4) {
        j.push(b' ');
    }
    let mut b = bin.to_vec();
    while !b.len().is_multiple_of(4) {
        b.push(0);
    }
    glb_raw(&j, &b)
}

/// Pads raw JSON text with spaces and BIN with zeros, then frames them.
pub fn glb_padded(json: &[u8], bin: &[u8]) -> Vec<u8> {
    let mut j = json.to_vec();
    while !j.len().is_multiple_of(4) {
        j.push(b' ');
    }
    let mut b = bin.to_vec();
    while !b.len().is_multiple_of(4) {
        b.push(0);
    }
    glb_raw(&j, &b)
}

pub fn glb_raw(json: &[u8], bin: &[u8]) -> Vec<u8> {
    let total = 12 + 8 + json.len() + 8 + bin.len();
    let mut v = Vec::with_capacity(total);
    v.extend_from_slice(b"glTF");
    v.extend_from_slice(&2u32.to_le_bytes());
    v.extend_from_slice(&(total as u32).to_le_bytes());
    v.extend_from_slice(&(json.len() as u32).to_le_bytes());
    v.extend_from_slice(b"JSON");
    v.extend_from_slice(json);
    v.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    v.extend_from_slice(b"BIN\0");
    v.extend_from_slice(bin);
    v
}

pub fn f32s(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

/// A model under construction: JSON tree plus BIN bytes.
pub struct Gltf {
    pub json: Value,
    pub bin: Vec<u8>,
}

impl Gltf {
    /// Appends bytes as a new buffer view (4-byte aligned); returns its index.
    pub fn view(&mut self, bytes: &[u8]) -> usize {
        while !self.bin.len().is_multiple_of(4) {
            self.bin.push(0);
        }
        let off = self.bin.len();
        self.bin.extend_from_slice(bytes);
        let views = self.json["bufferViews"].as_array_mut().unwrap();
        views.push(json!({"buffer": 0, "byteOffset": off, "byteLength": bytes.len()}));
        views.len() - 1
    }
    pub fn accessor(&mut self, view: usize, ctype: u32, count: usize, ty: &str) -> usize {
        let accs = self.json["accessors"].as_array_mut().unwrap();
        accs.push(json!({"bufferView": view, "componentType": ctype, "count": count, "type": ty}));
        accs.len() - 1
    }
    pub fn build(&self) -> Vec<u8> {
        let mut j = self.json.clone();
        j["buffers"] = json!([{"byteLength": self.bin.len()}]);
        glb(&j, &self.bin)
    }
}

/// One triangle (indexed u16), one material, one node, one scene.
pub fn triangle() -> Gltf {
    let mut g = Gltf {
        json: json!({
            "asset": {"version": "2.0", "generator": "test"},
            "scene": 0,
            "scenes": [{"nodes": [0]}],
            "nodes": [{"mesh": 0, "name": "tri"}],
            "meshes": [{"primitives": [{"attributes": {"POSITION": 0, "NORMAL": 1}, "indices": 2, "material": 0}]}],
            "materials": [{"pbrMetallicRoughness": {"baseColorFactor": [1.0, 0.5, 0.25, 1.0], "metallicFactor": 0.0}}],
            "accessors": [],
            "bufferViews": [],
        }),
        bin: Vec::new(),
    };
    let p = g.view(&f32s(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]));
    let n = g.view(&f32s(&[0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0]));
    let i = g.view(&[0, 0, 1, 0, 2, 0]);
    g.accessor(p, 5126, 3, "VEC3");
    g.accessor(n, 5126, 3, "VEC3");
    g.accessor(i, 5123, 3, "SCALAR");
    g
}

/// The triangle plus TEXCOORD_0 and an embedded PNG base-colour texture with a sampler.
pub fn textured_triangle() -> Gltf {
    let mut g = triangle();
    let uv = g.view(&f32s(&[0.0, 0.0, 1.0, 0.0, 0.0, 1.0]));
    let a = g.accessor(uv, 5126, 3, "VEC2");
    g.json["meshes"][0]["primitives"][0]["attributes"]["TEXCOORD_0"] = json!(a);
    let img = g.view(&png_rgba(4, 4));
    g.json["images"] = json!([{"bufferView": img, "mimeType": "image/png"}]);
    g.json["samplers"] = json!([{"magFilter": 9728, "minFilter": 9987, "wrapS": 33071}]);
    g.json["textures"] = json!([{"source": 0, "sampler": 0}]);
    g.json["materials"][0]["pbrMetallicRoughness"]["baseColorTexture"] = json!({"index": 0});
    g
}
