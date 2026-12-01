//! Dev-only: a cooked material's parameter defaults (`CachedExpressionData.Parameters`), for retail
//! masters newer than the Creator Kit's copies (docs/research/material-coverage.md): the kit graph's
//! defaults can be stale, the cooked ones are what HL renders when an MI leaves a parameter alone.
//!
//! ```text
//! cargo run --release -p hlassets --example material_defaults -- <package path> [substr...]
//! ```
//! Prints the material exports' `CachedExpressionData` (a parameter collection's whole properties),
//! filtered to lines containing a substring.
use std::sync::Arc;

use anyhow::Context;
use hlassets::{locate, provider::Provider, zen::Object};

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let pkg = args.first().context("package path")?;
    let needles: Vec<String> = args[1..].iter().map(|s| s.to_ascii_lowercase()).collect();
    let install = locate::find_install()?;
    let p = Arc::new(Provider::for_install(&install)?);
    let h = p.header_by_path(pkg)?;
    for i in 0..h.exports.len() {
        let class = p.class_name(&h, i);
        if !class.contains("Material") {
            continue;
        }
        let o = Object::load(&p, h.clone(), i)?;
        println!("export {i} {} ({class})", o.name());
        // A parameter collection (MP_*) keeps its defaults in its own properties.
        let text = match o.props.strukt("CachedExpressionData") {
            Some(c) => format!("{c:#?}"),
            None => format!("{:#?}", o.props),
        };
        for l in text.lines() {
            if needles.is_empty() || needles.iter().any(|n| l.to_ascii_lowercase().contains(n)) {
                println!("{l}");
            }
        }
    }
    Ok(())
}
