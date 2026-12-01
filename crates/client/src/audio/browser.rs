//! `openhl music`: list, resolve, listen to and tag HL's music containers.
//! Console only (no window, no GPU lock).

use std::{
    io::BufRead,
    path::PathBuf,
    sync::mpsc,
    time::{Duration, Instant},
};

use anyhow::{Context, bail};

use super::{
    engine::Engine,
    graph::{MusicGraph, Rng, States},
    rules::{Activity, AreaInput, Rules},
};

const USAGE: &str = "usage: openhl music [--dir <music dir>] [--rules <rules.ron>] <command>
  --list [filter]          every switch/playlist container: id, recovered name, tag, segments, minutes
  --tree <id|name> [depth] a container's decision tree / playlist
  --resolve \"G=V;G=V\"      which container HL's root picks for these states (repeatable)
  --area <region key> [--kind <kind>] [--activity a] [--night]
                           the states rules.ron gives that area, and the container they pick
  --play <id|name> [--state G=V]... [--seconds N] [--dry]
                           play a container (switches resolve with the given states); console:
                           <Enter> status, `t <text>` tag the playing container, `q` quit
  --tag <id> <text> | --untag <id>   write/remove a listening note in rules.ron
  --verify [N]             fully decode N media files (evenly spread; 0 = all) with the client's decoder
                           and check length vs the graph, finite samples, sane peak
names: state group/value names hash to Wwise ids; #<id> is a raw id";

