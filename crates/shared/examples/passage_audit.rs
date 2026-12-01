//! Dev-only (rc177): is any doorway or passage blocked for a player walking through it? (owner,
//! rc176: "a door that opened is invisibly blocking me from going through"; the Fat Lady's hole held
//! a hidden box.)
//!
//! ```text
//! cargo run --release -p shared --features worldcol --example passage_audit -- <world dir> <out dir>
//! ```
//! The solid world is what the server simulates: [`worldcol::build_tier_colliders`] of every
//! collision region within reach (its own tier and the neighbours: walls, frames, kept hidden
//! shapes, HL's invisible blockers, vault seals, terrain), so the rule files under test are the
//! server's own (`gates.rs`, `colliders.rs`). A door's own leaf is not in it (an object part the
//! client moves; the server adds it only while the door is locked: those are listed apart).
//!
//! 1. Openings (`openings.tsv`): every `door` object (leaf closed pose = the doorway), the Fat Lady
//!    portrait (frame), the portcullis gates, the spell doors' moving pieces and HL's common-room
//!    entrances and other moving-entrance Blueprints. The standing body
//!    ([`worldcol::standing_capsule`] with the ledge rest, [`worldcol::standing_blocked_by`]) is
//!    walked through the opening along its thin axis, `REACH` m to each side, in lanes across its
//!    width; the opening passes when one lane is clear the whole way.
//! 2. Plugs (`plugs.tsv`): every kept hidden collider (level.json `collision_only`, `blockers`, vault
//!    seals) and every engine-shape collider of a gameplay Blueprint, shaped like a slab across a gap
//!    (thin across, at most 8 m tall): a plug when a body stands on both sides of it and in its middle
//!    once it is gone, but not with it there — it alone closes a walkable gap.
//!
//! `OPENHL_AUDIT_ONLY=<substring>`: only openings / plugs whose id or source contains it (floors: regions).
//!
//! rc179 (`colliders::no_simple_collision`): `OPENHL_AUDIT_FLOORS=survey` / `check:<survey dir>` walks a body over
//! every collider the rule leaves out, before and after ([`floors`]); `OPENHL_AUDIT_POINTS=<file>` stands one on
//! listed points (floo, arrivals) ([`points`]).

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use avian3d::collision::collider::contact_query::{intersection_test, time_of_impact};
use avian3d::prelude::*;
use bevy::prelude::*;
use serde_json::Value;
use shared::worldcol::{self, MeshCache, WorldIndex, aabb_dist, door_leaf_closed_fix, door_leaf_closed_world, gates, parse_tf, standing_blocked_by};

/// How far each side of the opening's plane the body is walked (m).
const REACH: f32 = 0.7;
const STEP: f32 = 0.05;
const LANE: f32 = 0.1;

fn json(p: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(p).ok()?).ok()
}

fn f32s(v: &Value) -> Vec<f32> {
    v.as_array().into_iter().flatten().filter_map(|x| x.as_f64().map(|x| x as f32)).collect()
}

fn quant(p: Vec3) -> [i32; 3] {
    [(p.x * 100.0).round() as i32, (p.y * 100.0).round() as i32, (p.z * 100.0).round() as i32]
}

/// What a built collider is (its level.json record), for the report.
#[derive(Clone, Default)]
struct Origin {
    source: String,
    mesh_path: String,
    /// Kept hidden collision (`collision_only`), an invisible blocker or a vault seal.
    hidden: bool,
    blocker: bool,
}

struct Built {
    cols: Vec<(Collider, Transform)>,
    aabbs: Vec<(Vec3, Vec3)>,
    origin: Vec<Origin>,
}

fn build(dir: &Path, cache: &mut MeshCache) -> Built {
    let (cols, st) = worldcol::build_tier_colliders(dir, cache).unwrap_or_else(|e| {
        eprintln!("passage_audit: {}: {e}", dir.display());
        (vec![], Default::default())
    });
    // Name every collider by its record's position (the build places each instance at its own
    // transform's translation, a blocker at its centre `c`).
    let mut by_pos: HashMap<[i32; 3], Origin> = HashMap::new();
    let mut blockers: HashMap<[i32; 3], Origin> = HashMap::new();
    if let Some(lj) = json(&dir.join("level.json")) {
        let meshes = lj.get("meshes").cloned().unwrap_or(Value::Null);
        for inst in lj.get("instances").and_then(Value::as_array).into_iter().flatten() {
            if !inst.get("collision").and_then(Value::as_bool).unwrap_or(false) {
                continue;
            }
            let source = inst.get("source").and_then(Value::as_str).unwrap_or("").to_owned();
            let mesh_path = inst.get("mesh").and_then(Value::as_str).and_then(|k| meshes.pointer(&format!("/{k}/path"))).and_then(Value::as_str).unwrap_or("").to_owned();
            let hidden = inst.get("collision_only").and_then(Value::as_bool).unwrap_or(false);
            for t in inst.get("transforms").and_then(Value::as_array).into_iter().flatten() {
                if let Some(tf) = parse_tf(&f32s(t)) {
                    by_pos.entry(quant(tf.translation)).or_insert(Origin { source: source.clone(), mesh_path: mesh_path.clone(), hidden, blocker: false });
                }
            }
        }
        for b in lj.get("blockers").and_then(Value::as_array).into_iter().flatten() {
            if let Some(c) = b.get("c").map(f32s).filter(|c| c.len() == 3) {
                let source = b.get("source").and_then(Value::as_str).unwrap_or("").to_owned();
                blockers.insert(quant(Vec3::from_slice(&c)), Origin { source, mesh_path: b.get("class").and_then(Value::as_str).unwrap_or("").to_owned(), hidden: true, blocker: true });
            }
        }
    }
    let first_blocker = st.first_blocker(cols.len());
    let origin = cols
        .iter()
        .enumerate()
        .map(|(i, (_, tf))| {
            let q = quant(tf.translation);
            if i >= first_blocker {
                blockers.get(&q).cloned().unwrap_or(Origin { source: "vault seal".into(), mesh_path: String::new(), hidden: true, blocker: true })
            } else {
                by_pos.get(&q).cloned().unwrap_or(Origin { source: "terrain".into(), ..default() })
            }
        })
        .collect();
    let aabbs = cols.iter().map(|(c, tf)| c.aabb(tf.translation, tf.rotation)).map(|a| (a.min, a.max)).collect();
    Built { cols, aabbs, origin }
}

