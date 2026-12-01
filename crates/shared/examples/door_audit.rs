//! Dev-only (rc90): does any door leaf swing through the world? (owner, rc89: "when doors open
//! sometimes they go through walls".)
//!
//! ```text
//! cargo run --release -p shared --features worldcol --example door_audit -- <world dir> [out.tsv]
//! ```
//! Every `door` object of every materialised detail tier: the leaf's test box
//! (`door_swing::leaf_probe`) is turned in [`door_swing::STEP_DEG`] steps each way about its hinge
//! against the static collision the server builds around it (instances of every tier within reach,
//! terrain; not HL's invisible pawn blockers), skipping what already touches the closed leaf and
//! the door's own frame (same pivot). Before: the rc89 swing, 92° both ways. After: the rc90
//! swing (`door_swing::choose` from each side's clear angle under the door's HL limits), for an
//! opener on either side.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use avian3d::prelude::*;
use bevy::prelude::*;
use serde_json::Value;
use shared::{
    door_swing::{self, SwingSpec},
    worldcol::{MeshProxy, WorldIndex, aabb_dist, door_leaf_closed_fix, door_leaf_closed_world, gates, mesh_proxy, parse_tf, place_proxy, terrain_colliders},
};

struct Body {
    col: Collider,
    tf: Transform,
    what: String,
}

fn json(p: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(p).ok()?).ok()
}

fn f32s(v: &Value) -> Vec<f32> {
    v.as_array().into_iter().flatten().filter_map(|x| x.as_f64().map(|x| x as f32)).collect()
}

/// Static collision of one tier within `r` (m, horizontal) of any of `at`.
fn bodies(dir: &Path, at: &[Vec3], r: f32, proxies: &mut HashMap<PathBuf, Option<MeshProxy>>, diags: &mut HashMap<PathBuf, Option<f32>>) -> Vec<Body> {
    let mut out = vec![];
    let Some(lj) = json(&dir.join("level.json")) else { return out };
    let asset = lj.get("asset_root").and_then(Value::as_str).map_or(dir.to_path_buf(), |x| dir.join(x));
    let meshes = lj.get("meshes").cloned().unwrap_or(Value::Null);
    let near = |p: Vec3| at.iter().any(|a| Vec2::new(p.x - a.x, p.z - a.z).length() < r);
    for inst in lj.get("instances").and_then(Value::as_array).into_iter().flatten() {
        let key = inst.get("mesh").and_then(Value::as_str).unwrap_or("");
        let source = inst.get("source").and_then(Value::as_str).unwrap_or("");
        let Some(m) = meshes.get(key) else { continue };
        let path = m.get("path").and_then(Value::as_str).unwrap_or("");
        if !inst.get("collision").and_then(Value::as_bool).unwrap_or(true) || gates::record_never_collides(source, path) {
            continue;
        }
        let (Some(glb), Some(side)) = (m.get("glb").and_then(Value::as_str), m.get("sidecar").and_then(Value::as_str)) else { continue };
        for t in inst.get("transforms").and_then(Value::as_array).into_iter().flatten() {
            let Some(tf) = parse_tf(&f32s(t)) else { continue };
            // A mesh's pivot can sit away from its triangles: big pieces (walls) are kept by size.
            let side_p = asset.join(side);
            if !near(tf.translation) {
                let diag = *diags.entry(side_p.clone()).or_insert_with(|| {
                    json(&side_p).and_then(|s| {
                        let b = s.get("bounds")?;
                        let (lo, hi) = (f32s(b.get("min")?), f32s(b.get("max")?));
                        (lo.len() == 3 && hi.len() == 3).then(|| (Vec3::from_slice(&hi) - Vec3::from_slice(&lo)).length())
                    })
                });
                let big = diag.map(|d| d * tf.scale.abs().max_element());
                if !big.is_some_and(|d| at.iter().any(|a| Vec2::new(tf.translation.x - a.x, tf.translation.z - a.z).length() < r + d)) {
                    continue;
                }
            }
            let proxy = proxies.entry(side_p.clone()).or_insert_with(|| mesh_proxy(&side_p, &asset.join(glb), None)).clone();
            if let Some((col, rigid)) = proxy.and_then(|p| place_proxy(&p, tf)) {
                out.push(Body { col, tf: rigid, what: format!("{key} [{source}]") });
            }
        }
    }
    if dir.join("terrain.json").is_file()
        && let Ok(t) = terrain_colliders(&dir.join("terrain.json"))
    {
        out.extend(t.into_iter().map(|(col, tf)| Body { col, tf, what: "terrain".into() }));
    }
    out
}

