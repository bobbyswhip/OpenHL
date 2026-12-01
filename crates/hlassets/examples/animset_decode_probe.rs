//! Dev-only: `animset_decode_probe <assets/animsets/X.ron> <out dir> [name filter]` decodes every clip the anim set
//! names from the install exactly as the client's `skel_native::prepare_clip_dir` does (`skelcache::package_for`
//! by file name, preferring the set skeleton's folder, then `decode_file` with the set's skeleton), writes the
//! glb + sidecar into `<out dir>` (never the player's cache) and reports each clip: package, bytes, the sidecar's
//! skeleton (the client refuses a mismatch) and length. Exit 1 if any clip fails.
use std::path::PathBuf;

use hlassets::{export::skelcache, locate, provider::Provider};

/// Every `key: "value"` in the RON text (no RON parser in this crate; the animset files are one entry per line).
fn quoted(text: &str, key: &str) -> Vec<String> {
    let pat = format!("{key}: \"");
    let mut out = vec![];
    for line in text.lines() {
        let line = line.split("//").next().unwrap_or("");
        let mut rest = line;
        while let Some(i) = rest.find(&pat) {
            let s = &rest[i + pat.len()..];
            let Some(j) = s.find('"') else { break };
            out.push(s[..j].to_owned());
            rest = &s[j..];
        }
    }
    out
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (Some(ron), Some(out)) = (args.first(), args.get(1)) else {
        anyhow::bail!("usage: animset_decode_probe <animset.ron> <out dir> [name filter]");
    };
    let filter = args.get(2).map(|s| s.to_ascii_lowercase());
    let text = std::fs::read_to_string(ron)?;
    let skeleton = quoted(&text, "skeleton").into_iter().next().ok_or_else(|| anyhow::anyhow!("no skeleton in {ron}"))?;
    let mut files = quoted(&text, "file");
    files.sort();
    files.dedup();
    if let Some(f) = &filter {
        files.retain(|n| n.to_ascii_lowercase().contains(f.as_str()));
    }
    let out = PathBuf::from(out);
    std::fs::create_dir_all(&out)?;
    let install = locate::find_install()?;
    let p = Provider::for_install(&install)?;
    let prefer = skeleton.rsplit_once('/').map(|(d, _)| d.to_owned());
    println!("{}: {} clip files, skeleton {skeleton}", ron, files.len());
    let mut bad = 0;
    for f in &files {
        let glb = out.join(f);
        let t = std::time::Instant::now();
        let Some(package) = skelcache::package_for(&p, &glb, prefer.as_deref()) else {
            println!("FAIL {f}: no package (the client's set would stay on hlconv)");
            bad += 1;
            continue;
        };
        match skelcache::decode_file(&p, &package, Some(&skeleton)).and_then(|d| skelcache::write_decoded(&glb, &d).map(|b| (b, d.skeleton))) {
            Ok((bytes, sk)) => {
                let side: serde_json::Value = serde_json::from_slice(&std::fs::read(glb.with_extension("json"))?)?;
                let len = side.get("duration").or_else(|| side.get("length")).and_then(|v| v.as_f64());
                let ok = sk == skeleton && side.get("skeleton").and_then(|v| v.as_str()).is_none_or(|s| s == skeleton);
                if !ok {
                    bad += 1;
                }
                println!(
                    "{} {f}: {package}, {bytes} bytes, skeleton {sk}{}, {:.0} ms",
                    if ok { "OK  " } else { "FAIL" },
                    len.map_or(String::new(), |l| format!(", {l:.3} s")),
                    t.elapsed().as_secs_f32() * 1000.0
                );
            }
            Err(e) => {
                println!("FAIL {f}: {package}: {e:#}");
                bad += 1;
            }
        }
    }
    println!("{} of {} decoded", files.len() - bad, files.len());
    if bad > 0 {
        std::process::exit(1);
    }
    Ok(())
}