#[derive(Clone)]
struct Opening {
    id: String,
    kind: &'static str,
    region: String,
    /// Centre of the doorway at floor height.
    floor: Vec3,
    /// Horizontal unit vectors: through the opening, and across it.
    n: Vec3,
    w: Vec3,
    half_w: f32,
    height: f32,
    locked: bool,
}

/// The opening a part spans: its mesh bounds placed at `tf` (world), thin horizontal axis = `n`.
fn opening_of(id: &str, kind: &'static str, region: &str, lo: Vec3, hi: Vec3, tf: &Transform, locked: bool) -> Option<Opening> {
    let half = (hi - lo) * 0.5 * tf.scale.abs();
    let centre = tf.transform_point((lo + hi) * 0.5);
    let axes = [tf.rotation * Vec3::X, tf.rotation * Vec3::Y, tf.rotation * Vec3::Z];
    // The most vertical axis is the height; of the other two, the thinner is through the opening.
    let up = (0..3).max_by(|&a, &b| axes[a].y.abs().total_cmp(&axes[b].y.abs()))?;
    let others: Vec<usize> = (0..3).filter(|&k| k != up).collect();
    let (thin, wide) = if half[others[0]] <= half[others[1]] { (others[0], others[1]) } else { (others[1], others[0]) };
    let n = axes[thin].with_y(0.0).normalize_or_zero();
    let w = axes[wide].with_y(0.0).normalize_or_zero();
    if n == Vec3::ZERO || w == Vec3::ZERO {
        return None;
    }
    let height = 2.0 * half[up] * axes[up].y.abs().max(1e-3);
    let floor = centre - Vec3::Y * (height * 0.5);
    Some(Opening { id: id.to_owned(), kind, region: region.to_owned(), floor, n, w, half_w: half[wide], height, locked })
}

fn bounds_of(asset: &Path, mesh: &str) -> Option<(Vec3, Vec3)> {
    let side = json(&asset.join("meshes").join(format!("{mesh}.json")))?;
    let b = |k: &str| side.pointer(&format!("/bounds/{k}")).map(f32s).filter(|a| a.len() == 3).map(|a| Vec3::from_slice(&a));
    Some((b("min")?, b("max")?))
}

/// HL Blueprints whose moving part is a way in (common-room entrances, secret shelves, gates).
const ENTRANCE_CLASSES: &[&str] = &["Entrance_C", "BP_Gargoyle_C", "LRA_BookShelf", "EvilGate", "AncientGate", "Hog_DungeonWall", "Fireplace"];

fn openings_of(dir: &Path, region: &str) -> Vec<Opening> {
    let Some(v) = json(&dir.join("objects.json")) else { return vec![] };
    let asset = dir.join(v.get("asset_root").and_then(Value::as_str).unwrap_or("../../.."));
    let mut out = vec![];
    let mut bare = vec![];
    for o in v.get("objects").and_then(Value::as_array).into_iter().flatten() {
        let (Some(id), Some(family), Some(class)) = (o.get("id").and_then(Value::as_str), o.get("family").and_then(Value::as_str), o.get("class").and_then(Value::as_str)) else { continue };
        let Some(root) = o.get("t").map(f32s).and_then(|t| parse_tf(&t)) else { continue };
        let parts: Vec<&Value> = o.get("parts").and_then(Value::as_array).into_iter().flatten().collect();
        let part = |name: &str| parts.iter().copied().find(|p| p.get("name").and_then(Value::as_str) == Some(name));
        let placed = |p: &Value| -> Option<(String, Transform)> { Some((p.get("mesh")?.as_str()?.to_owned(), parse_tf(&f32s(p.get("level_t").or(p.get("t"))?))?)) };
        let locked = shared_lock(o.get("params"));
        let mut push = |kind: &'static str, p: Option<&Value>, fix: Option<Quat>| {
            let Some((mesh, mut tf)) = p.and_then(placed) else { return };
            if let Some(fix) = fix {
                tf = door_leaf_closed_world(&root, &tf, fix);
            }
            if let Some((lo, hi)) = bounds_of(&asset, &mesh)
                && let Some(op) = opening_of(id, kind, region, lo, hi, &tf, locked)
            {
                out.push(op);
            }
        };
        match family {
            "door" => push("door", part(o.pointer("/params/door/leaf").and_then(Value::as_str).unwrap_or("DoorMesh")), door_leaf_closed_fix(o.get("params"))),
            // (By class, not `gates::is_portrait_passage`: found with `OPENHL_PORTRAIT_PASSAGE=0` too.)
            "painting" if class.contains("PortraitPainting_FatLady") => push("portrait", part("Frame"), None),
            "gate" => {
                for m in o.pointer("/params/gate/moving").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
                    push("gate", part(m), None);
                }
            }
            "spell_door" => {
                for m in o.pointer("/params/spell_door/pieces").and_then(Value::as_array).into_iter().flatten().filter_map(|p| p.get("part").and_then(Value::as_str)) {
                    push("spell_door", part(m), None);
                }
            }
            _ if ENTRANCE_CLASSES.iter().any(|c| class.contains(c)) => {
                // The largest drawn part is the way in (the wall, the barrel, the shelf).
                let best = parts
                    .iter()
                    .copied()
                    .filter_map(|p| {
                        let (mesh, tf) = placed(p)?;
                        let (lo, hi) = bounds_of(&asset, &mesh)?;
                        Some(((hi - lo) * tf.scale.abs(), p))
                    })
                    .max_by(|a, b| a.0.element_product().total_cmp(&b.0.element_product()));
                match best {
                    Some((_, p)) => push("entrance", Some(p), None),
                    // No drawn part (Ravenclaw's door, the gargoyles): a 1.2 m opening at the root.
                    None => bare.push(Opening {
                        id: id.to_owned(),
                        kind: "entrance(no mesh)",
                        region: region.to_owned(),
                        floor: root.translation,
                        n: (root.rotation * Vec3::X).with_y(0.0).normalize_or(Vec3::X),
                        w: (root.rotation * Vec3::Z).with_y(0.0).normalize_or(Vec3::Z),
                        half_w: 0.6,
                        height: 2.0,
                        locked,
                    }),
                }
            }
            _ => {}
        }
    }
    out.extend(bare);
    out
}

/// `params.lock` starts locked (`shared::locks::initial_lock`, `net` feature: same rule).
fn shared_lock(params: Option<&Value>) -> bool {
    params.and_then(|p| p.get("lock")).and_then(|l| l.get("locked")).and_then(Value::as_bool).unwrap_or(false)
}

