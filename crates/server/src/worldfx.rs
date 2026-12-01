//! Spell ↔ world interactions, server side (docs/design/spell-world-interactions.md). The server
//! alone decides what a spell does to a world object: it reads HL's per-object rules
//! (`objects.json` `params.react`, the exporter's copy of `ObjectStateComponent` +
//! `MaterialPropertyData`), resolves every spell that reaches one (projectiles swept against the
//! objects' bounds, Incendio's cone, blasts, plain world impacts nearby), runs the state machine
//! (freeze → thaw, burn front → charred → burnt away, break / shatter / explode, respawn) and
//! replicates the result as [`WorldReact`] — server-tick timestamps only, so every client and every
//! late joiner draws the same moment. Ground frost / scorch marks are replicated [`WorldPatch`]es.
//!
//! Persistence: what HL itself persists (`ObjectStateData.bIsPersistent`: webs, vines, briars)
//! stays gone across restarts through M8's `world_state` table (`react:<id>` = `gone:<cause>`);
//! everything else (barrels, crates, pots) comes back after [`RESPAWN_SECS`].
//!
//! Collision: a gone object's level colliders are disabled here (and by the same rule on every
//! client, `client::worldfx`), so a burnt web no longer blocks the doorway for anyone.
//!
//! Worlds (dungeon-interact pass, 2026-10-16): every object belongs to one world. The Overland's
//! come from its regions; each built dungeon instance's own `objects.json` is loaded too
//! ([`LoadKey::Dungeon`]: barrels, crates, vessels, throwables, spell cubes — webs / vines / egg
//! sacs stay `dungeon_world`'s burnables). A spell only reaches objects of its caster's world, rays
//! only meet that world's colliders, the state replicates in that dungeon's room, nothing of a
//! dungeon is written to the store, and a dungeon reset (or unload) puts its objects back.
//! `OPENHL_DUNGEON_WORLDFX=0`: dungeon objects are not loaded (spells inside dungeons reach no
//! props, as before).

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;

use avian3d::{prelude::*, schedule::PhysicsSystems};
use bevy::prelude::*;
use lightyear::prelude::{server::Server, *};
use serde_json::Value;
use shared::{
    Character,
    combat::{CombatState, Delivery, FxKind, Projectile, Spell, SpellFx, Vitals, ticks},
    net::{CombatChannel, WorldObjectId},
    worldcol::{WorldCollider, aabb_dist, parse_tf},
    worldfx::*,
};

use crate::{
    CellRooms, ServerSettings,
    combat::{WorldSpellCone, WorldSpellHit},
};

/// This module's tunables as `worldfx.*` properties (docs/properties/worldfx.md; docs/design/plugins.md §12).
pub mod tuning {
    shared::tunables! {
        prefix = "worldfx";
        /// Regions within this of a character have their reactive objects loaded.
        #[prop(min = 0.0)]
        pub static LOAD_RADIUS: f32 = 60.0;
        /// A world impact this close to an object's bounds reaches it (m).
        #[prop(unit = "m", min = 0.0)]
        pub static IMPACT_SLACK_M: f32 = 0.6;
        /// Live ground marks at most (oldest go first).
        #[prop(min = 0.0, reload = Restart)]
        pub static MAX_PATCHES: usize = 64;
        /// HL `BP_ExplosiveBarrel` defaults (`ExplosionTimer`, `ExplosionRadius`, `ExplosionDamage_Pawns`).
        #[prop(unit = "s", min = 0.0)]
        pub static FUSE_SECS: f32 = 3.5;
        /// Explosive barrel blast radius (HL ExplosionRadius).
        #[prop(unit = "m", min = 0.0)]
        pub static BLAST_RADIUS_M: f32 = 3.5;
        /// × the M4b HL_SCALE every HL damage number gets
        #[prop(min = 0.0)]
        pub static BLAST_DAMAGE: f32 = 100.0 * 0.5;
        /// Objects HL authors without bounds fall back to this sphere (m).
        #[prop(unit = "m", min = 0.0)]
        pub static DEFAULT_RADIUS_M: f32 = 0.8;
    }
}
#[allow(unused_imports)]
pub use self::tuning::*;

/// [`RESPAWN_SECS`], or `OPENHL_WORLDFX_RESPAWN` seconds (dev/tests only; logged once).
fn respawn_secs() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| match std::env::var("OPENHL_WORLDFX_RESPAWN").ok().and_then(|v| v.parse::<f32>().ok()) {
        Some(v) => {
            warn!("worldfx: OPENHL_WORLDFX_RESPAWN={v} — broken objects come back after {v} s (dev only)");
            v
        }
        None => RESPAWN_SECS,
    })
}

/// `OPENHL_DUNGEON_WORLDFX=0`: dungeon worlds' reactive props are not loaded (pre-2026-10-16).
pub fn dungeon_worldfx_on() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| {
        let on = std::env::var("OPENHL_DUNGEON_WORLDFX").as_deref() != Ok("0");
        if !on {
            warn!("worldfx: OPENHL_DUNGEON_WORLDFX=0 — dungeon props don't react to spells");
        }
        on
    })
}

/// Where a batch of reactive objects came from.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum LoadKey {
    /// An Overland region (index into the world index).
    Region(usize),
    /// A built dungeon instance (world key).
    Dungeon(String),
}

/// A loaded dungeon world: its physics layer bit, its lightyear room and the reset cycle seen.
struct DungeonSlot {
    layer: u32,
    room: lightyear::prelude::RoomId,
    cycle: u32,
}

/// One spell-reactive object, read from a region's `objects.json`.
struct ReactObj {
    id: String,
    /// The dungeon world it stands in (`None`: the Overland).
    world: Option<String>,
    family: &'static str,
    /// Bounds sphere (world) and half extents.
    center: Vec3,
    radius: f32,
    half: Vec3,
    def: ReactDef,
    /// Where the tier's level.json draws/collides its parts (`level_t`).
    level_parts: Vec<Transform>,
    cell: Option<usize>,
    fuse_s: f32,
    blast_radius: f32,
    blast_damage: f32,
    /// A spider egg sac (HL `BP_EggSackA` and kin): spiderlings hatch when it is destroyed
    /// (enemy AI, `enemies::spawners`). Additive (enemy-AI agent, 2026-10-15).
    eggsac: bool,
}

#[derive(Default)]
struct ReactRt {
    entity: Option<Entity>,
    state: WorldReact,
    hp: f32,
    hp_init: bool,
    /// Already written to the store as gone (persistent objects).
    saved: bool,
    /// Its level colliders are currently disabled.
    colliders_off: bool,
}

/// Every reactive object near a player, its runtime state, and the ground marks.
#[derive(Resource, Default)]
pub struct ReactWorld {
    loaded: HashMap<LoadKey, Vec<ReactObj>>,
    /// Dungeon worlds whose objects are loaded.
    dungeons: HashMap<String, DungeonSlot>,
    rt: HashMap<String, ReactRt>,
    /// Glacius' per-caster limit (HL `LimitedCountObject` 3): oldest first.
    frozen_by: HashMap<u64, VecDeque<String>>,
    /// Levioso's per-caster limit (also 3).
    lifted_by: HashMap<u64, VecDeque<String>>,
    /// Wingardium Leviosa: what each caster is carrying (`PlayerId` -> object id).
    wingardium: HashMap<u64, String>,
    patches: VecDeque<(Entity, u32)>,
    store: Option<crate::store::Store>,
    /// Ids gone for good, from the store (applied as objects load).
    persisted: HashSet<String>,
    stats: Stats,
}

#[derive(Default, Debug)]
struct Stats {
    frozen: u32,
    thawed_by_fire: u32,
    ignited: u32,
    burnt: u32,
    broken: u32,
    shattered: u32,
    exploded: u32,
    respawned: u32,
    lifted: u32,
    thrown: u32,
    patches: u32,
}

/// HL's spider egg sac classes (`BP_EggSackA`, the hanging sacks, egg piles): the burnable
/// family's spider eggs.
pub fn is_eggsac(class: &str) -> bool {
    let c = class.to_ascii_lowercase();
    ["eggsack", "eggsac", "hangingspidersack", "spidereggs"].iter().any(|k| c.contains(k))
}

