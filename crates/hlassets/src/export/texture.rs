//! Texture → GPU-ready KTX2 files + variants + sidecar, exactly as hlconv's
//! `TextureExport` names and fills them (tools/hlconv/README.md "Textures"):
//! pass-through of the cooked mip chain; `__orm` (packed masks, BC1 in Bevy's
//! layout, lossless endpoint rewrite from BC1/BC3), `__ao` (BC3 alpha as BC4),
//! `__height` (the `H` channel of `MROH` / `SROH` / `HRO` masks as BC4: BC3 alpha copied
//! losslessly, a colour channel re-encoded), `__alpha` (`_A` masks as BC3 alpha).
//! Non-pass-through textures are decoded
//! (BC1/3/4/5, BGRA8, G8) and written as RGBA8 with a box-filtered chain.

use anyhow::{Result, bail};
use serde_json::{Map, Value, json};

use super::ktx2::{self, VkFormat, gpu_format};
use crate::decode::bcn::{self, Rgba, Src};
use crate::decode::texture::Texture;

/// The pass-through chain (hlconv `RawChain`).
pub struct RawChain {
    pub format: VkFormat,
    pub w: u32,
    pub h: u32,
    pub levels: Vec<Vec<u8>>,
    pub source: String,
}

/// How a cache writer stores a texture's KTX2 files (cache v14; docs/release/RELEASE.md "Cache size").
#[derive(Clone, Debug, Default)]
pub struct ExportOpts {
    /// Per-level zstd supercompression at this level.
    pub zstd: Option<i32>,
    /// Pass-through base textures larger than this keep only the levels up to it in the file; the
    /// larger ones are read from the install on demand ([`top_mips`], `ktx2::EXTERNAL_TOP_KEY`).
    pub max_dim: Option<u32>,
}

/// zstd level the cache writes with (2.0x on HL's BCn at ~200 MB/s; 9 gains 5 %, 19 gains 15 % at 40x the time).
pub const CACHE_ZSTD_LEVEL: i32 = 3;
/// Largest level kept in the cache for world textures; every larger one is read from the install
/// when texstream wants it (owner 2026-10-07: a lightweight cache that streams from the game files).
/// 64 px = texstream's mip tail: the stub file holds just what first paint needs, a few KB.
pub const CACHE_MAX_DIM: u32 = 64;

/// The options the runtime cache uses for its format version: world textures (`external_top`:
/// streamed by texstream, which fetches the top levels) or textures loaded whole (characters,
/// props: zstd only, every level kept).
pub fn cache_opts(external_top: bool) -> ExportOpts {
    // `OPENHL_TEX_INSTALL=0`: world textures written whole (no install streaming), for A/B runs.
    let external_top = external_top && std::env::var("OPENHL_TEX_INSTALL").map_or(true, |v| v != "0");
    ExportOpts { zstd: Some(CACHE_ZSTD_LEVEL), max_dim: external_top.then_some(CACHE_MAX_DIM) }
}

/// [`cache_opts`] for a world texture reached through `r`: install streaming only when texstream
/// can find the texture again by its package path, i.e. it is the package's main export
/// (`decode::texture::locate` opens the main export). A texture that lives inside another asset's
/// package (merged proxy LOD textures inside a StaticMesh package: render-91's
/// `unsupported texture class StaticMesh` fallbacks) is kept whole, never stubbed at 64 px.
pub fn cache_opts_for(p: &crate::provider::Provider, r: crate::zen::ObjRef) -> ExportOpts {
    let main = match r {
        crate::zen::ObjRef::Export { pkg, index } => p.header(pkg).ok().and_then(|h| h.main_export()) == Some(index as usize),
        _ => false,
    };
    cache_opts(main)
}

/// [`export`], then stored per `opts`. The sidecar keeps the texture's full size and gains
/// `"external_top": <levels not in the file>` when some are left to the install.
pub fn export_with(t: &Texture, opts: &ExportOpts) -> Result<TextureFiles> {
    let mut out = export(t)?;
    if opts.zstd.is_none() && opts.max_dim.is_none() {
        return Ok(out);
    }
    let base = format!("{}.ktx2", t.name);
    let derived = out.derived.clone();
    for (name, bytes) in out.files.iter_mut() {
        let (info, mut levels) = ktx2::read_levels(bytes)?;
        let Some(fmt) = VkFormat::from_u32(info.format) else { continue };
        let (mut w, mut h, mut ext, mut derive) = (info.width, info.height, None, None);
        // The base chain, and lossless per-block variants of it, can stream from the install.
        let streamable = *name == base || derived.iter().any(|(f, _)| f == name);
        // Only plain 2D chains have a per-mip locator (`decode::texture::locate`).
        if streamable
            && out.passthrough
            && !t.is_virtual
            && !t.is_cube
            && t.slices <= 1
            && let Some(max) = opts.max_dim
        {
            let k = (0..levels.len()).take_while(|&i| (w >> i).max(h >> i) > max).count();
            if k > 0 && k < levels.len() {
                levels.drain(..k);
                (w, h) = ((w >> k).max(1), (h >> k).max(1));
                ext = Some((k as u32, t.path.clone()));
                derive = derived.iter().find(|(f, _)| f == name).map(|(_, d)| d.clone());
                if *name == base {
                    out.sidecar["external_top"] = json!(k);
                }
            }
        }
        *bytes = ktx2::write_ext(fmt, w, h, &levels, &ktx2::WriteOpts { zstd: opts.zstd, external_top: ext, derive })?;
    }
    Ok(out)
}

/// [`export_with`] for a texture read by `decode::texture::decode_object_tail` at `opts.max_dim`:
/// `Some` only when no level it left unread reaches a file, i.e. the files are byte for byte what
/// the full decode gives. That is a plain pass-through 2D chain without variants (`__orm`,
/// `__height`, `__alpha` may re-encode from the top level), whose unread levels are exactly the
/// ones `export_with` leaves to the install. `None`: decode it whole and use [`export_with`].
pub fn export_tail(t: &Texture, opts: &ExportOpts) -> Result<Option<TextureFiles>> {
    let Some(max) = opts.max_dim else { return Ok(None) };
    if t.is_virtual || t.is_cube || t.slices > 1 || cube_strip(t).is_some() || packed_letters(&t.name).is_some() || t.name.to_ascii_uppercase().ends_with("_A") {
        return Ok(None);
    }
    let unread = t.mips.iter().filter(|m| !m.data.is_empty() && crate::decode::texture::skipped_by_tail(m.width, m.height, max)).count() as u64;
    let out = export_with(t, opts)?;
    let left_out = out.sidecar.get("external_top").and_then(Value::as_u64).unwrap_or(0);
    let plain = out.passthrough && out.files.len() == 1 && out.derived.is_empty();
    Ok((plain && left_out == unread).then_some(out))
}

