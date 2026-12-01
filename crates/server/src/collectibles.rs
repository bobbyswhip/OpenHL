//! World interactivity (backlog item 6, docs/design/collectibles.md): collectibles & puzzles,
//! server-owned. Two state shapes, same split `doors.rs` already established for shared state:
//!
//! - **Shared / world-wide** (braziers lit, Merlin Trials solved) — one truth for everyone, like
//!   a door: [`shared::net::WorldObjectId`] + [`shared::net::InteractState`] (`open` = lit/solved),
//!   replicated to all, persisted on **this server** in a small JSON file so a restart doesn't
//!   relight every torch (upgrade over `doors.rs`'s current ephemeral-per-session state — see the
//!   design doc's "Shared vs per-player" table for why these two need it and doors don't yet).
//!   Braziers are triggered by an Incendio hit the server already sees (`server::combat`'s
//!   [`crate::combat::WorldSpellHit`]); trial pieces by an [`ObjectUseRequest`] (E key in reach).
//! - **Per-player** (Field Guide pages, moth paintings, astronomy tables, Demiguise statues,
//!   balloons, chest loot) — HL's own save is single-player, so each player gets their own Field
//!   Guide; tracked per session only ([`Collected`], the exact shape of `floo::Discovered`), told
//!   to the owner only ([`CollectibleFound`] / [`ChestLooted`]), which persists it locally
//!   (`client::collect::progress`, mirrors `client::floo::discovery`) until M8's account
//!   persistence. Balloons are triggered the same way braziers are (any spell hit, not Incendio
//!   specifically — HL pops them with whatever you're holding); everything else by
//!   [`ObjectUseRequest`].

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use avian3d::prelude::*;
use bevy::prelude::*;
use lightyear::prelude::{MessageReceiver, MessageSender, NetworkTarget, Replicate, server::ClientOf};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use shared::{
    Character,
    combat::{PlayerId, Spell},
    net::{ChestLooted, CollectibleFound, InteractState, ObjectUseRequest, PlayerName, ReliableChannel, WorldObjectId},
};

#[path = "../../client/src/collect/data.rs"]
mod data;
pub use data::{CollectibleKind, CollectiblePoint, TrialPoint};

use crate::{CellRooms, ServerSettings, combat::WorldSpellHit};

/// This module's tunables as `collectibles.*` properties (docs/properties/collectibles.md; docs/design/plugins.md §12).
pub mod tuning {
    shared::tunables! {
        prefix = "collectibles";
        /// Reach that opens a chest / collects something / works a trial lever (matches `doors.rs::REACH`
        /// and the client objects module's `interact_radius`).
        #[prop(min = 0.0)]
        pub static REACH: f32 = 3.8;
        /// A spell hit lights/pops whatever world object is within this of the impact point.
        #[prop(min = 0.0)]
        pub static HIT_RADIUS: f32 = 3.0;
        /// An Incendio hit lights the nearest unlit torch within this of the impact (m): tighter than a brazier, torches sit close together on a wall.
        #[prop(unit = "m", min = 0.0)]
        pub static TORCH_HIT_RADIUS: f32 = 2.0;
        /// Regions within this of a character have their collectibles/puzzles loaded.
        #[prop(min = 0.0)]
        pub static LOAD_RADIUS: f32 = 40.0;
        /// DB point <-> exported actor position match tolerance (placement rounding / pivot offsets).
        #[prop(unit = "m", min = 0.0)]
        pub static DB_MATCH_M: f32 = 6.0;
        /// rc150: Overland chests roll their own HL loot category (`DbLootDropInfo.ObjectGroup`) instead of HL's default
        /// `Clothing_M`. Entries nothing can use today (story items, trait recipes while the Loom is shut, decor recipes
        /// while the Room's decor is off) are rerolled within the category, and gear placeholders become a real Common
        /// piece of their slot.
        #[prop()]
        pub static REAL_CATEGORIES: bool = false;
        /// rc150: with `collectibles.real_categories`, an Overland chest's HL coin is multiplied by this (0.21: one account
        /// opening every Overland chest once earns about 1,200 g instead of about 5,600 g).
        #[prop(min = 0.0, max = 1.0)]
        pub static REAL_COIN_SCALE: f32 = 0.21;
        /// rc150: with `collectibles.real_categories`, the Legendary pieces an account gets from Overland chests per real
        /// (UTC) day; past it a Legendary piece is an Epic piece of the same slot.
        #[prop(min = 0.0)]
        pub static REAL_LEGENDARY_DAILY: u32 = 1;
    }
}
#[allow(unused_imports)]
pub use self::tuning::*;

// ---------------------------------------------------------------------------
// Loading the DB once at startup (mirrors `floo::load_points`)
// ---------------------------------------------------------------------------

/// Every collectible/puzzle instance this server's world has (loaded once at startup, like
/// `floo::FlooPoints`).
#[derive(Resource, Default)]
pub struct CollectibleDb {
    pub collectibles: Vec<CollectiblePoint>,
    pub trials: Vec<TrialPoint>,
}

/// Opens `db` read-only (same convention as `floo::load_points` / `population.rs`: no `Install`,
/// no pak extraction — the client must have run at least once) and loads every row near `world`'s
/// regions.
pub fn load_points(db: &Path, origin_ue_cm: [f32; 3], region_bounds: &[(Vec3, Vec3)]) -> anyhow::Result<CollectibleDb> {
    let conn = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| anyhow::anyhow!("{}: {e}", db.display()))?;
    let mut collectibles = data::investigatable_points(hlassets::gamedb::named_points(&conn, "KnowledgeInvestigatable", None)?, origin_ue_cm, region_bounds, LOAD_RADIUS.get());
    collectibles.extend(data::demiguise_points(hlassets::gamedb::named_points(&conn, "KnowledgeLocations", Some("KO_Demiguise%"))?, origin_ue_cm, region_bounds, LOAD_RADIUS.get()));
    collectibles.extend(data::astronomy_points(hlassets::gamedb::named_points(&conn, "KnowledgeLocations", Some("KO_Astronomy%"))?, origin_ue_cm, region_bounds, LOAD_RADIUS.get()));
    collectibles.extend(data::balloon_points(hlassets::gamedb::named_points(&conn, "MiscLocations", Some("FlyingBroom_Balloon%"))?, origin_ue_cm, region_bounds, LOAD_RADIUS.get()));
    let trials = data::trial_points(hlassets::gamedb::sphinx_trial_rows(&conn)?, origin_ue_cm, region_bounds, LOAD_RADIUS.get());
    for t in &trials {
        debug!("collectibles: Merlin Trial {} ({}) at ({:.1}, {:.1}, {:.1})", t.guid, t.kind.family(), t.pos.x, t.pos.y, t.pos.z);
    }
    Ok(CollectibleDb { collectibles, trials })
}

// ---------------------------------------------------------------------------
// Per-region object loading (mirrors `doors.rs::read_doors` / `load_doors`)
// ---------------------------------------------------------------------------

/// One object this module cares about, read from a region's `objects.json`.
struct ObjDef {
    id: String,
    family: &'static str,
    pos: Vec3,
    /// Display info for a `collectible`/`demiguise`/`balloon` (resolved against [`CollectibleDb`]
    /// when first loaded); `None` means "no DB row matched within tolerance" (still collectible —
    /// the collection log just shows a generic name, see the design doc's "Confidence" section).
    kind: Option<CollectibleKind>,
    /// `chest` only: the HL loot category/table id, straight from the exporter's `chest.loot_drop`.
    loot_category: Option<String>,
    /// `chest` only: HL's own loot category (`chest.loot_drop.DbLootDropInfo.ObjectGroup`), rolled with
    /// [`REAL_CATEGORIES`].
    real_category: Option<String>,
    /// `chest` only: a padlock that starts locked (`shared::locks::initial_lock`); each player
    /// picks it for themselves (`crate::locks`).
    lock: Option<Option<u8>>,
}