/// The colliders (index into `near`) a standing body at `feet` overlaps, with the controller's
/// ledge rest ([`standing_blocked_by`]); empty = it stands there.
fn hits_at(near: &[(&(Collider, Transform), usize)], feet: Vec3) -> Vec<usize> {
    let mut hit = vec![];
    standing_blocked_by(
        feet,
        |disc, from, max| {
            near.iter()
                .filter_map(|((c, tf), _)| time_of_impact(disc, from, Quat::IDENTITY, Vec3::NEG_Y, c, tf.translation, tf.rotation, Vec3::ZERO, max).ok().flatten())
                .map(|t| t.time_of_impact)
                .min_by(f32::total_cmp)
        },
        |shape, centre| {
            for ((c, tf), k) in near {
                if intersection_test(shape, centre, Quat::IDENTITY, c, tf.translation, tf.rotation).unwrap_or(false) && !hit.contains(k) {
                    hit.push(*k);
                }
            }
            !hit.is_empty()
        },
    );
    hit
}

/// The floor under `p` within `up`..`down` m (the rest disc cast down), skipping `skip`.
fn floor_at(near: &[(&(Collider, Transform), usize)], p: Vec3, up: f32, down: f32) -> Option<f32> {
    let disc = Collider::cylinder(shared::movement::sensor_radius(shared::movement::CAPSULE_RADIUS), 0.0);
    let from = p + Vec3::Y * up;
    near.iter()
        .filter_map(|((c, tf), _)| time_of_impact(&disc, from, Quat::IDENTITY, Vec3::NEG_Y, c, tf.translation, tf.rotation, Vec3::ZERO, up + down).ok().flatten())
        .map(|t| t.time_of_impact)
        .min_by(f32::total_cmp)
        .map(|d| from.y - d)
}

struct World {
    index: WorldIndex,
    cache: MeshCache,
    built: HashMap<String, (Built, u64)>,
    clock: u64,
    keep: usize,
}

impl World {
    /// Collision regions whose bounds come within `r` of `p` (and `own`, always).
    fn near_keys(&self, p: Vec3, r: f32, own: &str) -> Vec<String> {
        let mut keys: Vec<String> = self
            .index
            .regions
            .iter()
            .filter(|g| g.detail.as_ref().is_some_and(|d| d.join("level.json").is_file()))
            .filter(|g| g.key == own || (g.server_streams() && worldcol::season_region_active(&g.kind, &g.key) && g.bounds.is_some_and(|b| aabb_dist(p, b) < r)))
            .map(|g| g.key.clone())
            .collect();
        keys.sort();
        keys.dedup();
        keys
    }

    fn ensure(&mut self, keys: &[String]) {
        self.clock += 1;
        for k in keys {
            if let Some(b) = self.built.get_mut(k) {
                b.1 = self.clock;
                continue;
            }
            let dir = self.index.regions.iter().find(|g| &g.key == k).and_then(|g| g.detail.clone()).expect("detail");
            let b = build(&dir, &mut self.cache);
            self.built.insert(k.clone(), (b, self.clock));
        }
        while self.built.len() > self.keep {
            let Some(old) = self.built.iter().filter(|(k, _)| !keys.contains(k)).min_by_key(|(_, (_, t))| *t).map(|(k, _)| k.clone()) else { break };
            self.built.remove(&old);
        }
    }

    /// Every collider of `keys` whose bounds come within `r` of `p`: (collider, (key, index)).
    fn gather(&self, keys: &[String], p: Vec3, r: f32) -> (Vec<&(Collider, Transform)>, Vec<(String, usize)>) {
        // `OPENHL_AUDIT_DROP="a;b"`: leave out colliders whose source contains any (what-if runs).
        static DROP: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
        let drop = DROP.get_or_init(|| std::env::var("OPENHL_AUDIT_DROP").map(|v| v.split(';').filter(|s| !s.is_empty()).map(str::to_owned).collect()).unwrap_or_default());
        let (mut cols, mut ids) = (vec![], vec![]);
        for k in keys {
            let b = &self.built[k].0;
            for (i, a) in b.aabbs.iter().enumerate() {
                if aabb_dist(p, *a) < r && !drop.iter().any(|d| b.origin[i].source.contains(d.as_str())) {
                    cols.push(&b.cols[i]);
                    ids.push((k.clone(), i));
                }
            }
        }
        (cols, ids)
    }

    fn origin(&self, id: &(String, usize)) -> &Origin {
        &self.built[&id.0].0.origin[id.1]
    }
}

fn describe(w: &World, id: &(String, usize)) -> String {
    let o = w.origin(id);
    format!("{}{} [{}] ({})", if o.blocker { "BLOCKER " } else if o.hidden { "HIDDEN " } else { "" }, o.source, o.mesh_path.rsplit('/').next().unwrap_or(""), id.0)
}

/// Walks the opening: Some(lane offset) of the first clear lane, else the blockers met on the
/// centre lane (and at which `s`).
fn walk(w: &World, keys: &[String], op: &Opening, reach: f32) -> Result<f32, Vec<(f32, String)>> {
    let mid = op.floor;
    let (cols, ids) = w.gather(keys, mid + Vec3::Y, reach + op.half_w + 3.0);
    let near: Vec<(&(Collider, Transform), usize)> = cols.into_iter().zip(0..).collect();
    let r = shared::movement::CAPSULE_RADIUS;
    let max_o = (op.half_w - r).max(0.0);
    let mut lanes = vec![0.0f32];
    let mut o = LANE;
    while o <= max_o + 1e-3 {
        lanes.push(o);
        lanes.push(-o);
        o += LANE;
    }
    let mut first: Vec<(f32, String)> = vec![];
    for (li, lane) in lanes.iter().enumerate() {
        let mut clear = true;
        let mut s = -reach;
        while s <= reach + 1e-4 {
            let feet = mid + op.w * *lane + op.n * s;
            let h = hits_at(&near, feet);
            if !h.is_empty() {
                clear = false;
                if li == 0 && first.is_empty() {
                    first = h.iter().map(|&k| (s, describe(w, &ids[k]))).collect();
                }
                break;
            }
            s += STEP;
        }
        if clear {
            return Ok(*lane);
        }
    }
    Err(first)
}

struct Plug {
    key: String,
    i: usize,
    centre: Vec3,
    n: Vec3,
    depth: f32,
}

