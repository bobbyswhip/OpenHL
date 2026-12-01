//! Minimal KTX2 writer, byte-compatible with hlconv's `Ktx2.cs` (one 2D image,
//! mips largest-first in the index, stored smallest-first, no
//! supercompression, basic DFD), plus a level reader for verification.

use anyhow::{Result, bail, ensure};

/// Vulkan format numbers hlconv writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum VkFormat {
    R8Unorm = 9,
    R8G8B8A8Unorm = 37,
    R8G8B8A8Srgb = 43,
    B8G8R8A8Unorm = 44,
    B8G8R8A8Srgb = 50,
    R16G16B16A16Sfloat = 97,
    Bc1RgbaUnorm = 133,
    Bc1RgbaSrgb = 134,
    Bc2Unorm = 135,
    Bc2Srgb = 136,
    Bc3Unorm = 137,
    Bc3Srgb = 138,
    Bc4Unorm = 139,
    Bc5Unorm = 141,
    Bc6hUfloat = 143,
    Bc7Unorm = 145,
    Bc7Srgb = 146,
}

impl VkFormat {
    /// The variant with this Vulkan format number.
    pub fn from_u32(v: u32) -> Option<VkFormat> {
        use VkFormat::*;
        [R8Unorm, R8G8B8A8Unorm, R8G8B8A8Srgb, B8G8R8A8Unorm, B8G8R8A8Srgb, R16G16B16A16Sfloat, Bc1RgbaUnorm, Bc1RgbaSrgb, Bc2Unorm, Bc2Srgb, Bc3Unorm, Bc3Srgb, Bc4Unorm, Bc5Unorm, Bc6hUfloat, Bc7Unorm, Bc7Srgb]
            .into_iter()
            .find(|f| *f as u32 == v)
    }

    /// The name hlconv writes into sidecars (`gpu_format`).
    pub fn name(self) -> &'static str {
        match self {
            VkFormat::R8Unorm => "R8_UNORM",
            VkFormat::R8G8B8A8Unorm => "R8G8B8A8_UNORM",
            VkFormat::R8G8B8A8Srgb => "R8G8B8A8_SRGB",
            VkFormat::B8G8R8A8Unorm => "B8G8R8A8_UNORM",
            VkFormat::B8G8R8A8Srgb => "B8G8R8A8_SRGB",
            VkFormat::R16G16B16A16Sfloat => "R16G16B16A16_SFLOAT",
            VkFormat::Bc1RgbaUnorm => "BC1_RGBA_UNORM",
            VkFormat::Bc1RgbaSrgb => "BC1_RGBA_SRGB",
            VkFormat::Bc2Unorm => "BC2_UNORM",
            VkFormat::Bc2Srgb => "BC2_SRGB",
            VkFormat::Bc3Unorm => "BC3_UNORM",
            VkFormat::Bc3Srgb => "BC3_SRGB",
            VkFormat::Bc4Unorm => "BC4_UNORM",
            VkFormat::Bc5Unorm => "BC5_UNORM",
            VkFormat::Bc6hUfloat => "BC6H_UFLOAT",
            VkFormat::Bc7Unorm => "BC7_UNORM",
            VkFormat::Bc7Srgb => "BC7_SRGB",
        }
    }
    pub fn block(self) -> (u32, u32, u32) {
        use VkFormat::*;
        match self {
            R8Unorm => (1, 1, 1),
            R8G8B8A8Unorm | R8G8B8A8Srgb | B8G8R8A8Unorm | B8G8R8A8Srgb => (1, 1, 4),
            R16G16B16A16Sfloat => (1, 1, 8),
            Bc1RgbaUnorm | Bc1RgbaSrgb | Bc4Unorm => (4, 4, 8),
            _ => (4, 4, 16),
        }
    }
    pub fn is_srgb(self) -> bool {
        use VkFormat::*;
        matches!(self, R8G8B8A8Srgb | B8G8R8A8Srgb | Bc1RgbaSrgb | Bc2Srgb | Bc3Srgb | Bc7Srgb)
    }
    pub fn level_size(self, w: u32, h: u32) -> usize {
        let (bw, bh, b) = self.block();
        (w.div_ceil(bw).max(1) * h.div_ceil(bh).max(1) * b) as usize
    }
}

