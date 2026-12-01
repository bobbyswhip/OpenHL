//! rc146 scratch probe: for every separate world (the game DB's dungeon worlds + the Room of Requirement), the
//! levels its root streams with their `LevelTransform`, whether the world's tier exports each level, and the
//! placement the tier resolves for it today (the index's own hints). Also any `LevelTransform` a sublevel carries.
//! Read-only. `cargo run -p hlassets --example level_xf_probe [world keys...]`.
use hlassets::decode::level::{Gatherer, Options};
use hlassets::decode::math::{D3, Xf};
use hlassets::props::Value;
use hlassets::zen::ObjRef;

fn xf_str(x: &Xf) -> String {
    format!("t=({:.1},{:.1},{:.1})m yaw={:.1} s=({:.2},{:.2},{:.2})", x.t.x * 0.01, x.t.y * 0.01, x.t.z * 0.01, x.r.yaw_deg(), x.s.x, x.s.y, x.s.z)
}

fn is_identity(x: &Xf) -> bool {
    x.t.len() < 1.0 && x.r.yaw_deg().abs() < 0.01 && (x.s.x - 1.0).abs() < 1e-4 && (x.s.y - 1.0).abs() < 1e-4 && (x.s.z - 1.0).abs() < 1e-4 && {
        let p = x.apply(D3::new(100.0, 200.0, 300.0));
        (p.x - 100.0).abs() < 0.5 && (p.y - 200.0).abs() < 0.5 && (p.z - 300.0).abs() < 0.5
    }
}

/// `(level path, class, transform)` of every `LevelStreaming*` export in `map`.
fn streams(p: &hlassets::provider::Provider, map: &str) -> Vec<(String, String, Xf)> {
    let Ok(h) = p.header_by_path(map) else { return vec![] };
    let mut g = Gatherer::new(p, Options { world_mode: false, radius_cm: None, origin: D3::ZERO, no_placement: true });
    let mut out = vec![];
    for i in 0..h.exports.len() {
        let e = &h.exports[i];
        let class = p.class_name(&h, i);
        if e.is_template() || e.data_offset == u64::MAX || !class.starts_with("LevelStreaming") {
            continue;
        }
        let r = ObjRef::Export { pkg: h.id, index: i as u32 };
        let Some(w) = g.prop_soft(r, "WorldAsset") else { continue };
        let x = g.prop_struct(r, "LevelTransform").map_or(Xf::IDENTITY, |t| {
            let q = t.get("Rotation").and_then(|v| if let Value::Quat(q) = v { Some(*q) } else { None }).unwrap_or([0.0, 0.0, 0.0, 1.0]);
            Xf::from_quat_parts(t.vector("Translation").unwrap_or([0.0; 3]), q, t.vector("Scale3D").unwrap_or([1.0; 3]))
        });
        out.push((w.split('.').next().unwrap_or(&w).to_owned(), class.to_owned(), x));
    }
    out
}

/// Bevy metres of a UE cm point.
fn bevy(p: D3) -> [f64; 3] {
    [p.x * 0.01, p.z * 0.01, p.y * 0.01]
}

