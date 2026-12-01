//! Dev-only: run the spawn-volume sweep (`hlassets::export::encounters::scan`) without a client
//! build and write it as an `encounters.json` cache (`camp_sweep <out.json>`), e.g. to measure
//! bandit-camp coverage. `OPENHL_BANDIT_CAMPS=0` sweeps the pre-camp way.
use hlassets::{export::encounters, provider::Provider};

fn main() -> anyhow::Result<()> {
    let out = std::env::args().nth(1).ok_or_else(|| anyhow::anyhow!("usage: camp_sweep <out.json>"))?;
    let install = hlassets::locate::find_install()?;
    let p = Provider::for_install(&install)?;
    let t = std::time::Instant::now();
    let dovs = encounters::scan(&p)?;
    let named = dovs.iter().filter(|d| d.name.contains("ObjectVolume") || d.name.contains("EncounterVolume")).count();
    let camps = dovs.iter().filter(|d| !d.camp.is_empty()).count();
    std::fs::write(&out, serde_json::to_vec(&serde_json::json!({ "version": encounters::VERSION, "dovs": dovs }))?)?;
    println!("{} volumes ({named} by name, {} renamed, {camps} camp spawners) in {:.1} s -> {out}", dovs.len(), dovs.len() - named, t.elapsed().as_secs_f32());
    Ok(())
}
