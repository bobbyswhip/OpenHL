//! `openhl-server --prebuild-world [--jobs <n>]`: builds every tier this server can ever load into
//! the home's world cache (`OPENHL_HOME`), at the current tier formats, then exits (0 = every tier
//! current, 1 = a failure, 2 = no install / world). Resumable: current tiers are skipped. A realm
//! host's snapshot is made with it (deploy/aws/make-hl-snapshot.sh), so a wake never gathers a
//! region a player walks into.
//!
//! The set is what the server asks for at run time: every region the collision loader streams
//! (`shared::worldcol::Region::server_streams`, every season's variants), the always-loaded
//! unbounded regions `swim` materialises for their water, and every separate world a dungeon
//! entrance leads to (`dungeons`). Tiers are server-only (`RtWorld::for_server`): no materials or
//! textures. [`census`] is the same set's cheap state check, logged at start-up.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use hlassets::export::world::{RtWorld, TierState, tier_state};
use shared::worldcol::WorldIndex;

/// The separate worlds' one region / tier (`dungeons::start_build`).
const DUNGEON: (&str, &str) = ("dungeon", "detail");

/// Detail tier dirs of the Overland world the server can load (see the module docs).
pub fn overland_dirs(index: &WorldIndex) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = index
        .regions
        .iter()
        .filter(|r| r.server_streams() || (r.bounds.is_none() && r.always_loaded))
        .filter_map(|r| r.detail.clone())
        .collect();
    dirs.sort();
    dirs.dedup();
    dirs
}

/// `(region, tier)` of every Overland tier the server can load.
fn overland_tiers(rt: &RtWorld, index: &WorldIndex) -> Vec<(String, String)> {
    overland_dirs(index).iter().filter_map(|d| rt.tier_of_dir(d)).collect()
}

/// Every separate world a dungeon entrance or exit names (sorted, unique).
fn dungeon_keys(db: &Path, origin: [f32; 3]) -> anyhow::Result<Vec<String>> {
    let mut keys: Vec<String> = crate::dungeons::load_points(db, origin)?.into_iter().map(|m| m.world_key).collect();
    keys.sort();
    keys.dedup();
    Ok(keys)
}

/// A separate world's tier state from its stored index alone (never builds the index).
fn dungeon_state(rt_dir: &Path, build: &str, key: &str) -> TierState {
    let root = rt_dir.join("worlds").join(hlassets::export::sanitize(key));
    let Some(ix) = std::fs::read(root.join("index.json")).ok().and_then(|b| serde_json::from_slice::<hlassets::worldindex::WorldIndex>(&b).ok()) else {
        return TierState::Missing;
    };
    if ix.format != hlassets::worldindex::INDEX_FORMAT || ix.build != build {
        return TierState::Stale;
    }
    tier_state(&root.join("regions").join(DUNGEON.0).join(DUNGEON.1), ix.region(DUNGEON.0), DUNGEON.1, true)
}

/// Counts of a cache's server tiers.
#[derive(Default, Debug, PartialEq)]
pub struct Census {
    pub current: usize,
    pub stale: usize,
    pub missing: usize,
    pub dungeons_current: usize,
    pub dungeons: usize,
    /// A few tiers that are not current (the log's example).
    pub examples: Vec<String>,
}

impl Census {
    pub fn total(&self) -> usize {
        self.current + self.stale + self.missing
    }

    pub fn line(&self) -> String {
        let mut s = format!("world cache: {}/{} server tiers current", self.current, self.total());
        if self.stale + self.missing > 0 {
            s += &format!(", {} stale, {} missing", self.stale, self.missing);
        }
        s += &format!("; dungeons {}/{}", self.dungeons_current, self.dungeons);
        if !self.examples.is_empty() {
            s += &format!(" (e.g. {}); they build on first visit, `--prebuild-world` builds them all", self.examples.join(", "));
        }
        s
    }
}