impl ReactWorld {
    /// Enemy AI (HL `BP_EggSackA.SpawnEnemySpiders`): egg sacs destroyed in `(after, tick]` (id,
    /// centre). Additive (enemy-AI agent, 2026-10-15).
    pub fn burst_eggsacs(&self, after: u32, tick: u32) -> Vec<(String, Vec3)> {
        self.loaded
            .values()
            .flatten()
            // The spiderling summons are the Overland's (`enemies::hatch`).
            .filter(|o| o.eggsac && o.world.is_none())
            .filter(|o| self.rt.get(&o.id).is_some_and(|r| r.state.gone_since > after && r.state.gone_since <= tick && r.state.cause != GoneCause::Vanished))
            .map(|o| (o.id.clone(), o.center))
            .collect()
    }

    /// The ray filter for spells cast in `world` (`None`: the Overland, as before; a dungeon: only
    /// that dungeon's own colliders, never HL's invisible player blockers).
    pub fn world_filter(&self, world: Option<&str>, excluded: Vec<Entity>) -> SpatialQueryFilter {
        let f = SpatialQueryFilter::from_excluded_entities(excluded);
        match world.and_then(|k| self.dungeons.get(k)) {
            Some(d) => f.with_mask(d.layer),
            None => f.with_mask(shared::worldcol::colliders::WITHOUT_BLOCKERS),
        }
    }

    /// Reparo (`crate::utility`): the broken / shattered / exploded / thrown object nearest
    /// `aim` (within 3 m of it and HL's 30 m of `from`) is made whole and put back, now — HL's
    /// Reparo. Persistent ones (burnt-away webs and vines) stay gone, as in HL. Returns its id
    /// and where it stands. Only objects of the caster's `world` (`None`: the Overland).
    pub fn mend(&mut self, world: Option<&str>, from: Vec3, aim: Vec3, tick: u32) -> Option<(String, Vec3)> {
        let ReactWorld { loaded, rt, stats, .. } = self;
        let o = loaded
            .values()
            .flatten()
            .filter(|o| o.world.as_deref() == world)
            .filter(|o| !o.def.persistent && o.center.distance(from) <= shared::utility::REPARO_RANGE_M && o.center.distance(aim) <= 3.0)
            .filter(|o| rt.get(&o.id).is_some_and(|r| (r.state.gone(tick) && r.state.cause != GoneCause::Burnt) || r.state.displaced(tick)))
            .min_by(|a, b| a.center.distance(aim).total_cmp(&b.center.distance(aim)))?;
        let r = rt.get_mut(&o.id)?;
        let rev = r.state.revision + 1;
        r.state = WorldReact { revision: rev, ..default() };
        r.hp = o.def.health;
        stats.respawned += 1;
        Some((o.id.clone(), o.center))
    }

    /// Evanesco (HL `Vanishment`, `crate::utility`): the standing, non-persistent object nearest
    /// the aim point (within its bounds + 1.5 m, and HL's 50 m reach of the caster) vanishes; it
    /// comes back like a broken one (`respawn_at`). Returns (id, centre).
    pub fn vanish(&mut self, world: Option<&str>, from: Vec3, aim: Vec3, tick: u32) -> Option<(String, Vec3)> {
        let ReactWorld { loaded, rt, wingardium, .. } = self;
        let o = loaded
            .values()
            .flatten()
            .filter(|o| o.world.as_deref() == world)
            .filter(|o| !o.def.persistent && o.center.distance(from) <= shared::utility::EVANESCO_RANGE_M)
            .filter(|o| center_now(o, rt, tick).distance(aim) <= o.radius + 1.5)
            .filter(|o| rt.get(&o.id).is_none_or(|r| !r.state.gone(tick)))
            .min_by(|a, b| center_now(a, rt, tick).distance(aim).total_cmp(&center_now(b, rt, tick).distance(aim)))?;
        let at = center_now(o, rt, tick);
        let r = rt.entry(o.id.clone()).or_default();
        r.state.gone_since = tick;
        r.state.cause = GoneCause::Vanished;
        r.state.respawn_at = tick + ticks(respawn_secs());
        r.state.revision += 1;
        wingardium.retain(|_, id| *id != o.id);
        Some((o.id.clone(), at))
    }

    /// Wingardium Leviosa (HL `BP_WingardiumSpell`, `crate::utility`): `hold` with nothing held grabs
    /// the movable object nearest the aim point within HL's 10 m `Range`; `hold` while holding
    /// carries it to [`shared::utility::wingardium_hold_point`] (the client streams its aim while the
    /// button is down); `!hold` lets go, and it falls to the ground below. Returns (id, where).
    pub fn wingardium(&mut self, world: Option<&str>, caster: u64, wand: Vec3, aim: Vec3, feet_y: f32, hold: bool, tick: u32, ground: GroundProbe) -> Option<(String, Vec3)> {
        let held = self.wingardium.get(&caster).cloned();
        let ReactWorld { loaded, rt, wingardium, stats, .. } = self;
        match (hold, held) {
            (true, None) => {
                let o = loaded
                    .values()
                    .flatten()
                    .filter(|o| o.world.as_deref() == world)
                    .filter(|o| o.def.movable && center_now(o, rt, tick).distance(wand) <= shared::utility::WINGARDIUM_RANGE_M + o.radius)
                    .filter(|o| center_now(o, rt, tick).distance(aim) <= o.radius + 1.5)
                    .filter(|o| rt.get(&o.id).is_none_or(|r| !r.state.gone(tick)))
                    .filter(|o| !wingardium.values().any(|id| *id == o.id))
                    .min_by(|a, b| center_now(a, rt, tick).distance(aim).total_cmp(&center_now(b, rt, tick).distance(aim)))?;
                let here = center_now(o, rt, tick);
                let dist = here.distance(wand);
                let to = shared::utility::wingardium_hold_point(wand, aim - wand, dist, feet_y);
                let r = rt.entry(o.id.clone()).or_default();
                let s = &mut r.state;
                s.move_from = here - o.center;
                s.move_to = to - o.center;
                s.move_since = tick;
                // HL `RiseHeight` 40 cm: a short lift into the hold.
                s.move_until = tick + ticks(0.35);
                s.move_arc = 0.4;
                s.move_spin = 0.0;
                s.lift_since = 0;
                s.lift_until = 0;
                s.respawn_at = 0;
                s.revision += 1;
                stats.lifted += 1;
                wingardium.insert(caster, o.id.clone());
                Some((o.id.clone(), to))
            }
            (true, Some(id)) => {
                let o = find(loaded, &id)?;
                let r = rt.get_mut(&id)?;
                let here = o.center + displacement(&r.state, tick as f32).0;
                let to = shared::utility::wingardium_hold_point(wand, aim - wand, here.distance(wand), feet_y);
                if to.distance(here) < 0.05 {
                    return Some((id, here));
                }
                let s = &mut r.state;
                s.move_from = here - o.center;
                s.move_to = to - o.center;
                s.move_since = tick;
                s.move_until = tick + ticks(0.12);
                s.move_arc = 0.0;
                s.move_spin = 0.0;
                s.revision += 1;
                Some((id, to))
            }
            (false, Some(id)) => {
                wingardium.remove(&caster);
                let o = find(loaded, &id)?;
                let r = rt.get_mut(&id)?;
                let here = o.center + displacement(&r.state, tick as f32).0;
                let mut dest = here;
                if let Some(gy) = ground(here) {
                    dest.y = gy + o.half.y;
                }
                let s = &mut r.state;
                s.move_from = here - o.center;
                s.move_to = dest - o.center;
                s.move_since = tick;
                s.move_until = tick + ticks(((here.y - dest.y).max(0.0) / 6.0).sqrt().max(0.15));
                s.move_arc = 0.0;
                s.move_spin = 0.0;
                if !o.def.persistent {
                    s.respawn_at = s.move_until + ticks(respawn_secs());
                }
                s.revision += 1;
                Some((id, dest))
            }
            (false, None) => None,
        }
    }

    /// Is `caster` carrying something with Wingardium Leviosa?
    pub fn carrying(&self, caster: u64) -> bool {
        self.wingardium.contains_key(&caster)
    }

    /// Built in `main` (like `collectibles::WorldObjects`): reads persisted gone objects.
    pub fn new(store: Option<crate::store::Store>) -> ReactWorld {
        let mut w = ReactWorld { store: store.clone(), ..default() };
        if let Some(s) = store {
            match s.call_blocking(|r| r.world_state()).and_then(|r| r) {
                Ok(rows) => {
                    w.persisted = rows.into_iter().filter(|(_, v)| v.starts_with("gone")).filter_map(|(k, _)| k.strip_prefix("react:").map(str::to_owned)).collect();
                    if !w.persisted.is_empty() {
                        info!("worldfx: {} object(s) gone for good (from the store)", w.persisted.len());
                    }
                }
                Err(e) => warn!("worldfx: reading world_state: {e:#}"),
            }
        }
        w
    }
}