/// Merlin Trials beyond Lumos / pulley (dungeon-interact pass): HL's spell-target trials, by
/// piece class (`/Game/Gameplay/SphinxPuzzles/Blueprints/H-StupefyTargets`, `I-ConfringoTargets`).
/// The brazier trial's (`B-Braziers`) braziers stay the `brazier` family (Incendio lights them);
/// [`trial_kind_of_id`] groups them. `OPENHL_MERLIN_TRIALS=0`: these pieces are not loaded.
fn trial_family(class: &str) -> Option<&'static str> {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var("OPENHL_MERLIN_TRIALS").as_deref() != Ok("0")) {
        return None;
    }
    Some(match class {
        "BP_Sphinx_Puzzle_H_Base_C" | "BP_Sphinx_Puzzle_H_StupefyTarget_C" => "trial_stupefy",
        "BP_Sphinx_Puzzle_I_Part_C" | "BP_Sphinx_Puzzle_I_ConfringoTarget_C" => "trial_confringo",
        _ => return None,
    })
}

/// The trial a piece belongs to, by family (+ the brazier trial's braziers by HL's class name in
/// the id): pieces of one kind within [`TRIAL_CLUSTER_M`] of each other are one trial.
fn trial_kind_of_id(family: &str, id: &str) -> Option<&'static str> {
    match family {
        "trial_stupefy" => Some("trial_stupefy"),
        "trial_confringo" => Some("trial_confringo"),
        "brazier" if id.contains("BP_Sphinx_Puzzle_B_Brazier") => Some("trial_braziers"),
        _ => None,
    }
}

/// Merlin Trial pieces this close to each other are one trial (m).
const TRIAL_CLUSTER_M: f32 = 25.0;

/// Does `spell` work this trial piece? HL's Stupefy targets answer to the basic cast and Stupefy
/// (HL's basic cast is its `Stupefy` tool), the Confringo targets to Confringo.
fn trial_spell(family: &str, spell: Spell) -> bool {
    match family {
        "trial_stupefy" => matches!(spell, Spell::BasicCast | Spell::Stupefy),
        "trial_confringo" => spell == Spell::Confringo,
        _ => false,
    }
}

fn family_of(j: &Value) -> Option<&'static str> {
    if let Some(f) = j.get("class").and_then(Value::as_str).and_then(trial_family) {
        return Some(f);
    }
    Some(match j.get("family").and_then(Value::as_str)? {
        "collectible" => "collectible",
        "demiguise" => "demiguise",
        "balloon" => "balloon",
        "brazier" => "brazier",
        "trial_lumos" => "trial_lumos",
        "trial_pulley" => "trial_pulley",
        "chest" => "chest",
        // HL's torches placed unlit (`bStartLit` false, every light at intensity 0): lit at runtime by the
        // player's Incendio (`IncendioComponent`), shared like a brazier (docs/design/castle-magic.md §3c).
        "light" if is_unlit_torch(j) => "torch",
        _ => return None,
    })
}

/// A `BP_Torch_C` HL never lights at load: `bStartLit` false and no light of its own (intensity 0).
fn is_unlit_torch(j: &Value) -> bool {
    j.get("class").and_then(Value::as_str) == Some("BP_Torch_C")
        && j.pointer("/params/hl/bStartLit").and_then(Value::as_bool) == Some(false)
        && j.pointer("/params/lights").and_then(Value::as_array).is_some_and(|l| !l.is_empty() && l.iter().all(|x| x.get("intensity").and_then(Value::as_f64).unwrap_or(0.0) == 0.0))
}

fn loot_category_of(j: &Value) -> Option<String> {
    let drop = j.pointer("/params/chest/loot_drop").and_then(Value::as_object)?;
    ["LootCategory", "LootCategoryID", "CategoryID", "LootTable", "ContainerType"].iter().find_map(|k| drop.get(*k).and_then(Value::as_str)).map(str::to_owned)
}

/// rc150: where the export keeps HL's loot category of a chest.
fn real_category_of(j: &Value) -> Option<String> {
    j.pointer("/params/chest/loot_drop/DbLootDropInfo/ObjectGroup").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned)
}

fn nearest_kind(pos: Vec3, db: &CollectibleDb, family: &str) -> Option<CollectibleKind> {
    let want = |k: CollectibleKind| {
        matches!(
            (family, k),
            ("collectible", CollectibleKind::FieldGuidePage | CollectibleKind::MothPainting | CollectibleKind::AstronomyTable) | ("demiguise", CollectibleKind::DemiguiseStatue) | ("balloon", CollectibleKind::Balloon)
        )
    };
    db.collectibles.iter().filter(|c| want(c.kind)).map(|c| (c.pos.distance(pos), c.kind)).filter(|(d, _)| *d <= DB_MATCH_M.get()).min_by(|a, b| a.0.total_cmp(&b.0)).map(|(_, k)| k)
}

fn read_objects(dir: &Path, db: &CollectibleDb) -> Vec<ObjDef> {
    // Parsed once, off the main thread, shared by every module (`crate::objcache`).
    let Some(v) = crate::objcache::get(dir) else { return vec![] };
    v.get("objects")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|o| {
            let family = family_of(o)?;
            let id = o.get("id")?.as_str()?.to_owned();
            let t = o.get("t")?.as_array()?;
            let f = |i: usize| t.get(i).and_then(Value::as_f64).map(|x| x as f32);
            let pos = Vec3::new(f(0)?, f(1)?, f(2)?);
            let kind = matches!(family, "collectible" | "demiguise" | "balloon").then(|| nearest_kind(pos, db, family)).flatten();
            let lock = if family == "chest" { shared::locks::initial_lock(o.get("params")) } else { None };
            let chest = family == "chest";
            Some(ObjDef { id, family, pos, kind, loot_category: chest.then(|| loot_category_of(o)).flatten(), real_category: chest.then(|| real_category_of(o)).flatten(), lock })
        })
        .collect()
}

#[derive(Default)]
struct SharedRt {
    entity: Option<Entity>,
    open: bool,
}

/// Loaded object defs (per region) + the shared (brazier/trial) replicated-entity state.
#[derive(Resource, Default)]
pub struct WorldObjects {
    loaded: HashMap<usize, Vec<ObjDef>>,
    shared: HashMap<String, SharedRt>,
    state_path: Option<PathBuf>,
    /// The cached `PhoenixGameData.sqlite` next to the world (chest loot rolls); `None` disables
    /// chest looting without disabling everything else, same posture as `floo`/`population`.
    pub(crate) db_path: Option<PathBuf>,
    /// M8: the server store's `world_state` table replaces the JSON file when present.
    store: Option<crate::store::Store>,
}

impl WorldObjects {
    /// Economy Stage A's econ sim: no objects, only the game DB for chest loot rolls.
    #[cfg(test)]
    pub(crate) fn with_db(db_path: Option<PathBuf>) -> Self {
        WorldObjects { loaded: HashMap::new(), shared: HashMap::new(), state_path: None, db_path, store: None }
    }

    /// The `trial_lumos` Merlin Trial nearest `pos` within `radius` m: (id, position, solved).
    pub fn lumos_trial_near(&self, pos: Vec3, radius: f32) -> Option<(String, Vec3, bool)> {
        self.loaded
            .values()
            .flatten()
            .filter(|o| o.family == "trial_lumos" && o.pos.distance(pos) <= radius)
            .min_by(|a, b| a.pos.distance(pos).total_cmp(&b.pos.distance(pos)))
            .map(|o| (o.id.clone(), o.pos, self.shared.get(&o.id).is_some_and(|rt| rt.open)))
    }

    /// Solves a shared piece (Merlin Trial) from another system — `crate::utility`'s Lumos
    /// crystals — exactly as `object_use_requests` does on an E press: replicated + persisted.
    pub fn solve_shared(&mut self, id: &str, states: &mut Query<&mut InteractState>) -> bool {
        let Some(rt) = self.shared.get_mut(id) else { return false };
        if rt.open {
            return false;
        }
        rt.open = true;
        if let Some(e) = rt.entity
            && let Ok(mut st) = states.get_mut(e)
        {
            st.open = true;
        }
        self.save_persisted();
        true
    }

    /// A padlocked chest's (position, Alohomora level needed — `None`: needs a key).
    pub fn chest_lock(&self, id: &str) -> Option<(Vec3, Option<u8>)> {
        let o = self.loaded.values().flatten().find(|o| o.id == id && o.family == "chest")?;
        Some((o.pos, o.lock?))
    }

