//! Spell doors (docs/design/spell-world-interactions.md "Spell doors"): HL's ways a spell opens.
//!
//! - **Depulso** pushes a Cairn door (`BP_DepulsoDoor`) open: its leaves swing HL's 90° away
//!   from the caster; **Accio** pulls them shut (HL `DepulsoAccioFlip`).
//! - **Revelio** reveals hidden ways within HL's `HiddenObjectRange` (5 m): trick walls fade,
//!   statue doors and Cairn hidden walls sink, the Revelio sliding door parts.
//!
//! Shared world state: one `WorldObjectId` + `InteractState` entity per door that ever changed
//! (`open`; `progress` = the side it swung to, ±1), in its region's room. Open pieces' level
//! colliders are disabled on the server (and by the clients), so the way is really open. A door
//! closes / hides itself again after `worldfx`'s respawn rule (5 min, nobody within 12 m).

// Bevy systems take their queries as parameters.
#![allow(clippy::type_complexity)]

use std::collections::{HashMap, HashSet};

use avian3d::prelude::*;
use bevy::prelude::*;
use lightyear::prelude::*;
use serde_json::Value;
use shared::{
    combat::Spell,
    net::{InteractState, WorldObjectId},
    utility::REVELIO_HIDDEN_M,
    worldcol::{WorldCollider, parse_tf},
    worldfx::{RESPAWN_CLEAR_M, RESPAWN_SECS},
};

use crate::{CellRooms, ServerSettings, combat::WorldSpellHit, utility::RevelioPulse};

/// This module's tunables as `spelldoors.*` properties (docs/properties/spelldoors.md; docs/design/plugins.md §12).
pub mod tuning {
    shared::tunables! {
        prefix = "spelldoors";
        /// Regions within this of a player have their spell doors loaded (m).
        #[prop(unit = "m", min = 0.0)]
        pub static LOAD_RADIUS: f32 = 60.0;
        /// A Depulso / Accio impact within this of a door's centre moves it (m).
        #[prop(unit = "m", min = 0.0)]
        pub static SPELL_REACH_M: f32 = 3.5;
    }
}
#[allow(unused_imports)]
pub use self::tuning::*;

struct DoorDef {
    id: String,
    revelio: bool,
    center: Vec3,
    /// Hinge-axis direction (left → right hinge), for the side a Depulso pushes to.
    across: Vec3,
    cell: Option<usize>,
    /// The moving pieces' level-collider transforms.
    level_parts: Vec<Transform>,
}

#[derive(Default)]
struct DoorRt {
    entity: Option<Entity>,
    open: bool,
    side: f32,
    since: f32,
    colliders_off: bool,
    dirty: bool,
}

#[derive(Resource, Default)]
pub struct SpellDoors {
    loaded: HashSet<usize>,
    doors: Vec<(DoorDef, DoorRt)>,
}

pub struct SpellDoorsPlugin;

impl Plugin for SpellDoorsPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<SpellDoors>().add_systems(Update, (load_doors, spells, reset, replicate, colliders).chain());
    }
}

pub(crate) fn load_doors(time: Res<Time<Real>>, mut next: Local<f32>, settings: Res<ServerSettings>, mut sd: ResMut<SpellDoors>, players: Query<(&Position, Option<&shared::net::PlayerWorld>), With<shared::combat::PlayerId>>) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 1.0;
    let Some(w) = &settings.world else { return };
    // rc156: only bodies in the Overland (`dungeons::overland_eye`).
    let eyes: Vec<Vec3> = players.iter().filter(|(_, w)| crate::dungeons::overland_eye(*w)).map(|(p, _)| p.0).collect();
    for (i, r) in w.regions.iter().enumerate() {
        if sd.loaded.contains(&i) {
            continue;
        }
        let (Some(b), Some(dir)) = (r.bounds, &r.detail) else { continue };
        if !eyes.iter().any(|e| shared::worldcol::aabb_dist(*e, b) < LOAD_RADIUS.get()) || !dir.join("level.json").is_file() || !crate::objcache::ready(dir) {
            continue;
        }
        sd.loaded.insert(i);
        // Parsed once, off the main thread, shared by every module (`crate::objcache`).
        let Some(v) = crate::objcache::get(dir) else { continue };
        let tf = |v: Option<&Value>| v.and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_f64().map(|f| f as f32)).collect::<Vec<f32>>()).and_then(|t| parse_tf(&t));
        let mut n = 0;
        for o in v.get("objects").and_then(Value::as_array).into_iter().flatten() {
            let Some(sp) = o.pointer("/params/spell_door") else { continue };
            let (Some(id), Some(root)) = (o.get("id").and_then(Value::as_str), tf(o.get("t"))) else { continue };
            let parts: Vec<&Value> = o.get("parts").and_then(Value::as_array).into_iter().flatten().collect();
            let Some(d) = parse_spell_door(id, root, &parts, sp) else { continue };
            // Puzzle doors (moth / magic / rune doors) are opened by their puzzles, which only the
            // open-world dungeons run (`crate::dungeon_world`); here they stay as placed.
            if !matches!(d.trigger.as_str(), "depulso" | "revelio") {
                continue;
            }
            let cell = w.cell_at(d.center);
            sd.doors.push((DoorDef { id: d.id, revelio: d.revelio, center: d.center, across: d.across, cell, level_parts: d.level_parts }, DoorRt::default()));
            n += 1;
        }
        if n > 0 {
            info!("spelldoors: {n} spell door(s) in {}", r.key);
        }
    }
}