pub struct WorldFxPlugin;

impl Plugin for WorldFxPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Update, (load_regions, load_dungeons, apply_cones, apply_world_hits, tick_states, sync_entities, sync_colliders, sync_dungeon_colliders, expire_patches, log_stats).chain())
            .add_systems(FixedPostUpdate, sweep_projectiles.after(PhysicsSystems::Last).before(crate::combat::ProjectileStep));
    }
}

// ---------------------------------------------------------------------------
// Loading
// ---------------------------------------------------------------------------

fn read_bounds(tier: &Path, root: &Value, mesh_key: &str) -> Option<(Vec3, Vec3)> {
    let asset_root = root.get("asset_root").and_then(Value::as_str).unwrap_or(".");
    let sidecar = root.pointer(&format!("/meshes/{mesh_key}/sidecar")).and_then(Value::as_str)?;
    let text = std::fs::read_to_string(tier.join(asset_root).join(sidecar)).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    let a = |k: &str| -> Option<Vec3> {
        let x = v.pointer(&format!("/bounds/{k}"))?.as_array()?;
        Some(Vec3::new(x.first()?.as_f64()? as f32, x.get(1)?.as_f64()? as f32, x.get(2)?.as_f64()? as f32))
    };
    Some((a("min")?, a("max")?))
}

/// `index`: the Overland's world index (cells); `None` with `dungeon` set: a dungeon instance's
/// tier, whose webs / vines / egg sacs stay `dungeon_world`'s (they block passages until the reset).
fn read_objects(dir: &Path, index: Option<&shared::worldcol::WorldIndex>, dungeon: Option<&str>) -> Vec<ReactObj> {
    // Parsed once, off the main thread, shared by every module (`crate::objcache`).
    let Some(root) = crate::objcache::get(dir) else { return vec![] };
    let mut out = vec![];
    for o in root.get("objects").and_then(Value::as_array).into_iter().flatten() {
        let Some(family) = o.get("family").and_then(Value::as_str).and_then(|f| FAMILIES.iter().find(|x| **x == f).copied()) else { continue };
        if dungeon.is_some() && family == "burnable" {
            continue;
        }
        let Some(id) = o.get("id").and_then(Value::as_str) else { continue };
        let tf = |v: Option<&Value>| v.and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_f64().map(|f| f as f32)).collect::<Vec<f32>>()).and_then(|t| parse_tf(&t));
        let Some(root_tf) = tf(o.get("t")) else { continue };
        let def = ReactDef::from_json(family, o.pointer("/params/react"));
        // Bounds: every visible mesh part's sidecar AABB in world space.
        let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
        let mut level_parts = vec![];
        for p in o.get("parts").and_then(Value::as_array).into_iter().flatten() {
            let Some(mesh) = p.get("mesh").and_then(Value::as_str) else { continue };
            if p.get("visible").and_then(Value::as_bool) == Some(false) {
                continue;
            }
            let Some(ptf) = tf(p.get("t")) else { continue };
            if p.get("in_level").and_then(Value::as_bool) == Some(true)
                && let Some(lt) = tf(p.get("level_t"))
            {
                level_parts.push(lt);
            }
            let (a, b) = read_bounds(dir, &root, mesh).unwrap_or((Vec3::splat(-DEFAULT_RADIUS_M.get()), Vec3::splat(DEFAULT_RADIUS_M.get())));
            for i in 0..8 {
                let c = Vec3::new(if i & 1 == 0 { a.x } else { b.x }, if i & 2 == 0 { a.y } else { b.y }, if i & 4 == 0 { a.z } else { b.z });
                let w = ptf.transform_point(c);
                lo = lo.min(w);
                hi = hi.max(w);
            }
        }
        if lo.x > hi.x {
            lo = root_tf.translation - Vec3::splat(DEFAULT_RADIUS_M.get());
            hi = root_tf.translation + Vec3::splat(DEFAULT_RADIUS_M.get());
        }
        let center = (lo + hi) * 0.5;
        let radius = ((hi - lo).length() * 0.5).clamp(0.2, 8.0);
        let hl = |k: &str| o.pointer(&format!("/params/hl/{k}")).and_then(Value::as_f64).map(|x| x as f32);
        out.push(ReactObj {
            id: id.to_owned(),
            world: dungeon.map(str::to_owned),
            family,
            center,
            radius,
            half: (hi - lo) * 0.5,
            def,
            level_parts,
            cell: index.and_then(|w| w.cell_at(center)),
            fuse_s: hl("ExplosionTimer").unwrap_or(FUSE_SECS.get()),
            blast_radius: hl("ExplosionRadius").map_or(BLAST_RADIUS_M.get(), |cm| cm * 0.01),
            blast_damage: hl("ExplosionDamage_Pawns").map_or(BLAST_DAMAGE.get(), |d| d * 0.5),
            eggsac: o.get("class").and_then(Value::as_str).is_some_and(is_eggsac),
        });
    }
    out
}

fn load_regions(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    settings: Res<ServerSettings>,
    mut w: ResMut<ReactWorld>,
    chars: Query<(&Position, Option<&shared::net::PlayerWorld>), With<Character>>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 1.0;
    let Some(world) = &settings.world else { return };
    // Overland bodies only (a dungeon's frame overlaps the castle's coordinates).
    let eyes: Vec<Vec3> = chars.iter().filter(|(_, pw)| pw.is_none_or(|pw| *pw == shared::net::PlayerWorld::Overland)).map(|(p, _)| p.0).collect();
    for (i, r) in world.regions.iter().enumerate() {
        if w.loaded.contains_key(&LoadKey::Region(i)) {
            continue;
        }
        let (Some(b), Some(dir)) = (r.bounds, &r.detail) else { continue };
        if !eyes.iter().any(|e| aabb_dist(*e, b) < LOAD_RADIUS.get()) || !dir.join("level.json").is_file() || !crate::objcache::ready(dir) {
            continue;
        }
        let list = read_objects(dir, Some(world), None);
        if !list.is_empty() {
            let mut counts: HashMap<&str, usize> = HashMap::new();
            for o in &list {
                *counts.entry(o.family).or_default() += 1;
            }
            info!("worldfx: {} reactive object(s) in {} {counts:?}", list.len(), r.key);
        }
        let w = &mut *w;
        for o in &list {
            if w.persisted.contains(&o.id) {
                let rt = w.rt.entry(o.id.clone()).or_default();
                if rt.state.gone_since == 0 {
                    // Gone before this server started: long gone, no fade.
                    rt.state = WorldReact { gone_since: 1, cause: GoneCause::Burnt, revision: 1, ..default() };
                    rt.saved = true;
                }
            }
        }
        w.loaded.insert(LoadKey::Region(i), list);
    }
}

