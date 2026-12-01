//! Dev-only (WP-C, docs/research/render-gap-analysis.md §2.6): runs `export::terrain::shading`
//! on cached `terrain.json` files (args: paths, or none = every terrain.json under the newest
//! cache's world regions) and summarises per master: layers matched, unknown layers, textures.
//! Read-only (writes nothing).
use hlassets::{export::terrain, locate, provider::Provider};

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let p = Provider::for_install(&install)?;
    let mut files: Vec<std::path::PathBuf> = std::env::args().skip(1).map(Into::into).collect();
    if files.is_empty() {
        let rt = locate::cache_dir(&install.build_id)?;
        let world = hlassets::export::world::rt_dir(&rt)?.join("world").join("regions");
        for r in std::fs::read_dir(&world).into_iter().flatten().flatten() {
            for t in std::fs::read_dir(r.path()).into_iter().flatten().flatten() {
                let f = t.path().join("terrain.json");
                if f.is_file() {
                    files.push(f);
                }
            }
        }
    }
    files.sort();
    let verbose = std::env::var("PROBE_VERBOSE").is_ok();
    for f in &files {
        let j: serde_json::Value = serde_json::from_slice(&std::fs::read(f)?)?;
        match terrain::shading(&p, &j) {
            Ok(sh) => {
                let out = sh.json("terrain_layers", |jb| jb.name.clone());
                let n = out["layers"].as_object().map_or(0, |m| m.len());
                println!("{}: master {} layers {n} unknown {} textures {}", f.display(), out["master"], out["unknown_layers"], sh.jobs.len());
                if verbose {
                    println!("{}", serde_json::to_string_pretty(&out)?);
                }
            }
            Err(e) => println!("{}: {e:#}", f.display()),
        }
    }
    Ok(())
}