pub fn main(mut it: impl Iterator<Item = String>) -> anyhow::Result<()> {
    let mut dir: Option<PathBuf> = None;
    let mut rules_path: Option<PathBuf> = None;
    let mut cmd: Option<(String, Vec<String>)> = None;
    let mut states: Vec<String> = vec![];
    let mut seconds: Option<f64> = None;
    let mut dry = false;
    let mut kind: Option<String> = None;
    let mut activity = Activity::Explore;
    let mut night = false;
    let mut resolves: Vec<String> = vec![];
    while let Some(a) = it.next() {
        let mut val = |n: &str| it.next().with_context(|| format!("{n} needs a value\n{USAGE}"));
        match a.as_str() {
            "--dir" => dir = Some(val("--dir")?.into()),
            "--rules" => rules_path = Some(val("--rules")?.into()),
            "--state" => states.push(val("--state")?),
            "--seconds" => seconds = Some(val("--seconds")?.parse().context("--seconds")?),
            "--dry" => dry = true,
            "--kind" => kind = Some(val("--kind")?),
            "--night" => night = true,
            "--activity" => {
                let v = val("--activity")?;
                activity = Activity::parse(&v).with_context(|| format!("unknown activity {v}"))?;
            }
            "--resolve" => resolves.push(val("--resolve")?),
            "--list" => cmd = Some(("list".into(), vec![])),
            "--tree" => cmd = Some(("tree".into(), vec![val("--tree")?])),
            "--area" => cmd = Some(("area".into(), vec![val("--area")?])),
            "--play" => cmd = Some(("play".into(), vec![val("--play")?])),
            "--tag" => {
                let id = val("--tag")?;
                let text = val("--tag")?;
                cmd = Some(("tag".into(), vec![id, text]));
            }
            "--untag" => cmd = Some(("untag".into(), vec![val("--untag")?])),
            "--verify" => cmd = Some(("verify".into(), vec![])),
            "-h" | "--help" => { println!("{USAGE}"); std::process::exit(0) }
            s if !s.starts_with("--") => match &mut cmd {
                Some((_, args)) => args.push(s.to_owned()),
                None => bail!("unexpected {s}\n{USAGE}"),
            },
            s => bail!("unknown argument {s}\n{USAGE}"),
        }
    }
    if !resolves.is_empty() && cmd.is_none() {
        cmd = Some(("resolve".into(), vec![]));
    }
    let Some((cmd, args)) = cmd else { bail!("{USAGE}") };
    let dir = match dir {
        Some(d) => d,
        None => MusicGraph::ensure_default_dir()?,
    };
    let graph = MusicGraph::load(&dir)?;
    let mut rules = Rules::load(rules_path.as_deref())?;
    let parse_states = |list: &[String]| -> anyhow::Result<States> {
        let mut s = States::new();
        for spec in list {
            for kv in spec.split(';').filter(|k| !k.trim().is_empty()) {
                let (k, v) = kv.split_once('=').with_context(|| format!("state `{kv}` is not G=V"))?;
                s.insert(MusicGraph::resolve_id(k), MusicGraph::resolve_id(v));
            }
        }
        Ok(s)
    };
    let node_id = |s: &str| -> anyhow::Result<u32> {
        let id = MusicGraph::resolve_id(s);
        if graph.nodes.contains_key(&id) {
            return Ok(id);
        }
        // A recovered name of a container, or a tag.
        graph
            .names
            .iter()
            .find(|(i, n)| n.eq_ignore_ascii_case(s) && graph.nodes.contains_key(i))
            .map(|(i, _)| *i)
            .or_else(|| rules.file.tags.iter().find(|(_, t)| t.eq_ignore_ascii_case(s)).and_then(|(i, _)| i.parse().ok()))
            .with_context(|| format!("no music container {s}"))
    };
    match cmd.as_str() {
        "list" => list(&graph, &rules, args.first().map(String::as_str)),
        "tree" => {
            let id = node_id(&args[0])?;
            let depth = args.get(1).and_then(|d| d.parse().ok()).unwrap_or(2);
            tree(&graph, &rules, id, 0, depth);
        }
        "resolve" => {
            let mut rng = Rng::new(1);
            for spec in &resolves {
                let s = parse_states(std::slice::from_ref(spec))?;
                let path = graph.resolve(rules.root, &s, &mut rng);
                println!("{spec:<60} -> {}", path_str(&graph, &rules, &path));
            }
        }
        "area" => {
            let area = AreaInput { region: Some(args[0].clone()), kind, map_region: None };
            let (s, label) = rules.states(&area, night, activity);
            let path = graph.resolve(rules.root, &s, &mut Rng::new(1));
            let named: Vec<String> = s.iter().map(|(g, v)| format!("{}={}", short(&graph, *g), short(&graph, *v))).collect();
            println!("area rule : {}", label.as_deref().unwrap_or("(none matched)"));
            println!("states    : {}", named.join("; "));
            println!("plays     : {}", path_str(&graph, &rules, &path));
        }
        "play" => {
            let id = node_id(&args[0])?;
            play(graph, &mut rules, id, parse_states(&states)?, seconds, dry)?;
        }
        "tag" => {
            let id = node_id(&args[0])?;
            rules.write_tag(id, Some(&args[1]))?;
            println!("tagged {id}: {} ({})", args[1], rules.path.display());
        }
        "verify" => verify(&graph, args.first().and_then(|n| n.parse().ok()).unwrap_or(24))?,
        "untag" => {
            let id = node_id(&args[0])?;
            rules.write_tag(id, None)?;
            println!("untagged {id} ({})", rules.path.display());
        }
        _ => unreachable!(),
    }
    Ok(())
}

fn short(g: &MusicGraph, id: u32) -> String {
    g.name(id).map_or_else(|| format!("#{id}"), str::to_owned)
}

fn path_str(g: &MusicGraph, rules: &Rules, path: &[u32]) -> String {
    let mut s: Vec<String> = path.iter().map(|&i| if i == 0 { "silence".into() } else { g.label(i) }).collect();
    if let Some(&leaf) = path.last()
        && let Some(t) = rules.tag(leaf)
    {
        s.push(format!("\"{t}\""));
    }
    let (n, mins) = summary(g, *path.last().unwrap_or(&0));
    format!("{}  [{n} segments, {mins:.1} min]", s.join(" > "))
}

fn summary(g: &MusicGraph, id: u32) -> (usize, f64) {
    let mut segs = vec![];
    g.segments_under(id, &mut segs, 0);
    let ms: f64 = segs.iter().filter_map(|s| g.nodes.get(s)).map(|n| n.duration_ms).sum();
    (segs.len(), ms / 60000.0)
}

