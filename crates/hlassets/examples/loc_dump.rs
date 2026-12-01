//! Dev-only: dumps HL's subtitle dictionary entries whose key starts with any given prefix
//! (lowercase compare), sorted, as `key<TAB>text` lines — ambient-conversation research
//! (docs/design/npc-schedules.md "Voices"), e.g. `loc_dump t3student adult child > lines.tsv`.
use hlassets::{decode::loc, locate, provider::Provider};

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let p = Provider::for_install(&install)?;
    let d = loc::load(&p, "enus")?;
    let prefixes: Vec<String> = std::env::args().skip(1).map(|s| s.to_ascii_lowercase()).collect();
    let mut rows: Vec<(&String, &String)> = d.map.iter().filter(|(k, _)| prefixes.is_empty() || prefixes.iter().any(|p| k.to_ascii_lowercase().starts_with(p))).collect();
    rows.sort();
    for (k, v) in rows {
        println!("{k}\t{}", v.replace(['\n', '\t'], " "));
    }
    Ok(())
}
