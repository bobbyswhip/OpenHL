//! `openhl assets ui ...`: HL's UMG widget blueprints as readable references (the "fork"
//! of HL's real layouts, generated from the player's own install, never committed):
//!
//! - `ui list [filter]`: widget blueprint packages (`UI_BP_*`, `WBP_*`).
//! - `ui dump <widget|path> [--props] [--deep] [--out <dir>]`: the decoded tree (slots,
//!   brushes, text + HL's localized label, nested user widgets, animations) as JSON, written
//!   to `<OpenHL home>/scratch/ui/<Widget>.json` by default. `--deep` also dumps every user
//!   widget it nests, recursively.
//! - `ui census [filter]`: decodes every widget blueprint, counts widget kinds and reports
//!   failures (decoder coverage check).
//! - `ui loc <key|substring>`: HL's localized strings (`OPENHL_LANG`, default English).

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use hlassets::decode::{loc, umg};

fn out_dir(args: &[String]) -> Result<PathBuf> {
    let dir = match args.iter().position(|a| a == "--out").and_then(|i| args.get(i + 1)) {
        Some(d) => PathBuf::from(d),
        None => hlassets::locate::openhl_home().context("no per-user data folder")?.join("scratch").join("ui"),
    };
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

pub fn main(args: &[String]) -> Result<()> {
    let sub = args.first().map(String::as_str).unwrap_or("");
    let rest = &args[args.len().min(1)..];
    let positional: Vec<&String> = rest.iter().enumerate().filter(|(i, a)| !a.starts_with("--") && (*i == 0 || rest[i - 1] != "--out")).map(|(_, a)| a).collect();
    let p = crate::world::direct::shared_provider()?;
    match sub {
        "list" => {
            let hits = umg::list(&p, positional.first().map(|s| s.as_str()));
            for h in &hits {
                println!("{h}");
            }
            println!("{} widget blueprints", hits.len());
            Ok(())
        }
        "dump" => {
            let name = positional.first().context("ui dump <widget|path> [--props] [--deep] [--out dir]")?;
            let with_props = rest.iter().any(|a| a == "--props");
            let deep = rest.iter().any(|a| a == "--deep");
            let dir = out_dir(rest)?;
            let lang = loc::preferred_language();
            let dict = loc::load(&p, &lang).map_err(|e| eprintln!("localization ({lang}): {e:#}")).ok();
            let first = umg::resolve_path(&p, name).with_context(|| format!("no package named {name}"))?;
            let mut queue = vec![first];
            let mut done = HashSet::new();
            while let Some(path) = queue.pop() {
                if !done.insert(path.clone()) {
                    continue;
                }
                let t = Instant::now();
                let bp = match umg::decode(&p, &path) {
                    Ok(bp) => bp,
                    Err(e) => {
                        println!("{path}: {e:#}");
                        continue;
                    }
                };
                let j = umg::to_json(&bp, dict.as_ref(), with_props);
                let file = dir.join(format!("{}.json", path.rsplit('/').next().unwrap_or("widget")));
                std::fs::write(&file, serde_json::to_vec_pretty(&j)?)?;
                println!(
                    "{path}: {} widgets, {} animations, {} user widgets{} ({:.0} ms) -> {}",
                    bp.widgets.len(),
                    bp.animations.len(),
                    bp.user_classes().len(),
                    bp.tree_from.as_ref().map(|t| format!(", tree from {t}")).unwrap_or_default(),
                    t.elapsed().as_secs_f32() * 1000.0,
                    file.display()
                );
                if deep {
                    queue.extend(bp.user_classes());
                    if let Some(t) = bp.tree_from {
                        queue.push(t);
                    }
                }
            }
            Ok(())
        }
        "census" => {
            let t = Instant::now();
            let all = umg::list(&p, positional.first().map(|s| s.as_str()));
            let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
            let mut unknown: BTreeMap<String, usize> = BTreeMap::new();
            let (mut ok, mut empty, mut fail, mut widgets, mut anims, mut channels) = (0, 0, 0, 0, 0, 0);
            for path in &all {
                match umg::decode(&p, path) {
                    Ok(bp) => {
                        ok += 1;
                        if bp.root.is_none() {
                            empty += 1;
                        }
                        widgets += bp.widgets.len();
                        anims += bp.animations.len();
                        channels += bp.animations.iter().flat_map(|a| &a.tracks).map(|t| t.channels.len()).sum::<usize>();
                        for w in &bp.widgets {
                            *kinds.entry(format!("{:?}", w.kind)).or_default() += 1;
                            if w.kind == umg::Kind::Unknown {
                                *unknown.entry(w.class.clone()).or_default() += 1;
                            }
                        }
                    }
                    Err(e) => {
                        let msg = format!("{e:#}");
                        if !msg.contains("is not a widget blueprint") {
                            println!("FAIL {path}: {msg}");
                            fail += 1;
                        }
                    }
                }
                p.clear_header_cache();
            }
            println!("kinds: {kinds:?}");
            println!("unknown classes: {unknown:?}");
            println!(
                "{ok} widget blueprints decoded ({empty} without a tree), {fail} failed; {widgets} widgets, {anims} animations ({channels} channels) in {:.1} s",
                t.elapsed().as_secs_f32()
            );
            if fail > 0 {
                bail!("{fail} widget blueprints failed to decode");
            }
            Ok(())
        }
        "loc" => {
            let needle = positional.first().context("ui loc <key|substring>")?;
            let lang = loc::preferred_language();
            let d = loc::load(&p, &lang)?;
            if let Some(v) = d.get(needle) {
                println!("{needle} = {v}");
                return Ok(());
            }
            let lc = needle.to_ascii_lowercase();
            let mut hits: Vec<(&String, &String)> = d.map.iter().filter(|(k, v)| k.to_ascii_lowercase().contains(&lc) || v.to_ascii_lowercase().contains(&lc)).collect();
            hits.sort();
            for (k, v) in hits.iter().take(200) {
                println!("{k} = {v}");
            }
            println!("{} of {} {lang} strings match", hits.len(), d.len());
            Ok(())
        }
        // `catalog [--out md] [--src dir]`: docs/research/hl-ui-catalog.md from the install.
        "catalog" => super::catalog::run(&p, rest),
        _ => bail!("usage: openhl assets ui list [filter] | dump <widget> [--props] [--deep] [--out dir] | census [filter] | loc <key|text> | catalog [--out md] [--src dir]"),
    }
}
