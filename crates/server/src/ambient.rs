//! Ambient life the server owns (docs/design/ambient-life.md).
//!
//! **The Grand Staircase's flying stairs.** HL's `BP_FlyingStairManager` (9 managers in the
//! Grand Staircase's Lower / Middle / Upper TECH sublevels) builds its stair sections — each a
//! skeletal "fly into place" clip, 2.4 s, staggered bottom → top — when someone comes near its
//! trigger and lets them fall apart when they leave. Online that state is the server's: any
//! character (player or NPC) within [`STAIR_RADIUS`] of a trigger builds it; it comes apart once
//! nobody is within [`STAIR_RELEASE`]. The state is replicated as server-tick timestamps
//! ([`StairPhase`]) so every client and every late joiner draws the same section at the same
//! frame, and the stairs' walkable `_COL` proxies exist on the server **per section, exactly
//! while that section has landed** (`shared::ambient::sections_built`) — the server's physics is
//! what players actually walk on, so a section carries them from the moment everyone sees it in
//! place. Before 2026-10-12 (RC22) the whole flight was collision-free until its *last* section
//! landed: the Bottom manager's 19 sections take 5.6 s, its first looked solid after 2.4 s, and a
//! player stepping onto it fell through. Before 2026-10-02 the server had no collision for them
//! at all (the proxies are object parts, not level.json instances). From 2026-10-02 to RC23 the
//! proxies were built from the sidecars' *simple shapes* only — and HL's `_COL` meshes have none
//! (complex-as-simple: `{"shapes": [], "use_trimesh": true}`), so every manager loaded with "0
//! walkable proxies" (render-132 part 5); the proxies now fall back to the `_COL` glb's trimesh
//! (`shared::worldcol::mesh_proxy`, the client's objects layer does the same).
//!
//! **rc92 (owner: "walked onto it as it shifted and fell through the map").** HL's own rule, read
//! from `BP_FlyingStairManager`'s bytecode: `TurnOn` makes every `_COL` part block pawns at once
//! and the sections then fly in one step per 0.5 s; `TurnOff` unblocks them only after the last
//! one has flown away. Per-section landing left the owner stepping into air 0.4 s after the Middle
//! `TopLower` flight began building (a 15 m fall). Now the whole flight is solid from the first
//! tick of a build until it has fully come apart (`shared::ambient::solid_sections`), the proxies
//! are spawned by `shared::stairs` (the same code a headless bot runs), and the trigger reaches
//! [`build_lead_m`] further so a build starts before a fast walker's prediction gets there.
//!
//! Everything else that only moves on a loop (lanterns, swinging lights, rotators, looping
//! props, portraits) needs no server state: clients derive it from the shared server tick
//! (`shared::ambient::ambient_secs`).

// Bevy systems take their queries as parameters.
#![allow(clippy::type_complexity)]

use std::collections::HashMap;

use avian3d::prelude::*;
use bevy::prelude::*;
use lightyear::prelude::*;
use shared::{
    Character,
    ambient::{STAIR_RADIUS, STAIR_RELEASE, StairPhase, solid_sections, stair_total},
    net::{Npc, WorldObjectId},
    stairs::{StairCollisionPlugin, StairCollisionSystems, StairColliders, StairDef, StairDefs, read_staircases_from},
    worldcol::aabb_dist,
};

use crate::{CellRooms, ServerSettings, npc_tuning};

/// Regions within this of a character have their staircases loaded.
const LOAD_RADIUS: f32 = shared::stairs::LOAD_RADIUS;
/// Stay built this long after the last character left the release radius (s).
const LINGER_S: f32 = 1.5;

/// How much further than HL's trigger cylinder (horizontally and vertically, m) a character
/// starts a build: the server must turn a flight on before a client's prediction (about a round
/// trip ahead of it) reaches the first step. The Middle `TopLower` trigger ends 1.5 m from its
/// flight (0.33 s at a jog). `OPENHL_STAIR_LEAD_M` (default 1.0, at most 4; 0 = HL's exact trigger).
pub fn build_lead_m() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_STAIR_LEAD_M").ok().and_then(|v| v.parse::<f32>().ok()).filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(1.0).min(4.0))
}

struct StairRt {
    entity: Entity,
    phase: StairPhase,
    last_near: f32,
}

/// The direct world's tier / mesh source (main.rs), for object parts not in level.json.
#[derive(Resource, Default)]
pub struct TierSourceRes(pub Option<std::sync::Arc<dyn shared::worldcol::TierSource>>);

#[derive(Resource, Default)]
pub struct Staircases {
    loaded: std::collections::HashSet<usize>,
    rt: HashMap<String, StairRt>,
    pub builds: u32,
    /// rc93: since when each manager's proxies have all been live ([`note_solid`]).
    solid_since: HashMap<String, std::time::Instant>,
}

/// rc93: a flight's proxies count as standing ground this long (s) after the last one spawned
/// (a collider spawned this frame enters the spatial queries after the next physics step).
const SETTLE_S: f32 = 0.15;
/// The Grand Staircase's sublevels (`hwi_grandstaircase{lower,middle,upper}_int`): the only
/// regions with flying-stair managers, so only they can hold a landing back before their
/// managers are read ([`Staircases::pending_at`]).
const STAIR_REGION: &str = "grandstaircase";

