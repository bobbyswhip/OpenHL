//! Moving-portrait flipbooks (docs/design/objects-format.md "Moving portraits"): HL's
//! `Movies/Atlas/*.bk2` loops decoded by the external `binkhelper` (tools/binkhelper: raw YCrCb,
//! no Bink code is linked here) and packed into 4096² BC1-sRGB pages + `flipbook.json`, the layout
//! hlconv's `video` wrote and the client's `objects::video` plays. Frames are every `frame_step`-th,
//! box-downscaled by the helper to `max_dim`; each page is a grid of frames with a full mip chain.

use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;
use serde_json::{Value, json};

use super::ktx2::{self, VkFormat};
use crate::decode::bcn::{self, Rgba};

const PAGE: u32 = 4096;

/// Converts `bk2` into `<out>/flipbook.json` + `page_NNN.ktx2`. Skips when `flipbook.json` exists
/// (unless `force`). Returns the number of frames kept.
pub fn convert(helper: &Path, bk2: &Path, out: &Path, max_dim: u32, frame_step: u32, force: bool) -> Result<u32> {
    convert_with(helper, bk2, out, max_dim, frame_step, force, &|| false)
}

/// [`convert`] for a background caller: the helper runs at below-normal priority with no console
/// window (Windows), and is killed as soon as `cancel()` is true (the client is quitting). A
/// half-done conversion leaves nothing behind but `_tmp`: `flipbook.json` is written last.
pub fn convert_with(helper: &Path, bk2: &Path, out: &Path, max_dim: u32, frame_step: u32, force: bool, cancel: &dyn Fn() -> bool) -> Result<u32> {
    if out.join("flipbook.json").is_file() && !force {
        return Ok(0);
    }
    let tmp = out.join("_tmp");
    // A previous run's leftovers (killed mid-way): start clean. Only our own scratch dir.
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;
    let mut cmd = std::process::Command::new(helper);
    cmd.arg(bk2).arg(&tmp).args(["--max-dim", &max_dim.to_string()]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // BELOW_NORMAL_PRIORITY_CLASS | CREATE_NO_WINDOW
        cmd.creation_flags(0x0000_4000 | 0x0800_0000);
    }
    let mut child = cmd.spawn().with_context(|| format!("running {}", helper.display()))?;
    let st = loop {
        if let Some(st) = child.try_wait()? {
            break st;
        }
        if cancel() {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_dir_all(&tmp);
            bail!("cancelled");
        }
        std::thread::sleep(std::time::Duration::from_millis(150));
    };
    if !st.success() {
        let mut msg = String::new();
        if let Some(mut e) = child.stderr.take() {
            let _ = e.read_to_string(&mut msg);
        }
        let _ = std::fs::remove_dir_all(&tmp);
        bail!("binkhelper failed on {} ({st}): {}", bk2.display(), msg.trim());
    }
    let r = pack(&tmp, bk2, out, frame_step);
    let _ = std::fs::remove_file(tmp.join("video.yuv"));
    let _ = std::fs::remove_file(tmp.join("info.json"));
    let _ = std::fs::remove_dir(&tmp);
    r
}

