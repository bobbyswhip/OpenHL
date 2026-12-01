//! World events (docs/design/polish-ledger.md "World life"): HL scatters scripted vignettes and animal scenes over
//! the world by placing `BP_WorldEventLocator`s, each carrying `LocationDescriptors` tags, and a rule book
//! (`DT_WorldEventDataTable`, [`hlassets::export::worldevents`]) saying which event map may run at which tag, with
//! what chance and under which conditions (`DA_WE_NighttimeOnly`, `DA_WE_NotRaining`, ...).
//!
//! This module is the scheduler for the events whose content is data we can run today: **creature events**, whose
//! event map is just a `DynamicObjectVolume` naming creatures (Hogsmeade's chickens, sheep, street cats, alley rats and
//! birds, the Mooncalf Moves and Puff Clouds scenes, ...). At every matching locator it registers those creatures as
//! wildlife herds placed in the locator's frame; the wildlife module then spawns them when a player is near, culls
//! them when far, and replicates them like every other animal (server-authoritative, so everyone nearby sees the same
//! animals; no extra bandwidth). The event's conditions switch its herds on and off as the clock and weather change.
//!
//! **Scripted vignettes** (Dugbog vs Deer, ...) play a `SceneRig`; `hlassets::export::scenerig` solves its TimeRig graph
//! into a flat timeline. At a matching locator the server spawns the rig's actors as replicated creature entities (art
//! kinds `we_<map>_<n>` from the generated `assets/creatures_we.ron`) sharing one `VignetteActor::start_tick`; clients
//! play the timeline from the shared clock. Events whose rig we have no art for are listed as "not runnable".

use std::collections::{HashMap, HashSet};

use avian3d::prelude::*;
use bevy::prelude::*;
use hlassets::export::{encounters::Dov, scenerig::Timeline, worldevents::WorldEvent};
use serde_json::Value;
use lightyear::prelude::*;
use shared::{
    Character,
    enemy::{Creature, CreatureState},
    net::{NetLoco, PlayerName},
    movement::FLOAT_HEIGHT,
    vignette::VignetteActor,
    worldcol::aabb_dist,
};

use crate::{CellRooms, ServerSettings, clock::GameClock, population::Population, weather::WeatherDirector, wildlife::Wildlife};

/// A player this close to a scripted locator starts its vignette (m).
const VIGNETTE_TRIGGER_M: f32 = 90.0;
/// Real seconds before a locator may run its vignette again (HL's own cooldowns are in game days; ours is a shared world).
const VIGNETTE_COOLDOWN_S: f32 = 600.0;

/// Regions within this of a character have their locators loaded (m).
const LOAD_RADIUS: f32 = 300.0;
/// Re-check conditions this often (s).
const CHECK_SECS: f32 = 5.0;

pub struct WorldEventsConfig {
    pub events: Vec<WorldEvent>,
    pub volumes: Vec<Dov>,
    /// Solved SceneRig timelines (`scenerigs.json`).
    pub rigs: Vec<Timeline>,
}

/// A creature volume of an event map, in the event's local frame.
#[derive(Clone, Debug)]
struct EventCreatures {
    /// Event-local offset of the volume's centre (UE cm: x forward, y right, z up).
    local_ue: [f64; 3],
    radius_m: f32,
    trigger_m: f32,
    /// (creature id, min, max)
    items: Vec<(String, u32, u32)>,
}

/// A locator running a scripted vignette.
struct ScriptedLoc {
    id: String,
    pos: Vec3,
    rot: Quat,
    /// Index into `WorldEvents::rigs`, and the table event it belongs to.
    rig: usize,
    event: usize,
    /// `Some((end tick, entities))` while running.
    running: Option<(u32, Vec<Entity>)>,
    /// Wall time before which it will not start again.
    ready_at: f32,
}

#[allow(dead_code)]
struct Locator {
    id: String,
    event: Option<usize>,
    herds: Vec<usize>,
    on: bool,
}

