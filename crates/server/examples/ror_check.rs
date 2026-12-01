//! Dev-only (Room of Requirement pass, 2026-10-16): a headless check of the Room of Requirement's
//! way in and way out, on the collision the server builds (`mouth_census`-style).
//!
//! ```text
//! cargo run --release -p server --example ror_check -- <scratch cache root>
//! ```
//! - **Castle side**: every `DungeonEntrances` row opening `Sanctuary` (the 7th-floor wall): floor
//!   under it, and the floor spots a player can stand on within reach of it
//!   (`client::dungeons::data::REACH_M`, feet distance). Leaving puts a player back on the spot
//!   they entered from (`server::dungeons::leave_spot`), so these spots are also the way back.
//! - **Room side**: the arrival (`server::dungeons::arrival_for`: the origin when it has floor all
//!   round, else HL's PlayerStart), HL's exit (`hlassets::worldindex::level_change_exit`:
//!   `BP_LevelChange_Hogwarts` at the room's door), the floor under the exit, a standing spot in
//!   reach of it, and a straight walk from the arrival to that spot (floor all the way at step
//!   height, no wall at chest height). The old exit (nearest `door` object) is shown for comparison.
//!
//! - **Vivarium** (`OPENHL_ROR_BIOME=<BOG|COAST|FRST|GLND>` set): that biome loads into the room's
//!   world; every PlayerStart beyond 500 m (the biome's) must have floor under it, ring >= 6/8.
//!
//! Read-only on the player's cache (the Overland tiers it already holds are read in place; the
//! room is exported into `<scratch cache root>`, never the real cache). Prints one line per check
//! and `RESULT PASS` / `RESULT FAIL`.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use avian3d::prelude::*;
use bevy::prelude::*;
use hlassets::export::world::RtWorld;
use shared::worldcol::{MeshCache, TierSource, WorldIndex, aabb_dist, build_tier_colliders_from, colliders, is_season_variant, season_region_active};

const WALKABLE_Y: f32 = shared::movement::WALKABLE_NORMAL_Y;
/// `client::dungeons::data::REACH_M`.
const REACH_M: f32 = 3.5;
const KEY: &str = "Sanctuary";

struct Scratch(Arc<RtWorld>);

impl TierSource for Scratch {
    fn ensure_tier(&self, dir: &Path) -> Result<(), String> {
        let Some((region, tier)) = self.0.tier_of_dir(dir) else { return Ok(()) };
        self.0.ensure_tier(&region, &tier).map(|_| ()).map_err(|e| format!("{region}/{tier}: {e:#}"))
    }
    fn ensure_mesh(&self, path: &Path) -> Result<(), String> {
        let Some(stem) = path.file_stem().map(|s| s.to_string_lossy().into_owned()) else { return Ok(()) };
        let key = match stem.rfind("_LOD") {
            Some(i) if i + 4 < stem.len() && stem[i + 4..].chars().all(|c| c.is_ascii_digit()) => stem[..i].to_owned(),
            _ => stem,
        };
        self.0.ensure_mesh(&key).map_err(|e| format!("{key}: {e:#}"))
    }
}

#[derive(Default)]
struct Cols {
    solid: Vec<(Collider, Transform)>,
}

impl Cols {
    /// `server::dungeons::floor_under` (private there; same maths).
    fn floor_under(&self, p: Vec3, up: f32, down: f32) -> Option<Vec3> {
        let from = p + Vec3::Y * up;
        self.solid
            .iter()
            .filter_map(|(c, tf)| c.cast_ray(tf.translation, tf.rotation, from, Vec3::NEG_Y, up + down, true))
            .filter(|(d, n)| *d > 1e-4 && n.y.abs() >= WALKABLE_Y)
            .map(|(d, _)| d)
            .min_by(f32::total_cmp)
            .map(|d| from - Vec3::Y * d)
    }

    /// `server::dungeons::floor_ring`: of 8 points 1 m out, how many have a floor within +0.6 / -1.2 m.
    fn ring(&self, at: Vec3) -> usize {
        (0..8)
            .filter(|k| {
                let t = *k as f32 / 8.0 * std::f32::consts::TAU;
                self.floor_under(at + Vec3::new(t.cos(), 0.0, t.sin()), 0.6, 1.2).is_some()
            })
            .count()
    }