/// Levels `from..count` (largest first, level 0 = `width` x `height`) of a texture package's
/// pass-through chain, read straight from the install: the levels a cache v14 file leaves out.
/// Only those levels are read (`decode::texture::{locate, read_mip}`: the package header, then each
/// level's own byte range, Oodle-decompressing just the blocks it covers). A chain of another size
/// (a game patch) is an error, never a wrong image.
pub fn top_mips(p: &crate::provider::Provider, package: &str, from: u32, count: u32, width: u32, height: u32) -> Result<Vec<Vec<u8>>> {
    use crate::decode::texture::{MipSrc, locate, read_mip};
    let l = locate(p, package)?;
    // Level 0 = the first mip with a payload at the expected size (as `raw_mips` starts its chain).
    let i0 = l.mips.iter().position(|m| m.src != MipSrc::Empty && (m.w, m.h) == (width, height)).ok_or_else(|| anyhow::anyhow!("{package}: no {width}x{height} level with a payload"))?;
    if l.mips.len() < i0 + count as usize {
        bail!("{package}: {} levels from {width}x{height}, expected at least {count}", l.mips.len() - i0);
    }
    let fmt = gpu_format(&l.pixel_format, l.srgb).ok_or_else(|| anyhow::anyhow!("{package}: format {} not passed through", l.pixel_format))?;
    (from..count)
        .map(|k| {
            let m = &l.mips[i0 + k as usize];
            let want = ((width >> k).max(1), (height >> k).max(1));
            anyhow::ensure!((m.w, m.h) == want, "{package}: level {k} is {}x{}, expected {}x{}", m.w, m.h, want.0, want.1);
            let b = read_mip(p, package, m)?;
            anyhow::ensure!(b.len() >= fmt.level_size(want.0, want.1), "{package}: level {k} has {} bytes, expected {}", b.len(), fmt.level_size(want.0, want.1));
            Ok(b[..fmt.level_size(want.0, want.1)].to_vec())
        })
        .collect()
}

/// A lossless per-block transform of a base BCn chain (texture variants that can stream from the
/// install like the base: `ktx2::DERIVE_KEY`).
#[derive(Clone, Copy, Debug)]
pub enum Derive {
    /// `__orm`: BC1 endpoints' channels permuted from a DXT1 (8-byte) / DXT5 (16-byte) source.
    PermuteBc1 { bb: usize, r: Src, g: Src, b: Src },
    /// `__ao`: a DXT5's alpha blocks as BC4.
    Bc3AlphaBc4,
}

impl Derive {
    fn src_spec(s: Src) -> String {
        match s {
            Src::Ch(c) => format!("c{c}"),
            Src::Const(v) => format!("k{v}"),
        }
    }
    fn parse_src(s: &str) -> Option<Src> {
        match s.split_at_checked(1)? {
            ("c", n) => n.parse().ok().filter(|c: &usize| *c < 4).map(Src::Ch),
            ("k", n) => n.parse().ok().map(Src::Const),
            _ => None,
        }
    }
    /// The text stored under `ktx2::DERIVE_KEY`.
    pub fn spec(&self) -> String {
        match self {
            Derive::PermuteBc1 { bb, r, g, b } => format!("permute_bc1 {bb} {} {} {}", Self::src_spec(*r), Self::src_spec(*g), Self::src_spec(*b)),
            Derive::Bc3AlphaBc4 => "bc3a_bc4".into(),
        }
    }
    /// Parses a spec; anything unknown is an error (the caller keeps the file's own levels).
    pub fn parse(spec: &str) -> Result<Derive> {
        let w: Vec<&str> = spec.split_whitespace().collect();
        match w.as_slice() {
            ["bc3a_bc4"] => Ok(Derive::Bc3AlphaBc4),
            ["permute_bc1", bb, r, g, b] => {
                let bb: usize = bb.parse().ok().filter(|b| *b == 8 || *b == 16).ok_or_else(|| anyhow::anyhow!("derive {spec:?}: block size"))?;
                let src = |s: &str| Self::parse_src(s).ok_or_else(|| anyhow::anyhow!("derive {spec:?}: channel {s:?}"));
                Ok(Derive::PermuteBc1 { bb, r: src(r)?, g: src(g)?, b: src(b)? })
            }
            _ => bail!("unknown derive {spec:?}"),
        }
    }
    /// One level of the base chain → the same level of the variant.
    pub fn apply(&self, level: &[u8]) -> Vec<u8> {
        match self {
            Derive::PermuteBc1 { bb, r, g, b } => bcn::permute_bc1(level, *bb, *r, *g, *b),
            Derive::Bc3AlphaBc4 => bcn::bc3_alpha_as_bc4(level),
        }
    }
}

/// Levels `from..count` of a streamed texture file: the package's own chain ([`top_mips`]), or,
/// with a `derive` spec (`ktx2::DERIVE_KEY`), that chain transformed per level. `derive: None` is
/// exactly [`top_mips`]; an unknown spec is an error before anything is read.
pub fn stream_levels(p: &crate::provider::Provider, package: &str, derive: Option<&str>, from: u32, count: u32, width: u32, height: u32) -> Result<Vec<Vec<u8>>> {
    let d = derive.map(Derive::parse).transpose()?;
    let levels = top_mips(p, package, from, count, width, height)?;
    Ok(match d {
        None => levels,
        Some(d) => levels.iter().map(|l| d.apply(l)).collect(),
    })
}