fn list(g: &MusicGraph, rules: &Rules, filter: Option<&str>) {
    let mut ids: Vec<u32> = g.nodes.values().filter(|n| n.kind == "switch" || n.kind == "playlist").map(|n| n.id).collect();
    ids.sort_unstable();
    let mut shown = 0;
    println!("{:>10}  {:<8} {:>4} {:>6}  {:<10}  name / tag", "id", "kind", "segs", "min", "parent");
    for id in ids {
        let n = &g.nodes[&id];
        let name = g.name(id).unwrap_or("");
        let tag = rules.tag(id).unwrap_or("");
        let groups: Vec<String> = n.groups.iter().map(|&x| short(g, x)).collect();
        let line = format!("{name} {tag} {}", groups.join(","));
        if let Some(f) = filter
            && !line.to_ascii_lowercase().contains(&f.to_ascii_lowercase())
            && !id.to_string().contains(f)
        {
            continue;
        }
        let (segs, mins) = summary(g, id);
        let what = if n.kind == "switch" { format!("switch on {}", groups.join(" x ")) } else { String::new() };
        println!("{id:>10}  {:<8} {segs:>4} {mins:>6.1}  {:<10}  {name}{}{}{what}", n.kind, n.parent, if tag.is_empty() { String::new() } else { format!(" \"{tag}\"") }, if name.is_empty() && tag.is_empty() { "" } else { "  " });
        shown += 1;
    }
    println!("{shown} containers");
}

fn tree(g: &MusicGraph, rules: &Rules, id: u32, ind: usize, depth: usize) {
    let pad = "  ".repeat(ind);
    let Some(n) = g.nodes.get(&id) else {
        println!("{pad}{id} (missing)");
        return;
    };
    let (segs, mins) = summary(g, id);
    println!("{pad}{} {}{} [{segs} segments, {mins:.1} min]", n.kind, g.label(id), rules.tag(id).map(|t| format!(" \"{t}\"")).unwrap_or_default());
    if ind >= depth {
        return;
    }
    match n.kind.as_str() {
        "switch" => {
            let groups: Vec<String> = n.groups.iter().map(|&x| short(g, x)).collect();
            println!("{pad}  on {}", groups.join(" x "));
            for p in n.paths.iter().take(60) {
                let keys: Vec<String> = p.keys.iter().map(|&k| if k == 0 { "*".into() } else { short(g, k) }).collect();
                println!("{pad}  [{}] -> {}", keys.join(" / "), if p.node == 0 { "silence".into() } else { g.label(p.node) });
            }
            if n.paths.len() > 60 {
                println!("{pad}  ... {} more paths", n.paths.len() - 60);
            }
        }
        "playlist" => {
            fn walk(g: &MusicGraph, it: &super::graph::PlaylistItem, pad: &str, lvl: usize) {
                let what = match it.segment {
                    Some(s) => g.nodes.get(&s).map_or(format!("{s} (missing)"), |n| format!("segment {} {:.1} s", g.label(s), (n.exit_ms - n.entry_ms) / 1000.0)),
                    None => it.kind.clone(),
                };
                println!("{pad}  {}{what} x{} w{}", "  ".repeat(lvl), if it.loops == 0 { "inf".into() } else { it.loops.to_string() }, it.weight);
                for c in &it.children {
                    walk(g, c, pad, lvl + 1);
                }
            }
            if let Some(p) = &n.playlist {
                walk(g, p, &pad, 0);
            }
        }
        _ => {}
    }
}