struct DoorCase {
    id: String,
    region: String,
    pos: Vec3,
    root: Transform,
    rest: Transform,
    probe: door_swing::LeafProbe,
    spec: SwingSpec,
    frameless: bool,
}

fn doors_of(dir: &Path, region: &str) -> Vec<DoorCase> {
    let Some(v) = json(&dir.join("objects.json")) else { return vec![] };
    let asset = dir.join(v.get("asset_root").and_then(Value::as_str).unwrap_or("../../.."));
    let mut out = vec![];
    for o in v.get("objects").and_then(Value::as_array).into_iter().flatten().filter(|o| o.get("family").and_then(Value::as_str) == Some("door")) {
        let Some(id) = o.get("id").and_then(Value::as_str) else { continue };
        let Some(root) = o.get("t").map(f32s).and_then(|t| parse_tf(&t)) else { continue };
        let leaf_name = o.pointer("/params/door/leaf").and_then(Value::as_str).unwrap_or("DoorMesh");
        let Some(p) = o.get("parts").and_then(Value::as_array).and_then(|ps| ps.iter().find(|p| p.get("name").and_then(Value::as_str) == Some(leaf_name))) else { continue };
        let (Some(mesh), Some(mut leaf)) = (p.get("mesh").and_then(Value::as_str), p.get("t").map(f32s).and_then(|t| parse_tf(&t))) else { continue };
        if let Some(fix) = door_leaf_closed_fix(o.get("params")) {
            // `OPENHL_AUDIT_FRAMELESS_TURN=<deg>`: try another closed turn for frameless doors.
            let fix = std::env::var("OPENHL_AUDIT_FRAMELESS_TURN").ok().and_then(|v| v.parse::<f32>().ok()).map_or(fix, |d| Quat::from_rotation_y(d.to_radians()));
            leaf = door_leaf_closed_world(&root, &leaf, fix);
        } else if let Some(d) = std::env::var("OPENHL_AUDIT_FRAMED_TURN").ok().and_then(|v| v.parse::<f32>().ok()) {
            // `OPENHL_AUDIT_FRAMED_TURN=<deg>`: try a closed turn for framed doors too.
            leaf = door_leaf_closed_world(&root, &leaf, Quat::from_rotation_y(d.to_radians()));
        }
        let Some(side) = json(&asset.join("meshes").join(format!("{mesh}.json"))) else { continue };
        let b = |k: &str| side.pointer(&format!("/bounds/{k}")).map(f32s).filter(|a| a.len() == 3).map(|a| Vec3::from_slice(&a));
        let (Some(lo), Some(hi)) = (b("min"), b("max")) else { continue };
        let rest = Transform::from_matrix(root.to_matrix().inverse() * leaf.to_matrix());
        out.push(DoorCase {
            id: id.to_owned(),
            region: region.to_owned(),
            pos: root.translation,
            root,
            rest,
            probe: door_swing::leaf_probe(lo, hi, leaf.scale),
            spec: door_swing::spec(o.get("params")),
            frameless: door_leaf_closed_fix(o.get("params")).is_some(),
        });
    }
    out
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 2 {
        eprintln!("usage: door_audit <world dir> [out.tsv]");
        std::process::exit(2);
    }
    let world = WorldIndex::load(Path::new(&a[1])).unwrap_or_else(|e| panic!("{e}"));
    let mut cases = vec![];
    for r in world.regions.iter().filter(|r| !r.is_backdrop()) {
        if let Some(dir) = &r.detail {
            cases.extend(doors_of(dir, &r.key));
        }
    }
    let reach = 4.5;
    let mut proxies = HashMap::new();
    let mut diags = HashMap::new();
    let mut tier_bodies: HashMap<String, Vec<Body>> = HashMap::new();
    let mut tsv = String::from("id\tregion\tx\ty\tz\tbefore_free_pos\tbefore_free_neg\tfree_pos\tfree_neg\tafter_away_pos\tafter_away_neg\tfirst_hit\tframeless\tdoorway_bodies\n");
    let (mut before_any, mut before_both, mut after_any, mut after_floor) = (0usize, 0usize, 0usize, 0usize);
    let (mut flipped, mut shortened) = (0usize, 0usize);
    for (n, c) in cases.iter().enumerate() {
        // Every tier near the door (a doorway's wall can belong to the next room's tier).
        let near: Vec<&str> = world
            .regions
            .iter()
            .filter(|r| !r.is_backdrop() && r.detail.as_ref().is_some_and(|d| d.join("level.json").is_file()) && r.bounds.is_some_and(|b| aabb_dist(c.pos, b) < reach))
            .map(|r| r.key.as_str())
            .collect();
        for k in &near {
            if !tier_bodies.contains_key(*k) {
                let r = world.regions.iter().find(|r| r.key == *k).expect("region");
                let dir = r.detail.as_ref().expect("detail");
                let at: Vec<Vec3> = cases.iter().filter(|d| d.region == *k || r.bounds.is_some_and(|b| aabb_dist(d.pos, b) < reach)).map(|d| d.pos).collect();
                tier_bodies.insert((*k).to_owned(), bodies(dir, &at, reach, &mut proxies, &mut diags));
            }
        }
        let all: Vec<&Body> = near.iter().flat_map(|k| tier_bodies[*k].iter()).filter(|b| b.tf.translation.distance(c.pos) < 60.0).collect();
        let shape = Collider::cuboid(c.probe.half.x * 2.0, c.probe.half.y * 2.0, c.probe.half.z * 2.0);
        let hits = |deg: f32| -> Vec<usize> {
            let (p, r) = door_swing::probe_pose(&c.probe, &door_swing::leaf_at(&c.root.to_matrix(), &c.rest, deg));
            all.iter().enumerate().filter(|(_, b)| avian3d::collision::collider::contact_query::intersection_test(&shape, p, r, &b.col, b.tf.translation, b.tf.rotation).unwrap_or(false)).map(|(i, _)| i).collect()
        };
        // What touches the closed leaf (the doorway itself), and the door's own frame (its pivot).
        let near = |s: f32| -> Vec<usize> { door_swing::doorway_steps().flat_map(|a| hits(s * a)).collect() };
        let mut skip: Vec<usize> = door_swing::doorway(hits(0.0), &near(1.0), &near(-1.0));
        skip.extend(all.iter().enumerate().filter(|(_, b)| b.tf.translation.distance(c.root.translation) < 0.02 && b.tf.rotation.dot(c.root.rotation).abs() > 0.9995).map(|(i, _)| i));
        let mut first_hit = String::new();
        let mut blocked = |deg: f32| {
            let h: Vec<usize> = hits(deg).into_iter().filter(|i| !skip.contains(i)).collect();
            if let Some(&i) = h.first()
                && first_hit.is_empty()
            {
                first_hit = format!("{deg:.0}: {}", all[i].what);
            }
            !h.is_empty()
        };
        let b_pos = door_swing::free_deg(door_swing::OLD_SWING_DEG, 1.0, &mut blocked);
        let b_neg = door_swing::free_deg(door_swing::OLD_SWING_DEG, -1.0, &mut blocked);
        let f_pos = door_swing::free_deg(c.spec.pos_deg, 1.0, &mut blocked);
        let f_neg = door_swing::free_deg(c.spec.neg_deg, -1.0, &mut blocked);
        let bad = (b_pos < door_swing::OLD_SWING_DEG) as usize + (b_neg < door_swing::OLD_SWING_DEG) as usize;
        before_any += (bad > 0) as usize;
        before_both += (bad == 2) as usize;
        let free = |s: f32| if s > 0.0 { f_pos } else { f_neg };
        let mut after = vec![];
        for away in [1.0f32, -1.0] {
            let (side, deg) = door_swing::choose(&c.spec, away, f_pos, f_neg);
            after.push(format!("{}{deg:.0}", if side > 0.0 { "+" } else { "-" }));
            flipped += (side != away) as usize;
            shortened += (deg < c.spec.limit(side)) as usize;
            if deg > free(side) + 1e-3 {
                after_any += 1;
                after_floor += 1;
            }
        }
        tsv.push_str(&format!(
            "{}\t{}\t{:.2}\t{:.2}\t{:.2}\t{b_pos:.0}\t{b_neg:.0}\t{f_pos:.0}\t{f_neg:.0}\t{}\t{}\t{first_hit}\t{}\t{}\n",
            c.id, c.region, c.pos.x, c.pos.y, c.pos.z, after[0], after[1], c.frameless, skip.len()
        ));
        if n % 25 == 0 {
            eprintln!("door_audit: {n}/{}", cases.len());
        }
    }
    println!("door_audit: {} doors in {} tiers ({} bodies built)", cases.len(), tier_bodies.len(), tier_bodies.values().map(Vec::len).sum::<usize>());
    println!("  before (92° both ways): {before_any} doors swing into the world on at least one side, {before_both} on both");
    println!(
        "  after (rc90, opener on each side = {} swings): {after_any} swings into the world (all at the {}° floor: {after_floor}); {flipped} swings turned to the other side, {shortened} stop short of the HL limit",
        cases.len() * 2,
        door_swing::MIN_SWING_DEG
    );
    if let Some(p) = a.get(2) {
        let _ = std::fs::write(p, tsv);
    }
}
