//! rc139 (test-only): the ground census of HL's enemy spawn volumes. Every volume the server makes a spawner of
//! ([`EnemiesPlugin`]'s own list), probed on the collision the server builds for its world (a dungeon's one
//! `dungeon/detail` tier, the Overland's streamed region tiers) by the server's own spot rule
//! ([`super::spawn_spot`]): a volume that would never place a member is reported with the walkable floors in its
//! column. Real data only; skipped without `OPENHL_TEST_GROUND_SCRATCH` (a scratch cache root tiers missing from the
//! player's cache are exported into; the player's cache is only read).
//!
//! ```text
//! OPENHL_TEST_GROUND_SCRATCH=<scratch root> [OPENHL_TEST_GROUND_OVERLAND=1] [OPENHL_TEST_GROUND_ONLY=<world key>]
//! [OPENHL_TEST_GROUND_TSV=<out.tsv>] cargo test -p server --bin openhl-server -- --ignored ground_census --nocapture
//! ```
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use hlassets::export::world::RtWorld;
use shared::worldcol::{MeshCache, TierSource, WorldIndex, aabb_dist, build_tier_colliders_from, season_region_active};

use super::*;

/// Static solids (not HL's invisible blockers: the server's probe filter never sees them) with their boxes.
#[derive(Default)]
pub(super) struct Solids(Vec<(Collider, Transform, Vec3, Vec3)>);

impl Solids {
    pub(super) fn new(cols: impl IntoIterator<Item = (Collider, Transform)>) -> Self {
        Solids(
            cols.into_iter()
                .map(|(c, tf)| {
                    let a = c.aabb(tf.translation, tf.rotation);
                    (c, tf, a.min, a.max)
                })
                .collect(),
        )
    }

    /// The first surface straight down from `from` within `max` (distance, |normal.y|): what the server's
    /// `SpatialQuery::cast_ray(.., solid = true, ..)` returns.
    pub(super) fn down(&self, from: Vec3, max: f32) -> Option<(f32, f32)> {
        self.0
            .iter()
            .filter(|(_, _, lo, hi)| from.x >= lo.x && from.x <= hi.x && from.z >= lo.z && from.z <= hi.z && from.y >= lo.y && from.y - max <= hi.y)
            .filter_map(|(c, tf, ..)| c.cast_ray(tf.translation, tf.rotation, from, Vec3::NEG_Y, max, true))
            .map(|(d, n)| (d, n.y.abs()))
            .min_by(|a, b| a.0.total_cmp(&b.0))
    }

    /// rc160: the first surface straight up from `from` within `max` (distance).
    pub(super) fn up(&self, from: Vec3, max: f32) -> Option<f32> {
        self.0
            .iter()
            .filter(|(_, _, lo, hi)| from.x >= lo.x && from.x <= hi.x && from.z >= lo.z && from.z <= hi.z && from.y <= hi.y && from.y + max >= lo.y)
            .filter_map(|(c, tf, ..)| c.cast_ray(tf.translation, tf.rotation, from, Vec3::Y, max, false))
            .map(|(d, _)| d)
            .min_by(|a, b| a.total_cmp(b))
    }

    /// Walkable floors in the column at (x, z) between `top` and `bottom`, highest first.
    pub(super) fn floors(&self, x: f32, z: f32, top: f32, bottom: f32) -> Vec<f32> {
        let from = Vec3::new(x, top, z);
        let mut out: Vec<f32> = self
            .0
            .iter()
            .filter(|(_, _, lo, hi)| x >= lo.x && x <= hi.x && z >= lo.z && z <= hi.z && top >= lo.y && bottom <= hi.y)
            .filter_map(|(c, tf, ..)| c.cast_ray(tf.translation, tf.rotation, from, Vec3::NEG_Y, top - bottom, false))
            .filter(|(_, n)| n.y.abs() >= shared::movement::WALKABLE_NORMAL_Y)
            .map(|(d, _)| top - d)
            .collect();
        out.sort_by(|a, b| b.total_cmp(a));
        out.dedup_by(|a, b| (*a - *b).abs() < 0.05);
        out
    }
}

/// The census's sample of where the server tries to put a member: HL's placed points (camps) and a 5 x 5 grid
/// over [`spot_in`]'s area.
fn samples(s: &Spawner) -> Vec<Vec3> {
    let mut v: Vec<Vec3> = s.camp.iter().flat_map(|c| c.points.iter().flat_map(|p| p.1.iter().copied())).collect();
    for i in 0..5 {
        for j in 0..5 {
            v.push(spot_in(s, i as f32 / 4.0, j as f32 / 4.0));
        }
    }
    v
}

/// One volume's verdict.
#[derive(Debug)]
pub(super) struct Probe {
    /// Samples the server's spot rule places a member at, of `of`.
    pub ok: usize,
    pub of: usize,
    /// The nearest walkable floor above / below the volume's centre in the sampled columns (m, signed: + = above).
    pub above: Option<f32>,
    pub below: Option<f32>,
}

pub(super) fn probe(solids: &Solids, s: &Spawner, place: impl Fn(&Solids, &Spawner, Vec3) -> Option<Vec3>) -> Probe {
    let pts = samples(s);
    let ok = pts.iter().filter(|p| place(solids, s, **p).is_some()).count();
    let (mut above, mut below): (Option<f32>, Option<f32>) = (None, None);
    for p in pts.iter().chain(std::iter::once(&s.center)) {
        for y in solids.floors(p.x, p.z, s.center.y + 120.0, s.center.y - 120.0) {
            let dy = y - s.center.y;
            if dy >= 0.0 {
                above = Some(above.map_or(dy, |a| a.min(dy)));
            } else {
                below = Some(below.map_or(dy, |b| b.max(dy)));
            }
        }
    }
    Probe { ok, of: pts.len(), above, below }
}

