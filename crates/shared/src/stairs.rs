//! The Grand Staircase's flying-stair collision, one implementation for the server and headless
//! clients (docs/design/ambient-life.md "Grand Staircase").
//!
//! - [`read_staircases_from`]: a region's `objects.json` → each `BP_FlyingStairManager`'s trigger,
//!   sections and walkable `_COL` proxies (sidecar shapes, else the glb's trimesh).
//! - [`StairDefs`]: the managers loaded so far, per region. The server fills it from its parsed
//!   objects cache (`server::ambient`); a headless bot from [`StairLoaderPlugin`].
//! - [`StairCollisionPlugin`]: spawns / despawns each manager's proxies from its replicated
//!   [`StairPhase`] at this peer's tick (`LocalTimeline`: the server's tick on the server, the
//!   predicted tick on a client), by [`solid_sections`] — HL's rule: the whole flight blocks from
//!   the first tick of a build until it has fully come apart. The `_COL` parts never move (in HL
//!   they stay where the construction script put them while the visible sections fly in), so
//!   there is no platform to be carried by: server and prediction stand on the same static proxies.
//!
//! The windowed client builds the same proxies in its objects layer (`objects::behave`) with the
//! same rule and tags them as server-simulated.

use std::collections::HashMap;

use avian3d::prelude::*;
use bevy::prelude::*;
use lightyear::prelude::LocalTimeline;
use serde_json::Value;

use crate::{
    Character,
    ambient::{STAIR_RADIUS, StairPhase, nearest_section, solid_sections},
    net::WorldObjectId,
    worldcol::{MeshProxy, TierSource, WorldCollision, WorldIndex, aabb_dist, mesh_proxy, parse_tf, place_proxy},
};

/// Regions within this of a character have their staircases loaded (m).
pub const LOAD_RADIUS: f32 = 60.0;

/// One flying-stair manager.
pub struct StairDef {
    pub id: String,
    pub trigger: Vec3,
    /// The trigger cylinder: radius and half-height (m).
    pub radius: f32,
    pub half_h: f32,
    pub sections: usize,
    pub cell: Option<usize>,
    /// The walkable `_COL` proxies, each with the section (bottom → top index) it belongs to.
    pub colliders: Vec<(usize, Collider, Transform)>,
}

/// The managers loaded so far, by region index.
#[derive(Resource, Default)]
pub struct StairDefs {
    pub loaded: HashMap<usize, Vec<StairDef>>,
}

impl StairDefs {
    pub fn iter(&self) -> impl Iterator<Item = &StairDef> {
        self.loaded.values().flatten()
    }
}

/// The spawned proxies per manager id: (index into [`StairDef::colliders`], entity).
#[derive(Resource, Default)]
pub struct StairColliders {
    pub live: HashMap<String, Vec<(usize, Entity)>>,
}

impl StairColliders {
    pub fn live_count(&self) -> usize {
        self.live.values().map(Vec::len).sum()
    }
}

/// A flying-stair manager's walkable proxy part (`SM_HW_GST_StairMoving{Inner,InnerB,Outer,OuterB}_COL`;
/// the client's `objects::behave` keys on the same suffix).
pub fn is_col_mesh(key: &str) -> bool {
    key.to_ascii_uppercase().ends_with("_COL")
}