/// Hidden colliders and gameplay engine shapes shaped like a slab across a gap.
fn plug_candidates(w: &World, key: &str) -> Vec<Plug> {
    let b = &w.built[key].0;
    let mut out = vec![];
    for (i, ((_, tf), o)) in b.cols.iter().zip(&b.origin).enumerate() {
        let actor = gates::split_source(&o.source).1;
        let gameplay_shape = o.mesh_path.to_ascii_lowercase().starts_with("/engine/basicshapes/") && (actor.starts_with("BP_") || actor.contains("_GEN_VARIABLE_"));
        if !(o.hidden || gameplay_shape) {
            continue;
        }
        let (lo, hi) = b.aabbs[i];
        let size = hi - lo;
        if size.y > 8.0 || size.y < 1.0 {
            continue;
        }
        let centre = (lo + hi) * 0.5;
        // Across: the thinner of the collider's own horizontal axes (a blocker's hull is
        // world-placed: X and Z). Depth / width from the world AABB (exact for axis-aligned boxes;
        // a turned box reads thicker, so this errs toward fewer candidates).
        let best = [tf.rotation * Vec3::X, tf.rotation * Vec3::Z]
            .into_iter()
            .filter_map(|axis| {
                let n = axis.with_y(0.0).normalize_or_zero();
                (n != Vec3::ZERO).then(|| {
                    let wdir = Vec3::new(-n.z, 0.0, n.x);
                    (n, n.x.abs() * size.x + n.z.abs() * size.z, wdir.x.abs() * size.x + wdir.z.abs() * size.z)
                })
            })
            .min_by(|a, b| a.1.total_cmp(&b.1));
        let Some((n, depth, width)) = best else { continue };
        if depth > 1.5 || width < 0.6 || width > 12.0 || depth > width {
            continue;
        }
        out.push(Plug { key: key.to_owned(), i, centre, n, depth });
    }
    out
}

/// A region's level.json has anything [`plug_candidates`] could pick (skips building the rest).
fn has_plug_records(dir: &Path) -> bool {
    let Some(lj) = json(&dir.join("level.json")) else { return false };
    if lj.get("blockers").and_then(Value::as_array).is_some_and(|b| !b.is_empty()) {
        return true;
    }
    let meshes = lj.get("meshes").cloned().unwrap_or(Value::Null);
    lj.get("instances").and_then(Value::as_array).into_iter().flatten().any(|i| {
        let coll = i.get("collision").and_then(Value::as_bool).unwrap_or(false);
        let hidden = i.get("collision_only").and_then(Value::as_bool).unwrap_or(false);
        let source = i.get("source").and_then(Value::as_str).unwrap_or("");
        let actor = gates::split_source(source).1;
        let shape = i.get("mesh").and_then(Value::as_str).and_then(|k| meshes.pointer(&format!("/{k}/path"))).and_then(Value::as_str).is_some_and(|p| p.to_ascii_lowercase().starts_with("/engine/basicshapes/"));
        coll && (hidden || (shape && (actor.starts_with("BP_") || actor.contains("_GEN_VARIABLE_"))))
    }) || lj.get("instances").and_then(Value::as_array).into_iter().flatten().any(|i| i.get("source").and_then(Value::as_str).is_some_and(|s| s.contains("LOCATOR_Vault_Connection")))
}

/// rc179: one placed trimesh fallback of a mesh HL gives no pawn collision (sidecar `collision.body ==
/// "no_simple"`: what `colliders::no_simple_collision` leaves out), as a world AABB.
struct Cand {
    region: String,
    source: String,
    mesh: String,
    lo: Vec3,
    hi: Vec3,
}

/// The [`Cand`]s of one region tier (every colliding instance the loader would keep but for the rule).
fn no_simple_candidates(dir: &Path, region: &str, sidecars: &mut HashMap<PathBuf, Option<(Vec3, Vec3)>>) -> Vec<Cand> {
    let Some(lj) = json(&dir.join("level.json")) else { return vec![] };
    let asset = dir.join(lj.get("asset_root").and_then(Value::as_str).unwrap_or("../../.."));
    let meshes = lj.get("meshes").cloned().unwrap_or(Value::Null);
    let mut out = vec![];
    for inst in lj.get("instances").and_then(Value::as_array).into_iter().flatten() {
        if !inst.get("collision").and_then(Value::as_bool).unwrap_or(false) {
            continue;
        }
        let source = inst.get("source").and_then(Value::as_str).unwrap_or("");
        let Some(m) = inst.get("mesh").and_then(Value::as_str).and_then(|k| meshes.get(k)) else { continue };
        let path = m.get("path").and_then(Value::as_str).unwrap_or("");
        if gates::record_never_collides(source, path) {
            continue;
        }
        let Some(side) = m.get("sidecar").and_then(Value::as_str).map(|s| asset.join(s)) else { continue };
        let bounds = *sidecars.entry(side.clone()).or_insert_with(|| {
            let v = json(&side)?;
            let c = v.get("collision")?;
            let trimesh = c.get("use_trimesh").and_then(Value::as_bool) == Some(true) && c.get("shapes").and_then(Value::as_array).is_none_or(Vec::is_empty);
            let p = v.get("path").and_then(Value::as_str).unwrap_or("");
            let out = trimesh && worldcol::colliders::no_simple_body(c) && !worldcol::colliders::decorative_trimesh(p) && !worldcol::colliders::never_collides(p);
            let b = |k: &str| v.pointer(&format!("/bounds/{k}")).map(f32s).filter(|a| a.len() == 3).map(|a| Vec3::from_slice(&a));
            out.then(|| Some((b("min")?, b("max")?))).flatten()
        });
        let Some((blo, bhi)) = bounds else { continue };
        for t in inst.get("transforms").and_then(Value::as_array).into_iter().flatten() {
            let Some(tf) = parse_tf(&f32s(t)) else { continue };
            let (mut lo, mut hi) = (Vec3::MAX, Vec3::MIN);
            for k in 0..8 {
                let c = Vec3::new(if k & 1 == 0 { blo.x } else { bhi.x }, if k & 2 == 0 { blo.y } else { bhi.y }, if k & 4 == 0 { blo.z } else { bhi.z });
                let w = tf.transform_point(c);
                lo = lo.min(w);
                hi = hi.max(w);
            }
            out.push(Cand { region: region.to_owned(), source: source.to_owned(), mesh: path.to_owned(), lo, hi });
        }
    }
    out
}

