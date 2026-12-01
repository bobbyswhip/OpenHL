//! M3b swimming (docs/design/M3b-movement-modes.md "next mounts"; research
//! docs/research/movement-and-npcs.md Part A.7): water volumes from each region's own
//! `water.json` (`swim_volumes`, docs/design/M2.5-water-format.md), read the same lazy way
//! `seats.rs` / `doors.rs` read their own region data. This module only *loads* them into the
//! shared [`shared::flight::WaterVolumes`] resource; entering/leaving `MoveMode::Swim` is decided
//! by `shared::flight::sense_water` in the fixed tick, identically on the server and the
//! predicting client (which fills the same resource from its own copy of the file), so a
//! teleport/spawn into water, a fall into it and a walk into it all engage swimming the same way.
//!
//! Always-loaded `global` regions (`global_water` holds every Overland lake/river, `bounds: null`)
//! have no bounds to be "near", so they are scanned as soon as their file exists — the earlier
//! `(Some(bounds), Some(dir))` guard skipped them forever, which is why no volume ever loaded
//! (worldfeat-4: SwimBot stood grounded on the lakebed). On a direct-world server the file only
//! exists once someone materialises the tier: this module now asks the world for it (RC23; before,
//! a fresh server home never had any water: render-132 part 12).

use std::collections::{HashMap, HashSet};

use avian3d::prelude::*;
use bevy::prelude::*;
use serde_json::Value;
use shared::{
    Character,
    flight::{SwimVolume, WaterVolumes},
    worldcol::aabb_dist,
};

use crate::ServerSettings;

/// Regions within this of a character have their `water.json` (if any) scanned.
const SCAN_RADIUS: f32 = 60.0;

#[derive(Resource, Default)]
pub struct SwimVolumes {
    /// Region index -> scanned already (whether or not it had a `water.json`).
    scanned: HashSet<usize>,
    /// Always-loaded regions whose missing tier was handed to the direct world to materialise (once).
    asked: HashSet<usize>,
}

pub struct SwimPlugin;

impl Plugin for SwimPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<SwimVolumes>().init_resource::<WaterVolumes>().init_resource::<FloorCommands>().add_systems(Update, (scan_water, floor_probe));
    }
}

/// Scans a region's `water.json` once its detail tier is on disk and a character is near it (or
/// at once, for an unbounded always-loaded region), mirroring `seats::scan_seats`.
pub(crate) fn scan_water(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    settings: Res<ServerSettings>,
    src: Option<Res<crate::ambient::TierSourceRes>>,
    mut sw: ResMut<SwimVolumes>,
    mut vols: ResMut<WaterVolumes>,
    chars: Query<(&Position, Option<&shared::net::PlayerWorld>), With<Character>>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 1.0;
    let Some(w) = &settings.world else { return };
    // rc156: only bodies in the Overland (`dungeons::overland_eye`).
    let eyes: Vec<Vec3> = chars.iter().filter(|(_, w)| crate::dungeons::overland_eye(*w)).map(|(p, _)| p.0).collect();
    for (i, r) in w.regions.iter().enumerate() {
        if sw.scanned.contains(&i) {
            continue;
        }
        let Some(dir) = &r.detail else { continue };
        match r.bounds {
            Some(b) => {
                if !eyes.iter().any(|e| aabb_dist(*e, b) < SCAN_RADIUS) {
                    continue;
                }
            }
            None if r.always_loaded => {}
            None => continue,
        }
        let file = dir.join("water.json");
        if !file.is_file() {
            // A bounded region without a water layer never will; an unbounded one may still be materialising.
            if r.bounds.is_some() {
                sw.scanned.insert(i);
                continue;
            }
            // RC23 (render-132 part 12): on a direct-world server nothing ever asked for the
            // always-loaded `global_water` tier (the collision loader has no bodies in it), so its
            // water.json never appeared and the server knew no water at all: a `/tp` into the
            // harbour walked the seabed on foot while the client swam. Materialise it once, off the
            // main thread; the next pass reads it.
            if let Some(src) = src.as_ref().and_then(|s| s.0.clone())
                && !dir.join("level.json").is_file()
                && sw.asked.insert(i)
            {
                let (dir, key) = (dir.clone(), r.key.clone());
                bevy::tasks::AsyncComputeTaskPool::get()
                    .spawn(async move {
                        if let Err(e) = src.ensure_tier(&dir) {
                            warn!("swim: materialising {key}: {e}");
                        }
                    })
                    .detach();
            }
            continue;
        }
        match std::fs::read_to_string(&file).map_err(|e| e.to_string()).and_then(|t| serde_json::from_str::<Value>(&t).map_err(|e| e.to_string())) {
            Ok(j) => {
                let arr3 = |v: &Value| -> Vec3 {
                    let f = |i: usize| v.get(i).and_then(Value::as_f64).map(|x| x as f32).unwrap_or(0.0);
                    Vec3::new(f(0), f(1), f(2))
                };
                // Texture-derived surface heights (more authoritative than the volume box's top,
                // which sits ~1 m above the Black Lake's visible surface), by body name.
                let surfaces: HashMap<&str, f32> = j.get("bodies").and_then(Value::as_array).into_iter().flatten().filter_map(|b| Some((b.get("name")?.as_str()?, b.get("surface_y")?.as_f64()? as f32))).collect();
                let mut n = 0;
                for v in j.get("swim_volumes").and_then(Value::as_array).into_iter().flatten() {
                    let (Some(center), Some(half_extents)) = (v.get("center"), v.get("half_extents")) else { continue };
                    let half_extents = arr3(half_extents).max(Vec3::splat(0.01));
                    let rq = v.get("rotation").and_then(Value::as_array);
                    let f = |i: usize| rq.and_then(|a| a.get(i)).and_then(Value::as_f64).map(|x| x as f32).unwrap_or(if i == 3 { 1.0 } else { 0.0 });
                    let rot = Quat::from_xyzw(f(0), f(1), f(2), f(3));
                    let rot = if rot.is_finite() && rot.length_squared() > 1e-6 { rot.normalize() } else { Quat::IDENTITY };
                    let center = arr3(center);
                    let surface_y = v.get("name").and_then(Value::as_str).and_then(|nm| surfaces.get(nm).copied()).unwrap_or(center.y + half_extents.y);
                    vols.add(SwimVolume { center, half_extents, rot, surface_y, world: None });
                    n += 1;
                }
                if n > 0 {
                    info!("swim: {n} volume(s) found in {}", r.key);
                }
            }
            Err(e) => warn!("swim: {}: {e}", file.display()),
        }
        sw.scanned.insert(i);
    }
}