/// `OPENHL_STAIR_HOLD=0`: as rc92 (only placed characters build a flight; a join or a hold lands
/// on whatever is solid the moment its region's ground is in).
pub fn stair_hold() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_STAIR_HOLD").map_or(true, |v| v != "0"))
}

impl Staircases {
    /// rc93: whether a body about to be put down at `body` (a joining player's saved spot, a
    /// teleport / rescue pin) must wait for a flight: it is inside a manager's build trigger and
    /// that flight's proxies are not standing ground yet, or the Grand Staircase region it is in
    /// has not had its managers read. rc92 probed the floor the moment the region's static
    /// collision was in: a body saved on a flight (the owner quit standing on `UpperMiddle`) or
    /// teleported / rescued onto one landed on whatever was under or over the apart flight (a
    /// `/tp` onto `OuterTop` at y 40.5 came out on the roof at y 77.7), and the flight then
    /// turned solid around it. Callers bound the wait.
    pub fn pending_at(&self, defs: &StairDefs, world: Option<&shared::worldcol::WorldIndex>, body: Vec3) -> bool {
        if !stair_hold() {
            return false;
        }
        let lead = build_lead_m();
        let unsettled = |d: &StairDef| !d.colliders.is_empty() && self.solid_since.get(&d.id).is_none_or(|t| t.elapsed().as_secs_f32() < SETTLE_S);
        if defs.iter().any(|d| in_trigger(d, body, lead) && unsettled(d)) {
            return true;
        }
        world.is_some_and(|w| {
            w.regions.iter().enumerate().any(|(i, r)| {
                // (`load_staircases`' own conditions: it reads the region within a second or two.)
                !self.loaded.contains(&i)
                    && r.key.contains(STAIR_REGION)
                    && r.bounds.is_some_and(|b| aabb_dist(body, b) < 1.0)
                    && r.detail.as_ref().is_some_and(|d| d.join("level.json").is_file() && d.join("objects.json").is_file())
            })
        })
    }

    /// rc94: flight `id` stands now (built, all its proxies live for [`SETTLE_S`]): a walker may
    /// step onto it (`crate::npc_stairs`).
    pub fn standable(&self, id: &str) -> bool {
        self.solid_since.get(id).is_some_and(|t| t.elapsed().as_secs_f32() >= SETTLE_S)
    }

    /// rc94: the bounds of the Grand Staircase regions whose managers are not read yet (no NPC is
    /// put down in one before they are: `crate::npc_stairs::spot_ok`).
    pub fn unread_regions(&self, world: &shared::worldcol::WorldIndex) -> Vec<(Vec3, Vec3)> {
        world
            .regions
            .iter()
            .enumerate()
            .filter(|(i, r)| !self.loaded.contains(i) && r.key.contains(STAIR_REGION) && r.detail.as_ref().is_some_and(|d| d.join("objects.json").is_file()))
            .filter_map(|(_, r)| r.bounds)
            .collect()
    }
}

/// Records since when each manager's whole set of proxies has been live.
fn note_solid(mut stairs: ResMut<Staircases>, defs: Res<StairDefs>, cols: Res<StairColliders>) {
    let stairs = &mut *stairs;
    for d in defs.iter() {
        if !d.colliders.is_empty() && cols.live.get(&d.id).is_some_and(|l| l.len() == d.colliders.len()) {
            stairs.solid_since.entry(d.id.clone()).or_insert_with(std::time::Instant::now);
        } else {
            stairs.solid_since.remove(&d.id);
        }
    }
}

/// The bodies that build flights and load managers: every character, and (rc93) every player
/// still waiting to be put down — a joined player not placed yet (no `Character` until then) and
/// a held one at its pin — so the flight under a saved spot or a pin is solid before the landing
/// is probed.
type WaitingBodies<'w, 's> = (
    Query<'w, 's, (&'static Position, Option<&'static shared::net::PlayerWorld>), (With<crate::ServerPlayer>, Without<Character>)>,
    Query<'w, 's, (&'static crate::transit::TpHold, Option<&'static shared::net::PlayerWorld>, Option<&'static crate::transit::TransitKindTag>)>,
);

/// Characters, and whether each is an NPC (rc94: NPCs build by their own rule, not the trigger).
type CharBodies<'w, 's> = Query<'w, 's, (&'static Position, Has<Npc>, Option<&'static shared::net::PlayerWorld>), With<Character>>;

fn stair_bodies(chars: &CharBodies, waiting: &WaitingBodies) -> Vec<Vec3> {
    let npc_rule = crate::npc_stairs::enabled();
    // rc156: a body (or a hold) in a dungeon's own frame builds no castle staircase (`dungeons::overland_eye`).
    let mut bodies: Vec<Vec3> = chars.iter().filter(|(_, npc, w)| !(npc_rule && *npc) && crate::dungeons::overland_eye(*w)).map(|(p, ..)| p.0).collect();
    if stair_hold() {
        bodies.extend(waiting.0.iter().filter(|(_, w)| crate::dungeons::overland_eye(*w)).map(|(p, _)| p.0));
        bodies.extend(waiting.1.iter().filter(|(_, w, k)| crate::transit::overland_ground(*w, k.map(|k| k.0))).map(|(h, ..)| h.feet + Vec3::Y * shared::movement::FLOAT_HEIGHT));
    }
    bodies
}

pub struct AmbientPlugin;

impl Plugin for AmbientPlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(StairCollisionPlugin)
            .init_resource::<Staircases>()
            .init_resource::<TierSourceRes>()
            .init_resource::<crate::npc_stairs::FlightGround>()
            .add_systems(Update, (load_staircases, drive_staircases).chain().before(StairCollisionSystems))
            .add_systems(Update, (note_solid, crate::npc_stairs::refresh_flight_ground, log_ambient, crate::npc_stairs::audit).chain().after(StairCollisionSystems));
    }
}

