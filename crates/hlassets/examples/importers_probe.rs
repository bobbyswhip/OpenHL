//! Dev-only: level / environment packages that import a given package (by path), e.g.
//! `importers_probe /Game/Gameplay/Blueprints/Overland/BP_RegionSpline` (which levels place HL's
//! region splines; docs/research/hl-ui-catalog.md, "Map"). Scans package paths containing any of
//! `/Levels/`, `/Environment/` (or `--all`).
use hlassets::{locate, provider::Provider};

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let all = args.iter().any(|a| a == "--all");
    let target = args.iter().find(|a| !a.starts_with("--")).cloned().ok_or_else(|| anyhow::anyhow!("importers_probe <package path> [--all]"))?;
    let install = locate::find_install()?;
    let p = Provider::for_install(&install)?;
    let lc = target.to_ascii_lowercase();
    let Some(id) = p.packages().find(|(_, path, _)| path.to_ascii_lowercase() == lc).map(|(id, _, _)| id) else {
        anyhow::bail!("no package {target}");
    };
    let cands: Vec<String> = p.packages().map(|(_, path, _)| path.to_owned()).filter(|path| all || path.contains("/Levels/") || path.contains("/Environment/")).collect();
    eprintln!("scanning {} packages for importers of {target} ({id:#x})", cands.len());
    let t = std::time::Instant::now();
    let mut n = 0;
    for (i, path) in cands.iter().enumerate() {
        if let Ok(h) = p.header_by_path(path)
            && h.imported_packages.contains(&id)
        {
            let count = (0..h.exports.len()).filter(|&e| p.class_name(&h, e).contains("RegionSpline")).count();
            println!("{path}  ({count} region-spline exports)");
            n += 1;
        }
        if i % 5000 == 4999 {
            p.clear_header_cache();
        }
    }
    eprintln!("{n} importers, {:.1} s", t.elapsed().as_secs_f32());
    Ok(())
}
