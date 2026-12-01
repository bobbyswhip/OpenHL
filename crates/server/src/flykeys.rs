//! Flying Keys (HL quest `COM_19` "The Daedalian Keys"; rules and HL numbers in `shared::flykeys`),
//! one shared key per cabinet, owned by this server.
//!
//! - **Placement**: the 16 `BP_HW_FlyingKey_Cabinet` / `BP_FlyingKeySplineFollower` pairs come from
//!   the castle interiors' `objects.json` (streamed like every other region's objects, read through
//!   `crate::objcache`). The key's flight path is HL's `FlyingKeySlaveSplineActor_<L>` spline and its
//!   start points are the level's six `NP_FlyingKey_Position_<L><n>` named points, read once per
//!   key from the install's `SUB_*_TECH` level (a background thread; a `--cache` server without the
//!   install flies a straight line from the key to its cabinet instead).
//! - **State machine** ([`Machine`]): `Idle` → the first player inside HL's overlap cylinder claims
//!   the key → `Fleeing` along the spline (it waits while its claimer is more than
//!   `ActivationDistance` behind) → `Slap` at the cabinet → `Open` for everyone
//!   ([`OPEN_S`]) → `Cooling` → `Idle` again at the next start point [`RESPAWN_S`] after the
//!   catch. A claim lapses after [`CLAIM_TIMEOUT_S`] without progress, or when the claimer leaves
//!   (disconnect, a dungeon), and the key goes home.
//! - **Slap**: the claimer's client sends [`FlyingKeySlap`] with its own sweep clock; the server
//!   checks claimer, reach and HL's `MinTimeBetweenSplats`, trusts that clock only within
//!   [`SLAP_CLOCK_SLACK_S`] of its own, and decides the hit by `shared::flykeys::slap_hits`.
//! - **Reward**: a player's first catch at a cabinet rolls HL's `HOGW_HouseChest` category (one
//!   `HouseToken`) through the chest-claim path (`persist::ChestClaimed`: the store records
//!   `flying_key:<cabinet>`, `inventory::grant_chest_loot` puts it in the bag, and the claim comes
//!   back into `collectibles::Collected` at the next login), so it is once per player per cabinet
//!   for good. A repeat catch opens the cabinet with HL's XP variant and gives nothing (XP is
//!   combat-only here, docs/design/progression.md).
//! - **Deposit** (COM_19 steps 22-70, `BP_HouseChest`): the player carries the tokens to their own
//!   house's chest (the four `BP_HouseChest_C` objects of the common rooms; HL's `EvalHouseStatus`
//!   "Belongs To") and sends [`TokenDeposit`]. The server checks world, reach
//!   ([`fk::CHEST_REACH_M`]), house and the bag, takes every token that fits (16 in all), records one
//!   chest claim per token (`house_token:NN`, so the count survives logins with the rest of the
//!   claims), and at 16 opens the chest for that player and pays HL's `REW_HouseChest_<house>` once
//!   (`house_chest:reward`). Progress is per player; [`HouseChestSync`] tells the depositor and
//!   everyone near the chest (they hear it), and every player its own count at login.
//!
//! `OPENHL_FLYING_KEYS=0` (or `flyingkeys.enabled = false`): no keys.

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
};

use avian3d::prelude::*;
use bevy::prelude::*;
use lightyear::prelude::{MessageReceiver, MessageSender, NetworkTarget, Replicate, server::ClientOf};
use serde_json::Value;
use shared::{
    combat::PlayerId,
    appearance::{Appearance, House},
    flykeys::{self as fk, Difficulty, FlyingKey, FlyingKeySlap, HouseChestSync, KeyPhase, Opened, Route, TokenDeposit},
    inventory::InventorySync,
    net::{PlayerName, PlayerWorld, ReliableChannel, ServerNotice, WorldObjectId},
    quests::{NoticeKind, QuestNotice, Txt},
};

use crate::{CellRooms, ClientInfo, ServerPlayer, ServerSettings, collectibles::Collected};

/// This module's tunables as `flyingkeys.*` properties (docs/properties/flyingkeys.md).
pub mod tuning {
    shared::tunables! {
        prefix = "flyingkeys";
        /// Flying keys at all (the server side of `OPENHL_FLYING_KEYS=0`; read at startup).
        #[prop(reload = Restart)]
        pub static ENABLED: bool = true;
        /// HL's cabinet difficulty: 0 Story, 1 Easy, 2 Medium, 3 Hard (the slap window and sweep speed).
        #[prop(min = 0.0, max = 3.0)]
        pub static DIFFICULTY: u32 = 2;
        /// A claim lapses after this long without the key getting closer to its cabinet, or at the cabinet without a catch (s).
        /// rc171-play: 60 (was 30): a chase whose cabinet is up or down a stairway needs the time to find the stairs.
        #[prop(unit = "s", min = 5.0)]
        pub static CLAIM_TIMEOUT_S: f32 = 60.0;
        /// The caught cabinet stands open for everyone this long (s).
        #[prop(unit = "s", min = 1.0)]
        pub static OPEN_S: f32 = 60.0;
        /// A new key appears this long after a catch (s).
        #[prop(unit = "s", min = 1.0)]
        pub static RESPAWN_S: f32 = 120.0;
        /// The claimer slaps from at most this far from the keyhole (m).
        #[prop(unit = "m", min = 0.5)]
        pub static SLAP_REACH_M: f32 = 4.0;
        /// The client's sweep clock is trusted this close to the server's (s); beyond, the server's own is used.
        #[prop(unit = "s", min = 0.0)]
        pub static SLAP_CLOCK_SLACK_S: f32 = 0.6;
        /// Keys step at this rate (Hz).
        #[prop(unit = "Hz", min = 1.0, max = 60.0)]
        pub static STEP_HZ: f32 = 20.0;
        /// Regions within this of a player have their keys loaded (m).
        #[prop(unit = "m", min = 0.0)]
        pub static LOAD_RADIUS: f32 = 60.0;
    }
}
#[allow(unused_imports)]
pub use self::tuning::*;

/// `OPENHL_FLYING_KEYS=0` or `flyingkeys.enabled = false`.
pub fn enabled() -> bool {
    std::env::var("OPENHL_FLYING_KEYS").as_deref() != Ok("0") && ENABLED.get()
}

// ---------------------------------------------------------------------------
// The state machine (pure: no ECS, unit-tested)
// ---------------------------------------------------------------------------

/// What one step / slap changed (for notices and logs).
#[derive(Clone, Debug, PartialEq)]
pub enum Ev {
    Claimed(u64),
    /// The claim lapsed (player id, why).
    Released(u64, &'static str),
    AtCabinet(u64),
    Closed,
    Respawned,
}

/// A slap's verdict.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlapOutcome {
    NotClaimer,
    WrongPhase,
    TooFar,
    TooSoon,
    Miss,
    Hit,
}

/// One step's world: everything the machine reads.
pub struct Tick<'a> {
    pub dt: f32,
    /// (PlayerId, body position) of every player in this key's world.
    pub players: &'a [(u64, Vec3)],
    pub route: &'a Route,
    pub homes: &'a [Vec3],
    pub claim_timeout: f32,
    pub open_s: f32,
    pub respawn_s: f32,
}

/// One key's state.
#[derive(Clone, Debug, PartialEq)]
pub struct Machine {
    pub phase: KeyPhase,
    pub claimer: u64,
    /// Seconds in the phase (`Open` / `Cooling`: since the catch).
    pub t: f32,
    /// Metres flown along the route.
    pub along: f32,
    /// Seconds the fleeing key has hovered waiting.
    pub waited: f32,
    pub pos: Vec3,
    /// Which start point it idles at.
    pub home: usize,
    pub splats: u8,
    /// `t` of the last slap.
    pub last_slap: f32,
    pub opened: Opened,
    /// Where it left from when claimed.
    from: Vec3,
}

impl Machine {
    pub fn new(home: Vec3) -> Machine {
        Machine { phase: KeyPhase::Idle, claimer: 0, t: 0.0, along: 0.0, waited: 0.0, pos: home, home: 0, splats: 0, last_slap: f32::NEG_INFINITY, opened: Opened::No, from: home }
    }

    fn home_pos(&self, homes: &[Vec3], route: &Route) -> Vec3 {
        homes.get(self.home % homes.len().max(1)).copied().unwrap_or_else(|| route.start())
    }