/// The state of every tier this server can load, from tier reports alone (~1000 small files).
pub fn census(rt: &RtWorld, index: &WorldIndex, dungeons: &[String]) -> Census {
    let mut c = Census::default();
    let note = |c: &mut Census, label: String, st: TierState| {
        match st {
            TierState::Current => c.current += 1,
            TierState::Stale => c.stale += 1,
            TierState::Missing => c.missing += 1,
        }
        if st != TierState::Current && c.examples.len() < 3 {
            c.examples.push(label);
        }
    };
    for (region, tier) in overland_tiers(rt, index) {
        let st = rt.tier_state(&region, &tier);
        note(&mut c, format!("{region}/{tier}"), st);
    }
    let rt_dir = rt.root.parent().unwrap_or(&rt.root).to_path_buf();
    for k in dungeons {
        let st = dungeon_state(&rt_dir, &rt.build, k);
        c.dungeons += 1;
        c.dungeons_current += (st == TierState::Current) as usize;
        note(&mut c, format!("dungeon {k}"), st);
    }
    c
}

#[derive(Clone, Debug)]
enum Job {
    Overland(String, String),
    Dungeon(String),
}

impl Job {
    fn label(&self) -> String {
        match self {
            Job::Overland(r, t) => format!("{r}/{t}"),
            Job::Dungeon(k) => format!("dungeon {k}"),
        }
    }
}

/// Bytes under `dir` (every file, recursively).
fn dir_bytes(dir: &Path) -> u64 {
    let mut n = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push(e.path()),
                Ok(t) if t.is_file() => n += e.metadata().map_or(0, |m| m.len()),
                _ => {}
            }
        }
    }
    n
}

fn gb(b: u64) -> f64 {
    b as f64 / 1073741824.0
}

fn caught<T>(f: impl FnOnce() -> anyhow::Result<T>) -> Result<T, String> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(r) => r.map_err(|e| format!("{e:#}")),
        Err(p) => Err(format!("panicked: {}", p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default())),
    }
}

/// Runs `jobs` on `threads` plain threads (each tier's own work fans out on rayon inside, as the
/// collision loader's threads do; a tier never runs inside a rayon job). Returns the failures.
fn run(jobs: &[Job], threads: usize, rt: &Arc<RtWorld>, cache_root: &Path) -> Vec<(String, String)> {
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let failures = Mutex::new(vec![]);
    let t0 = Instant::now();
    std::thread::scope(|s| {
        for _ in 0..threads.clamp(1, jobs.len().max(1)) {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(job) = jobs.get(i) else { break };
                    let t = Instant::now();
                    let r = caught(|| match job {
                        Job::Overland(region, tier) => rt.ensure_tier(region, tier),
                        Job::Dungeon(key) => RtWorld::open_separate_world(rt.provider.clone(), &rt.build, cache_root, key)?.for_server().ensure_tier(DUNGEON.0, DUNGEON.1),
                    });
                    let n = done.fetch_add(1, Ordering::Relaxed) + 1;
                    let head = format!("[{n}/{}] {:>6.1} s  {} ({:.1} s)", jobs.len(), t0.elapsed().as_secs_f64(), job.label(), t.elapsed().as_secs_f64());
                    match r {
                        Ok(rep) if rep.failures.is_empty() => println!("{head}"),
                        Ok(rep) => println!("{head}, {} asset warnings (first: {})", rep.failures.len(), rep.failures[0]),
                        Err(e) => {
                            println!("{head} FAILED: {e}");
                            failures.lock().unwrap().push((job.label(), e));
                        }
                    }
                }
            });
        }
    });
    failures.into_inner().unwrap()
}

/// `--jobs <n>` (default: every core).
fn parse_jobs(args: &[String]) -> Result<usize, String> {
    let mut jobs = std::thread::available_parallelism().map_or(2, |n| n.get());
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--jobs" => jobs = it.next().and_then(|v| v.parse().ok()).filter(|n| *n > 0).ok_or("--jobs needs a number above 0")?,
            s => return Err(format!("--prebuild-world: unknown argument {s} (only --jobs <n>)")),
        }
    }
    Ok(jobs)
}