/// Dungeon worlds (open-world dungeons): each built instance's own reactive props, loaded once its
/// `objects.json` is parsed; dropped (entities despawned) when the instance unloads, and put back
/// when the dungeon resets (`dungeon_world`'s cycle).
fn load_dungeons(
    mut commands: Commands,
    mut w: ResMut<ReactWorld>,
    instances: Option<Res<crate::dungeons::DungeonInstances>>,
    dungeon_worlds: Option<Res<crate::dungeon_world::DungeonWorlds>>,
    rooms: Option<ResMut<crate::dungeons::DungeonRooms>>,
    alloc: Option<ResMut<lightyear::prelude::RoomAllocator>>,
) {
    let (Some(instances), Some(mut rooms), Some(mut alloc)) = (instances, rooms, alloc) else { return };
    if !dungeon_worldfx_on() {
        return;
    }
    let w = &mut *w;
    // Unloaded instances: forget their objects.
    let gone: Vec<String> = w.dungeons.keys().filter(|k| !instances.is_loaded(k)).cloned().collect();
    for key in gone {
        w.dungeons.remove(&key);
        let list = w.loaded.remove(&LoadKey::Dungeon(key.clone())).unwrap_or_default();
        for o in &list {
            if let Some(e) = w.rt.remove(&o.id).and_then(|r| r.entity) {
                commands.entity(e).try_despawn();
            }
        }
        info!("worldfx: dungeon {key} unloaded; {} reactive object(s) dropped", list.len());
    }
    for (key, layer, dir) in instances.ready_worlds() {
        if w.dungeons.contains_key(key) || !crate::objcache::ready(dir) {
            continue;
        }
        let t0 = std::time::Instant::now();
        let list = read_objects(dir, None, Some(key));
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for o in &list {
            *counts.entry(o.family).or_default() += 1;
        }
        info!("worldfx: dungeon {key}: {} reactive object(s) {counts:?} (read in {:.1} ms)", list.len(), t0.elapsed().as_secs_f32() * 1000.0);
        let room = rooms.room(key, &mut alloc);
        let cycle = dungeon_worlds.as_ref().and_then(|d| d.worlds.get(key)).map_or(0, |d| d.cycle);
        w.dungeons.insert(key.to_owned(), DungeonSlot { layer, room, cycle });
        w.loaded.insert(LoadKey::Dungeon(key.to_owned()), list);
    }
    // A dungeon reset (empty for `dungeon.reset_secs`): its broken / moved / frozen props come back.
    let Some(dw) = dungeon_worlds else { return };
    let ReactWorld { loaded, rt, dungeons, stats, wingardium, .. } = w;
    for (key, slot) in dungeons.iter_mut() {
        let Some(cycle) = dw.worlds.get(key).map(|d| d.cycle) else { continue };
        if cycle == slot.cycle {
            continue;
        }
        slot.cycle = cycle;
        let mut n = 0;
        for o in loaded.get(&LoadKey::Dungeon(key.clone())).into_iter().flatten() {
            let Some(r) = rt.get_mut(&o.id) else { continue };
            if r.state == WorldReact::default() {
                continue;
            }
            r.state = WorldReact { revision: r.state.revision + 1, ..default() };
            r.hp = o.def.health;
            wingardium.retain(|_, id| *id != o.id);
            stats.respawned += 1;
            n += 1;
        }
        info!("worldfx: dungeon {key} reset (cycle {cycle}): {n} prop(s) restored");
    }
}

fn find<'a>(loaded: &'a HashMap<LoadKey, Vec<ReactObj>>, id: &str) -> Option<&'a ReactObj> {
    loaded.values().flatten().find(|o| o.id == id)
}

/// The world a caster is in (`None`: the Overland).
fn caster_world(presence: Option<&crate::dungeon_world::DungeonPresence>, caster: u64) -> Option<&str> {
    presence.and_then(|d| d.0.get(&caster)).map(String::as_str)
}

// ---------------------------------------------------------------------------
// Hits
// ---------------------------------------------------------------------------

/// One spell reaching one object.
struct Hit {
    spell: Spell,
    at: Vec3,
    caster: u64,
    /// Where it came from (Accio pulls toward it, Depulso pushes away from it).
    from: Vec3,
}

/// Ground height below a point (for where a thrown object lands).
pub(crate) type GroundProbe<'a> = &'a dyn Fn(Vec3) -> Option<f32>;

fn center_now(o: &ReactObj, rt: &HashMap<String, ReactRt>, tick: u32) -> Vec3 {
    o.center + rt.get(&o.id).map_or(Vec3::ZERO, |r| displacement(&r.state, tick as f32).0)
}

/// How a movement spell moves a movable object.
enum Move {
    /// Levioso.
    Lift,
    /// Accio (toward the caster), Depulso / Flipendo (away): distance, arc and tumble, and the
    /// damage the landing does.
    /// `speed` (m/s) sets the flight time (`dist / speed + 0.3` s) unless `secs` gives it; Accio
    /// stops `stop` m short of the caster.
    Throw { dist: f32, arc: f32, spin: f32, impact: f32, toward: bool, speed: f32, stop: f32, secs: Option<f32> },
    /// Descendo on a lifted object.
    Slam,
}

/// `OPENHL_WORLDFX_HL_MOVES=0` (server): props move as before 2026-10-19 (Accio to 1.5 m at
/// 12 m/s, Depulso's 0.8 m arc, Flipendo's 2.5 m hop) instead of HL's numbers below.
fn hl_moves() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_WORLDFX_HL_MOVES").is_ok_and(|v| v.trim() == "0"))
}

/// HL's numbers (`BP_*Spell` defaults, scratch spellplay/hl-spell-bp-findings.md):
/// - Accio: the object comes to `AccioEndThreshold` 200 cm from the caster at up to `MaxVelocity`
///   2500 cm/s.
/// - Depulso: launched at `LaunchAngle` 6 deg: over a flat throw of `d` the arc's height is
///   `d tan(6 deg) / 4` (0.16 m over 6 m), not a lob.
/// - Flipendo: a tap capped at `TapMaxVelocity` 500 cm/s with Z impulse 20x the XY one
///   (`TapBasePhysicsImpulseZ` 25000 vs `XY` 1250): the object flips up in place, 5 m/s up is a
///   1.27 m hop lasting 1.02 s, drifting 0.25 m/s x 1.02 s = 0.26 m.
fn movement(spell: Spell) -> Option<Move> {
    let hl = hl_moves();
    Some(match spell {
        Spell::Levioso => Move::Lift,
        Spell::Accio if hl => Move::Throw { dist: 10.0, arc: 0.6, spin: 0.0, impact: 0.0, toward: true, speed: 25.0, stop: 2.0, secs: None },
        Spell::Depulso if hl => Move::Throw { dist: 6.0, arc: 6.0 * 6f32.to_radians().tan() / 4.0, spin: 1.0, impact: 30.0, toward: false, speed: 12.0, stop: 0.0, secs: None },
        Spell::Flipendo if hl => Move::Throw { dist: 0.26, arc: 1.27, spin: 1.0, impact: 0.0, toward: false, speed: 0.26, stop: 0.0, secs: Some(1.02) },
        Spell::Accio => Move::Throw { dist: 10.0, arc: 0.6, spin: 0.0, impact: 0.0, toward: true, speed: 12.0, stop: 1.5, secs: None },
        Spell::Depulso => Move::Throw { dist: 6.0, arc: 0.8, spin: 1.0, impact: 30.0, toward: false, speed: 12.0, stop: 0.0, secs: None },
        Spell::Flipendo => Move::Throw { dist: 2.5, arc: 1.2, spin: 1.0, impact: 0.0, toward: false, speed: 12.0, stop: 0.0, secs: None },
        Spell::Descendo => Move::Slam,
        _ => return None,
    })
}