    fn release(&mut self, k: &Tick, why: &'static str) -> Ev {
        let who = self.claimer;
        self.phase = KeyPhase::Idle;
        self.claimer = 0;
        self.t = 0.0;
        self.along = 0.0;
        self.waited = 0.0;
        self.splats = 0;
        self.pos = self.home_pos(k.homes, k.route);
        Ev::Released(who, why)
    }

    /// Advances `k.dt` seconds.
    pub fn step(&mut self, k: &Tick) -> Option<Ev> {
        self.t += k.dt;
        let claimer_pos = || k.players.iter().find(|(id, _)| *id == self.claimer).map(|(_, p)| *p);
        match self.phase {
            KeyPhase::Idle => {
                self.pos = self.home_pos(k.homes, k.route);
                let toucher = k
                    .players
                    .iter()
                    .filter(|(_, p)| (p.with_y(0.0) - self.pos.with_y(0.0)).length() <= fk::CLAIM_RADIUS_M && (p.y - self.pos.y).abs() <= fk::CLAIM_HALF_HEIGHT_M)
                    .min_by(|a, b| a.1.distance(self.pos).total_cmp(&b.1.distance(self.pos)));
                if let Some((id, _)) = toucher {
                    self.phase = KeyPhase::Fleeing;
                    self.claimer = *id;
                    self.t = 0.0;
                    self.along = 0.0;
                    self.waited = 0.0;
                    self.from = self.pos;
                    return Some(Ev::Claimed(*id));
                }
                None
            }
            KeyPhase::Fleeing => {
                let Some(cp) = claimer_pos() else { return Some(self.release(k, "its claimer left")) };
                if self.t < fk::BACK_TO_SPLINE_S {
                    self.pos = self.from.lerp(k.route.start(), (self.t / fk::BACK_TO_SPLINE_S).clamp(0.0, 1.0));
                    return None;
                }
                let end = k.route.end();
                let with_key = cp.distance(self.pos) <= fk::ACTIVATION_M || cp.distance(end) < self.pos.distance(end);
                if with_key {
                    let ramp = ((self.t - fk::BACK_TO_SPLINE_S) / fk::SPEED_RAMP_S).clamp(0.0, 1.0);
                    let share = fk::START_SPEED_ALONG + (fk::SPEED_ALONG - fk::START_SPEED_ALONG) * ramp;
                    self.along += share * k.route.length() * k.dt;
                    self.waited = 0.0;
                } else {
                    self.waited += k.dt;
                    if self.waited >= k.claim_timeout {
                        return Some(self.release(k, "left behind"));
                    }
                }
                self.pos = k.route.at(self.along);
                if self.along >= k.route.length() {
                    self.phase = KeyPhase::Slap;
                    self.t = 0.0;
                    self.splats = 0;
                    self.last_slap = f32::NEG_INFINITY;
                    return Some(Ev::AtCabinet(self.claimer));
                }
                None
            }
            KeyPhase::Slap => {
                if claimer_pos().is_none() {
                    return Some(self.release(k, "its claimer left"));
                }
                if self.t >= k.claim_timeout {
                    return Some(self.release(k, "not caught in time"));
                }
                None
            }
            KeyPhase::Open => {
                if self.t >= k.open_s {
                    self.phase = KeyPhase::Cooling;
                    return Some(Ev::Closed);
                }
                None
            }
            KeyPhase::Cooling => {
                if self.t >= k.respawn_s {
                    self.phase = KeyPhase::Idle;
                    self.claimer = 0;
                    self.opened = Opened::No;
                    self.t = 0.0;
                    self.home = (self.home + 1) % k.homes.len().max(1);
                    self.pos = self.home_pos(k.homes, k.route);
                    return Some(Ev::Respawned);
                }
                None
            }
        }
    }

    /// `player` (at `at`) slapped at its sweep clock `client_t`. `anchor` is the keyhole.
    pub fn slap(&mut self, player: u64, at: Vec3, client_t: f32, anchor: Vec3, d: Difficulty, reach: f32, slack: f32) -> SlapOutcome {
        if self.phase != KeyPhase::Slap {
            return SlapOutcome::WrongPhase;
        }
        if player != self.claimer {
            return SlapOutcome::NotClaimer;
        }
        if at.distance(anchor) > reach {
            return SlapOutcome::TooFar;
        }
        if self.t - self.last_slap < fk::MIN_SPLAT_GAP_S {
            return SlapOutcome::TooSoon;
        }
        self.last_slap = self.t;
        let t = if client_t.is_finite() && (client_t - self.t).abs() <= slack { client_t } else { self.t };
        if fk::slap_hits(t, d) {
            SlapOutcome::Hit
        } else {
            self.splats = self.splats.wrapping_add(1);
            SlapOutcome::Miss
        }
    }

    /// Caught: the cabinet opens (`opened` picks HL's clip).
    pub fn win(&mut self, opened: Opened, anchor: Vec3) {
        self.phase = KeyPhase::Open;
        self.t = 0.0;
        self.opened = opened;
        self.pos = anchor;
    }
}

/// rc171-play (a bot's chase: 27 slaps from the stairs above the cabinet, every one dropped as `TooFar` without a
/// word while the prompt kept saying "Slap the key"): a slap out of reach tells the claimer how far the lock is, at
/// most every [`FAR_NOTICE_GAP_S`] (`told` = the machine time of the last such notice). `OPENHL_FLYKEY_FAR_NOTICE=0`:
/// silent, as before.
pub fn far_notice(dist: f32, reach: f32, t: f32, told: f32) -> Option<String> {
    (shared::social::env_on("OPENHL_FLYKEY_FAR_NOTICE") && !(t >= told && t - told < FAR_NOTICE_GAP_S))
        .then(|| format!("Too far from the lock ({dist:.0} m): get within {reach:.0} m to slap the key."))
}

/// rc171-play: the least time between two [`far_notice`]s (s).
pub const FAR_NOTICE_GAP_S: f32 = 4.0;

/// The once-per-player-per-cabinet rule: the claim key for `cabinet`, and whether this catch pays.
pub fn first_catch(collected: &mut HashSet<String>, cabinet: &str) -> Option<String> {
    let id = format!("{}{cabinet}", fk::CLAIM_PREFIX);
    collected.insert(id.clone()).then_some(id)
}

// ---------------------------------------------------------------------------
// Placement: objects.json + the install's TECH level
// ---------------------------------------------------------------------------

/// A cabinet + key pair found in a region's objects.
#[derive(Clone, Debug)]
struct Pair {
    cabinet: String,
    key: String,
    /// The key's placed position (its spline's start) and the cabinet's (world m).
    key_pos: Vec3,
    cab_pos: Vec3,
    /// `/Game/.../SUB_X_TECH` and the spline actor / cabinet actor names in it.
    package: Option<String>,
    spline_actor: Option<String>,
    cabinet_actor: String,
}

fn v3(t: &[Value]) -> Option<Vec3> {
    let f = |i: usize| t.get(i).and_then(Value::as_f64).map(|x| x as f32);
    Some(Vec3::new(f(0)?, f(1)?, f(2)?))
}

/// The pairs in one region's `objects.json` (each key names its cabinet: `params.hl.Cabinet`).
fn pairs_in(v: &Value) -> Vec<Pair> {
    let objs: Vec<&Value> = v.get("objects").and_then(Value::as_array).into_iter().flatten().collect();
    let cls = |o: &Value| o.get("class").and_then(Value::as_str).unwrap_or("").to_owned();
    let mut cabinets: HashMap<String, Vec3> = HashMap::new();
    for o in objs.iter().filter(|o| cls(o) == "BP_HW_FlyingKey_Cabinet_C") {
        if let (Some(id), Some(p)) = (o.get("id").and_then(Value::as_str), o.get("t").and_then(Value::as_array).and_then(|t| v3(t))) {
            cabinets.insert(id.to_owned(), p);
        }
    }
    let mut out = vec![];
    for o in objs.iter().filter(|o| cls(o) == "BP_FlyingKeySplineFollower_C") {
        let (Some(id), Some(p)) = (o.get("id").and_then(Value::as_str), o.get("t").and_then(Value::as_array).and_then(|t| v3(t))) else { continue };
        // `/Game/Environment/Hogwarts/SUB_Library/SUB_Library_TECH:BP_HW_FlyingKey_Cabinet13_2` → the id.
        let Some(cab_path) = o.pointer("/params/hl/Cabinet").and_then(Value::as_str) else { continue };
        let cab_id = cab_path.rsplit('/').next().unwrap_or(cab_path).to_owned();
        let Some(&cab_pos) = cabinets.get(&cab_id) else { continue };
        let spline = o.pointer("/params/hl/SlaveToSplineActor").and_then(Value::as_str);
        let package = spline.or(Some(cab_path)).and_then(|s| s.split_once(':')).map(|(p, _)| p.to_owned());
        out.push(Pair {
            cabinet: cab_id.clone(),
            key: id.to_owned(),
            key_pos: p,
            cab_pos,
            package,
            spline_actor: spline.and_then(|s| s.split_once(':')).map(|(_, a)| a.to_owned()),
            cabinet_actor: cab_id.split_once(':').map_or(cab_id.clone(), |(_, a)| a.to_owned()),
        });
    }
    out
}