    /// Built once at startup (`main.rs`, alongside `CollectibleDb`): loads any persisted
    /// shared (brazier/trial) state before the server starts accepting joins.
    pub fn new(db_path: Option<PathBuf>) -> WorldObjects {
        let mut o = WorldObjects { state_path: default_state_path(), db_path, ..default() };
        o.load_persisted();
        o
    }

    /// M8: [`WorldObjects::new`] backed by the server store's `world_state` (`obj:<id>` =
    /// `open`). A legacy `collectibles_state.json` is folded in once (when the table has no
    /// object rows yet) and left on disk untouched.
    pub fn with_store(db_path: Option<PathBuf>, store: crate::store::Store) -> WorldObjects {
        let mut o = WorldObjects { state_path: default_state_path(), db_path, store: Some(store.clone()), ..default() };
        let rows = store.call_blocking(|r| r.world_state()).and_then(|r| r).unwrap_or_else(|e| {
            warn!("collectibles: reading world_state: {e:#}");
            vec![]
        });
        let objs: Vec<String> = rows.into_iter().filter(|(_, v)| v == "open").filter_map(|(k, _)| k.strip_prefix("obj:").map(str::to_owned)).collect();
        // M06: with `persist.world.shared_puzzles = reset` the legacy file isn't folded back in.
        if objs.is_empty() && crate::persist::world_policy::durable("shared_puzzles") {
            o.load_persisted();
            if !o.shared.is_empty() {
                info!("collectibles: importing the legacy shared-state file into the store");
                o.save_persisted();
            }
        } else {
            for id in &objs {
                o.shared.entry(id.clone()).or_default().open = true;
            }
            info!("collectibles: {} previously lit/solved object(s) loaded from the store", objs.len());
        }
        o
    }
}

/// On-disk shape of the shared (world-wide) puzzle state: which ids are lit/solved. Per-player
/// progress is deliberately not here — see the module doc.
#[derive(Serialize, Deserialize, Default)]
struct SharedStateFile {
    open: Vec<String>,
}

impl WorldObjects {
    fn load_persisted(&mut self) {
        let Some(p) = &self.state_path else { return };
        let Ok(bytes) = std::fs::read(p) else { return };
        let Ok(saved) = serde_json::from_slice::<SharedStateFile>(&bytes) else { return };
        for id in saved.open {
            self.shared.entry(id).or_default().open = true;
        }
        info!("collectibles: {} previously lit/solved object(s) loaded from {}", self.shared.values().filter(|s| s.open).count(), p.display());
    }

    fn save_persisted(&self) {
        if let Some(store) = &self.store {
            let open: Vec<String> = self.shared.iter().filter(|(_, s)| s.open).map(|(k, _)| format!("obj:{k}")).collect();
            store.save("world state", move |r| {
                let t = crate::store::now();
                for k in &open {
                    r.set_world_state(k, Some("open"), t)?;
                }
                Ok(())
            });
            return;
        }
        let Some(p) = &self.state_path else { return };
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let mut open: Vec<&String> = self.shared.iter().filter(|(_, s)| s.open).map(|(k, _)| k).collect();
        open.sort();
        if let Ok(bytes) = serde_json::to_vec_pretty(&SharedStateFile { open: open.into_iter().cloned().collect() }) {
            let _ = std::fs::write(p, bytes);
        }
    }
}

/// Default persisted-state path: `OPENHL_SERVER_STATE` override, else
/// `%LOCALAPPDATA%\OpenHL\server\collectibles_state.json`.
fn default_state_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("OPENHL_SERVER_STATE") {
        return Some(PathBuf::from(p));
    }
    shared::paths::openhl_home().map(|d| d.join("server").join("collectibles_state.json"))
}

pub(crate) fn load_regions(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    settings: Res<ServerSettings>,
    db: Res<CollectibleDb>,
    mut objects: ResMut<WorldObjects>,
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
        if objects.loaded.contains_key(&i) {
            continue;
        }
        let (Some(b), Some(dir)) = (r.bounds, &r.detail) else { continue };
        if !eyes.iter().any(|e| shared::worldcol::aabb_dist(*e, b) < LOAD_RADIUS.get()) {
            continue;
        }
        if !dir.join("level.json").is_file() || !crate::objcache::ready(dir) {
            continue;
        }
        let list = read_objects(dir, &db);
        if !list.is_empty() {
            let mut counts: HashMap<&str, usize> = HashMap::new();
            for o in &list {
                *counts.entry(o.family).or_default() += 1;
            }
            info!("collectibles: {} in {} ({counts:?})", list.len(), r.key);
        }
        objects.loaded.insert(i, list);
    }
}

/// Ensures a replicated `WorldObjectId` + `InteractState` entity exists for every loaded
/// brazier/trial piece (mirrors `doors.rs::drive_doors`'s spawn-once pattern), carrying over any
/// persisted `open` state (loaded at [`CollectiblesPlugin`] startup) the first time.
fn ensure_shared_entities(mut commands: Commands, rooms: Res<CellRooms>, mut objects: ResMut<WorldObjects>) {
    let objects = &mut *objects;
    for (ri, list) in &objects.loaded {
        for o in list {
            if !matches!(o.family, "brazier" | "torch" | "trial_lumos" | "trial_pulley" | "trial_stupefy" | "trial_confringo") {
                continue;
            }
            if objects.shared.get(&o.id).is_some_and(|rt| rt.entity.is_some()) {
                continue;
            }
            let open = objects.shared.get(&o.id).is_some_and(|rt| rt.open);
            let e = commands
                .spawn((
                    Name::new(format!("{} {}", o.family, o.id)),
                    WorldObjectId(o.id.clone()),
                    InteractState { open, looted: false, progress: 0.0 },
                    rooms.player_rooms(Some(*ri)),
                    Replicate::to_clients(NetworkTarget::All),
                ))
                .id();
            objects.shared.insert(o.id.clone(), SharedRt { entity: Some(e), open });
        }
    }
}

/// rc80 (new-player walk w1): balloons have no collider, so a bolt aimed at one flew through it and only a wall hit
/// within [`HIT_RADIUS`] of a balloon ever popped it (six casts at a balloon: nothing). A player's bolt passing
/// within the radius now reports a world hit at the balloon, which [`apply_spell_hits`] pops for its caster.
/// `OPENHL_BALLOON_SWEEP=0`: wall hits only (rc79).
fn balloon_sweep(timeline: Res<lightyear::prelude::LocalTimeline>, objects: Res<WorldObjects>, db: Option<Res<CollectibleDb>>, bolts: Query<&shared::combat::Projectile>, mut hits: MessageWriter<WorldSpellHit>, mut on: Local<Option<bool>>) {
    if !*on.get_or_insert_with(|| shared::social::env_on("OPENHL_BALLOON_SWEEP")) || bolts.is_empty() {
        return;
    }
    let tick = timeline.tick().0 as f32;
    let r = HIT_RADIUS.get();
    let balloons: Vec<Vec3> = objects.loaded.values().flatten().filter(|o| o.family == "balloon").map(|o| o.pos).chain(db_balloons(db.as_deref()).map(|(p, _)| p)).collect();
    for p in bolts.iter().filter(|p| p.caster != 0 && p.target == 0) {
        let (a, b) = (p.pos_at(tick - 3.0), p.pos_at(tick));
        for &at in balloons.iter().filter(|&&at| seg_dist(a, b, at) <= r) {
            hits.write(WorldSpellHit { spell: p.spell, pos: at, caster: p.caster, dir: p.dir });
        }
    }
}

/// rc80: HL's balloons are `MiscLocations` rows in the [`CollectibleDb`] (no region object carries the `balloon`
/// family, so the spell-hit path never saw one): (position, id = the row name the client marks found).
fn db_balloons(db: Option<&CollectibleDb>) -> impl Iterator<Item = (Vec3, String)> + '_ {
    db.into_iter().flat_map(|d| d.collectibles.iter()).filter(|c| c.kind == CollectibleKind::Balloon && shared::social::env_on("OPENHL_BALLOON_SWEEP")).map(|c| (c.pos, c.name.clone()))
}

