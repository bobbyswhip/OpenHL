//! Dev-only: do real `/Game/WWise/Events/**` asset paths hash-match a bank's event ids?
use hlassets::{locate, provider::Provider};

fn fnv(s: &str) -> u32 {
    let mut h: u32 = 2166136261;
    for c in s.to_ascii_lowercase().chars() {
        h = h.wrapping_mul(16777619);
        h ^= c as u32;
    }
    h
}

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let provider = Provider::for_install(&install)?;
    let needle = std::env::args().nth(1).unwrap_or_else(|| "protego".into());
    let mut paths = vec![];
    for (_id, path, _is_map) in provider.packages() {
        let lp = path.to_ascii_lowercase();
        if lp.contains("wwise/events") && lp.contains(&needle.to_ascii_lowercase()) {
            paths.push(path.to_string());
        }
    }
    println!("{} matching event asset paths", paths.len());
    for p in paths.iter().take(60) {
        println!("  {p}");
    }
    let targets: Vec<u32> = std::env::args().skip(2).filter_map(|s| s.parse().ok()).collect();
    if !targets.is_empty() {
        for p in &paths {
            let leaf = p.rsplit('/').next().unwrap_or(p);
            let h = fnv(leaf);
            if targets.contains(&h) {
                println!("MATCH exact leaf: {leaf} ({h}) <- {p}");
            }
            for comp in p.split('/') {
                let h = fnv(comp);
                if targets.contains(&h) {
                    println!("MATCH component: {comp} ({h}) <- {p}");
                }
            }
        }
    }
    Ok(())
}
