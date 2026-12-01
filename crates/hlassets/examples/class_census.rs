//! Dev-only: `class_census <substr...>` counts, in every map of the install, the placed exports whose
//! class name contains any of the substrings (case-insensitive), as `count<TAB>map<TAB>class` lines.
//! Used to check where HL places an actor class (e.g. the Room of Requirement's Loom, planters and
//! potion stations: `class_census Sanc_Loom SancGameplayTables PotionStation Planter Vivarium`).
use std::collections::BTreeMap;

use hlassets::{locate, provider::Provider};
use rayon::prelude::*;

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let p = Provider::for_install(&install)?;
    let needles: Vec<String> = std::env::args().skip(1).map(|s| s.to_ascii_lowercase()).collect();
    anyhow::ensure!(!needles.is_empty(), "class_census <substr...>");
    let maps: Vec<(u64, String)> = p.packages().filter(|(_, _, is_map)| *is_map).map(|(id, path, _)| (id, path.to_owned())).collect();
    let rows: Vec<(String, String, usize)> = maps
        .par_iter()
        .flat_map_iter(|(id, path)| {
            let mut found: BTreeMap<String, usize> = BTreeMap::new();
            if let Ok(h) = p.header_uncached(*id) {
                for i in 0..h.exports.len() {
                    let e = &h.exports[i];
                    if e.is_template() || e.data_offset == u64::MAX {
                        continue;
                    }
                    let class = p.class_name(&h, i);
                    let l = class.to_ascii_lowercase();
                    if needles.iter().any(|n| l.contains(n.as_str())) {
                        *found.entry(class.to_string()).or_default() += 1;
                    }
                }
            }
            found.into_iter().map(move |(c, n)| (path.clone(), c, n))
        })
        .collect();
    let mut rows = rows;
    rows.sort();
    for (m, c, n) in &rows {
        println!("{n}\t{m}\t{c}");
    }
    eprintln!("{} map(s) scanned, {} row(s)", maps.len(), rows.len());
    Ok(())
}