/// Distance from `p` to the segment `a`-`b`.
fn seg_dist(a: Vec3, b: Vec3, p: Vec3) -> f32 {
    let ab = b - a;
    let t = if ab.length_squared() > 1e-6 { ((p - a).dot(ab) / ab.length_squared()).clamp(0.0, 1.0) } else { 0.0 };
    (a + ab * t).distance(p)
}

/// Spell hits (`server::combat`'s [`WorldSpellHit`]): Incendio lights the nearest brazier, any
/// spell pops the nearest balloon (credited to the caster only — balloons are per-player).
fn apply_spell_hits(
    mut hits: MessageReader<WorldSpellHit>,
    mut objects: ResMut<WorldObjects>,
    mut states: Query<&mut InteractState>,
    mut found_q: Query<&mut Collected>,
    players: Query<(Entity, &PlayerId, &PlayerName, &crate::ServerPlayer)>,
    mut links: Query<&mut MessageSender<CollectibleFound>, With<ClientOf>>,
    mut dirty: Local<bool>,
    mut claimed: MessageWriter<crate::persist::CollectibleClaimed>,
    presence: Option<Res<crate::dungeon_world::DungeonPresence>>,
    mut notices: Query<&mut MessageSender<shared::net::ServerNotice>, With<ClientOf>>,
    bodies: Query<(&Position, &crate::ServerPlayer)>,
    (quest_bus, quest_players, db): (Option<Res<crate::quests::feed::GameBus>>, Query<(Entity, &Position), With<crate::ServerPlayer>>, Option<Res<CollectibleDb>>),
) {
    // A caster inside a dungeon is in another world (its frame overlaps the castle's).
    for hit in hits.read().filter(|h| !presence.as_ref().is_some_and(|p| p.in_dungeon(h.caster))) {
        let all: Vec<(&str, Vec3, String)> = objects.loaded.values().flatten().map(|o| (o.family, o.pos, o.id.clone())).chain(db_balloons(db.as_deref()).map(|(p, id)| ("balloon", p, id))).collect();
        if hit.spell == Spell::Incendio
            && let Some((_, _, id)) = all.iter().filter(|(f, p, _)| (*f == "brazier" && p.distance(hit.pos) <= HIT_RADIUS.get()) || (*f == "torch" && p.distance(hit.pos) <= TORCH_HIT_RADIUS.get())).min_by(|a, b| a.1.distance(hit.pos).total_cmp(&b.1.distance(hit.pos)))
            && let Some(rt) = objects.shared.get_mut(id)
            && !rt.open
        {
            rt.open = true;
            *dirty = true;
            if let Some(e) = rt.entity
                && let Ok(mut st) = states.get_mut(e)
            {
                st.open = true;
            }
            let d = all.iter().find(|o| &o.2 == id).map_or(f32::NAN, |o| o.1.distance(hit.pos));
            info!("collectibles: {id} lit (Incendio) by a hit at ({:.1}, {:.1}, {:.1}), {d:.1} m away", hit.pos.x, hit.pos.y, hit.pos.z);
        }
        // Merlin Trials (Stupefy / Confringo targets): the nearest unsolved piece the spell works.
        if let Some((fam, _, id)) = all.iter().filter(|(f, p, id)| trial_spell(f, hit.spell) && p.distance(hit.pos) <= HIT_RADIUS.get() && !objects.shared.get(id).is_some_and(|rt| rt.open)).min_by(|a, b| a.1.distance(hit.pos).total_cmp(&b.1.distance(hit.pos)))
            && let Some(rt) = objects.shared.get_mut(id)
        {
            rt.open = true;
            *dirty = true;
            if let Some(e) = rt.entity
                && let Ok(mut st) = states.get_mut(e)
            {
                st.open = true;
            }
            info!("collectibles: {:?} struck Merlin Trial piece {id} ({fam})", hit.spell);
            if let Some((_, _, _, sp)) = players.iter().find(|(_, pid, _, _)| pid.0 == hit.caster)
                && let Ok(mut tx) = notices.get_mut(sp.link)
            {
                let (done, of) = trial_progress(&objects, id);
                tx.send::<ReliableChannel>(shared::net::ServerNotice { text: format!("A Merlin Trial target glows ({done}/{of})."), kicked: false });
            }
        }
        if let Some((_, _, id)) = all.iter().filter(|(f, p, _)| *f == "balloon" && p.distance(hit.pos) <= HIT_RADIUS.get()).min_by(|a, b| a.1.distance(hit.pos).total_cmp(&b.1.distance(hit.pos)))
            && let Some((pe, _, name, sp)) = players.iter().find(|(_, pid, _, _)| pid.0 == hit.caster)
            && let Ok(mut found) = found_q.get_mut(pe)
            && found.0.insert(id.clone())
        {
            if let Ok(mut tx) = links.get_mut(sp.link) {
                tx.send::<ReliableChannel>(CollectibleFound { id: id.clone(), kind: CollectibleKind::Balloon.wire().into(), name: Some(CollectibleKind::Balloon.display().into()) });
            }
            claimed.write(crate::persist::CollectibleClaimed { player: pe, id: id.clone(), kind: CollectibleKind::Balloon.wire().into(), name: Some(CollectibleKind::Balloon.display().into()) });
            info!("collectibles: {} popped a balloon ({id})", name.0);
        }
    }
    // A Merlin Trial whose every piece is now lit / struck is solved: once, for everyone near.
    if *dirty {
        for (trial, at) in solved_trials(&mut objects) {
            info!("collectibles: Merlin Trial {trial} solved");
            // Quests hook (docs/design/rp-loop.md): everyone at the trial shares the solve.
            for (pe, p) in &quest_players {
                if p.0.distance(at) <= 40.0 {
                    crate::quests::emit(quest_bus.as_deref(), pe, crate::quests::model::Ev::TrialSolved);
                }
            }
            for (p, sp) in &bodies {
                if p.0.distance(at) <= 40.0
                    && let Ok(mut tx) = notices.get_mut(sp.link)
                {
                    tx.send::<ReliableChannel>(shared::net::ServerNotice { text: "Merlin Trial solved.".into(), kicked: false });
                }
            }
        }
    }
    if *dirty {
        objects.save_persisted();
        *dirty = false;
    }
}

/// The Merlin Trial pieces of `id`'s trial: (solved, of).
fn trial_progress(o: &WorldObjects, id: &str) -> (usize, usize) {
    let Some(me) = o.loaded.values().flatten().find(|x| x.id == id) else { return (0, 0) };
    let Some(kind) = trial_kind_of_id(me.family, &me.id) else { return (0, 0) };
    let pieces: Vec<&ObjDef> = o.loaded.values().flatten().filter(|x| trial_kind_of_id(x.family, &x.id) == Some(kind)).collect();
    let pts: Vec<Vec3> = pieces.iter().map(|x| x.pos).collect();
    let Some(c) = crate::dungeon_world::clusters(&pts, TRIAL_CLUSTER_M).into_iter().find(|c| c.iter().any(|&i| pieces[i].id == id)) else { return (0, 0) };
    (c.iter().filter(|&&i| o.shared.get(&pieces[i].id).is_some_and(|rt| rt.open)).count(), c.len())
}