#[derive(Resource)]
pub struct WorldEvents {
    events: Vec<WorldEvent>,
    /// Event index -> its creature volumes (only events whose map is purely creatures we can draw).
    creature_events: HashMap<usize, Vec<EventCreatures>>,
    locators: Vec<Locator>,
    rigs: Vec<Timeline>,
    /// Table event index -> rig index (scripted events we can play).
    scripted_events: HashMap<usize, Vec<usize>>,
    scripted: Vec<ScriptedLoc>,
    loaded: HashSet<usize>,
    /// Scripted events seen at locators that we cannot run yet: name -> locator count.
    not_runnable: HashMap<String, u32>,
    started: HashMap<String, u32>,
    /// Runs forced by `/event`: (end tick, entities).
    forced: Vec<(u32, Vec<Entity>)>,
    /// Regions whose tier predates the locator markers: look again at this time.
    retry: HashMap<usize, f32>,
    next_check: f32,
    last_log: f32,
}

/// Console lines for [`event_command`] (`main.rs`'s console is at the system parameter limit, so it pushes here).
static CMDS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Queues a console `/event ...` line.
pub fn push_command(line: String) {
    if let Ok(mut c) = CMDS.lock() {
        c.push(line);
    }
}

/// `/event list` | `/event <WE_NAME> <player> [rig-substring]` | `/event <WE_NAME> <locator id> [rig-substring]`: force-starts a
/// scripted vignette at a player's feet or at a loaded locator, ignoring chance, conditions, cooldown and range.
#[allow(clippy::too_many_arguments)]
fn event_command(
    line: &str,
    commands: &mut Commands,
    we: &mut WorldEvents,
    pop: &mut Option<ResMut<Population>>,
    chars: &Query<(&PlayerName, &Position, &Rotation), With<Character>>,
    tick: u32,
    now: f32,
    settings: &ServerSettings,
    rooms: &CellRooms,
) {
    let words: Vec<&str> = line.split_whitespace().skip(1).collect();
    let usage = || println!("usage: /event list | /event <WE_NAME> <here|player|locator id> [rig name part]");
    let Some(name) = words.first() else { return usage() };
    if *name == "list" {
        let names: Vec<&str> = we.scripted_events.keys().map(|i| we.events[*i].name.as_str()).collect();
        println!("scripted events: {}", names.join(", "));
        for l in &we.scripted {
            println!("  armed {} locator {} at ({:.1}, {:.1}, {:.1}) rig {}", we.events[l.event].name, l.id, l.pos.x, l.pos.y, l.pos.z, we.rigs[l.rig].rig.rsplit('/').next().unwrap_or(""));
        }
        return;
    }
    let Some(ei) = we.events.iter().position(|e| e.name.eq_ignore_ascii_case(name)) else { return println!("/event: no world event named {name}") };
    let Some(rigs) = we.scripted_events.get(&ei).cloned() else { return println!("/event: {name} has no solved rig (not scripted by us yet)") };
    let Some(target) = words.get(1) else { return usage() };
    let filter = words.get(2).map(|f| f.to_ascii_lowercase());
    let rig = rigs.iter().copied().find(|r| filter.as_ref().is_none_or(|f| we.rigs[*r].rig.to_ascii_lowercase().contains(f.as_str()))).unwrap_or(rigs[0]);
    // At a player (feet, facing) or a loaded locator.
    let centred = target.eq_ignore_ascii_case("here") || chars.iter().any(|(n, ..)| n.0.eq_ignore_ascii_case(target));
    let (pos, rot) = if let Some((_, p, r)) = chars.iter().find(|(n, ..)| n.0.eq_ignore_ascii_case(target) || target.eq_ignore_ascii_case("here")) {
        (p.0 - Vec3::Y * FLOAT_HEIGHT, Quat::from_rotation_y(r.0.to_euler(EulerRot::YXZ).0))
    } else if let Some(l) = we.scripted.iter().find(|l| l.id == *target) {
        (l.pos, l.rot)
    } else {
        return println!("/event: {target} is neither a player nor a loaded locator (`/event list`)");
    };
    let tl = &we.rigs[rig];
    let (end, ents) = spawn_vignette(commands, tl, rig, pos, rot, tick, now, settings, rooms, pop, centred);
    println!("/event: {} ({}) started at ({:.1}, {:.1}, {:.1}), {} actors", we.events[ei].name, tl.rig.rsplit('/').next().unwrap_or(""), pos.x, pos.y, pos.z, ents.len());
    we.forced.push((end, ents));
}