    /// A solid surface crosses the segment (chest height walls).
    fn wall(&self, a: Vec3, b: Vec3) -> Option<f32> {
        let d = b - a;
        let len = d.length();
        let dir = Dir3::new(d).ok()?;
        self.solid.iter().filter_map(|(c, t)| c.cast_ray(t.translation, t.rotation, a, *dir, len, true)).map(|(t, _)| t).min_by(f32::total_cmp)
    }

    /// Standing spots (feet, floor ring >= 6) within `REACH_M` of `target`, on a 0.5 m grid.
    fn reach_spots(&self, target: Vec3, around_y: f32) -> Vec<Vec3> {
        let mut out = vec![];
        for i in -8..=8 {
            for j in -8..=8 {
                let p = Vec3::new(target.x + i as f32 * 0.5, around_y, target.z + j as f32 * 0.5);
                if let Some(f) = self.floor_under(p, 1.0, 3.0)
                    && f.distance(target) <= REACH_M
                    && self.ring(f) >= 6
                    && self.wall(f + Vec3::Y * 1.0, target + Vec3::Y * 0.2).is_none_or(|d| d >= (target + Vec3::Y * 0.2).distance(f + Vec3::Y * 1.0) - 0.6)
                {
                    out.push(f);
                }
            }
        }
        out.sort_by(|a, b| a.distance(target).total_cmp(&b.distance(target)));
        out
    }
}

fn ue_to_bevy(p: [f64; 3], o: [f32; 3]) -> Vec3 {
    Vec3::new((p[0] as f32 - o[0]) * 0.01, (p[2] as f32 - o[2]) * 0.01, (p[1] as f32 - o[1]) * 0.01)
}

fn v3(v: Vec3) -> String {
    format!("({:.2}, {:.2}, {:.2})", v.x, v.y, v.z)
}

/// Every Overland region the server would collide around `p` (`WorldCollision::near`).
fn overland_cols(index: &WorldIndex, scratch: &Arc<RtWorld>, p: Vec3, r: f32) -> (Cols, Vec<String>) {
    let mut out = Cols::default();
    let mut keys = vec![];
    let mut cache = MeshCache::default();
    for reg in index.regions.iter().filter(|reg| {
        reg.detail.is_some()
            && colliders::server_collides(&reg.kind, true)
            && !is_season_variant(&reg.kind)
            && season_region_active(&reg.kind, &reg.key)
            && !reg.is_scheduled_food()
            && !reg.is_backdrop()
            && reg.bounds.is_some_and(|b| aabb_dist(p, b) <= r)
    }) {
        let own = reg.detail.clone().unwrap();
        let dir = if own.join("level.json").is_file() { own } else { scratch.tier_dir(&reg.key, "detail") };
        let src = Scratch(scratch.clone());
        let src: Option<&dyn TierSource> = if dir.starts_with(&scratch.root) { Some(&src) } else { None };
        match build_tier_colliders_from(&dir, &mut cache, src) {
            Ok((v, st)) => {
                let fb = st.first_blocker(v.len());
                out.solid.extend(v.into_iter().take(fb));
                keys.push(reg.key.clone());
            }
            Err(e) => eprintln!("ror_check: {}: {e}", reg.key),
        }
    }
    (out, keys)
}

