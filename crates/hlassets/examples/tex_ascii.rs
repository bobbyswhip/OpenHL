//! Dev-only: prints a BC7 texture's mip 0 as a coarse ASCII map of R, G, B and A (0-9), to see what a mask holds.
use hlassets::{decode::{bc7, texture}, locate, provider::Provider};

fn main() -> anyhow::Result<()> {
    let p = Provider::for_install(&locate::find_install()?)?;
    let path = std::env::args().nth(1).expect("package");
    let t = texture::decode(&p, &path)?;
    let m = &t.mips[0];
    let (w, h) = (m.width as usize, m.height as usize);
    println!("{} {}x{} {}", path, w, h, t.pixel_format);
    let mut px = vec![[0u8; 4]; w * h];
    for by in 0..h / 4 {
        for bx in 0..w / 4 {
            let o = (by * (w / 4) + bx) * 16;
            let blk: [u8; 16] = m.data[o..o + 16].try_into()?;
            let d = bc7::decode_block(&blk);
            for k in 0..16 {
                px[(by * 4 + k / 4) * w + bx * 4 + k % 4] = d[k];
            }
        }
    }
    for (c, name) in ["R", "G", "B", "A"].iter().enumerate() {
        println!("--- {name}");
        for y in (0..h).step_by(4) {
            let line: String = (0..w).step_by(2).map(|x| char::from_digit((px[y * w + x][c] as u32 * 9 / 255).min(9), 10).unwrap()).collect();
            println!("{line}");
        }
    }
    Ok(())
}
