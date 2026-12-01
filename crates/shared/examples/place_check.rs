//! Dev-only: where does a server-driven placement (`/tp`, Floo, dungeon arrival) put a body, on
//! the real collision? (render-128: the Herbology dungeon arrival on a beam 4.4 m over the floor,
//! a `/tp` released standing on the Great Hall's invisible table blocker.)
//!
//! ```text
//! cargo run --release -p shared --features worldcol --example place_check -- <world dir | tier dir> x y z [x y z ...]
//! ```
//! A tier dir (one with `level.json`, e.g. a dungeon's `worlds/<key>/regions/dungeon/detail`) is
//! built alone; a world dir builds every region within 40 m of each point, as the server does.
//! Per point it prints the column's walkable floors, then mirrors the server's release
//! (`transit::release_held`): the near probe (2 m over the feet, 12 m down), the landing-floor
//! preference ([`landing_floor`]) and the capsule clearance ([`clear_feet`]), and says whether the
//! final pose is clear and supported.

use std::{collections::HashMap, path::Path, time::Duration};

use avian3d::prelude::*;
use bevy::{asset::AssetPlugin, ecs::system::RunSystemOnce, prelude::*, time::TimeUpdateStrategy, transform::TransformPlugin};
use shared::worldcol::*;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 5 || (args.len() - 2) % 3 != 0 {
        eprintln!("usage: place_check <world dir | tier dir> x y z [x y z ...]");
        std::process::exit(2);
    }
    let dir = Path::new(&args[1]);
    let pts: Vec<Vec3> = args[2..].chunks(3).map(|c| Vec3::new(c[0].parse().unwrap(), c[1].parse().unwrap(), c[2].parse().unwrap())).collect();
    let mut cache = MeshCache::default();
    let mut cols: Vec<(Collider, Transform)> = vec![];
    if dir.join("level.json").is_file() {
        cols = build_tier_colliders(dir, &mut cache).unwrap_or_else(|e| panic!("{e}")).0;
    } else {
        let world = WorldIndex::load(dir).unwrap_or_else(|e| panic!("{e}"));
        let mut built: HashMap<std::path::PathBuf, ()> = HashMap::new();
        for r in world.regions.iter().filter(|r| !r.is_backdrop() && !is_season_variant(&r.kind) && !r.is_scheduled_food()) {
            let (Some(d), Some(b)) = (&r.detail, r.bounds) else { continue };
            if !pts.iter().any(|p| aabb_dist(*p, b) <= 40.0) || !d.join("level.json").is_file() || built.insert(d.clone(), ()).is_some() {
                continue;
            }
            cols.extend(build_tier_colliders(d, &mut cache).unwrap_or_default().0);
        }
    }
    println!("place_check: {} colliders", cols.len());
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, AssetPlugin::default(), TransformPlugin, PhysicsPlugins::default()))
        .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f64(1.0 / 60.0)));
    app.init_asset::<Mesh>();
    app.finish();
    app.cleanup();
    for (c, tf) in cols {
        app.world_mut().spawn((RigidBody::Static, c, tf));
    }
    for _ in 0..4 {
        app.update();
    }
    for feet in pts {
        let out = app
            .world_mut()
            .run_system_once(move |s: SpatialQuery| {
                let f = SpatialQueryFilter::default();
                let none = |_: Entity| false;
                let mut lines = vec![];
                let column = column_floors_in(&s, &f, &none, feet.x, feet.z, feet.y + 6.0, feet.y - 6.0);
                lines.push(format!("  column floors (asked y +-6 m): {:?}", column.iter().map(|y| (y * 100.0).round() / 100.0).collect::<Vec<_>>()));
                // Every surface the column crosses (y, normal y; 0 m = the ray started inside).
                let mut raw = vec![];
                let mut y = feet.y + 6.0;
                for _ in 0..16 {
                    let Some(h) = s.cast_ray(Vec3::new(feet.x, y, feet.z), Dir3::NEG_Y, (y - feet.y + 6.0).max(0.0), false, &f) else { break };
                    raw.push(format!("{:.2}/{:.2}", y - h.distance, h.normal.y));
                    y -= h.distance + 0.02;
                }
                lines.push(format!("  surfaces (y/normal.y): {}", raw.join(" ")));
                // The release's near probe (transit::release_held).
                let probe = feet + Vec3::Y * 2.0;
                let mut hit = s.cast_ray(probe, Dir3::NEG_Y, 12.0, true, &f).map(|h| h.distance);
                let old = hit.map(|d| probe.y - d);
                let near = column_floors_in(&s, &f, &none, feet.x, feet.z, probe.y, feet.y - 4.0);
                if hit.is_some_and(|d| d <= 1e-4) {
                    hit = Some(probe.y - landing_floor(&near, feet.y).unwrap_or(feet.y));
                } else if let Some(d) = hit
                    && probe.y - d > feet.y + LANDING_STEP_M
                    && let Some(y) = landing_floor(&near, feet.y).filter(|&y| y <= feet.y + LANDING_STEP_M)
                {
                    hit = Some(probe.y - y);
                }
                let Some(d) = hit else {
                    lines.push("  near probe: nothing within 12 m (the release's far probes take over)".into());
                    return lines;
                };
                let landing = Vec3::new(feet.x, probe.y - d, feet.z);
                lines.push(format!("  near probe surface y {:.2}; landing y {:.2}", old.unwrap_or(f32::NAN), landing.y));
                let fin = match clear_feet(&s, &f, &none, landing, CLEAR_SEARCH_RADIUS_M) {
                    Placement::Clear => landing,
                    Placement::Moved { feet: to, dist, tried } => {
                        lines.push(format!("  blocked -> moved {dist:.2} m to ({:.2}, {:.2}, {:.2}) ({tried} tried)", to.x, to.y, to.z));
                        to
                    }
                    Placement::NoneFound { tried } => {
                        lines.push(format!("  blocked, nothing clear within {CLEAR_SEARCH_RADIUS_M} m ({tried} tried)"));
                        landing
                    }
                };
                lines.push(format!(
                    "  final ({:.2}, {:.2}, {:.2}): capsule {}, footprint {}",
                    fin.x,
                    fin.y,
                    fin.z,
                    if capsule_blocked(&s, &f, &none, fin) { "BLOCKED" } else { "clear" },
                    if supported(&s, &f, &none, fin) { "supported" } else { "UNSUPPORTED" }
                ));
                lines
            })
            .expect("spatial query");
        println!("\n== ({:.2}, {:.2}, {:.2})", feet.x, feet.y, feet.z);
        for l in out {
            println!("{l}");
        }
    }
}
