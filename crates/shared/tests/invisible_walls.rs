//! RC24 owner report: an invisible wall across the Long Gallery hallway (owner stopped at feet
//! (-23.06, -37.96, -237.95), facing -91°). Root cause: `SUB_LibraryStorage_LIGHTING:Plane9`, a
//! 10 × 22 m `/Engine/BasicShapes/Plane` light-blocker card of the Library Storage that reaches into
//! the gallery; HL has it only while the Library Storage set is streamed, our server always
//! (docs/design/asset-gaps.md, "Invisible walls"). A headless bot walks the owner's route through
//! the real tiers of the local cache, as the server builds them (`build_tier_colliders`), and once
//! more with that plane put back as a control. Skipped when no exported cache is found
//! (`OPENHL_TEST_WORLD` = a `.../rt_vN/world` dir overrides the search).
#![cfg(feature = "worldcol")]

use std::path::PathBuf;
use std::time::Duration;

use avian3d::prelude::*;
use bevy::{asset::AssetPlugin, prelude::*, time::TimeUpdateStrategy, transform::TransformPlugin};
use shared::movement::*;
use shared::worldcol::{self, MeshCache, colliders};

/// The tiers around the Long Gallery hallway (instances within 25 m of it, plus the cluster shell).
const REGIONS: &[&str] = &[
    "hwi_longgallery_int",
    "hwi_librarystorage_int",
    "hwi_library_int",
    "hwi_libraryairlocks_int",
    "hwi_libraryrestricted_int",
    "hwi_centralhall_int",
    "hwi_belltowers_int",
    "hwi_belltowersupper_int",
    "hwi_northhall_int",
    "hwi_schooldungeon_int",
    "hwi_viaductentrance_int",
    "hw_cluster_c",
];

/// The owner's route (client log 22:07:10, feet): jogging NE down the gallery, through the spot.
const START_FEET: Vec3 = Vec3::new(-32.72, -38.0, -244.07);
const DIR: Vec2 = Vec2::new(0.883, 0.469);
/// The spot the owner was stopped at (server: (-23.1, -38.0, -237.9)).
const OWNER_FEET: Vec3 = Vec3::new(-23.06, -37.96, -237.95);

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
            if w.join("regions").join("hwi_librarystorage_int").join("detail").join("level.json").is_file() && best.as_ref().is_none_or(|(b, _)| v > *b) {
                best = Some((v, w));
            }
        }
    }
    best.map(|(_, w)| w)
}

fn app() -> App {
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, AssetPlugin::default(), TransformPlugin, PhysicsPlugins::default(), MovementPlugin))
        .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f64(1.0 / TICK_HZ)));
    app.init_asset::<Mesh>();
    app.finish();
    app.cleanup();
    app
}

/// Spawns every collider of the hallway's tiers (blockers on their own layers, as the server).
/// Returns (bodies, gated / light-card drops reported by the tiers).
fn spawn_world(app: &mut App, world: &std::path::Path) -> (usize, usize) {
    let mut cache = MeshCache::default();
    let (mut bodies, mut gated) = (0, 0);
    for r in REGIONS {
        let dir = world.join("regions").join(r).join("detail");
        if !dir.join("level.json").is_file() {
            eprintln!("{r}: not in this cache");
            continue;
        }
        let (cols, st) = worldcol::build_tier_colliders(&dir, &mut cache).unwrap_or_else(|e| panic!("{r}: {e}"));
        let first_blocker = st.first_blocker(cols.len());
        eprintln!("{r}: {} bodies, {} blockers, {} gated / light cards dropped", cols.len(), st.blockers, st.gated);
        gated += st.gated;
        for (k, (c, tf)) in cols.into_iter().enumerate() {
            let mut e = app.world_mut().spawn((RigidBody::Static, c, tf));
            if k >= first_blocker {
                e.insert(colliders::blocker_layers(LayerMask::DEFAULT.0));
            }
            bodies += 1;
        }
    }
    (bodies, gated)
}