/// rc94 tests (`crate::npc_stairs`): the phase decisions, `note_solid` and the NPC flight refresh
/// around `shared::stairs`' collider sync.
#[cfg(test)]
pub(crate) fn add_stair_systems_for_tests(app: &mut App) {
    app.add_systems(Update, drive_staircases.before(StairCollisionSystems))
        .add_systems(Update, (note_solid, crate::npc_stairs::refresh_flight_ground).chain().after(StairCollisionSystems));
}

fn read_staircases(dir: &std::path::Path, world: &shared::worldcol::WorldIndex, src: Option<&dyn shared::worldcol::TierSource>) -> Vec<StairDef> {
    // Parsed once, off the main thread, shared by every module (`crate::objcache`).
    let Some(v) = crate::objcache::get(dir) else { return vec![] };
    read_staircases_from(&v, dir, world, src)
}

pub(crate) fn load_staircases(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    settings: Res<ServerSettings>,
    src: Res<TierSourceRes>,
    mut stairs: ResMut<Staircases>,
    mut defs: ResMut<StairDefs>,
    chars: CharBodies,
    waiting: WaitingBodies,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 1.0;
    let Some(w) = &settings.world else { return };
    let src = src.0.as_deref();
    let eyes = stair_bodies(&chars, &waiting);
    for (i, r) in w.regions.iter().enumerate() {
        if stairs.loaded.contains(&i) {
            continue;
        }
        let (Some(b), Some(dir)) = (r.bounds, &r.detail) else { continue };
        if !eyes.iter().any(|e| aabb_dist(*e, b) < LOAD_RADIUS) || !dir.join("level.json").is_file() || !crate::objcache::ready(dir) {
            continue;
        }
        let list = read_staircases(dir, w, src);
        if !list.is_empty() {
            info!(
                "ambient: {} flying-stair manager(s) in {} ({} walkable proxies)",
                list.len(),
                r.key,
                list.iter().map(|s| s.colliders.len()).sum::<usize>()
            );
        }
        stairs.loaded.insert(i);
        defs.loaded.insert(i, list);
    }
}

/// Whether `b` is inside a manager's trigger cylinder grown by `grow` (m) every way.
fn in_trigger(d: &StairDef, b: Vec3, grow: f32) -> bool {
    (b.y - d.trigger.y).abs() < d.half_h + grow && b.with_y(0.0).distance(d.trigger.with_y(0.0)) < d.radius + grow
}