fn pack(tmp: &Path, bk2: &Path, out: &Path, frame_step: u32) -> Result<u32> {
    let info: Value = serde_json::from_slice(&std::fs::read(tmp.join("info.json"))?)?;
    let v = info.get("video").filter(|v| !v.is_null()).context("no video info")?;
    let (w, h) = (v["width"].as_u64().unwrap_or(0) as u32, v["height"].as_u64().unwrap_or(0) as u32);
    let (cw, ch) = (v["chroma_width"].as_u64().unwrap_or(0) as u32, v["chroma_height"].as_u64().unwrap_or(0) as u32);
    let count = v["frame_count"].as_u64().unwrap_or(0) as u32;
    let frame_bytes = v["frame_bytes"].as_u64().unwrap_or(0) as usize;
    let alpha = info["alpha"].as_bool().unwrap_or(false);
    ensure!(w > 0 && h > 0 && count > 0 && frame_bytes > 0, "empty video");
    ensure!(w <= PAGE && h <= PAGE, "tile {w}x{h} bigger than a page");
    let cs: Vec<f32> = info["colorspace"].as_array().context("colorspace")?.iter().map(|x| x.as_f64().unwrap_or(0.0) as f32).collect();
    ensure!(cs.len() >= 16, "colorspace");
    let fps = info["fps"].as_f64().unwrap_or(30.0);
    let step = frame_step.max(1);
    let (cols, rows) = (PAGE / w, PAGE / h);
    let per_page = cols * rows;
    let mut file = std::io::BufReader::with_capacity(1 << 20, std::fs::File::open(tmp.join("video.yuv"))?);
    let mut buf = vec![0u8; frame_bytes];
    let mut page = Rgba::new(PAGE, PAGE);
    let (mut kept, mut pages) = (0u32, vec![]);
    let flush = |page: &mut Rgba, idx: usize, pages: &mut Vec<String>| -> Result<()> {
        let chain = bcn::mips(std::mem::replace(page, Rgba::new(PAGE, PAGE)), true);
        let levels: Vec<Vec<u8>> = chain.par_iter().map(|l| bcn::encode(l, bcn::Kind::Bc1)).collect();
        let name = format!("page_{idx:03}.ktx2");
        std::fs::write(out.join(&name), ktx2::write(VkFormat::Bc1RgbaSrgb, PAGE, PAGE, &levels)?)?;
        pages.push(name);
        Ok(())
    };
    for f in 0..count {
        file.read_exact(&mut buf).with_context(|| format!("frame {f}"))?;
        if f % step != 0 {
            continue;
        }
        let slot = kept % per_page;
        let (ox, oy) = ((slot % cols) * w, (slot / cols) * h);
        let (yp, rest) = buf.split_at((w * h) as usize);
        let (crp, rest) = rest.split_at((cw * ch) as usize);
        let cbp = &rest[..(cw * ch) as usize];
        for y in 0..h {
            for x in 0..w {
                let yy = yp[(y * w + x) as usize] as f32 / 255.0;
                let ci = ((y / 2).min(ch - 1) * cw + (x / 2).min(cw - 1)) as usize;
                let (cr, cb) = (crp[ci] as f32 / 255.0, cbp[ci] as f32 / 255.0);
                let o = (((oy + y) * PAGE + ox + x) * 4) as usize;
                for c in 0..3 {
                    let v = yy * cs[12 + c] + cr * cs[c] + cb * cs[4 + c] + cs[8 + c];
                    page.d[o + c] = (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                }
                page.d[o + 3] = 255;
            }
        }
        kept += 1;
        if kept % per_page == 0 {
            flush(&mut page, pages.len(), &mut pages)?;
        }
    }
    if kept % per_page != 0 {
        flush(&mut page, pages.len(), &mut pages)?;
    }
    if kept == 0 {
        bail!("no frames kept");
    }
    let bytes: u64 = pages.iter().filter_map(|p| std::fs::metadata(out.join(p)).ok()).map(|m| m.len()).sum();
    let j = json!({
        "format": "openhl-flipbook/1",
        "source": bk2.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        "fps": fps / step as f64, "source_fps": fps, "frame_step": step, "frame_count": kept,
        "duration_s": count as f64 / fps, "source_size": [info["width"], info["height"]],
        "tile": [w, h], "page_size": [PAGE, PAGE], "cols": cols, "rows": rows, "frames_per_page": per_page,
        "mip_levels": 13, "texture_format": "BC1_RGBA_SRGB", "pages": pages, "bytes": bytes,
    });
    let _ = alpha;
    std::fs::write(out.join("flipbook.json"), serde_json::to_vec_pretty(&j)?)?;
    Ok(kept)
}
