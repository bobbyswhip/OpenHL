//! Dev-only: for each argument (a package path or a bare asset name), print the package it
//! resolves to and the skeleton that package binds to (`skelcache::skeleton_of`). Used to
//! find the real skeleton for a mesh / clip set when an animset's `skeleton:` is a guess
//! (docs/design/enemies.md goblins / Tomb Protectors).
use std::path::Path;

use hlassets::{export::skelcache, locate, provider::Provider};

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let p = Provider::for_install(&install)?;
    for a in std::env::args().skip(1) {
        let package = if a.starts_with('/') { Some(a.clone()) } else { skelcache::package_for(&p, Path::new(&format!("{a}.glb")), None) };
        match package {
            Some(pk) => println!("{a}\t{pk}\t{}", skelcache::skeleton_of(&p, &pk).unwrap_or_else(|| "(none)".into())),
            None => println!("{a}\t(no package)"),
        }
    }
    Ok(())
}