/// Trials (clusters of one kind's pieces) that are complete and not yet marked: marks them
/// (`<first piece>#trial`, persisted with the shared state) and returns (trial id, centre).
fn solved_trials(o: &mut WorldObjects) -> Vec<(String, Vec3)> {
    let mut out = vec![];
    for kind in ["trial_stupefy", "trial_confringo", "trial_braziers"] {
        let pieces: Vec<(String, Vec3)> = o.loaded.values().flatten().filter(|x| trial_kind_of_id(x.family, &x.id) == Some(kind)).map(|x| (x.id.clone(), x.pos)).collect();
        let pts: Vec<Vec3> = pieces.iter().map(|x| x.1).collect();
        for c in crate::dungeon_world::clusters(&pts, TRIAL_CLUSTER_M) {
            let mut ids: Vec<&str> = c.iter().map(|&i| pieces[i].0.as_str()).collect();
            ids.sort_unstable();
            let key = format!("{}#trial", ids[0]);
            if o.shared.get(&key).is_some_and(|rt| rt.open) || !ids.iter().all(|id| o.shared.get(*id).is_some_and(|rt| rt.open)) {
                continue;
            }
            o.shared.entry(key.clone()).or_default().open = true;
            let centre = c.iter().map(|&i| pieces[i].1).sum::<Vec3>() / c.len() as f32;
            out.push((key, centre));
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Per-player progress
// ---------------------------------------------------------------------------

/// On a player entity: which collectible/chest ids they've found/looted this session (the exact
/// shape of `floo::Discovered` — see the module doc for why this isn't persisted server-side).
#[derive(Component, Default)]
pub struct Collected(pub HashSet<String>);

/// M01 (upgrade checklist): where an `ObjectUseRequest` may resolve. A dungeon's frame overlaps
/// the castle's coordinates, so reach alone can't keep worlds apart: an Overland object answers
/// only an Overland player, and a player inside a dungeon only ever reaches that dungeon's own
/// objects (`dungeon_world::chests` matches them inside the player's `PlayerWorld::Dungeon(key)`).
#[derive(Debug, PartialEq, Eq)]
enum UseRoute {
    Overland,
    Dungeon,
    /// An Overland player naming an id that isn't an Overland object (e.g. a dungeon chest).
    Refuse,
}

fn use_route(world: Option<&shared::net::PlayerWorld>, overland_object: bool) -> UseRoute {
    match (world.is_none_or(crate::dungeons::in_overland), overland_object) {
        (false, _) => UseRoute::Dungeon,
        (true, true) => UseRoute::Overland,
        (true, false) => UseRoute::Refuse,
    }
}

/// G44: a Demiguise statue is collectable only in HL's night (dusk → dawn,
/// [`shared::ambient::hl_night`]) on the server's one clock. No clock (a bare test server):
/// allowed, like `beasts`' night rule.
fn demiguise_awake(clock: Option<&crate::clock::GameClock>) -> bool {
    clock.is_none_or(|c| shared::ambient::hl_night(c.minutes))
}

/// `ObjectUseRequest` (E key in reach): chests, collectibles, Merlin Trial pieces. Validates
/// world ([`use_route`], M01) and proximity (same [`REACH`] as a door/chest) before trusting it.
fn object_use_requests(
    mut links: Query<(&mut MessageReceiver<ObjectUseRequest>, &crate::ClientInfo, &mut MessageSender<CollectibleFound>, &mut MessageSender<ChestLooted>, &mut MessageSender<shared::net::ServerNotice>), With<ClientOf>>,
    mut players: Query<(&Position, &mut Collected, &PlayerName, Option<&crate::locks::UnlockedChests>, Option<&shared::net::PlayerWorld>, Option<&shared::combat::PlayerId>, Option<&crate::persist::Persisted>)>,
    clock: Option<Res<crate::clock::GameClock>>,
    mut objects: ResMut<WorldObjects>,
    mut states: Query<&mut InteractState>,
    mut conn: Local<Option<rusqlite::Connection>>,
    mut dirty: Local<bool>,
    mut claimed: MessageWriter<crate::persist::CollectibleClaimed>,
    mut chests: MessageWriter<crate::persist::ChestClaimed>,
    lumos_trials: Option<Res<crate::utility::LumosTrials>>,
    mut dungeon_uses: Option<ResMut<crate::dungeon_world::DungeonUses>>,
    mut plugins: Option<ResMut<crate::plugins::PluginHost>>,
    quest_bus: Option<Res<crate::quests::feed::GameBus>>,
    (mut daily, store): (Option<ResMut<crate::economy::EconomyDaily>>, Option<Res<crate::store::Store>>),
) {
    for (mut rx, info, mut found_tx, mut loot_tx, mut notice_tx) in &mut links {
        let Some(ObjectUseRequest(id)) = rx.receive().last() else { continue };
        let Some(player) = info.player else { continue };
        let Ok((pos, mut collected, name, unlocked, world, pid, persisted)) = players.get_mut(player) else { continue };
        let found = objects.loaded.values().flatten().find(|o| o.id == id).map(|o| (o.family, o.pos, o.kind, o.loot_category.clone(), o.lock, o.real_category.clone()));
        let Some((family, def_pos, kind, loot_category, lock, real_category)) = (match use_route(world, found.is_some()) {
            UseRoute::Overland => found,
            // Inside a dungeon: only that dungeon's own objects (`crate::dungeon_world`).
            UseRoute::Dungeon => {
                if let Some(u) = dungeon_uses.as_mut() {
                    u.0.push((player, id));
                }
                continue;
            }
            UseRoute::Refuse => {
                info!("collectibles: {} asked for {id} from the Overland: not an Overland object, refused", name.0);
                continue;
            }
        }) else {
            continue;
        };
        if def_pos.distance(pos.0) > REACH.get() {
            continue;
        }
        // A padlocked chest opens only for a player who picked it (Alohomora, `crate::locks`).
        if lock.is_some() && !unlocked.is_some_and(|u| u.0.contains(&id)) {
            info!("collectibles: {} tried {id} — still padlocked for them", name.0);
            continue;
        }
        // G44: HL's Demiguise statues can only be collected at night (moonlight reveals them).
        if family == "demiguise" && !demiguise_awake(clock.as_deref()) {
            info!("collectibles: {} tried Demiguise statue {id} by day: refused", name.0);
            notice_tx.send::<ReliableChannel>(shared::net::ServerNotice { text: "The Demiguise statue only reveals itself at night.".into(), kicked: false });
            continue;
        }
        // Plugins: `object-interact` (cancellable; the reason, if any, is shown to the player).
        if let Some(pid) = pid {
            use plugin_host::wit_events as pev;
            let i = pev::Interact { player: pid.0, object: id.clone(), family: family.to_string(), pos: crate::plugins::hub::v3(def_pos) };
            if let Err(why) = crate::plugins::gate(plugins.as_deref_mut(), pev::Event::ObjectInteract(i)) {
                info!("collectibles: {} used {id}: cancelled by a plugin", name.0);
                if let Some(text) = why {
                    notice_tx.send::<ReliableChannel>(shared::net::ServerNotice { text, kicked: false });
                }
                continue;
            }
        }
        match family {
            "collectible" | "demiguise" => {
                if collected.0.insert(id.clone()) {
                    let kind = kind.unwrap_or(CollectibleKind::FieldGuidePage);
                    found_tx.send::<ReliableChannel>(CollectibleFound { id: id.clone(), kind: kind.wire().into(), name: Some(kind.display().into()) });
                    claimed.write(crate::persist::CollectibleClaimed { player, id: id.clone(), kind: kind.wire().into(), name: Some(kind.display().into()) });
                    info!("collectibles: {} found {} ({id})", name.0, kind.display());
                }
            }
            "chest" => {
                if collected.0.insert(id.clone()) {
                    if conn.is_none()
                        && let Some(p) = &objects.db_path
                    {
                        *conn = rusqlite::Connection::open_with_flags(p, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok();
                    }
                    let items = if REAL_CATEGORIES.get() {
                        // rc150: HL's own category, its Legendary pieces under the account's daily cap.
                        let account = crate::economy::account_key(persisted, pid.map_or(0, |p| p.0));
                        let had = daily.as_mut().map_or(0, |d| d.tally(account, LEGENDARY_TALLY));
                        let cat = real_category.as_deref().or(loot_category.as_deref());
                        let r = conn.as_ref().map(|c| real_chest_roll(c, cat, &id, REAL_LEGENDARY_DAILY.get().saturating_sub(had), REAL_COIN_SCALE.get())).unwrap_or_default();
                        if let Some(d) = daily.as_mut() {
                            d.add_tally(store.as_deref(), account, LEGENDARY_TALLY, r.legendary);
                        }
                        info!(
                            "collectibles: {} looted {id} ({}, real category): {:?}; skipped {:?}, Legendary {} kept {} rolled down",
                            name.0,
                            cat.unwrap_or("default category"),
                            r.items,
                            r.skipped,
                            r.legendary,
                            r.rolled_down
                        );
                        r.items
                    } else {
                        let items = conn.as_ref().map(|c| crate::inventory::roll_loot(c, loot_category.as_deref(), &id)).unwrap_or_default();
                        info!("collectibles: {} looted {id} ({}): {items:?}", name.0, loot_category.as_deref().unwrap_or("default category"));
                        items
                    };
                    loot_tx.send::<ReliableChannel>(ChestLooted { id: id.clone(), items: items.clone() });
                    chests.write(crate::persist::ChestClaimed { player, id: id.clone(), items: items.clone(), tier: crate::gear::OVERLAND_CHEST_TIER.get() as u8 });
                }
            }
            // A Lumos trial with its crystals loaded is solved by leading the glowbugs into them
            // (`crate::utility`), not by a press.
            "trial_lumos" if lumos_trials.as_ref().is_some_and(|t| t.0.contains(&id)) => {
                info!("collectibles: {} pressed Lumos trial {id}: solved with Lumos and its glowbugs", name.0);
            }
            "trial_lumos" | "trial_pulley" => {
                if let Some(rt) = objects.shared.get_mut(&id)
                    && !rt.open
                {
                    rt.open = true;
                    *dirty = true;
                    if let Some(e) = rt.entity
                        && let Ok(mut st) = states.get_mut(e)
                    {
                        st.open = true;
                    }
                    info!("collectibles: {} solved Merlin Trial {id} ({family})", name.0);
                    // Quests hook (docs/design/rp-loop.md).
                    crate::quests::emit(quest_bus.as_deref(), player, crate::quests::model::Ev::TrialSolved);
                }
            }
            _ => {}
        }
    }
    if *dirty {
        objects.save_persisted();
        *dirty = false;
    }
}

// ---------------------------------------------------------------------------
// rc150: real chest categories (`collectibles.real_categories`, default off)
// ---------------------------------------------------------------------------

/// `EconomyDaily` tally: Legendary pieces an account got from Overland chests today.
const LEGENDARY_TALLY: &str = "overland_legendary";

/// Tries per left-out entry to find something usable in the same category.
const REROLL_TRIES: usize = 4;

/// HL item types that are story, mission, quest-note or puzzle objects, never loot for a bag.
const STORY_TYPES: &[&str] = &["MissionContainerSpawn", "MissionItem", "MissionItemSpawn", "SystemicContainerSpawn", "SystemicItemSpawn"];

/// A real-category roll: its items, plus what it left out and its Legendary pieces (the log and the census).
#[derive(Default, Debug, Clone, PartialEq)]
pub(crate) struct RealRoll {
    pub items: Vec<String>,
    /// Entries nothing can use today, each rerolled within the category.
    pub skipped: Vec<String>,
    /// Legendary pieces kept (under the daily cap).
    pub legendary: u32,
    /// Legendary pieces past the cap, given as an Epic piece of the same slot.
    pub rolled_down: u32,
}

enum Pick {
    Coin(u64),
    Item(String),
    Skip,
}

/// rc150: an Overland chest's roll of HL's own `category`. A left-out entry ([`real_entry`]) is rerolled within the
/// category up to [`REROLL_TRIES`] times (the first usable entry of a reroll); `legendary_left` Legendary pieces are
/// kept, the rest roll down to Epic; the coin is summed and multiplied by `coin_scale` into one `Knuts` stack.
pub(crate) fn real_chest_roll(conn: &rusqlite::Connection, category: Option<&str>, seed: &str, legendary_left: u32, coin_scale: f32) -> RealRoll {
    let mut r = RealRoll::default();
    let mut left = legendary_left;
    let mut knuts: u64 = 0;
    let roll = |s: &str| crate::inventory::roll_loot_with(conn, category, s, false);
    for (i, e) in roll(seed).iter().enumerate() {
        match real_entry(conn, e, &format!("{seed}#{i}"), &mut left, &mut r) {
            Pick::Coin(n) => knuts += n,
            Pick::Item(s) => r.items.push(s),
            Pick::Skip => {
                let j = r.skipped.len();
                r.skipped.push(e.clone());
                if let Some(found) = (0..REROLL_TRIES).find_map(|k| {
                    let s = format!("{seed}#re{j}.{k}");
                    roll(&s).iter().enumerate().find_map(|(m, e)| match real_entry(conn, e, &format!("{s}#{m}"), &mut left, &mut r) {
                        Pick::Skip => None,
                        p => Some(p),
                    })
                }) {
                    match found {
                        Pick::Coin(n) => knuts += n,
                        Pick::Item(s) => r.items.push(s),
                        Pick::Skip => {}
                    }
                }
            }
        }
    }
    let pay = (knuts as f64 * coin_scale.max(0.0) as f64).round().min(u32::MAX as f64) as u32;
    if pay > 0 {
        r.items.push(format!("{} x{pay}", crate::inventory::LOOT_MONEY_ITEM));
    }
    r
}

/// One entry of a real-category roll: coin, an item to give (a placeholder as a real Common piece of its slot, a
/// Legendary piece past the cap as an Epic one), or left out (story items, dead recipes, nothing to swap in).
fn real_entry(conn: &rusqlite::Connection, e: &str, seed: &str, left: &mut u32, r: &mut RealRoll) -> Pick {
    let Some((id, n)) = e.rsplit_once(" x") else { return Pick::Item(e.to_owned()) };
    if id == crate::inventory::LOOT_MONEY_ITEM {
        return Pick::Coin(n.parse().unwrap_or(0));
    }
    let piece = |slot: Option<String>, rarity: &str| slot.and_then(|s| slot_piece(conn, &s, rarity, seed)).map_or(Pick::Skip, |p| Pick::Item(format!("{p} x{n}")));
    if crate::inventory::hl_gear_placeholder(conn, id) {
        return piece(placeholder_slot(conn, id), "Common");
    }
    let (ty, rarity): (String, String) =
        conn.query_row("SELECT IFNULL(ItemType, ''), IFNULL(RarityTier, '') FROM ItemDefinition WHERE ItemID = ?1 COLLATE BINARY", [id], |q| Ok((q.get(0)?, q.get(1)?))).unwrap_or_default();
    if unusable(&ty) {
        return Pick::Skip;
    }
    if rarity == "Legendary"
        && let Some(slot) = gear_slot(conn, id)
    {
        if *left == 0 {
            r.rolled_down += 1;
            return piece(Some(slot), "Epic");
        }
        *left -= 1;
        r.legendary += 1;
    }
    Pick::Item(e.to_owned())
}

/// Story items always; trait recipes while the Loom can't weave (`dungeon_loot::trait_recipes_roll`); decor recipes
/// while the Room's decor is off (`inventory::decor_recipes_closed`).
fn unusable(item_type: &str) -> bool {
    STORY_TYPES.contains(&item_type) || (item_type == "Recipe_GearTrait" && !crate::dungeon_loot::trait_recipes_roll()) || (item_type == "Recipe_Transfig" && crate::inventory::decor_recipes_closed())
}

/// A gear piece's slot (`GearItems.SlotID`: Back, Face, Hand, Head, Neck, Outfit).
fn gear_slot(conn: &rusqlite::Connection, id: &str) -> Option<String> {
    conn.query_row("SELECT SlotID FROM GearItems WHERE GearID = ?1 COLLATE BINARY", [id], |q| q.get(0)).ok()
}

/// A placeholder's slot, from its `Registry` subtype (`GearBack` -> `Back`).
fn placeholder_slot(conn: &rusqlite::Connection, id: &str) -> Option<String> {
    let sub: String = conn.query_row("SELECT SubtypeID FROM Registry WHERE RegistryID = ?1", [id], |q| q.get(0)).ok()?;
    sub.strip_prefix("Gear").map(str::to_owned)
}

/// A real piece of `slot` and `rarity` from HL's own `RONE_Gear_<slot>_<rarity>` loot container (weighted, stable per
/// `seed`); `None` when it holds none.
fn slot_piece(conn: &rusqlite::Connection, slot: &str, rarity: &str, seed: &str) -> Option<String> {
    let rows: Vec<(String, f64)> = conn
        .prepare("SELECT ItemID, IFNULL(ItemRandomWeight, 0) FROM VirtualContainerContents WHERE VContainerID = ?1")
        .and_then(|mut s| s.query_map([format!("RONE_Gear_{slot}_{rarity}")], |q| Ok((q.get(0)?, q.get(1)?)))?.collect())
        .unwrap_or_default();
    let rows: Vec<(String, f64)> = rows.into_iter().filter(|(id, _)| gear_slot(conn, id).as_deref() == Some(slot)).collect();
    let h = seed.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3));
    let u = (h >> 11) as f64 / (1u64 << 53) as f64;
    let total: f64 = rows.iter().map(|r| r.1.max(0.0)).sum();
    if total <= 0.0 {
        return rows.get((u * rows.len() as f64) as usize).map(|r| r.0.clone());
    }
    let mut x = u * total;
    rows.iter()
        .find(|r| {
            x -= r.1.max(0.0);
            x < 0.0
        })
        .or(rows.last())
        .map(|r| r.0.clone())
}

// ---------------------------------------------------------------------------
// Plugin
// ---------------------------------------------------------------------------

/// Registers the systems only; `main.rs` inserts [`CollectibleDb`] and [`WorldObjects`] itself
/// (via [`WorldObjects::new`]) the same way it inserts `floo::FlooPoints`, since both need the
/// game DB path computed before any plugin builds.
pub struct CollectiblesPlugin;

impl Plugin for CollectiblesPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Update, (load_regions, ensure_shared_entities, balloon_sweep, apply_spell_hits, object_use_requests, log_stats).chain());
    }
}

