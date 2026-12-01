//! Dev-only (collision dungeon-1, 2026-10-15): a headless census of every dungeon mouth — is
//! there a continuous walkable surface across it on the collision the server builds?
//!
//! ```text
//! cargo run --release -p server --example mouth_census -- <scratch cache root> [--dungeons] [--scratch-index] [--limit N]
//! ```
//! Sites:
//! - **Vault mouths**: each `VaultLocations` row (113; HL instances a vault room there at run time)
//!   and its hallway's `LOCATOR_Vault_Connection`: the floor walked along the vault's forward axis
//!   from 6 m inside the hallway to 3 m past the locator. `VOID` = the floor stops past the
//!   locator; `SEALED` = it does, but a vault seal (`colliders::vault_seals`) closes it.
//! - **Hallway mouths**: each hallway's `LOCATOR_Overland_Connection` (the region boundary between
//!   the hallway region and the cave / tile outside): floor walked along the hallway's axis.
//! - **Entrance markers**: each `DungeonEntrances` row's Overland spot: floor under it and on a
//!   2 m ring around it.
//! - `--dungeons`: each separate world's arrival (local origin) and exit marker, on its own tier.
//!
//! Read-only on the player's cache: tiers it already holds are read in place; missing ones are
//! exported into `<scratch cache root>` (never the real cache). The server builds each region's
//! collision exactly so (`shared::worldcol::build_tier_colliders_from`, vault seals included;
//! `OPENHL_VAULT_SEALS=0` for the unsealed A/B). Output: one line per site, then a summary.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use avian3d::prelude::*;
use bevy::prelude::*;
use hlassets::export::world::RtWorld;
use shared::worldcol::{MeshCache, TierSource, WorldIndex, aabb_dist, build_tier_colliders_from, colliders, is_season_variant, season_region_active};

const WALKABLE_Y: f32 = shared::movement::WALKABLE_NORMAL_Y;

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
    blockers: Vec<(Collider, Transform)>,
}

impl Cols {
    /// Walkable floors in the column at (x, z) between `top` and `bottom`, highest first.
    fn floors(&self, x: f32, z: f32, top: f32, bottom: f32) -> Vec<f32> {
        let from = Vec3::new(x, top, z);
        let mut out: Vec<f32> = self
            .solid
            .iter()
            .filter_map(|(c, t)| c.cast_ray(t.translation, t.rotation, from, Vec3::NEG_Y, top - bottom, false))
            .filter(|(_, n)| n.y.abs() >= WALKABLE_Y)
            .map(|(d, _)| top - d)
            .collect();
        out.sort_by(|a, b| b.total_cmp(a));
        out
    }

    /// The floor a walker at height `y_ref` stands on at (x, z): the highest within a step above
    /// and a 1.2 m drop below.
    fn step_floor(&self, x: f32, z: f32, y_ref: f32) -> Option<f32> {
        self.floors(x, z, y_ref + 0.6, y_ref - 1.2).into_iter().next()
    }

    /// A blocker crosses the segment.
    fn blocked(&self, a: Vec3, b: Vec3) -> bool {
        let d = b - a;
        let len = d.length();
        let Ok(dir) = Dir3::new(d) else { return false };
        self.blockers.iter().any(|(c, t)| c.cast_ray(t.translation, t.rotation, a, *dir, len, true).is_some())
    }
}

/// The census's view of the world: the player's world index + cache, scratch exports for the rest.
struct World {
    index: WorldIndex,
    scratch: Arc<RtWorld>,
    cache: MeshCache,
    built: HashMap<usize, Arc<(Vec<(Collider, Transform)>, usize, String)>>,
    exported: usize,
}