/// Distance down from `from` to the first collider the rest disc meets within `max` (`near` prefiltered).
fn first_down(near: &[(&(Collider, Transform), usize)], from: Vec3, max: f32) -> Option<f32> {
    let disc = Collider::cylinder(shared::movement::sensor_radius(shared::movement::CAPSULE_RADIUS), 0.0);
    near.iter()
        .filter_map(|((c, tf), _)| time_of_impact(&disc, from, Quat::IDENTITY, Vec3::NEG_Y, c, tf.translation, tf.rotation, Vec3::ZERO, max).ok().flatten())
        .map(|t| t.time_of_impact)
        .min_by(f32::total_cmp)
}

/// The colliders around a group of candidates, bucketed by 4 m ground cells (a column query reads one cell).
struct ColIndex<'a> {
    items: Vec<(&'a (Collider, Transform), (Vec3, Vec3))>,
    cells: HashMap<(i32, i32), Vec<usize>>,
}

const CELL: f32 = 4.0;
/// How far a column reaches sideways (m): the standing body's radius and the ledge rest's disc, with margin.
const REACH_XZ: f32 = 0.6;

impl<'a> ColIndex<'a> {
    /// Every built collider of `keys` whose AABB meets `lo..hi` grown by 2 m.
    fn new(w: &'a World, keys: &[String], lo: Vec3, hi: Vec3) -> Self {
        static DROP: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
        let drop = DROP.get_or_init(|| std::env::var("OPENHL_AUDIT_DROP").map(|v| v.split(';').filter(|s| !s.is_empty()).map(str::to_owned).collect()).unwrap_or_default());
        let (lo, hi) = (lo - Vec3::splat(2.0), hi + Vec3::splat(2.0));
        let mut ix = ColIndex { items: vec![], cells: HashMap::new() };
        for k in keys {
            let b = &w.built[k].0;
            for (i, a) in b.aabbs.iter().enumerate() {
                if a.1.cmplt(lo).any() || a.0.cmpgt(hi).any() || drop.iter().any(|d| b.origin[i].source.contains(d.as_str())) {
                    continue;
                }
                let (a0, a1) = (a.0.max(lo), a.1.min(hi));
                let n = ix.items.len();
                ix.items.push((&b.cols[i], *a));
                let c = |v: f32| ((v) / CELL).floor() as i32;
                for cx in c(a0.x - REACH_XZ)..=c(a1.x + REACH_XZ) {
                    for cz in c(a0.z - REACH_XZ)..=c(a1.z + REACH_XZ) {
                        ix.cells.entry((cx, cz)).or_default().push(n);
                    }
                }
            }
        }
        ix
    }

    /// The colliders whose footprint comes within [`REACH_XZ`] of the column at `x, z`.
    fn column(&self, x: f32, z: f32) -> Vec<(&'a (Collider, Transform), usize)> {
        let key = ((x / CELL).floor() as i32, (z / CELL).floor() as i32);
        self.cells
            .get(&key)
            .into_iter()
            .flatten()
            .filter(|&&n| {
                let (lo, hi) = self.items[n].1;
                x > lo.x - REACH_XZ && x < hi.x + REACH_XZ && z > lo.z - REACH_XZ && z < hi.z + REACH_XZ
            })
            .map(|&n| (self.items[n].0, n))
            .collect()
    }
}