/// The server's placement as it stood before rc139: `nav::snap_to_ground(p, 4.0)` (any surface within 4 m).
fn snap_old(solids: &Solids, _s: &Spawner, p: Vec3) -> Option<Vec3> {
    let window = 4.0;
    for up in [window, window * 0.5, 0.6, 0.25] {
        let from = p + Vec3::Y * up;
        if let Some((d, _)) = solids.down(from, up + window)
            && d > 1e-4
        {
            return Some(from - Vec3::Y * d);
        }
    }
    None
}

/// The server's placement now ([`spawn_spot`] over these solids; rc145: else one of the volume's placed points).
fn place_now(solids: &Solids, s: &Spawner, p: Vec3) -> Option<Vec3> {
    place_with(solids, s, p, spawn_floor_on())
}

/// [`place_now`] with the rc160 floor rule on or off.
fn place_with(solids: &Solids, s: &Spawner, p: Vec3, floor: bool) -> Option<Vec3> {
    let down = |from: Vec3, max: f32| solids.down(from, max);
    spawn_spot_with(down, s.center, s.half_y, p, floor).or_else(|| s.placed.iter().flat_map(|c| c.points.iter().flat_map(|q| q.1.iter())).find_map(|&q| spawn_spot_with(down, q, 0.0, q, floor)))
}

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

/// The server's spawners from the real data (the player's cached volume sweep and game DB, read-only).
pub(super) fn real_spawners() -> Option<(Arc<hlassets::provider::Provider>, String, PathBuf, Vec<Spawner>, Vec<EnemyDef>)> {
    let install = hlassets::locate::find_install().ok()?;
    let real = hlassets::locate::cache_dir(&install.build_id).ok()?;
    let db = real.join("PhoenixGameData.sqlite");
    // rc144: `OPENHL_TEST_GROUND_ENCOUNTERS=<encounters.json>`: a scratch sweep in place of the player's cached one.
    let sweep = std::env::var_os("OPENHL_TEST_GROUND_ENCOUNTERS").map_or_else(|| real.join("rt").join("encounters.json"), PathBuf::from);
    let bytes = std::fs::read(sweep).ok()?;
    let v: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let volumes: Vec<hlassets::export::encounters::Dov> = serde_json::from_value(v["dovs"].clone()).ok()?;
    let origin = [354430.0, -443246.0, -83000.0];
    let dungeon_keys = crate::dungeons::load_points(&db, origin).ok()?.into_iter().map(|m| m.world_key).collect();
    let mut app = App::new();
    app.insert_resource(crate::ServerSettings {
        addr: "127.0.0.1:0".parse().expect("addr"),
        lag: None,
        spawn: (Vec3::ZERO, 0.0),
        spawn_unresolved: false,
        world: None,
        stats_every: 10.0,
        netcode_key: [0; 32],
    });
    app.add_plugins(EnemiesPlugin(EnemiesConfig { db, volumes, max_enemies: 300, dungeon_keys }));
    let en = app.world_mut().remove_resource::<Enemies>()?;
    let provider = Arc::new(hlassets::provider::Provider::for_install(&install).ok()?);
    Some((provider, install.build_id.clone(), real, en.spawners, en.data.defs))
}

/// A dungeon world's static solids exactly as `dungeons::start_build` makes them (server-only tier).
pub(super) fn dungeon_solids(provider: &Arc<hlassets::provider::Provider>, build: &str, scratch: &Path, key: &str) -> Result<Solids, String> {
    let rt = RtWorld::open_separate_world(provider.clone(), build, scratch, key).map_err(|e| format!("{e:#}"))?.for_server();
    rt.ensure_tier("dungeon", "detail").map_err(|e| format!("{e:#}"))?;
    let dir = rt.tier_dir("dungeon", "detail");
    if let Some(r) = std::fs::read(dir.join("tier_report.json")).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()) {
        let n = |p: &str| r.pointer(p).and_then(|v| v.as_u64()).unwrap_or(0);
        println!("  {key}: landscape components in its levels {}, in its terrain {}", n("/skipped/component:LandscapeComponent"), n("/terrain_components"));
    }
    let (cols, st) = build_tier_colliders_from(&dir, &mut MeshCache::default(), None)?;
    let n = st.first_blocker(cols.len());
    Ok(Solids::new(cols.into_iter().take(n)))
}

fn fmt_m(v: Option<f32>) -> String {
    v.map_or("-".to_owned(), |v| format!("{v:+.1}"))
}