/// hlconv `RawMips`: the cooked chain as stored, largest first, or why not.
pub fn raw_mips(t: &Texture) -> std::result::Result<RawChain, String> {
    if !matches!(t.class.as_str(), "Texture2D" | "LightMapTexture2D" | "ShadowMapTexture2D") || t.mips.is_empty() {
        return Err("not a plain Texture2D".into());
    }
    if t.is_virtual {
        return Err("virtual texture".into());
    }
    let pf = t.pixel_format.as_str();
    let Some(fmt) = gpu_format(pf, t.srgb) else { return Err(format!("format {pf} not passed through")) };
    let (bw, bh, _) = fmt.block();
    let mut levels = vec![];
    let (mut w, mut h, mut start) = (0u32, 0u32, None::<usize>);
    for (i, m) in t.mips.iter().enumerate() {
        if m.depth > 1 {
            return Err("volume texture".into());
        }
        if let Some(s) = start
            && (m.width != (w >> (i - s)).max(1) || m.height != (h >> (i - s)).max(1))
        {
            break;
        }
        let want = fmt.level_size(m.width, m.height);
        if m.data.len() < want {
            if start.is_none() {
                continue;
            }
            break;
        }
        if start.is_none() {
            start = Some(i);
            (w, h) = (m.width, m.height);
            if w % bw != 0 || h % bh != 0 {
                return Err(format!("{w}x{h} is not a multiple of the {bw}x{bh} block"));
            }
        }
        levels.push(m.data[..want].to_vec());
    }
    if levels.is_empty() {
        return Err("no mip data".into());
    }
    Ok(RawChain { format: fmt, w, h, levels, source: pf.to_owned() })
}

/// Top mip decoded to linear float RGB `(w, h, texels)`, row-major. HDR formats (`PF_BC6H`, e.g.
/// HL's `T_SkyStmosphere_HorizonToZenith_HDR`) keep their full range through the pure-Rust
/// [`crate::decode::bc6h`] decoder; every other format goes through [`decode_rgba`] (0..1, no
/// sRGB decode). Additive: [`decode_rgba`] and the exporter's passthrough are unchanged.
pub fn decode_hdr(t: &Texture) -> Result<(u32, u32, Vec<[f32; 3]>)> {
    let m = t.mips.iter().find(|m| !m.data.is_empty()).ok_or_else(|| anyhow::anyhow!("no mip data"))?;
    if t.pixel_format == "PF_BC6H" {
        let need = (m.width.div_ceil(4) * m.height.div_ceil(4) * 16) as usize;
        anyhow::ensure!(m.data.len() >= need, "BC6H mip {}x{}: {} bytes, want {need}", m.width, m.height, m.data.len());
        return Ok((m.width, m.height, crate::decode::bc6h::decode_image(&m.data, m.width as usize, m.height as usize)));
    }
    let img = decode_rgba(t)?;
    let px = img.d.chunks_exact(4).map(|c| [c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0]).collect();
    Ok((img.w, img.h, px))
}

/// Top mip decoded to RGBA8 (the fallback / variant source).
pub fn decode_rgba(t: &Texture) -> Result<Rgba> {
    let m = t.mips.iter().find(|m| !m.data.is_empty()).ok_or_else(|| anyhow::anyhow!("no mip data"))?;
    if m.depth > 1 && volume_atlas_enabled() {
        return volume_atlas(t, m);
    }
    bcn::decode_level(&t.pixel_format, m.width, m.height, &m.data).ok_or_else(|| anyhow::anyhow!("cannot decode {} (decode fallback not implemented for this format)", t.pixel_format))
}

/// A `VolumeTexture`'s slices per atlas row/column: the atlas is a square grid of
/// `ceil(sqrt(depth))` cells, slice z at cell (z % n, z / n).
pub fn volume_atlas_grid(depth: u32) -> u32 {
    (depth as f32).sqrt().ceil().max(1.0) as u32
}

/// Texels of wrap border around each slice in [`volume_atlas`].
pub const VOLUME_ATLAS_BORDER: u32 = 1;

/// `OPENHL_SKINFX_VOLUME_ATLAS=0`: a volume decodes to its first slice only (the pre-2026-10-28
/// behaviour; the SkinFX shader then falls back to its 2D noise path).
fn volume_atlas_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_SKINFX_VOLUME_ATLAS").is_ok_and(|v| v.trim() == "0"))
}

/// A `VolumeTexture` (mip 0, every slice) as a 2D slice atlas for shaders that sample it as UE's
/// 3D `TextureSample` does (bilinear in-slice + a lerp between slices: the SkinFX layer,
/// `appearance/avatar.wgsl` `sfx_vol`). Each W x H slice sits in a (W + 2B) x (H + 2B) cell with a
/// [`VOLUME_ATLAS_BORDER`] B of wrapped texels, so bilinear filtering repeats like UE's wrap sampler
/// and never bleeds into the neighbouring slice. HL's 64^3 noise volumes give 8 x 8 cells of 66 =
/// 528 x 528.
pub fn volume_atlas(t: &Texture, m: &crate::decode::texture::Mip) -> Result<Rgba> {
    let slice = crate::decode::texture::level_size(&t.pixel_format, m.width, m.height).ok_or_else(|| anyhow::anyhow!("{}: unknown level size", t.pixel_format))?;
    anyhow::ensure!(m.data.len() >= slice * m.depth as usize, "{}: {} B for {}x{}x{}", t.pixel_format, m.data.len(), m.width, m.height, m.depth);
    let n = volume_atlas_grid(m.depth);
    let b = VOLUME_ATLAS_BORDER;
    let (cw, ch) = (m.width + 2 * b, m.height + 2 * b);
    let mut out = Rgba::new(cw * n, ch * n);
    for z in 0..m.depth {
        let s = &m.data[z as usize * slice..(z as usize + 1) * slice];
        let img = bcn::decode_level(&t.pixel_format, m.width, m.height, s).ok_or_else(|| anyhow::anyhow!("cannot decode {} slice {z}", t.pixel_format))?;
        let (ox, oy) = ((z % n) * cw, (z / n) * ch);
        for y in 0..ch {
            let sy = (y + m.height - b) % m.height;
            for x in 0..cw {
                let sx = (x + m.width - b) % m.width;
                let si = ((sy * m.width + sx) * 4) as usize;
                let di = (((oy + y) * out.w + ox + x) * 4) as usize;
                out.d[di..di + 4].copy_from_slice(&img.d[si..si + 4]);
            }
        }
    }
    Ok(out)
}