fn hash(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3))
}

fn hash01(s: &str, salt: u64) -> f32 {
    let h = (hash(s) ^ salt).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    ((h >> 40) as f32) / (1u64 << 24) as f32
}

pub struct WorldEventsPlugin(pub WorldEventsConfig);

impl Plugin for WorldEventsPlugin {
    fn build(&self, app: &mut App) {
        let cfg = &self.0;
        let leaf = |l: &str| l.rsplit('/').next().unwrap_or(l).to_ascii_lowercase();
        let mut creature_events: HashMap<usize, Vec<EventCreatures>> = HashMap::new();
        for (i, e) in cfg.events.iter().enumerate() {
            if e.map.is_empty() || e.status != "FUNCTIONAL" {
                continue;
            }
            let dovs: Vec<&Dov> = cfg.volumes.iter().filter(|d| leaf(&d.level) == e.map.to_ascii_lowercase()).collect();
            if dovs.is_empty() {
                continue;
            }
            // Pure creature maps only: every item is a CreatureDefinition the wildlife module can draw.
            let pure = dovs.iter().all(|d| !d.items.is_empty() && d.items.iter().all(|it| it.ty == "CreatureDefinition" && Wildlife::knows(&it.name)));
            if !pure {
                continue;
            }
            creature_events.insert(
                i,
                dovs.iter()
                    .map(|d| EventCreatures {
                        local_ue: d.center_ue,
                        radius_m: (d.extent_ue[0].min(d.extent_ue[1]) as f32 * 0.01).clamp(2.0, 25.0),
                        trigger_m: d.trigger_cm * 0.01,
                        items: d.items.iter().map(|it| (it.name.clone(), it.min, it.max)).collect(),
                    })
                    .collect(),
            );
        }
        let mut scripted_events = HashMap::new();
        for (ri, r) in cfg.rigs.iter().enumerate() {
            if let Some(ei) = cfg.events.iter().position(|e| e.name == r.event) {
                scripted_events.entry(ei).or_insert_with(Vec::new).push(ri);
            }
        }
        info!("world events: {} scripted events with a solved SceneRig ({})", scripted_events.len(), scripted_events.keys().map(|i| cfg.events[*i].name.as_str()).collect::<Vec<_>>().join(", "));
        info!(
            "world events: {} in HL's table, {} are creature events we run ({})",
            cfg.events.len(),
            creature_events.len(),
            creature_events.keys().map(|i| cfg.events[*i].name.as_str()).collect::<Vec<_>>().join(", ")
        );
        app.insert_resource(WorldEvents {
            events: cfg.events.clone(),
            creature_events,
            locators: vec![],
            rigs: cfg.rigs.clone(),
            scripted_events,
            scripted: vec![],
            loaded: HashSet::new(),
            not_runnable: HashMap::new(),
            started: HashMap::new(),
            forced: vec![],
            retry: HashMap::new(),
            next_check: 0.0,
            last_log: 0.0,
        })
        .add_systems(Update, (run_world_events.run_if(resource_exists::<Wildlife>), run_vignettes));
    }
}

/// HL's `DA_WE_*` condition data assets, by leaf name. Mission-state conditions are not tracked on the server, so
/// events gated on them stay off (their story beats are not in this build).
fn condition_ok(name: &str, minutes: f32, rain: f32, winter: bool) -> bool {
    let day = (6.0 * 60.0..20.0 * 60.0).contains(&minutes);
    match name {
        "DA_WE_DaytimeOnly" | "DA_Time_Morning" => day,
        "DA_WE_NighttimeOnly" => !day,
        "DA_WE_NotRaining" => rain < 0.05,
        "DA_WE_Not_Winter" => !winter,
        "DA_WE_WinterOnly" => winter,
        // The season calendar is winter or not on the server; spring counts as "not winter".
        "DA_WE_SpringOnly" => !winter,
        "DA_WE_HogwartsStudentsExterior" | "DA_WE_HogwartsStudentsInterior" | "DA_WE_HogwartsStudentsEvening" | "DA_WE_Post_SNC_02_Only" => true,
        _ => false,
    }
}

