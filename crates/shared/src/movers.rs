//! Moving dungeon parts (docs/design/dungeons-open-world.md §10.1; dungeon-interact pass,
//! 2026-10-16): the pieces a solved puzzle actually moves, read from HL's own Blueprint data.
//!
//! - **`BP_ControlledObjects`** (Cairns, 27 in the census): a switch (`BP_AccioSwitch.Targets`,
//!   `BP_MothSpinner2.ControlledObjects`, ...) moves its `Attached Actors` and the child actor its
//!   `BluePrint` spawns (the floating `BP_Cairn_Pillar_Puzzle_*` platforms) by `TargetLocation`
//!   (actor-local cm) over `MovementTimeline` (its curve) / `MoveSpeed`, once `#ofSwitches` of its
//!   switches are solved: pillars rise into stepping stones, false walls sink into the floor.
//! - **`BP_RaiseActors`** (Sanctum crypts, the Restricted Section, Pensieve tombs): its
//!   `RaiseActors` (floor-tile builders, columns) stand `Distance` cm below their placed height
//!   until a `BP_MagicSwitch` that names it is struck, then rise at `MetersPerSecond` after
//!   `StartUpDelay`. Raisers HL drives by an encounter or a trigger volume (`EnemiesTrigger`,
//!   `UseTrigger`) are left standing as placed (no encounter hook yet). HL staggers the sections
//!   by `DelayBetweenSection`; here they rise together (one motion, one collider set).
//! - **`BP_GM_PullPlatform`** (goblin mines): a platform between `Dock_A` and `Dock_B` with an
//!   Accio ring at each end; Accio on a ring pulls it to the dock on the caster's side, over
//!   `1 / PlatformSpeed` s (its 1 s linear timeline at that play rate). Exported as the `mover`
//!   family (`hlassets` `MOVER_VERSION`).
//!
//! The server owns the motion (`server::dungeon_world`): one replicated [`WorldReact`] per mover
//! (`move_from` / `move_to` offsets from the placed pose, `move_since` / `move_until` server
//! ticks), so every client and every late joiner computes the same offset for the same tick
//! ([`Mover::offset`]). Both sides move the members' level colliders as kinematic bodies with
//! the motion's velocity, so a player standing on a platform rides it (tnua carries a body on a
//! moving kinematic floor) and the client's prediction agrees with the server.
//!
//! `OPENHL_DUNGEON_MOVERS=0`: nothing moves (pieces stay as placed; raisers stand raised).

use std::collections::{HashMap, HashSet};

use bevy::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::worldfx::WorldReact;

pub const CONTROLLED: &str = "BP_ControlledObjects_C";
pub const RAISE: &str = "BP_RaiseActors_C";
pub const PULL: &str = "BP_GM_PullPlatform_C";
pub const PULL_DOCK: &str = "BP_GM_PullPlatformDock_C";
pub const PULL_RING: &str = "BP_GM_AccioRing_C";

/// The env escape (both processes): `OPENHL_DUNGEON_MOVERS=0` turns moving parts off.
pub fn on() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_DUNGEON_MOVERS").as_deref() != Ok("0"))
}