/// One spell door read from `objects.json` (shared with the open-world dungeons,
/// `crate::dungeon_world`, which run the same doors inside a dungeon's own world).
pub(crate) struct ParsedDoor {
    pub id: String,
    pub revelio: bool,
    /// `depulso` | `revelio` | `moth` | `puzzle` (exporter `puzzle_door`).
    pub trigger: String,
    pub center: Vec3,
    pub across: Vec3,
    pub level_parts: Vec<Transform>,
}

/// `params.spell_door` + the object's parts → the door's moving pieces, centre and hinge axis.
pub(crate) fn parse_spell_door(id: &str, root: Transform, parts: &[&Value], sp: &Value) -> Option<ParsedDoor> {
    let tf = |v: Option<&Value>| v.and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_f64().map(|f| f as f32)).collect::<Vec<f32>>()).and_then(|t| parse_tf(&t));
    let part = |n: &str| parts.iter().find(|p| p.get("name").and_then(Value::as_str) == Some(n)).copied();
    let pieces: Vec<&Value> = sp.get("pieces").and_then(Value::as_array).into_iter().flatten().collect();
    let mut level_parts = vec![];
    let (mut sum, mut cnt) = (Vec3::ZERO, 0.0);
    let mut hinges = vec![];
    for pc in &pieces {
        let Some(p) = pc.get("part").and_then(Value::as_str).and_then(part) else { continue };
        if let Some(t) = tf(p.get("t")) {
            sum += t.translation;
            cnt += 1.0;
        }
        if let Some(lt) = tf(p.get("level_t")) {
            level_parts.push(lt);
        }
        if let Some(h) = pc.get("hinge").and_then(Value::as_str).and_then(part).and_then(|h| tf(h.get("t"))) {
            hinges.push(h.translation);
        }
    }
    let center = if cnt > 0.0 { sum / cnt } else { root.translation };
    let across = if hinges.len() == 2 { (hinges[1] - hinges[0]).with_y(0.0).normalize_or(Vec3::X) } else { root.rotation * Vec3::X };
    let trigger = sp.get("trigger").and_then(Value::as_str).unwrap_or("depulso").to_owned();
    let revelio = trigger == "revelio";
    Some(ParsedDoor { id: id.to_owned(), revelio, trigger, center, across, level_parts })
}