fn read_locators(dir: &std::path::Path) -> Vec<(String, Vec3, Quat, Vec<String>, f32)> {
    let Some(v) = crate::objcache::get(dir) else { return vec![] };
    v.get("markers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|m| m.get("kind").and_then(Value::as_str) == Some("we_locator"))
        .filter_map(|m| {
            let t = m.get("t")?.as_array()?;
            let f = |i: usize| t.get(i).and_then(Value::as_f64).map(|x| x as f32);
            let pos = Vec3::new(f(0)?, f(1)?, f(2)?);
            let q = Quat::from_xyzw(f(3)?, f(4)?, f(5)?, f(6)?).normalize();
            let desc = m.get("descriptors")?.as_array()?.iter().filter_map(|d| d.as_str().map(str::to_owned)).collect();
            let stream = m.get("stream_in_cm").and_then(Value::as_f64).unwrap_or(0.0) as f32 * 0.01;
            Some((m.get("id")?.as_str()?.to_owned(), pos, q, desc, stream))
        })
        .collect()
}

pub(crate) fn run_world_events(
    time: Res<Time<Real>>,
    settings: Res<ServerSettings>,
    clock: Option<Res<GameClock>>,
    weather: Option<Res<WeatherDirector>>,
    mut we: ResMut<WorldEvents>,
    mut wl: ResMut<Wildlife>,
    chars: Query<(&Position, Option<&shared::net::PlayerWorld>), With<Character>>,
) {
    let now = time.elapsed_secs();
    if now < we.next_check {
        return;
    }
    we.next_check = now + 2.0;
    // rc156: only bodies in the Overland (`dungeons::overland_eye`).
    let eyes: Vec<Vec3> = chars.iter().filter(|(_, w)| crate::dungeons::overland_eye(*w)).map(|(p, _)| p.0).collect();
    let (minutes, rain, winter) = (clock.as_ref().map_or(720.0, |c| c.minutes), weather.as_ref().map_or(0.0, |w| w.state.rain), weather.as_ref().is_some_and(|w| w.winter));
    // 1. Locators of regions near a character (once their detail tier is on disk with the world-life markers).
    if let Some(w) = &settings.world {
        let mut scanned = 0;
        for (i, r) in w.regions.iter().enumerate() {
            if we.loaded.contains(&i) {
                continue;
            }
            let (Some(b), Some(dir)) = (r.bounds, &r.detail) else { continue };
            if !eyes.iter().any(|e| aabb_dist(*e, b) < LOAD_RADIUS) {
                continue;
            }
            if !dir.join("level.json").is_file() || !crate::objcache::ready(dir) || we.retry.get(&i).is_some_and(|t| now < *t) {
                continue;
            }
            // Tiers exported before the locator markers (`BREAK_VERSION` 1) have none; the collision loader redoes them.
            let current = std::fs::read(dir.join("tier_report.json"))
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                .is_some_and(|v| v.get("break_version").and_then(Value::as_u64).is_some());
            if !current {
                we.retry.insert(i, now + 30.0);
                continue;
            }
            // One region per pass (every 2 s): the parse of a big tier's markers is ~0.5 s and must not stack with the next.
            if scanned >= 1 {
                break;
            }
            scanned += 1;
            we.loaded.insert(i);
            let list = read_locators(dir);
            if list.is_empty() {
                continue;
            }
            let mut placed = 0;
            for (id, pos, q, desc, stream_m) in list {
                let mut loc = Locator { id: id.clone(), event: None, herds: vec![], on: true };
                // Candidate events by descriptor, then HL's selection chance (deterministic per locator).
                let cands: Vec<usize> = we
                    .events
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| e.status == "FUNCTIONAL" && !e.required.is_empty() && e.required.iter().all(|d| desc.contains(d)) && !e.denied.iter().any(|d| desc.contains(d)))
                    .map(|(i, _)| i)
                    .collect();
                for (n, ei) in cands.iter().enumerate() {
                    if let Some(rigs) = we.scripted_events.get(ei) {
                        // Events with several rigs (the Deathday party's waltz / circle / baroque ...) pick one per locator.
                        let ri = rigs[(hash(&id) % rigs.len() as u64) as usize];
                        if hash01(&id, n as u64) * 100.0 < we.events[*ei].chance && !we.scripted.iter().any(|s| s.id == id) {
                            info!("world events: armed {} locator {} at ({:.1}, {:.1}, {:.1}) rig {}", we.events[*ei].name, id, pos.x, pos.y, pos.z, we.rigs[ri].rig.rsplit('/').next().unwrap_or(""));
                            we.scripted.push(ScriptedLoc { id: id.clone(), pos, rot: q, rig: ri, event: *ei, running: None, ready_at: 0.0 });
                        }
                    } else if we.creature_events.contains_key(ei) {
                        if hash01(&id, n as u64) * 100.0 < we.events[*ei].chance {
                            loc.event = Some(*ei);
                            break;
                        }
                    } else {
                        let name = we.events[*ei].name.clone();
                        *we.not_runnable.entry(name).or_default() += 1;
                    }
                }
                if let Some(ei) = loc.event {
                    let vols = we.creature_events[&ei].clone();
                    for v in &vols {
                        // UE local (x forward, y right, z up, cm) -> Bevy local, in the locator's frame.
                        let off = Vec3::new(v.local_ue[0] as f32, v.local_ue[2] as f32, v.local_ue[1] as f32) * 0.01;
                        let center = pos + q * off;
                        let wake = v.trigger_m.max(stream_m.min(80.0)).max(40.0);
                        for (creature, min, max) in &v.items {
                            if let Some(h) = wl.add_herd(creature, center, v.radius_m, (*min, *max), wake, wake + 20.0) {
                                loc.herds.push(h);
                            }
                        }
                    }
                    let ok = we.events[ei].conditions.iter().all(|c| condition_ok(c, minutes, rain, winter));
                    if !ok {
                        for h in &loc.herds {
                            wl.set_herd_enabled(*h, false);
                        }
                        loc.on = false;
                    }
                    placed += 1;
                    let name = we.events[ei].name.clone();
                    *we.started.entry(name).or_default() += 1;
                }
                we.locators.push(loc);
            }
            if placed > 0 {
                info!("world events: {} locators in {}, {} run creature events", we.locators.len(), r.key, placed);
            }
        }
    }
    // 2. Conditions on / off.
    if now - we.last_log > CHECK_SECS {
        we.last_log = now;
        let mut flips = vec![];
        for (i, loc) in we.locators.iter().enumerate() {
            let Some(ei) = loc.event else { continue };
            let ok = we.events[ei].conditions.iter().all(|c| condition_ok(c, minutes, rain, winter));
            if ok != loc.on {
                flips.push((i, ok));
            }
        }
        for (i, ok) in flips {
            let herds = we.locators[i].herds.clone();
            for h in herds {
                wl.set_herd_enabled(h, ok);
            }
            we.locators[i].on = ok;
        }
    }
}