/// A Blueprint class this module moves.
pub fn is_mover_class(class: &str) -> bool {
    matches!(class, CONTROLLED | RAISE | PULL)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MoverKind {
    Controlled,
    Raise,
    Pull,
}

/// One mover: where its parts rest before (`a`) and after (`b`) the puzzle, as offsets (m, world)
/// from their placed pose, and what moves.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Mover {
    pub id: String,
    pub kind: MoverKind,
    /// The mover actor's placed position (world).
    pub root: Vec3,
    pub a: Vec3,
    pub b: Vec3,
    /// One full travel (s).
    pub secs: f32,
    /// Delay between the trigger and the start (s; HL `StartUpDelay`).
    pub start_s: f32,
    /// HL's movement curve keys `(time, value, arrive, leave, cubic)`; empty: linear.
    pub curve: Vec<(f32, f32, f32, f32, bool)>,
    /// Solved switches needed (HL `#ofSwitches`).
    pub switches: u32,
    /// Objects that move with it (child actors, attached Blueprints, Accio rings).
    pub objects: Vec<String>,
    /// Objects whose puzzle state starts it (switches, moth spinners); Pull: its rings.
    pub triggers: Vec<String>,
    /// Pull: the docks it shuttles between (start dock first).
    pub docks: Vec<String>,
    /// Every level-collider pose (world, placed) that moves with it.
    pub colliders: Vec<(Vec3, Quat)>,
    /// Member level instances not owned by any object (`Level:Actor.Comp#i`, mesh, materials,
    /// collision, placed transform): the client draws them as parts of the mover.
    pub level_parts: Vec<LevelPart>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LevelPart {
    pub name: String,
    pub mesh: String,
    pub materials: Value,
    pub collision: bool,
    pub t: Vec<f32>,
}

/// UE `FRichCurve::Eval` over `(time, value, arrive, leave, cubic)` keys, clamped.
fn eval(keys: &[(f32, f32, f32, f32, bool)], t: f32) -> f32 {
    match keys.len() {
        0 => return t.clamp(0.0, 1.0),
        1 => return keys[0].1,
        _ => {}
    }
    if t <= keys[0].0 {
        return keys[0].1;
    }
    let last = keys.len() - 1;
    if t >= keys[last].0 {
        return keys[last].1;
    }
    let i = keys.iter().rposition(|k| k.0 <= t).unwrap_or(0).min(last - 1);
    let (a, b) = (keys[i], keys[i + 1]);
    let dt = (b.0 - a.0).max(1e-6);
    let s = (t - a.0) / dt;
    if !a.4 {
        return a.1 + (b.1 - a.1) * s;
    }
    let (s2, s3) = (s * s, s * s * s);
    (2.0 * s3 - 3.0 * s2 + 1.0) * a.1 + (s3 - 2.0 * s2 + s) * dt * a.3 + (-2.0 * s3 + 3.0 * s2) * b.1 + (s3 - s2) * dt * b.2
}

impl Mover {
    /// 0..1 of the travel at fraction `x` of its time (HL's curve, normalised to its own span).
    pub fn ease(&self, x: f32) -> f32 {
        let x = x.clamp(0.0, 1.0);
        let Some(&(t1, v1, ..)) = self.curve.last() else { return x };
        let (t0, v0) = (self.curve[0].0, self.curve[0].1);
        if (v1 - v0).abs() < 1e-6 || t1 <= t0 {
            return x;
        }
        ((eval(&self.curve, t0 + x * (t1 - t0)) - v0) / (v1 - v0)).clamp(-0.5, 1.5)
    }

    /// Where its parts are (offset from placed, m) at fractional server tick `t`. A mover the
    /// server never moved rests at `a`.
    pub fn offset(&self, s: &WorldReact, t: f32) -> Vec3 {
        if s.move_since == 0 {
            return self.a;
        }
        let span = (s.move_until.saturating_sub(s.move_since)).max(1) as f32;
        let x = (t - s.move_since as f32) / span;
        s.move_from + (s.move_to - s.move_from) * self.ease(x)
    }

    /// The motion's velocity at tick `t` (m/s), for the kinematic colliders a rider stands on.
    pub fn velocity(&self, s: &WorldReact, t: f32) -> Vec3 {
        (self.offset(s, t + 1.0) - self.offset(s, t)) * crate::movement::TICK_HZ as f32
    }

    /// Is it at rest at `end` (offset) by tick `t`?
    pub fn rests_at(&self, s: &WorldReact, t: f32, end: Vec3) -> bool {
        self.offset(s, t).distance(end) < 0.01 && (s.move_since == 0 || t >= s.move_until as f32)
    }

    /// A move to `to` starting `delay_s` after `tick` from wherever it is then: the new state.
    pub fn start(&self, s: &WorldReact, tick: u32, to: Vec3) -> WorldReact {
        let since = tick + crate::combat::ticks(self.start_s);
        let from = self.offset(s, since as f32);
        let frac = if (self.b - self.a).length() > 1e-3 { (to - from).length() / (self.b - self.a).length() } else { 1.0 };
        WorldReact { move_from: from, move_to: to, move_since: since.max(1), move_until: since.max(1) + crate::combat::ticks(self.secs * frac.clamp(0.05, 1.0)).max(1), revision: s.revision + 1, ..default() }
    }
}

fn v3(v: Option<&Value>, k: &str) -> Option<f32> {
    v?.get(k)?.as_f64().map(|x| x as f32)
}

fn tf_of(v: Option<&Value>) -> Option<Transform> {
    let t: Vec<f32> = v?.as_array()?.iter().filter_map(|x| x.as_f64().map(|f| f as f32)).collect();
    if t.len() < 7 || t.iter().any(|x| !x.is_finite()) {
        return None;
    }
    let q = Quat::from_xyzw(t[3], t[4], t[5], t[6]);
    Some(Transform { translation: Vec3::new(t[0], t[1], t[2]), rotation: if q.length_squared() > 1e-8 { q.normalize() } else { Quat::IDENTITY }, scale: Vec3::ONE })
}

/// `/Game/.../<Sublevel>:<Actor>` → `<Sublevel>:<Actor>` (the objects' id form).
fn ref_id(s: &str) -> Option<String> {
    let (pkg, name) = s.rsplit_once(':')?;
    if !pkg.starts_with("/Game/") {
        return None;
    }
    Some(format!("{}:{name}", pkg.rsplit('/').next()?))
}

fn refs(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::String(s)) => ref_id(s).into_iter().collect(),
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).filter_map(ref_id).collect(),
        _ => vec![],
    }
}

