//! Stage-6 capsule survey (rc95 plan; `#[ignore]`d — run by hand): over the real castle / Hogsmeade
//! collision tiers of the local cache (built as the server builds them), every floor point on a 0.5 m grid
//! where our 0.35 m capsule stands free but HL's 0.42 m one does not. Clustered into 2 m cells and printed
//! worst first (`SURVEY` rows): the passages a switch to 0.42 would narrow or close. HL authored its levels
//! for 0.42, so a cell here is either our converted collision being tighter than HL's (a bug to fix before
//! switching) or a gap HL meant to block (one 0.35 lets players squeeze through).
//!
//! Run: `cargo test -p shared --features worldcol --test capsule_survey -- --ignored --nocapture`
//! (`OPENHL_TEST_WORLD` = a `.../rt_vN/world` dir overrides the cache search; `OPENHL_SURVEY_REGIONS` =
//! comma-separated tier keys overrides the list below). Server-side collision only: no window, no GPU.
#![cfg(feature = "worldcol")]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use avian3d::prelude::*;
use bevy::{asset::AssetPlugin, ecs::system::RunSystemOnce, prelude::*, time::TimeUpdateStrategy, transform::TransformPlugin};
use shared::movement::*;
use shared::worldcol::{self, MeshCache, colliders};

/// The busiest player spaces: castle halls, corridors, staircases, common rooms, Hogsmeade's streets.
const REGIONS: &[&str] = &[
    "hwi_centralhall_int",
    "hwi_greathall_int",
    "hwi_grandstaircase_int",
    "hwi_longgallery_int",
    "hwi_library_int",
    "hwi_northhall_int",
    "hwi_southwing_int",
    "hwi_transfigurationcourtyard_int",
    "hwi_defenceagainstthedarkarts_int",
    "hwi_viaductentrance_int",
    "hw_cluster_c",
    "hm_cluster_a",
    "hm_cluster_b",
];

/// Grid step (m) and cell size for clustering (m).
const STEP: f32 = 0.5;
const CELL: f32 = 2.0;
const HL_RADIUS: f32 = 0.42;

fn world_dir() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("OPENHL_TEST_WORLD") {
        return Some(PathBuf::from(p));
    }
    let base = PathBuf::from(std::env::var("LOCALAPPDATA").ok()?).join("OpenHL").join("cache");
    let mut best: Option<(u32, PathBuf)> = None;
    for build in std::fs::read_dir(base).ok()?.flatten() {
        for rt in std::fs::read_dir(build.path()).into_iter().flatten().flatten() {
            let name = rt.file_name().to_string_lossy().to_string();
            let Some(v) = name.strip_prefix("rt_v").and_then(|v| v.parse::<u32>().ok()) else { continue };
            let w = rt.path().join("world");
            if w.join("regions").is_dir() && best.as_ref().is_none_or(|(b, _)| v > *b) {
                best = Some((v, w));
            }
        }
    }
    best.map(|(_, w)| w)
}

fn app() -> App {
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, AssetPlugin::default(), TransformPlugin, PhysicsPlugins::default()))
        .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f64(1.0 / TICK_HZ)));
    app.init_asset::<Mesh>();
    app.finish();
    app.cleanup();
    app
}

/// Spawns one tier's colliders (blockers on their own layers, as the server) and returns their bounds.
fn spawn_tier(app: &mut App, dir: &std::path::Path, cache: &mut MeshCache) -> Option<(Vec3, Vec3)> {
    let (cols, st) = worldcol::build_tier_colliders(dir, cache).ok()?;
    let first_blocker = st.first_blocker(cols.len());
    let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
    for (k, (c, tf)) in cols.into_iter().enumerate() {
        let aabb = c.aabb(tf.translation, tf.rotation);
        lo = lo.min(aabb.min);
        hi = hi.max(aabb.max);
        let mut e = app.world_mut().spawn((RigidBody::Static, c, tf));
        if k >= first_blocker {
            e.insert(colliders::blocker_layers(LayerMask::DEFAULT.0));
        }
    }
    (lo.x < hi.x).then_some((lo, hi))
}

fn capsule(r: f32) -> Collider {
    Collider::capsule(r, COLLIDER_HEIGHT - 2.0 * r)
}

#[test]
#[ignore = "survey: run by hand over the local cache (minutes)"]
fn capsule_radius_gap_census() {
    let Some(world) = world_dir() else {
        eprintln!("no exported world cache found; set OPENHL_TEST_WORLD");
        return;
    };
    let regions: Vec<String> = std::env::var("OPENHL_SURVEY_REGIONS").map(|s| s.split(',').map(str::to_owned).collect()).unwrap_or_else(|_| REGIONS.iter().map(|s| s.to_string()).collect());
    let mut total: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    for r in &regions {
        let dir = world.join("regions").join(r).join("detail");
        if !dir.join("level.json").is_file() {
            eprintln!("{r}: not in this cache");
            continue;
        }
        let mut app = app();
        let mut cache = MeshCache::default();
        let Some((lo, hi)) = spawn_tier(&mut app, &dir, &mut cache) else { continue };
        app.update();
        let r_name = r.clone();
        let rows = app
            .world_mut()
            .run_system_once(move |spatial: SpatialQuery| {
                let filter = SpatialQueryFilter::default();
                let ignore = |_: Entity| false;
                let (small, big) = (capsule(CAPSULE_RADIUS), capsule(HL_RADIUS));
                let free = |shape: &Collider, feet: Vec3| spatial.shape_intersections(shape, feet + Vec3::Y * FLOAT_HEIGHT, Quat::IDENTITY, &filter).is_empty();
                let mut cells: BTreeMap<(i32, i32, i32), usize> = BTreeMap::new();
                let (mut standable, mut narrowed) = (0usize, 0usize);
                let (nx, nz) = (((hi.x - lo.x) / STEP) as i32, ((hi.z - lo.z) / STEP) as i32);
                for ix in 0..=nx {
                    for iz in 0..=nz {
                        let (x, z) = (lo.x + ix as f32 * STEP, lo.z + iz as f32 * STEP);
                        for y in worldcol::column_floors_in(&spatial, &filter, &ignore, x, z, hi.y, lo.y) {
                            let feet = Vec3::new(x, y + 0.02, z);
                            if !free(&small, feet) {
                                continue;
                            }
                            standable += 1;
                            if !free(&big, feet) {
                                narrowed += 1;
                                *cells.entry(((x / CELL).floor() as i32, (y / CELL).floor() as i32, (z / CELL).floor() as i32)).or_default() += 1;
                            }
                        }
                    }
                }
                let mut worst: Vec<_> = cells.into_iter().collect();
                worst.sort_by_key(|a| std::cmp::Reverse(a.1));
                for ((cx, cy, cz), n) in worst.iter().take(25) {
                    println!("SURVEY {r_name}: cell ({:.0}, {:.0}, {:.0}) m: {n} grid points free at 0.35 but blocked at 0.42", *cx as f32 * CELL, *cy as f32 * CELL, *cz as f32 * CELL);
                }
                (standable, narrowed)
            })
            .expect("survey system");
        println!("SURVEY {r}: {} standable points at 0.35 m, {} ({:.1} %) blocked at 0.42 m", rows.0, rows.1, 100.0 * rows.1 as f32 / rows.0.max(1) as f32);
        total.insert(r.clone(), rows);
    }
    let (s, n) = total.values().fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
    println!("SURVEY total: {s} standable, {n} ({:.1} %) narrowed by 0.42 m", 100.0 * n as f32 / s.max(1) as f32);
}