/// The CLI (see the module docs). `args`: what follows `--prebuild-world`.
pub fn cli(args: &[String]) -> i32 {
    let threads = match parse_jobs(args) {
        Ok(n) => n,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let t0 = Instant::now();
    let opened = (|| -> anyhow::Result<_> {
        let install = hlassets::locate::find_install()?;
        let cache_root = hlassets::locate::cache_dir(&install.build_id)?;
        // The game DB (dungeon entrances; Floo, population and the rest read it at start-up too).
        let db = hlassets::gamedb::GameDb::open(&install)?;
        drop(db);
        let provider = Arc::new(hlassets::provider::Provider::for_install(&install)?);
        let rt = RtWorld::open(provider, &install.build_id, &cache_root)?.for_server();
        let index = WorldIndex::load(&rt.root).map_err(anyhow::Error::msg)?;
        let keys = dungeon_keys(&cache_root.join(hlassets::gamedb::ENTRY_SUFFIX), index.origin_ue_cm)?;
        Ok((Arc::new(rt), index, keys, cache_root))
    })();
    let (rt, index, keys, cache_root) = match opened {
        Ok(o) => o,
        Err(e) => {
            eprintln!("prebuild: {e:#}");
            return 2;
        }
    };
    let home = hlassets::locate::openhl_home().unwrap_or_else(|| cache_root.clone());
    println!("prebuild: world {} ({} regions, build {}), opened in {:.1} s", rt.root.display(), index.regions.len(), rt.build, t0.elapsed().as_secs_f64());
    if !rt.server_only() {
        println!("prebuild: OPENHL_SERVER_ONLY_TIERS=0: full tiers (materials and textures too)");
    }
    let before = census(&rt, &index, &keys);
    let rt_dir = rt.root.parent().unwrap_or(&rt.root).to_path_buf();
    // Separate worlds first: the biggest single tiers, so none is left running alone at the end.
    let mut jobs: Vec<Job> = keys.iter().filter(|k| dungeon_state(&rt_dir, &rt.build, k) != TierState::Current).map(|k| Job::Dungeon(k.clone())).collect();
    jobs.extend(overland_tiers(&rt, &index).into_iter().filter(|(r, t)| rt.tier_state(r, t) != TierState::Current).map(|(r, t)| Job::Overland(r, t)));
    println!(
        "prebuild: {} of {} tiers current ({} stale, {} missing); building {} on {} threads",
        before.current,
        before.total(),
        before.stale,
        before.missing,
        jobs.len(),
        threads.min(jobs.len().max(1))
    );
    let t1 = Instant::now();
    let failures = run(&jobs, threads, &rt, &cache_root);
    let build_s = t1.elapsed().as_secs_f64();
    // Judge by what is on disk now: a tier that "succeeded" without becoming current fails too.
    let after = census(&rt, &index, &keys);
    let rt_bytes = dir_bytes(&rt_dir);
    println!(
        "prebuild: {} built, {} failed, {}/{} current in {:.1} s ({:.1} s total); cache {:.2} GB ({}), home {:.2} GB",
        jobs.len() - failures.len(),
        failures.len(),
        after.current,
        after.total(),
        build_s,
        t0.elapsed().as_secs_f64(),
        gb(rt_bytes),
        rt_dir.display(),
        gb(dir_bytes(&home))
    );
    for (label, e) in &failures {
        println!("prebuild: FAILED {label}: {e}");
    }
    if after.current != after.total() {
        println!("prebuild: not current after the build: {}", after.examples.join(", "));
        return 1;
    }
    if failures.is_empty() { 0 } else { 1 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::prelude::Vec3;
    use shared::worldcol::Region;

    fn region(key: &str, kind: &str, bounds: bool, always: bool, detail: bool) -> Region {
        Region {
            key: key.into(),
            kind: kind.into(),
            always_loaded: always,
            bounds: bounds.then_some((Vec3::splat(-10.0), Vec3::splat(10.0))),
            // A variant region's tier sits under its parent (`<parent>/season_<s>`), as world.json writes it.
            detail: detail.then(|| match key.split_once('@') {
                Some((parent, s)) => PathBuf::from(format!("/w/regions/{parent}/season_{s}")),
                None => PathBuf::from(format!("/w/regions/{key}/detail")),
            }),
        }
    }

    /// The streamed set (every season's variants), the always-loaded unbounded regions (water), and
    /// nothing the server never loads: the castle shell, scheduled food, tierless or unplaced ones.
    #[test]
    fn prebuild_takes_what_the_server_can_load() {
        let regions = vec![
            region("hw_greathall", "castle_wing", true, false, true),
            region("hw_greathall@winter", "seasonal", true, false, true),
            region("shell", "shell", true, true, true),
            region("SUB_Meal_Lunch_GreatHall", "meal", true, false, true),
            region("global_water", "global", false, true, true),
            region("far_sky", "global", false, false, true),
            region("no_tier", "interior", true, false, false),
        ];
        let index = WorldIndex { dir: PathBuf::from("/w"), regions, player_start: None, origin_ue_cm: [0.0; 3] };
        let dirs: Vec<String> = overland_dirs(&index).iter().map(|d| d.to_string_lossy().replace('\\', "/")).collect();
        assert_eq!(dirs, ["/w/regions/global_water/detail", "/w/regions/hw_greathall/detail", "/w/regions/hw_greathall/season_winter"]);
    }

    #[test]
    fn jobs_default_to_every_core_and_reject_nonsense() {
        assert!(parse_jobs(&[]).unwrap() >= 1);
        assert_eq!(parse_jobs(&["--jobs".into(), "2".into()]), Ok(2));
        assert!(parse_jobs(&["--jobs".into(), "0".into()]).is_err());
        assert!(parse_jobs(&["--fast".into()]).is_err());
    }

    #[test]
    fn census_line_names_what_is_not_current() {
        let ok = Census { current: 10, dungeons_current: 2, dungeons: 2, ..Default::default() };
        assert_eq!(ok.line(), "world cache: 10/10 server tiers current; dungeons 2/2");
        let stale = Census { current: 8, stale: 1, missing: 1, dungeons_current: 0, dungeons: 1, examples: vec!["a/detail".into()] };
        assert!(stale.line().starts_with("world cache: 8/10 server tiers current, 1 stale, 1 missing; dungeons 0/1 (e.g. a/detail)"));
    }

    /// A separate world: no index = missing; an index of another format = stale; else its tier report decides.
    #[test]
    fn dungeon_state_reads_the_stored_index_only() {
        let rt = std::env::temp_dir().join(format!("openhl-prebuild-{}", std::process::id()));
        let root = rt.join("worlds").join("Cairn_Dungeon_8");
        assert_eq!(dungeon_state(&rt, "b1", "Cairn_Dungeon_8"), TierState::Missing);
        std::fs::create_dir_all(root.join("regions/dungeon/detail")).unwrap();
        let ix = |format: u32| serde_json::to_string(&hlassets::worldindex::WorldIndex { format, build: "b1".into(), ..Default::default() }).unwrap();
        std::fs::write(root.join("index.json"), ix(hlassets::worldindex::INDEX_FORMAT - 1)).unwrap();
        assert_eq!(dungeon_state(&rt, "b1", "Cairn_Dungeon_8"), TierState::Stale);
        std::fs::write(root.join("index.json"), ix(hlassets::worldindex::INDEX_FORMAT)).unwrap();
        assert_eq!(dungeon_state(&rt, "b1", "Cairn_Dungeon_8"), TierState::Missing, "no tier yet");
        let _ = std::fs::remove_dir_all(&rt);
    }
}