#[test]
#[ignore]
fn ground_census() {
    let Ok(scratch) = std::env::var("OPENHL_TEST_GROUND_SCRATCH").map(PathBuf::from) else { return };
    assert!(std::env::var_os("OPENHL_RT_DIR").is_none(), "unset OPENHL_RT_DIR: the scratch root decides where exports go");
    let only = std::env::var("OPENHL_TEST_GROUND_ONLY").ok();
    let overland = std::env::var("OPENHL_TEST_GROUND_OVERLAND").is_ok_and(|v| v == "1");
    let (provider, build, real, spawners, defs) = real_spawners().expect("HL install, cache and game DB");
    assert!(!scratch.starts_with(&real) && !real.starts_with(&scratch), "the scratch root must not be (inside) the player's cache");
    let mut by_world: std::collections::BTreeMap<String, Vec<&Spawner>> = Default::default();
    for s in &spawners {
        let k = match &s.world {
            PlayerWorld::Overland => "Overland".to_owned(),
            PlayerWorld::Dungeon(k) => k.clone(),
        };
        by_world.entry(k).or_default().push(s);
    }
    let mut tsv = String::from("world\tlevel\tvolume\tmembers\tbodies\tcentre\thalf_y\told_ok\tnew_ok\tof\tfloor_above\tfloor_below\tband\txp_off\txp_on\tdrops\n");
    let loot = crate::dungeon_loot::LootConfig::default();
    // A clear's combat XP from one volume (mean member counts) for a student at its band's level, with
    // `dungeon.enemy_level_by_tier` off / on (as `school::xp`'s kill credit and rc138's table).
    let xp_of = |world: &str, s: &Spawner| -> (u8, f32, f32) {
        let band = loot.band_of(world);
        let cl = crate::school::xp::dungeon_enemy_level(band, 0) as i32;
        let (mut off, mut on) = (0.0, 0.0);
        for (d, a, b) in &s.members {
            let def = &defs[*d];
            let n = (*a + *b) as f32 / 2.0;
            let rank = crate::school::xp::rank_mult(def.kind, &def.id, def.level);
            let family = if shared::school::XP_HL_FAMILIES.get() && rank < 25.0 { shared::school::family_weight(def.kind) } else { 1.0 };
            for (level, out) in [(crate::school::xp::enemy_level(0.0, true, def.level), &mut off), (crate::school::xp::dungeon_enemy_level(band, def.level), &mut on)] {
                *out += n * shared::school::kill_xp_base(level, rank) * family * shared::school::diff_mult(level as i32, cl);
            }
        }
        (band, off, on)
    };
    let mut totals: Vec<(String, usize, usize, usize, u32, u32, String)> = vec![];
    let who = |s: &Spawner| s.members.iter().map(|(d, a, b)| if a == b { format!("{} x{a}", defs[*d].id) } else { format!("{} x{a}-{b}", defs[*d].id) }).collect::<Vec<_>>().join(", ");
    let bodies = |s: &Spawner| s.members.iter().map(|m| m.1).sum::<u32>();
    let mut census = |world: &str, solids: &Solids, list: &[&Spawner]| {
        let (mut old_fail, mut new_fail, mut lost_old, mut lost_new) = (0, 0, 0u32, 0u32);
        let mut kinds: HashMap<String, u32> = HashMap::new();
        for s in list {
            let old = probe(solids, s, snap_old);
            let new = probe(solids, s, place_now);
            if old.ok == 0 {
                old_fail += 1;
                lost_old += bodies(s);
                for (d, a, _) in &s.members {
                    *kinds.entry(defs[*d].id.clone()).or_default() += a;
                }
            }
            if new.ok == 0 {
                new_fail += 1;
                lost_new += bodies(s);
            }
            if (old.ok == 0 || new.ok == 0) && std::env::var("OPENHL_TEST_GROUND_MAP").is_ok_and(|v| v == "1") {
                floor_map(solids, s);
            }
            if old.ok == 0 || new.ok == 0 {
                println!(
                    "  {world} / {} / {}: {} at ({:.1}, {:.1}, {:.1}) half-height {:.1} m: before {}/{} spots, now {}/{}; walkable floor above {} m, below {} m",
                    s.level,
                    s.name,
                    who(s),
                    s.center.x,
                    s.center.y,
                    s.center.z,
                    s.half_y,
                    old.ok,
                    old.of,
                    new.ok,
                    new.of,
                    fmt_m(old.above),
                    fmt_m(old.below)
                );
            }
            let (band, xp_off, xp_on) = if world == "Overland" { (0, 0.0, 0.0) } else { xp_of(world, s) };
            tsv.push_str(&format!(
                "{world}\t{}\t{}\t{}\t{}\t{:.1},{:.1},{:.1}\t{:.1}\t{}\t{}\t{}\t{}\t{}\t{band}\t{xp_off:.0}\t{xp_on:.0}\t{}\n",
                s.level,
                s.name,
                who(s),
                bodies(s),
                s.center.x,
                s.center.y,
                s.center.z,
                s.half_y,
                old.ok,
                new.ok,
                old.of,
                fmt_m(old.above),
                fmt_m(old.below),
                s.members.iter().map(|(d, a, _)| a * defs[*d].drops.len() as u32).sum::<u32>()
            ));
        }
        let mut k: Vec<_> = kinds.into_iter().collect();
        k.sort();
        let lost = k.iter().map(|(n, c)| format!("{n} x{c}")).collect::<Vec<_>>().join(", ");
        println!("{world}: {} volumes, before {} fail ({lost_old} bodies: {lost}), now {} fail ({lost_new} bodies)", list.len(), old_fail, new_fail);
        totals.push((world.to_owned(), list.len(), old_fail, new_fail, lost_old, lost_new, lost));
    };
    for (world, list) in &by_world {
        if world == "Overland" || only.as_deref().is_some_and(|o| o != world) {
            continue;
        }
        let t = std::time::Instant::now();
        match dungeon_solids(&provider, &build, &scratch, world) {
            Ok(solids) => {
                println!("== {world}: {} solids in {:.1} s ==", solids.0.len(), t.elapsed().as_secs_f32());
                census(world, &solids, list);
            }
            Err(e) => println!("== {world}: BUILD FAILED ({e}) =="),
        }
    }
    if overland && only.as_deref().is_none_or(|o| o == "Overland") {
        // The player's newest world index (read-only); tiers it lacks are exported into the scratch root.
        let world_dir = std::fs::read_dir(&real)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|e| e.path().join("world"))
            .filter(|d| d.join("world.json").is_file())
            .max_by_key(|d| std::fs::metadata(d.join("world.json")).and_then(|m| m.modified()).ok())
            .expect("player world index");
        let index = WorldIndex::load(&world_dir).expect("world index");
        assert_eq!(index.origin_ue_cm, [354430.0, -443246.0, -83000.0], "the census's spawners use the default origin");
        let rt = Arc::new(RtWorld::open(provider.clone(), &build, &scratch).expect("scratch world").for_server());
        let src = Scratch(rt.clone());
        let mut list: Vec<&Spawner> = by_world.get("Overland").cloned().unwrap_or_default();
        // Region by region (nearest region first), so a region's colliders are built once and dropped after.
        let region_of = |p: Vec3| {
            index.regions.iter().enumerate().filter(|(_, r)| r.server_streams() && season_region_active(&r.kind, &r.key) && r.bounds.is_some_and(|b| aabb_dist(p, b) <= 0.0)).map(|(i, _)| i).collect::<Vec<_>>()
        };
        list.sort_by_key(|s| region_of(s.center));
        let mut groups: Vec<(Vec<usize>, Vec<&Spawner>)> = vec![];
        for s in list {
            let r = region_of(s.center);
            match groups.last_mut() {
                Some(g) if g.0 == r => g.1.push(s),
                _ => groups.push((r, vec![s])),
            }
        }
        let mut cache = MeshCache::default();
        let t = std::time::Instant::now();
        let mut built = 0;
        // `OPENHL_TEST_GROUND_EXPORT=1`: export the region tiers the player's cache lacks (GBs); else those volumes
        // are counted as not measured.
        let export = std::env::var("OPENHL_TEST_GROUND_EXPORT").is_ok_and(|v| v == "1");
        let mut unmeasured = (0, 0);
        for (n, (regions, list)) in groups.into_iter().enumerate() {
            if !export && regions.iter().any(|&i| !index.regions[i].detail.as_ref().is_some_and(|d| d.join("level.json").is_file())) {
                unmeasured = (unmeasured.0 + list.len(), unmeasured.1 + list.iter().map(|s| bodies(s)).sum::<u32>());
                continue;
            }
            let mut cols = vec![];
            for &i in &regions {
                let reg = &index.regions[i];
                let own = reg.detail.clone().expect("detail");
                let (dir, s): (PathBuf, Option<&dyn TierSource>) = if own.join("level.json").is_file() { (own, None) } else { (rt.tier_dir(&reg.key, "detail"), Some(&src)) };
                match build_tier_colliders_from(&dir, &mut cache, s) {
                    Ok((v, st)) => {
                        let k = st.first_blocker(v.len());
                        cols.extend(v.into_iter().take(k));
                        built += 1;
                    }
                    Err(e) => println!("  region {}: BUILD FAILED ({e})", reg.key),
                }
            }
            census("Overland", &Solids::new(cols), &list);
            // Keep the mesh cache bounded (each region group is visited once).
            if n % 16 == 15 {
                cache = MeshCache::default();
            }
        }
        println!("== Overland: {built} region builds in {:.0} s; {} volumes ({} bodies) not measured (their region tiers are not in the player's cache) ==", t.elapsed().as_secs_f32(), unmeasured.0, unmeasured.1);
    }
    println!("== summary ==");
    let mut sum: HashMap<&str, (usize, usize, usize, u32, u32)> = HashMap::new();
    for (w, n, of, nf, lo, ln, lost) in &totals {
        let e = sum.entry(if w == "Overland" { "Overland" } else { "dungeons" }).or_default();
        *e = (e.0 + n, e.1 + of, e.2 + nf, e.3 + lo, e.4 + ln);
        if w != "Overland" {
            println!("{w}: {n} volumes, {} spawn, {of} fail before ({lo} bodies{}), {nf} fail now ({ln} bodies)", n - of, if lost.is_empty() { String::new() } else { format!(": {lost}") });
        }
    }
    for (k, (n, of, nf, lo, ln)) in &sum {
        println!("{k}: {n} volumes, {of} fail before ({lo} bodies), {nf} fail now ({ln} bodies)");
    }
    if let Ok(p) = std::env::var("OPENHL_TEST_GROUND_TSV") {
        std::fs::write(p, tsv).expect("tsv");
    }
}