/// A parsed `objects.json` → its flying-stair managers.
pub fn read_staircases_from(v: &Value, dir: &std::path::Path, world: &WorldIndex, src: Option<&dyn TierSource>) -> Vec<StairDef> {
    let asset_dir = dir.join(v.get("asset_root").and_then(Value::as_str).unwrap_or("."));
    let floats = |a: &Value| a.as_array().map(|a| a.iter().filter_map(Value::as_f64).map(|x| x as f32).collect::<Vec<f32>>()).unwrap_or_default();
    let mut proxies: HashMap<String, Option<MeshProxy>> = HashMap::new();
    v.get("objects")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|o| o.get("family").and_then(Value::as_str) == Some("staircase"))
        .filter_map(|o| {
            let id = o.get("id")?.as_str()?.to_owned();
            let parts = o.get("parts")?.as_array()?;
            let part_t = |name: &str| parts.iter().find(|p| p.get("name").and_then(Value::as_str) == Some(name)).and_then(|p| parse_tf(&floats(p.get("t")?)));
            let sc = o.pointer("/params/staircase");
            let trigger_name = sc.and_then(|s| s.get("trigger")).and_then(Value::as_str);
            let root = parse_tf(&floats(o.get("t")?))?.translation;
            // HL's trigger is a scaled 1 m engine cylinder (pivot at its centre): radius = half
            // its horizontal scale, half-height = half its vertical scale.
            let trig_tf = trigger_name.and_then(part_t);
            let trigger = trig_tf.map_or(root, |t| t.translation);
            let (radius, half_h) = trig_tf.map_or((STAIR_RADIUS, 4.0), |t| ((t.scale.x.abs().max(t.scale.z.abs()) * 0.5).clamp(2.0, 20.0), (t.scale.y.abs() * 0.5).clamp(1.0, 15.0)));
            // The sections in build order (bottom → top), by height — the client sorts the same
            // part names the same way, so section `i` means the same flight piece on both sides.
            let mut section_ys: Vec<f32> = ["stairs_up", "stairs_down"]
                .iter()
                .filter_map(|k| sc.and_then(|s| s.get(*k)).and_then(Value::as_array))
                .flatten()
                .filter_map(|n| part_t(n.as_str()?).map(|t| t.translation.y))
                .collect();
            section_ys.sort_by(f32::total_cmp);
            let sections = if section_ys.is_empty() {
                ["stairs_up", "stairs_down"].iter().filter_map(|k| sc.and_then(|s| s.get(*k)).and_then(Value::as_array)).map(Vec::len).sum::<usize>().max(1)
            } else {
                section_ys.len()
            };
            let mut colliders = vec![];
            for p in parts {
                let Some(key) = p.get("mesh").and_then(Value::as_str) else { continue };
                if !is_col_mesh(key) {
                    continue;
                }
                let Some(tf) = p.get("t").and_then(|t| parse_tf(&floats(t))) else { continue };
                // One proxy per mesh (4 `_COL` meshes serve all 134 parts): the sidecar's simple
                // shapes, else the glb's trimesh — HL's `_COL` meshes are complex-as-simple, so
                // their sidecars have no shapes at all (RC23: shapes alone gave every manager "0
                // walkable proxies"). The client's objects layer builds the same part through the
                // same `place_proxy`, so prediction and the server collide alike.
                let proxy = proxies.entry(key.to_owned()).or_insert_with(|| {
                    let m = v.pointer(&format!("/meshes/{key}"))?;
                    let sidecar = m.get("sidecar").and_then(Value::as_str)?;
                    let glb = m.get("glb").and_then(Value::as_str)?;
                    mesh_proxy(&asset_dir.join(sidecar), &asset_dir.join(glb), src)
                });
                if let Some((c, ctf)) = proxy.as_ref().and_then(|px| place_proxy(px, tf)) {
                    colliders.push((nearest_section(tf.translation.y, &section_ys), c, ctf));
                }
            }
            Some(StairDef { cell: world.cell_at(trigger), id, trigger, radius, half_h, sections, colliders })
        })
        .collect()
}

/// Keeps every loaded manager's proxies in step with its [`StairPhase`] at this peer's tick.
pub struct StairCollisionPlugin;

impl Plugin for StairCollisionPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<StairDefs>().init_resource::<StairColliders>().add_systems(Update, sync_stair_colliders.in_set(StairCollisionSystems));
    }
}

/// [`sync_stair_colliders`]: the server orders its phase decisions before it.
#[derive(SystemSet, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct StairCollisionSystems;