/// (collectibles known across loaded regions, by family).
fn stats(o: &WorldObjects) -> HashMap<&'static str, usize> {
    let mut counts: HashMap<&'static str, usize> = HashMap::new();
    for def in o.loaded.values().flatten() {
        *counts.entry(def.family).or_default() += 1;
    }
    counts
}

/// Every 10 s, once there's something to say: a one-line summary (verification/debugging).
fn log_stats(time: Res<Time<Real>>, mut next: Local<f32>, objects: Res<WorldObjects>) {
    let now = time.elapsed_secs();
    if now < *next || objects.loaded.is_empty() {
        return;
    }
    *next = now + 10.0;
    let counts = stats(&objects);
    if counts.is_empty() {
        return;
    }
    let lit = objects.shared.values().filter(|s| s.open).count();
    info!("collectibles: {counts:?}, {lit}/{} shared (brazier/trial) lit or solved", objects.shared.len());
}

#[cfg(test)]
mod m01_tests {
    use super::*;
    use shared::net::PlayerWorld;

    /// M01: Overland objects answer only Overland players; dungeon players only reach their
    /// dungeon's objects (even when the id also names an Overland object).
    #[test]
    fn object_requests_stay_in_their_world() {
        let dungeon = PlayerWorld::Dungeon("Castle_Dungeon_10".into());
        assert_eq!(use_route(None, true), UseRoute::Overland);
        assert_eq!(use_route(Some(&PlayerWorld::Overland), true), UseRoute::Overland);
        assert_eq!(use_route(Some(&PlayerWorld::Overland), false), UseRoute::Refuse);
        assert_eq!(use_route(Some(&dungeon), true), UseRoute::Dungeon);
        assert_eq!(use_route(Some(&dungeon), false), UseRoute::Dungeon);
    }