/// Diagnostics: walkable floor around a volume, 1 m cells over 41 x 41 m (`#` within 3 m below to 1.5 m above the
/// centre, `^` only higher up to 45 m, `v` only lower down to 45 m, `.` none; `O` the volume's centre column).
fn floor_map(solids: &Solids, s: &Spawner) {
    let c = s.center;
    println!("    map of {} (x across, z down; centre y {:.1})", s.name, c.y);
    for j in -20..=20 {
        let mut line = String::new();
        for i in -20..=20 {
            let (x, z) = (c.x + i as f32, c.z + j as f32);
            let f = solids.floors(x, z, c.y + 45.0, c.y - 45.0);
            let ch = if i == 0 && j == 0 {
                'O'
            } else if f.iter().any(|y| *y <= c.y + 1.5 && *y >= c.y - 3.0) {
                '#'
            } else if f.iter().any(|y| *y > c.y + 1.5) {
                '^'
            } else if f.is_empty() {
                '.'
            } else {
                'v'
            };
            line.push(ch);
        }
        println!("    {line}");
    }
}

/// The scratch root of the real-data tests (`OPENHL_TEST_GROUND_SCRATCH`), or `None` (skipped).
fn scratch_root() -> Option<PathBuf> {
    let s = std::env::var("OPENHL_TEST_GROUND_SCRATCH").ok().map(PathBuf::from)?;
    assert!(std::env::var_os("OPENHL_RT_DIR").is_none(), "unset OPENHL_RT_DIR: the scratch root decides where exports go");
    Some(s)
}

