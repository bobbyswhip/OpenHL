//! Dev-only: mean / max linear RGB of one mip of a cached BC6H KTX2 (e.g. a cube strip), to see
//! what radiance an HDR texture really holds.
//!
//! ```text
//! cargo run --release -p hlassets --example ktx_stats -- <file.ktx2> [mip, default 4]
//! ```
use anyhow::{Context, bail};

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let b = std::fs::read(args.first().context("ktx2 path")?)?;
    let mip: usize = args.get(1).map(|s| s.parse()).transpose()?.unwrap_or(4);
    let (w, h, levels, scheme) = (u32_at(&b, 20) as usize, u32_at(&b, 24) as usize, u32_at(&b, 40) as usize, u32_at(&b, 44));
    if scheme != 0 {
        bail!("supercompression {scheme} not supported");
    }
    let mip = mip.min(levels.saturating_sub(1));
    let o = 80 + mip * 24;
    let (off, len) = (u64_at(&b, o) as usize, u64_at(&b, o + 8) as usize);
    let (mw, mh) = ((w >> mip).max(1), (h >> mip).max(1));
    let px = hlassets::decode::bc6h::decode_image(&b[off..off + len], mw, mh);
    let n = px.len().max(1) as f32;
    let mut sum = [0f32; 3];
    let mut max = [0f32; 3];
    for p in &px {
        for c in 0..3 {
            sum[c] += p[c];
            max[c] = max[c].max(p[c]);
        }
    }
    println!("{w}x{h}, {levels} mips; mip {mip} {mw}x{mh}: mean {:?} max {max:?}", sum.map(|s| s / n));
    // Per face of a six-face strip.
    if mw == mh * 6 {
        for f in 0..6 {
            let mut s = [0f32; 3];
            for y in 0..mh {
                for x in 0..mh {
                    let p = px[y * mw + f * mh + x];
                    for c in 0..3 {
                        s[c] += p[c];
                    }
                }
            }
            println!("  face {f}: mean {:?}", s.map(|v| v / (mh * mh) as f32));
        }
    }
    Ok(())
}