/// A house chest (`BP_HouseChest_C`): id, position (world m), house.
#[derive(Clone, Debug, PartialEq)]
pub struct Chest {
    pub id: String,
    pub pos: Vec3,
    pub house: House,
}

/// The house chests in one region's `objects.json`.
fn chests_in(v: &Value) -> Vec<Chest> {
    v.get("objects")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|o| o.get("class").and_then(Value::as_str) == Some(fk::CHEST_CLASS))
        .filter_map(|o| {
            let id = o.get("id").and_then(Value::as_str)?.to_owned();
            let pos = o.get("t").and_then(Value::as_array).and_then(|t| v3(t))?;
            Some(Chest { id, pos, house: fk::chest_house(o.pointer("/params/hl/House").and_then(Value::as_str)) })
        })
        .collect()
}

/// The route and start points read from the level.
#[derive(Clone, Debug)]
struct Placed {
    route: Route,
    homes: Vec<Vec3>,
    /// "spline" (HL's) or "straight" (fallback).
    source: &'static str,
}

/// UE cm → this world's metres (`origin`: the world's `origin_ue_cm`; UE (x, y, z) → (x, z, y)).
fn ue_to_world(p: [f32; 3], origin: [f32; 3]) -> Vec3 {
    Vec3::new(p[0] - origin[0], p[2] - origin[2], p[1] - origin[1]) * 0.01
}

/// A castle sublevel's placement (its streaming transform): a yaw about a centre plus a lift.
/// HL's `SUB_*_TECH` levels are placed rotated (the Library's by -63°), so the level's own
/// coordinates are fitted against the same named points' world rows in the game DB.
#[derive(Clone, Copy, Debug, PartialEq)]
struct LevelXf {
    yaw: f32,
    level_c: [f32; 2],
    world_c: [f32; 2],
    dz: f32,
}

impl LevelXf {
    /// The 2D rigid fit (Procrustes) of level → world points (UE cm), with its worst residual (cm).
    fn fit(pts: &[([f32; 3], [f32; 3])]) -> Option<(LevelXf, f32)> {
        if pts.len() < 2 {
            return None;
        }
        let n = pts.len() as f32;
        let c = |f: fn(&([f32; 3], [f32; 3])) -> f32| pts.iter().map(f).sum::<f32>() / n;
        let level_c = [c(|p| p.0[0]), c(|p| p.0[1])];
        let world_c = [c(|p| p.1[0]), c(|p| p.1[1])];
        let dz = c(|p| p.1[2] - p.0[2]);
        let (mut dot, mut cross) = (0.0f32, 0.0f32);
        for (l, w) in pts {
            let (a, b) = ([l[0] - level_c[0], l[1] - level_c[1]], [w[0] - world_c[0], w[1] - world_c[1]]);
            dot += a[0] * b[0] + a[1] * b[1];
            cross += a[0] * b[1] - a[1] * b[0];
        }
        let xf = LevelXf { yaw: cross.atan2(dot), level_c, world_c, dz };
        let worst = pts.iter().map(|(l, w)| {
            let m = xf.apply(*l);
            ((m[0] - w[0]).powi(2) + (m[1] - w[1]).powi(2) + (m[2] - w[2]).powi(2)).sqrt()
        });
        Some((xf, worst.fold(0.0, f32::max)))
    }

    fn apply(&self, l: [f32; 3]) -> [f32; 3] {
        let (s, c) = self.yaw.sin_cos();
        let (x, y) = (l[0] - self.level_c[0], l[1] - self.level_c[1]);
        [self.world_c[0] + x * c - y * s, self.world_c[1] + x * s + y * c, l[2] + self.dz]
    }
}

/// The named points' world rows (UE cm) for one level, by actor name (`NP_FlyingKey_Position_P1`).
fn db_points(db: &std::path::Path, level: &str) -> anyhow::Result<HashMap<String, [f32; 3]>> {
    let conn = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut st = conn.prepare("SELECT LocationID, XPos, YPos, ZPos FROM Locations WHERE LocationID LIKE 'NP_FlyingKey_Position_%' AND WorldID = ?1 COLLATE NOCASE")?;
    let rows = st.query_map([level], |r| Ok((r.get::<_, String>(0)?, [r.get::<_, f64>(1)? as f32, r.get::<_, f64>(2)? as f32, r.get::<_, f64>(3)? as f32])))?;
    let mut out = HashMap::new();
    for row in rows {
        let (id, p) = row?;
        // `NP_FlyingKey_Position_P1_SUB_Library_TECH` → `NP_FlyingKey_Position_P1`.
        let name = id.rsplit_once("_SUB_").map_or(id.as_str(), |(a, _)| a).to_owned();
        out.insert(name, p);
    }
    Ok(out)
}

/// HL's spline (sampled every 25 cm) and the six start points of `pair` from its TECH level,
/// placed in the world by the level's fitted transform ([`LevelXf`]).
fn read_placed(p: &hlassets::provider::Provider, db: &std::path::Path, origin: [f32; 3], pair: &Pair) -> anyhow::Result<Placed> {
    use anyhow::Context;
    use hlassets::zen::{ObjRef, Object};
    let pkg = pair.package.as_deref().context("no level package")?;
    let spline_actor = pair.spline_actor.as_deref().context("no spline actor")?;
    let level = pkg.rsplit('/').next().unwrap_or(pkg);
    let h = p.header_by_path(pkg)?;
    // An actor's root component transform (UE cm, yaw deg).
    let root = |i: usize| -> Option<([f32; 3], f32)> {
        let o = Object::load(p, h.clone(), i).ok()?;
        let ObjRef::Export { index, .. } = p.resolve_package_index(&h, o.props.object("RootComponent")?) else { return None };
        let c = Object::load(p, h.clone(), index as usize).ok()?;
        Some((c.props.vector("RelativeLocation").unwrap_or([0.0; 3]), c.props.rotator("RelativeRotation").map_or(0.0, |r| r[1])))
    };
    let actor = |name: &str| (0..h.exports.len()).find(|&i| h.exports[i].name == name && !h.exports[i].is_template());
    // The start points in the level, matched with their world rows: the level's placement.
    let world_rows = db_points(db, level)?;
    let mut matched: Vec<(String, [f32; 3], [f32; 3])> = (0..h.exports.len())
        .filter(|&i| h.exports[i].name.starts_with("NP_FlyingKey_Position_") && !h.exports[i].is_template() && p.class_name(&h, i) == "NamedPoint")
        .filter_map(|i| {
            let name = h.exports[i].name.clone();
            let w = *world_rows.get(&name)?;
            Some((name, root(i)?.0, w))
        })
        .collect();
    matched.sort_by(|a, b| a.0.cmp(&b.0));
    let pairs: Vec<([f32; 3], [f32; 3])> = matched.iter().map(|m| (m.1, m.2)).collect();
    let (xf, worst) = LevelXf::fit(&pairs).with_context(|| format!("{} start point(s) matched in the game DB for {level}", matched.len()))?;
    anyhow::ensure!(worst < 50.0, "{level}: the level's placement fits its start points only to {worst:.0} cm");
    // Cross-check: the cabinet lands where the objects layer has it.
    let cab_i = actor(&pair.cabinet_actor).with_context(|| format!("{} not in {pkg}", pair.cabinet_actor))?;
    let (cab_level, _) = root(cab_i).context("cabinet has no root")?;
    let cab_err = ue_to_world(xf.apply(cab_level), origin).distance(pair.cab_pos);
    anyhow::ensure!(cab_err < 1.0, "{level}: placed cabinet {cab_err:.2} m from the exported one");
    let sp_i = actor(spline_actor).with_context(|| format!("{spline_actor} not in {pkg}"))?;
    let (sp_loc, sp_yaw) = root(sp_i).context("spline actor has no root")?;
    let comp = (0..h.exports.len())
        .find(|&j| p.class_name(&h, j) == "SplineComponent" && matches!(p.resolve(&h, h.exports[j].outer), ObjRef::Export { index, .. } if index as usize == sp_i))
        .context("no SplineComponent on the spline actor")?;
    let splines = hlassets::export::bpdata::read_splines(p, &h);
    let name = h.exports[comp].name.trim_end_matches("_GEN_VARIABLE");
    let s = splines.get(name).context("spline not readable")?;
    let len = s.length();
    anyhow::ensure!(len > 100.0 && s.points.len() >= 2, "spline too short ({len} cm, {} points)", s.points.len());
    let (sn, cs) = sp_yaw.to_radians().sin_cos();
    let n = (len / 25.0).ceil().max(2.0) as usize;
    let pts: Vec<Vec3> = (0..=n)
        .map(|i| {
            let l = s.at_distance(len * i as f32 / n as f32);
            let w = [sp_loc[0] + l[0] * cs - l[1] * sn, sp_loc[1] + l[0] * sn + l[1] * cs, sp_loc[2] + l[2]];
            ue_to_world(xf.apply(w), origin)
        })
        .collect();
    let route = Route::new(pts);
    info!(
        "flykeys: {level}: placed at yaw {:.1} deg (start points fit to {worst:.1} cm, cabinet to {:.2} m); spline {:.1} m, ends {:.2} m from the cabinet",
        xf.yaw.to_degrees(),
        cab_err,
        route.length(),
        route.end().distance(pair.cab_pos)
    );
    Ok(Placed { route, homes: matched.iter().map(|m| ue_to_world(m.2, origin)).collect(), source: "spline" })
}

