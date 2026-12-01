//! Scratch probe: list packages whose path contains a given dungeon world key (case-insensitive).
use hlassets::provider::Provider;

fn main() -> anyhow::Result<()> {
    let install = hlassets::locate::find_install()?;
    let p = Provider::for_install(&install)?;
    let keys: Vec<String> = std::env::args().skip(1).collect();
    for key in &keys {
        println!("=== {key} ===");
        let kl = key.to_lowercase();
        let mut hits: Vec<String> = p
            .packages()
            .filter(|(_, path, m)| *m && path.to_lowercase().contains(&kl) && p.package_id(path).is_some_and(|id| p.is_map(id)))
            .map(|(_, path, _)| path.to_owned())
            .collect();
        hits.sort();
        for path in &hits {
            println!("  {path}");
        }
        println!("  ({} map hits)", hits.len());
    }
    Ok(())
}