/// The Library Storage's `Plane9` light card exactly as a pre-fix build collided it.
fn plane9(world: &std::path::Path) -> (Collider, Transform) {
    let lj: serde_json::Value = serde_json::from_slice(&std::fs::read(world.join("regions/hwi_librarystorage_int/detail/level.json")).unwrap()).unwrap();
    let rec = lj["instances"].as_array().unwrap().iter().find(|i| i["source"] == "SUB_LibraryStorage_LIGHTING:Plane9.StaticMeshComponent0").expect("Plane9 in the cache");
    let t: Vec<f32> = rec["transforms"][0].as_array().unwrap().iter().map(|x| x.as_f64().unwrap() as f32).collect();
    let tf = worldcol::parse_tf(&t).unwrap();
    let side: serde_json::Value = serde_json::from_slice(&std::fs::read(world.join("meshes/Plane.json")).unwrap()).unwrap();
    let shapes: Vec<colliders::Shape> = side["collision"]["shapes"].as_array().unwrap().iter().map(|s| colliders::Shape::parse(s).unwrap()).collect();
    let (c, _) = colliders::build(&shapes, tf.scale);
    (c.expect("plane collider"), Transform { translation: tf.translation, rotation: tf.rotation, scale: Vec3::ONE })
}

/// Jogs the bot along the owner's route for `secs`; returns its feet track.
fn walk(app: &mut App, secs: f32) -> Vec<Vec3> {
    let p = app.world_mut().spawn((Character, Transform::from_translation(START_FEET + Vec3::Y * FLOAT_HEIGHT))).id();
    // Settle on the gallery floor, then jog along the route (yaw: forward = (-sin, -cos)).
    let yaw = (-DIR.x).atan2(-DIR.y);
    let mut track = vec![];
    for i in 0..(secs * TICK_HZ as f32).round() as usize {
        let input = if i < 30 { PlayerInput::default() } else { PlayerInput { move_dir: Vec2::Y, yaw, ..default() } };
        *app.world_mut().get_mut::<PlayerInput>(p).unwrap() = input;
        app.update();
        track.push(app.world().get::<Position>(p).unwrap().0 - Vec3::Y * FLOAT_HEIGHT);
    }
    track
}

/// Progress along the route past the owner's spot (m; negative = short of it).
fn past_owner(feet: Vec3) -> f32 {
    Vec2::new(feet.x - OWNER_FEET.x, feet.z - OWNER_FEET.z).dot(DIR)
}

#[test]
fn long_gallery_owner_spot_is_clear() {
    let Some(world) = world_dir() else {
        eprintln!("no exported world cache: skipped");
        return;
    };
    eprintln!("world: {}", world.display());
    // The fix: the hallway is open (the bot jogs well past the owner's spot, on the floor).
    let mut a = app();
    let (bodies, gated) = spawn_world(&mut a, &world);
    assert!(bodies > 1000, "only {bodies} bodies: the hallway's tiers are missing");
    let track = walk(&mut a, 4.5);
    let end = *track.last().unwrap();
    eprintln!("fixed: end feet {end:?}, {:.2} m past the owner's spot", past_owner(end));
    assert!(past_owner(end) > 5.0, "stopped in the Long Gallery at {end:?} ({:.2} m past the owner's spot)", past_owner(end));
    assert!((end.y - OWNER_FEET.y).abs() < 1.5, "left the gallery floor: {end:?}");
    // A pre-rules (GATHER_VERSION 3) cache still holds the light card as a collider: the loader
    // dropped it. Newer exports keep the record with `"collision": false` (dropped at export, so
    // there is nothing left for the loader to gate; RC51 found the owner's re-exported cache so).
    let lj: serde_json::Value = serde_json::from_slice(&std::fs::read(world.join("regions/hwi_librarystorage_int/detail/level.json")).unwrap()).unwrap();
    let card_collides = lj["instances"].as_array().into_iter().flatten().any(|i| {
        i["source"].as_str().is_some_and(|s| s.starts_with("SUB_LibraryStorage_LIGHTING:Plane9")) && i["collision"].as_bool() != Some(false)
    });
    if card_collides {
        assert!(gated > 0, "the light card was not dropped");
    }
    // Control: with the plane back the bot stops where the owner stopped (capsule radius in front
    // of it), so the walk above exercises the wall.
    let mut b = app();
    spawn_world(&mut b, &world);
    let (c, tf) = plane9(&world);
    b.world_mut().spawn((RigidBody::Static, c, tf));
    let track = walk(&mut b, 4.5);
    let end = *track.last().unwrap();
    eprintln!("control (Plane9 collided): end feet {end:?}, {:.2} m past the owner's spot", past_owner(end));
    assert!(past_owner(end) < 1.5, "the control walk passed the light card: {end:?}");
}