/// No install (a `--cache` server) or an unreadable level: straight from the key to above its cabinet.
fn straight(pair: &Pair) -> Placed {
    let end = pair.cab_pos + Vec3::Y * 1.5;
    let pts = (0..=20).map(|i| pair.key_pos.lerp(end, i as f32 / 20.0)).collect();
    Placed { route: Route::new(pts), homes: vec![pair.key_pos], source: "straight" }
}

// ---------------------------------------------------------------------------
// ECS
// ---------------------------------------------------------------------------

struct KeyRt {
    pair: Pair,
    cell: Option<usize>,
    placed: Option<Placed>,
    machine: Machine,
    entity: Option<Entity>,
    /// The replicated `t` was last refreshed at this machine time.
    synced_t: f32,
    /// rc171-play: when (machine time) the claimer was last told a slap was too far from the lock.
    far_told: f32,
}

/// Every key loaded so far (by cabinet id), plus the level reads in flight.
#[derive(Resource, Default)]
pub struct FlyingKeys {
    keys: HashMap<String, KeyRt>,
    /// The house chests found so far (by object id).
    chests: HashMap<String, Chest>,
    scanned: HashSet<usize>,
    provider: Option<Arc<hlassets::provider::Provider>>,
    done: Arc<Mutex<Vec<(String, Placed)>>>,
    next_step: f32,
}

impl FlyingKeys {
    pub fn new(provider: Option<Arc<hlassets::provider::Provider>>) -> FlyingKeys {
        FlyingKeys { provider, ..default() }
    }

    /// Quests hook (docs/design/rp-loop.md): where `house`'s chest is, once found (the "deposit a
    /// token" waypoint).
    pub fn house_chest(&self, house: House) -> Option<Vec3> {
        self.chests.values().find(|c| c.house == house).map(|c| c.pos)
    }

    /// rc121: every house chest found so far (the house project's reach check).
    pub fn house_chests(&self) -> impl Iterator<Item = &Chest> {
        self.chests.values()
    }

    /// rc170 (the quest guide): the cabinet of the key `player` is chasing (claimed and flying to it, or at its keyhole).
    pub fn chased_by(&self, player: u64) -> Option<Vec3> {
        if player == 0 {
            return None;
        }
        self.keys.values().find(|k| k.machine.claimer == player && matches!(k.machine.phase, KeyPhase::Fleeing | KeyPhase::Slap)).and_then(|k| k.placed.as_ref()).map(|p| p.route.end())
    }

    /// rc149 (the quest guide's "Catch a Daedalian Key" waypoint): every placed key, by cabinet, where it waits to be claimed.
    /// rc171-play: and how far its cabinet's keyhole is above or below that point (m; the stairs a chase takes).
    pub fn waiting(&self) -> impl Iterator<Item = (&str, Vec3, f32)> {
        self.keys.iter().filter_map(|(c, k)| {
            k.placed.as_ref().map(|p| {
                let at = k.machine.home_pos(&p.homes, &p.route);
                (c.as_str(), at, (p.route.end().y - at.y).abs())
            })
        })
    }
}

fn load_keys(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    settings: Res<ServerSettings>,
    mut keys: ResMut<FlyingKeys>,
    players: Query<&Position, With<PlayerId>>,
    objects: Option<Res<crate::collectibles::WorldObjects>>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 1.0;
    let Some(w) = &settings.world else { return };
    let eyes: Vec<Vec3> = players.iter().map(|p| p.0).collect();
    let mut found = vec![];
    for (i, r) in w.regions.iter().enumerate() {
        if keys.scanned.contains(&i) {
            continue;
        }
        let (Some(b), Some(dir)) = (r.bounds, &r.detail) else { continue };
        if !eyes.iter().any(|e| shared::worldcol::aabb_dist(*e, b) < LOAD_RADIUS.get()) || !dir.join("level.json").is_file() || !crate::objcache::ready(dir) {
            continue;
        }
        keys.scanned.insert(i);
        let Some(v) = crate::objcache::get(dir) else { continue };
        for c in chests_in(&v) {
            if !keys.chests.contains_key(&c.id) {
                info!("flykeys: house chest {} ({:?}) in {} at {:.1}", c.id, c.house, r.key, c.pos);
                keys.chests.insert(c.id.clone(), c);
            }
        }
        for pair in pairs_in(&v) {
            // A level can be listed by two regions (`hw_northhall` and `hwi_northhall_int`): first wins.
            if keys.keys.contains_key(&pair.cabinet) || found.iter().any(|p: &Pair| p.cabinet == pair.cabinet) {
                continue;
            }
            info!("flykeys: {} (key {}) in {}", pair.cabinet, pair.key, r.key);
            found.push(pair);
        }
    }
    if found.is_empty() {
        return;
    }
    for pair in &found {
        let cell = w.cell_at(pair.cab_pos);
        keys.keys.insert(pair.cabinet.clone(), KeyRt { pair: pair.clone(), cell, placed: None, machine: Machine::new(pair.key_pos), entity: None, synced_t: 0.0, far_told: f32::NEG_INFINITY });
    }
    // The level reads (a few ms to tens of ms each) stay off the tick.
    let (provider, done) = (keys.provider.clone(), keys.done.clone());
    let (db, origin) = (objects.as_ref().and_then(|o| o.db_path.clone()), w.origin_ue_cm);
    std::thread::spawn(move || {
        for pair in found {
            let t0 = std::time::Instant::now();
            let placed = match provider.as_deref().zip(db.as_deref()).map(|(p, db)| read_placed(p, db, origin, &pair)) {
                Some(Ok(pl)) => {
                    info!("flykeys: {}: HL spline {:.1} m, {} start point(s), read in {:.0} ms", pair.cabinet, pl.route.length(), pl.homes.len(), t0.elapsed().as_secs_f32() * 1000.0);
                    pl
                }
                Some(Err(e)) => {
                    warn!("flykeys: {}: {e:#}; flying straight to the cabinet", pair.cabinet);
                    straight(&pair)
                }
                None => straight(&pair),
            };
            done.lock().unwrap_or_else(|e| e.into_inner()).push((pair.cabinet.clone(), placed));
        }
    });
}