/// Applies one hit to one object (the whole rulebook; see the module doc and the design doc).
fn react(w: &mut ReactWorld, o_id: &str, hit: &Hit, tick: u32, ground: GroundProbe) {
    let ReactWorld { loaded, rt, frozen_by, lifted_by, stats, .. } = w;
    let Some(o) = find(loaded, o_id) else { return };
    let el = element(hit.spell);
    let r = rt.entry(o.id.clone()).or_default();
    if !r.hp_init {
        r.hp = o.def.health;
        r.hp_init = true;
    }
    let s = &mut r.state;
    if s.gone(tick) {
        return;
    }
    let before = s.clone();
    let frozen = s.frozen(tick);
    let charred = s.charred_at != 0 && tick >= s.charred_at;
    if el.ice && o.def.freezable {
        if s.burning(tick) {
            // Glacius puts the fire out: the front stops where it is (partly charred).
            s.charred_at = tick;
            if s.cause == GoneCause::Burnt || s.cause == GoneCause::Broken {
                s.gone_since = 0;
                s.respawn_at = 0;
                s.cause = GoneCause::None;
            }
        }
        if s.fuse_until != 0 && tick < s.fuse_until {
            s.fuse_until = 0; // a frozen fuse goes out
        }
        if !frozen {
            s.frozen_since = tick;
        }
        s.frozen_until = tick + ticks(FREEZE_SECS);
        stats.frozen += 1;
        let q = frozen_by.entry(hit.caster).or_default();
        q.retain(|x| x != o_id);
        q.push_back(o.id.clone());
        while q.len() > FREEZE_LIMIT {
            if let Some(old) = q.pop_front()
                && let Some(or) = rt.get_mut(&old)
                && or.state.frozen(tick)
            {
                or.state.frozen_until = tick;
                or.state.revision += 1;
            }
        }
        if let Some(r) = rt.get_mut(o_id) {
            r.state.revision += 1;
            info!("worldfx: {:?} → {} ({}): frozen for {FREEZE_SECS:.0} s", hit.spell, o.id, o.family);
        }
        return;
    }
    if el.fire {
        if frozen {
            // Fire melts the ice first (no burn this hit).
            s.frozen_until = tick;
            stats.thawed_by_fire += 1;
        } else if o.family == "explosive" {
            if s.fuse_until == 0 {
                s.fuse_until = tick + ticks(o.fuse_s);
                s.burn_since = tick;
                s.burn_from = hit.at;
                stats.ignited += 1;
            }
        } else if o.def.burns() && s.burn_since == 0 {
            let span_cm = o.radius * 200.0;
            let burn = o.def.burn_secs(span_cm.max(50.0));
            s.burn_since = tick;
            s.burn_from = hit.at;
            s.charred_at = tick + ticks(burn);
            if o.def.destroy_when_charred {
                s.gone_since = s.charred_at + ticks(o.def.destroy_delay_s);
                s.cause = GoneCause::Burnt;
            } else if o.def.explode_on_fire {
                // HL `bExplodeOnFire` (wooden barrels): burns, then bursts.
                s.gone_since = s.charred_at;
                s.cause = GoneCause::Broken;
            }
            if s.gone_since != 0 && !o.def.persistent {
                s.respawn_at = s.gone_since + ticks(respawn_secs());
            }
            stats.ignited += 1;
        }
    }
    if el.damage > 0.0 {
        if o.family == "explosive" {
            s.fuse_until = tick; // detonates on the next state tick
        } else if o.def.damagable || (frozen && o.def.damagable_when_frozen) || (charred && o.def.damagable_when_charred) {
            let dmg = el.damage * if frozen { o.def.frozen_damage_mul } else { 1.0 } * if charred { o.def.charred_damage_mul } else { 1.0 };
            if dmg >= o.def.min_damage {
                r.hp -= dmg;
                let s = &mut r.state;
                if r.hp <= 0.0 {
                    s.gone_since = tick;
                    s.cause = if frozen { GoneCause::Shattered } else { GoneCause::Broken };
                    s.frozen_until = s.frozen_until.min(tick);
                    s.respawn_at = if o.def.persistent { 0 } else { tick + ticks(respawn_secs()) };
                    if s.cause == GoneCause::Shattered {
                        stats.shattered += 1;
                    } else {
                        stats.broken += 1;
                    }
                }
            }
        }
    }
    // Movement spells (HL `bCanBecomeMovable`): Levioso lifts, Accio pulls, Depulso / Flipendo
    // throw (Depulso's landing breaks the fragile), Descendo slams a lifted object down.
    if o.def.movable
        && !r.state.gone(tick)
        && let Some(m) = movement(hit.spell)
    {
        let hp = r.hp;
        let s = &mut r.state;
        let (now_off, _) = displacement(s, tick as f32);
        let lifted = s.lifted(tick);
        let rest_off = if s.move_since != 0 && tick < s.move_until { now_off } else { s.move_to };
        let mut impact = 0.0;
        let is_lift = matches!(m, Move::Lift);
        match m {
            Move::Lift => {
                if !lifted {
                    s.lift_since = tick;
                }
                s.lift_until = tick + ticks(LIFT_SECS);
                stats.lifted += 1;
            }
            Move::Throw { dist, arc, spin, impact: hit_dmg, toward, speed, stop, secs } => {
                let here = o.center + now_off;
                let v = if toward { hit.from - here } else { here - hit.from }.with_y(0.0);
                let dist = if toward { (v.length() - stop).clamp(0.0, dist) } else { dist };
                let dir = v.normalize_or(Vec3::X);
                let mut dest = o.center + rest_off + dir * dist;
                if let Some(gy) = ground(dest) {
                    dest.y = gy + o.half.y;
                }
                s.move_from = now_off;
                s.move_to = dest - o.center;
                s.move_since = tick;
                s.move_until = tick + ticks(secs.unwrap_or(dist / speed.max(0.1) + 0.3));
                s.move_arc = arc + if lifted { 0.3 } else { 0.0 };
                s.move_spin = spin;
                s.lift_since = 0;
                s.lift_until = 0;
                impact = hit_dmg;
                stats.thrown += 1;
            }
            Move::Slam => {
                if lifted {
                    s.move_from = now_off;
                    s.move_to = rest_off;
                    s.move_since = tick;
                    s.move_until = tick + ticks(0.25);
                    s.move_arc = 0.0;
                    s.move_spin = 0.0;
                    s.lift_since = 0;
                    s.lift_until = 0;
                    impact = 50.0;
                }
            }
        }
        if impact > 0.0 && o.def.damagable && hp <= impact {
            // Smashed on landing.
            s.gone_since = s.move_until;
            s.cause = GoneCause::Broken;
            stats.broken += 1;
        }
        // Moved objects drift home (or come back after breaking) when nobody is around.
        if !o.def.persistent && (s.move_since != 0 || s.lift_since != 0) {
            s.respawn_at = s.move_until.max(s.lift_until).max(s.gone_since) + ticks(respawn_secs());
        }
        if is_lift {
            let q = lifted_by.entry(hit.caster).or_default();
            q.retain(|x| x != o_id);
            q.push_back(o.id.clone());
            while q.len() > LIFT_LIMIT {
                if let Some(old) = q.pop_front()
                    && old != o_id
                    && let Some(or) = rt.get_mut(&old)
                    && or.state.lifted(tick)
                {
                    or.state.lift_until = tick;
                    or.state.revision += 1;
                }
            }
        }
    }
    if let Some(r) = rt.get_mut(o_id)
        && r.state != before
    {
        r.state.revision += 1;
        let s = &r.state;
        let secs = |t: u32| (t as f32 - tick as f32) / shared::movement::TICK_HZ as f32;
        info!(
            "worldfx: {:?} → {} ({}): hp {:.0}, frozen {}, lifted {}, moved {:.1} m, burning {}, fuse {}, gone {}",
            hit.spell,
            o.id,
            o.family,
            r.hp,
            s.frozen(tick + 1),
            s.lifted(tick + 1),
            s.move_to.length(),
            if s.burn_since != 0 && (s.charred_at == 0 || s.charred_at > tick) { format!("yes (charred in {:.1} s)", secs(s.charred_at)) } else { "no".into() },
            if s.fuse_until > tick { format!("lit ({:.1} s)", secs(s.fuse_until)) } else { "-".into() },
            if s.gone_since == 0 { "no".into() } else if s.gone_since <= tick { format!("now ({:?})", s.cause) } else { format!("in {:.1} s ({:?})", secs(s.gone_since), s.cause) }
        );
    }
}

/// Objects a point impact reaches: within the blast radius (or the slack) of their bounds.
fn reached(w: &ReactWorld, world: Option<&str>, at: Vec3, radius: f32, tick: u32) -> Vec<String> {
    w.loaded
        .values()
        .flatten()
        .filter(|o| o.world.as_deref() == world && center_now(o, &w.rt, tick).distance(at) <= o.radius + radius.max(IMPACT_SLACK_M.get()))
        .map(|o| o.id.clone())
        .collect()
}

/// The ground probe every hit path shares: the first surface below `p` (characters excluded).
pub(crate) fn probe<'a>(spatial: &'a SpatialQuery, filter: &'a SpatialQueryFilter) -> impl Fn(Vec3) -> Option<f32> + 'a {
    move |p: Vec3| spatial.cast_ray(p + Vec3::Y * 2.0, Dir3::NEG_Y, 30.0, true, filter).map(|h| p.y + 2.0 - h.distance)
}