/// Spawns / despawns the proxies so each manager has exactly its [`solid_sections`] live. A
/// manager with no phase yet (a client before the server's state arrives) counts as apart.
pub fn sync_stair_colliders(
    mut commands: Commands,
    defs: Res<StairDefs>,
    timeline: Option<Res<LocalTimeline>>,
    phases: Query<(&WorldObjectId, &StairPhase)>,
    mut cols: ResMut<StairColliders>,
) {
    if defs.loaded.is_empty() {
        return;
    }
    let Some(tick) = timeline.map(|t| t.tick().0 as f64) else { return };
    let by_id: HashMap<&str, &StairPhase> = phases.iter().map(|(id, p)| (id.0.as_str(), p)).collect();
    for d in defs.iter() {
        let solid = by_id.get(d.id.as_str()).map_or(0, |p| solid_sections(p, tick, d.sections));
        let live = cols.live.entry(d.id.clone()).or_default();
        sync_section_colliders(&mut commands, &d.colliders, live, solid);
    }
}

/// Spawns the proxies of sections below `solid` that aren't live yet and despawns those of
/// sections at / above it: the live set is always exactly the solid sections' proxies.
/// `live` holds (index into `colliders`, entity): a section has several proxies (inner + B).
pub fn sync_section_colliders(commands: &mut Commands, colliders: &[(usize, Collider, Transform)], live: &mut Vec<(usize, Entity)>, solid: usize) {
    live.retain(|(i, e)| {
        if colliders.get(*i).is_some_and(|(sec, _, _)| *sec < solid) {
            return true;
        }
        commands.entity(*e).try_despawn();
        false
    });
    for (i, (sec, c, tf)) in colliders.iter().enumerate().filter(|(_, (sec, _, _))| *sec < solid) {
        if live.iter().any(|(l, _)| *l == i) {
            continue;
        }
        let e = commands.spawn((Name::new(format!("stair collider s{sec}")), RigidBody::Static, c.clone(), *tf, Position(tf.translation), Rotation(tf.rotation))).id();
        live.push((i, e));
    }
}

/// Headless clients (bots): loads the managers of regions near a character from the world's own
/// `objects.json` files (read and built off the main thread), so their prediction stands on the
/// same proxies as the server. The windowed client has its objects layer instead.
pub struct StairLoaderPlugin;

impl Plugin for StairLoaderPlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(StairCollisionPlugin).init_resource::<StairLoads>().add_systems(Update, load_stairs_near.before(StairCollisionSystems));
    }
}

#[derive(Resource, Default)]
struct StairLoads {
    next: f32,
    pending: HashMap<usize, bevy::tasks::Task<Vec<StairDef>>>,
}