/// Channel letters of a packed mask from its name suffix (`T_X_MRO` → MRO, `T_X_MROH` → MROH).
/// `H` (height) counts as a channel: the `__orm` variant ignores it, `__height` carries it.
pub fn packed_letters(name: &str) -> Option<Vec<char>> {
    let suf = name.rsplit('_').next()?.to_ascii_uppercase();
    let ok = (2..=4).contains(&suf.len()) && suf.chars().all(|c| "MROASXH".contains(c)) && (suf.contains('R') || suf.contains('O')) && suf != "MSK";
    ok.then(|| suf.chars().collect())
}

fn channels(t: &Texture) -> String {
    if t.is_normal_map() {
        return "rg = tangent-space normal xy (UE/DirectX green), z reconstructed".into();
    }
    if let Some(l) = packed_letters(&t.name) {
        return format!("packed mask {} (r,g,b,a)", l.iter().collect::<String>());
    }
    if t.srgb { "rgb = colour (sRGB), a = alpha".into() } else { "linear data".into() }
}

/// Everything written for one texture: (file name, bytes) + the sidecar.
pub struct TextureFiles {
    pub files: Vec<(String, Vec<u8>)>,
    /// Variant files that are a lossless per-block transform of the base chain: (file, [`Derive`]
    /// spec). With install streaming they become stubs too ([`export_with`]).
    pub derived: Vec<(String, String)>,
    pub sidecar: Value,
    pub passthrough: bool,
    pub variant_errors: Vec<String>,
}

/// A `TextureCube` as a horizontal strip of its six faces (UE face order +X −X +Y −Y +Z −Z,
/// each face in UE's own orientation), 6N × N per level, block rows interleaved so the cooked
/// blocks pass through untouched (BC6H HDR stays BC6H). The client samples it as a 2D texture
/// (`hlmaterial` cube-map glass: UE `TextureSampleParameterCube`). Levels stop where a face is
/// smaller than one block. `None` when the format can't pass through or a face is missing.
pub fn cube_strip(t: &Texture) -> Option<RawChain> {
    if !t.is_cube || t.mips.is_empty() {
        return None;
    }
    let pf = t.pixel_format.as_str();
    let fmt = gpu_format(pf, t.srgb)?;
    let (bw, bh, bytes) = crate::decode::texture::block_of(pf)?;
    let mut levels = vec![];
    let (mut w0, mut h0) = (0u32, 0u32);
    for m in &t.mips {
        if m.width < bw || m.height < bh || m.width % bw != 0 || m.height % bh != 0 {
            break;
        }
        let face = crate::decode::texture::level_size(pf, m.width, m.height)?;
        if m.data.len() < face * 6 {
            if levels.is_empty() {
                continue;
            }
            break;
        }
        if levels.is_empty() {
            (w0, h0) = (m.width, m.height);
        } else if m.width != (w0 >> levels.len()).max(1) || m.height != (h0 >> levels.len()).max(1) {
            break;
        }
        let row = ((m.width / bw) * bytes) as usize;
        let rows = (m.height / bh) as usize;
        let mut out = Vec::with_capacity(face * 6);
        for r in 0..rows {
            for f in 0..6 {
                let o = f * face + r * row;
                out.extend_from_slice(&m.data[o..o + row]);
            }
        }
        levels.push(out);
    }
    if levels.is_empty() {
        return None;
    }
    Some(RawChain { format: fmt, w: w0 * 6, h: h0, levels, source: pf.to_owned() })
}

pub fn export(t: &Texture) -> Result<TextureFiles> {
    let name = &t.name;
    if let Some(c) = cube_strip(t) {
        let files = vec![(format!("{name}.ktx2"), ktx2::write(c.format, c.w, c.h, &c.levels)?)];
        let sidecar = json!({
            "path": t.path,
            "class": t.class,
            "width": c.w,
            "height": c.h,
            "pixel_format": t.pixel_format,
            "srgb": t.srgb,
            "compression_settings": t.compression_settings,
            "lod_group": t.lod_group,
            "is_normal_map": false,
            "file": format!("{name}.ktx2"),
            "container": "ktx2",
            "gpu_format": c.format.name(),
            "mips": c.levels.len(),
            "passthrough": true,
            "passthrough_skipped": Value::Null,
            "channels": "cube map: six faces in a horizontal strip (+X -X +Y -Y +Z -Z, UE orientation)",
            "cube_strip": true,
            "variants": Value::Object(Map::new()),
        });
        return Ok(TextureFiles { files, sidecar, passthrough: true, variant_errors: vec![], derived: vec![] });
    }
    let raw = raw_mips(t);
    let mut decoded: Option<Rgba> = None;
    let mut files = vec![];
    let (fmt, w, h, mips, why) = match &raw {
        Ok(r) => {
            files.push((format!("{name}.ktx2"), ktx2::write(r.format, r.w, r.h, &r.levels)?));
            (r.format, r.w, r.h, r.levels.len(), None)
        }
        Err(why) => {
            let px = decode_rgba(t)?;
            let fmt = if t.srgb { VkFormat::R8G8B8A8Srgb } else { VkFormat::R8G8B8A8Unorm };
            let chain = bcn::mips(px.clone(), t.srgb);
            let levels: Vec<Vec<u8>> = chain.iter().map(|l| l.d.clone()).collect();
            files.push((format!("{name}.ktx2"), ktx2::write(fmt, px.w, px.h, &levels)?));
            let n = levels.len();
            let (w, h) = (px.w, px.h);
            decoded = Some(px);
            (fmt, w, h, n, Some(why.clone()))
        }
    };
    let mut variants = Map::new();
    let mut variant_errors = vec![];
    let mut derived: Vec<(String, String)> = vec![];
    if let Some(letters) = packed_letters(name) {
        if let Err(e) = orm_variant(t, &letters, raw.as_ref().ok(), &mut decoded, &mut files, &mut variants, &mut derived) {
            variant_errors.push(format!("orm variant failed: {e:#}"));
        }
        if let Some(hc) = letters.iter().position(|&c| c == 'H')
            && let Err(e) = height_variant(t, hc, raw.as_ref().ok(), &mut decoded, &mut files, &mut variants)
        {
            variant_errors.push(format!("height variant failed: {e:#}"));
        }
    }
    if name.to_ascii_uppercase().ends_with("_A")
        && let Err(e) = alpha_variant(t, raw.as_ref().ok(), &mut decoded, &mut files, &mut variants)
    {
        variant_errors.push(format!("alpha variant failed: {e:#}"));
    }
    let sidecar = json!({
        "path": t.path,
        "class": t.class,
        "width": w,
        "height": h,
        "pixel_format": t.pixel_format,
        "srgb": t.srgb,
        "compression_settings": t.compression_settings,
        "lod_group": t.lod_group,
        "is_normal_map": t.is_normal_map(),
        "file": format!("{name}.ktx2"),
        "container": "ktx2",
        "gpu_format": fmt.name(),
        "mips": mips,
        "passthrough": why.is_none(),
        "passthrough_skipped": why,
        "channels": channels(t),
        "variants": Value::Object(variants),
    });
    Ok(TextureFiles { files, sidecar, passthrough: raw.is_ok(), variant_errors, derived })
}