/// Projectiles swept against the objects' bounds before combat moves them on: a bolt that meets
/// a barrel / web / cube stops there (impact FX at the hit, like a wall) and reacts it.
fn sweep_projectiles(
    mut commands: Commands,
    timeline: Res<LocalTimeline>,
    spatial: SpatialQuery,
    mut w: ResMut<ReactWorld>,
    projectiles: Query<(Entity, &Projectile, Option<&shared::combat::BoltPath>)>,
    characters: Query<Entity, With<Character>>,
    mut sender: ServerMultiMessageSender,
    server: Single<&Server>,
    mut pending: Local<Vec<(String, Hit)>>,
    presence: Option<Res<crate::dungeon_world::DungeonPresence>>,
) {
    let tick = timeline.tick().0;
    if w.loaded.is_empty() {
        return;
    }
    let excluded: Vec<Entity> = characters.iter().collect();
    // Open-world dungeons: a bolt only meets objects (and colliders) of its caster's world (a
    // dungeon's frame overlaps the castle's coordinates).
    let mut worlds: Vec<Option<String>> = vec![];
    for (e, p, path) in projectiles.iter() {
        let Delivery::Projectile { radius, .. } = p.spell.def().delivery else { continue };
        let world = caster_world(presence.as_deref(), p.caster);
        // Spell hits pass HL's invisible player blockers (`BlockOnlyPawns`).
        let filter = w.world_filter(world, excluded.clone());
        // Spell feel G1: a homing bolt is where its path has it (`combat::steer_bolts`).
        let (a, b) = (shared::combat::bolt_pos(p, path, tick as f32 - 1.0), shared::combat::bolt_pos(p, path, tick as f32));
        let seg = b - a;
        let len = seg.length();
        let Ok(dir) = Dir3::new(seg) else { continue };
        let wall = spatial.cast_ray(a, dir, len, true, &filter).map_or(len, |h| h.distance);
        let mut best: Option<(f32, &ReactObj)> = None;
        for o in w.loaded.values().flatten() {
            if o.world.as_deref() != world || o.family == "puddle" || w.rt.get(&o.id).is_some_and(|r| r.state.gone(tick)) {
                continue;
            }
            // Ray vs bounds sphere (slightly shrunk: the AABB's sphere is generous). The object's
            // own collider may be what stopped the ray (`wall`), so compare entry points.
            let rad = o.radius * 0.8 + radius;
            let c = center_now(o, &w.rt, tick);
            let tc = (c - a).dot(*dir);
            let d2 = (a + *dir * tc).distance_squared(c);
            if d2 > rad * rad {
                continue;
            }
            let t = (tc - (rad * rad - d2).sqrt()).max(0.0);
            if t <= len && t <= wall + 0.1 && tc >= 0.0 && best.is_none_or(|(bt, _)| t < bt) {
                best = Some((t, o));
            }
        }
        if let Some((t, o)) = best {
            let at = a + *dir * t;
            pending.push((o.id.clone(), Hit { spell: p.spell, at, caster: p.caster, from: p.origin }));
            worlds.push(o.world.clone());
            // Protocol 002c: the prop's surface normal (its bounds sphere, as the hit test).
            let c = center_now(o, &w.rt, tick);
            let normal = shared::combat::impact_normals_enabled().then(|| (at - c).normalize_or(-*dir));
            let fx = SpellFx { kind: FxKind::Impact, spell: p.spell, caster: p.caster, cast_id: p.cast_id, target: None, pos: at, dir: p.dir, tick, amount: 0.0, normal: SpellFx::NO_NORMAL }.with_normal(normal);
            let _ = sender.send::<SpellFx, CombatChannel>(&fx, &server, &crate::dungeon_world::fx_scope(&fx));
            commands.entity(e).despawn();
            debug!("worldfx: {:?} struck {} at ({:.1}, {:.1}, {:.1})", p.spell, o.id, at.x, at.y, at.z);
        }
    }
    let todo: Vec<(String, Hit)> = pending.drain(..).collect();
    for ((id, hit), world) in todo.into_iter().zip(worlds) {
        let filter = w.world_filter(world.as_deref(), excluded.clone());
        let ground = probe(&spatial, &filter);
        let blast = element(hit.spell).radius;
        if blast > 0.0 {
            let near = reached(&w, world.as_deref(), hit.at, blast, tick);
            for other in &near {
                react(&mut w, other, &hit, tick, &ground);
            }
            if !near.contains(&id) {
                react(&mut w, &id, &hit, tick, &ground);
            }
        } else {
            react(&mut w, &id, &hit, tick, &ground);
        }
    }
}

/// Incendio's cone: every object whose bounds it reaches, and a scorch mark where it meets the
/// ground (also told to `collectibles` as a world hit, so braziers light from the cone).
fn apply_cones(
    mut commands: Commands,
    timeline: Res<LocalTimeline>,
    spatial: SpatialQuery,
    rooms: Res<CellRooms>,
    settings: Res<ServerSettings>,
    mut cones: MessageReader<WorldSpellCone>,
    mut world_hits: MessageWriter<WorldSpellHit>,
    mut w: ResMut<ReactWorld>,
    characters: Query<Entity, With<Character>>,
    presence: Option<Res<crate::dungeon_world::DungeonPresence>>,
) {
    let tick = timeline.tick().0;
    let excluded: Vec<Entity> = characters.iter().collect();
    for c in cones.read() {
        // Only the caster's world (open-world dungeons overlap the castle's frame).
        let world = caster_world(presence.as_deref(), c.caster).map(str::to_owned);
        let world = world.as_deref();
        // Spell hits pass HL's invisible player blockers (`BlockOnlyPawns`).
        let filter = w.world_filter(world, excluded.clone());
        let ids: Vec<String> = w
            .loaded
            .values()
            .flatten()
            .filter(|o| o.world.as_deref() == world)
            .filter(|o| {
                let cn = center_now(o, &w.rt, tick);
                let d = cn - c.origin;
                let dist = d.length();
                let in_cone = dist <= c.range + o.radius && (dist < o.radius + 0.5 || (d.dot(c.dir) / dist.max(1e-3)) >= (c.half_angle_deg + (o.radius / dist.max(0.1)).atan().to_degrees()).min(89.0).to_radians().cos());
                // The flames don't pass through walls / bars: the first thing in the way must be
                // (within) the object itself.
                in_cone
                    && Dir3::new(d).ok().is_none_or(|dir| spatial.cast_ray(c.origin, dir, dist, true, &filter).is_none_or(|h| h.distance >= dist - o.radius * 1.1))
            })
            .map(|o| o.id.clone())
            .collect();
        let ground = probe(&spatial, &filter);
        for id in &ids {
            let at = find(&w.loaded, id).map_or(c.origin, |o| {
                let cn = center_now(o, &w.rt, tick);
                cn + (c.origin - cn).normalize_or_zero() * o.radius * 0.7
            });
            react(&mut w, id, &Hit { spell: c.spell, at, caster: c.caster, from: c.origin }, tick, &ground);
        }
        if let Ok(d) = Dir3::new(c.dir)
            && let Some(h) = spatial.cast_ray(c.origin, d, c.range, true, &filter)
        {
            let at = c.origin + c.dir * h.distance;
            world_hits.write(WorldSpellHit { spell: c.spell, pos: at, caster: c.caster, dir: c.dir });
            spawn_patch(&mut commands, &mut w, &rooms, &settings, world, PatchKind::Scorch, at, h.normal, 0.9, tick);
        }
        if !ids.is_empty() {
            debug!("worldfx: {:?} cone reached {ids:?}", c.spell);
        }
    }
}

/// World impacts from `server::combat` (walls, floors, blasts): objects near the impact react;
/// Glacius leaves ground frost, fire spells a scorch mark.
fn apply_world_hits(
    mut commands: Commands,
    timeline: Res<LocalTimeline>,
    spatial: SpatialQuery,
    rooms: Res<CellRooms>,
    settings: Res<ServerSettings>,
    mut hits: MessageReader<WorldSpellHit>,
    mut w: ResMut<ReactWorld>,
    characters: Query<Entity, With<Character>>,
    presence: Option<Res<crate::dungeon_world::DungeonPresence>>,
) {
    let tick = timeline.tick().0;
    let excluded: Vec<Entity> = characters.iter().collect();
    for h in hits.read() {
        if h.spell == Spell::Incendio {
            continue; // the cone already resolved it (this is our own echo for collectibles)
        }
        // Only the caster's world (open-world dungeons overlap the castle's frame).
        let world = caster_world(presence.as_deref(), h.caster).map(str::to_owned);
        let world = world.as_deref();
        // Spell hits pass HL's invisible player blockers (`BlockOnlyPawns`).
        let filter = w.world_filter(world, excluded.clone());
        let el = element(h.spell);
        if let Some((d, o)) = w.loaded.values().flatten().filter(|o| o.world.as_deref() == world).map(|o| (center_now(o, &w.rt, tick).distance(h.pos) - o.radius, o)).min_by(|a, b| a.0.total_cmp(&b.0))
            && d < 3.0
        {
            debug!("worldfx: {:?} hit the world at ({:.1}, {:.1}, {:.1}), {d:.2} m outside {}'s bounds (radius {:.2})", h.spell, h.pos.x, h.pos.y, h.pos.z, o.id, o.radius);
        }
        let hit = Hit { spell: h.spell, at: h.pos, caster: h.caster, from: h.pos - h.dir * 10.0 };
        let ground = probe(&spatial, &filter);
        for id in reached(&w, world, h.pos, el.radius, tick) {
            react(&mut w, &id, &hit, tick, &ground);
        }
        let kind = if el.ice {
            Some((PatchKind::Frost, 1.4))
        } else if el.fire {
            Some((PatchKind::Scorch, if el.radius > 0.0 { 1.6 } else { 0.9 }))
        } else {
            None
        };
        if let Some((kind, radius)) = kind {
            let normal = Dir3::new(h.dir)
                .ok()
                .and_then(|d| spatial.cast_ray(h.pos - h.dir * 0.4, d, 1.0, true, &filter))
                .map_or(Vec3::Y, |r| r.normal);
            spawn_patch(&mut commands, &mut w, &rooms, &settings, world, kind, h.pos, normal, radius, tick);
        }
    }
}