fn difficulty() -> Difficulty {
    Difficulty::from_u8(DIFFICULTY.get().min(3) as u8)
}

fn net_state(rt: &KeyRt) -> Option<FlyingKey> {
    let pl = rt.placed.as_ref()?;
    let m = &rt.machine;
    Some(FlyingKey {
        cabinet: rt.pair.cabinet.clone(),
        key: rt.pair.key.clone(),
        phase: m.phase,
        pos: m.pos,
        claimer: m.claimer,
        t: m.t,
        splats: m.splats,
        opened: m.opened,
        difficulty: difficulty(),
        anchor: pl.route.end(),
        axis: fk::sweep_axis(pl.route.end_dir()),
    })
}

/// Placed keys get their replicated entity.
fn spawn_keys(mut commands: Commands, rooms: Res<CellRooms>, mut keys: ResMut<FlyingKeys>) {
    let done: Vec<(String, Placed)> = std::mem::take(&mut *keys.done.lock().unwrap_or_else(|e| e.into_inner()));
    for (cab, placed) in done {
        let Some(rt) = keys.keys.get_mut(&cab) else { continue };
        let home = placed.homes.first().copied().unwrap_or_else(|| placed.route.start());
        info!("flykeys: {cab} ready ({} route, {:.1} m, idling at ({:.1}, {:.1}, {:.1}))", placed.source, placed.route.length(), home.x, home.y, home.z);
        rt.machine = Machine::new(home);
        rt.placed = Some(placed);
        let Some(state) = net_state(rt) else { continue };
        let e = commands.spawn((Name::new(format!("flying key {cab}")), WorldObjectId(cab.clone()), state, rooms.player_rooms(rt.cell), Replicate::to_clients(NetworkTarget::All))).id();
        rt.entity = Some(e);
    }
}

/// rc171-play: a `ServerNotice` only reaches the client's log, so the chase's lines ("A flying key! Follow it to its
/// cabinet.", "Slap the key into the lock...", "got away", "Caught!") were never on screen. They now also go out as the
/// HUD's progress line (the market stall's way). `OPENHL_FLYKEY_BANNER=0`: the log only, as before.
pub fn banner_on() -> bool {
    shared::social::env_on("OPENHL_FLYKEY_BANNER")
}

/// The HUD line for a key / house chest notice.
pub fn banner(text: &str) -> QuestNotice {
    QuestNotice { kind: NoticeKind::Progress, header: Txt::en("Daedalian Keys"), text: Txt::en(text), have: 0, need: 0, quest: None }
}

/// One notice to one link: the log line as before, and (on) the HUD line.
fn say(sn: &mut MessageSender<ServerNotice>, qn: &mut MessageSender<QuestNotice>, text: String) {
    if banner_on() {
        qn.send::<ReliableChannel>(banner(&text));
    }
    sn.send::<ReliableChannel>(ServerNotice { text, kicked: false });
}

/// Sends a notice to one player.
fn tell(notices: &mut Query<(&mut MessageSender<ServerNotice>, &mut MessageSender<QuestNotice>), With<ClientOf>>, players: &Query<(Entity, &PlayerId, &Position, Option<&PlayerWorld>, &ServerPlayer)>, pid: u64, text: &str) {
    if let Some((.., sp)) = players.iter().find(|(_, id, ..)| id.0 == pid)
        && let Ok((mut sn, mut qn)) = notices.get_mut(sp.link)
    {
        say(&mut sn, &mut qn, text.to_owned());
    }
}

/// The machines' fixed-rate step; the replicated state changes only when something visible did.
fn step_keys(
    time: Res<Time<Real>>,
    mut keys: ResMut<FlyingKeys>,
    players: Query<(Entity, &PlayerId, &Position, Option<&PlayerWorld>, &ServerPlayer)>,
    mut states: Query<&mut FlyingKey>,
    mut notices: Query<(&mut MessageSender<ServerNotice>, &mut MessageSender<QuestNotice>), With<ClientOf>>,
) {
    let now = time.elapsed_secs();
    let hz = STEP_HZ.get().max(1.0);
    if now < keys.next_step {
        return;
    }
    let dt = (now - (keys.next_step - 1.0 / hz)).clamp(1.0 / hz, 0.25);
    keys.next_step = now + 1.0 / hz;
    // A player inside a dungeon is in another world (its frame overlaps the castle's).
    let bodies: Vec<(u64, Vec3)> = players.iter().filter(|(.., w, _)| w.is_none_or(crate::dungeons::in_overland)).map(|(_, id, p, ..)| (id.0, p.0)).collect();
    let (timeout, open_s, respawn_s) = (CLAIM_TIMEOUT_S.get(), OPEN_S.get(), RESPAWN_S.get().max(OPEN_S.get()));
    let mut said = vec![];
    for (cab, rt) in keys.keys.iter_mut() {
        let (Some(pl), Some(e)) = (rt.placed.as_ref(), rt.entity) else { continue };
        let before = (rt.machine.phase, rt.machine.claimer);
        let tick = Tick { dt, players: &bodies, route: &pl.route, homes: &pl.homes, claim_timeout: timeout, open_s, respawn_s };
        let ev = rt.machine.step(&tick);
        if let Some(ev) = &ev {
            info!("flykeys: {cab}: {ev:?} → {:?}", rt.machine.phase);
            said.push(ev.clone());
        }
        let Ok(mut st) = states.get_mut(e) else { continue };
        let m = &rt.machine;
        let changed_phase = before != (m.phase, m.claimer);
        let moved = m.phase == KeyPhase::Fleeing && st.pos.distance(m.pos) > 0.01;
        // The phase clock resyncs once a second (clients run it locally in between).
        let resync = m.t - rt.synced_t >= 1.0 && matches!(m.phase, KeyPhase::Slap);
        if changed_phase || moved || resync || st.pos != m.pos && m.phase != KeyPhase::Fleeing {
            if let Some(s) = net_state(rt) {
                *st = s;
            }
            rt.synced_t = rt.machine.t;
        }
    }
    for ev in said {
        match ev {
            Ev::Claimed(p) => tell(&mut notices, &players, p, "A flying key! Follow it to its cabinet."),
            Ev::Released(p, why) if p != 0 => tell(&mut notices, &players, p, &format!("The flying key got away ({why}).")),
            Ev::AtCabinet(p) => tell(&mut notices, &players, p, "Slap the key into the lock when it lines up."),
            _ => {}
        }
    }
}