/// hlconv `TextureExport.GpuFormat`.
pub fn gpu_format(pixel_format: &str, srgb: bool) -> Option<VkFormat> {
    use VkFormat::*;
    Some(match pixel_format {
        "PF_DXT1" => if srgb { Bc1RgbaSrgb } else { Bc1RgbaUnorm },
        "PF_DXT3" => if srgb { Bc2Srgb } else { Bc2Unorm },
        "PF_DXT5" => if srgb { Bc3Srgb } else { Bc3Unorm },
        "PF_BC4" if !srgb => Bc4Unorm,
        "PF_BC5" if !srgb => Bc5Unorm,
        "PF_BC6H" => Bc6hUfloat,
        "PF_BC7" => if srgb { Bc7Srgb } else { Bc7Unorm },
        "PF_B8G8R8A8" => if srgb { B8G8R8A8Srgb } else { B8G8R8A8Unorm },
        "PF_R8G8B8A8" => if srgb { R8G8B8A8Srgb } else { R8G8B8A8Unorm },
        "PF_G8" | "PF_R8" | "PF_L8" if !srgb => R8Unorm,
        "PF_FloatRGBA" => R16G16B16A16Sfloat,
        _ => return None,
    })
}

fn align(v: usize, a: usize) -> usize {
    v.div_ceil(a) * a
}

fn u32at(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}
fn u64at(b: &mut [u8], o: usize, v: u64) {
    b[o..o + 8].copy_from_slice(&v.to_le_bytes());
}

const MAGIC: [u8; 12] = [0xAB, 0x4B, 0x54, 0x58, 0x20, 0x32, 0x30, 0xBB, 0x0D, 0x0A, 0x1A, 0x0A];

/// Writes a KTX2 file image in memory (hlconv layout). Levels largest first.
pub fn write(format: VkFormat, width: u32, height: u32, levels: &[Vec<u8>]) -> Result<Vec<u8>> {
    write_ext(format, width, height, levels, &WriteOpts::default())
}

/// KTX2 key (key/value data) naming the mips that are *not* in the file: `"<count> <package>"`,
/// the `count` levels above level 0 (each twice the size) that a reader fetches from the install's
/// texture package (`export::texture::top_mips`) when it wants them (cache v14, docs/release/RELEASE.md).
pub const EXTERNAL_TOP_KEY: &str = "OpenHL.externalTop";
/// KTX2 key: the levels left to the install are not the package's own chain but a lossless
/// per-block transform of it (`export::texture::Derive`: `__orm` / `__ao` variants of the base).
pub const DERIVE_KEY: &str = "OpenHL.derive";
/// KTX2 supercompression scheme numbers.
pub const SCHEME_NONE: u32 = 0;
pub const SCHEME_ZSTD: u32 = 2;

/// Options beyond hlconv's layout.
#[derive(Clone, Debug, Default)]
pub struct WriteOpts {
    /// zstd level for per-level supercompression (scheme 2); None = uncompressed (hlconv layout).
    pub zstd: Option<i32>,
    /// `(count, package)`: [`EXTERNAL_TOP_KEY`].
    pub external_top: Option<(u32, String)>,
    /// [`DERIVE_KEY`]: how the external levels are derived from the package's chain.
    pub derive: Option<String>,
}