/// Starts, runs and ends the scripted vignettes at their locators.
pub(crate) fn run_vignettes(
    mut commands: Commands,
    time: Res<Time<Real>>,
    timeline: Res<LocalTimeline>,
    settings: Res<ServerSettings>,
    rooms: Res<CellRooms>,
    clock: Option<Res<GameClock>>,
    weather: Option<Res<WeatherDirector>>,
    mut we: ResMut<WorldEvents>,
    mut pop: Option<ResMut<Population>>,
    mut next: Local<f32>,
    chars: Query<(&PlayerName, &Position, &Rotation), With<Character>>,
    bodies: Query<(&Position, Option<&shared::net::PlayerWorld>), With<Character>>,
) {
    let now = time.elapsed_secs();
    let tick = timeline.tick().0;
    // Forced runs (`/event`) end on their own clock; console commands are handled every frame they arrive.
    {
        let we = &mut *we;
        we.forced.retain(|(end, ents)| {
            let over = tick >= *end;
            if over {
                for e in ents {
                    commands.entity(*e).despawn();
                }
            }
            !over
        });
    }
    let cmds: Vec<String> = std::mem::take(&mut *CMDS.lock().unwrap());
    for line in cmds {
        event_command(&line, &mut commands, &mut we, &mut pop, &chars, tick, now, &settings, &rooms);
    }
    if now < *next || we.scripted.is_empty() {
        return;
    }
    *next = now + 1.0;
    // rc156: only bodies in the Overland (`dungeons::overland_eye`).
    let eyes: Vec<Vec3> = bodies.iter().filter(|(_, w)| crate::dungeons::overland_eye(*w)).map(|(p, _)| p.0).collect();
    let (minutes, rain, winter) = (clock.as_ref().map_or(720.0, |c| c.minutes), weather.as_ref().map_or(0.0, |w| w.state.rain), weather.as_ref().is_some_and(|w| w.winter));
    let we = &mut *we;
    for loc in &mut we.scripted {
        let tl = &we.rigs[loc.rig];
        if let Some((end, ents)) = &loc.running {
            if tick >= *end {
                for e in ents {
                    commands.entity(*e).despawn();
                }
                loc.running = None;
                loc.ready_at = now + VIGNETTE_COOLDOWN_S;
                info!("world events: {} ended at {}", tl.event, loc.id);
            }
            continue;
        }
        if now < loc.ready_at || !eyes.iter().any(|e| e.distance(loc.pos) < VIGNETTE_TRIGGER_M) {
            continue;
        }
        if !we.events[loc.event].conditions.iter().all(|c| condition_ok(c, minutes, rain, winter)) {
            continue;
        }
        let (end, ents) = spawn_vignette(&mut commands, tl, loc.rig, loc.pos, loc.rot, tick, now, &settings, &rooms, &mut pop, false);
        info!("world events: {} starts at {} ({} actors, {:.1} s)", tl.event, loc.id, ents.len(), tl.duration);
        loc.running = Some((end, ents));
    }
}