fn decoded_or<'a>(t: &Texture, d: &'a mut Option<Rgba>) -> Result<&'a Rgba> {
    if d.is_none() {
        *d = Some(decode_rgba(t)?);
    }
    Ok(d.as_ref().unwrap())
}

/// A base level BCn can hold: GPUs need its size in whole 4×4 blocks (a 1×1 or 2×2 source —
/// e.g. `T_HUM_F_Hat_StrawHat01_SRO` — would make an invalid texture), so a smaller or odd
/// image is scaled up (nearest) to the next multiple of 4.
fn block_aligned(o: Rgba) -> Rgba {
    if o.w.is_multiple_of(4) && o.h.is_multiple_of(4) {
        return o;
    }
    let (w, h) = (o.w.div_ceil(4) * 4, o.h.div_ceil(4) * 4);
    let mut n = Rgba::new(w, h);
    for y in 0..h {
        for x in 0..w {
            let si = (((y * o.h / h) * o.w + x * o.w / w) * 4) as usize;
            let di = ((y * w + x) * 4) as usize;
            n.d[di..di + 4].copy_from_slice(&o.d[si..si + 4]);
        }
    }
    n
}

/// Where a BC1 (DXT1) mask keeps its occlusion when its name puts `O` in alpha, which BC1 can't
/// hold: an `X` slot right before it carries it (render lead v29: `T_HUM_Head_Teeth_SRXO`, whose
/// MM_Teeth graph reads `AmbientOcclusion = SR.b`; mean B 0.17, so teeth lost all their AO and
/// glowed in shade). Otherwise none.
fn dxt1_ao_slot(letters: &[char]) -> Option<usize> {
    (letters.len() == 4 && letters[3] == 'O' && letters[2] == 'X').then_some(2)
}

/// A cached texture sidecar written before [`dxt1_ao_slot`]: a BC1 `..XO` mask whose `__orm` has
/// no occlusion. Callers that reuse cached files re-export such a texture once.
pub fn sidecar_predates_dxt1_ao(sidecar: &Value) -> bool {
    let letters: Vec<char> = sidecar.pointer("/variants/orm/letters").and_then(Value::as_str).unwrap_or("").chars().collect();
    sidecar.get("pixel_format").and_then(Value::as_str) == Some("PF_DXT1")
        && dxt1_ao_slot(&letters).is_some()
        && sidecar.pointer("/variants/orm/ao_in_r").and_then(Value::as_bool) != Some(true)
}

fn orm_variant(t: &Texture, letters: &[char], raw: Option<&RawChain>, decoded: &mut Option<Rgba>, files: &mut Vec<(String, Vec<u8>)>, variants: &mut Map<String, Value>, derived: &mut Vec<(String, String)>) -> Result<()> {
    let find = |c: char| letters.iter().position(|&x| x == c);
    let mut ao = find('O').or_else(|| find('A'));
    let r = find('R');
    let m = find('M');
    let src = raw.map(|r| r.source.as_str());
    if ao == Some(3) && src == Some("PF_DXT1") {
        ao = dxt1_ao_slot(letters);
    }
    let lossless = raw.is_some() && matches!(src, Some("PF_DXT1") | Some("PF_DXT5")) && r != Some(3) && m != Some(3);
    let name = &t.name;
    let orm_file = format!("{name}__orm.ktx2");
    let mut ao_file = None;
    let levels_out;
    if lossless {
        let raw = raw.unwrap();
        let bb = if src == Some("PF_DXT1") { 8 } else { 16 };
        let sr = match ao {
            Some(a) if a < 3 => Src::Ch(a),
            _ => Src::Const(255),
        };
        let sg = r.map_or(Src::Const(255), Src::Ch);
        let sb = m.map_or(Src::Const(0), Src::Ch);
        let d = Derive::PermuteBc1 { bb, r: sr, g: sg, b: sb };
        let levels: Vec<Vec<u8>> = raw.levels.iter().map(|l| d.apply(l)).collect();
        files.push((orm_file.clone(), ktx2::write(VkFormat::Bc1RgbaUnorm, raw.w, raw.h, &levels)?));
        derived.push((orm_file.clone(), d.spec()));
        levels_out = levels.len();
        if ao == Some(3) {
            let f = format!("{name}__ao.ktx2");
            let lv: Vec<Vec<u8>> = raw.levels.iter().map(|l| Derive::Bc3AlphaBc4.apply(l)).collect();
            files.push((f.clone(), ktx2::write(VkFormat::Bc4Unorm, raw.w, raw.h, &lv)?));
            derived.push((f.clone(), Derive::Bc3AlphaBc4.spec()));
            ao_file = Some(f);
        }
    } else {
        let px = decoded_or(t, decoded)?;
        let mut o = Rgba::new(px.w, px.h);
        for i in 0..(px.w * px.h) as usize {
            let s = &px.d[i * 4..i * 4 + 4];
            o.d[i * 4] = ao.map_or(255, |a| s[a]);
            o.d[i * 4 + 1] = r.map_or(255, |x| s[x]);
            o.d[i * 4 + 2] = m.map_or(0, |x| s[x]);
            o.d[i * 4 + 3] = 255;
        }
        let o = block_aligned(o);
        let (w, h) = (o.w, o.h);
        let chain = bcn::mips(o, false);
        let levels: Vec<Vec<u8>> = chain.iter().map(|l| bcn::encode(l, bcn::Kind::Bc1)).collect();
        files.push((orm_file.clone(), ktx2::write(VkFormat::Bc1RgbaUnorm, w, h, &levels)?));
        levels_out = levels.len();
    }
    variants.insert(
        "orm".into(),
        json!({
            "file": orm_file,
            "gpu_format": "BC1_RGBA_UNORM",
            "channels": "r = occlusion, g = roughness, b = metallic",
            "letters": letters.iter().collect::<String>(),
            "ao_in_r": ao_file.is_none() && ao.is_some(),
            "lossless": lossless,
            "mips": levels_out,
        }),
    );
    if let Some(f) = ao_file {
        variants.insert("ao".into(), json!({"file": f, "gpu_format": "BC4_UNORM", "channels": "r = occlusion", "lossless": true}));
    }
    Ok(())
}