/// [`FlyingKeySlap`] from the claimer: validated by the machine; a catch opens the cabinet and pays
/// a first catch here a House Token.
fn receive_slaps(
    mut links: Query<(&mut MessageReceiver<FlyingKeySlap>, &ClientInfo, &mut MessageSender<ServerNotice>, &mut MessageSender<QuestNotice>), With<ClientOf>>,
    mut players: Query<(&PlayerId, &Position, &PlayerName, &mut Collected)>,
    mut keys: ResMut<FlyingKeys>,
    mut states: Query<&mut FlyingKey>,
    mut chests: MessageWriter<crate::persist::ChestClaimed>,
    collectibles: Option<Res<crate::collectibles::WorldObjects>>,
    mut conn: Local<Option<rusqlite::Connection>>,
) {
    let d = difficulty();
    for (mut rx, info, mut notice, mut quest) in &mut links {
        // At most a few per frame (HL's own minimum gap between slaps is 0.2 s).
        for slap in rx.receive().take(4) {
            let Some(pe) = info.player else { continue };
            let Ok((pid, pos, name, mut collected)) = players.get_mut(pe) else { continue };
            let Some(rt) = keys.keys.get_mut(&slap.cabinet) else { continue };
            let Some(anchor) = rt.placed.as_ref().map(|p| p.route.end()) else { continue };
            let out = rt.machine.slap(pid.0, pos.0, slap.t, anchor, d, SLAP_REACH_M.get(), SLAP_CLOCK_SLACK_S.get());
            info!("flykeys: {} slapped {} at t {:.2} (server {:.2}): {out:?}", name.0, slap.cabinet, slap.t, rt.machine.t);
            if out == SlapOutcome::TooFar
                && let Some(text) = far_notice(pos.0.distance(anchor), SLAP_REACH_M.get(), rt.machine.t, rt.far_told)
            {
                rt.far_told = rt.machine.t;
                say(&mut notice, &mut quest, text);
            }
            if out == SlapOutcome::Hit {
                let opened = match first_catch(&mut collected.0, &slap.cabinet) {
                    Some(claim) => {
                        if conn.is_none()
                            && let Some(p) = collectibles.as_ref().and_then(|c| c.db_path.clone())
                        {
                            *conn = rusqlite::Connection::open_with_flags(p, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok();
                        }
                        let mut items = conn.as_ref().map(|c| crate::inventory::roll_loot(c, Some(fk::TOKEN_LOOT_CATEGORY), &claim)).unwrap_or_default();
                        if items.is_empty() {
                            items.push(format!("{} x{}", fk::TOKEN_ITEM, fk::TOKENS_TO_AWARD));
                        }
                        let n = collected.0.iter().filter(|c| c.starts_with(fk::CLAIM_PREFIX)).count();
                        info!("flykeys: {} caught the key of {} (first time, {n}/16): {items:?}", name.0, slap.cabinet);
                        chests.write(crate::persist::ChestClaimed { player: pe, id: claim, items, tier: crate::gear::FIXED_TIER.get() as u8 });
                        say(&mut notice, &mut quest, format!("Caught! The cabinet gives you a House Token ({n} of 16 Daedalian Keys)."));
                        Opened::Loot
                    }
                    None => {
                        say(&mut notice, &mut quest, "Caught! You have already emptied this cabinet.".into());
                        Opened::Xp
                    }
                };
                rt.machine.win(opened, anchor);
            }
            if matches!(out, SlapOutcome::Hit | SlapOutcome::Miss)
                && let Some(e) = rt.entity
                && let Ok(mut st) = states.get_mut(e)
                && let Some(s) = net_state(rt)
            {
                *st = s;
                rt.synced_t = rt.machine.t;
            }
        }
    }
}

/// A player's deposit count and whether their chest is open (from their claims).
pub fn chest_progress(collected: &HashSet<String>) -> (u8, bool) {
    let n = (1..=fk::TOKENS_FOR_CHEST).take_while(|k| collected.contains(&fk::deposit_claim(*k))).count() as u8;
    (n, collected.contains(fk::CHEST_REWARD_CLAIM))
}

/// Why a deposit is refused (`None`: it goes ahead).
pub fn deposit_refusal(chest: Option<&Chest>, at: Vec3, overland: bool, house: House, held: u32, deposited: u8) -> Option<&'static str> {
    let Some(c) = chest else { return Some("unknown chest") };
    if !overland {
        return Some("not in the castle");
    }
    if at.distance(c.pos) > fk::CHEST_REACH_M {
        return Some("too far");
    }
    if house != c.house {
        return Some("This is not your house's chest.");
    }
    if deposited >= fk::TOKENS_FOR_CHEST {
        return Some("Your house chest is already full.");
    }
    if held == 0 {
        return Some("You have no House Tokens. Catch the flying keys to earn them.");
    }
    None
}