/// Every object reference anywhere in a Blueprint's exported properties.
fn all_refs(v: Option<&Value>) -> Vec<String> {
    fn walk(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::String(s) => out.extend(ref_id(s)),
            Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
            Value::Object(m) => m.values().for_each(|x| walk(x, out)),
            _ => {}
        }
    }
    let mut out = vec![];
    if let Some(v) = v {
        walk(v, &mut out);
    }
    out
}

/// HL actor-local cm (`TargetLocation.Translation`) → a world offset in m (UE (x, y, z) is Bevy
/// (x, z, y); the actor's placed rotation is already Bevy's).
fn local_cm(rot: Quat, v: Option<&Value>) -> Vec3 {
    let p = v.and_then(|t| t.get("Translation")).or(v);
    let (x, y, z) = (v3(p, "X").unwrap_or(0.0), v3(p, "Y").unwrap_or(0.0), v3(p, "Z").unwrap_or(0.0));
    rot * Vec3::new(x, z, y) * 0.01
}

/// `level.json` instances by actor (`Level:Actor`): (`Level:Actor.Comp`, mesh, materials,
/// collision, transforms).
static NULL: Value = Value::Null;

type LevelActors<'a> = HashMap<&'a str, Vec<(&'a str, &'a str, &'a Value, bool, Vec<Vec<f32>>)>>;

fn level_actors(level: Option<&Value>) -> LevelActors<'_> {
    let mut out: LevelActors = HashMap::new();
    for i in level.and_then(|l| l.get("instances")).and_then(Value::as_array).into_iter().flatten() {
        let (Some(src), Some(mesh)) = (i.get("source").and_then(Value::as_str), i.get("mesh").and_then(Value::as_str)) else { continue };
        let Some(colon) = src.find(':') else { continue };
        let actor = src[colon..].find('.').map_or(src, |d| &src[..colon + d]);
        let ts: Vec<Vec<f32>> = i.get("transforms").and_then(Value::as_array).into_iter().flatten().filter_map(|t| t.as_array()).map(|t| t.iter().filter_map(|x| x.as_f64().map(|f| f as f32)).collect()).collect();
        out.entry(actor).or_default().push((src, mesh, i.get("materials").unwrap_or(&NULL), i.get("collision").and_then(Value::as_bool).unwrap_or(false), ts));
    }
    out
}

