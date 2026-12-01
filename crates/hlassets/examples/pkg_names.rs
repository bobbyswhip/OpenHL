//! Dev-only: `pkg_names <package> [substr...]` prints the package's name map (and import paths),
//! optionally filtered — a quick way to read what a data asset with native payload (ObjectArchitect,
//! AnimationArchitect) refers to.
use hlassets::{locate, provider::Provider};

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let p = Provider::for_install(&install)?;
    let mut a = std::env::args().skip(1);
    let pkg = a.next().ok_or_else(|| anyhow::anyhow!("pkg_names <package> [substr...]"))?;
    let needles: Vec<String> = a.map(|s| s.to_ascii_lowercase()).collect();
    let h = p.header_by_path(&pkg)?;
    for n in &h.names {
        if needles.is_empty() || needles.iter().any(|x| n.to_ascii_lowercase().contains(x)) {
            println!("{n}");
        }
    }
    Ok(())
}