/// Builds a flight while a character is inside its trigger (+ [`build_lead_m`]), holds it while
/// one stays within the release margin, and lets it come apart [`LINGER_S`] after the last left.
/// Its proxies follow the phase in `shared::stairs::sync_stair_colliders`.
pub(crate) fn drive_staircases(
    mut commands: Commands,
    time: Res<Time<Real>>,
    timeline: Res<LocalTimeline>,
    rooms: Res<CellRooms>,
    mut stairs: ResMut<Staircases>,
    defs: Res<StairDefs>,
    chars: CharBodies,
    waiting: WaitingBodies,
    npcs: Query<(&Position, &Npc)>,
    flights: Option<Res<crate::npc_stairs::FlightGround>>,
    mut phases: Query<&mut StairPhase>,
) {
    let now = time.elapsed_secs();
    let tick = timeline.tick().0;
    let bodies = stair_bodies(&chars, &waiting);
    let lead = build_lead_m();
    // rc94: NPCs (HL's pawns) build a flight they come within `npc.stair_lead_m` of and hold it
    // within `npc.stair_hold_m` (its walkable parts, not HL's trigger: that covers the landings,
    // where people stand about without wanting the stairs).
    let t0 = std::time::Instant::now();
    let flights = flights.as_deref().filter(|_| crate::npc_stairs::enabled());
    let npc_feet = if flights.is_some() { crate::npc_stairs::npc_stair_feet(npcs.iter()) } else { vec![] };
    let (npc_lead, npc_hold) = (npc_tuning::STAIR_LEAD_M.get(), npc_tuning::STAIR_HOLD_M.get().max(npc_tuning::STAIR_LEAD_M.get()));
    let stairs = &mut *stairs;
    for d in defs.iter() {
        let total = stair_total(d.sections);
        let fi = flights.filter(|_| !npc_feet.is_empty()).and_then(|f| Some((f, f.index(&d.id)?)));
        let npc_within = |m: f32| fi.is_some_and(|(f, fi)| npc_feet.iter().any(|p| f.flight_distance(fi, *p, m).is_some()));
        let near = bodies.iter().any(|b| in_trigger(d, *b, lead)) || npc_within(npc_lead);
        let held = bodies.iter().any(|b| in_trigger(d, *b, (STAIR_RELEASE - STAIR_RADIUS).max(lead))) || npc_within(npc_hold);
        let rt = stairs.rt.entry(d.id.clone()).or_insert_with(|| {
            let phase = StairPhase { built: false, since_tick: tick, from_s: 0.0 };
            let entity = commands
                .spawn((Name::new(format!("Staircase {}", d.id)), WorldObjectId(d.id.clone()), phase, rooms.player_rooms(d.cell), Replicate::to_clients(NetworkTarget::All)))
                .id();
            StairRt { entity, phase, last_near: f32::NEG_INFINITY }
        });
        if held {
            rt.last_near = now;
        }
        let want = near || (rt.phase.built && now - rt.last_near < LINGER_S);
        if want != rt.phase.built {
            rt.phase = rt.phase.retarget(want, tick, total);
            if want {
                stairs.builds += 1;
            }
            debug!("ambient: staircase {} {}", d.id, if want { "builds" } else { "falls apart" });
            // (An entity spawned this frame isn't queryable yet: insert, or a flight someone stood
            // in when it loaded stayed apart for everyone else — rc92 runs: "3 building/built,
            // 0 proxies live".)
            match phases.get_mut(rt.entity) {
                Ok(mut p) => *p = rt.phase,
                Err(_) => {
                    commands.entity(rt.entity).try_insert(rt.phase);
                }
            }
        }
    }
    if !npc_feet.is_empty() {
        crate::npc_stairs::COST_US.fetch_add(t0.elapsed().as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
    }
}

fn log_ambient(time: Res<Time<Real>>, mut next: Local<f32>, timeline: Res<LocalTimeline>, stairs: Res<Staircases>, defs: Res<StairDefs>, cols: Res<StairColliders>) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 10.0;
    if stairs.rt.is_empty() {
        return;
    }
    let tick = timeline.tick().0 as f64;
    let built = stairs.rt.values().filter(|r| r.phase.built).count();
    let walkable = defs.iter().filter(|d| stairs.rt.get(&d.id).is_some_and(|r| solid_sections(&r.phase, tick, d.sections) > 0)).count();
    info!(
        "ambient: staircases {} known, {built} building/built, {walkable} walkable ({} proxies live), {} builds | tick {tick:.0}",
        stairs.rt.len(),
        cols.live_count(),
        stairs.builds
    );
}

#[cfg(test)]
mod tests {
    use serde_json::Value;
    use shared::{
        ambient::sections_built,
        stairs::{is_col_mesh, sync_section_colliders},
    };

    use super::*;

    fn empty_world(dir: &std::path::Path) -> shared::worldcol::WorldIndex {
        shared::worldcol::WorldIndex { dir: dir.to_path_buf(), regions: vec![], player_start: None, origin_ue_cm: [0.0; 3] }
    }

    /// Counts a tier's flying-stair managers' `_COL` parts and the proxies [`read_staircases_from`]
    /// builds for them, then builds every flight and counts the live section proxies.
    fn stair_census(v: &Value, dir: &std::path::Path) -> (usize, usize, usize) {
        let col_parts = v["objects"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|o| o["family"].as_str() == Some("staircase"))
            .flat_map(|o| o["parts"].as_array().into_iter().flatten())
            .filter(|p| p["mesh"].as_str().is_some_and(is_col_mesh))
            .count();
        let defs = read_staircases_from(v, dir, &empty_world(dir), None);
        let proxies: usize = defs.iter().map(|d| d.colliders.len()).sum();
        let mut world = World::new();
        let mut live_total = 0;
        for d in &defs {
            let mut live = vec![];
            let mut queue = bevy::ecs::world::CommandQueue::default();
            let mut commands = Commands::new(&mut queue, &world);
            // Fully built: every section landed.
            let landed = sections_built(stair_total(d.sections), d.sections);
            assert_eq!(landed, d.sections, "{}: a built flight has every section landed", d.id);
            sync_section_colliders(&mut commands, &d.colliders, &mut live, landed);
            queue.apply(&mut world);
            live_total += live.len();
        }
        assert_eq!(world.query::<&Collider>().iter(&world).count(), live_total);
        (col_parts, proxies, live_total)
    }