/// Every mover in a tier's `objects.json` (+ its `level.json`, for members the level draws).
pub fn parse(objects: &Value, level: Option<&Value>) -> Vec<Mover> {
    if !on() {
        return vec![];
    }
    let list: Vec<&Value> = objects.get("objects").and_then(Value::as_array).into_iter().flatten().collect();
    let class = |o: &Value| o.get("class").and_then(Value::as_str).unwrap_or("").to_owned();
    let id_of = |o: &Value| o.get("id").and_then(Value::as_str).unwrap_or("").to_owned();
    if !list.iter().any(|o| is_mover_class(&class(o))) {
        return vec![];
    }
    let by_id: HashMap<String, &Value> = list.iter().map(|o| (id_of(o), *o)).collect();
    let actors = level_actors(level);
    let curves = objects.get("curves");
    let mut out = vec![];
    for o in &list {
        let cls = class(o);
        if !is_mover_class(&cls) {
            continue;
        }
        let id = id_of(o);
        let Some(root) = tf_of(o.get("t")) else { continue };
        let hl = o.pointer("/params/hl");
        let h = |k: &str| hl.and_then(|h| h.get(k));
        let hf = |k: &str| h(k).and_then(Value::as_f64).map(|x| x as f32);
        let level_name = id.split(':').next().unwrap_or("");
        let mut m = Mover {
            id: id.clone(),
            kind: MoverKind::Controlled,
            root: root.translation,
            a: Vec3::ZERO,
            b: Vec3::ZERO,
            secs: 1.0,
            start_s: 0.0,
            curve: vec![],
            switches: hf("#ofSwitches").map_or(1, |n| n.max(1.0) as u32),
            objects: vec![],
            triggers: vec![],
            docks: vec![],
            colliders: vec![],
            level_parts: vec![],
        };
        let mut member_actors: Vec<String> = vec![];
        match cls.as_str() {
            CONTROLLED => {
                if h("CanMove").and_then(Value::as_bool) == Some(false) {
                    continue;
                }
                m.b = local_cm(root.rotation, h("TargetLocation"));
                let length = o.pointer("/params/timelines/MovementTimeline/length_s").and_then(Value::as_f64).unwrap_or(1.0) as f32;
                m.secs = (length / hf("MoveSpeed").unwrap_or(1.0).max(0.01)).max(0.1);
                let curve_ref = o.pointer("/params/timelines/MovementTimeline/tracks/MovementCurve").and_then(Value::as_str);
                if let Some(keys) = curve_ref.and_then(|r| curves?.get(r)?.get("keys")?.as_array()) {
                    m.curve = keys
                        .iter()
                        .filter_map(|k| {
                            let k = k.as_array()?;
                            let f = |i: usize| k.get(i).and_then(Value::as_f64).map(|x| x as f32);
                            Some((f(0)?, f(1)?, f(2).unwrap_or(0.0), f(3).unwrap_or(0.0), k.get(4).and_then(Value::as_str) == Some("cubic")))
                        })
                        .collect();
                } else {
                    m.curve = vec![(0.0, 0.0, 0.0, 0.0, true), (1.0, 1.0, 0.0, 0.0, true)];
                }
                member_actors = refs(h("Attached Actors"));
                // The child actor its `BluePrint` spawns at the root (floating pillar platforms).
                if let Some(bp) = h("BluePrint").and_then(Value::as_str) {
                    let bp_class = bp.rsplit([':', '.']).next().unwrap_or(bp);
                    for c in list.iter().filter(|c| class(c) == bp_class) {
                        if tf_of(c.get("t")).is_some_and(|t| t.translation.distance(root.translation) < 0.25) {
                            member_actors.push(id_of(c));
                        }
                    }
                    // Not an object: the level draws it under its own actor name.
                    if !member_actors.iter().any(|a| a.contains(bp_class)) {
                        for (actor, inst) in &actors {
                            let name = actor.split(':').nth(1).unwrap_or("");
                            let near = inst.iter().flat_map(|i| &i.4).any(|t| t.len() >= 3 && Vec3::new(t[0], t[1], t[2]).distance(root.translation) < 6.0);
                            if name.starts_with(bp_class) && near {
                                member_actors.push((*actor).to_owned());
                            }
                        }
                    }
                }
            }
            RAISE => {
                // Encounter / trigger-volume raisers have no hook here: they stand as placed.
                if h("Raising").and_then(Value::as_bool) == Some(false) || h("UseTrigger").and_then(Value::as_bool) == Some(true) || h("EnemiesTrigger").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                m.kind = MoverKind::Raise;
                let dist_m = hf("Distance").unwrap_or(1000.0) * 0.01;
                m.a = Vec3::NEG_Y * dist_m;
                m.b = Vec3::ZERO;
                m.secs = (dist_m / hf("MetersPerSecond").unwrap_or(5.0).max(0.1)).max(0.1);
                m.start_s = hf("StartUpDelay").unwrap_or(0.0).max(0.0);
                member_actors = refs(h("RaiseActors"));
            }
            _ => {
                // PULL
                m.kind = MoverKind::Pull;
                let (Some(da), Some(db)) = (refs(h("Dock_A")).pop(), refs(h("Dock_B")).pop()) else { continue };
                let pos = |d: &str| by_id.get(d).and_then(|o| tf_of(o.get("t"))).map(|t| t.translation);
                let (Some(pa), Some(pb)) = (pos(&da), pos(&db)) else { continue };
                let start_a = h("bStartDockA").and_then(Value::as_bool).unwrap_or(true);
                m.b = if start_a { pb - pa } else { pa - pb };
                m.docks = if start_a { vec![da, db] } else { vec![db, da] };
                m.secs = (1.0 / hf("PlatformSpeed").unwrap_or(0.25).max(0.01)).clamp(0.5, 60.0);
                m.switches = 1;
                // Its Accio rings ride at its `ChildActor*` components (±2.7 m along it).
                let sockets: Vec<Vec3> = o
                    .get("parts")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter(|p| p.get("name").and_then(Value::as_str).is_some_and(|n| n.starts_with("ChildActor")))
                    .filter_map(|p| tf_of(p.get("t")).map(|t| t.translation))
                    .collect();
                for r in list.iter().filter(|r| class(r) == PULL_RING) {
                    let Some(rt) = tf_of(r.get("t")) else { continue };
                    let on_socket = sockets.iter().any(|s| s.distance(rt.translation) < 0.3);
                    let near = sockets.is_empty() && rt.translation.with_y(0.0).distance(root.translation.with_y(0.0)) < 4.0 && (rt.translation.y - root.translation.y).abs() < 4.0;
                    if on_socket || near {
                        m.objects.push(id_of(r));
                        m.triggers.push(id_of(r));
                    }
                }
                // Its body (`BP_GobPullPlatform_*`, a child actor the level draws).
                for (actor, inst) in &actors {
                    let name = actor.split(':').nth(1).unwrap_or("");
                    let same_level = actor.split(':').next() == Some(level_name);
                    let near = inst.iter().flat_map(|i| &i.4).all(|t| t.len() >= 3 && Vec3::new(t[0], t[1], t[2]).with_y(0.0).distance(root.translation.with_y(0.0)) < 7.0 && (t[1] - root.translation.y).abs() < 5.0);
                    if same_level && name.contains("GobPullPlatform") && near {
                        member_actors.push((*actor).to_owned());
                    }
                }
                // The mover's own components (wheels, gears, the floor plane).
                for p in o.get("parts").and_then(Value::as_array).into_iter().flatten() {
                    if p.get("in_level").and_then(Value::as_bool) == Some(true)
                        && let Some(t) = tf_of(p.get("level_t"))
                    {
                        m.colliders.push((t.translation, t.rotation));
                    }
                }
            }
        }
        // Members: objects (their in-level parts' colliders move too) or level actors.
        let mut seen = HashSet::new();
        for a in member_actors {
            if !seen.insert(a.clone()) || a == id {
                continue;
            }
            if let Some(mo) = by_id.get(&a) {
                if is_mover_class(&class(mo)) {
                    continue;
                }
                m.objects.push(a.clone());
                continue;
            }
            for (src, mesh, mats, collision, ts) in actors.get(a.as_str()).into_iter().flatten() {
                for (k, t) in ts.iter().enumerate() {
                    m.level_parts.push(LevelPart { name: format!("{src}#{k}"), mesh: (*mesh).to_owned(), materials: (*mats).clone(), collision: *collision, t: t.clone() });
                }
            }
        }
        for oid in &m.objects {
            for p in by_id.get(oid).and_then(|o| o.get("parts")).and_then(Value::as_array).into_iter().flatten() {
                if p.get("in_level").and_then(Value::as_bool) == Some(true)
                    && let Some(t) = tf_of(p.get("level_t"))
                {
                    m.colliders.push((t.translation, t.rotation));
                }
            }
        }
        for lp in &m.level_parts {
            if let Some(t) = tf_of(Some(&json!(lp.t))) {
                m.colliders.push((t.translation, t.rotation));
            }
        }
        // What starts it: anything that names it (switch `Targets`, spinner `ControlledObjects`).
        if m.kind != MoverKind::Pull {
            m.triggers = list.iter().filter(|t| id_of(t) != id && !is_mover_class(&class(t)) && all_refs(t.pointer("/params/hl")).contains(&id)).map(|t| id_of(t)).collect();
        }
        if m.kind == MoverKind::Pull || (!m.triggers.is_empty() && (m.b - m.a).length() > 0.01) {
            out.push(m);
        }
    }
    out
}