    /// G44: Demiguise statues answer only between HL's dusk (18:30) and dawn (05:46).
    #[test]
    fn demiguise_only_at_night() {
        let at = |h: f32, m: f32| crate::clock::GameClock { day: 1, minutes: h * 60.0 + m, scale: 0.5, days: 0 };
        assert!(!demiguise_awake(Some(&at(12.0, 0.0))));
        assert!(!demiguise_awake(Some(&at(18.0, 29.0))));
        assert!(demiguise_awake(Some(&at(18.0, 30.0))));
        assert!(demiguise_awake(Some(&at(0.0, 0.0))));
        assert!(demiguise_awake(Some(&at(5.0, 45.0))));
        assert!(!demiguise_awake(Some(&at(5.0, 46.0))));
        assert!(demiguise_awake(None));
    }

    #[test]
    fn object_use_requests_initialises() {
        let mut world = World::new();
        let mut schedule = Schedule::default();
        schedule.add_systems(object_use_requests);
        schedule.initialize(&mut world).expect("object_use_requests initialises");
    }

    /// rc80: the balloon sweep initialises; a bolt's segment within the radius of a point counts.
    #[test]
    fn balloon_sweep_initialises_and_measures() {
        let mut world = World::new();
        let mut schedule = Schedule::default();
        schedule.add_systems(balloon_sweep);
        schedule.initialize(&mut world).expect("balloon_sweep initialises");
        assert!((seg_dist(Vec3::ZERO, Vec3::new(10.0, 0.0, 0.0), Vec3::new(5.0, 2.0, 0.0)) - 2.0).abs() < 1e-5);
        assert!((seg_dist(Vec3::ZERO, Vec3::new(10.0, 0.0, 0.0), Vec3::new(13.0, 4.0, 0.0)) - 5.0).abs() < 1e-5, "past the end");
    }

    /// Dungeon-interact pass: the spell-hit system (now with notices and bodies) initialises.
    #[test]
    fn apply_spell_hits_initialises() {
        let mut world = World::new();
        let mut schedule = Schedule::default();
        schedule.add_systems(apply_spell_hits);
        schedule.initialize(&mut world).expect("apply_spell_hits initialises");
    }

    /// A Merlin Trial (pieces of one kind clustered) is solved once, when its last piece is.
    #[test]
    fn merlin_trial_solves_once_all_pieces_are_struck() {
        let piece = |id: &str, family: &'static str, x: f32| ObjDef { id: id.into(), family, pos: Vec3::new(x, 0.0, 0.0), kind: None, loot_category: None, real_category: None, lock: None };
        let mut o = WorldObjects::default();
        o.loaded.insert(0, vec![piece("HN_AV:T1", "trial_stupefy", 0.0), piece("HN_AV:T2", "trial_stupefy", 5.0), piece("HN_AL:Far", "trial_stupefy", 500.0), piece("HN_AU:BP_Sphinx_Puzzle_B_Brazier_2", "brazier", 900.0)]);
        assert!(trial_spell("trial_stupefy", Spell::BasicCast) && !trial_spell("trial_stupefy", Spell::Confringo) && trial_spell("trial_confringo", Spell::Confringo));
        o.shared.entry("HN_AV:T1".into()).or_default().open = true;
        assert_eq!(trial_progress(&o, "HN_AV:T1"), (1, 2));
        assert!(solved_trials(&mut o).is_empty());
        o.shared.entry("HN_AV:T2".into()).or_default().open = true;
        assert_eq!(solved_trials(&mut o).len(), 1);
        assert!(solved_trials(&mut o).is_empty(), "announced once");
        o.shared.entry("HN_AU:BP_Sphinx_Puzzle_B_Brazier_2".into()).or_default().open = true;
        assert_eq!(solved_trials(&mut o).len(), 1, "the brazier trial's only brazier lit");
    }
}

#[cfg(test)]
mod rc150_tests {
    use super::*;

