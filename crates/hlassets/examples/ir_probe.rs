//! Dev-only: the convolution IR of a reverb bank: `ir_probe <bank> <media id>`.
use hlassets::{locate, sfx::SfxCache};
fn main() -> anyhow::Result<()> {
    let cache = SfxCache::open(&locate::find_install()?)?;
    let a: Vec<String> = std::env::args().skip(1).collect();
    let l = cache.bank(&a[0])?;
    let id: u32 = a[1].parse()?;
    let wem = cache.media_bytes(&l, id)?;
    println!("{} bytes", wem.len()); std::fs::write(std::env::temp_dir().join("ir.bin"), &wem)?;
    match cache.ogg_path(&l, id) {
        Ok(p) => println!("ogg {}", p.display()),
        Err(e) => println!("ogg failed: {e:#}"),
    }
    Ok(())
}