/// Client: `objects.json` rewritten so the objects layer draws every moving piece itself — each
/// mover becomes the `mover` family with `params.mover` (the [`Mover`]) and the level instances it
/// moves as its own parts; member objects get `params.mover_of` and draw their in-level parts.
/// Moving parts keep their level colliders (`keep_collider`): the client's mover system drives
/// those as kinematic bodies. Returns the number of movers.
pub fn augment(objects: &mut Value, level: Option<&Value>) -> usize {
    let movers = parse(objects, level);
    if movers.is_empty() {
        return 0;
    }
    let mut meshes_wanted: Vec<String> = vec![];
    let member_of: HashMap<String, String> = movers.iter().flat_map(|m| m.objects.iter().map(|o| (o.clone(), m.id.clone()))).collect();
    let by_mover: HashMap<String, &Mover> = movers.iter().map(|m| (m.id.clone(), m)).collect();
    let Some(list) = objects.get_mut("objects").and_then(Value::as_array_mut) else { return 0 };
    for o in list.iter_mut() {
        let id = o.get("id").and_then(Value::as_str).unwrap_or("").to_owned();
        let moving = if let Some(m) = by_mover.get(&id) {
            o["family"] = json!("mover");
            if let Some(p) = o.get_mut("params").and_then(Value::as_object_mut) {
                p.insert("mover".into(), serde_json::to_value(m).unwrap_or(Value::Null));
            }
            let parts = o.get_mut("parts").and_then(Value::as_array_mut);
            if let Some(parts) = parts {
                for lp in &m.level_parts {
                    meshes_wanted.push(lp.mesh.clone());
                    parts.push(json!({
                        "name": lp.name, "type": "StaticMeshComponent", "t": lp.t, "level_t": lp.t, "in_level": true,
                        "moves": true, "keep_collider": true, "collision": lp.collision, "mesh": lp.mesh, "materials": lp.materials, "visible": true
                    }));
                }
            }
            true
        } else if let Some(mid) = member_of.get(&id) {
            if let Some(p) = o.get_mut("params").and_then(Value::as_object_mut) {
                p.insert("mover_of".into(), json!(mid));
            }
            true
        } else {
            false
        };
        if moving {
            for p in o.get_mut("parts").and_then(Value::as_array_mut).into_iter().flatten() {
                if p.get("in_level").and_then(Value::as_bool) == Some(true) {
                    p["moves"] = json!(true);
                    p["keep_collider"] = json!(true);
                }
            }
        }
    }
    if let Some(lm) = level.and_then(|l| l.get("meshes")).and_then(Value::as_object) {
        let meshes = objects.as_object_mut().map(|o| o.entry("meshes").or_insert_with(|| json!({})));
        if let Some(Value::Object(meshes)) = meshes {
            for k in meshes_wanted {
                if !meshes.contains_key(&k)
                    && let Some(v) = lm.get(&k)
                {
                    meshes.insert(k, v.clone());
                }
            }
        }
    }
    movers.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tier() -> (Value, Value) {
        let objects = json!({
            "curves": {"/Game/Gameplay/Blueprints/Universal/BP_ControlledObjects.BP_ControlledObjects_C:CurveFloat_0": {"keys": [[0.0, 0.0, 0.0, 0.0, "cubic"], [1.0, 1.0, 0.0, 0.0, "cubic"]]}},
            "objects": [
                {"id": "C8_Tech:BP_ControlledObjects4_2", "class": CONTROLLED, "family": "rotator", "t": [-25.1251, -4.0508, 4.5881, 0.0, -0.217918, 0.0, 0.975967, 1.0, 1.0, 1.0],
                 "params": {"hl": {"#ofSwitches": 1, "MoveSpeed": 1.0, "Attached Actors": ["/Game/Environment/Cairn_Dungeon/Maps/C8/C8_Tech:SM_Cairn_FalseWall_2"], "TargetLocation": {"Translation": {"X": 0.0, "Y": 0.0, "Z": -321.32742}}},
                            "timelines": {"MovementTimeline": {"length_s": 1.0, "tracks": {"MovementCurve": "/Game/Gameplay/Blueprints/Universal/BP_ControlledObjects.BP_ControlledObjects_C:CurveFloat_0"}}}}, "parts": []},
                {"id": "C8_Tech:BP_AccioSwitch4_2", "class": "BP_AccioSwitch_C", "family": "puzzle", "t": [-20.3, -4.0, 10.7, 0.0, 0.0, 0.0, 1.0],
                 "params": {"puzzle": {"kind": "accio"}, "hl": {"Targets": ["/Game/Environment/Cairn_Dungeon/Maps/C8/C8_Tech:BP_ControlledObjects4_2"]}}, "parts": []},
                {"id": "C8_Tech:BP_RaiseActors2", "class": RAISE, "family": "puzzle", "t": [74.94, -5.0, 59.5, 0.0, 0.0, 0.0, 1.0],
                 "params": {"hl": {"#ofSwitches": 1, "Distance": 1000.0, "MetersPerSecond": 5.0, "StartUpDelay": 0.1, "Raising": true, "RaiseActors": ["/Game/X/C8_Tech:BP_SanctumFloorTileBuilder2"]}}, "parts": []},
                {"id": "C8_Tech:BP_MagicSwitch2", "class": "BP_MagicSwitch_C", "family": "vfx", "t": [75.0, -0.4, 69.2, 0.0, 0.0, 0.0, 1.0],
                 "params": {"puzzle": {"kind": "switch"}, "hl": {"RaiseActors": "/Game/X/C8_Tech:BP_RaiseActors2"}}, "parts": []}
            ]
        });
        let level = json!({
            "meshes": {"SM_Cairn_FalseWall": {"glb": "meshes/SM_Cairn_FalseWall.glb"}},
            "instances": [
                {"source": "C8_Tech:SM_Cairn_FalseWall_2.StaticMeshComponent0", "mesh": "SM_Cairn_FalseWall", "collision": true, "materials": [null], "transforms": [[-25.01, -3.84, 4.39, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0]]},
                {"source": "C8_Tech:BP_SanctumFloorTileBuilder2.NODE_AddStaticMeshComponent-0", "mesh": "SM_Step", "collision": true, "materials": [null], "transforms": [[75.94, -6.5, 50.5, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0], [74.94, -6.5, 50.5, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0]]},
                {"source": "C8_Tech:SM_Floor.StaticMeshComponent0", "mesh": "SM_Floor", "collision": true, "materials": [null], "transforms": [[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0]]}
            ]
        });
        (objects, level)
    }

    /// HL's `BP_ControlledObjects` false wall sinks 3.2 m on its Accio switch; the Sanctum raiser
    /// starts 10 m down and rises at 5 m/s after its magic switch.
    #[test]
    fn controlled_objects_and_raisers_from_hl_data() {
        let (objects, level) = tier();
        let ms = parse(&objects, Some(&level));
        assert_eq!(ms.len(), 2);
        let wall = &ms[0];
        assert_eq!(wall.kind, MoverKind::Controlled);
        assert!((wall.b - Vec3::new(0.0, -3.2133, 0.0)).length() < 1e-3, "{}", wall.b);
        assert_eq!(wall.triggers, vec!["C8_Tech:BP_AccioSwitch4_2".to_owned()]);
        assert_eq!(wall.level_parts.len(), 1, "the attached false wall is drawn by the level");
        assert_eq!(wall.colliders.len(), 1);
        let raise = &ms[1];
        assert_eq!(raise.kind, MoverKind::Raise);
        assert_eq!(raise.a, Vec3::new(0.0, -10.0, 0.0));
        assert!((raise.secs - 2.0).abs() < 1e-4);
        assert_eq!(raise.level_parts.len(), 2, "both floor tiles (HISM transforms)");
        assert_eq!(raise.triggers, vec!["C8_Tech:BP_MagicSwitch2".to_owned()]);
    }

    /// The motion: rests at `a`, eases along HL's curve, ends exactly at `b`, and its velocity
    /// is the finite difference a rider is carried at.
    #[test]
    fn motion_is_a_function_of_the_tick() {
        let (objects, level) = tier();
        let wall = parse(&objects, Some(&level)).remove(0);
        let rest = WorldReact::default();
        assert_eq!(wall.offset(&rest, 1e6), Vec3::ZERO);
        let s = wall.start(&rest, 1000, wall.b);
        assert_eq!(s.move_since, 1000);
        assert_eq!(s.move_until, 1060);
        assert_eq!(wall.offset(&s, 999.0), Vec3::ZERO);
        let mid = wall.offset(&s, 1030.0);
        assert!((mid.y - wall.b.y * 0.5).abs() < 1e-3, "symmetric ease at the half: {mid}");
        assert!(wall.offset(&s, 1006.0).y > wall.b.y * 0.1, "slow start (cubic, flat tangents)");
        assert_eq!(wall.offset(&s, 2000.0), wall.b);
        assert!(wall.rests_at(&s, 1061.0, wall.b));
        assert!(wall.velocity(&s, 1030.0).y < 0.0 && wall.velocity(&s, 2000.0) == Vec3::ZERO);
    }

    /// The client rewrite: the mover draws the level's false wall itself, members draw theirs.
    #[test]
    fn augment_hands_the_moving_pieces_to_the_objects_layer() {
        let (mut objects, level) = tier();
        assert_eq!(augment(&mut objects, Some(&level)), 2);
        let wall = &objects["objects"][0];
        assert_eq!(wall["family"], "mover");
        let part = &wall["parts"][0];
        assert_eq!(part["moves"], true);
        assert_eq!(part["keep_collider"], true);
        assert_eq!(part["mesh"], "SM_Cairn_FalseWall");
        assert!(objects["meshes"]["SM_Cairn_FalseWall"].is_object(), "the mesh entry comes along from level.json");
        let back: Mover = serde_json::from_value(wall["params"]["mover"].clone()).expect("params.mover");
        assert_eq!(back.id, "C8_Tech:BP_ControlledObjects4_2");
    }
}