fn spawn_patch(commands: &mut Commands, w: &mut ReactWorld, rooms: &CellRooms, settings: &ServerSettings, world: Option<&str>, kind: PatchKind, pos: Vec3, normal: Vec3, radius: f32, tick: u32) {
    while w.patches.len() >= MAX_PATCHES.get() {
        if let Some((e, _)) = w.patches.pop_front() {
            commands.entity(e).try_despawn();
        }
    }
    // A dungeon's marks go to that dungeon's room only; with its objects not loaded (escape off,
    // or not built yet) there is no room to put them in.
    let room = match world {
        Some(k) => match w.dungeons.get(k) {
            Some(d) => lightyear::prelude::Rooms::single(d.room),
            None => return,
        },
        None => rooms.player_rooms(settings.world.as_ref().and_then(|wi| wi.cell_at(pos))),
    };
    let e = commands
        .spawn((
            Name::new(format!("patch {kind:?}")),
            WorldPatch { kind, pos, normal: normal.normalize_or(Vec3::Y), radius, since: tick },
            room,
            Replicate::to_clients(NetworkTarget::All),
        ))
        .id();
    w.patches.push_back((e, tick + kind.lifetime_ticks()));
    w.stats.patches += 1;
}

fn expire_patches(mut commands: Commands, timeline: Res<LocalTimeline>, mut w: ResMut<ReactWorld>) {
    let tick = timeline.tick().0;
    while w.patches.front().is_some_and(|(_, until)| *until <= tick) {
        if let Some((e, _)) = w.patches.pop_front() {
            commands.entity(e).try_despawn();
        }
    }
}

// ---------------------------------------------------------------------------
// Time-driven transitions: fuses, respawns, persistence
// ---------------------------------------------------------------------------

fn tick_states(
    timeline: Res<LocalTimeline>,
    mut w: ResMut<ReactWorld>,
    chars: Query<(&Position, Option<&shared::net::PlayerWorld>), With<Character>>,
    players: Query<(Entity, &Position, &CombatState, &shared::combat::PlayerId, Has<crate::ServerPlayer>, Option<&shared::net::PlayerWorld>), With<Vitals>>,
    mut hits: ResMut<crate::combat::WorldHits>,
) {
    let tick = timeline.tick().0;
    // Bodies by world (a dungeon's frame overlaps the castle's coordinates).
    let world_of = |pw: Option<&shared::net::PlayerWorld>| match pw {
        Some(shared::net::PlayerWorld::Dungeon(k)) => Some(k.clone()),
        _ => None,
    };
    let bodies: Vec<(Vec3, Option<String>)> = chars.iter().map(|(p, pw)| (p.0, world_of(pw))).collect();
    let mut blasts: Vec<(Vec3, f32, f32, String, Option<String>)> = vec![];
    {
        let ReactWorld { loaded, rt, stats, store, frozen_by, .. } = &mut *w;
        for o in loaded.values().flatten() {
            let Some(r) = rt.get_mut(&o.id) else { continue };
            let s = &mut r.state;
            // Fuse out: the barrel blows.
            if s.fuse_until != 0 && tick >= s.fuse_until && s.gone_since == 0 {
                s.gone_since = tick;
                s.cause = GoneCause::Exploded;
                s.respawn_at = if o.def.persistent { 0 } else { tick + ticks(respawn_secs()) };
                s.revision += 1;
                stats.exploded += 1;
                blasts.push((o.center, o.blast_radius, o.blast_damage, o.id.clone(), o.world.clone()));
            }
            if s.cause == GoneCause::Burnt && s.gone_since != 0 && tick >= s.gone_since && !r.saved {
                stats.burnt += 1;
            }
            // Persistent and gone: written once (the Overland's only: a dungeon's come back with
            // its reset).
            if o.def.persistent && s.gone_since != 0 && tick >= s.gone_since && !r.saved {
                r.saved = true;
                if let Some(store) = store.as_ref().filter(|_| o.world.is_none()) {
                    let (k, v) = (format!("react:{}", o.id), format!("gone:{:?}", s.cause));
                    store.save("world reaction", move |repo| repo.set_world_state(&k, Some(&v), crate::store::now()));
                }
                info!("worldfx: {} ({}) gone for good ({:?})", o.id, o.family, s.cause);
            }
            // Respawn when nobody is standing on it.
            if s.respawn_at != 0 && tick >= s.respawn_at {
                if bodies.iter().any(|(b, bw)| *bw == o.world && b.distance(o.center) < RESPAWN_CLEAR_M) {
                    s.respawn_at = tick + ticks(10.0);
                } else {
                    let rev = s.revision + 1;
                    *s = WorldReact { revision: rev, ..default() };
                    r.hp = o.def.health;
                    stats.respawned += 1;
                    debug!("worldfx: {} respawned", o.id);
                }
            }
        }
        // Thawed objects leave their caster's Glacius queue.
        for q in frozen_by.values_mut() {
            q.retain(|id| rt.get(id).is_some_and(|r| r.state.frozen(tick)));
        }
    }
    for (at, radius, dmg, id, world) in blasts {
        info!("worldfx: {id} explodes at ({:.1}, {:.1}, {:.1})", at.x, at.y, at.z);
        // Chain reaction: everything in the blast is hit by fire and a heavy blow.
        let hit = Hit { spell: Spell::Confringo, at, caster: 0, from: at };
        let none = |_: Vec3| None;
        for other in reached(&w, world.as_deref(), at, radius, tick) {
            if other != id {
                react(&mut w, &other, &hit, tick, &none);
            }
        }
        // Gameplay v7: proposed through the hit gate as an `Explosion` with no attacker (so a
        // `pvp=deny` zone doesn't stop it; `entity.damage` subscribers see it), applied by
        // `combat::apply_hits` the frame after.
        for (e, p, st, pid, is_player, pw) in &players {
            let d = p.0.distance(at);
            if world_of(pw) != world || d > radius || st.knocked_out(tick) || st.invulnerable(tick) {
                continue;
            }
            let hp = dmg * (1.0 - 0.5 * d / radius);
            hits.push(crate::combat::HitParty { entity: e, id: pid.0, is_player, pos: p.0 }, None, crate::combat::HitCause::Explosion, hp, None, format!("{id}'s blast"), true, false, false);
        }
    }
}

/// A replicated `WorldObjectId` + `WorldReact` entity per object whose state ever changed (doors'
/// spawn-on-first-change pattern), kept in its region's room; updated in place afterwards.
fn sync_entities(mut commands: Commands, rooms: Res<CellRooms>, mut w: ResMut<ReactWorld>, mut states: Query<&mut WorldReact>) {
    let ReactWorld { loaded, rt, dungeons, .. } = &mut *w;
    for o in loaded.values().flatten() {
        let Some(r) = rt.get_mut(&o.id) else { continue };
        if r.state == WorldReact::default() && r.entity.is_none() {
            continue;
        }
        match r.entity.and_then(|e| states.get_mut(e).ok()) {
            Some(mut s) => {
                if *s != r.state {
                    *s = r.state.clone();
                }
            }
            None if r.entity.is_none() => {
                // A dungeon's props replicate in that dungeon's room only.
                let room = match o.world.as_deref().map(|k| dungeons.get(k)) {
                    Some(Some(d)) => lightyear::prelude::Rooms::single(d.room),
                    Some(None) => continue,
                    None => rooms.player_rooms(o.cell),
                };
                let e = commands.spawn((Name::new(format!("react {}", o.id)), WorldObjectId(o.id.clone()), r.state.clone(), room, Replicate::to_clients(NetworkTarget::All))).id();
                r.entity = Some(e);
            }
            None => {}
        }
    }
}

