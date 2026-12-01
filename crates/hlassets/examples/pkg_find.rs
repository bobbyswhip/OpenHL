//! Dev-only: list install package paths matching every given substring (case-insensitive),
//! e.g. `pkg_find STN_ Eat` (docs/design/npc-schedules.md research). `PKG_LIMIT` caps the
//! output (default 300).
use std::sync::Arc;

use hlassets::{locate, provider::Provider};

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let p = Arc::new(Provider::for_install(&install)?);
    let needles: Vec<String> = std::env::args().skip(1).map(|s| s.to_ascii_lowercase()).collect();
    let limit: usize = std::env::var("PKG_LIMIT").ok().and_then(|v| v.parse().ok()).unwrap_or(300);
    let mut hits: Vec<&str> = p.packages().map(|(_, path, _)| path).filter(|path| {
        let l = path.to_ascii_lowercase();
        needles.iter().all(|n| l.contains(n.as_str()))
    }).collect();
    hits.sort_unstable();
    for h in hits.iter().take(limit) {
        println!("{h}");
    }
    println!("({} matches)", hits.len());
    Ok(())
}
