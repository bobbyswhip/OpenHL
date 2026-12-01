//! rc89 owner report at the HN_AU moon bridge (feet (-97.7, -47.5, -772.7)): "the bridge collision
//! box is not where the model mesh is making an invisible barrier in the sky you can walk on and the
//! bridge makes you fall through to the river below". Regression over the real tiers of the local
//! cache, built exactly as the server builds them (`build_tier_colliders`; the client shares the
//! rules, `colliders::scale_trimesh` and `gates::record_never_collides`):
//! - the owner's walk: no floor 4-5 m over the forest path any more (the VT path ribbon
//!   `SM_HN_AU_BP_OL_Forest_VirtualTexturingPath_01_Merged` the owner stood on at y -41.5 / -40.6);
//! - the audit's worst transform cases: every mirrored trimesh instance of the Sanctum collides
//!   inside the mesh it draws (they were up to 17 m off);
//! - with a v6 cache (`GATHER_VERSION` 6): the moon bridge's deck collides where it is drawn.
//!
//! Skipped when no cache with these tiers is found (`OPENHL_TEST_WORLD` = a `.../world` dir).
#![cfg(feature = "worldcol")]

use std::path::{Path, PathBuf};

use avian3d::prelude::*;
use bevy::prelude::*;
use serde_json::Value;
use shared::worldcol::{MeshCache, build_tier_colliders, mesh_proxy, parse_tf, place_proxy};

fn world_dir(region: &str) -> Option<PathBuf> {
    let has = |w: &Path| w.join("regions").join(region).join("detail").join("level.json").is_file();
    if let Ok(p) = std::env::var("OPENHL_TEST_WORLD") {
        return Some(PathBuf::from(p)).filter(|w| has(w));
    }
    // The newest cache holding the region (older builds' caches sit beside it, in other frames).
    let base = PathBuf::from(std::env::var("LOCALAPPDATA").ok()?).join("OpenHL").join("cache");
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for build in std::fs::read_dir(base).ok()?.flatten() {
        for rt in std::fs::read_dir(build.path()).into_iter().flatten().flatten() {
            let w = rt.path().join("world");
            if !has(&w) {
                continue;
            }
            let t = std::fs::metadata(w.join("world.json")).and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
            if best.as_ref().is_none_or(|(b, _)| t > *b) {
                best = Some((t, w));
            }
        }
    }
    best.map(|(_, w)| w)
}

fn tier(world: &Path, region: &str) -> PathBuf {
    world.join("regions").join(region).join("detail")
}

/// Highest surface under (x, z) facing more up than sideways (the bank by the bridge is ~60°),
/// cast from `top`.
fn floor(cols: &[(Collider, Transform)], x: f32, z: f32, top: f32) -> Option<f32> {
    let o = Vec3::new(x, top, z);
    cols.iter()
        .filter_map(|(c, t)| c.cast_ray(t.translation, t.rotation, o, Vec3::NEG_Y, 40.0, false).filter(|h| h.1.y > 0.3).map(|h| top - h.0))
        .max_by(|a, b| a.total_cmp(b))
}

/// The owner's walk from the broom landing to the bridge (client log 15:48:35-41): feet held at
/// y -41.0..-40.6 over ground at -46.4..-44.8 by the ribbon. Now the floor there is the ground.
#[test]
fn no_walkable_sheet_over_the_forest_path() {
    let Some(world) = world_dir("ol_hn_au") else {
        eprintln!("no cache with ol_hn_au: skipped");
        return;
    };
    let mut cache = MeshCache::default();
    let (cols, st) = build_tier_colliders(&tier(&world, "ol_hn_au"), &mut cache).expect("ol_hn_au");
    assert!(st.bodies > 100, "ol_hn_au built {} bodies", st.bodies);
    // (x, z, owner's feet y over the ribbon).
    for (x, z, owner_y) in [(-104.82, -773.54, -41.04), (-102.46, -780.51, -40.54), (-99.17, -783.34, -40.56), (-97.76, -785.19, -40.58)] {
        let f = floor(&cols, x, z, owner_y + 3.0).expect("ground under the path");
        assert!(f < owner_y - 2.5, "floor at ({x}, {z}) is {f:.2}: the ribbon still collides (owner stood at {owner_y})");
    }
}