/// [`write`] with supercompression and / or external top mips. `width`/`height` are level 0's
/// (the largest level *in the file*).
pub fn write_ext(format: VkFormat, width: u32, height: u32, levels: &[Vec<u8>], opts: &WriteOpts) -> Result<Vec<u8>> {
    ensure!(!levels.is_empty(), "no levels");
    for (i, l) in levels.iter().enumerate() {
        let want = format.level_size((width >> i).max(1), (height >> i).max(1));
        ensure!(l.len() == want, "level {i}: {} bytes, expected {want}", l.len());
    }
    let stored: Vec<std::borrow::Cow<[u8]>> = match opts.zstd {
        Some(lvl) => levels.iter().map(|l| zstd::bulk::compress(l, lvl).map(std::borrow::Cow::Owned)).collect::<std::io::Result<_>>()?,
        None => levels.iter().map(|l| std::borrow::Cow::Borrowed(&l[..])).collect(),
    };
    let mut kvd = vec![];
    let mut entries = vec![];
    if let Some((count, pkg)) = &opts.external_top {
        entries.push((EXTERNAL_TOP_KEY, format!("{count} {pkg}")));
        if let Some(d) = &opts.derive {
            entries.push((DERIVE_KEY, d.clone()));
        }
    }
    // KTX2 requires key/value pairs sorted by key.
    entries.sort();
    for (key, value) in entries {
        let entry = format!("{key}\0{value}\0");
        kvd.extend((entry.len() as u32).to_le_bytes());
        kvd.extend(entry.as_bytes());
        while kvd.len() % 4 != 0 {
            kvd.push(0);
        }
    }
    let (bw, bh, bb) = format.block();
    let dfd = dfd(format, bw, bh, bb);
    let header = 80usize;
    let dfd_off = header + 24 * levels.len();
    let kvd_off = dfd_off + dfd.len();
    let data_start = align(kvd_off + kvd.len(), 16);
    let mut offsets = vec![0usize; levels.len()];
    let mut pos = data_start;
    for i in (0..levels.len()).rev() {
        pos = align(pos, 16);
        offsets[i] = pos;
        pos += stored[i].len();
    }
    let mut b = vec![0u8; pos];
    b[..12].copy_from_slice(&MAGIC);
    u32at(&mut b, 12, format as u32);
    u32at(&mut b, 16, if format == VkFormat::R16G16B16A16Sfloat { 2 } else { 1 });
    u32at(&mut b, 20, width);
    u32at(&mut b, 24, height);
    u32at(&mut b, 28, 0);
    u32at(&mut b, 32, 0);
    u32at(&mut b, 36, 1);
    u32at(&mut b, 40, levels.len() as u32);
    u32at(&mut b, 44, if opts.zstd.is_some() { SCHEME_ZSTD } else { SCHEME_NONE });
    u32at(&mut b, 48, dfd_off as u32);
    u32at(&mut b, 52, dfd.len() as u32);
    if !kvd.is_empty() {
        u32at(&mut b, 56, kvd_off as u32);
        u32at(&mut b, 60, kvd.len() as u32);
    }
    for (i, l) in levels.iter().enumerate() {
        let o = header + 24 * i;
        u64at(&mut b, o, offsets[i] as u64);
        u64at(&mut b, o + 8, stored[i].len() as u64);
        u64at(&mut b, o + 16, l.len() as u64);
    }
    b[dfd_off..dfd_off + dfd.len()].copy_from_slice(&dfd);
    b[kvd_off..kvd_off + kvd.len()].copy_from_slice(&kvd);
    for (i, l) in stored.iter().enumerate() {
        b[offsets[i]..offsets[i] + l.len()].copy_from_slice(l);
    }
    Ok(b)
}

/// One level's bytes as stored (`data`) → its pixels (`uncompressed` bytes long).
pub fn decode_level(scheme: u32, data: &[u8], uncompressed: usize) -> Result<Vec<u8>> {
    match scheme {
        SCHEME_NONE => Ok(data.to_vec()),
        SCHEME_ZSTD => {
            let out = zstd::bulk::decompress(data, uncompressed)?;
            ensure!(out.len() == uncompressed, "zstd level: {} bytes, expected {uncompressed}", out.len());
            Ok(out)
        }
        s => bail!("unsupported KTX2 supercompression {s}"),
    }
}

/// The value of `key` in a KTX2's key/value data (`kvd` = the kvdByteOffset..+kvdByteLength
/// slice), as text without its NUL.
pub fn kv_value(kvd: &[u8], key: &str) -> Option<String> {
    let mut o = 0;
    while o + 4 <= kvd.len() {
        let n = u32::from_le_bytes(kvd[o..o + 4].try_into().ok()?) as usize;
        let entry = kvd.get(o + 4..o + 4 + n)?;
        if let Some(v) = entry.strip_prefix(key.as_bytes()).and_then(|r| r.strip_prefix(b"\0")) {
            return Some(std::str::from_utf8(v).ok()?.trim_end_matches('\0').to_owned());
        }
        o = align(o + 4 + n, 4);
    }
    None
}

/// `(count, package)` from a KTX2's key/value data ([`EXTERNAL_TOP_KEY`]).
pub fn external_top(kvd: &[u8]) -> Option<(u32, String)> {
    let v = kv_value(kvd, EXTERNAL_TOP_KEY)?;
    let (c, pkg) = v.split_once(' ')?;
    Some((c.parse().ok()?, pkg.to_owned()))
}

