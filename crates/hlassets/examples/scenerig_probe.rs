//! Dev-only: dumps a SceneRig asset as `#index class name: props` with same-package object references printed as
//! `#<export index>` (names repeat across a rig, so only indexes identify an element). `scenerig_probe <package>`.
use std::fmt::Write;
use std::sync::Arc;

use hlassets::{locate, props::Value, provider::Provider, zen::{ObjRef, Object, PackageHeader}};

fn val(p: &Provider, h: &PackageHeader, v: &Value, out: &mut String) {
    match v {
        Value::Object(i) => match p.resolve_package_index(h, *i) {
            ObjRef::Export { pkg, index } if pkg == h.id => {
                let _ = write!(out, "#{index}");
            }
            r => {
                let _ = write!(out, "{}.{}", p.obj_package_path(r).unwrap_or_default().rsplit('/').next().unwrap_or(""), p.obj_name(r).unwrap_or_default());
            }
        },
        Value::Struct { props, .. } => {
            out.push('{');
            for (n, pr) in props.0.iter().enumerate() {
                if n > 0 {
                    out.push_str(", ");
                }
                let _ = write!(out, "{}=", pr.name);
                val(p, h, &pr.value, out);
            }
            out.push('}');
        }
        Value::Array(a) => {
            out.push('[');
            for (n, x) in a.iter().enumerate() {
                if n > 0 {
                    out.push_str(", ");
                }
                val(p, h, x, out);
            }
            out.push(']');
        }
        Value::SoftObject { path, .. } => {
            let _ = write!(out, "soft:{}", path.rsplit('/').next().unwrap_or(path));
        }
        o => {
            let _ = write!(out, "{o:?}");
        }
    }
}

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let p = Arc::new(Provider::for_install(&install)?);
    let mut args = std::env::args().skip(1);
    let first = args.next().expect("package path");
    if first == "--solve" {
        // Solved timeline as JSON (pretty), e.g. `scenerig_probe --solve /Game/Levels/WorldEvents/Blueprints/DugbogEatDeer/SR_DugbogEatDeer`.
        let t = hlassets::export::scenerig::solve(&p, &args.next().expect("package path"))?;
        println!("{}", serde_json::to_string_pretty(&t)?);
        return Ok(());
    }
    if first == "--len" {
        // Clip lengths: `--len <package path>...`.
        for c in args {
            match hlassets::decode::anim::decode(&p, &c) {
                Ok(q) => println!("{c}	{:.4} s	{} frames", q.sequence_length, q.num_frames),
                Err(e) => println!("{c}	{e:#}"),
            }
        }
        return Ok(());
    }
    if first == "--map" {
        // Rigs of an event map and their solved actors, e.g. `--map /Game/Levels/WorldEvents/LevelsToCook/Hogwarts/WE_DEATHDAY_PARTY`.
        let map = args.next().expect("map path");
        for (rig, off, yaw) in hlassets::export::scenerig::rigs_of_map(&p, &map) {
            println!("{rig} offset={off:?} yaw={yaw}");
            match hlassets::export::scenerig::solve(&p, &rig) {
                Ok(t) => {
                    println!("  duration {:.1}s named {:?}", t.duration, t.named);
                    for (i, a) in t.actors.iter().enumerate() {
                        println!("  actor {i} {} [{}] {} : {} actions", a.name, a.spawn_class, a.asset, a.actions.len());
                        for x in &a.actions {
                            println!("      {x:?}");
                        }
                    }
                }
                Err(e) => println!("  solve failed: {e:#}"),
            }
        }
        return Ok(());
    }
    if first == "--emit" {
        return emit(&p, std::path::Path::new(&args.next().expect("assets dir")));
    }
    let path = first;
    let h = p.header_by_path(&path)?;
    for i in 0..h.exports.len() {
        let class = p.class_name(&h, i);
        let name = h.exports[i].name.clone();
        let mut s = String::new();
        match Object::load(&p, h.clone(), i) {
            Ok(o) => {
                for pr in &o.props.0 {
                    let _ = write!(s, "{}=", pr.name);
                    val(&p, &h, &pr.value, &mut s);
                    s.push_str("; ");
                }
            }
            Err(e) => s = format!("<{e}>"),
        }
        println!("#{i} {class} {name}: {s}");
    }
    Ok(())
}

/// `--emit <assets dir>`: solves every scripted world event, writes `scenerigs.json` is NOT touched; instead generates
/// `<assets>/creatures_we.ron` (one art-table kind per vignette actor) and `<assets>/animsets/we_*.ron` (one overlay per
/// animation action, in start order). Re-run after changing the solver.
fn name_of(c: &str) -> &str {
    c.rsplit('/').next().unwrap_or(c)
}

