//! rc179: the Hufflepuff common room's barrel entrance (`SUB_HufflepuffBasement_Int:BP_HufflepuffEntrance_2`) is
//! walkable end to end, both ways, on the server's own collision build (`build_tier_colliders`, rules shared with the
//! client). It was sealed by two vertical render triangles of `SUB_SealedDoor_INT:SM_HW_SD_SealedDoor_Ceiling_1` (the
//! neighbouring tier) crossing the tunnel: HL's BodySetup for that mesh has no simple collision, so HL's pawn never meets
//! it, and `colliders::no_simple_collision` now leaves its trimesh fallback out. The barrel's own collision
//! (`SM_HW_HB_Barrel_Entrance`: 10 boxes and a convex ramp, `BlockAll` in the Blueprint) is the tunnel's floor and walls
//! and stays.
//!
//! Needs a GATHER_VERSION 8 cache (sidecars with `collision.body`); skipped otherwise (`OPENHL_TEST_WORLD` = a
//! `.../world` dir).
#![cfg(feature = "worldcol")]

use std::path::{Path, PathBuf};

use avian3d::collision::collider::contact_query::{intersection_test, time_of_impact};
use avian3d::prelude::*;
use bevy::prelude::*;
use shared::worldcol::{MeshCache, aabb_dist, build_tier_colliders, standing_blocked_by};

const REGIONS: [&str; 2] = ["hwi_hufflepuffbasement_int", "hwi_sealeddoor_int"];

fn world_dir() -> Option<PathBuf> {
    let has = |w: &Path| REGIONS.iter().all(|r| w.join("regions").join(r).join("detail").join("level.json").is_file());
    let v8 = |w: &Path| {
        std::fs::read_to_string(w.join("meshes").join("SM_HW_SD_SealedDoor_Ceiling.json")).ok().and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok()).is_some_and(|v| v.pointer("/collision/body").is_some())
    };
    if let Ok(p) = std::env::var("OPENHL_TEST_WORLD") {
        return Some(PathBuf::from(p)).filter(|w| has(w) && v8(w));
    }
    let base = PathBuf::from(std::env::var("LOCALAPPDATA").ok()?).join("OpenHL").join("cache");
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for build in std::fs::read_dir(base).ok()?.flatten() {
        for rt in std::fs::read_dir(build.path()).into_iter().flatten().flatten() {
            let w = rt.path().join("world");
            if !has(&w) || !v8(&w) {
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

/// The walk through the barrel (feet, from the basement floor up the barrel's ramp, along the tunnel and down into the
/// common room), measured on the floor the audit found (`passage_audit` route, rc179 notes).
const ROUTE: [[f32; 3]; 22] = [
    [96.3, -7.955, -86.0],
    [96.3, -7.985, -84.1],
    [96.3, -7.813, -83.93],
    [96.3, -7.621, -83.72],
    [96.3, -7.352, -83.3],
    [96.3, -7.071, -82.89],
    [96.3, -6.99, -82.68],
    [96.3, -7.0, -80.4],
    [96.55, -6.972, -80.2],
    [96.55, -6.817, -78.0],
    [96.55, -6.805, -77.6],
    [96.68, -6.807, -77.2],
    [96.8, -6.825, -76.97],
    [97.05, -6.911, -76.5],
    [97.2, -7.023, -76.0],
    [97.42, -7.243, -75.0],
    [97.55, -7.465, -74.0],
    [97.6, -7.5, -73.5],
    [97.4, -7.512, -72.67],
    [97.25, -7.764, -72.04],
    [97.2, -7.956, -71.83],
    [97.0, -7.939, -71.0],
];

/// Whether the standing body (with the controller's ledge rest) fits at `feet`.
fn blocked(cols: &[(Collider, Transform)], feet: Vec3) -> bool {
    standing_blocked_by(
        feet,
        |disc, from, max| {
            cols.iter()
                .filter_map(|(c, tf)| time_of_impact(disc, from, Quat::IDENTITY, Vec3::NEG_Y, c, tf.translation, tf.rotation, Vec3::ZERO, max).ok().flatten())
                .map(|t| t.time_of_impact)
                .min_by(f32::total_cmp)
        },
        |shape, centre| cols.iter().any(|(c, tf)| intersection_test(shape, centre, Quat::IDENTITY, c, tf.translation, tf.rotation).unwrap_or(false)),
    )
}

/// The floor under `p` (rest disc cast down 1 m from 0.3 m above).
fn floor(cols: &[(Collider, Transform)], p: Vec3) -> Option<f32> {
    let disc = Collider::cylinder(shared::movement::sensor_radius(shared::movement::CAPSULE_RADIUS), 0.0);
    let from = p + Vec3::Y * 0.3;
    cols.iter()
        .filter_map(|(c, tf)| time_of_impact(&disc, from, Quat::IDENTITY, Vec3::NEG_Y, c, tf.translation, tf.rotation, Vec3::ZERO, 1.3).ok().flatten())
        .map(|t| from.y - t.time_of_impact)
        .max_by(f32::total_cmp)
}

#[test]
fn hufflepuff_barrel_tunnel_is_walkable_both_ways() {
    let Some(world) = world_dir() else {
        eprintln!("no GATHER_VERSION 8 cache with the Hufflepuff basement: skipped");
        return;
    };
    let mut cache = MeshCache::default();
    let mut cols = vec![];
    for r in REGIONS {
        let (c, _) = build_tier_colliders(&world.join("regions").join(r).join("detail"), &mut cache).expect(r);
        cols.extend(c);
    }
    // Only what is near the tunnel (the test stays quick).
    let cols: Vec<(Collider, Transform)> = cols
        .into_iter()
        .filter(|(c, tf)| {
            let a = c.aabb(tf.translation, tf.rotation);
            aabb_dist(Vec3::new(96.6, -7.2, -78.5), (a.min, a.max)) < 14.0
        })
        .collect();
    let pts: Vec<Vec3> = ROUTE.iter().map(|p| Vec3::from_array(*p)).collect();
    let mut stops = vec![];
    for (name, path) in [("in", pts.clone()), ("out", pts.iter().rev().copied().collect::<Vec<_>>())] {
        for seg in path.windows(2) {
            let n = (seg[0].distance(seg[1]) / 0.05).ceil().max(1.0) as usize;
            for k in 0..=n {
                let feet = seg[0].lerp(seg[1], k as f32 / n as f32);
                if blocked(&cols, feet) {
                    stops.push(format!("{name} {feet:.2}"));
                }
            }
        }
    }
    assert!(stops.is_empty(), "{} blocked samples, first {:?}", stops.len(), stops.first());
    // The barrel's ramp and tunnel floor hold the body up (its own collision stays).
    for p in [[96.3, -7.352, -83.3], [96.3, -7.0, -81.0], [96.55, -6.9, -79.0]] {
        let p = Vec3::from_array(p);
        let f = floor(&cols, p).unwrap_or(f32::NAN);
        assert!((f - p.y).abs() < 0.06, "floor under {p:.2} is {f:.3}: the barrel's ramp / tunnel floor is gone");
    }
}