    /// RC23 regression (render-132 part 5: "0 walkable proxies" on every manager, "0 section proxies
    /// live" while a flight was built for 40 s). A manager whose `_COL` parts point at HL's real
    /// `_COL` sidecar shape (`{"shapes": [], "use_trimesh": true}`) gets one walkable proxy per
    /// `_COL` part, each grouped with the section nearest its height, and a built flight has all of
    /// them live.
    #[test]
    fn gs_managers_keep_their_col_proxies_and_walk_once_built() {
        use shared::worldcol::fixtures;
        let dir = std::env::temp_dir().join(format!("openhl-gs-proxies-{}", std::process::id()));
        let meshes = dir.join("meshes");
        std::fs::create_dir_all(&meshes).expect("temp tier dir");
        for key in ["SM_HW_GST_StairMovingInner_COL", "SM_HW_GST_StairMovingInnerB_COL"] {
            std::fs::write(meshes.join(format!("{key}.json")), fixtures::trimesh_only_sidecar(&format!("/Game/Environment/Hogwarts/SUB_GrandStaircaseTower/Static_Mesh/Kit_INT/{key}"))).unwrap();
            std::fs::write(meshes.join(format!("{key}.glb")), fixtures::quad_glb(1.2)).unwrap();
        }
        // Three sections 1 m apart, each with its inner + B proxy 0.18 m under the pivot (HL's layout).
        let mut parts = vec![serde_json::json!({"name": "InTrigger", "type": "StaticMeshComponent", "mesh": "Cylinder", "t": [82.88, -1.0, -110.7, 0, 0, 0, 1, 15, 20, 15], "collision": false, "moves": true})];
        for i in 0..3 {
            let y = -11.0 + i as f32;
            parts.push(serde_json::json!({"name": format!("Section{i}"), "type": "SkeletalMeshComponent", "skeletal": "VFX_SK_HW_GST_Inner", "t": [82.9, y, -110.7, 0, 0, 0, 1, 1, 1, 1], "moves": true}));
            parts.push(serde_json::json!({"name": format!("NODE_AddStaticMeshComponent-{i}"), "type": "StaticMeshComponent", "mesh": "SM_HW_GST_StairMovingInner_COL", "t": [82.88, y - 0.18, -110.7, 0.0, -0.976296, 0.0, 0.216441, -1.0, 1.0, 1.0], "collision": true, "in_level": true, "moves": true, "visible": false, "level_t": [82.8813, y - 0.18, -110.7043, 0.0, -0.976296, 0.0, 0.216441, -1.0, 1.0, 1.0]}));
            parts.push(serde_json::json!({"name": format!("NODE_AddStaticMeshComponent-{i}_B"), "type": "StaticMeshComponent", "mesh": "SM_HW_GST_StairMovingInnerB_COL", "t": [82.88, y - 0.18, -110.7, 0.0, -0.976296, 0.0, 0.216441, 1.0, 1.0, 1.0], "collision": true, "in_level": true, "moves": true, "visible": false, "level_t": [82.8813, y - 0.18, -110.7043, 0.0, -0.976296, 0.0, 0.216441, 1.0, 1.0, 1.0]}));
        }
        let v = serde_json::json!({
            "asset_root": ".",
            "meshes": {
                "SM_HW_GST_StairMovingInner_COL": {"glb": "meshes/SM_HW_GST_StairMovingInner_COL.glb", "sidecar": "meshes/SM_HW_GST_StairMovingInner_COL.json", "path": "/Game/.../SM_HW_GST_StairMovingInner_COL"},
                "SM_HW_GST_StairMovingInnerB_COL": {"glb": "meshes/SM_HW_GST_StairMovingInnerB_COL.glb", "sidecar": "meshes/SM_HW_GST_StairMovingInnerB_COL.json", "path": "/Game/.../SM_HW_GST_StairMovingInnerB_COL"},
                "Cylinder": {"glb": "meshes/Cylinder.glb", "sidecar": "meshes/Cylinder.json", "path": "/Engine/BasicShapes/Cylinder"}
            },
            "objects": [{
                "id": "SUB_GrandStaircaseLower_TECH:BP_FlyingStairManager_Test", "class": "BP_FlyingStairManager_C", "family": "staircase",
                "t": [82.9, -11.0, -110.7, 0, 0, 0, 1, 1, 1, 1], "parts": parts,
                "params": {"staircase": {"num_sections": 3, "build_clockwise": false, "is_inner": true, "stairs_up": ["Section0", "Section1", "Section2"], "stairs_down": [], "trigger": "InTrigger"}}
            }]
        });
        let (col_parts, proxies, live) = stair_census(&v, &dir);
        assert_eq!(col_parts, 6, "the manager's _COL parts are in the objects.json");
        assert_eq!(proxies, col_parts, "every _COL part has a walkable proxy (the sidecar has no simple shapes: trimesh from the glb)");
        assert_eq!(live, proxies, "a built flight has every section's proxies live");
        let defs = read_staircases_from(&v, &dir, &empty_world(&dir), None);
        let d = &defs[0];
        assert_eq!(d.sections, 3);
        // Each proxy belongs to the section nearest its height, bottom → top; the mirrored (-1 x)
        // and plain instances both place with scale 1 (baked into the trimesh).
        let mut by_section = vec![0; 3];
        for (sec, c, tf) in &d.colliders {
            by_section[*sec] += 1;
            assert_eq!(tf.scale, Vec3::ONE);
            assert!(c.shape_scaled().compute_local_aabb().maxs.x > 1.0);
        }
        assert_eq!(by_section, vec![2, 2, 2]);
        // The trigger cylinder: radius = half its horizontal scale, half-height = half its vertical.
        assert!((d.radius - 7.5).abs() < 1e-3 && (d.half_h - 10.0).abs() < 1e-3, "{} {}", d.radius, d.half_h);
        for e in std::fs::read_dir(&meshes).unwrap().flatten() {
            let _ = std::fs::remove_file(e.path());
        }
        let _ = std::fs::remove_dir(&meshes);
        let _ = std::fs::remove_dir(&dir);
    }