impl World {
    /// Every region the server would collide around `p` (`WorldCollision::near`, 40 m).
    fn cols_near(&mut self, p: Vec3, r: f32) -> (Cols, Vec<String>) {
        let ids: Vec<usize> = self
            .index
            .regions
            .iter()
            .enumerate()
            .filter(|(_, reg)| {
                reg.detail.is_some()
                    && colliders::server_collides(&reg.kind, true)
                    && !is_season_variant(&reg.kind)
                    && season_region_active(&reg.kind, &reg.key)
                    && !reg.is_scheduled_food()
                    && !reg.is_backdrop()
                    && reg.bounds.is_some_and(|b| aabb_dist(p, b) <= r)
            })
            .map(|(i, _)| i)
            .collect();
        let mut out = Cols::default();
        let mut keys = vec![];
        for i in ids {
            let built = match self.built.get(&i) {
                Some(b) => b.clone(),
                None => {
                    let reg = &self.index.regions[i];
                    let own = reg.detail.clone().unwrap();
                    let (dir, src): (PathBuf, Option<&dyn TierSource>) = if own.join("level.json").is_file() {
                        (own, None)
                    } else {
                        self.exported += 1;
                        (self.scratch.tier_dir(&reg.key, "detail"), None)
                    };
                    let scratch = Scratch(self.scratch.clone());
                    let src = src.or(if dir.starts_with(&self.scratch.root) { Some(&scratch as &dyn TierSource) } else { None });
                    let b = match build_tier_colliders_from(&dir, &mut self.cache, src) {
                        Ok((v, st)) => {
                            let fb = st.first_blocker(v.len());
                            (v, fb, st.warnings.first().cloned().unwrap_or_default())
                        }
                        Err(e) => (vec![], 0, e),
                    };
                    let b = Arc::new(b);
                    self.built.insert(i, b.clone());
                    b
                }
            };
            keys.push(self.index.regions[i].key.clone());
            for (k, c) in built.0.iter().enumerate() {
                if k >= built.1 { out.blockers.push(c.clone()) } else { out.solid.push(c.clone()) }
            }
        }
        (out, keys)
    }
}

fn ue_to_bevy(p: [f64; 3], o: [f32; 3]) -> Vec3 {
    Vec3::new((p[0] as f32 - o[0]) * 0.01, (p[2] as f32 - o[2]) * 0.01, (p[1] as f32 - o[1]) * 0.01)
}

/// UE yaw (deg) → Bevy horizontal forward (UE +X forward, (x, y) → Bevy (x, z)).
fn ue_forward(z_rot: f64) -> Vec3 {
    let r = (z_rot as f32).to_radians();
    Vec3::new(r.cos(), 0.0, r.sin())
}

/// Walks the floor from `p - f * back` to `p + f * ahead` in 0.25 m steps from height `p.y`:
/// (floor before the mouth: samples with floor / samples, the first gap past it (m from `p`)).
fn walk(cols: &Cols, p: Vec3, f: Vec3, back: f32, ahead: f32) -> (usize, usize, Option<f32>, Option<f32>) {
    // Start on the floor inside: the floor at the far inside end nearest the mouth's height.
    let start = p - f * back;
    let mut y = match cols.floors(start.x, start.z, p.y + 3.0, p.y - 4.0).into_iter().min_by(|a, b| (a - p.y).abs().total_cmp(&(b - p.y).abs())) {
        Some(y) => y,
        None => p.y,
    };
    let (mut inside, mut n_inside, mut gap_before, mut gap_after) = (0, 0, None, None);
    let steps = ((back + ahead) / 0.25).round() as i32;
    for k in 0..=steps {
        let s = -back + k as f32 * 0.25;
        let q = p + f * s;
        match cols.step_floor(q.x, q.z, y) {
            Some(fy) => {
                y = fy;
                if s < 0.0 {
                    inside += 1;
                }
            }
            None => {
                if s < 0.0 {
                    gap_before.get_or_insert(s);
                } else {
                    gap_after.get_or_insert(s);
                }
            }
        }
        if s < 0.0 {
            n_inside += 1;
        }
    }
    (inside, n_inside, gap_before, gap_after)
}