/// `__height`: the packed mask's `H` channel (UE's HeightLerp / BumpOffset height, terrain
/// `LB_HeightBlend`) as BC4 — a lossless copy of BC3's alpha block, else decoded and re-encoded.
fn height_variant(t: &Texture, channel: usize, raw: Option<&RawChain>, decoded: &mut Option<Rgba>, files: &mut super::Files, variants: &mut Map<String, Value>) -> Result<()> {
    let file = format!("{}__height.ktx2", t.name);
    let lossless = match raw {
        Some(r) if channel == 3 && r.source == "PF_DXT5" => {
            let lv: Vec<Vec<u8>> = r.levels.iter().map(|l| bcn::bc3_alpha_as_bc4(l)).collect();
            files.push((file.clone(), ktx2::write(VkFormat::Bc4Unorm, r.w, r.h, &lv)?));
            true
        }
        _ => {
            if channel == 3 && raw.is_some_and(|r| r.source == "PF_DXT1") {
                bail!("BC1 has no height channel");
            }
            let px = decoded_or(t, decoded)?;
            let mut o = Rgba::new(px.w, px.h);
            for i in 0..(px.w * px.h) as usize {
                let h = px.d[i * 4 + channel];
                o.d[i * 4..i * 4 + 4].copy_from_slice(&[h, h, h, 255]);
            }
            let o = block_aligned(o);
            let (w, h) = (o.w, o.h);
            let chain = bcn::mips(o, false);
            let lv: Vec<Vec<u8>> = chain.iter().map(|l| bcn::encode(l, bcn::Kind::Bc4R)).collect();
            if lv.is_empty() {
                bail!("empty chain");
            }
            files.push((file.clone(), ktx2::write(VkFormat::Bc4Unorm, w, h, &lv)?));
            false
        }
    };
    variants.insert("height".into(), json!({"file": file, "gpu_format": "BC4_UNORM", "channels": "r = height", "lossless": lossless}));
    Ok(())
}

fn alpha_variant(t: &Texture, raw: Option<&RawChain>, decoded: &mut Option<Rgba>, files: &mut super::Files, variants: &mut Map<String, Value>) -> Result<()> {
    let file = format!("{}__alpha.ktx2", t.name);
    let lossless = match raw {
        Some(r) if r.source == "PF_BC4" => {
            let lv: Vec<Vec<u8>> = r.levels.iter().map(|l| bcn::bc4_as_bc3_alpha_white(l)).collect();
            files.push((file.clone(), ktx2::write(VkFormat::Bc3Srgb, r.w, r.h, &lv)?));
            true
        }
        _ => {
            let px = decoded_or(t, decoded)?;
            let mut o = Rgba::new(px.w, px.h);
            for i in 0..(px.w * px.h) as usize {
                o.d[i * 4..i * 4 + 4].copy_from_slice(&[255, 255, 255, px.d[i * 4]]);
            }
            let o = block_aligned(o);
            let (w, h) = (o.w, o.h);
            let chain = bcn::mips(o, false);
            let lv: Vec<Vec<u8>> = chain.iter().map(|l| bcn::encode(l, bcn::Kind::Bc3)).collect();
            if lv.is_empty() {
                bail!("empty chain");
            }
            files.push((file.clone(), ktx2::write(VkFormat::Bc3Srgb, w, h, &lv)?));
            false
        }
    };
    variants.insert("alpha".into(), json!({"file": file, "gpu_format": "BC3_SRGB", "channels": "rgb = white, a = source red", "lossless": lossless}));
    Ok(())
}

#[cfg(test)]
mod cube_tests {
    use super::*;
    use crate::decode::texture::Mip;

    #[test]
    fn cube_strip_interleaves_block_rows() {
        // 8×8 BC6H faces: 2×2 blocks of 16 bytes; block byte = face * 16 + block row * 4 + block col.
        let face = |f: u8| -> Vec<u8> { (0..4u8).flat_map(|b| std::iter::repeat_n(f * 16 + (b / 2) * 4 + b % 2, 16)).collect() };
        let data: Vec<u8> = (0..6u8).flat_map(face).collect();
        let t = Texture {
            path: "/Game/T".into(),
            name: "T_Cube".into(),
            class: "TextureCube".into(),
            pixel_format: "PF_BC6H".into(),
            width: 8,
            height: 8,
            srgb: false,
            compression_settings: "TC_HDR".into(),
            lod_group: "TEXTUREGROUP_World".into(),
            is_virtual: false,
            is_cube: true,
            slices: 6,
            mips: vec![Mip { width: 8, height: 8, depth: 1, data, source: "test" }, Mip { width: 4, height: 4, depth: 1, data: vec![0; 6 * 16], source: "test" }],
            vt_raw: vec![],
            vt_pos: 0,
        };
        let c = cube_strip(&t).expect("strip");
        assert_eq!((c.w, c.h, c.levels.len()), (48, 8, 2));
        let l0 = &c.levels[0];
        assert_eq!(l0.len(), 6 * 4 * 16);
        // Row 0: faces 0..5, each two blocks (cols 0, 1); then row 1.
        let blocks: Vec<u8> = l0.chunks(16).map(|b| b[0]).collect();
        assert_eq!(&blocks[..4], &[0, 1, 16, 17]);
        assert_eq!(&blocks[10..12], &[80, 81]);
        assert_eq!(&blocks[12..14], &[4, 5]);
        assert_eq!(c.levels[1].len(), 6 * 16);
    }
}