fn load_stairs_near(time: Res<Time<Real>>, wc: Option<Res<WorldCollision>>, chars: Query<&Position, With<Character>>, mut loads: ResMut<StairLoads>, mut defs: ResMut<StairDefs>) {
    let done: Vec<usize> = loads.pending.iter().filter(|(_, t)| t.is_finished()).map(|(i, _)| *i).collect();
    for i in done {
        if let Some(t) = loads.pending.remove(&i) {
            let list = bevy::tasks::block_on(t);
            if !list.is_empty() {
                info!("stairs: {} flying-stair manager(s) in region {i} ({} walkable proxies)", list.len(), list.iter().map(|s| s.colliders.len()).sum::<usize>());
            }
            defs.loaded.insert(i, list);
        }
    }
    let now = time.elapsed_secs();
    if now < loads.next {
        return;
    }
    loads.next = now + 1.0;
    let Some(wc) = wc else { return };
    let eyes: Vec<Vec3> = chars.iter().map(|p| p.0).collect();
    for (i, r) in wc.index.regions.iter().enumerate() {
        if defs.loaded.contains_key(&i) || loads.pending.contains_key(&i) {
            continue;
        }
        let (Some(b), Some(dir)) = (r.bounds, &r.detail) else { continue };
        if !eyes.iter().any(|e| aabb_dist(*e, b) < LOAD_RADIUS) || !dir.join("level.json").is_file() || !dir.join("objects.json").is_file() {
            continue;
        }
        let (dir, index, src) = (dir.clone(), wc.index.clone(), wc.source());
        loads.pending.insert(
            i,
            bevy::tasks::AsyncComputeTaskPool::get().spawn(async move {
                let Some(v) = std::fs::read(dir.join("objects.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else { return vec![] };
                read_staircases_from(&v, &dir, &index, src.as_deref())
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ambient::stair_total;

    fn defs_with(id: &str, sections: usize) -> StairDefs {
        let colliders = (0..sections).flat_map(|s| (0..2).map(move |_| (s, Collider::cuboid(1.0, 0.2, 1.0), Transform::from_xyz(0.0, s as f32, 0.0)))).collect();
        let d = StairDef { id: id.into(), trigger: Vec3::ZERO, radius: 7.5, half_h: 5.0, sections, cell: None, colliders };
        StairDefs { loaded: HashMap::from([(0, vec![d])]) }
    }

    /// `sync_stair_colliders` initialises in a World and follows the replicated phase at the tick:
    /// nothing while apart, the whole flight from the build's first tick, until fully apart.
    #[test]
    fn stair_colliders_follow_the_phase_in_world() {
        if crate::ambient::stair_landed_only() {
            return;
        }
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_plugins(StairCollisionPlugin);
        app.insert_resource(defs_with("M", 4));
        app.world_mut().insert_resource(LocalTimeline::default());
        let n = 4;
        let total = stair_total(n);
        let apart = StairPhase { built: false, since_tick: 0, from_s: 0.0 };
        let e = app.world_mut().spawn((WorldObjectId("M".into()), apart)).id();
        let count = |app: &mut App| app.world_mut().query::<&Collider>().iter(app.world()).count();
        app.update();
        assert_eq!(count(&mut app), 0, "apart");
        app.world_mut().entity_mut(e).insert(apart.retarget(true, 0, total));
        app.update();
        assert_eq!(count(&mut app), 8, "every proxy from the build's first tick");
        assert_eq!(app.world().resource::<StairColliders>().live_count(), 8);
        app.world_mut().entity_mut(e).insert(StairPhase { built: false, since_tick: 0, from_s: 0.0 });
        app.update();
        assert_eq!(count(&mut app), 0, "apart again: gone");
    }

    /// The live set follows the solid-section count both ways (the `OPENHL_STAIR_SOLID=landed`
    /// escape still drives it per section).
    #[test]
    fn section_proxies_follow_solid_count() {
        let mut world = World::new();
        let cols: Vec<(usize, Collider, Transform)> = (0..4).flat_map(|s| (0..2).map(move |_| (s, Collider::cuboid(1.0, 0.2, 1.0), Transform::from_xyz(0.0, s as f32, 0.0)))).collect();
        let mut live = vec![];
        for (solid, expect) in [(0, 0), (2, 4), (3, 6), (3, 6), (1, 2), (4, 8), (0, 0)] {
            let mut queue = bevy::ecs::world::CommandQueue::default();
            let mut commands = Commands::new(&mut queue, &world);
            sync_section_colliders(&mut commands, &cols, &mut live, solid);
            queue.apply(&mut world);
            assert_eq!(live.len(), expect, "solid {solid}");
            assert!(live.iter().all(|(i, _)| cols[*i].0 < solid));
            assert_eq!(world.query::<&Collider>().iter(&world).count(), expect, "entities for solid {solid}");
        }
    }

    /// rc92 owner regression, physics + the walking controller: the owner's path at the Middle
    /// `TopLower` flight. They jogged west along the y 30 landing at (87.6, 30, -104.7) and stepped
    /// off its edge (x 86) onto the flight ~0.4 s after it began building, where no section had
    /// landed yet, and fell 15 m. Here the flight (a level first section, then 0.2 m risers) has
    /// just begun building (phase since tick 0, the timeline at tick 0): six jogging bodies side
    /// by side cross onto it and climb, none drops below the landing. Control: the same flight
    /// still apart (= the rc91 rule's state 0.4 s into a build) drops every one of them.
    fn owner_path_run(building: bool) -> Vec<(f32, f32)> {
        use std::time::Duration;

        use bevy::{asset::AssetPlugin, time::TimeUpdateStrategy, transform::TransformPlugin};

        use crate::movement::*;
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default(), TransformPlugin, PhysicsPlugins::default(), MovementPlugin, StairCollisionPlugin))
            .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f64(1.0 / TICK_HZ)));
        app.init_asset::<Mesh>();
        app.insert_resource(LocalTimeline::default());
        app.finish();
        app.cleanup();
        // The landing: y 30 from x 86 east. The floor below: y 15.
        app.world_mut().spawn((RigidBody::Static, Collider::cuboid(10.0, 1.0, 20.0), Transform::from_xyz(91.0, 29.5, -105.0)));
        app.world_mut().spawn((RigidBody::Static, Collider::cuboid(60.0, 1.0, 60.0), Transform::from_xyz(80.0, 14.5, -105.0)));
        // The flight west of the edge: section 0 level with the landing, then nine 0.2 m risers 0.5 m deep.
        let mut colliders = vec![(0, Collider::cuboid(2.0, 0.4, 12.0), Transform::from_xyz(85.0, 29.8, -105.0))];
        for s in 1..10 {
            let x = 84.0 - 0.25 - 0.5 * (s - 1) as f32;
            colliders.push((s, Collider::cuboid(0.5, 0.4, 12.0), Transform::from_xyz(x, 29.8 + 0.2 * s as f32, -105.0)));
        }
        let d = StairDef { id: "SUB_GrandStaircaseMiddle_TECH:BP_FlyingStairManager_TopLower".into(), trigger: Vec3::new(82.9, 35.5, -110.7), radius: 7.5, half_h: 5.5, sections: 10, cell: None, colliders };
        app.insert_resource(StairDefs { loaded: HashMap::from([(0, vec![d])]) });
        let phase = StairPhase { built: building, since_tick: 0, from_s: 0.0 };
        app.world_mut().spawn((WorldObjectId("SUB_GrandStaircaseMiddle_TECH:BP_FlyingStairManager_TopLower".into()), phase));
        let bodies: Vec<Entity> = (0..6).map(|k| app.world_mut().spawn((Character, Transform::from_xyz(88.5, 30.0 + FLOAT_HEIGHT + 0.05, -108.0 + 1.2 * k as f32))).id()).collect();
        for _ in 0..30 {
            app.update();
        }
        let mut low = vec![f32::INFINITY; bodies.len()];
        for _ in 0..(1.6 * TICK_HZ) as usize {
            for &b in &bodies {
                // Jog west (yaw +90°: -X).
                *app.world_mut().get_mut::<PlayerInput>(b).unwrap() = PlayerInput { move_dir: Vec2::Y, yaw: std::f32::consts::FRAC_PI_2, ..default() };
            }
            app.update();
            for (k, &b) in bodies.iter().enumerate() {
                low[k] = low[k].min(app.world().get::<Position>(b).unwrap().0.y - FLOAT_HEIGHT);
            }
        }
        bodies.iter().zip(low).map(|(&b, l)| (app.world().get::<Position>(b).unwrap().0.x, l)).collect()
    }

    #[test]
    fn owner_path_onto_a_flight_that_just_began_building_holds() {
        if crate::ambient::stair_landed_only() {
            return;
        }
        for (k, (x, low)) in owner_path_run(true).into_iter().enumerate() {
            assert!(x < 84.0, "body {k} crossed onto the flight (x {x:.2})");
            assert!(low > 29.6, "body {k} stayed on the landing / flight (lowest feet y {low:.2})");
        }
        // Control: off the 30 m landing's edge (feet clearly below it and the 29.8+ flight). rc94
        // locomotion: HL's jog start ramp (`Hu_BM_LF_Jog_Start_Fwd_anm`, 4.5 m/s ~0.47 s in) and 1.5 g
        // falls (`BP_Biped_Player` `AdditionalGravityScale` 1.5) reach the edge later and fall ~5 m in
        // the 1.6 s window, where rc93's instant start and 9.81 + 20 m/s² fall dropped ~15 m.
        for (k, (_, low)) in owner_path_run(false).into_iter().enumerate() {
            assert!(low < 28.0, "control: body {k} falls off the edge onto an apart flight (lowest feet y {low:.2})");
        }
    }
}