/// `PROBE_LEVELS=1`: each exported level gathered on its own, unplaced and with HL's transform: mesh instances
/// (collision ones), Bevy bounds, PlayerStarts, and 4 m grid cells shared with every other level (xz occupancy of
/// collision instance pivots), both ways.
fn level_report(p: &hlassets::provider::Provider, detail: &[String], st: &[(String, String, Xf)]) {
    use std::collections::{BTreeMap, HashSet};
    let mut cells: BTreeMap<String, [HashSet<(i32, i32)>; 2]> = BTreeMap::new();
    let mut near_origin: BTreeMap<String, [usize; 2]> = BTreeMap::new();
    let mut pivots: BTreeMap<String, Vec<(String, [[f64; 3]; 2])>> = BTreeMap::new();
    let mut all: Vec<String> = detail.to_vec();
    for (l, ..) in st {
        if !all.iter().any(|d| d.eq_ignore_ascii_case(l)) && p.package_id(l).is_some_and(|id| p.is_map(id)) && !l.contains("/Missions/") {
            all.push(format!("{l}"));
        }
    }
    for d in &all {
        let hl = st.iter().find(|s| s.0.eq_ignore_ascii_case(d)).map_or(Xf::IDENTITY, |s| s.2);
        let mut g = Gatherer::new(p, Options { world_mode: true, radius_cm: None, origin: D3::ZERO, no_placement: true });
        g.gather(d);
        let short = d.rsplit('/').next().unwrap_or(d).to_owned();
        let (mut n, mut nc) = (0, 0);
        let (mut lo, mut hi) = ([f64::MAX; 3], [f64::MIN; 3]);
        let e = cells.entry(short.clone()).or_default();
        let no = near_origin.entry(short.clone()).or_default();
        for i in &g.out.instances {
            for w in &i.world {
                n += 1;
                pivots.entry(short.clone()).or_default().push((i.mesh.clone(), [bevy(w.t), bevy(Xf::compose(*w, hl).t)]));
                for (k, x) in [*w, Xf::compose(*w, hl)].into_iter().enumerate() {
                    let b = bevy(x.t);
                    if k == 0 {
                        for a in 0..3 {
                            lo[a] = lo[a].min(b[a]);
                            hi[a] = hi[a].max(b[a]);
                        }
                    }
                    {
                        e[k].insert(((b[0] / 4.0).floor() as i32, (b[2] / 4.0).floor() as i32));
                        if (b[0] * b[0] + b[2] * b[2]).sqrt() < 10.0 && b[1].abs() < 10.0 {
                            no[k] += 1;
                        }
                    }
                }
                if i.kind != "foliage" {
                    nc += 1;
                }
            }
        }
        let starts: Vec<String> = g.out.player_starts.iter().map(|(n, x)| {
            let a = bevy(x.t);
            let b = bevy(Xf::compose(*x, hl).t);
            format!("{n} ({:.1},{:.1},{:.1})->({:.1},{:.1},{:.1})", a[0], a[1], a[2], b[0], b[1], b[2])
        }).collect();
        println!(
            "    level {short}: {n} instances ({nc} collision) bounds x {:.0}..{:.0} y {:.0}..{:.0} z {:.0}..{:.0}; pivots within 10 m of the origin {} unplaced / {} placed; starts {:?}",
            lo[0], hi[0], lo[1], hi[1], lo[2], hi[2], no[0], no[1], starts
        );
    }
    // `PROBE_PAIRS=A:B,...`: per pair of levels, pivots of A with a pivot of B within 0.5 m (and the same mesh
    // within 5 cm: duplicates), unplaced -> placed.
    for pair in std::env::var("PROBE_PAIRS").unwrap_or_default().split(',').filter(|s| !s.is_empty()) {
        let Some((a, b)) = pair.split_once(':') else { continue };
        let (Some(pa), Some(pb)) = (pivots.get(a), pivots.get(b)) else { println!("    pair {pair}: unknown level"); continue };
        for k in 0..2 {
            let mut grid: std::collections::HashMap<(i64, i64, i64), Vec<usize>> = Default::default();
            for (j, (_, w)) in pb.iter().enumerate() {
                grid.entry(((w[k][0]).floor() as i64, (w[k][1]).floor() as i64, (w[k][2]).floor() as i64)).or_default().push(j);
            }
            let (mut near, mut dup) = (0, 0);
            for (m, w) in pa {
                let c = ((w[k][0]).floor() as i64, (w[k][1]).floor() as i64, (w[k][2]).floor() as i64);
                let mut best = f64::MAX;
                let mut same = false;
                for dx in -1..=1 { for dy in -1..=1 { for dz in -1..=1 {
                    for &j in grid.get(&(c.0 + dx, c.1 + dy, c.2 + dz)).into_iter().flatten() {
                        let q = pb[j].1[k];
                        let d = ((q[0] - w[k][0]).powi(2) + (q[1] - w[k][1]).powi(2) + (q[2] - w[k][2]).powi(2)).sqrt();
                        best = best.min(d);
                        if d < 0.05 && pb[j].0 == *m { same = true; }
                    }
                }}}
                if best < 0.5 {
                    near += 1;
                    if std::env::var("PROBE_SHOW").is_ok_and(|v| v == "1") {
                        let j = (-1..=1).flat_map(|dx| (-1..=1).flat_map(move |dy| (-1..=1).map(move |dz| (c.0 + dx, c.1 + dy, c.2 + dz)))).flat_map(|cc| grid.get(&cc).cloned().unwrap_or_default()).min_by(|&x, &y| {
                            let d = |q: [f64; 3]| (q[0] - w[k][0]).powi(2) + (q[1] - w[k][1]).powi(2) + (q[2] - w[k][2]).powi(2);
                            d(pb[x].1[k]).total_cmp(&d(pb[y].1[k]))
                        });
                        if let Some(j) = j {
                            println!("      near [{k}] {m} at ({:.2},{:.2},{:.2}) ~ {} at ({:.2},{:.2},{:.2})", w[k][0], w[k][1], w[k][2], pb[j].0, pb[j].1[k][0], pb[j].1[k][1], pb[j].1[k][2]);
                        }
                    }
                }
                if same { dup += 1; }
            }
            // 3D nearest-pivot distance of A's pivots to B's (coarse 4 m grid search, capped at 12 m).
            let mut g4: std::collections::HashMap<(i64, i64, i64), Vec<usize>> = Default::default();
            for (j, (_, w)) in pb.iter().enumerate() {
                g4.entry(((w[k][0] / 4.0).floor() as i64, (w[k][1] / 4.0).floor() as i64, (w[k][2] / 4.0).floor() as i64)).or_default().push(j);
            }
            let (mut n2, mut n5, mut n12) = (0, 0, 0);
            for (_, w) in pa {
                let c = ((w[k][0] / 4.0).floor() as i64, (w[k][1] / 4.0).floor() as i64, (w[k][2] / 4.0).floor() as i64);
                let mut best = f64::MAX;
                for dx in -3..=3 { for dy in -3..=3 { for dz in -3..=3 {
                    for &j in g4.get(&(c.0 + dx, c.1 + dy, c.2 + dz)).into_iter().flatten() {
                        let q = pb[j].1[k];
                        best = best.min(((q[0] - w[k][0]).powi(2) + (q[1] - w[k][1]).powi(2) + (q[2] - w[k][2]).powi(2)).sqrt());
                    }
                }}}
                if best < 2.0 { n2 += 1; }
                if best < 5.0 { n5 += 1; }
                if best < 12.0 { n12 += 1; }
            }
            println!("    pair {a} vs {b} [{}]: {} of {} pivots within 0.5 m of one of B's, {} duplicates (same mesh within 5 cm); 3D nearest <2 m {n2}, <5 m {n5}, <12 m {n12}", if k == 0 { "unplaced" } else { "placed" }, near, pa.len(), dup);
        }
    }
    let names: Vec<String> = cells.keys().cloned().collect();
    for a in &names {
        let mut line = String::new();
        for b in &names {
            if a == b {
                continue;
            }
            let shared = |k: usize| {
                let (ca, cb) = (&cells[a][k], &cells[b][k]);
                ca.iter().filter(|(x, z)| (-1..=1).any(|dx| (-1..=1).any(|dz| cb.contains(&(x + dx, z + dz))))).count()
            };
            let (u, pl) = (shared(0), shared(1));
            if u + pl > 0 {
                line += &format!(" {b}={u}->{pl}");
            }
        }
        println!("    cells of {a} ({}) next to:{line}", cells[a][0].len());
    }
}