#[cfg(test)]
mod volume_tests {
    use super::*;
    use crate::decode::texture::Mip;

    #[test]
    fn volume_atlas_wraps_each_slice_in_its_cell() {
        // 2x2x4 RGBA8: texel byte r = z * 16 + y * 2 + x.
        let data: Vec<u8> = (0..4u8).flat_map(|z| (0..4u8).flat_map(move |i| [z * 16 + i, 0, 0, 255])).collect();
        let m = Mip { width: 2, height: 2, depth: 4, data, source: "test" };
        let t = Texture {
            path: "/Game/V".into(),
            name: "V".into(),
            class: "VolumeTexture".into(),
            pixel_format: "PF_R8G8B8A8".into(),
            width: 2,
            height: 2,
            srgb: false,
            compression_settings: "TC_Default".into(),
            lod_group: "TEXTUREGROUP_World".into(),
            is_virtual: false,
            is_cube: false,
            slices: 4,
            mips: vec![m.clone()],
            vt_raw: vec![],
            vt_pos: 0,
        };
        let a = volume_atlas(&t, &m).expect("atlas");
        // 2 x 2 cells of (2 + 2) texels.
        assert_eq!((a.w, a.h, volume_atlas_grid(4)), (8, 8, 2));
        let r = |x: u32, y: u32| a.d[((y * a.w + x) * 4) as usize];
        // Slice 0 interior at (1..3, 1..3); the border wraps: cell (0, 0) holds slice texel (1, 1).
        assert_eq!((r(1, 1), r(2, 1), r(1, 2)), (0, 1, 2));
        assert_eq!(r(0, 0), 3);
        assert_eq!(r(3, 1), 0, "the right border repeats the slice's first column");
        // Slice 3 in cell (1, 1): its texel (0, 0) at (5, 5).
        assert_eq!(r(5, 5), 48);
        assert_eq!(volume_atlas_grid(64), 8);
    }
}

#[cfg(test)]
mod stream_tests {
    use super::*;
    use crate::decode::texture::Mip;

    /// A 128x128 DXT1 packed mask (`_ORM`) with arbitrary block bytes, full chain down to 4x4.
    fn orm_texture() -> Texture {
        let mut mips = vec![];
        let (mut w, mut seed) = (128u32, 7u32);
        while w >= 4 {
            let n = ((w / 4) * (w / 4) * 8) as usize;
            let data: Vec<u8> = (0..n)
                .map(|_| {
                    seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                    (seed >> 16) as u8
                })
                .collect();
            mips.push(Mip { width: w, height: w, depth: 1, data, source: "test" });
            w /= 2;
        }
        Texture {
            path: "/Game/T/T_Test_ORM".into(),
            name: "T_Test_ORM".into(),
            class: "Texture2D".into(),
            pixel_format: "PF_DXT1".into(),
            width: 128,
            height: 128,
            srgb: false,
            compression_settings: "TC_Masks".into(),
            lod_group: "TEXTUREGROUP_World".into(),
            is_virtual: false,
            is_cube: false,
            slices: 1,
            mips,
            vt_raw: vec![],
            vt_pos: 0,
        }
    }

    #[test]
    fn derive_specs_round_trip_and_unknown_is_an_error() {
        let d = Derive::PermuteBc1 { bb: 8, r: Src::Ch(0), g: Src::Const(255), b: Src::Ch(2) };
        assert_eq!(Derive::parse(&d.spec()).unwrap().spec(), d.spec());
        assert_eq!(Derive::parse("bc3a_bc4").unwrap().spec(), "bc3a_bc4");
        for bad in ["", "permute_bc1 8 c0 c1", "permute_bc1 9 c0 c1 c2", "permute_bc1 8 c0 c9 c2", "permute_bc1 8 x0 c1 c2", "bc7_magic"] {
            assert!(Derive::parse(bad).is_err(), "{bad:?} must be rejected");
        }
    }

    /// The stubs' tail levels equal derive(base tail): no seam between a file's own levels and the
    /// install's (texstream joins the two in one chain).
    #[test]
    fn stub_tails_equal_derived_base_tail() {
        let t = orm_texture();
        let opts = ExportOpts { zstd: Some(3), max_dim: Some(64) };
        let out = export_with(&t, &opts).unwrap();
        let file = |n: &str| out.files.iter().find(|(f, _)| f == n).map(|(_, b)| b.clone()).unwrap_or_else(|| panic!("{n} missing"));
        // Base stub: levels 64.. of the base chain, the 128 level left to the install.
        let (bi, bl) = ktx2::read_levels(&file("T_Test_ORM.ktx2")).unwrap();
        assert_eq!(bi.external_top, Some((1, "/Game/T/T_Test_ORM".to_owned())));
        assert_eq!(bi.derive, None);
        assert_eq!((bi.width, bl.len()), (64, t.mips.len() - 1));
        for (k, l) in bl.iter().enumerate() {
            assert_eq!(l, &t.mips[k + 1].data, "base tail level {k}");
        }
        // __orm stub: derive(base) for the same levels, and its derive spec for the rest.
        let (oi, ol) = ktx2::read_levels(&file("T_Test_ORM__orm.ktx2")).unwrap();
        assert_eq!(oi.external_top, Some((1, "/Game/T/T_Test_ORM".to_owned())));
        let d = Derive::parse(oi.derive.as_deref().expect("orm derive spec")).unwrap();
        assert_eq!(ol.len(), bl.len());
        for (k, l) in ol.iter().enumerate() {
            assert_eq!(l, &d.apply(&t.mips[k + 1].data), "orm tail level {k}");
        }
        // And the install level the stub leaves out is the same transform of the base top level.
        let full = export(&t).unwrap();
        let (_, full_orm) = ktx2::read_levels(&full.files.iter().find(|(f, _)| f == "T_Test_ORM__orm.ktx2").unwrap().1).unwrap();
        assert_eq!(full_orm[0], d.apply(&t.mips[0].data));
    }