/// Locators (`LOCATOR_*_Connection`) in a tier's level.json: (actor, position, rotation).
fn locators(dir: &Path) -> Vec<(String, Vec3, Quat)> {
    let Ok(t) = std::fs::read_to_string(dir.join("level.json")) else { return vec![] };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&t) else { return vec![] };
    let mut out = vec![];
    for i in v.get("instances").and_then(|x| x.as_array()).into_iter().flatten() {
        let src = i.get("source").and_then(|s| s.as_str()).unwrap_or("");
        if !src.contains("LOCATOR_") {
            continue;
        }
        for tf in i.get("transforms").and_then(|x| x.as_array()).into_iter().flatten() {
            let f: Vec<f32> = tf.as_array().into_iter().flatten().filter_map(|x| x.as_f64()).map(|x| x as f32).collect();
            if let Some(t) = shared::worldcol::parse_tf(&f) {
                out.push((src.rsplit(':').next().unwrap_or(src).split('.').next().unwrap_or("").to_owned(), t.translation, t.rotation));
            }
        }
    }
    out
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let Some(scratch_root) = args.get(1).map(PathBuf::from) else {
        eprintln!("usage: mouth_census <scratch cache root> [--dungeons] [--limit N]");
        std::process::exit(2);
    };
    let dungeons = args.iter().any(|a| a == "--dungeons");
    let limit = args.iter().position(|a| a == "--limit").and_then(|i| args.get(i + 1)).and_then(|s| s.parse::<usize>().ok()).unwrap_or(usize::MAX);
    let install = hlassets::locate::find_install().expect("HL install");
    let real = hlassets::locate::cache_dir(&install.build_id).expect("cache dir");
    assert!(!scratch_root.starts_with(&real) && !real.starts_with(&scratch_root), "the scratch cache must not be (inside) the player's cache");
    if std::env::var_os("OPENHL_RT_DIR").is_some() {
        panic!("unset OPENHL_RT_DIR: the scratch root decides where exports go");
    }
    let provider = Arc::new(hlassets::provider::Provider::for_install(&install).expect("provider"));
    let t0 = std::time::Instant::now();
    let scratch = Arc::new(RtWorld::open(provider.clone(), &install.build_id, &scratch_root).expect("scratch world"));
    // The player's newest world.json, found by listing only (`rt_dir` would stamp / purge there).
    let world_dir = std::fs::read_dir(&real)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|e| e.path().join("world"))
        .filter(|d| d.join("world.json").is_file())
        .max_by_key(|d| std::fs::metadata(d.join("world.json")).and_then(|m| m.modified()).ok())
        .unwrap_or_else(|| scratch.root.clone());
    // `--scratch-index`: this build's own world index instead (the exporter's instanced vault rooms,
    // `vault_*` regions, are in it once their exporter change lands; the player's cache predates it).
    let world_dir = if args.iter().any(|a| a == "--scratch-index") { scratch.root.clone() } else { world_dir };
    eprintln!("census: player world {} (read-only), scratch {} ({:.0} s to open)", world_dir.display(), scratch.root.display(), t0.elapsed().as_secs_f32());
    let index = WorldIndex::load(&world_dir).expect("world index");
    let origin = index.origin_ue_cm;
    let mut w = World { index, scratch: scratch.clone(), cache: MeshCache::default(), built: HashMap::new(), exported: 0 };
    let db = rusqlite::Connection::open_with_flags(real.join("PhoenixGameData.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).expect("game db");
    let mut tally: HashMap<&'static str, usize> = HashMap::new();
    let mut fails: Vec<String> = vec![];

    // --- Vault mouths -----------------------------------------------------------------------
    let vaults: Vec<(String, Vec3, f64)> = {
        let mut st = db.prepare("SELECT Name, XPos, YPos, ZPos, ZRot FROM VaultLocations").expect("VaultLocations");
        st.query_map([], |r| Ok((r.get::<_, String>(0)?, [r.get::<_, f64>(1)?, r.get::<_, f64>(2)?, r.get::<_, f64>(3)?], r.get::<_, f64>(4)?)))
            .expect("rows")
            .filter_map(Result::ok)
            .map(|(n, p, z)| (n, ue_to_bevy(p, origin), z))
            .collect()
    };
    let sealing = colliders::vault_seals_enabled();
    println!("== vault hallways (from {} vault rows; seals {}) ==", vaults.len(), if sealing { "on" } else { "OFF" });
    let mut halls_done: HashSet<String> = HashSet::new();
    for (name, p, zrot) in vaults.iter().take(limit) {
        let (_, keys) = w.cols_near(*p, 40.0);
        // Every hallway end in the tiers around, by hallway tier.
        let mut ends: Vec<(String, String, Vec3)> = vec![];
        for k in &keys {
            let Some(reg) = w.index.regions.iter().find(|r| &r.key == k) else { continue };
            let own = reg.detail.clone().unwrap();
            let dir = if own.join("level.json").is_file() { own } else { w.scratch.tier_dir(k, "detail") };
            for (a, t, _) in locators(&dir) {
                if a.starts_with(colliders::VAULT_LOCATOR) || a.starts_with(colliders::OVERLAND_LOCATOR) {
                    ends.push((k.clone(), a, t));
                }
            }
        }
        let mut here = ends.iter().filter(|e| e.2.distance(*p) <= 1.5).min_by(|a, b| a.2.distance(*p).total_cmp(&b.2.distance(*p))).cloned();
        // dungeon-render 2026-10-15: two rows (CO_BH RockShift, CO_BC CastleD Arch) carry a stale
        // XPos inside a sea cliff; their name (`..._X=486848 Y=-32771 Z=-96446`) holds the vault
        // actor's real spot, where the hallway is.
        let mut p = *p;
        if here.is_none()
            && let Some(q) = name_pos(name).map(|u| ue_to_bevy(u, origin))
            && q.distance(p) > 2.0
        {
            let (_, keys2) = w.cols_near(q, 40.0);
            for k in &keys2 {
                let Some(reg) = w.index.regions.iter().find(|r| &r.key == k) else { continue };
                let own = reg.detail.clone().unwrap();
                let dir = if own.join("level.json").is_file() { own } else { w.scratch.tier_dir(k, "detail") };
                for (a, t, _) in locators(&dir) {
                    if a.starts_with(colliders::VAULT_LOCATOR) || a.starts_with(colliders::OVERLAND_LOCATOR) {
                        ends.push((k.clone(), a, t));
                    }
                }
            }
            if let Some(e) = ends.iter().filter(|e| e.2.distance(q) <= 1.5).min_by(|a, b| a.2.distance(q).total_cmp(&b.2.distance(q))).cloned() {
                println!("vault {name}: row XPos is stale, its name's spot ({:.1}, {:.1}, {:.1}) has the hallway", q.x, q.y, q.z);
                here = Some(e);
                p = q;
            }
        }
        let p = &p;
        let Some((hall, kind, _)) = here else {
            // No hallway end at this row: the vault joins something else (underwater vaults, ruins).
            let (cols, _) = w.cols_near(*p, 40.0);
            let f = ue_forward(*zrot);
            let (ins, n, _, ga) = walk(&cols, *p, f, 6.0, 3.0);
            let deep = cols.floors(p.x + f.x * 1.5, p.z + f.z * 1.5, p.y + 1.0, p.y - 8.0).first().copied();
            let verdict = if ga.is_some_and(|g| g <= 2.0) && deep.is_none() { "VOID (no hallway: not sealed)" } else { "OK" };
            *tally.entry(if verdict == "OK" { "vault row without hallway: ok" } else { "vault row without hallway: VOID" }).or_default() += 1;
            let line = format!("vault {name} at ({:.1}, {:.1}, {:.1}): {verdict} (floor {ins}/{n} behind, gap ahead {ga:?}, floor within 8 m below {deep:?})", p.x, p.y, p.z);
            if verdict != "OK" {
                fails.push(line.clone());
            }
            println!("{line}");
            continue;
        };
        if !halls_done.insert(hall.clone()) {
            continue;
        }
        let row_end = if kind.starts_with(colliders::VAULT_LOCATOR) { "vault" } else { "overland" };
        let pick = |pre: &str| ends.iter().filter(|e| e.0 == hall && e.1.starts_with(pre)).map(|e| e.2).collect::<Vec<_>>();
        let (vs, os) = (pick(colliders::VAULT_LOCATOR), pick(colliders::OVERLAND_LOCATOR));
        for v in &vs {
            let o = os.iter().copied().min_by(|a, b| a.distance(*v).total_cmp(&b.distance(*v)));
            // The vault end: does the floor stop past it, and is it sealed?
            let (cols, _) = w.cols_near(*v, 40.0);
            let f = colliders::vault_forward(Quat::IDENTITY, *v, o);
            let (ins, n, _, ga) = walk(&cols, *v, f, 6.0, 3.0);
            let void = ga.is_some_and(|g| g <= 2.0);
            let sealed = cols.blocked(*v - f * 1.0 + Vec3::Y * 1.0, *v + f * 1.0 + Vec3::Y * 1.0);
            let verdict = match (ins * 2 >= n, void, sealed) {
                (false, ..) => "NO HALLWAY FLOOR",
                (true, true, true) => "VOID, SEALED",
                (true, true, false) => "VOID",
                (true, false, true) => "FLOOR GOES ON, SEALED",
                (true, false, false) => "FLOOR GOES ON",
            };
            *tally.entry(match verdict {
                "VOID, SEALED" => "vault end: void, sealed",
                "VOID" => "vault end: VOID (unsealed)",
                "FLOOR GOES ON, SEALED" => "vault end: floor goes on, sealed",
                "FLOOR GOES ON" => "vault end: floor goes on",
                _ => "vault end: no hallway floor",
            })
            .or_default() += 1;
            let line = format!("hallway {hall} (row {name} on its {row_end} end): vault end ({:.1}, {:.1}, {:.1}): {verdict} (hallway floor {ins}/{n}, first gap past it {ga:?})", v.x, v.y, v.z);
            if verdict != "VOID, SEALED" {
                fails.push(line.clone());
            }
            println!("{line}");
            // The overland end: the way in from the world outside (the region boundary between the
            // hallway region and the cave / tile there): floor on, never sealed.
            if let Some(o) = o {
                let (cols_o, _) = w.cols_near(o, 40.0);
                let out = colliders::vault_forward(Quat::IDENTITY, o, Some(*v));
                let (ins, n, gb, ga) = walk(&cols_o, o, out, 4.0, 4.0);
                let sealed = cols_o.blocked(o - out * 1.0 + Vec3::Y * 1.0, o + out * 1.0 + Vec3::Y * 1.0);
                // A gap outside with a floor within 8 m under it is a step / slope down, not a void.
                let drop = ga.map(|g| {
                    let q = o + out * (g + 0.25);
                    cols_o.floors(q.x, q.z, o.y + 1.0, o.y - 8.0).first().map(|y| o.y - y)
                });
                // dungeon-render 2026-10-15: `out` is the straight line from the vault end, diagonal on
                // an L-shaped hallway (it runs into the entrance's side rock). A player walks out along
                // the real corridor: any heading within ±75° of it with 4 m of continuous floor outside
                // counts as the way in.
                let fan = (ga.is_some() && gb.is_none()).then(|| {
                    (-5..=5).find_map(|k: i32| {
                        let h = Quat::from_rotation_y((k as f32 * 15.0).to_radians()) * out;
                        let (_, _, gb2, ga2) = walk(&cols_o, o, h, 0.5, 4.0);
                        (gb2.is_none() && ga2.is_none()).then_some(k * 15)
                    })
                }).flatten();
                let verdict = match (sealed, gb, ga, drop) {
                    (true, ..) => "SEALED (WRONG END)",
                    (false, Some(_), ..) => "GAP INSIDE",
                    (false, None, None, _) => "OK",
                    (false, None, Some(_), Some(Some(_))) => "OK (steps down outside)",
                    (false, None, Some(_), _) if fan.is_some() => "OK (corridor turns outside)",
                    (false, None, Some(_), _) => "VOID OUTSIDE",
                };
                *tally.entry(match verdict {
                    "OK" | "OK (steps down outside)" | "OK (corridor turns outside)" => "way in: ok",
                    "VOID OUTSIDE" => "way in: VOID outside",
                    "GAP INSIDE" => "way in: gap inside",
                    _ => "way in: SEALED",
                })
                .or_default() += 1;
                let mut line = format!("  way in ({:.1}, {:.1}, {:.1}): {verdict} (floor {ins}/{n} inside, gap inside {gb:?}, outside {ga:?}, drop there {drop:?}, open heading {fan:?})", o.x, o.y, o.z);
                if verdict == "VOID OUTSIDE" {
                    // What is out there: floors (relative heights) 2 m out along each heading.
                    let around: Vec<String> = (-6..=6)
                        .map(|k: i32| {
                            let h = Quat::from_rotation_y((k as f32 * 30.0).to_radians()) * out;
                            let q = o + h * 2.0;
                            let fl: Vec<String> = cols_o.floors(q.x, q.z, o.y + 10.0, o.y - 8.0).iter().map(|y| format!("{:+.1}", y - o.y)).collect();
                            format!("{}°:[{}]", k * 30, fl.join(","))
                        })
                        .collect();
                    line.push_str(&format!(" | floors 2 m out: {}", around.join(" ")));
                }
                if !verdict.starts_with("OK") {
                    fails.push(line.clone());
                }
                println!("{line}");
            }
        }
    }

    // --- Entrance markers ---------------------------------------------------------------------
    let rows = hlassets::gamedb::dungeon_entrance_rows(&db).expect("DungeonEntrances");
    let ents = hlassets::worldindex::dungeon_entrances_typed(rows);
    println!("== dungeon entrance / exit markers ({}) ==", ents.len());
    for e in ents.iter().take(limit) {
        let p = ue_to_bevy(e.pos, origin);
        let (cols, _) = w.cols_near(p, 40.0);
        let centre = cols.floors(p.x, p.z, p.y + 1.5, p.y - 3.0).into_iter().next();
        // Where the release's column search would land a body sent there (40 m up / 12 m down).
        let column = cols.floors(p.x, p.z, p.y + 40.0, p.y - 12.0).into_iter().min_by(|a, b| (a - p.y).abs().total_cmp(&(b - p.y).abs()));
        let ring = (0..16)
            .filter(|k| {
                let a = *k as f32 / 16.0 * std::f32::consts::TAU;
                let y = centre.unwrap_or(p.y);
                !cols.floors(p.x + 2.0 * a.cos(), p.z + 2.0 * a.sin(), y + 1.0, y - 1.5).is_empty()
            })
            .count();
        let verdict = match (centre, ring) {
            (None, _) => "NO FLOOR",
            (Some(_), r) if r >= 12 => "OK",
            _ => "PARTIAL",
        };
        *tally.entry(match verdict {
            "OK" => "marker ok",
            "PARTIAL" => "marker partial ring",
            _ => "marker NO FLOOR",
        })
        .or_default() += 1;
        let line = format!(
            "marker {} ({}{}) at ({:.1}, {:.1}, {:.1}): {verdict} (floor under {:?}, ring {ring}/16, nearest floor in the column {:?})",
            e.dungeon_name,
            e.world_key,
            if e.is_exit { ", exit" } else { "" },
            p.x,
            p.y,
            p.z,
            centre.map(|c| (c * 100.0).round() / 100.0),
            column.map(|c| (c * 100.0).round() / 100.0)
        );
        if verdict == "NO FLOOR" {
            fails.push(line.clone());
        }
        println!("{line}");
    }

    // --- Separate worlds ----------------------------------------------------------------------
    if dungeons {
        let keys: Vec<String> = {
            let mut s: Vec<String> = ents.iter().map(|e| e.world_key.clone()).collect::<HashSet<_>>().into_iter().collect();
            s.sort();
            s
        };
        println!("== separate worlds ({}) ==", keys.len());
        for key in keys.iter().take(limit) {
            let r = (|| -> Result<(Cols, PathBuf), String> {
                let rt = RtWorld::open_separate_world(provider.clone(), &install.build_id, &scratch_root, key).map_err(|e| format!("{e:#}"))?;
                rt.ensure_tier("dungeon", "detail").map_err(|e| format!("{e:#}"))?;
                let dir = rt.tier_dir("dungeon", "detail");
                let (v, st) = shared::worldcol::build_tier_colliders(&dir, &mut MeshCache::default())?;
                let fb = st.first_blocker(v.len());
                let mut c = Cols::default();
                for (k, x) in v.into_iter().enumerate() {
                    if k >= fb { c.blockers.push(x) } else { c.solid.push(x) }
                }
                Ok((c, dir))
            })();
            let line = match r {
                Err(e) => format!("world {key}: BUILD FAILED ({e})"),
                Ok((cols, dir)) => {
                    // The server's arrival (`dungeons::arrival_spot`): the origin when it has a
                    // floor, else beside the dungeon's own chests / objects.
                    let origin = cols.floors(0.0, 0.0, 2.0, -10.0).into_iter().next().map(|y| Vec3::new(0.0, y, 0.0));
                    // dungeon-render 2026-10-15: as the server now does, HL's PlayerStart(s) first.
                    let starts = player_starts(&dir.join("level.json"));
                    // As `server::dungeons::arrival_for`: the origin when floored, else HL's PlayerStart, else objects.
                    let ring8 = |a: Vec3| (0..8).filter(|k| { let t = *k as f32 / 8.0 * std::f32::consts::TAU; floor_under(&cols, a + Vec3::new(t.cos(), 0.0, t.sin()), 0.6, 1.2).is_some() }).count();
                    let origin_ring = origin.map(ring8);
                    let at_start = if origin_ring.is_some_and(|r| r >= 6) { None } else { starts.iter().filter_map(|&p| floor_under(&cols, p, 0.5, 0.5)).find(|&a| ring8(a) >= origin_ring.unwrap_or(0).max(1)) };
                    let arrival = at_start.or(origin).or_else(|| arrival_spot(&cols, &interior_points(&dir.join("objects.json"))));
                    let ps_ring = starts.first().and_then(|p| floor_under(&cols, *p, 0.5, 0.5)).map(|a| {
                        (0..8).filter(|k| { let t = *k as f32 / 8.0 * std::f32::consts::TAU; !cols.floors(a.x + t.cos(), a.z + t.sin(), a.y + 0.6, a.y - 1.2).is_empty() }).count()
                    });
                    let exit = colliders_exit(&cols);
                    let ring = arrival.map_or(0, |a| {
                        (0..8)
                            .filter(|k| {
                                let t = *k as f32 / 8.0 * std::f32::consts::TAU;
                                !cols.floors(a.x + t.cos(), a.z + t.sin(), a.y + 0.6, a.y - 1.2).is_empty()
                            })
                            .count()
                    });
                    let verdict = match (arrival, ring >= 6, exit) {
                        (None, ..) => "NO ARRIVAL FLOOR",
                        (Some(_), false, _) => "ARRIVAL ON A LEDGE",
                        (Some(_), true, true) => "OK",
                        (Some(_), true, false) => "OK (exit marker over no floor)",
                    };
                    *tally.entry(match verdict {
                        "OK" => "world ok",
                        "OK (exit marker over no floor)" => "world ok, exit marker spot has no floor",
                        _ => "world ARRIVAL issue",
                    })
                    .or_default() += 1;
                    format!("world {key}: {verdict} (arrival {}{arrival:?}, ring {ring}/8; HL PlayerStarts {}, first's floor ring {ps_ring:?}/8)", if at_start.is_some() { "at HL's PlayerStart " } else if origin.is_some() { "at the origin " } else { "beside objects " }, starts.len())
                }
            };
            if !line.contains(": OK") {
                fails.push(line.clone());
            }
            println!("{line}");
        }
    }

    let mut t: Vec<_> = tally.into_iter().collect();
    t.sort();
    println!("== summary ({:.0} s, {} tiers exported to scratch) ==", t0.elapsed().as_secs_f32(), w.exported);
    for (k, n) in t {
        println!("  {k}: {n}");
    }
    println!("== not ok ({}) ==", fails.len());
    for f in &fails {
        println!("  {f}");
    }
}

/// The exit marker (`client::dungeons::data::LOCAL_EXIT_MARKER`, 2.5 m in front of the origin) has
/// a floor under it.
fn colliders_exit(cols: &Cols) -> bool {
    let m = Vec3::new(0.0, 1.3, -2.5);
    !cols.floors(m.x, m.z, m.y + 1.0, m.y - 6.0).is_empty()
}

/// `server::dungeons::floor_under` (private there; same maths).
fn floor_under(cols: &Cols, p: Vec3, up: f32, down: f32) -> Option<Vec3> {
    let from = p + Vec3::Y * up;
    cols.solid
        .iter()
        .filter_map(|(c, tf)| c.cast_ray(tf.translation, tf.rotation, from, Vec3::NEG_Y, up + down, true))
        .filter(|(d, n)| *d > 1e-4 && n.y.abs() >= WALKABLE_Y)
        .map(|(d, _)| d)
        .min_by(f32::total_cmp)
        .map(|d| from - Vec3::Y * d)
}

/// `server::dungeons::arrival_spot` (private there; same rules).
fn arrival_spot(cols: &Cols, points: &[Vec3]) -> Option<Vec3> {
    points.iter().take(40).find_map(|&p| {
        let flat = Vec3::new(-p.x, 0.0, -p.z).normalize_or_zero();
        let on = floor_under(cols, p, 0.5, 0.5);
        let off = floor_under(cols, p + flat * 1.5, 0.5, 0.5).filter(|o| on.is_none_or(|on| (o.y - on.y).abs() <= 0.3));
        off.or(on)
    })
}

/// `server::dungeons::interior_points` (private there): chests first, then other objects, nearest
/// the origin first.
fn interior_points(objects_json: &Path) -> Vec<Vec3> {
    let Some(v) = std::fs::read(objects_json).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()) else { return vec![] };
    let mut pts: Vec<(bool, Vec3)> = v
        .get("objects")
        .and_then(|o| o.as_array())
        .into_iter()
        .flatten()
        .filter_map(|o| {
            let t = o.get("t")?.as_array()?;
            let f = |i: usize| t.get(i)?.as_f64().map(|x| x as f32);
            Some((o.get("family").and_then(|f| f.as_str()) != Some("chest"), Vec3::new(f(0)?, f(1)?, f(2)?)))
        })
        .collect();
    pts.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.length_squared().total_cmp(&b.1.length_squared())));
    pts.into_iter().map(|(_, p)| p).collect()
}