/// rc179 floor safety: `OPENHL_AUDIT_FLOORS=survey` (run with `OPENHL_NO_SIMPLE_COLLISION=1`, the old world): every
/// spot a standing body fits on over the footprint of every [`Cand`] (`candidates.tsv`, `spots.tsv`).
/// `OPENHL_AUDIT_FLOORS=check:<survey dir>` (the new world): what each spot stands on now (`floor_check.tsv`, per
/// candidate `floor_cands.tsv`): the same floor, a step (≤ `MAX_STEP_HEIGHT` lower), a ledge (to 1 m), a drop (more)
/// or nothing within 3 m (a hole).
fn floors(w: &mut World, mode: &str, out_dir: &Path) {
    let mut sidecars = HashMap::new();
    let only = std::env::var("OPENHL_AUDIT_ONLY").ok();
    let regions: Vec<(String, PathBuf)> = w
        .index
        .regions
        .iter()
        .filter(|g| !g.is_backdrop() && (g.server_streams() || g.kind == "dungeon"))
        .filter_map(|g| Some((g.key.clone(), g.detail.clone()?)))
        .filter(|(k, _)| only.as_ref().is_none_or(|o| k.contains(o.as_str())))
        .collect();
    let mut cands: Vec<Cand> = vec![];
    for (k, d) in &regions {
        cands.extend(no_simple_candidates(d, k, &mut sidecars));
    }
    eprintln!("floors: {} candidates in {} regions", cands.len(), regions.len());
    let check = mode.strip_prefix("check:").map(PathBuf::from);
    // Spots by candidate (check: from the survey).
    let mut want: HashMap<usize, Vec<Vec3>> = HashMap::new();
    if let Some(sd) = &check {
        let text = std::fs::read_to_string(sd.join("spots.tsv")).expect("survey spots.tsv");
        for l in text.lines().skip(1) {
            let f: Vec<&str> = l.split('\t').collect();
            if let (Some(Ok(i)), Some(p)) = (f.first().map(|s| s.parse::<usize>()), f.get(1..4).map(|v| v.iter().filter_map(|x| x.parse::<f32>().ok()).collect::<Vec<_>>())) {
                if p.len() == 3 {
                    want.entry(i).or_default().push(Vec3::from_slice(&p));
                }
            }
        }
    }
    let mut ctsv = String::from("cand\tregion\tsource\tmesh\tlo_x\tlo_y\tlo_z\thi_x\thi_y\thi_z\n");
    let mut stsv = String::from(if check.is_some() { "cand\tx\ty\tz\tresult\tnew_floor\tdrop\n" } else { "cand\tx\ty\tz\n" });
    let mut per = String::from("cand\tregion\tsource\tmesh\tspots\tsame\tstep\tledge\tdrop\thole\tblocked\treached\tsize_x\tsize_y\tsize_z\n");
    let mut totals: HashMap<&'static str, usize> = HashMap::new();
    // Region by region: one collider index per group of candidates (the built-region LRU stays warm).
    let mut groups: Vec<(String, Vec<usize>)> = vec![];
    for (i, c) in cands.iter().enumerate() {
        match groups.last_mut() {
            Some((r, v)) if *r == c.region => v.push(i),
            _ => groups.push((c.region.clone(), vec![i])),
        }
    }
    let mut n = 0usize;
    for (region, members) in &groups {
        let members: Vec<usize> = members.iter().copied().filter(|i| check.is_none() || want.contains_key(i)).collect();
        for &i in &members {
            let c = &cands[i];
            ctsv.push_str(&format!("{i}\t{}\t{}\t{}\t{:.2}\t{:.2}\t{:.2}\t{:.2}\t{:.2}\t{:.2}\n", c.region, c.source, c.mesh, c.lo.x, c.lo.y, c.lo.z, c.hi.x, c.hi.y, c.hi.z));
        }
        if members.is_empty() {
            continue;
        }
        let (lo, hi) = members.iter().fold((Vec3::MAX, Vec3::MIN), |(lo, hi), &i| (lo.min(cands[i].lo), hi.max(cands[i].hi)));
        let keys = w.near_keys((lo + hi) * 0.5, (hi - lo).length() * 0.5 + 1.0, region);
        w.ensure(&keys);
        let ix = ColIndex::new(w, &keys, lo, hi);
        for &i in &members {
            let c = &cands[i];
            n += 1;
            match &check {
                None => {
                    // Columns over the footprint (at most ~64), every standable surface in the AABB's height.
                    let size = c.hi - c.lo;
                    let step = (size.x * size.z / 64.0).sqrt().max(0.5);
                    let (nx, nz) = ((size.x / step).floor() as i32, (size.z / step).floor() as i32);
                    for gx in 0..=nx {
                        for gz in 0..=nz {
                            let (x, z) = (c.lo.x + (gx as f32 + 0.5) * size.x / (nx + 1) as f32, c.lo.z + (gz as f32 + 0.5) * size.z / (nz + 1) as f32);
                            let colm = ix.column(x, z);
                            let mut top = c.hi.y + 0.3;
                            let bottom = c.lo.y - 0.3;
                            for _ in 0..12 {
                                if top <= bottom {
                                    break;
                                }
                                let Some(d) = first_down(&colm, Vec3::new(x, top, z), top - bottom) else { break };
                                if d < 1e-3 {
                                    top -= 0.1;
                                    continue;
                                }
                                let y = top - d;
                                if hits_at(&colm, Vec3::new(x, y, z)).is_empty() {
                                    stsv.push_str(&format!("{i}\t{x:.3}\t{y:.3}\t{z:.3}\n"));
                                    *totals.entry("spots").or_default() += 1;
                                }
                                top = y - 0.05;
                            }
                        }
                    }
                }
                Some(_) => {
                    let mut k = [0usize; 6];
                    let mut reached = 0usize;
                    for p in &want[&i] {
                        let colm = ix.column(p.x, p.z);
                        let (res, nf) = match first_down(&colm, *p + Vec3::Y * 0.3, 3.3) {
                            None => (5, f32::NAN),
                            Some(d) => {
                                let fy = p.y + 0.3 - d;
                                let drop = p.y - fy;
                                let r = if drop <= 0.05 { 0 } else if drop <= shared::movement::MAX_STEP_HEIGHT { 1 } else if drop <= 1.0 { 2 } else { 3 };
                                if r <= 1 && !hits_at(&colm, Vec3::new(p.x, fy, p.z)).is_empty() { (4, fy) } else { (r, fy) }
                            }
                        };
                        k[res] += 1;
                        const NAMES: [&str; 6] = ["same", "step", "ledge", "drop", "blocked", "hole"];
                        *totals.entry(NAMES[res]).or_default() += 1;
                        // A lost floor matters where a walker reaches it: a floor still there at the spot's level (within
                        // a step) beside it, 0.8 or 1.4 m away. The tops of mouldings, garlands and roof beams have
                        // nothing beside them to walk on from.
                        let step = shared::movement::MAX_STEP_HEIGHT;
                        let reach = matches!(res, 2 | 3 | 5)
                            && [0.8f32, 1.4].iter().any(|r| {
                                (0..8).any(|d| {
                                    let a = d as f32 * std::f32::consts::FRAC_PI_4;
                                    let q = *p + Vec3::new(a.cos(), 0.0, a.sin()) * *r;
                                    let colq = ix.column(q.x, q.z);
                                    first_down(&colq, q + Vec3::Y * step, 2.0 * step).map(|d| q.y + step - d).is_some_and(|fy| hits_at(&colq, q.with_y(fy)).is_empty())
                                })
                            });
                        if reach {
                            reached += 1;
                            *totals.entry("reached").or_default() += 1;
                        }
                        stsv.push_str(&format!("{i}\t{:.3}\t{:.3}\t{:.3}\t{}{}\t{nf:.3}\t{:.3}\n", p.x, p.y, p.z, NAMES[res], if reach { "*" } else { "" }, p.y - nf));
                    }
                    let s = c.hi - c.lo;
                    per.push_str(&format!("{i}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{reached}\t{:.2}\t{:.2}\t{:.2}\n", c.region, c.source, c.mesh, want[&i].len(), k[0], k[1], k[2], k[3], k[5], k[4], s.x, s.y, s.z));
                }
            }
            if n % 2000 == 0 {
                eprintln!("floors: {n}/{} ({:?})", cands.len(), totals);
            }
        }
    }
    let _ = std::fs::create_dir_all(out_dir);
    if check.is_some() {
        let _ = std::fs::write(out_dir.join("floor_check.tsv"), &stsv);
        let _ = std::fs::write(out_dir.join("floor_cands.tsv"), &per);
    } else {
        let _ = std::fs::write(out_dir.join("candidates.tsv"), &ctsv);
        let _ = std::fs::write(out_dir.join("spots.tsv"), &stsv);
    }
    let mut t: Vec<_> = totals.into_iter().collect();
    t.sort();
    println!("floors: {} candidates; {t:?}", cands.len());
}

