//! Dev-only: a cooked material's compiled shaders (DXBC) from HL's shader library, for reading
//! the maths of retail masters that are newer than the Creator Kit's copies
//! (docs/research/material-coverage.md). The material's (or static-permutation MI's) export
//! bytes carry its shader maps' resource hashes, like a Niagara GPU script's.
//!
//! ```text
//! cargo run --release -p hlassets --example material_shader -- <package path> <out dir> [frequency, default 3 = pixel]
//! ```
//! Writes `<map>_<shader>.dxbc` per shader of that frequency; disassemble with the system's
//! d3dcompiler (dev aid only).
use std::sync::Arc;

use anyhow::Context;
use hlassets::{locate, provider::Provider, shaderlib, zen::Object};

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let pkg = args.first().context("package path")?;
    let out = std::path::PathBuf::from(args.get(1).context("out dir")?);
    let freq: u8 = args.get(2).map(|s| s.parse()).transpose()?.unwrap_or(3);
    let install = locate::find_install()?;
    let p = Arc::new(Provider::for_install(&install)?);
    let h = p.header_by_path(pkg)?;
    let mut bytes = vec![];
    for i in 0..h.exports.len() {
        let class = p.class_name(&h, i);
        if class.contains("Material") {
            let o = Object::load(&p, h.clone(), i)?;
            println!("export {i} {} ({class}): {} bytes", o.name(), o.bytes.len());
            bytes.extend_from_slice(&o.bytes);
        }
    }
    let archives: Vec<shaderlib::Archive> = shaderlib::archive_files(&p)?.iter().filter_map(|f| shaderlib::open_archive(&p, f).ok()).collect();
    std::fs::create_dir_all(&out)?;
    for a in &archives {
        let mut maps = vec![];
        for o in 0..bytes.len().saturating_sub(19) {
            let hh: [u8; 20] = bytes[o..o + 20].try_into()?;
            if let Some(&m) = a.map_index.get(&hh)
                && !maps.contains(&m)
            {
                maps.push(m);
            }
        }
        for m in maps {
            let sh = a.map_shaders(m);
            let hist: std::collections::BTreeMap<u8, usize> = sh.iter().fold(Default::default(), |mut acc, (_, e)| {
                *acc.entry(e.frequency).or_default() += 1;
                acc
            });
            println!("{}: map {m}, {} shaders, by frequency {hist:?}", a.file.rsplit('/').next().unwrap_or(""), sh.len());
            let want: Vec<usize> = sh.iter().filter(|(_, e)| e.frequency == freq).map(|(i, _)| *i).collect();
            for (i, c) in shaderlib::read_shaders(&p, a, &want)? {
                if let Some(d) = shaderlib::dxbc(&c) {
                    std::fs::write(out.join(format!("{m}_{i}.dxbc")), d)?;
                }
            }
        }
    }
    Ok(())
}