/// `server::dungeons::player_starts` (private there; same file format): HL's PlayerStart feet.
fn player_starts(level_json: &Path) -> Vec<Vec3> {
    let Some(v) = std::fs::read(level_json).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()) else { return vec![] };
    v.get("player_starts").and_then(|a| a.as_array()).into_iter().flatten().filter_map(|p| {
        let a = p.as_array()?;
        let f = |i: usize| a.get(i)?.as_f64().map(|x| x as f32);
        Some(Vec3::new(f(0)?, f(1)?, f(2)?))
    }).collect()
}

/// The vault actor's spot encoded in a `VaultLocations` name (`..._X=486848 Y=-32771 Z=-96446`), UE cm.
fn name_pos(name: &str) -> Option<[f64; 3]> {
    let i = name.rfind("X=")?;
    let mut it = name[i..].split_whitespace().map(|kv| kv.split('=').nth(1).and_then(|v| v.parse::<f64>().ok()));
    Some([it.next()??, it.next()??, it.next()??])
}

#[cfg(test)]
mod tests {
    #[test]
    fn vault_name_positions() {
        assert_eq!(super::name_pos("Vault_CairnD_RockShift1-Depulso_CO_BH_F_X=486848 Y=-32771 Z=-96446"), Some([486848.0, -32771.0, -96446.0]));
        assert_eq!(super::name_pos("Vault_Cairn_A"), None);
    }
}