    /// What `decode_object_tail` gives: the levels above `max` zero-filled at their stored size.
    fn tail_of(t: &Texture, max: u32) -> Texture {
        let mut t = t.clone();
        for m in t.mips.iter_mut().filter(|m| crate::decode::texture::skipped_by_tail(m.width, m.height, max)) {
            m.data = vec![0; m.data.len()];
        }
        t
    }

    /// A tail-decoded plain texture writes exactly the full decode's files and sidecar (cold
    /// first-run conversion reads only the levels the cache keeps); one with variants, or whose
    /// unread levels would reach a file, is refused.
    #[test]
    fn tail_export_is_byte_identical_or_refused() {
        let opts = ExportOpts { zstd: Some(3), max_dim: Some(32) };
        let mut plain = orm_texture();
        plain.name = "T_Test_D".into();
        plain.path = "/Game/T/T_Test_D".into();
        let full = export_with(&plain, &opts).unwrap();
        let tail = export_tail(&tail_of(&plain, 32), &opts).unwrap().expect("a plain chain exports from its tail");
        assert_eq!(full.files, tail.files);
        assert_eq!(full.sidecar, tail.sidecar);
        assert_eq!(full.sidecar["external_top"], json!(2));
        // Variants may re-encode from the top level: never from a tail.
        assert!(export_tail(&tail_of(&orm_texture(), 32), &opts).unwrap().is_none());
        // Nothing left to the install (no max_dim): the zeroed levels would be written.
        assert!(export_tail(&tail_of(&plain, 32), &ExportOpts { zstd: Some(3), max_dim: None }).unwrap().is_none());
        // A chain that does not start at the top mip (its first level is short): the unread level is
        // not one export_with drops, so refused.
        let mut odd = tail_of(&plain, 32);
        odd.mips[0].data.truncate(8);
        assert!(export_tail(&odd, &opts).unwrap().is_none());
    }

    /// The install's world textures: every one `export_tail` takes from `decode_object_tail` is
    /// byte for byte the full decode's export. Needs a local install:
    /// `OPENHL_TAIL_SAMPLE=<n> cargo test -p hlassets --lib --release -- --ignored tail_export_matches_the_install --nocapture`.
    #[test]
    #[ignore]
    fn tail_export_matches_the_install() {
        use crate::{decode::texture, locate, provider::Provider, zen::Object};
        let install = locate::find_install().expect("no install");
        let p = Provider::for_install(&install).expect("provider");
        let n: usize = std::env::var("OPENHL_TAIL_SAMPLE").ok().and_then(|v| v.parse().ok()).unwrap_or(1500);
        let mut paths: Vec<String> = p.packages().filter(|(_, path, map)| !map && path.starts_with("/Game/Environment") && path.rsplit('/').next().is_some_and(|l| l.starts_with("T_"))).map(|(_, path, _)| path.to_owned()).collect();
        paths.sort();
        let step = (paths.len() / n.max(1)).max(1);
        let opts = cache_opts(true);
        let (mut same, mut refused, mut read_full, mut read_tail) = (0usize, 0usize, 0u64, 0u64);
        let mut bad = vec![];
        for path in paths.iter().step_by(step).take(n) {
            let Ok(h) = p.header_by_path(path) else { continue };
            let Some(idx) = h.main_export() else { continue };
            let Ok(o) = Object::load(&p, h, idx) else { continue };
            let (Ok(full), Ok(tail)) = (texture::decode_object(&p, &o), texture::decode_object_tail(&p, &o, CACHE_MAX_DIM)) else { continue };
            let Ok(want) = export_with(&full, &opts) else { continue };
            match export_tail(&tail, &opts).unwrap() {
                Some(got) => {
                    if got.files != want.files || got.sidecar != want.sidecar {
                        bad.push(path.clone());
                    }
                    same += 1;
                    read_full += full.mips.iter().map(|m| m.data.len() as u64).sum::<u64>();
                    read_tail += tail.mips.iter().filter(|m| !texture::skipped_by_tail(m.width, m.height, CACHE_MAX_DIM)).map(|m| m.data.len() as u64).sum::<u64>();
                }
                None => refused += 1,
            }
        }
        eprintln!(
            "tail export: {same} from the tail ({} differ), {refused} refused (decoded whole) of {} sampled; payload read {:.1} MiB instead of {:.1} MiB",
            bad.len(),
            same + refused,
            read_tail as f64 / 1048576.0,
            read_full as f64 / 1048576.0
        );
        assert!(bad.is_empty(), "differ: {:?}", &bad[..bad.len().min(20)]);
        assert!(same > 0);
    }
}

#[cfg(test)]
mod dxt1_ao_tests {
    use super::*;

    /// v29: a BC1 `SRXO` mask (HL's teeth) takes its occlusion from the `X` slot; other layouts keep
    /// theirs, and only the old BC1 `..XO` sidecars count as stale.
    #[test]
    fn dxt1_teeth_mask_keeps_its_occlusion() {
        assert_eq!(dxt1_ao_slot(&['S', 'R', 'X', 'O']), Some(2));
        assert_eq!(dxt1_ao_slot(&['M', 'R', 'O']), None);
        assert_eq!(dxt1_ao_slot(&['S', 'R', 'O', 'H']), None);
        let old = json!({"pixel_format": "PF_DXT1", "variants": {"orm": {"letters": "SRXO", "ao_in_r": false}}});
        let new = json!({"pixel_format": "PF_DXT1", "variants": {"orm": {"letters": "SRXO", "ao_in_r": true}}});
        let bc3 = json!({"pixel_format": "PF_DXT5", "variants": {"orm": {"letters": "SRXO", "ao_in_r": false}}});
        assert!(sidecar_predates_dxt1_ao(&old));
        assert!(!sidecar_predates_dxt1_ao(&new));
        assert!(!sidecar_predates_dxt1_ao(&bc3));
    }
}
