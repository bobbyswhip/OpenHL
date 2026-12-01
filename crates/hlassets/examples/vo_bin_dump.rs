//! Dev-only: extract legacy-pak files whose mounted path contains each argument (e.g. `waveinfo.bin`)
//! into `OUT` (env, default `%LOCALAPPDATA%/OpenHL/scratch/testqueue/vo/bin`) and print a head hexdump.
use hlassets::{locate, sfx::SfxCache};

fn main() -> anyhow::Result<()> {
    let cache = SfxCache::open(&locate::find_install()?)?;
    let out = std::env::var("OUT").unwrap_or_else(|_| format!("{}/OpenHL/scratch/testqueue/vo/bin", std::env::var("LOCALAPPDATA").unwrap_or_default()));
    std::fs::create_dir_all(&out)?;
    for a in std::env::args().skip(1) {
        for path in cache.find_files(&a) {
            let b = cache.bank_bytes(&path)?;
            let leaf = path.rsplit('/').next().unwrap_or(&path);
            let dir = path.rsplit('/').nth(1).unwrap_or("");
            let dst = format!("{out}/{dir}_{leaf}");
            std::fs::write(&dst, &b)?;
            println!("{path} -> {dst} ({} B)", b.len());
            for (i, c) in b.chunks(16).take(8).enumerate() {
                let hex: Vec<String> = c.iter().map(|x| format!("{x:02x}")).collect();
                let asc: String = c.iter().map(|&x| if (0x20..0x7f).contains(&x) { x as char } else { '.' }).collect();
                println!("  {:04x}: {:<48} {asc}", i * 16, hex.join(" "));
            }
        }
    }
    Ok(())
}