/// `server::dungeons::player_starts` (private there; same file format).
fn player_starts(level_json: &Path) -> Vec<Vec3> {
    let Some(v) = std::fs::read(level_json).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()) else { return vec![] };
    v.get("player_starts")
        .and_then(|a| a.as_array())
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let a = p.as_array()?;
            let f = |i: usize| a.get(i)?.as_f64().map(|x| x as f32);
            Some(Vec3::new(f(0)?, f(1)?, f(2)?))
        })
        .collect()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let Some(scratch_root) = args.get(1).map(PathBuf::from) else {
        eprintln!("usage: ror_check <scratch cache root>");
        std::process::exit(2);
    };
    let install = hlassets::locate::find_install().expect("HL install");
    let real = hlassets::locate::cache_dir(&install.build_id).expect("cache dir");
    assert!(!scratch_root.starts_with(&real) && !real.starts_with(&scratch_root), "the scratch cache must not be (inside) the player's cache");
    if std::env::var_os("OPENHL_RT_DIR").is_some() {
        panic!("unset OPENHL_RT_DIR: the scratch root decides where exports go");
    }
    let t0 = std::time::Instant::now();
    let provider = Arc::new(hlassets::provider::Provider::for_install(&install).expect("provider"));
    let scratch = Arc::new(RtWorld::open(provider.clone(), &install.build_id, &scratch_root).expect("scratch world"));
    let world_dir = std::fs::read_dir(&real)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|e| e.path().join("world"))
        .filter(|d| d.join("world.json").is_file())
        .max_by_key(|d| std::fs::metadata(d.join("world.json")).and_then(|m| m.modified()).ok())
        .unwrap_or_else(|| scratch.root.clone());
    println!("ror_check: player world {} (read-only), scratch {}", world_dir.display(), scratch.root.display());
    let index = WorldIndex::load(&world_dir).expect("world index");
    let origin = index.origin_ue_cm;
    let db = rusqlite::Connection::open_with_flags(real.join("PhoenixGameData.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).expect("game db");
    let rows = hlassets::gamedb::dungeon_entrance_rows(&db).expect("DungeonEntrances");
    let ents: Vec<_> = hlassets::worldindex::dungeon_entrances_typed(rows).into_iter().filter(|e| e.world_key == KEY).collect();
    let mut fails: Vec<String> = vec![];

    // --- Castle side -------------------------------------------------------------------------
    println!("== castle side: {} DungeonEntrances row(s) open {KEY} ==", ents.len());
    if ents.is_empty() {
        fails.push("no DungeonEntrances row opens the Room of Requirement".into());
    }
    let mut by_spot: HashMap<[i32; 3], Vec<String>> = HashMap::new();
    for e in &ents {
        let p = ue_to_bevy(e.pos, origin);
        by_spot.entry([(p.x * 10.0) as i32, (p.y * 10.0) as i32, (p.z * 10.0) as i32]).or_default().push(format!("{}{}", e.dungeon_name, if e.is_exit { " (exit)" } else { "" }));
    }
    for (spot, names) in &by_spot {
        let p = Vec3::new(spot[0] as f32, spot[1] as f32, spot[2] as f32) / 10.0;
        let (cols, keys) = overland_cols(&index, &scratch, p, 40.0);
        let under = cols.floor_under(p, 0.5, 4.0);
        let spots = cols.reach_spots(p, under.map_or(p.y, |u| u.y));
        let line = format!(
            "door {} [{}]: floor under {:?}, {} standing spot(s) in reach (nearest {}), {} region(s) collide here ({})",
            v3(p),
            names.join(", "),
            under.map(v3),
            spots.len(),
            spots.first().map_or("-".into(), |s| format!("{} at {:.2} m", v3(*s), s.distance(p))),
            keys.len(),
            keys.iter().filter(|k| k.contains("astronomy") || k.contains("dada")).cloned().collect::<Vec<_>>().join(" ")
        );
        if spots.is_empty() {
            fails.push(line.clone());
        }
        println!("{line}");
        println!("  way back: leaving puts the player on the spot they entered from (one of the above), else on the row itself");
    }

    // --- Room side ---------------------------------------------------------------------------
    println!("== room side: {KEY} ==");
    let t1 = std::time::Instant::now();
    let built = (|| -> Result<(Cols, PathBuf), String> {
        let rt = RtWorld::open_separate_world(provider.clone(), &install.build_id, &scratch_root, KEY).map_err(|e| format!("{e:#}"))?;
        rt.ensure_tier("dungeon", "detail").map_err(|e| format!("{e:#}"))?;
        let dir = rt.tier_dir("dungeon", "detail");
        let (v, st) = shared::worldcol::build_tier_colliders(&dir, &mut MeshCache::default())?;
        let fb = st.first_blocker(v.len());
        let mut c = Cols::default();
        c.solid.extend(v.into_iter().take(fb));
        Ok((c, dir))
    })();
    match built {
        Err(e) => fails.push(format!("room: BUILD FAILED ({e})")),
        Ok((cols, dir)) => {
            println!("room: {} solid collider(s), built in {:.0} s ({})", cols.solid.len(), t1.elapsed().as_secs_f32(), dir.display());
            // As `server::dungeons::arrival_for`.
            let origin_floor = cols.floor_under(Vec3::ZERO, 2.0, 10.0);
            let origin_ring = origin_floor.map(|o| cols.ring(o));
            let starts = player_starts(&dir.join("level.json"));
            let arrival = if origin_ring.is_some_and(|r| r >= 6) {
                origin_floor
            } else {
                starts.iter().filter_map(|&p| cols.floor_under(p, 0.5, 0.5)).find(|&a| cols.ring(a) >= origin_ring.unwrap_or(0).max(1)).or(origin_floor)
            };
            let arrival_ring = arrival.map_or(0, |a| cols.ring(a));
            let line = format!("arrival {:?} (origin floor ring {origin_ring:?}/8, HL PlayerStarts {}), floor ring {arrival_ring}/8", arrival.map(v3), starts.len());
            if arrival.is_none() || arrival_ring < 6 {
                fails.push(line.clone());
            }
            println!("{line}");
            // Stream W (2026-10-21): with `OPENHL_ROR_BIOME=<BOG|COAST|FRST|GLND>` the world also holds
            // that Vivarium (its own PlayerStarts, 2.5-3.5 km from the hub): each must stand on floor.
            if let Ok(b) = std::env::var("OPENHL_ROR_BIOME") {
                let far: Vec<Vec3> = starts.iter().copied().filter(|p| p.length() > 500.0).collect();
                if far.is_empty() {
                    fails.push(format!("vivarium {b}: no PlayerStart beyond 500 m (biome not loaded?)"));
                }
                for p in far {
                    let under = cols.floor_under(p, 1.0, 5.0);
                    let ring = under.map_or(0, |u| cols.ring(u));
                    let line = format!("vivarium {b}: PlayerStart {} floor under {:?}, floor ring {ring}/8", v3(p), under.map(v3));
                    if under.is_none() || ring < 6 {
                        fails.push(line.clone());
                    }
                    println!("{line}");
                }
            }
            let old = hlassets::export::objects::nearest_door(&dir.join("objects.json"));
            println!("old exit (nearest door object): {:?}", old.map(|d| v3(Vec3::from(d))));
            match hlassets::worldindex::level_change_exit(&provider, KEY) {
                None => fails.push("HL exit: no BP_LevelChange actor found in the root map".into()),
                Some((x, name)) => {
                    let x = Vec3::from(x);
                    let under = cols.floor_under(x, 1.0, 4.0);
                    let spots = cols.reach_spots(x, under.map_or(x.y, |u| u.y));
                    let line = format!(
                        "HL exit {name} at {}: floor under {:?} ({:.2} m below), {} standing spot(s) in reach (nearest {})",
                        v3(x),
                        under.map(v3),
                        under.map_or(f32::NAN, |u| x.y - u.y),
                        spots.len(),
                        spots.first().map_or("-".into(), |s| format!("{} at {:.2} m", v3(*s), s.distance(x)))
                    );
                    if spots.is_empty() {
                        fails.push(line.clone());
                    }
                    println!("{line}");
                    if let (Some(a), Some(s)) = (arrival, spots.first()) {
                        let (steps, mut gaps, mut y) = (((*s - a).length() / 0.25).ceil() as usize, 0, a.y);
                        for k in 1..=steps {
                            let q = a.lerp(*s, k as f32 / steps as f32);
                            match cols.floor_under(Vec3::new(q.x, y, q.z), 0.6, 1.2) {
                                Some(f) => y = f.y,
                                None => gaps += 1,
                            }
                        }
                        let wall = cols.wall(a + Vec3::Y * 1.2, *s + Vec3::Y * 1.2);
                        let line = format!("walk arrival -> exit: {:.1} m, {gaps} gap(s) in {steps} step(s), wall at chest height: {}", a.distance(*s), wall.map_or("none".into(), |d| format!("at {d:.1} m")));
                        if gaps > 0 || wall.is_some() {
                            println!("  note: not a straight line of floor (the room's furniture may sit between; the server only needs the exit in reach)");
                        }
                        println!("{line}");
                    }
                }
            }
        }
    }
    println!("== {} ({:.0} s) ==", if fails.is_empty() { "RESULT PASS" } else { "RESULT FAIL" }, t0.elapsed().as_secs_f32());
    for f in &fails {
        println!("  FAIL {f}");
    }
}
