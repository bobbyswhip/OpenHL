//! Dev-only (rc179): what a tier-format bump costs a client cache. Opens the direct world under `<cache root>` (a
//! copy of a player's `cache/<build>`, never the live one) as the client does (`RtWorld::open`, full tiers), and
//! re-gathers every tier that is built but not current, on `--jobs` threads; then counts the pooled sidecars still
//! without `collision.body`.
//!
//! ```text
//! regather_check <cache root> [--jobs <n>]
//! ```
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use hlassets::export::world::{RtWorld, TierState};
use hlassets::{locate, provider::Provider};

fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let root = std::path::PathBuf::from(a.first().expect("usage: regather_check <cache root> [--jobs <n>]"));
    let jobs: usize = a.iter().position(|x| x == "--jobs").and_then(|i| a.get(i + 1)).and_then(|v| v.parse().ok()).unwrap_or(4);
    let install = locate::find_install()?;
    let t0 = Instant::now();
    let p = Arc::new(Provider::for_install(&install)?);
    let rt = RtWorld::open(p, &install.build_id, &root)?;
    // Every tier on disk (`regions/<region>/<tier>/tier_report.json`) the index still knows.
    let mut tiers: Vec<(String, String)> = vec![];
    for r in std::fs::read_dir(rt.root.join("regions"))?.flatten() {
        for t in std::fs::read_dir(r.path()).into_iter().flatten().flatten() {
            if t.path().join("tier_report.json").is_file() {
                tiers.push((r.file_name().to_string_lossy().into_owned(), t.file_name().to_string_lossy().into_owned()));
            }
        }
    }
    tiers.sort();
    tiers.retain(|(r, t)| rt.tier_state(r, t) == TierState::Stale);
    println!("regather: {} stale tiers (opened in {:.1} s)", tiers.len(), t0.elapsed().as_secs_f64());
    let next = AtomicUsize::new(0);
    let fails = AtomicUsize::new(0);
    let t1 = Instant::now();
    std::thread::scope(|s| {
        for _ in 0..jobs {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some((r, t)) = tiers.get(i) else { break };
                    let tt = Instant::now();
                    match rt.ensure_tier(r, t) {
                        Ok(rep) => println!("[{}/{}] {r}/{t} {:.1} s, {} meshes, {} failures{}", i + 1, tiers.len(), tt.elapsed().as_secs_f64(), rep.meshes, rep.failures.len(), rep.failures.first().map(|f| format!(" (first: {f})")).unwrap_or_default()),
                        Err(e) => {
                            fails.fetch_add(1, Ordering::Relaxed);
                            println!("[{}/{}] {r}/{t} FAILED: {e:#}", i + 1, tiers.len());
                        }
                    }
                }
            });
        }
    });
    let still = tiers.iter().filter(|(r, t)| rt.tier_state(r, t) != TierState::Current).count();
    let (mut with, mut without) = (0, 0);
    for e in std::fs::read_dir(rt.root.join("meshes"))?.flatten() {
        let f = e.path();
        if f.extension().is_none_or(|x| x != "json") || f.file_name().is_some_and(|n| n.to_string_lossy().starts_with('_')) {
            continue;
        }
        let v: serde_json::Value = std::fs::read(&f).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        if v.get("collision").is_some_and(|c| c.is_object()) {
            if v.pointer("/collision/body").is_some() { with += 1 } else { without += 1 }
        }
    }
    println!(
        "regather: {} tiers in {:.1} s on {jobs} threads, {} failed, {still} still not current; sidecars with body {with}, without {without}",
        tiers.len(),
        t1.elapsed().as_secs_f64(),
        fails.load(Ordering::Relaxed)
    );
    Ok(())
}