fn main() -> anyhow::Result<()> {
    let install = hlassets::locate::find_install()?;
    let p = hlassets::provider::Provider::for_install(&install)?;
    // `PROBE_WHO=<substring>`: every map whose LevelStreaming exports stream a level whose path contains it.
    if let Ok(sub) = std::env::var("PROBE_WHO") {
        let sub = sub.to_ascii_lowercase();
        let maps: Vec<String> = p.packages().filter(|(_, _, m)| *m).map(|(_, path, _)| path.to_owned()).collect();
        for m in maps {
            for (lvl, class, x) in streams(&p, &m) {
                if lvl.to_ascii_lowercase().contains(&sub) {
                    println!("  WHO {m} streams {lvl} ({class}) hl[{}]", xf_str(&x));
                }
            }
        }
        return Ok(());
    }
    let mut keys: Vec<String> = std::env::args().skip(1).collect();
    if keys.is_empty() {
        let db = hlassets::gamedb::GameDb::open(&install)?;
        let mut k: Vec<String> = db.dungeon_entrance_rows()?.into_iter().map(|r| r.dungeon_name).collect();
        k.extend(db.dungeon_world_keys()?);
        k.push("Sanctuary".into());
        k.sort_by_key(|s| s.to_ascii_lowercase());
        k.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
        keys = k;
    }
    for key in &keys {
        let ix = match hlassets::worldindex::build_separate_world(&p, "probe", key) {
            Ok(ix) => ix,
            Err(e) => {
                println!("=== {key}: no world ({e:#})");
                continue;
            }
        };
        let r = &ix.regions[0];
        let root = r.hl["root"].as_str().unwrap_or("").to_owned();
        let detail: Vec<String> = r.detail.iter().map(|d| d.to_ascii_lowercase()).collect();
        println!("=== {key}: root {root}, {} levels exported, {} hints", detail.len(), ix.streamer_of.len());
        let mut g = Gatherer::new(&p, Options { world_mode: true, radius_cm: None, origin: D3::ZERO, no_placement: false });
        g.streamer_hints = ix.hints();
        let st = streams(&p, &root);
        for (lvl, class, x) in &st {
            let exported = detail.contains(&lvl.to_ascii_lowercase());
            let cur = g.resolve_placement(lvl, 0);
            let mark = if is_identity(x) { "  " } else { "XF" };
            println!(
                "  {mark} {:<28} {:<70} exported={} hl[{}] ours[{}]{}",
                class,
                lvl,
                exported as u8,
                xf_str(x),
                xf_str(&cur),
                if exported && !is_identity(x) && (cur.t.sub(x.t).len() > 1.0 || (cur.r.yaw_deg() - x.r.yaw_deg()).abs() > 0.1) { "  <== NOT APPLIED" } else { "" }
            );
        }
        // `PROBE_CLASS=<class>`: level-space positions (UE m) of that class's exports in every exported level.
        if let Ok(class) = std::env::var("PROBE_CLASS") {
            let mut g = Gatherer::new(&p, Options { world_mode: true, radius_cm: None, origin: D3::ZERO, no_placement: true });
            for d in &r.detail {
                let Ok(h) = p.header_by_path(d) else { continue };
                for i in 0..h.exports.len() {
                    if h.exports[i].is_template() || h.exports[i].data_offset == u64::MAX || p.class_name(&h, i) != class {
                        continue;
                    }
                    let x = g.component_level_xf(ObjRef::Export { pkg: h.id, index: i as u32 }, 0);
                    println!("  CLASS {} {}: ({:.1},{:.1},{:.1})", d.rsplit('/').next().unwrap_or(d), h.exports[i].name, x.t.x * 0.01, x.t.y * 0.01, x.t.z * 0.01);
                }
            }
        }
        if std::env::var("PROBE_LEVELS").is_ok_and(|v| v == "1") {
            level_report(&p, &r.detail, &st);
        }
        // Exported levels the root does not stream, with today's placement chain, and sublevels' own transforms.
        for d in &r.detail {
            if d.eq_ignore_ascii_case(&root) {
                continue;
            }
            let streamed = st.iter().any(|s| s.0.eq_ignore_ascii_case(d));
            let cur = g.resolve_placement(d, 0);
            if !streamed && !is_identity(&cur) {
                println!("  -- not streamed by root but placed: {d} ours[{}] {:?}", xf_str(&cur), g.out.placement.get(&d.to_ascii_lowercase()));
            }
            for (lvl, class, x) in streams(&p, d) {
                if !is_identity(&x) {
                    println!("  ~~ sublevel {d} streams {lvl} ({class}) with hl[{}]", xf_str(&x));
                }
            }
        }
    }
    Ok(())
}