fn emit(p: &Arc<Provider>, assets: &std::path::Path) -> anyhow::Result<()> {
    use hlassets::export::{scenerig::{Action, solve, rigs_of_map}, worldevents};
    let events = worldevents::build(p)?;
    // skeleton path -> (animset name, root bone) from the animsets already on disk.
    let mut roots: Vec<(String, String)> = vec![];
    for e in std::fs::read_dir(assets.join("animsets"))?.flatten() {
        let t = std::fs::read_to_string(e.path()).unwrap_or_default();
        let find = |key: &str| t.lines().find_map(|l| l.trim().strip_prefix(key).map(|r| r.trim().trim_end_matches(',').trim_matches('"').to_owned()));
        if let (Some(sk), Some(rb)) = (find("skeleton: "), find("root_bone: ")) {
            roots.push((sk, rb));
        }
    }
    let mut table = String::from("// GENERATED by `scenerig_probe --emit` (hlassets example): one art-table kind per SceneRig actor of HL's scripted world
// events; animsets/we_*.ron hold their clips. Loaded after creatures.ron. Do not hand-edit.
[
");
    for e in events.iter().filter(|e| e.status == "FUNCTIONAL" && e.map_path.is_some()) {
        let mut timelines = hlassets::export::scenerig::extra_timelines(p, e);
        for (rig, _, _) in rigs_of_map(p, e.map_path.as_deref().unwrap_or("")) {
            match solve(p, &rig) {
                Ok(t) => timelines.push(t),
                Err(err) => eprintln!("{}: {err:#}", e.name),
            }
        }
        for t in timelines {
            for (ai, a) in t.actors.iter().enumerate() {
                let mut anims: Vec<(&String, &String, f32, f32)> = a
                    .actions
                    .iter()
                    .filter_map(|x| match x {
                        Action::Animation { clip, layer, start, end, .. } => Some((clip, layer, *start, *end)),
                        _ => None,
                    })
                    .collect();
                anims.sort_by(|x, y| x.2.total_cmp(&y.2));
                let db = a.asset.starts_with("db:") || a.asset.starts_with("student:");
                if anims.is_empty() || (a.asset.is_empty() && !db) {
                    continue;
                }
                let kind = t.actor_kind(ai);
                // A DB character (ghost / student) is drawn by the population's NPC look; only its animset is generated.
                let mesh = if db { "" } else { a.asset.rsplit('/').next().unwrap_or(&a.asset) };
                let first = hlassets::decode::anim::decode(p, anims[0].0)?;
                let skel = first.skeleton_path.clone().unwrap_or_default();
                let pkg = |x: &str| x.split('.').next().unwrap_or(x).to_owned();
                // The skeleton's root: from an existing animset on it, else the skeleton's first bone.
                let found = roots.iter().find(|(sk, _)| pkg(sk) == pkg(&skel)).map(|(a, b)| (a.clone(), b.clone()));
                let Some((skel_full, root)) = found.or_else(|| {
                    let sk = hlassets::decode::skeleton::decode(p, &pkg(&skel)).ok()?;
                    Some((sk.object_path(), sk.refs.bones.first()?.name.clone()))
                }) else {
                    eprintln!("{kind}: no skeleton {skel}; skipped");
                    continue;
                };
                let mut ron = format!("// GENERATED by `scenerig_probe --emit`: {} / {} actor {} ({}). Overlay `a<i>` = animation action i by start time.
AnimSetDef(
    skeleton: \"{}\",
    root_bone: \"{}\",
    clip_dir: \"${{OPENHL_HOME}}/scratch/we/{}\",
    clips: [
", e.name, t.rig.rsplit('/').next().unwrap_or(""), ai, mesh, skel_full, root, kind);
                let mut overlays = String::new();
                for (i, (clip, _layer, s0, e0)) in anims.iter().enumerate() {
                    let len = hlassets::decode::anim::decode(p, clip).map(|q| q.sequence_length).unwrap_or(0.0);
                    let looping = ((e0 - s0) > len + 0.25 && !name_of(clip).contains("_Deploy_")) || t.rig.contains("Deathday");
                    let name = clip.rsplit('/').next().unwrap_or(clip);
                    ron += &format!("        (name: \"c{i}\", file: \"{name}.glb\", looping: {looping}, root_motion: Keep),
");
                    overlays += &format!("        (name: \"a{i}\", clip: \"c{i}\", body: Full, blend_in: 0.25, blend_out: 0.25),
");
                }
                ron += &format!("    ],
    overlays: [
{overlays}    ],
    initial: \"Idle\",
    states: [
        (name: \"Idle\", motion: Clip(\"c0\")),
    ],
)
");
                std::fs::write(assets.join("animsets").join(format!("{kind}.ron")), ron)?;
                let meshes = if db { String::new() } else { format!("\"{mesh}\"") };
                table += &format!("    (kind: \"{kind}\", meshes: [{meshes}], animset: \"{kind}\"),
");
                println!("{kind}: {mesh}, {} clips", anims.len());
            }
        }
    }
    table += "]
";
    std::fs::write(assets.join("creatures_we.ron"), table)?;
    Ok(())
}