/// Console lines for `/floor` (dev/verification; forwarded by `main.rs`'s console).
#[derive(Resource, Default)]
pub struct FloorCommands(pub Vec<String>);

/// `/floor <x> <z>` or `/floor <x0> <z0> <x1> <z1> <step>`: ray-casts straight down through the real
/// world colliders (loaded near a player — `/tp` one there first and let it land) from 40 m above the
/// nearest water volume's surface and prints the floor height and the water depth there
/// (`surface - floor`), so a swim test point can be picked from collision, not the baked depth map.
pub fn floor_probe(mut cmds: ResMut<FloorCommands>, vols: Res<WaterVolumes>, spatial: SpatialQuery) {
    for line in std::mem::take(&mut cmds.0) {
        let n: Vec<f32> = line.split_whitespace().skip(1).filter_map(|w| w.parse().ok()).collect();
        let pts: Vec<(f32, f32)> = match n.len() {
            2 => vec![(n[0], n[1])],
            5 if n[4] >= 0.5 => {
                let (mut v, mut x) = (vec![], n[0]);
                while x <= n[2] && v.len() < 400 {
                    let mut z = n[1];
                    while z <= n[3] && v.len() < 400 {
                        v.push((x, z));
                        z += n[4];
                    }
                    x += n[4];
                }
                v
            }
            _ => {
                println!("usage: /floor <x> <z> | /floor <x0> <z0> <x1> <z1> <step>");
                continue;
            }
        };
        for (x, z) in pts {
            let Some(vol) = vols.0.iter().find(|v| v.contains(Vec3::new(x, v.center.y, z))) else {
                println!("floor ({x:.1}, {z:.1}): not inside any swim volume");
                continue;
            };
            let from = Vec3::new(x, vol.surface_y + 40.0, z);
            match spatial.cast_ray(from, Dir3::NEG_Y, 200.0, true, &SpatialQueryFilter::default()) {
                Some(h) => {
                    let floor = from.y - h.distance;
                    println!("floor ({x:.1}, {z:.1}): ground y {floor:.2}, surface {:.2}, water depth {:.2} m", vol.surface_y, vol.surface_y - floor);
                }
                None => println!("floor ({x:.1}, {z:.1}): no collider under it (not loaded yet? /tp a player nearby first)"),
            }
        }
    }
}