/// rc139, real data: the Sanctum crypt's volumes rc138 saw never spawn (`DynamicObjectVolume151`, `51`, `111`: the
/// cave floor is a landscape in a sublevel the tier used to leave out; `_10`: it floats 4.4 m over its floor) now
/// place their members on the cave floor under them, not on the rock 20-42 m above.
#[test]
#[ignore]
fn sanctum_volumes_find_their_floor() {
    let Some(scratch) = scratch_root() else { return };
    let (provider, build, _, spawners, _) = real_spawners().expect("HL install, cache and game DB");
    let key = "Sanctum_Dungeon_Cavern2";
    let solids = dungeon_solids(&provider, &build, &scratch, key).expect("the Sanctum's collision");
    // (volume, how far under its centre the floor may be: HL's floor decor sits ~1 m under 151/51/111).
    for (name, lo, hi) in [("DynamicObjectVolume151", -2.5, 0.0), ("DynamicObjectVolume51", -2.5, 0.0), ("DynamicObjectVolume111", -2.5, 0.0), ("DynamicObjectVolume_10", -6.5, -3.5)] {
        let s = spawners.iter().find(|s| s.name == name && s.world == PlayerWorld::Dungeon(key.into())).unwrap_or_else(|| panic!("{name} is a spawner"));
        let spots: Vec<Vec3> = samples(s).into_iter().filter_map(|p| place_now(&solids, s, p)).collect();
        assert!(!spots.is_empty(), "{name}: no spot places a member");
        for f in &spots {
            let dy = f.y - s.center.y;
            assert!((lo..=hi).contains(&dy), "{name}: a member stands {dy:+.1} m from the volume's centre (expected {lo}..{hi})");
        }
        println!("{name}: {}/25 spots, feet {:+.1}..{:+.1} m", spots.len(), spots.iter().map(|f| f.y - s.center.y).fold(f32::INFINITY, f32::min), spots.iter().map(|f| f.y - s.center.y).fold(f32::NEG_INFINITY, f32::max));
    }
}

/// rc144, real data: both Pensieve tombs' Tomb Protector boss volume (`DOVBoss`) stands in HL's shared arena
/// (`Pensieve_Boss_Room`, streamed by each tomb's root; Pensieve_Tomb_2's by its `_Tech` level's `LevelTransform`) and
/// places the boss on its floor (`BossFloor`, 4.2 m). Pensieve_Tomb_2's `_Tech` also stands a gate on the spot, and
/// Pensieve_Tomb_1's arena statues stand in its backup grunts' volume: rc145, a member sampled in a column they fill
/// stands on the floor beside them, not 2-3 m under it (rc144: 1 of 25 sampled boss spots, 8% of the grunts').
/// Needs a sweep made with rc144's rules (the player's cached v4 one, or `OPENHL_TEST_GROUND_ENCOUNTERS`).
#[test]
#[ignore]
fn pensieve_bosses_stand_in_their_arena() {
    let Some(scratch) = scratch_root() else { return };
    let (provider, build, _, spawners, _) = real_spawners().expect("HL install, cache and game DB");
    for key in ["Pensieve_Tomb_1", "Pensieve_Tomb_2"] {
        let solids = dungeon_solids(&provider, &build, &scratch, key).expect("the tomb's collision");
        let s = spawners.iter().find(|s| s.boss && s.world == PlayerWorld::Dungeon(key.into())).unwrap_or_else(|| panic!("{key}: a boss spawner"));
        assert!(s.center.distance(Vec3::new(-9.6, 4.2, -2.2)) < 1.0, "{key}: the boss volume sits in the arena, not at {}", s.center);
        let spots: Vec<Vec3> = samples(s).into_iter().filter_map(|p| place_now(&solids, s, p)).collect();
        let on_floor = spots.iter().filter(|f| (f.y - s.center.y).abs() < 0.5).count();
        assert_eq!(on_floor, samples(s).len(), "{key}: {on_floor} of {} spots on the arena floor ({} placed)", samples(s).len(), spots.len());
        println!("{key} / {}: {on_floor}/{} spots on the arena floor, {} placed, feet {:+.2}..{:+.2} m", s.name, samples(s).len(), spots.len(), spots.iter().map(|f| f.y - s.center.y).fold(f32::INFINITY, f32::min), spots.iter().map(|f| f.y - s.center.y).fold(f32::NEG_INFINITY, f32::max));
        // Every arena volume (boss, backup grunts, statue minions) on a dense 41 x 41 grid: nobody under the floor.
        for s in spawners.iter().filter(|v| v.world == PlayerWorld::Dungeon(key.into()) && v.center.distance(s.center) < 30.0) {
            let low = (0..41 * 41).filter_map(|k| place_now(&solids, s, spot_in(s, (k / 41) as f32 / 40.0, (k % 41) as f32 / 40.0))).filter(|f| f.y < s.center.y - 1.0).count();
            assert_eq!(low, 0, "{key} / {}: {low} of 1681 grid spots more than 1 m under the volume's centre", s.name);
        }
    }
}