/// Spawns the actors of rig `rig` at a locator frame (`pos0`, `rot0`) with one shared start tick; returns the tick the run
/// ends at and its entities. Shared by the locator-triggered runs and the `/event` console command.
#[allow(clippy::too_many_arguments)]
fn spawn_vignette(
    commands: &mut Commands,
    tl: &Timeline,
    rig: usize,
    pos0: Vec3,
    rot0: Quat,
    tick: u32,
    now: f32,
    settings: &ServerSettings,
    rooms: &CellRooms,
    pop: &mut Option<ResMut<Population>>,
    centred: bool,
) -> (u32, Vec<Entity>) {
        // The rig's frame: the locator's, turned by the rig actor's own yaw and offset (UE x forward, y right, z up).
        let q_rig = rot0 * Quat::from_rotation_y(-tl.root_yaw_deg.to_radians());
        let off = rot0 * Vec3::new(tl.root_offset[0], tl.root_offset[2], tl.root_offset[1]) * 0.01;
        let mut root = pos0 + off;
        if centred {
            // `/event ... here`: put the middle of the scene (rig offset and actor spread cancelled) 6 m in front of the player,
            // so the whole scene is in view instead of wherever HL anchored it relative to its locator.
            let n = tl.actors.len().max(1) as f32;
            let mid = tl.actors.iter().fold(Vec3::ZERO, |acc, a| acc + Vec3::new(a.origin[0], a.origin[2], a.origin[1])) * 0.01 / n;
            root = pos0 + rot0 * Vec3::NEG_Z * 6.0 - q_rig * mid;
        }
        // HL actors face the rig frame's +X; the client avatar's forward is -Z.
        let cell = settings.world.as_ref().and_then(|w| w.cell_at(root));
        let mut ents = vec![];
        for (ai, a) in tl.actors.iter().enumerate() {
            if a.asset.is_empty() || !a.actions.iter().any(|x| matches!(x, hlassets::export::scenerig::Action::Animation { .. })) {
                continue;
            }
            let kind = tl.actor_kind(ai);
            // Actors spread over the event map (kite stations) stand at their own origin and facing in the rig's frame.
            let a_root = root + q_rig * Vec3::new(a.origin[0], a.origin[2], a.origin[1]) * 0.01;
            let a_rot = q_rig * Quat::from_rotation_y(-a.yaw_deg.to_radians()) * Quat::from_rotation_y(-std::f32::consts::FRAC_PI_2);
            let vig = VignetteActor { rig: rig as u16, actor: ai as u16, start_tick: tick };
            if let Some(house) = a.asset.strip_prefix("student:") {
                // A student of the event (kite flyers): an anonymous NPC body in the school uniform of `house`.
                let Some((mut npc, look)) = pop.as_ref().and_then(|p| p.event_student(house, ai % 2 == 1)) else { continue };
                npc.character = format!("EV:{}:{ai}", tl.rig.rsplit('/').next().unwrap_or(""));
                let body = a_root + Vec3::Y * (FLOAT_HEIGHT + 0.05);
                let e = commands
                    .spawn((
                        Name::new(format!("Vignette {} {}", tl.event, ai)),
                        PlayerName(a.name.clone()),
                        npc,
                        look,
                        vig,
                        Transform::from_translation(body).with_rotation(a_rot),
                        Position(body),
                        Rotation(a_rot),
                        LinearVelocity::ZERO,
                        NetLoco { tick, grounded: true, ..default() },
                        rooms.player_rooms(cell),
                        Replicate::to_clients(NetworkTarget::All),
                    ))
                    .id();
                ents.push(e);
                continue;
            }
            if let Some(db) = a.asset.strip_prefix("db:") {
                // A game-DB character: HL's `ExtraGhostCharacter*` / named ghosts become anonymous NPC bodies (the
                // population does not schedule them) on the rig's own animset; students are not in any rig yet.
                let id = db.rsplit(':').next().unwrap_or("");
                let female = id.contains("CharacterF") || a.name.contains("Female");
                let Some((mut npc, look)) = pop.as_ref().and_then(|p| p.event_ghost(id, female)) else { continue };
                // The named ghost's own schedule body steps aside for the run.
                if let Some(p) = pop.as_mut() {
                    p.hold_for_event(id, now + tl.duration.max(45.0) + 4.0);
                }
                npc.character = format!("EV:{}:{ai}:{id}", tl.rig.rsplit('/').next().unwrap_or(""));
                // The body origin floats `FLOAT_HEIGHT` above the feet.
                let body = a_root + Vec3::Y * (FLOAT_HEIGHT + 0.05);
                let e = commands
                    .spawn((
                        Name::new(format!("Vignette {} {}", tl.event, ai)),
                        PlayerName(a.name.clone()),
                        npc,
                        look,
                        vig,
                        Transform::from_translation(body).with_rotation(a_rot),
                        Position(body),
                        Rotation(a_rot),
                        LinearVelocity::ZERO,
                        NetLoco { tick, grounded: true, ..default() },
                        rooms.player_rooms(cell),
                        Replicate::to_clients(NetworkTarget::All),
                    ))
                    .id();
                ents.push(e);
                continue;
            }
            let e = commands
                .spawn((
                    Name::new(format!("Vignette {} {}", tl.event, ai)),
                    PlayerName(String::new()),
                    Creature { kind, def: tl.event.clone(), variant: 0, hostile: false, level: 0, max_hp: 0.0 },
                    CreatureState::default(),
                    vig,
                    Transform::from_translation(a_root).with_rotation(a_rot),
                    Position(a_root),
                    Rotation(a_rot),
                    LinearVelocity::ZERO,
                    NetLoco { tick, grounded: true, ..default() },
                    rooms.player_rooms(cell),
                    Replicate::to_clients(NetworkTarget::All),
                ))
                .id();
            ents.push(e);
        }
        // HL's Deathday party Blueprint loops each dance clip for as long as the party runs (the rig is one pass): ours runs 45 s.
        let dur = if tl.rig.contains("Deathday") { 45.0 } else { tl.duration };
        let end = tick + ((dur + 2.0) * shared::movement::TICK_HZ as f32) as u32;
        (end, ents)
}

#[cfg(test)]
mod access_tests {
    use super::*;

    /// The world-event systems initialise without a query access conflict (a B0001 panics every server start).
    #[test]
    fn world_event_systems_have_no_access_conflict() {
        let mut world = World::new();
        let mut schedule = Schedule::default();
        schedule.add_systems((run_world_events, run_vignettes));
        schedule.initialize(&mut world).expect("world event systems initialise");
    }
}