/// Matches a level collider to a part transform (the objects layer's claim rule: same place,
/// same rotation).
pub(crate) fn same_place(a: &Transform, b: &Transform) -> bool {
    same_place_at(a, b.translation, b.rotation)
}

/// [`same_place`] against a physics pose (world colliders carry Position / Rotation, no Transform).
pub(crate) fn same_place_at(a: &Transform, at: Vec3, rot: Quat) -> bool {
    a.translation.distance_squared(at) < 0.02 * 0.02 && a.rotation.dot(rot).abs() > 0.9995
}

/// Gone objects' level colliders are disabled (and enabled again on respawn), including
/// colliders that stream in later.
fn sync_colliders(
    mut commands: Commands,
    timeline: Res<LocalTimeline>,
    mut w: ResMut<ReactWorld>,
    colliders: Query<(Entity, &Position, &Rotation, Has<ColliderDisabled>), With<WorldCollider>>,
    added: Query<(), Added<WorldCollider>>,
) {
    let tick = timeline.tick().0;
    let any_new = !added.is_empty();
    let ReactWorld { loaded, rt, .. } = &mut *w;
    for o in loaded.values().flatten() {
        if o.level_parts.is_empty() || o.world.is_some() {
            continue;
        }
        let Some(r) = rt.get_mut(&o.id) else { continue };
        let want_off = r.state.gone(tick) || r.state.displaced(tick);
        if want_off == r.colliders_off && !(want_off && any_new) {
            continue;
        }
        r.colliders_off = want_off;
        let mut n = 0;
        for (e, pos, rot, disabled) in &colliders {
            if !o.level_parts.iter().any(|p| same_place_at(p, pos.0, rot.0)) {
                continue;
            }
            if want_off && !disabled {
                commands.entity(e).insert(ColliderDisabled);
                n += 1;
            } else if !want_off && disabled {
                commands.entity(e).remove::<ColliderDisabled>();
                n += 1;
            }
        }
        if n > 0 {
            debug!("worldfx: {} collider(s) of {} {}", n, o.id, if want_off { "disabled" } else { "restored" });
        }
    }
}

/// [`sync_colliders`] for dungeon props: their colliders are the instance's own
/// (`dungeons::DungeonCollider`, placed once with a `Transform`), matched by world key and pose.
fn sync_dungeon_colliders(
    mut commands: Commands,
    timeline: Res<LocalTimeline>,
    mut w: ResMut<ReactWorld>,
    colliders: Query<(Entity, &Transform, &crate::dungeons::DungeonCollider, Has<ColliderDisabled>)>,
) {
    let tick = timeline.tick().0;
    let ReactWorld { loaded, rt, .. } = &mut *w;
    for o in loaded.values().flatten() {
        let Some(key) = o.world.as_deref() else { continue };
        if o.level_parts.is_empty() {
            continue;
        }
        let Some(r) = rt.get_mut(&o.id) else { continue };
        let want_off = r.state.gone(tick) || r.state.displaced(tick);
        if want_off == r.colliders_off {
            continue;
        }
        r.colliders_off = want_off;
        let mut n = 0;
        for (e, tf, dc, disabled) in &colliders {
            if dc.0 != key || !o.level_parts.iter().any(|p| same_place(p, tf)) {
                continue;
            }
            if want_off && !disabled {
                commands.entity(e).insert(ColliderDisabled);
                n += 1;
            } else if !want_off && disabled {
                commands.entity(e).remove::<ColliderDisabled>();
                n += 1;
            }
        }
        if n > 0 {
            debug!("worldfx: dungeon {key}: {n} collider(s) of {} {}", o.id, if want_off { "disabled" } else { "restored" });
        }
    }
}

fn log_stats(time: Res<Time<Real>>, mut next: Local<f32>, w: Res<ReactWorld>, mut last: Local<String>) {
    let now = time.elapsed_secs();
    if now < *next || w.loaded.is_empty() {
        return;
    }
    *next = now + 10.0;
    let objects: usize = w.loaded.values().map(Vec::len).sum();
    let line = format!("worldfx stats: {objects} reactive objects loaded, {} with state, {} ground marks live; {:?}", w.rt.len(), w.patches.len(), w.stats);
    if *last != line {
        info!("{line}");
        *last = line;
    }
}

#[cfg(test)]
mod gate_tests {
    use super::*;

    /// Gameplay v7: `tick_states` (now proposing blasts into `combat::WorldHits`) initialises.
    #[test]
    fn tick_states_initialises() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(tick_states);
        s.initialize(&mut w);
    }

    /// Dungeon-interact pass: the per-world loader and the dungeon collider sync initialise.
    #[test]
    fn dungeon_systems_initialise() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(load_dungeons);
        s.initialize(&mut w);
        let mut s = IntoSystem::into_system(sync_dungeon_colliders);
        s.initialize(&mut w);
        let mut s = IntoSystem::into_system(apply_world_hits);
        s.initialize(&mut w);
    }

    fn obj(id: &str, world: Option<&str>, at: Vec3) -> ReactObj {
        ReactObj {
            id: id.into(),
            world: world.map(str::to_owned),
            family: "breakable",
            center: at,
            radius: 0.5,
            half: Vec3::splat(0.5),
            def: ReactDef::from_json("breakable", None),
            level_parts: vec![],
            cell: None,
            fuse_s: 3.5,
            blast_radius: 3.5,
            blast_damage: 50.0,
            eggsac: false,
        }
    }

    /// A spell in one world never reaches another world's prop at the same coordinates, and a
    /// Reparo / Evanesco only finds its own world's.
    #[test]
    fn hits_stay_in_their_world() {
        let mut w = ReactWorld::default();
        w.loaded.insert(LoadKey::Region(0), vec![obj("Overland:Barrel", None, Vec3::ZERO)]);
        w.loaded.insert(LoadKey::Dungeon("Cav_Dungeon_03".into()), vec![obj("Cav:Barrel", Some("Cav_Dungeon_03"), Vec3::ZERO)]);
        assert_eq!(reached(&w, None, Vec3::ZERO, 1.0, 10), vec!["Overland:Barrel".to_owned()]);
        assert_eq!(reached(&w, Some("Cav_Dungeon_03"), Vec3::ZERO, 1.0, 10), vec!["Cav:Barrel".to_owned()]);
        assert!(reached(&w, Some("Cairn_Dungeon_8"), Vec3::ZERO, 1.0, 10).is_empty());
        let none = |_: Vec3| None;
        let hit = Hit { spell: Spell::Confringo, at: Vec3::ZERO, caster: 7, from: Vec3::X };
        for id in reached(&w, Some("Cav_Dungeon_03"), Vec3::ZERO, 3.0, 10) {
            react(&mut w, &id, &hit, 10, &none);
        }
        assert!(w.rt.get("Cav:Barrel").is_some_and(|r| r.state.gone(11)), "Confringo breaks the dungeon barrel");
        assert!(w.rt.get("Overland:Barrel").is_none(), "the Overland barrel at the same spot is untouched");
        assert_eq!(w.mend(None, Vec3::ZERO, Vec3::ZERO, 12), None, "nothing broken in the Overland");
        assert_eq!(w.mend(Some("Cav_Dungeon_03"), Vec3::ZERO, Vec3::ZERO, 12).map(|x| x.0), Some("Cav:Barrel".to_owned()));
    }

    /// HL's prop moves: Accio stops 2 m short at 25 m/s, Depulso launches at 6 deg (a 0.16 m arc
    /// over 6 m), Flipendo flips up in place (1.27 m, 1.02 s, 0.26 m drift).
    #[test]
    fn prop_moves_follow_hl_numbers() {
        if !hl_moves() {
            return;
        }
        let Some(Move::Throw { stop, speed, .. }) = movement(Spell::Accio) else { panic!("accio") };
        assert_eq!((stop, speed), (2.0, 25.0));
        let Some(Move::Throw { arc, dist, .. }) = movement(Spell::Depulso) else { panic!("depulso") };
        assert!((arc - 0.1577).abs() < 1e-3 && dist == 6.0, "{arc}");
        let Some(Move::Throw { arc, dist, secs, spin, .. }) = movement(Spell::Flipendo) else { panic!("flipendo") };
        assert!(arc > 1.2 && dist < 0.5 && secs == Some(1.02) && spin == 1.0);
        assert!(matches!(movement(Spell::Levioso), Some(Move::Lift)) && matches!(movement(Spell::Descendo), Some(Move::Slam)));
    }
}
