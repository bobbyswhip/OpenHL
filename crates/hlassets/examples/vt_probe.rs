//! Dev-only: a virtual texture's cooked `FVirtualTextureBuiltData` header, and (with `--ppm <out>`
//! [mip]) the reassembled mip as a PNG via `decode::texture::virtual_mip`.
//!
//! ```text
//! cargo run --release -p hlassets --example vt_probe -- /Game/UI/HUD/MiniMap/MiniMapTiles/Overland/UI_T_MiniMap_Overland_8192_D
//! ```
use anyhow::Context;
use hlassets::{locate, provider::Provider};

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let path = args.first().context("texture path")?;
    let p = Provider::for_install(&locate::find_install()?)?;
    let t = hlassets::decode::texture::decode(&p, path)?;
    println!("{} {} virtual={} vt_raw={} bytes at {}", t.path, t.pixel_format, t.is_virtual, t.vt_raw.len(), t.vt_pos);
    let b = &t.vt_raw;
    for (i, c) in b.chunks(4).take(64).enumerate() {
        let v = u32::from_le_bytes([c[0], *c.get(1).unwrap_or(&0), *c.get(2).unwrap_or(&0), *c.get(3).unwrap_or(&0)]);
        println!("{:4}: {:10} 0x{:08x} {:?}", i * 4, v, v, String::from_utf8_lossy(c));
    }
    let tail = 21988.min(b.len());
    println!("tail from {tail}:");
    for c in b[tail..].chunks(16) {
        println!("{}  {:?}", c.iter().map(|x| format!("{x:02x}")).collect::<Vec<_>>().join(" "), String::from_utf8_lossy(c));
    }
    if let Some(i) = args.iter().position(|a| a == "--ppm") {
        let out = args.get(i + 1).context("--ppm <out.ppm> [max_dim]")?;
        let max: u32 = args.get(i + 2).map(|s| s.parse()).transpose()?.unwrap_or(2048);
        let v = hlassets::decode::texture::decode_virtual(&p, path, max)?;
        println!("assembled {} levels, top {}x{} {}", v.mips.len(), v.width, v.height, v.pixel_format);
        let img = hlassets::export::texture::decode_rgba(&v)?;
        let mut ppm = format!("P6
{} {}
255
", img.w, img.h).into_bytes();
        ppm.extend(img.d.chunks(4).flat_map(|c| [c[0], c[1], c[2]]));
        std::fs::write(out, ppm)?;
        println!("wrote {out}");
    }
    Ok(())
}
