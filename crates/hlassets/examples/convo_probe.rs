//! Dev-only: the shape of HL's ambient archetype voices for the server's eavesdrop conversations
//! (`server::voices`; docs/design/npc-schedules.md §5b) — per speaker: lines, how they classify
//! (`vo::line_use`), the consecutive-id runs (each run = the speaker's part of one conversation)
//! and their lengths, lines outside a duration window, e.g.
//! `convo_probe [speaker-prefix] [max-secs]` (default every ambient archetype, 7.5 s).
use std::collections::HashMap;

use hlassets::{locate, provider::Provider, vo};

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let p = Provider::for_install(&install)?;
    let mut args = std::env::args().skip(1);
    let filter = args.next().unwrap_or_default().to_ascii_lowercase();
    let max: f32 = args.next().and_then(|a| a.parse().ok()).unwrap_or(7.5);
    let dict = hlassets::decode::loc::load(&p, "enus").ok();
    let ambient = |s: &str| ["t3student", "adultmale", "adultfemale", "childmale", "childfemale"].iter().any(|x| s.starts_with(x));
    let mut totals: HashMap<&str, usize> = HashMap::new();
    for s in vo::speakers(&p, "en-us").into_iter().filter(|s| ambient(s) && s.starts_with(&filter)) {
        let mut lines: Vec<(u32, f32, vo::LineUse, String)> = vo::lipsync_lines(&p, &s, "en-us")
            .into_iter()
            .filter_map(|(id, pkg)| {
                let d = vo::anim_length(&p, &pkg)?;
                let n = id.rsplit('_').next()?.parse().ok()?;
                let text = dict.as_ref().and_then(|x| x.get(&id)).unwrap_or("").to_owned();
                Some((n, d, vo::line_use(&text, d), text))
            })
            .collect();
        lines.sort_by_key(|l| l.0);
        let count = |u: vo::LineUse| lines.iter().filter(|l| l.2 == u).count();
        let long = lines.iter().filter(|l| l.1 > max).count();
        // Runs of consecutive ids, all lines vs only those within the window.
        let runs = |keep: &dyn Fn(&(u32, f32, vo::LineUse, String)) -> bool| {
            let mut out = vec![];
            let mut cur = 0usize;
            let mut last: Option<u32> = None;
            for l in lines.iter().filter(|l| keep(l)) {
                if last.is_some_and(|x| x + 1 == l.0) {
                    cur += 1;
                } else {
                    if cur > 0 {
                        out.push(cur);
                    }
                    cur = 1;
                }
                last = Some(l.0);
            }
            if cur > 0 {
                out.push(cur);
            }
            out
        };
        let all = runs(&|_| true);
        let win = runs(&|l| (0.4..=max).contains(&l.1));
        let mean = |v: &[usize]| v.iter().sum::<usize>() as f32 / v.len().max(1) as f32;
        println!(
            "{s}: {} lines | chatter {} interj {} greet {} react {} | > {max}s {long} | runs all {} (mean {:.1}, max {}) | runs in window {} (mean {:.1})",
            lines.len(),
            count(vo::LineUse::Chatter),
            count(vo::LineUse::Interjection),
            count(vo::LineUse::Greeting),
            count(vo::LineUse::Reaction),
            all.len(),
            mean(&all),
            all.iter().max().unwrap_or(&0),
            win.len(),
            mean(&win)
        );
        *totals.entry("interj").or_default() += count(vo::LineUse::Interjection);
        *totals.entry("speakers").or_default() += 1;
        if !filter.is_empty() {
            for l in lines.iter().take(60) {
                println!("  {} {:.1}s {:?} {:?}", l.0, l.1, l.2, l.3);
            }
        }
    }
    println!("{totals:?}");
    Ok(())
}