fn spells(time: Res<Time<Real>>, mut sd: ResMut<SpellDoors>, mut hits: MessageReader<WorldSpellHit>, mut pulses: MessageReader<RevelioPulse>, presence: Option<Res<crate::dungeon_world::DungeonPresence>>) {
    let now = time.elapsed_secs();
    // A caster inside a dungeon is in another world (its frame overlaps the castle's).
    let elsewhere = |caster: u64| presence.as_ref().is_some_and(|p| p.in_dungeon(caster));
    for h in hits.read().filter(|h| !elsewhere(h.caster)) {
        let opens = match h.spell {
            Spell::Depulso => true,
            Spell::Accio => false,
            _ => continue,
        };
        for (d, rt) in sd.doors.iter_mut().filter(|(d, _)| !d.revelio && d.center.distance(h.pos) <= SPELL_REACH_M.get()) {
            if rt.open == opens {
                continue;
            }
            // Away from the caster: the side of the hinge line the spell travels toward.
            let fwd = Vec3::Y.cross(d.across);
            rt.side = if h.dir.dot(fwd) >= 0.0 { 1.0 } else { -1.0 };
            rt.open = opens;
            rt.since = now;
            rt.dirty = true;
            info!("spelldoors: {:?} {} {}", h.spell, if opens { "pushes open" } else { "pulls shut" }, d.id);
        }
    }
    for p in pulses.read().filter(|p| !elsewhere(p.caster)) {
        // HL's 5 m is measured on the player's floor: horizontally, with a storey of slack.
        for (d, rt) in sd.doors.iter_mut().filter(|(d, rt)| d.revelio && !rt.open && d.center.with_y(0.0).distance(p.pos.with_y(0.0)) <= REVELIO_HIDDEN_M + 1.0 && (d.center.y - p.pos.y).abs() <= 4.5) {
            rt.open = true;
            rt.side = 1.0;
            rt.since = now;
            rt.dirty = true;
            info!("spelldoors: Revelio reveals {}", d.id);
        }
    }
}

/// Left alone for `RESPAWN_SECS` with nobody near: shut / hidden again.
pub(crate) fn reset(time: Res<Time<Real>>, mut sd: ResMut<SpellDoors>, bodies: Query<(&Position, Option<&shared::net::PlayerWorld>), With<shared::Character>>) {
    let now = time.elapsed_secs();
    let near: Vec<Vec3> = bodies.iter().filter(|(_, w)| crate::dungeons::overland_eye(*w)).map(|(p, _)| p.0).collect();
    for (d, rt) in sd.doors.iter_mut() {
        if !rt.open {
            continue;
        }
        if near.iter().any(|b| b.distance(d.center) < RESPAWN_CLEAR_M) {
            rt.since = rt.since.max(now - RESPAWN_SECS + 10.0);
            continue;
        }
        if now - rt.since > RESPAWN_SECS {
            rt.open = false;
            rt.dirty = true;
            info!("spelldoors: {} closes again", d.id);
        }
    }
}

fn replicate(mut commands: Commands, rooms: Res<CellRooms>, mut sd: ResMut<SpellDoors>, mut states: Query<&mut InteractState>) {
    for (d, rt) in sd.doors.iter_mut().filter(|(_, rt)| rt.dirty) {
        rt.dirty = false;
        let st = InteractState { open: rt.open, looted: false, progress: rt.side };
        match rt.entity {
            Some(e) => match states.get_mut(e) {
                Ok(mut s) => *s = st,
                Err(_) => {
                    commands.entity(e).insert(st);
                }
            },
            None => {
                rt.entity = Some(commands.spawn((Name::new(format!("Spell door {}", d.id)), WorldObjectId(d.id.clone()), st, rooms.player_rooms(d.cell), Replicate::to_clients(NetworkTarget::All))).id());
            }
        }
    }
}

/// Open pieces don't block (their level colliders, including ones that stream in later).
fn colliders(mut commands: Commands, mut sd: ResMut<SpellDoors>, colliders: Query<(Entity, &Position, &Rotation, Has<ColliderDisabled>), With<WorldCollider>>, added: Query<(), Added<WorldCollider>>, mut logged: Local<HashMap<String, bool>>) {
    let any_new = !added.is_empty();
    for (d, rt) in sd.doors.iter_mut() {
        if d.level_parts.is_empty() || (rt.open == rt.colliders_off && !(rt.open && any_new)) {
            continue;
        }
        rt.colliders_off = rt.open;
        let mut n = 0;
        for (e, pos, rot, disabled) in &colliders {
            if !d.level_parts.iter().any(|p| crate::worldfx::same_place_at(p, pos.0, rot.0)) {
                continue;
            }
            if rt.open && !disabled {
                commands.entity(e).insert(ColliderDisabled);
                n += 1;
            } else if !rt.open && disabled {
                commands.entity(e).remove::<ColliderDisabled>();
                n += 1;
            }
        }
        if n > 0 && logged.insert(d.id.clone(), rt.open) != Some(rt.open) {
            info!("spelldoors: {n} collider(s) of {} {}", d.id, if rt.open { "disabled" } else { "restored" });
        }
    }
}