/// rc145, real data: CO_BA_Dungeon_01's three plain Inferius volumes (HL's boxes 6-9 m under the interior's only
/// floor, nothing under them) place every member at the groups' placed `SpawnLocations` on that floor (-100.4 m).
/// The interior's floor is in its tier; only the points were unused outside bandit camps.
#[test]
#[ignore]
fn co_ba_inferi_stand_at_their_spawn_points() {
    let Some(scratch) = scratch_root() else { return };
    let (provider, build, real, spawners, _) = real_spawners().expect("HL install, cache and game DB");
    let world_dir = std::fs::read_dir(&real)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|e| e.path().join("world"))
        .filter(|d| d.join("world.json").is_file())
        .max_by_key(|d| std::fs::metadata(d.join("world.json")).and_then(|m| m.modified()).ok())
        .expect("player world index");
    let index = WorldIndex::load(&world_dir).expect("world index");
    let rt = Arc::new(RtWorld::open(provider.clone(), &build, &scratch).expect("scratch world").for_server());
    let src = Scratch(rt.clone());
    let list: Vec<&Spawner> = spawners.iter().filter(|s| s.level == "CO_BA_Dungeon_01" && s.world == PlayerWorld::Overland && s.members.iter().all(|m| m.1 >= 2)).collect();
    assert_eq!(list.len(), 3, "HL's three plain Inferius volumes there");
    let mut cols = vec![];
    let mut cache = MeshCache::default();
    for reg in index.regions.iter().filter(|r| r.server_streams() && season_region_active(&r.kind, &r.key) && r.bounds.is_some_and(|b| list.iter().any(|s| aabb_dist(s.center, b) <= 0.0))) {
        let own = reg.detail.clone().expect("detail");
        let (dir, s): (PathBuf, Option<&dyn TierSource>) = if own.join("level.json").is_file() { (own, None) } else { (rt.tier_dir(&reg.key, "detail"), Some(&src)) };
        let (v, st) = build_tier_colliders_from(&dir, &mut cache, s).expect("region collision");
        let k = st.first_blocker(v.len());
        cols.extend(v.into_iter().take(k));
    }
    let solids = Solids::new(cols);
    for s in list {
        assert!(s.placed.as_ref().is_some_and(|c| !c.points.is_empty()), "{}: HL's placed points", s.name);
        let spots: Vec<Vec3> = samples(s).into_iter().filter_map(|p| place_now(&solids, s, p)).collect();
        assert_eq!(spots.len(), samples(s).len(), "{}: every sample places", s.name);
        for f in &spots {
            assert!((f.y + 100.4).abs() < 0.5, "{}: a member at y {:.2}, not on the interior's floor", s.name, f.y);
        }
        println!("{}: {}/{} on the floor, y {:.2}..{:.2}", s.name, spots.len(), samples(s).len(), spots.iter().map(|f| f.y).fold(f32::INFINITY, f32::min), spots.iter().map(|f| f.y).fold(f32::NEG_INFINITY, f32::max));
    }
}

/// rc139, real data: no dungeon volume with a walkable floor in (a fifth of) its columns, from its top down to
/// [`SPAWN_DROP_M`] under its bottom, fails to place a member.
#[test]
#[ignore]
fn every_dungeon_volume_over_a_floor_spawns() {
    let Some(scratch) = scratch_root() else { return };
    let (provider, build, _, spawners, _) = real_spawners().expect("HL install, cache and game DB");
    let mut keys: Vec<String> = spawners.iter().filter_map(|s| if let PlayerWorld::Dungeon(k) = &s.world { Some(k.clone()) } else { None }).collect();
    keys.sort();
    keys.dedup();
    let mut bad = vec![];
    for key in &keys {
        let Ok(solids) = dungeon_solids(&provider, &build, &scratch, key) else {
            bad.push(format!("{key}: collision build failed"));
            continue;
        };
        for s in spawners.iter().filter(|s| s.world == PlayerWorld::Dungeon(key.clone())) {
            let (top, bottom) = (s.center.y + s.half_y, s.center.y - s.half_y - SPAWN_DROP_M.get());
            // A floor under at least a fifth of its sampled columns: not a lone prop's underside (Pensieve_Tomb_2's
            // boss volume, 1 km off the tomb, holds one 5 m statue and nothing else).
            let floored = samples(s).iter().filter(|p| solids.floors(p.x, p.z, top, bottom).iter().any(|y| *y <= top && *y >= bottom)).count() * 5 >= samples(s).len();
            if floored && probe(&solids, s, place_now).ok == 0 {
                bad.push(format!("{key} / {} / {}", s.level, s.name));
            }
        }
    }
    assert!(bad.is_empty(), "volumes over a floor that place no member: {bad:?}");
}