/// Every level of a KTX2 file image, decoded (supercompression undone). For readers outside the
/// texture streamer (terrain, water, verification). External top levels are not included:
/// `levels[0]` is the largest level in the file.
pub fn read_levels(b: &[u8]) -> Result<(Ktx2Info, Vec<Vec<u8>>)> {
    let info = read_info(b)?;
    let levels = info
        .levels
        .iter()
        .zip(&info.uncompressed)
        .map(|((o, l), u)| decode_level(info.scheme, &b[*o..*o + *l], *u))
        .collect::<Result<Vec<_>>>()?;
    Ok((info, levels))
}

fn dfd(f: VkFormat, bw: u32, bh: u32, block_bytes: u32) -> Vec<u8> {
    use VkFormat::*;
    const RGBSDA: u8 = 1;
    const CH_R: u8 = 0;
    const CH_G: u8 = 1;
    const CH_B: u8 = 2;
    const CH_A: u8 = 15;
    const Q_LINEAR: u8 = 0x10;
    const Q_SIGNED: u8 = 0x40;
    const Q_FLOAT: u8 = 0x80;
    let srgb = f.is_srgb();
    let alpha_q = if srgb { Q_LINEAR } else { 0 };
    let full = u32::MAX;
    let (one, minus_one) = (0x3F80_0000u32, 0xBF80_0000u32);
    // DFD sample: (bit offset, bit length, channel | qualifiers, lower, upper).
    type Sample = (u16, u8, u8, u32, u32);
    let (model, samples): (u8, Vec<Sample>) = match f {
        R8Unorm => (RGBSDA, vec![(0, 8, CH_R, 0, 255)]),
        R8G8B8A8Unorm | R8G8B8A8Srgb => (RGBSDA, vec![(0, 8, CH_R, 0, 255), (8, 8, CH_G, 0, 255), (16, 8, CH_B, 0, 255), (24, 8, CH_A | alpha_q, 0, 255)]),
        B8G8R8A8Unorm | B8G8R8A8Srgb => (RGBSDA, vec![(0, 8, CH_B, 0, 255), (8, 8, CH_G, 0, 255), (16, 8, CH_R, 0, 255), (24, 8, CH_A | alpha_q, 0, 255)]),
        R16G16B16A16Sfloat => (
            RGBSDA,
            vec![
                (0, 16, CH_R | Q_FLOAT | Q_SIGNED, minus_one, one),
                (16, 16, CH_G | Q_FLOAT | Q_SIGNED, minus_one, one),
                (32, 16, CH_B | Q_FLOAT | Q_SIGNED, minus_one, one),
                (48, 16, CH_A | Q_FLOAT | Q_SIGNED, minus_one, one),
            ],
        ),
        Bc1RgbaUnorm | Bc1RgbaSrgb => (128, vec![(0, 64, 1, 0, full)]),
        Bc2Unorm | Bc2Srgb => (129, vec![(0, 64, CH_A | alpha_q, 0, full), (64, 64, 0, 0, full)]),
        Bc3Unorm | Bc3Srgb => (130, vec![(0, 64, CH_A | alpha_q, 0, full), (64, 64, 0, 0, full)]),
        Bc4Unorm => (131, vec![(0, 64, 0, 0, full)]),
        Bc5Unorm => (132, vec![(0, 64, CH_R, 0, full), (64, 64, CH_G, 0, full)]),
        Bc6hUfloat => (133, vec![(0, 128, Q_FLOAT, 0, 0x7F80_0000)]),
        Bc7Unorm | Bc7Srgb => (134, vec![(0, 128, 0, 0, full)]),
    };
    let block_size = 24 + 16 * samples.len();
    let mut b = vec![0u8; 4 + block_size];
    let total = b.len() as u32;
    u32at(&mut b, 0, total);
    u32at(&mut b, 4, 0);
    b[8..10].copy_from_slice(&2u16.to_le_bytes());
    b[10..12].copy_from_slice(&(block_size as u16).to_le_bytes());
    b[12] = model;
    b[13] = 1;
    b[14] = if srgb { 2 } else { 1 };
    b[15] = 0;
    b[16] = (bw - 1) as u8;
    b[17] = (bh - 1) as u8;
    b[20] = block_bytes as u8;
    for (i, (off, len, ch, lo, hi)) in samples.iter().enumerate() {
        let o = 28 + 16 * i;
        b[o..o + 2].copy_from_slice(&off.to_le_bytes());
        b[o + 2] = len - 1;
        b[o + 3] = *ch;
        u32at(&mut b, o + 8, *lo);
        u32at(&mut b, o + 12, *hi);
    }
    b
}