/// Decodes media with kira/symphonia (what the game uses) and checks them.
fn verify(g: &MusicGraph, n: usize) -> anyhow::Result<()> {
    let mut ids: Vec<u32> = g.media.keys().copied().collect();
    ids.sort_unstable();
    let pick: Vec<u32> = if n == 0 || n >= ids.len() { ids.clone() } else { (0..n).map(|i| ids[i * ids.len() / n]).collect() };
    let t0 = Instant::now();
    let (mut ok, mut bad, mut secs) = (0, 0, 0.0);
    for id in &pick {
        let Some(path) = g.media_path(*id) else {
            println!("{id}: no file");
            bad += 1;
            continue;
        };
        let m = &g.media[id];
        match kira::sound::static_sound::StaticSoundData::from_file(&path) {
            Ok(d) => {
                let frames = d.num_frames() as u64;
                let mut peak = 0.0f32;
                let mut finite = true;
                for f in d.frames.iter() {
                    finite &= f.left.is_finite() && f.right.is_finite();
                    peak = peak.max(f.left.abs()).max(f.right.abs());
                }
                let good = finite && frames == m.samples && d.sample_rate == m.rate && peak <= 2.0;
                if good { ok += 1 } else { bad += 1 }
                secs += frames as f64 / f64::from(d.sample_rate.max(1));
                if !good || n <= 32 {
                    println!(
                        "{id}: {frames} frames @ {} Hz (graph {} @ {}) peak {peak:.2}{} {}",
                        d.sample_rate,
                        m.samples,
                        m.rate,
                        if finite { "" } else { " NON-FINITE" },
                        if good { "ok" } else { "MISMATCH" }
                    );
                }
            }
            Err(e) => {
                println!("{id}: decode error {e}");
                bad += 1;
            }
        }
    }
    println!("{ok} ok, {bad} bad of {} files; {:.1} h of audio decoded in {:.1} s", pick.len(), secs / 3600.0, t0.elapsed().as_secs_f64());
    if bad > 0 {
        bail!("{bad} file(s) failed");
    }
    Ok(())
}

fn play(graph: MusicGraph, rules: &mut Rules, id: u32, states: States, seconds: Option<f64>, dry: bool) -> anyhow::Result<()> {
    let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64);
    let mut engine = Engine::new(graph, !dry, seed);
    engine.set_master(-4.0, false);
    println!("playing {} ({}); <Enter> status, `t <text>` tag, `q` quit", engine.graph.label(id), if engine.has_audio() { "audio" } else { "dry run" });
    let (tx, rx) = mpsc::channel::<String>();
    if seconds.is_none() {
        std::thread::spawn(move || {
            for line in std::io::stdin().lock().lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
    }
    let t0 = Instant::now();
    let mut next_status = 0.0;
    loop {
        engine.update(id, &states);
        for l in engine.log.drain(..) {
            println!("  {l}");
        }
        let el = t0.elapsed().as_secs_f64();
        let mut show = seconds.is_some() && el >= next_status;
        match rx.try_recv() {
            Ok(line) => {
                let line = line.trim();
                if line == "q" {
                    break;
                } else if let Some(text) = line.strip_prefix("t ") {
                    let leaf = engine.path().last().copied().unwrap_or(id);
                    let leaf = if leaf == 0 { id } else { leaf };
                    rules.write_tag(leaf, Some(text.trim()))?;
                    println!("  tagged {leaf}: {}", text.trim());
                } else {
                    show = true;
                }
            }
            Err(mpsc::TryRecvError::Disconnected) if seconds.is_none() => break,
            Err(_) => {}
        }
        if show {
            next_status = el + 2.0;
            let st = engine.status();
            println!(
                "  [{el:6.1}s] {} | segment {} {:.1}/{:.1} s{} | {} voices",
                st.path.iter().map(|&i| if i == 0 { "silence".into() } else { engine.graph.label(i) }).collect::<Vec<_>>().join(" > "),
                st.segment.map_or("-".into(), |s| engine.graph.label(s)),
                st.seg_pos,
                st.seg_exit,
                st.next_segment.map_or(String::new(), |(n, dt)| format!(" | next {} in {dt:.1} s", engine.graph.label(n))),
                st.voices
            );
        }
        if seconds.is_some_and(|s| el >= s) {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    engine.stop_all(0.5);
    std::thread::sleep(Duration::from_millis(600));
    Ok(())
}