/// rc139: the spot rule on a made-up column (`floors`: walkable surfaces' heights; `steep`: a non-walkable one).
#[test]
fn spawn_spot_rule() {
    let column = |floors: Vec<f32>, steep: Option<f32>| {
        move |from: Vec3, max: f32| {
            floors
                .iter()
                .map(|y| (*y, 1.0))
                .chain(steep.map(|y| (y, 0.3)))
                .filter(|(y, _)| *y <= from.y && from.y - *y <= max)
                .map(|(y, n)| (from.y - y, n))
                .min_by(|a, b| a.0.total_cmp(&b.0))
        }
    };
    let p = Vec3::new(0.0, 10.0, 0.0);
    let c = p;
    // Within 4 m: as `nav::snap_to_ground` always did (any surface).
    assert_eq!(spawn_spot(column(vec![8.0], None), c, 2.0, p), Some(Vec3::new(0.0, 8.0, 0.0)));
    assert_eq!(spawn_spot(column(vec![], Some(7.0)), c, 2.0, p), Some(Vec3::new(0.0, 7.0, 0.0)), "the 4 m search takes any surface, as before");
    // A volume floating 4.4 m over its floor (the Sanctum's `_10`): the first floor down from its top.
    assert_eq!(spawn_spot(column(vec![5.6], None), c, 2.0, p), Some(Vec3::new(0.0, 5.6, 0.0)));
    // At most enemy.spawn_drop_m under the volume's bottom; a steep first surface is no floor.
    let deepest = 10.0 - 2.0 - SPAWN_DROP_M.get();
    assert!(spawn_spot(column(vec![deepest + 0.1], None), c, 2.0, p).is_some());
    assert_eq!(spawn_spot(column(vec![deepest - 0.1], None), c, 2.0, p), None);
    assert_eq!(spawn_spot(column(vec![1.0], Some(3.0)), c, 2.0, p), None);
    // Nothing under it at all: not spawned (never in the air).
    assert_eq!(spawn_spot(column(vec![], None), c, 2.0, p), None);
}

/// rc145: a sample in a column a solid fills (Pensieve_Tomb_2's gate on the arena floor, a Pensieve_Tomb_1 statue)
/// stands on the floor halfway to the volume's centre, or at it, not on the surface under the floor the drop reached
/// from the volume's bottom; a volume inside rock everywhere (Cavern_Dungeon_21's `DynamicObjectVolume2`) still drops.
#[test]
fn spawn_spot_leaves_a_filled_column() {
    // A floor slab (top 4.25) under a 1 m-wide gate (x 3.5..4.5, up to 10.7), a surface at 1.1 under the slab.
    let arena = |from: Vec3, max: f32| {
        let solids: [(f32, f32, f32, f32); 3] = [(-50.0, 50.0, 3.9, 4.25), (3.5, 4.5, 4.25, 10.7), (-50.0, 50.0, 0.0, 1.1)];
        solids
            .iter()
            .filter(|(x0, x1, _, _)| from.x >= *x0 && from.x <= *x1)
            .filter_map(|(_, _, lo, hi)| if from.y >= *lo && from.y <= *hi { Some(0.0) } else if from.y > *hi && from.y - hi <= max { Some(from.y - hi) } else { None })
            .min_by(f32::total_cmp)
            .map(|d| (d, 1.0))
    };
    let c = Vec3::new(0.0, 4.2, 0.0);
    let near = |a: Option<Vec3>, b: Vec3| a.is_some_and(|a| a.distance(b) < 1e-3);
    assert!(near(spawn_spot(arena, c, 2.0, Vec3::new(4.0, 4.2, 0.0)), Vec3::new(2.0, 4.25, 0.0)), "halfway to the centre, on the floor");
    assert!(near(spawn_spot(arena, c, 2.0, Vec3::new(3.6, 4.2, 0.0)), Vec3::new(1.8, 4.25, 0.0)));
    let p = Vec3::new(4.0, 4.2, 0.0);
    assert!(near(spawn_spot(arena, p, 2.0, p), Vec3::new(4.0, 1.1, 0.0)), "no other column: the drop, as before");
    assert!(near(spawn_spot(arena, c, 2.0, Vec3::new(1.0, 4.2, 0.0)), Vec3::new(1.0, 4.25, 0.0)), "a free column is unchanged");
    // Rock filling the volume's whole column everywhere, a cave floor 8 m under its centre: the drop, as before.
    let rock = |from: Vec3, max: f32| if from.y >= 25.0 { Some((0.0, 1.0)) } else { (from.y - 18.3 <= max).then(|| (from.y - 18.3, 1.0)) };
    assert!(near(spawn_spot(rock, Vec3::new(0.0, 26.2, 0.0), 2.0, Vec3::new(1.0, 26.2, 1.0)), Vec3::new(1.0, 18.3, 1.0)));
}

/// rc150 arrival audit (ignored; real data, `OPENHL_TEST_SPAWNERS_TSV=<out.tsv>`): every dungeon spawn volume the server
/// builds (world, volume, centre, wake radius, members), for distances from each world's arrival and HL's PlayerStart.
#[test]
#[ignore]
fn dungeon_spawners_list() {
    let Ok(out) = std::env::var("OPENHL_TEST_SPAWNERS_TSV") else { return };
    let (_, _, _, spawners, defs) = real_spawners().expect("HL install, cache and game DB");
    let mut tsv = String::from("world\tvolume\tx\ty\tz\twake_m\tmembers\n");
    for s in &spawners {
        let PlayerWorld::Dungeon(k) = &s.world else { continue };
        let who = s.members.iter().map(|(d, a, b)| format!("{} x{a}-{b}", defs[*d].id)).collect::<Vec<_>>().join(", ");
        tsv.push_str(&format!("{k}\t{}\t{:.2}\t{:.2}\t{:.2}\t{:.1}\t{who}\n", s.name, s.center.x, s.center.y, s.center.z, s.wake_m));
    }
    std::fs::write(out, tsv).expect("tsv");
}