/// rc179: `OPENHL_AUDIT_POINTS=<file>` (lines `name x y z`, feet): the floor under each point (searched from 1 m
/// above to 4 m below) and whether a body stands there (`points.tsv`); run on the old and the new world and diff.
fn points(w: &mut World, file: &str, out_dir: &Path) {
    let text = std::fs::read_to_string(file).expect("points file");
    let mut pts: Vec<(String, Vec3, String)> = vec![];
    for l in text.lines() {
        let f: Vec<&str> = l.split_whitespace().collect();
        let Some(p) = (f.len() >= 4).then(|| f[f.len() - 3..].iter().filter_map(|x| x.parse::<f32>().ok()).collect::<Vec<_>>()).filter(|p| p.len() == 3) else { continue };
        let p = Vec3::from_slice(&p);
        let own = w.index.cell_at(p).map(|i| w.index.regions[i].key.clone()).unwrap_or_default();
        pts.push((f[..f.len() - 3].join("_"), p, own));
    }
    // By region, 64 m cells: one collider index per group.
    let cell = |p: Vec3| ((p.x / 64.0).floor() as i32, (p.z / 64.0).floor() as i32);
    let mut order: Vec<usize> = (0..pts.len()).collect();
    order.sort_by(|&a, &b| (&pts[a].2, cell(pts[a].1)).cmp(&(&pts[b].2, cell(pts[b].1))));
    let mut rows: Vec<Option<String>> = vec![None; pts.len()];
    let (mut n, mut ok) = (0, 0);
    let mut i = 0;
    while i < order.len() {
        let key = (pts[order[i]].2.clone(), cell(pts[order[i]].1));
        let mut j = i;
        while j < order.len() && (pts[order[j]].2.clone(), cell(pts[order[j]].1)) == key {
            j += 1;
        }
        let group = &order[i..j];
        let (lo, hi) = group.iter().fold((Vec3::MAX, Vec3::MIN), |(lo, hi), &k| (lo.min(pts[k].1 - Vec3::new(0.0, 4.0, 0.0)), hi.max(pts[k].1 + Vec3::Y * 2.0)));
        let keys = w.near_keys((lo + hi) * 0.5, (hi - lo).length() * 0.5 + 3.0, &key.0);
        w.ensure(&keys);
        let ix = ColIndex::new(w, &keys, lo, hi);
        for &k in group {
            let (name, p, _) = &pts[k];
            let col = ix.column(p.x, p.z);
            let fy = first_down(&col, *p + Vec3::Y, 5.0).map(|d| p.y + 1.0 - d);
            let stands = fy.is_some_and(|y| hits_at(&col, p.with_y(y)).is_empty());
            n += 1;
            ok += stands as usize;
            rows[k] = Some(format!("{name}\t{:.2}\t{:.2}\t{:.2}\t{}\t{}\t{stands}\n", p.x, p.y, p.z, fy.map_or("none".into(), |y| format!("{y:.3}")), fy.map_or("".into(), |y| format!("{:.3}", y - p.y))));
        }
        i = j;
    }
    let mut tsv = String::from("name\tx\ty\tz\tfloor\tdy\tstands\n");
    rows.into_iter().flatten().for_each(|r| tsv.push_str(&r));
    let _ = std::fs::create_dir_all(out_dir);
    let _ = std::fs::write(out_dir.join("points.tsv"), &tsv);
    println!("points: {n}, {ok} stand");
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 3 {
        eprintln!("usage: passage_audit <world dir> <out dir>");
        std::process::exit(2);
    }
    let out_dir = PathBuf::from(&a[2]);
    let _ = std::fs::create_dir_all(&out_dir);
    let only = std::env::var("OPENHL_AUDIT_ONLY").ok();
    let index = WorldIndex::load(Path::new(&a[1])).unwrap_or_else(|e| panic!("{e}"));
    let mut w = World { index, cache: MeshCache::default(), built: HashMap::new(), clock: 0, keep: 40 };
    if let Ok(mode) = std::env::var("OPENHL_AUDIT_FLOORS") {
        return floors(&mut w, &mode, &out_dir);
    }
    if let Ok(file) = std::env::var("OPENHL_AUDIT_POINTS") {
        return points(&mut w, &file, &out_dir);
    }

    // `OPENHL_AUDIT_GRID="x,y,z,half,step"`: a top-down map of where a body stands (`.`), is
    // blocked (`#`) or has no floor within 1.5 m below (` `) around feet height y; a blocked cell
    // a hidden collider alone blocks is `H`. Rows run +z down the page, columns +x to the right.
    if let Ok(g) = std::env::var("OPENHL_AUDIT_GRID") {
        let v: Vec<f32> = g.split(',').filter_map(|x| x.trim().parse().ok()).collect();
        let (c, half, step) = (Vec3::new(v[0], v[1], v[2]), v[3], v[4]);
        let own = w.index.cell_at(c).map(|i| w.index.regions[i].key.clone()).unwrap_or_default();
        let keys = w.near_keys(c, half + 2.0, &own);
        w.ensure(&keys);
        let (cols, ids) = w.gather(&keys, c, half * 1.5 + 3.0);
        let near: Vec<(&(Collider, Transform), usize)> = cols.into_iter().zip(0..).collect();
        let mut seen: Vec<String> = vec![];
        let n = (half / step).round() as i32;
        println!("grid: {keys:?}");
        for iz in -n..=n {
            let mut row = String::new();
            for ix in -n..=n {
                let p = c + Vec3::new(ix as f32 * step, 0.0, iz as f32 * step);
                let Some(fy) = floor_at(&near, p + Vec3::Y * 1.0, 0.0, 2.5) else {
                    row.push(' ');
                    continue;
                };
                let h = hits_at(&near, p.with_y(fy));
                let hidden_only = !h.is_empty() && h.iter().all(|&k| w.origin(&ids[k]).hidden);
                row.push(if h.is_empty() { '.' } else if hidden_only { 'H' } else { '#' });
                for &k in &h {
                    let d = describe(&w, &ids[k]);
                    if !seen.contains(&d) {
                        seen.push(d);
                    }
                }
            }
            println!("grid {:+7.2} {row}", c.z + iz as f32 * step);
        }
        for s in seen {
            println!("grid: met {s}");
        }
        return;
    }

    // `OPENHL_AUDIT_ROUTE="x,y,z;x,y,z;..."` (feet points): walk the standing body along that
    // polyline in 5 cm steps and print what it meets, then stop (a logged player path, say).
    if let Ok(route) = std::env::var("OPENHL_AUDIT_ROUTE") {
        let pts: Vec<Vec3> = route
            .split(';')
            .filter_map(|p| p.split(',').map(|x| x.trim().parse::<f32>().ok()).collect::<Option<Vec<f32>>>())
            .filter(|v| v.len() == 3)
            .map(|v| Vec3::from_slice(&v))
            .collect();
        let mut blocked = 0;
        for seg in pts.windows(2) {
            let own = w.index.cell_at(seg[0]).map(|i| w.index.regions[i].key.clone()).unwrap_or_default();
            let keys = w.near_keys(seg[0], 6.0, &own);
            w.ensure(&keys);
            let (cols, ids) = w.gather(&keys, (seg[0] + seg[1]) * 0.5, seg[0].distance(seg[1]) + 4.0);
            let near: Vec<(&(Collider, Transform), usize)> = cols.into_iter().zip(0..).collect();
            let n = (seg[0].distance(seg[1]) / STEP).ceil().max(1.0) as usize;
            // `standing_capsule` floats the body 5 cm over a released body's rest height; `-0.05`
            // tests the controller's own height (a lintel the walking body just clears).
            let dy: f32 = std::env::var("OPENHL_AUDIT_FEET_DY").ok().and_then(|v| v.parse().ok()).unwrap_or(0.0);
            for k in 0..=n {
                let feet = seg[0].lerp(seg[1], k as f32 / n as f32) + Vec3::Y * dy;
                let h = hits_at(&near, feet);
                if !h.is_empty() {
                    blocked += 1;
                    println!("route: blocked at {feet:.2}: {}", h.iter().map(|&i| describe(&w, &ids[i])).collect::<Vec<_>>().join(" | "));
                }
            }
        }
        println!("route: {} points, {blocked} blocked samples", pts.len());
        return;
    }

    // ---- 1. openings
    let mut openings = vec![];
    for g in w.index.regions.iter().filter(|g| !g.is_backdrop()) {
        if let Some(dir) = &g.detail {
            openings.extend(openings_of(dir, &g.key));
        }
    }
    if let Some(s) = &only {
        openings.retain(|o| o.id.contains(s.as_str()));
    }
    openings.sort_by(|x, y| x.region.cmp(&y.region));
    let mut tsv = String::from("result\tkind\tid\tregion\tx\ty\tz\twidth\theight\tlocked\tlane\tblockers\n");
    let mut counts: HashMap<(&'static str, &'static str), usize> = HashMap::new();
    for (n, op) in openings.iter().enumerate() {
        let keys = w.near_keys(op.floor, 4.0, &op.region);
        w.ensure(&keys);
        let (res, lane, why) = match walk(&w, &keys, op, REACH) {
            Ok(l) => ("clear", format!("{l:+.1}"), String::new()),
            Err(b) => ("BLOCKED", String::new(), b.iter().map(|(s, d)| format!("s={s:+.2} {d}")).collect::<Vec<_>>().join(" | ")),
        };
        *counts.entry((op.kind, res)).or_default() += 1;
        tsv.push_str(&format!(
            "{res}\t{}\t{}\t{}\t{:.2}\t{:.2}\t{:.2}\t{:.2}\t{:.2}\t{}\t{lane}\t{why}\n",
            op.kind,
            op.id,
            op.region,
            op.floor.x,
            op.floor.y,
            op.floor.z,
            op.half_w * 2.0,
            op.height,
            op.locked
        ));
        if n % 50 == 0 {
            eprintln!("passage_audit: openings {n}/{}", openings.len());
        }
    }
    let _ = std::fs::write(out_dir.join("openings.tsv"), &tsv);
    let mut c: Vec<_> = counts.into_iter().collect();
    c.sort();
    println!("passage_audit: {} openings", openings.len());
    for ((k, r), n) in c {
        println!("  {k:18} {r:8} {n}");
    }

    // ---- 2. plugs
    let regions: Vec<String> = w
        .index
        .regions
        .iter()
        .filter(|g| !g.is_backdrop() && g.detail.as_ref().is_some_and(|d| has_plug_records(d)))
        .map(|g| g.key.clone())
        .collect();
    eprintln!("passage_audit: {} regions hold plug candidates", regions.len());
    let mut ptsv = String::from("result\tregion\tsource\tclass_or_mesh\thidden\tblocker\tx\ty\tz\tdepth\tfloor_a\tfloor_b\n");
    let (mut cands, mut plugs) = (0usize, 0usize);
    for (ri, key) in regions.iter().enumerate() {
        w.ensure(std::slice::from_ref(key));
        let cs = plug_candidates(&w, key);
        for p in cs {
            let o = w.origin(&(p.key.clone(), p.i)).clone();
            if only.as_ref().is_some_and(|s| !o.source.contains(s.as_str())) {
                continue;
            }
            cands += 1;
            let keys = w.near_keys(p.centre, 3.0, key);
            w.ensure(&keys);
            let (cols, ids) = w.gather(&keys, p.centre, p.depth + 4.0);
            let all: Vec<(&(Collider, Transform), usize)> = cols.into_iter().zip(0..).collect();
            let me = ids.iter().position(|x| x.0 == p.key && x.1 == p.i);
            let without: Vec<(&(Collider, Transform), usize)> = all.iter().copied().filter(|(_, k)| Some(*k) != me).collect();
            let half = (p.centre.y - w.built[&p.key].0.aabbs[p.i].0.y).max(0.0);
            let side = p.depth * 0.5 + shared::movement::CAPSULE_RADIUS + 0.25;
            // Floors searched down from the plug's mid-height (a lintel above it is no floor).
            let fa = floor_at(&without, p.centre - p.n * side, 0.0, half + 1.5);
            let fb = floor_at(&without, p.centre + p.n * side, 0.0, half + 1.5);
            let fm = floor_at(&without, p.centre, 0.0, half + 1.5);
            let res = match (fa, fb, fm) {
                (Some(ya), Some(yb), Some(ym)) if (ya - yb).abs() < 0.6 && (ym - ya.max(yb)).abs() < 0.6 => {
                    let a_ok = hits_at(&without, (p.centre - p.n * side).with_y(ya)).is_empty();
                    let b_ok = hits_at(&without, (p.centre + p.n * side).with_y(yb)).is_empty();
                    let m_free = hits_at(&without, p.centre.with_y(ym)).is_empty();
                    let m_with = !hits_at(&all, p.centre.with_y(ym)).is_empty();
                    if a_ok && b_ok && m_free && m_with { "PLUG" } else { "no" }
                }
                _ => "no",
            };
            if res == "PLUG" {
                plugs += 1;
                ptsv.push_str(&format!(
                    "{res}\t{}\t{}\t{}\t{}\t{}\t{:.2}\t{:.2}\t{:.2}\t{:.2}\t{:.2}\t{:.2}\n",
                    p.key,
                    o.source,
                    o.mesh_path,
                    o.hidden,
                    o.blocker,
                    p.centre.x,
                    p.centre.y,
                    p.centre.z,
                    p.depth,
                    fa.unwrap_or(f32::NAN),
                    fb.unwrap_or(f32::NAN)
                ));
            }
        }
        if ri % 50 == 0 {
            eprintln!("passage_audit: plugs region {ri}/{} ({cands} candidates, {plugs} plugs)", regions.len());
        }
    }
    let _ = std::fs::write(out_dir.join("plugs.tsv"), &ptsv);
    println!("passage_audit: {cands} plug candidates (hidden / gameplay-shape slabs), {plugs} close a walkable gap alone");
}