/// [`TokenDeposit`]: validated, the tokens move from the bag into the chest; at 16 the chest opens
/// and pays its house's reward.
fn receive_deposits(
    mut links: Query<(Entity, &mut MessageReceiver<TokenDeposit>, &ClientInfo, &mut MessageSender<ServerNotice>, &mut MessageSender<QuestNotice>), With<ClientOf>>,
    mut inv_tx: Query<&mut MessageSender<InventorySync>, With<ClientOf>>,
    mut sync_tx: Query<&mut MessageSender<HouseChestSync>, With<ClientOf>>,
    mut players: Query<(&PlayerId, &Position, &PlayerName, &mut Collected, Option<&Appearance>, Option<&PlayerWorld>, Option<&mut crate::inventory::Inventory>)>,
    others: Query<(&Position, &ServerPlayer)>,
    keys: Res<FlyingKeys>,
    mut chests: MessageWriter<crate::persist::ChestClaimed>,
    collectibles: Option<Res<crate::collectibles::WorldObjects>>,
    mut conn: Local<Option<rusqlite::Connection>>,
) {
    let mut events: Vec<(Vec3, Entity, HouseChestSync)> = vec![];
    for (link, mut rx, info, mut notice, mut quest) in &mut links {
        for req in rx.receive().take(2) {
            let Some(pe) = info.player else { continue };
            let Ok((pid, pos, name, mut collected, look, world, inv)) = players.get_mut(pe) else { continue };
            let Some(mut inv) = inv else { continue };
            let chest = keys.chests.get(&req.chest);
            let (deposited, opened) = chest_progress(&collected.0);
            let house = look.map_or(House::Gryffindor, |a| a.house);
            let held = inv.qty(fk::TOKEN_ITEM);
            if let Some(why) = deposit_refusal(chest, pos.0, world.is_none_or(crate::dungeons::in_overland), house, held, deposited) {
                info!("flykeys: {} deposit at {} refused: {why}", name.0, req.chest);
                if why.ends_with('.') {
                    say(&mut notice, &mut quest, why.into());
                }
                continue;
            }
            let Some(chest) = chest else { continue };
            let (take, _, _) = fk::deposit(held, deposited);
            let taken = inv.take(fk::TOKEN_ITEM, take as u32) as u8;
            if taken == 0 {
                continue;
            }
            for k in deposited + 1..=deposited + taken {
                let id = fk::deposit_claim(k);
                collected.0.insert(id.clone());
                chests.write(crate::persist::ChestClaimed { player: pe, id, items: vec![], tier: 0 });
            }
            if let Ok(mut tx) = inv_tx.get_mut(link) {
                tx.send::<ReliableChannel>(inv.sync());
            }
            let total = deposited + taken;
            let mut reward = vec![];
            let now_open = total >= fk::TOKENS_FOR_CHEST && !opened && collected.0.insert(fk::CHEST_REWARD_CLAIM.to_owned());
            if now_open {
                if conn.is_none()
                    && let Some(p) = collectibles.as_ref().and_then(|c| c.db_path.clone())
                {
                    *conn = rusqlite::Connection::open_with_flags(p, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok();
                }
                reward = conn.as_ref().map(|c| crate::inventory::roll_loot(c, Some(fk::reward_category(chest.house)), fk::CHEST_REWARD_CLAIM)).unwrap_or_default();
                chests.write(crate::persist::ChestClaimed { player: pe, id: fk::CHEST_REWARD_CLAIM.into(), items: reward.clone(), tier: crate::gear::FIXED_TIER.get() as u8 });
            }
            info!("flykeys: {} deposited {taken} House Token(s) at {} ({total}/16){}", name.0, req.chest, if now_open { format!(", the chest opens: {reward:?}") } else { String::new() });
            let text = if now_open {
                format!("Your house chest opens!{}", if reward.is_empty() { String::new() } else { format!(" You receive {}.", reward.join(", ")) })
            } else {
                format!("You deposit {taken} House Token{} ({total} of {}).", if taken == 1 { "" } else { "s" }, fk::TOKENS_FOR_CHEST)
            };
            say(&mut notice, &mut quest, text);
            events.push((chest.pos, link, HouseChestSync { chest: chest.id.clone(), player: pid.0, deposited: total, added: taken, opened: now_open || opened, reward }));
        }
    }
    // The depositor, and everyone near the chest (they hear the token drop).
    for (at, link, ev) in events {
        let mut sent = vec![link];
        if let Ok(mut tx) = sync_tx.get_mut(link) {
            tx.send::<ReliableChannel>(ev.clone());
        }
        for (p, sp) in &others {
            if p.0.distance(at) <= 30.0
                && !sent.contains(&sp.link)
                && let Ok(mut tx) = sync_tx.get_mut(sp.link)
            {
                sent.push(sp.link);
                tx.send::<ReliableChannel>(ev.clone());
            }
        }
    }
}

/// Each player's own chest progress, once they are placed (the client poses its chests from it).
fn sync_chest_progress(mut done: Local<HashSet<Entity>>, players: Query<(Entity, &PlayerId, &Collected, &ServerPlayer)>, mut sync_tx: Query<&mut MessageSender<HouseChestSync>, With<ClientOf>>) {
    for (e, pid, collected, sp) in &players {
        if !sp.placed || done.contains(&e) {
            continue;
        }
        done.insert(e);
        let (deposited, opened) = chest_progress(&collected.0);
        if let Ok(mut tx) = sync_tx.get_mut(sp.link) {
            tx.send::<ReliableChannel>(HouseChestSync { chest: String::new(), player: pid.0, deposited, added: 0, opened, reward: vec![] });
        }
    }
    if done.len() > 4096 {
        let live: HashSet<Entity> = players.iter().map(|p| p.0).collect();
        done.retain(|e| live.contains(e));
    }
}

pub struct FlyingKeysPlugin {
    pub provider: Option<Arc<hlassets::provider::Provider>>,
}

impl Plugin for FlyingKeysPlugin {
    fn build(&self, app: &mut App) {
        if !enabled() {
            info!("flykeys: off (OPENHL_FLYING_KEYS=0 / flyingkeys.enabled = false)");
            return;
        }
        app.insert_resource(FlyingKeys::new(self.provider.clone())).add_systems(Update, (load_keys, spawn_keys, step_keys, receive_slaps, receive_deposits, sync_chest_progress).chain());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route() -> Route {
        Route::new((0..=10).map(|i| Vec3::new(i as f32 * 3.0, 2.0, 0.0)).collect())
    }

    fn tick<'a>(dt: f32, players: &'a [(u64, Vec3)], route: &'a Route, homes: &'a [Vec3]) -> Tick<'a> {
        Tick { dt, players, route, homes, claim_timeout: 30.0, open_s: 60.0, respawn_s: 120.0 }
    }

    /// Runs `secs` in 50 ms steps, returning every event.
    fn run(m: &mut Machine, secs: f32, players: &[(u64, Vec3)], route: &Route, homes: &[Vec3]) -> Vec<Ev> {
        let mut out = vec![];
        for _ in 0..(secs / 0.05).round() as usize {
            out.extend(m.step(&tick(0.05, players, route, homes)));
        }
        out
    }

    /// Idle → claimed by the first toucher → flies the route while its claimer keeps up → slap
    /// phase → caught → open → cooling → a new key at the next start point.
    #[test]
    fn full_cycle() {
        let r = route();
        let homes = [Vec3::new(0.0, 2.0, 1.0), Vec3::new(1.0, 2.0, 1.0)];
        let mut m = Machine::new(homes[0]);
        assert!(run(&mut m, 1.0, &[(7, Vec3::new(20.0, 1.0, 0.0))], &r, &homes).is_empty(), "nobody near: stays idle");
        assert_eq!(m.phase, KeyPhase::Idle);
        // Two players arrive; the closer one claims it.
        let ev = run(&mut m, 0.05, &[(7, homes[0] + Vec3::X * 2.0), (8, homes[0] + Vec3::X * 0.5)], &r, &homes);
        assert_eq!(ev, vec![Ev::Claimed(8)]);
        assert_eq!((m.phase, m.claimer), (KeyPhase::Fleeing, 8));
        // The claimer runs alongside: the key reaches the cabinet (30 m at ≤ 0.09 × 30 m/s ≈ 12+ s).
        let mut evs = vec![];
        for _ in 0..600 {
            let at = m.pos + Vec3::new(-2.0, -1.0, 0.0);
            evs.extend(m.step(&tick(0.05, &[(8, at)], &r, &homes)));
            if m.phase == KeyPhase::Slap {
                break;
            }
        }
        assert_eq!(evs, vec![Ev::AtCabinet(8)]);
        assert!(m.pos.distance(r.end()) < 0.01);
        // Another player can't slap; the claimer's slap at the keyhole lands at the sweep centre.
        let d = Difficulty::Medium;
        assert_eq!(m.slap(7, r.end(), 0.0, r.end(), d, 4.0, 0.6), SlapOutcome::NotClaimer);
        m.t = 0.0;
        assert_eq!(m.slap(8, r.end() + Vec3::X * 9.0, 0.0, r.end(), d, 4.0, 0.6), SlapOutcome::TooFar);
        m.t = 1.0;
        let edge = std::f32::consts::FRAC_PI_2 / d.speed();
        assert_eq!(m.slap(8, r.end(), edge, r.end(), d, 4.0, 0.6), SlapOutcome::Miss);
        assert_eq!(m.splats, 1);
        assert_eq!(m.slap(8, r.end(), 1.05, r.end(), d, 4.0, 0.6), SlapOutcome::TooSoon, "HL's MinTimeBetweenSplats");
        m.t = 2.0 * std::f32::consts::PI / d.speed(); // a full sweep later: back at the centre
        assert_eq!(m.slap(8, r.end(), m.t, r.end(), d, 4.0, 0.6), SlapOutcome::Hit);
        m.win(Opened::Loot, r.end());
        assert_eq!(m.phase, KeyPhase::Open);
        assert_eq!(run(&mut m, 60.5, &[], &r, &homes), vec![Ev::Closed]);
        assert_eq!(m.phase, KeyPhase::Cooling);
        assert_eq!(run(&mut m, 60.0, &[], &r, &homes), vec![Ev::Respawned], "120 s after the catch");
        assert_eq!((m.phase, m.claimer, m.home), (KeyPhase::Idle, 0, 1));
        assert!(m.pos.distance(homes[1]) < 1e-5, "respawns at the next start point");
    }

    /// The claim lapses when the claimer falls behind for the timeout, leaves, or never catches it.
    #[test]
    fn claim_timeouts() {
        let r = route();
        let homes = [r.start()];
        let claim = |m: &mut Machine| {
            run(m, 0.05, &[(3, homes[0])], &r, &homes);
            assert_eq!(m.claimer, 3);
        };
        // Left behind: the key hovers, then goes home after 30 s.
        let mut m = Machine::new(homes[0]);
        claim(&mut m);
        let far = [(3, Vec3::new(-50.0, 2.0, 0.0))];
        let ev = run(&mut m, 29.0, &far, &r, &homes);
        assert!(ev.is_empty() && m.phase == KeyPhase::Fleeing, "still waiting at 29 s");
        let ev = run(&mut m, 2.5, &far, &r, &homes);
        assert_eq!(ev, vec![Ev::Released(3, "left behind")]);
        assert_eq!((m.phase, m.claimer), (KeyPhase::Idle, 0));
        assert!(m.pos.distance(homes[0]) < 1e-5);
        // The claimer disconnects.
        let mut m = Machine::new(homes[0]);
        claim(&mut m);
        assert_eq!(run(&mut m, 0.05, &[], &r, &homes), vec![Ev::Released(3, "its claimer left")]);
        // Ahead of the key (nearer the cabinet) also drives it on.
        let mut m = Machine::new(homes[0]);
        claim(&mut m);
        let ev = run(&mut m, 50.0, &[(3, r.end())], &r, &homes);
        assert_eq!(ev[0], Ev::AtCabinet(3));
        // At the cabinet but never caught: released after the timeout.
        assert_eq!(m.phase, KeyPhase::Idle, "slap phase timed out within the 50 s: {ev:?}");
        assert!(ev.contains(&Ev::Released(3, "not caught in time")));
    }

    /// A first catch at a cabinet pays once per player; another player still gets theirs.
    /// rc171-play: a slap out of reach says how far the lock is, not more often than every few seconds.
    #[test]
    fn a_slap_out_of_reach_says_so() {
        if !shared::social::env_on("OPENHL_FLYKEY_FAR_NOTICE") {
            return;
        }
        let first = far_notice(9.1, 4.0, 2.0, f32::NEG_INFINITY).expect("the first one is told");
        assert!(first.contains("9 m") && first.contains("4 m"), "{first}");
        assert_eq!(far_notice(9.1, 4.0, 3.0, 2.0), None, "not again a second later");
        assert!(far_notice(9.1, 4.0, 2.0 + FAR_NOTICE_GAP_S, 2.0).is_some(), "again after the gap");
        assert!(far_notice(9.1, 4.0, 0.5, 20.0).is_some(), "a new round (clock restarted) is told at once");
    }

    /// rc171-play: the chase's lines go out as the HUD's progress line (a `ServerNotice` only reaches the log).
    #[test]
    fn chase_lines_reach_the_hud() {
        let b = banner("A flying key! Follow it to its cabinet.");
        assert_eq!(b.kind, shared::quests::NoticeKind::Progress);
        assert_eq!(b.text, shared::quests::Txt::en("A flying key! Follow it to its cabinet."));
        assert!(b.quest.is_none() && b.need == 0);
    }

    #[test]
    fn reward_once_per_player_per_cabinet() {
        let mut a = HashSet::new();
        let mut b = HashSet::new();
        assert_eq!(first_catch(&mut a, "SUB_Library_TECH:Cab").as_deref(), Some("flying_key:SUB_Library_TECH:Cab"));
        assert_eq!(first_catch(&mut a, "SUB_Library_TECH:Cab"), None, "second catch: nothing");
        assert!(first_catch(&mut a, "SUB_GreatHall_Tech:Cab").is_some(), "another cabinet pays");
        assert!(first_catch(&mut b, "SUB_Library_TECH:Cab").is_some(), "another player pays");
        // A claim restored from the store (chest claims come back into `Collected`) counts too.
        let mut c: HashSet<String> = ["flying_key:SUB_Library_TECH:Cab".to_owned()].into();
        assert_eq!(first_catch(&mut c, "SUB_Library_TECH:Cab"), None);
    }

    /// The server's slap clock wins when the client's is implausible.
    #[test]
    fn slap_clock_slack() {
        let r = route();
        let mut m = Machine::new(r.start());
        m.phase = KeyPhase::Slap;
        m.claimer = 1;
        let d = Difficulty::Hard;
        let edge = std::f32::consts::FRAC_PI_2 / d.speed();
        m.t = edge; // the server sees the key at the sweep's edge
        assert_eq!(m.slap(1, r.end(), 0.0, r.end(), d, 4.0, 0.1), SlapOutcome::Miss, "a client clock 0.39 s off is not trusted");
        let t = 2.0 * std::f32::consts::PI / d.speed();
        m.t = t + 0.3;
        assert_eq!(m.slap(1, r.end(), t, r.end(), d, 4.0, 0.6), SlapOutcome::Hit, "within the slack the client's clock decides");
    }

    #[test]
    fn objects_json_pairs() {
        let v: Value = serde_json::json!({"objects": [
            {"class": "BP_HW_FlyingKey_Cabinet_C", "id": "SUB_Library_TECH:BP_HW_FlyingKey_Cabinet13_2", "t": [-49.4, -27.0, -268.6]},
            {"class": "BP_FlyingKeySplineFollower_C", "id": "SUB_Library_TECH:BP_FlyingKeySplineFollower4_2", "t": [-48.1, -25.2, -232.7],
             "params": {"hl": {"Cabinet": "/Game/Environment/Hogwarts/SUB_Library/SUB_Library_TECH:BP_HW_FlyingKey_Cabinet13_2",
                               "SlaveToSplineActor": "/Game/Environment/Hogwarts/SUB_Library/SUB_Library_TECH:FlyingKeySlaveSplineActor_P"}}},
            {"class": "BP_FlyingKeySplineFollower_C", "id": "Other:Orphan", "t": [0, 0, 0], "params": {"hl": {"Cabinet": "/Game/X:Missing"}}}
        ]});
        let p = pairs_in(&v);
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].cabinet, "SUB_Library_TECH:BP_HW_FlyingKey_Cabinet13_2");
        assert_eq!(p[0].package.as_deref(), Some("/Game/Environment/Hogwarts/SUB_Library/SUB_Library_TECH"));
        assert_eq!(p[0].spline_actor.as_deref(), Some("FlyingKeySlaveSplineActor_P"));
        assert_eq!(p[0].cabinet_actor, "BP_HW_FlyingKey_Cabinet13_2");
        // UE cm → world m: (x, y, z) → (x, z, y) about the origin.
        assert!(ue_to_world([100.0, 200.0, 300.0], [0.0, 0.0, 100.0]).distance(Vec3::new(1.0, 2.0, 2.0)) < 1e-5);
    }

    /// The Library's real placement: its level is turned -63° (level start points from the
    /// install, world rows from the game DB, both read with `flyingkey_probe`).
    #[test]
    fn level_placement_fit() {
        let level = [[-1860.375, -9706.156, -1780.0], [-1676.125, -9527.344, -1769.0], [-1597.4375, -9945.656, -1738.0], [-1518.4375, -9667.125, -1769.0], [-1651.375, -9690.375, -1844.0], [-1368.0, -9704.5625, -1705.0]];
        let world = [[349555.94, -466367.75, -85580.0], [349798.88, -466450.75, -85569.0], [349461.88, -466710.69, -85538.0], [349745.94, -466654.69, -85569.0], [349664.88, -466546.81, -85644.0], [349780.88, -466805.75, -85505.0]];
        let pts: Vec<_> = level.into_iter().zip(world).collect();
        let (xf, worst) = LevelXf::fit(&pts).expect("fit");
        assert!(worst < 5.0, "fits to {worst} cm");
        assert!((xf.yaw.to_degrees() + 63.0).abs() < 0.5, "yaw {}", xf.yaw.to_degrees());
        // The cabinet (level (1438.4, -11458.1, -1900)) lands at the DB's DEV_MiscLocations cabinet row.
        let cab = xf.apply([1438.375, -11458.125, -1900.0]);
        assert!((cab[0] - 349492.0).abs() < 60.0 && (cab[1] + 470102.0).abs() < 60.0 && (cab[2] + 85700.0).abs() < 300.0, "{cab:?}");
    }

    #[test]
    fn house_chests_from_objects() {
        let v: Value = serde_json::json!({"objects": [
            {"class": "BP_HouseChest_C", "id": "SUB_GryffindorCommonRoom_TECH:BP_HouseChest3_2", "t": [12.6, 22.0, -85.9], "params": {"hl": {"BeaconID": "COM_19_GryffindorHouseChest"}}},
            {"class": "BP_HouseChest_C", "id": "SUB_HufflepuffBasement_Tech:BP_HouseChest4_2", "t": [88.0, -7.0, -52.3], "params": {"hl": {"House": "HOUSE_HUFFLEPUFF"}}},
            {"class": "BP_Other_C", "id": "x", "t": [0, 0, 0]}
        ]});
        let c = chests_in(&v);
        assert_eq!(c.len(), 2);
        assert_eq!((c[0].house, c[1].house), (House::Gryffindor, House::Hufflepuff));
        assert!(c[1].pos.distance(Vec3::new(88.0, -7.0, -52.3)) < 1e-4);
    }

    /// The deposit rules: own house only, in reach, in the castle, with tokens, until 16; the count comes
    /// back from the claims.
    #[test]
    fn deposit_rules_and_progress() {
        let chest = Chest { id: "c".into(), pos: Vec3::ZERO, house: House::Ravenclaw };
        let near = Vec3::new(1.0, 0.0, 1.0);
        assert_eq!(deposit_refusal(Some(&chest), near, true, House::Ravenclaw, 2, 0), None);
        assert_eq!(deposit_refusal(None, near, true, House::Ravenclaw, 2, 0), Some("unknown chest"));
        assert_eq!(deposit_refusal(Some(&chest), Vec3::X * 5.0, true, House::Ravenclaw, 2, 0), Some("too far"));
        assert!(deposit_refusal(Some(&chest), near, true, House::Slytherin, 2, 0).is_some_and(|w| w.contains("not your house")));
        assert_eq!(deposit_refusal(Some(&chest), near, false, House::Ravenclaw, 2, 0), Some("not in the castle"));
        assert!(deposit_refusal(Some(&chest), near, true, House::Ravenclaw, 0, 0).is_some_and(|w| w.contains("no House Tokens")));
        assert!(deposit_refusal(Some(&chest), near, true, House::Ravenclaw, 1, 16).is_some_and(|w| w.contains("full")));
        let mut got: HashSet<String> = HashSet::new();
        assert_eq!(chest_progress(&got), (0, false));
        for k in 1..=3 {
            got.insert(fk::deposit_claim(k));
        }
        got.insert("flying_key:SUB_Library_TECH:Cab".into());
        assert_eq!(chest_progress(&got), (3, false));
        for k in 4..=16 {
            got.insert(fk::deposit_claim(k));
        }
        got.insert(fk::CHEST_REWARD_CLAIM.into());
        assert_eq!(chest_progress(&got), (16, true));
    }

    #[test]
    fn systems_initialise() {
        let mut world = World::new();
        let mut schedule = Schedule::default();
        schedule.add_systems((load_keys, spawn_keys, step_keys, receive_slaps, receive_deposits, sync_chest_progress).chain());
        schedule.initialize(&mut world).expect("flying key systems initialise");
    }
}