/// The audit's worst placement cases: the Sanctum antechamber's mirrored floor, stairs and wall
/// ornaments (scale with a negative axis) — every mirrored trimesh instance of the tier collides
/// within 0.5 m of its drawn mesh (they were up to 17.3 m off: avian's bake took `scale.abs()`).
#[test]
fn mirrored_trimeshes_collide_where_they_draw() {
    let Some(world) = world_dir("hwi_sanctum_int") else {
        eprintln!("no cache with hwi_sanctum_int: skipped");
        return;
    };
    let dir = tier(&world, "hwi_sanctum_int");
    let lj: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("level.json")).unwrap()).unwrap();
    let asset = dir.join(lj["asset_root"].as_str().unwrap_or("."));
    let (mut checked, mut worst, mut left_out) = (0, (0.0f32, String::new()), 0);
    for inst in lj["instances"].as_array().unwrap() {
        if !inst["collision"].as_bool().unwrap_or(true) {
            continue;
        }
        let m = &lj["meshes"][inst["mesh"].as_str().unwrap()];
        let (Some(glb), Some(side)) = (m["glb"].as_str(), m["sidecar"].as_str()) else { continue };
        let sv: Value = serde_json::from_str(&std::fs::read_to_string(asset.join(side)).unwrap()).unwrap();
        if !sv["collision"]["use_trimesh"].as_bool().unwrap_or(false) || !sv["collision"]["shapes"].as_array().is_none_or(Vec::is_empty) {
            continue;
        }
        let b = |k: &str| {
            let a: Vec<f32> = sv["bounds"][k].as_array().unwrap().iter().map(|x| x.as_f64().unwrap() as f32).collect();
            Vec3::new(a[0], a[1], a[2])
        };
        let (lo, hi) = (b("min"), b("max"));
        let Some(proxy) = mesh_proxy(&asset.join(side), &asset.join(glb), None) else {
            // rc179: a mesh HL gives no simple collision (`body: no_simple`, a GATHER_VERSION 8 cache) collides nowhere.
            if sv["collision"]["body"] == "no_simple" {
                left_out += inst["transforms"].as_array().unwrap().iter().filter(|t| t.as_array().is_some_and(|a| a.iter().skip(7).any(|x| x.as_f64().is_some_and(|s| s < 0.0)))).count();
            }
            continue;
        };
        for t in inst["transforms"].as_array().unwrap() {
            let f: Vec<f32> = t.as_array().unwrap().iter().map(|x| x.as_f64().unwrap() as f32).collect();
            let tf = parse_tf(&f).unwrap();
            if tf.scale.min_element() >= 0.0 {
                continue;
            }
            let (col, rigid) = place_proxy(&proxy, tf).unwrap();
            let a = col.aabb(rigid.translation, rigid.rotation);
            let m4 = tf.to_matrix();
            let (mut rmin, mut rmax) = (Vec3::MAX, Vec3::MIN);
            for i in 0..8 {
                let p = Vec3::new(if i & 1 == 0 { lo.x } else { hi.x }, if i & 2 == 0 { lo.y } else { hi.y }, if i & 4 == 0 { lo.z } else { hi.z });
                let w = m4.transform_point3(p);
                rmin = rmin.min(w);
                rmax = rmax.max(w);
            }
            let over = (a.max - rmax).max(rmin - a.min).max_element();
            checked += 1;
            if over > worst.0 {
                worst = (over, inst["source"].as_str().unwrap_or("").to_owned());
            }
        }
    }
    assert!(checked + left_out >= 5, "only {checked} mirrored trimesh instances found ({left_out} instances of meshes without simple collision left out)");
    assert!(worst.0 < 0.5, "{checked} mirrored trimeshes; worst {:.2} m past its mesh: {}", worst.0, worst.1);
}

/// The moon bridge's walkable deck: HL's 19 hidden `Cube` instances (`HISM_19Cube`), kept as
/// collision from `GATHER_VERSION` 6. Where the deck is drawn (y -43.9..-43.3 over the gully) the
/// floor is the deck, not the river bed 4 m below. A v5 tier (cubes dropped) is reported, not failed.
#[test]
fn moon_bridge_deck_collides_where_drawn() {
    let Some(world) = world_dir("olf_hn_au_feature_moonbridge_01") else {
        eprintln!("no cache with the moon bridge: skipped");
        return;
    };
    let dir = tier(&world, "olf_hn_au_feature_moonbridge_01");
    let rep: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("tier_report.json")).unwrap_or_default()).unwrap_or(Value::Null);
    if rep["gather_version"].as_u64().unwrap_or(0) < 6 {
        eprintln!("moon bridge tier is gather v{} (pre-rc89): skipped", rep["gather_version"]);
        return;
    }
    let mut cache = MeshCache::default();
    let (mut cols, _) = build_tier_colliders(&dir, &mut cache).expect("moon bridge");
    cols.extend(build_tier_colliders(&tier(&world, "ol_hn_au"), &mut cache).map(|c| c.0).unwrap_or_default());
    // Over the gully (the owner dropped through at (-94.75, -786.42) to the river at -48.0).
    for (x, z) in [(-96.5, -786.0), (-94.75, -786.42), (-93.5, -788.5)] {
        let f = floor(&cols, x, z, -40.0).expect("a floor");
        assert!(f > -44.6 && f < -43.0, "floor at ({x}, {z}) is {f:.2}: not the deck");
    }
}