    /// HL's table shapes, small: a mixed recipe category, trait recipes only, a placeholder, a Legendary piece, coin.
    fn db() -> rusqlite::Connection {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE LootCategories (CategoryID TEXT, ContainerRollsLow INT, ContainerRollsHigh INT, RollType TEXT);
             CREATE TABLE LootContainerContents (LootCategoryID TEXT, ContainerID TEXT, ContainerRandomWeight REAL, ItemRollCount INT);
             CREATE TABLE VirtualContainerList (VContainerID TEXT, SubtypeID TEXT);
             CREATE TABLE VirtualContainerContents (VContainerID TEXT, ItemID TEXT, ItemQuantity INT, ItemQuantityHigh INT, ItemRandomWeight REAL, ContainerID TEXT);
             CREATE TABLE ItemDefinition (ItemID TEXT, ItemType TEXT, RarityTier TEXT);
             CREATE TABLE GearItems (GearID TEXT, SlotID TEXT, GearAppearanceID TEXT);
             CREATE TABLE Registry (RegistryID TEXT, SubtypeID TEXT);
             INSERT INTO LootCategories VALUES ('MIX',1,1,'RandomByWeight'), ('TRAITS',1,1,'RandomByWeight'), ('PH',1,1,'RandomByWeight'),
               ('LEG',1,1,'RandomByWeight'), ('COIN',1,1,'RandomByWeight'), ('NOTE',1,1,'RandomByWeight');
             INSERT INTO LootContainerContents VALUES ('MIX','ITEM_Recipe_GearTrait_A',1,1), ('MIX','ITEM_Recipe_Transfiguration_B',1,1),
               ('MIX','ITEM_Quest_Note_C',1,1), ('MIX','ITEM_Recipe_Wand01_Var1',1,1),
               ('TRAITS','ITEM_Recipe_GearTrait_A',1,1), ('NOTE','ITEM_PuzzleRoom_Note',1,1), ('PH','ITEM_Back_Generic_01',1,1),
               ('LEG','ITEM_Back_088_Legendary',1,1), ('COIN','BASIC_100Knuts',0,5);
             INSERT INTO VirtualContainerList VALUES ('BASIC_100Knuts','LootDrop'), ('RONE_Gear_Back_Common','GearCategory'), ('RONE_Gear_Back_Epic','GearCategory');
             INSERT INTO VirtualContainerContents VALUES ('BASIC_100Knuts','Knuts',100,100,100,'None'),
               ('RONE_Gear_Back_Common','Back_002_Common',1,1,10,'None'), ('RONE_Gear_Back_Common','Back_Generic_01',1,1,10,'None'),
               ('RONE_Gear_Back_Epic','Back_050_Epic',1,1,10,'None');
             INSERT INTO ItemDefinition VALUES ('Recipe_GearTrait_A','Recipe_GearTrait','Rare'), ('Recipe_Transfiguration_B','Recipe_Transfig','Common'),
               ('Quest_Note_C','MissionItem','Default'), ('PuzzleRoom_Note','SystemicContainerSpawn','Default'), ('Recipe_Wand01_Var1','Recipe_Wand','Common'),
               ('Back_Generic_01','GearStated','Common'), ('Back_002_Common','GearStated','Common'), ('Back_050_Epic','GearStated','Epic'),
               ('Back_088_Legendary','GearAesthetic','Legendary'), ('Knuts','SPECIAL','Default');
             INSERT INTO GearItems VALUES ('Back_002_Common','Back','GA_Back_002'), ('Back_050_Epic','Back','GA_Back_050'), ('Back_088_Legendary','Back','GA_Back_088');
             INSERT INTO Registry VALUES ('Back_Generic_01','GearBack');",
        )
        .unwrap();
        c
    }

    fn ids(r: &RealRoll) -> Vec<&str> {
        r.items.iter().map(|s| s.rsplit_once(" x").map_or(s.as_str(), |(id, _)| id)).collect()
    }

    /// The category is read from where the export keeps it; the old lookup (the default, rolled with the option off)
    /// still finds nothing there.
    #[test]
    fn the_real_category_is_the_object_group() {
        let o = serde_json::json!({"params": {"chest": {"loot_drop": {"DbLootDropInfo": {"ObjectGroup": "DUNG_General_Large"}, "bNetAddressable": true}}}});
        assert_eq!(real_category_of(&o).as_deref(), Some("DUNG_General_Large"));
        assert_eq!(loot_category_of(&o), None, "off: the default category, as before");
        assert_eq!(real_category_of(&serde_json::json!({"params": {"chest": {"loot_drop": {}}}})), None);
        assert!(!REAL_CATEGORIES.get(), "off by default");
    }

    /// With the option off a chest rolls exactly what it rolled before rc150.
    #[test]
    fn off_rolls_as_before() {
        let c = db();
        let drop = shared::social::env_on("OPENHL_LOOT_DROP_GEAR_PLACEHOLDERS");
        for cat in ["PH", "MIX", "LEG", "COIN"] {
            for i in 0..50 {
                let seed = format!("SUB_X:BP_S_Container{i}");
                assert_eq!(crate::inventory::roll_loot(&c, Some(cat), &seed), crate::inventory::roll_loot_with(&c, Some(cat), &seed, drop));
            }
        }
        assert!(crate::inventory::roll_loot(&c, Some("PH"), "ph0").is_empty() || !drop, "off: a placeholder is left out, as rc149");
    }

    /// Trait recipes (Loom shut), decor recipes (decor off) and story items are left out and rerolled in the category.
    #[test]
    fn dead_entries_are_rerolled_within_the_category() {
        let c = db();
        let traits_dead = !crate::dungeon_loot::trait_recipes_roll();
        let decor_dead = crate::inventory::decor_recipes_closed();
        let (mut wands, mut skipped) = (0, 0);
        for i in 0..200 {
            let r = real_chest_roll(&c, Some("MIX"), &format!("mix{i}"), 1, 1.0);
            assert!(r.items.len() <= 1, "{r:?}");
            for id in ids(&r) {
                assert_ne!(id, "Quest_Note_C", "story items are never granted");
                assert!(!(traits_dead && id == "Recipe_GearTrait_A"), "{r:?}");
                assert!(!(decor_dead && id == "Recipe_Transfiguration_B"), "{r:?}");
                wands += (id == "Recipe_Wand01_Var1") as u32;
            }
            skipped += r.skipped.len();
        }
        assert!(skipped > 0);
        // One usable entry in four (defaults): without the reroll about 50 of 200; with it most.
        assert!(wands > 100, "rerolled into the usable entry: {wands}");
        // Nothing usable in the category: nothing, and said.
        let n = real_chest_roll(&c, Some("NOTE"), "note", 1, 1.0);
        assert!(n.items.is_empty() && n.skipped == ["PuzzleRoom_Note x1"], "{n:?}");
        if traits_dead {
            let t = real_chest_roll(&c, Some("TRAITS"), "traits", 1, 1.0);
            assert!(t.items.is_empty() && t.skipped.len() == 1, "{t:?}");
        }
    }

    /// A gear placeholder is a real Common piece of its slot (never the placeholder itself).
    #[test]
    fn placeholders_become_a_common_piece_of_their_slot() {
        let c = db();
        for i in 0..20 {
            let r = real_chest_roll(&c, Some("PH"), &format!("ph{i}"), 1, 1.0);
            assert_eq!(r.items, ["Back_002_Common x1"], "{r:?}");
        }
    }

    /// Legendary pieces under the day's cap are kept; past it each is an Epic piece of the same slot.
    #[test]
    fn legendary_past_the_cap_rolls_down_to_epic() {
        let c = db();
        let r = real_chest_roll(&c, Some("LEG"), "leg", 1, 1.0);
        assert_eq!((r.items.clone(), r.legendary, r.rolled_down), (vec!["Back_088_Legendary x1".to_owned()], 1, 0));
        let r = real_chest_roll(&c, Some("LEG"), "leg", 0, 1.0);
        assert_eq!((r.items.clone(), r.legendary, r.rolled_down), (vec!["Back_050_Epic x1".to_owned()], 0, 1));
    }

    /// The coin is summed and scaled into one stack (500 Knuts x 0.21 = 105); 0 pays none.
    #[test]
    fn coin_is_scaled() {
        let c = db();
        assert_eq!(real_chest_roll(&c, Some("COIN"), "coin", 1, 1.0).items, ["Knuts x500"]);
        assert_eq!(real_chest_roll(&c, Some("COIN"), "coin", 1, 0.21).items, ["Knuts x105"]);
        assert!(real_chest_roll(&c, Some("COIN"), "coin", 1, 0.0).items.is_empty());
    }

    /// The day's Legendary tally rides the account's existing daily row (no new store table).
    #[test]
    fn the_legendary_cap_is_per_account_per_day() {
        let mut d = crate::economy::EconomyDaily::pinned(9);
        assert_eq!(d.tally(7, LEGENDARY_TALLY), 0);
        d.add_tally(None, 7, LEGENDARY_TALLY, 1);
        assert_eq!((d.tally(7, LEGENDARY_TALLY), d.tally(8, LEGENDARY_TALLY)), (1, 0));
        d.pinned_day = Some(10);
        assert_eq!(d.tally(7, LEGENDARY_TALLY), 0, "the next day pays again");
    }
}