    /// rc92, the server's own systems in a World (`drive_staircases` → `shared::stairs::
    /// sync_stair_colliders`), at the owner's spot: jogging west on the Middle y 30 landing at
    /// (87.6, 30, -104.7), 7.6 m from the `TopLower` axis — just outside HL's 7.5 m trigger, inside
    /// the build lead — the flight builds at once with every proxy solid; walking away it comes
    /// apart after the linger and stays solid until it has fully come apart.
    #[test]
    fn owner_spot_builds_the_whole_flight_at_once_in_world() {
        use bevy::time::TimeUpdateStrategy;
        if shared::ambient::stair_landed_only() || build_lead_m() < 0.2 {
            return;
        }
        const ID: &str = "SUB_GrandStaircaseMiddle_TECH:BP_FlyingStairManager_TopLower";
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, StairCollisionPlugin)).insert_resource(TimeUpdateStrategy::ManualDuration(std::time::Duration::from_secs_f64(0.5)));
        let mut rooms = RoomAllocator::default();
        app.insert_resource(CellRooms { rooms: vec![], neighbours: vec![], flat: rooms.allocate() }).insert_resource(LocalTimeline::default());
        let colliders = (0..10).map(|s| (s, Collider::cuboid(1.0, 0.2, 1.0), Transform::from_xyz(82.9, 30.0 + s as f32, -106.0))).collect();
        let d = StairDef { id: ID.into(), trigger: Vec3::new(82.9, 35.5, -110.7), radius: 7.5, half_h: 5.5, sections: 10, cell: None, colliders };
        app.insert_resource(StairDefs { loaded: HashMap::from([(0, vec![d])]) });
        // The replicated entity (normally spawned with `Replicate` on first sight).
        let phase = StairPhase { built: false, since_tick: 0, from_s: 0.0 };
        let entity = app.world_mut().spawn((WorldObjectId(ID.into()), phase)).id();
        let mut st = Staircases::default();
        st.rt.insert(ID.into(), StairRt { entity, phase, last_near: f32::NEG_INFINITY });
        app.insert_resource(st).add_systems(Update, drive_staircases.before(StairCollisionSystems));
        // The server tick advances with the (0.5 s) frames, as the fixed loop would move it.
        app.add_systems(First, |mut t: ResMut<LocalTimeline>| t.apply_delta(30));
        let body = app.world_mut().spawn((Character, Position(Vec3::new(87.6, 30.9, -104.7)))).id();
        let live = |app: &App| app.world().resource::<StairColliders>().live_count();
        app.update();
        assert!(app.world().get::<StairPhase>(entity).unwrap().built, "the build lead starts it");
        assert_eq!(live(&app), 10, "every proxy solid from the build's first tick");
        // Walk away: it comes apart after the linger, still solid while it does.
        app.world_mut().entity_mut(body).insert(Position(Vec3::new(120.0, 30.9, -104.7)));
        for _ in 0..5 {
            app.update();
        }
        let p = *app.world().get::<StairPhase>(entity).unwrap();
        assert!(!p.built, "released after the linger");
        assert_eq!(live(&app), 10, "solid while it comes apart");
        assert!(p.from_s > 1.0, "it had built for a while ({} s)", p.from_s);
        let end = p.since_tick as i64 + (p.from_s as f64 * shared::movement::TICK_HZ).ceil() as i64 + 2;
        let now = app.world().resource::<LocalTimeline>().tick().0 as i64;
        app.world_mut().resource_mut::<LocalTimeline>().apply_delta((end - now).max(0) as i32);
        app.update();
        assert_eq!(live(&app), 0, "gone once fully apart");
    }

    /// rc92: a manager first seen with a body already in its trigger replicates as building (the
    /// entity is spawned and retargeted in the same frame).
    #[test]
    fn a_flight_first_seen_with_someone_inside_replicates_built() {
        if shared::ambient::stair_landed_only() {
            return;
        }
        const ID: &str = "SUB_GrandStaircaseMiddle_TECH:BP_FlyingStairManager_OuterMiddle";
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, StairCollisionPlugin));
        let mut rooms = RoomAllocator::default();
        app.insert_resource(CellRooms { rooms: vec![], neighbours: vec![], flat: rooms.allocate() }).insert_resource(LocalTimeline::default());
        let colliders = (0..8).map(|s| (s, Collider::cuboid(1.0, 0.2, 1.0), Transform::from_xyz(82.9, 22.0 + s as f32, -120.0))).collect();
        let d = StairDef { id: ID.into(), trigger: Vec3::new(82.9, 26.5, -110.7), radius: 16.0, half_h: 4.5, sections: 8, cell: None, colliders };
        app.insert_resource(StairDefs { loaded: HashMap::from([(0, vec![d])]) });
        app.init_resource::<Staircases>().add_systems(Update, drive_staircases.before(StairCollisionSystems));
        app.world_mut().spawn((Character, Position(Vec3::new(90.7, 31.0, -101.7))));
        // The real spawn carries `Replicate`; without lightyear's plugins here, strip it as it lands.
        app.add_observer(|t: On<Add, Replicate>, mut c: Commands| {
            c.entity(t.entity).remove::<Replicate>();
        });
        for _ in 0..3 {
            app.update();
        }
        let phases: Vec<StairPhase> = app.world_mut().query::<&StairPhase>().iter(app.world()).copied().collect();
        assert_eq!(phases.len(), 1);
        assert!(phases[0].built, "replicated as building");
        assert_eq!(app.world().resource::<StairColliders>().live_count(), 8);
    }

    /// rc93: a player waiting to be put down builds the flight under it and holds its landing
    /// until that flight is standing ground. The owner quit standing on `UpperMiddle` at
    /// (87.82, 17.5, -112.79): on the next join the body has no `Character` until placed, so in
    /// rc92 nothing built the flight and the placement probed straight through it; a hold's pin
    /// (`/tp`, a rescue) on an apart flight did the same (a `/tp` onto `OuterTop` came out on the
    /// roof, 37 m up). `drive_staircases`, the collider sync and `note_solid` in a World.
    #[test]
    fn a_waiting_body_builds_its_flight_and_holds_the_landing() {
        if shared::ambient::stair_landed_only() || !stair_hold() {
            return;
        }
        const ID: &str = "SUB_GrandStaircaseMiddle_TECH:BP_FlyingStairManager_UpperMiddle";
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, StairCollisionPlugin));
        let mut rooms = RoomAllocator::default();
        app.insert_resource(CellRooms { rooms: vec![], neighbours: vec![], flat: rooms.allocate() }).insert_resource(LocalTimeline::default());
        let colliders = (0..5).flat_map(|s| (0..2).map(move |_| (s, Collider::cuboid(2.0, 0.2, 2.0), Transform::from_xyz(87.82, 17.0 + s as f32, -112.79)))).collect();
        let d = StairDef { id: ID.into(), trigger: Vec3::new(82.88, 20.0, -110.7), radius: 7.5, half_h: 3.0, sections: 5, cell: None, colliders };
        app.insert_resource(StairDefs { loaded: HashMap::from([(0, vec![d])]) });
        app.init_resource::<Staircases>().add_systems(Update, (drive_staircases.before(StairCollisionSystems), note_solid.after(StairCollisionSystems)));
        app.add_observer(|t: On<Add, Replicate>, mut c: Commands| {
            c.entity(t.entity).remove::<Replicate>();
        });
        let spot = Vec3::new(87.82, 17.5 + shared::movement::FLOAT_HEIGHT, -112.79);
        let pending = |app: &App, at: Vec3| app.world().resource::<Staircases>().pending_at(app.world().resource::<StairDefs>(), None, at);
        let live = |app: &App| app.world().resource::<StairColliders>().live_count();
        // Nobody there: apart, and a landing at the spot would have to wait for it.
        app.update();
        assert_eq!(live(&app), 0);
        assert!(pending(&app, spot), "an apart flight under the spot is not standing ground");
        assert!(!pending(&app, Vec3::new(140.0, 10.0, -87.0)), "the Great Hall waits for no flight");
        // The joining player: saved at the spot, not placed (no `Character`).
        let sp = crate::ServerPlayer { link: Entity::PLACEHOLDER, peer: lightyear::prelude::PeerId::Netcode(7), placed: false, spawned_at: 0.0, cell: None };
        let joiner = app.world_mut().spawn((sp, Position(spot))).id();
        app.update();
        app.update();
        assert_eq!(live(&app), 10, "the waiting body builds its flight");
        assert!(pending(&app, spot), "proxies spawned this instant are not in the spatial queries yet");
        std::thread::sleep(std::time::Duration::from_secs_f32(SETTLE_S + 0.05));
        app.update();
        assert!(!pending(&app, spot), "standing ground: the landing may be probed");
        // A hold's pin does the same for a body somewhere else (a `/tp` onto the flight).
        app.world_mut().entity_mut(joiner).insert(Position(Vec3::new(300.0, 5.0, 300.0)));
        app.world_mut().spawn(crate::transit::TpHold { feet: spot - Vec3::Y * shared::movement::FLOAT_HEIGHT, since: 0.0 });
        for _ in 0..3 {
            app.update();
        }
        assert_eq!(live(&app), 10, "held at a pin on the flight: it stays built");
    }

    /// rc93, the real-client run's finding (`scratch\rc93\stairs\runs\after1`: a `/tp` onto the
    /// apart `OuterTop` flight at (70.38, 40.5, -104.45) was "retargeted" 37 m up onto the roof):
    /// with physics, the stair systems and `transit::release_held` in one World, a hold pinned on
    /// an apart flight lands on that flight — not on the floor 7 m under it (what the near probe
    /// finds while the flight is apart) and not on the roof over it.
    #[test]
    fn a_hold_pinned_on_an_apart_flight_lands_on_the_flight() {
        use bevy::{asset::AssetPlugin, time::TimeUpdateStrategy, transform::TransformPlugin};
        use shared::movement::FLOAT_HEIGHT;
        if shared::ambient::stair_landed_only() || !stair_hold() {
            return;
        }
        const ID: &str = "SUB_GrandStaircaseUpper_TECH:BP_FlyingStairManager_OuterTop";
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default(), TransformPlugin, PhysicsPlugins::default(), StairCollisionPlugin))
            .insert_resource(crate::transit::TransitConfig { enabled: true })
            .insert_resource(TimeUpdateStrategy::ManualDuration(std::time::Duration::from_secs_f64(1.0 / 60.0)));
        app.init_asset::<Mesh>();
        let mut rooms = RoomAllocator::default();
        app.insert_resource(CellRooms { rooms: vec![], neighbours: vec![], flat: rooms.allocate() }).insert_resource(LocalTimeline::default());
        // The flight's first section: its top at y 40.1 under the pin.
        let colliders = vec![(0, Collider::cuboid(4.0, 0.2, 4.0), Transform::from_xyz(70.38, 40.0, -104.45))];
        let d = StairDef { id: ID.into(), trigger: Vec3::new(82.88, 45.5, -110.7), radius: 16.0, half_h: 5.5, sections: 1, cell: None, colliders };
        app.insert_resource(StairDefs { loaded: HashMap::from([(0, vec![d])]) });
        app.init_resource::<Staircases>()
            .add_systems(Update, (drive_staircases.before(StairCollisionSystems), note_solid.after(StairCollisionSystems), crate::transit::release_held.after(note_solid)));
        app.add_observer(|t: On<Add, Replicate>, mut c: Commands| {
            c.entity(t.entity).remove::<Replicate>();
        });
        app.finish();
        app.cleanup();
        // The storey under the flight (top at y 33) and the roof over it (top at y 77.7).
        app.world_mut().spawn((RigidBody::Static, Collider::cuboid(60.0, 1.0, 60.0), Transform::from_xyz(80.0, 32.5, -110.0)));
        app.world_mut().spawn((RigidBody::Static, Collider::cuboid(60.0, 1.0, 60.0), Transform::from_xyz(80.0, 77.2, -110.0)));
        for _ in 0..4 {
            app.update();
        }
        let pin = Vec3::new(70.38, 40.5, -104.45);
        let body = pin + Vec3::Y * (FLOAT_HEIGHT + 0.05);
        let now = app.world().resource::<Time>().elapsed_secs();
        let e = app.world_mut().spawn((crate::transit::TpHold { feet: pin, since: now }, Position(body), Transform::from_translation(body), LinearVelocity::ZERO)).id();
        let mut frames = 0;
        while app.world().get::<crate::transit::TpHold>(e).is_some() && frames < 400 {
            app.update();
            std::thread::sleep(std::time::Duration::from_millis(4));
            frames += 1;
        }
        assert!(app.world().get::<crate::transit::TpHold>(e).is_none(), "released");
        assert!(app.world().resource::<StairColliders>().live_count() == 1, "the held body built the flight");
        let feet = app.world().get::<Position>(e).unwrap().0 - Vec3::Y * (FLOAT_HEIGHT + 0.05);
        assert!((feet.y - 40.1).abs() < 0.1 && feet.distance(pin) < 0.6, "landed on the flight under the pin, not under or over it: {feet} ({frames} frames)");
    }

    /// rc92 audit (real cache, skipped without `OPENHL_GS_TIER_DIR`): HL holds a flight built while a
    /// pawn overlaps its trigger, so every walkable proxy must lie within the trigger plus the
    /// server's release margin — or a player standing on it could see it come apart under them.
    #[test]
    #[ignore]
    fn gs_real_tier_proxies_lie_inside_their_triggers() {
        let Ok(dir) = std::env::var("OPENHL_GS_TIER_DIR") else { return };
        let dir = std::path::PathBuf::from(dir);
        let v: Value = serde_json::from_slice(&std::fs::read(dir.join("objects.json")).expect("objects.json")).expect("json");
        let margin = STAIR_RELEASE - STAIR_RADIUS;
        for d in read_staircases_from(&v, &dir, &empty_world(&dir), None) {
            let mut worst = (0.0f32, 0.0f32);
            for (_, c, tf) in &d.colliders {
                // Every vertex of the walkable trimesh (a body's centre stands ~0.9 m above it).
                let shape = c.shape_scaled();
                let Some(tm) = shape.as_trimesh() else { continue };
                for v in tm.vertices() {
                    let p = tf.transform_point(Vec3::new(v.x, v.y, v.z));
                    worst.0 = worst.0.max(Vec2::new(p.x - d.trigger.x, p.z - d.trigger.z).length() - d.radius);
                    worst.1 = worst.1.max((p.y + 0.9 - d.trigger.y).abs() - d.half_h);
                }
            }
            println!("{}: {} proxies, worst outside the trigger: {:.2} m across, {:.2} m up (margin {margin} m)", d.id, d.colliders.len(), worst.0, worst.1);
            assert!(worst.0 < margin && worst.1 < margin, "{}: a proxy lies outside the trigger + margin", d.id);
        }
    }

    /// Evidence run against a real cache: `OPENHL_GS_TIER_DIR=<...>/regions/hwi_grandstaircaselower_int/detail
    /// cargo test -p server gs_real_tier -- --ignored --nocapture` prints and checks the census of
    /// that tier (RC23 caches: lower 52, middle 50, upper 32 `_COL` parts, all walkable).
    #[test]
    #[ignore]
    fn gs_real_tier_has_walkable_proxies() {
        let Ok(dir) = std::env::var("OPENHL_GS_TIER_DIR") else { return };
        let dir = std::path::PathBuf::from(dir);
        let v: Value = serde_json::from_slice(&std::fs::read(dir.join("objects.json")).expect("objects.json")).expect("json");
        let (col_parts, proxies, live) = stair_census(&v, &dir);
        println!("{}: {col_parts} _COL parts, {proxies} walkable proxies, {live} live once built", dir.display());
        assert!(col_parts > 0, "no _COL parts: the objects export dropped them");
        assert_eq!(proxies, col_parts);
        assert_eq!(live, proxies);
    }
}