/// rc160 wall/ledge audit (ignored; real data, `OPENHL_TEST_GROUND_SCRATCH`, `OPENHL_TEST_GROUND_ONLY=<key,key>`): for
/// every sampled spot of every volume of those dungeons, where the server's spot rule puts a member, and whether that
/// is a floor a player stands on: its surface is walkable, a standing body fits under what is above it, and no lower
/// walkable floor with headroom lies in the volume's column within its height (else "ledge", with the drop).
#[test]
#[ignore]
fn spawn_heights() {
    let Some(scratch) = scratch_root() else { return };
    let Ok(only) = std::env::var("OPENHL_TEST_GROUND_ONLY") else { return };
    let (provider, build, _, spawners, defs) = real_spawners().expect("HL install, cache and game DB");
    for key in only.split(',') {
        let solids = dungeon_solids(&provider, &build, &scratch, key).expect("the dungeon's collision");
        for floor in [false, true] {
        println!("-- {key}: floor rule {} --", if floor { "on (rc160)" } else { "off (rc159)" });
        let (mut spots, mut bad) = (0, 0);
        for s in spawners.iter().filter(|s| s.world == PlayerWorld::Dungeon(key.into())) {
            let who = s.members.iter().map(|(d, a, b)| format!("{}x{a}-{b}", defs[*d].id)).collect::<Vec<_>>().join(",");
            let (mut n, mut steep, mut low_head, mut ledge, mut dys) = (0, 0, 0, 0, vec![]);
            let mut worst = 0.0f32;
            for p in samples(s) {
                let Some(f) = place_with(&solids, s, p, floor) else { continue };
                n += 1;
                dys.push(f.y - s.center.y);
                let walk = solids.down(f + Vec3::Y * 0.3, 0.6).is_some_and(|(_, ny)| ny >= shared::movement::WALKABLE_NORMAL_Y);
                let head = solids.up(f + Vec3::Y * 0.05, 1.7).is_none();
                // A lower floor a body stands on, at least 1.5 m down, within the volume's height and the drop.
                let lower = solids
                    .floors(f.x, f.z, f.y - 1.5, s.center.y - s.half_y - SPAWN_DROP_M.get())
                    .into_iter()
                    .find(|y| solids.up(Vec3::new(f.x, *y + 0.05, f.z), 1.7).is_none())
                    .map(|y| f.y - y);
                steep += usize::from(!walk);
                low_head += usize::from(!head);
                if let Some(d) = lower {
                    ledge += 1;
                    worst = worst.max(d);
                }
                if !walk || !head || lower.is_some() {
                    bad += 1;
                }
            }
            spots += n;
            let range = if dys.is_empty() { "-".to_owned() } else { format!("{:+.1}..{:+.1}", dys.iter().copied().fold(f32::INFINITY, f32::min), dys.iter().copied().fold(f32::NEG_INFINITY, f32::max)) };
            println!(
                "{key}\t{}\t{who}\tcentre ({:.1}, {:.1}, {:.1}) half_y {:.1}\tspots {n}/25 feet {range}\tsteep {steep}\tno headroom {low_head}\tledge {ledge} (up to {worst:.1} m over a floor)",
                s.name, s.center.x, s.center.y, s.center.z, s.half_y
            );
        }
        println!("== {key} (floor rule {}): {spots} spots, {bad} not on a standing floor ==", if floor { "on" } else { "off" });
        }
    }
}

/// rc160: the 4 m search prefers a walkable surface with headroom nearest the sample's height (the floor under a rock's
/// top, not the top); with none it keeps the first surface; `floor` off is rc159's first surface down from 4 m up.
#[test]
fn spawn_spot_prefers_the_floor_under_the_rock() {
    // Surfaces (height, |normal.y|) in one column: the nearest one at or under `from` within `max`.
    let column = |tops: Vec<(f32, f32)>| {
        move |from: Vec3, max: f32| tops.iter().filter(|(y, _)| *y <= from.y && from.y - *y <= max).map(|(y, n)| (from.y - y, *n)).min_by(|a, b| a.0.total_cmp(&b.0))
    };
    let p = Vec3::new(0.0, 10.0, 0.0);
    let at = |y: f32| Some(Vec3::new(0.0, y, 0.0));
    // A rock's top 3.9 m over the sample, the floor 2 m under it.
    let rock = column(vec![(13.9, 1.0), (8.0, 1.0)]);
    assert_eq!(spawn_spot_with(&rock, p, 2.0, p, false), at(13.9), "rc159: on the rock");
    assert_eq!(spawn_spot_with(&rock, p, 2.0, p, true), at(8.0), "the floor");
    // A ledge 1.9 m up under a ceiling 1.1 m over it (no headroom), a roof top 3 m up: the floor 2 m down.
    let low = column(vec![(13.0, 1.0), (11.9, 1.0), (8.0, 1.0)]);
    assert_eq!(spawn_spot_with(&low, p, 2.0, p, false), at(13.0));
    assert_eq!(spawn_spot_with(&low, p, 2.0, p, true), at(8.0));
    // A steep face 2 m up: the floor under it.
    let steep = column(vec![(12.0, 0.3), (7.0, 1.0)]);
    assert_eq!(spawn_spot_with(&steep, p, 2.0, p, false), at(12.0));
    assert_eq!(spawn_spot_with(&steep, p, 2.0, p, true), at(7.0));
    // Only a steep surface: kept, as before (never lost).
    let only = column(vec![(9.0, 0.3)]);
    assert_eq!(spawn_spot_with(&only, p, 2.0, p, true), at(9.0));
    // A plain floor under the sample: the same spot either way.
    let plain = column(vec![(9.2, 1.0)]);
    assert_eq!(spawn_spot_with(&plain, p, 2.0, p, true), spawn_spot_with(&plain, p, 2.0, p, false));
}