/// A parsed KTX2: format number, size, and level byte ranges (largest first).
#[derive(Debug, Clone)]
pub struct Ktx2Info {
    pub format: u32,
    pub width: u32,
    pub height: u32,
    /// (offset, stored length) per level.
    pub levels: Vec<(usize, usize)>,
    /// Supercompression scheme ([`SCHEME_NONE`], [`SCHEME_ZSTD`]).
    pub scheme: u32,
    /// Decoded length per level.
    pub uncompressed: Vec<usize>,
    /// [`EXTERNAL_TOP_KEY`], if present.
    pub external_top: Option<(u32, String)>,
    /// [`DERIVE_KEY`], if present.
    pub derive: Option<String>,
}

pub fn read_info(b: &[u8]) -> Result<Ktx2Info> {
    if b.len() < 80 || b[..12] != MAGIC {
        bail!("not a KTX2 file");
    }
    let u32_ = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
    let u64_ = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap()) as usize;
    let n = u32_(40).max(1) as usize;
    ensure!(80 + 24 * n <= b.len(), "truncated level index");
    let levels = (0..n).map(|i| (u64_(80 + 24 * i), u64_(80 + 24 * i + 8))).collect::<Vec<_>>();
    for (o, l) in &levels {
        ensure!(o + l <= b.len(), "level past end of file");
    }
    let uncompressed = (0..n).map(|i| u64_(80 + 24 * i + 16)).collect();
    let (ko, kl) = (u32_(56) as usize, u32_(60) as usize);
    let kvd = (kl > 0).then(|| b.get(ko..ko + kl)).flatten();
    let external_top = kvd.and_then(external_top);
    let derive = kvd.and_then(|k| kv_value(k, DERIVE_KEY));
    Ok(Ktx2Info { format: u32_(12), width: u32_(20), height: u32_(24), levels, scheme: u32_(44), uncompressed, external_top, derive })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_levels() {
        let l0 = vec![1u8; 16]; // 8x4 BC1 = 2 blocks * 8 bytes/block
        let l1 = vec![2u8; 8];
        let l2 = vec![3u8; 8];
        let f = write(VkFormat::Bc1RgbaUnorm, 8, 4, &[l0.clone(), l1.clone(), l2.clone()]).unwrap();
        let i = read_info(&f).unwrap();
        assert_eq!((i.width, i.height, i.levels.len()), (8, 4, 3));
        assert_eq!(&f[i.levels[0].0..i.levels[0].0 + i.levels[0].1], &l0[..]);
        // smallest level is stored first
        assert!(i.levels[2].0 < i.levels[0].0);
        assert_eq!((i.scheme, i.external_top.clone()), (SCHEME_NONE, None));
    }

    #[test]
    fn zstd_and_external_top_roundtrip() {
        let levels = vec![vec![7u8; 16], vec![9u8; 8], vec![1u8; 8]];
        let opts = WriteOpts { zstd: Some(3), external_top: Some((2, "/Game/Tex/T_Wall_D".into())), derive: Some("bc3a_bc4".into()) };
        let f = write_ext(VkFormat::Bc1RgbaUnorm, 8, 4, &levels, &opts).unwrap();
        let (i, got) = read_levels(&f).unwrap();
        assert_eq!(i.scheme, SCHEME_ZSTD);
        assert_eq!(i.external_top, Some((2, "/Game/Tex/T_Wall_D".to_owned())));
        assert_eq!(i.derive.as_deref(), Some("bc3a_bc4"));
        assert_eq!(got, levels);
        let (_, plain) = read_levels(&write(VkFormat::Bc1RgbaUnorm, 8, 4, &levels).unwrap()).unwrap();
        assert_eq!(plain, levels);
    }
}
