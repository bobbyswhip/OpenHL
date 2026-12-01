//! Floo fast travel (docs/design/floo-map.md): the authoritative half of backlog item 3.
//! `FastTravelLocations` + the pure conversion math are `client/src/floo/data.rs`, compiled
//! byte-identical into this binary (the same `#[path]` trick `shared::worldcol` uses for the
//! client's collider baking), so the client's map screen and this server always agree on where
//! every Floo point is.
//!
//! - **Discovery**: server-owned per player (a point becomes travel-able once someone's feet
//!   come within [`DISCOVER_M`] of it, checked at spawn and every second after), persisted only
//!   on the client (a local file) until M8's account persistence.
//! - **Travel**: a validated [`FlooRequest`] inserts [`FlooHold`] (pins the player at the origin,
//!   like [`crate::pin_held`]) and bumps [`FlooFx::departing`] immediately, so every client
//!   (the traveller and any spectator) can play the departure flame right away. Once the
//!   destination's collision is in (or [`HOLD_TIMEOUT_S`] passes) — and at least
//!   [`MIN_HOLD_S`] has elapsed, so the flame always gets to play even to an already-loaded
//!   destination — the player snaps to the target facing `ZRot`, [`FlooFx::arriving`] bumps, and
//!   a plain [`crate::TpHold`] takes over for the final ground snap ([`crate::release_held`]).
//! - **Economy** (2026-10-02, docs/design/floo-map.md "Economy"): [`receive_requests`] also
//!   requires standing within [`INTERACT_M`] of a discovered point and spends 1+ Floo Powder
//!   ([`floo_cost`], distance/destination-scaled) in the same pass that starts the hold — nothing
//!   taken if any check fails. [`default_discovered`] seeds a brand-new character's starting
//!   knowledge; [`start_npc_travel`] is an unwired hook for the population/schedule system.
//!
//! **Future call site (transitions agent, 2026-10-02):** a shared `/tp`/Floo/dungeons/respawn/
//! curfew travel pipeline (fade cover, destination prefetch, hold-until-ready, gradual source
//! unload) is being built elsewhere and will own this. [`FlooHold`]/[`pin_floo_held`]/
//! [`advance_floo`] *are* Floo's own "hold until ready" today — once that pipeline exists, this
//! trio is the piece to delegate to it (replace the local hold with a call into the shared one,
//! same `target`/`target_yaw`); everything above the hold (discovery, the departure/cost/curfew
//! gates in [`receive_requests`], [`FlooFx`]) stays as-is per the owner's rule ("keep your Floo
//! rules... as they are"). Not changed in this pass — left as a clearly-marked call site, not
//! touched ahead of that agent's own API landing.

use std::path::Path;

use avian3d::prelude::*;
use bevy::prelude::*;
use lightyear::prelude::{MessageReceiver, MessageSender, server::ClientOf};
use shared::{
    appearance::{Appearance, House},
    inventory::FLOO_POWDER_ID,
    movement::FLOAT_HEIGHT,
    net::{FlooDiscovered, FlooFx, FlooRequest, PlayerName, PlayerWorld, ReliableChannel, ServerNotice},
    worldcol::WorldCollision,
};

use crate::inventory::Inventory;

#[path = "../../client/src/floo/data.rs"]
mod data;
pub use data::{FlooPoint, INTERACT_M, ROOM_POINT, advisory_year, floo_cost};

/// This module's tunables as `floo.*` properties (docs/properties/floo.md; docs/design/plugins.md §12).
pub mod tuning {
    shared::tunables! {
        prefix = "floo";
        /// Feet distance that discovers a point.
        #[prop(unit = "m", min = 0.0)]
        pub static DISCOVER_M: f32 = 6.0;
        /// A Floo point counts as "near our world" within this of a region's bounds (excludes
        /// Azkaban/Sanctuary/dungeon rows, which share the table but aren't streamable yet).
        #[prop(unit = "m", min = 0.0)]
        pub static REGION_NEAR_M: f32 = 150.0;
        /// The departure flame always gets at least this long before the destination hold can release,
        /// even when it's already loaded.
        #[prop(unit = "s", min = 0.0)]
        pub static MIN_HOLD_S: f32 = 1.2;
        /// Give up waiting for the destination's collision after this long (matches
        /// [`crate::release_held`]'s own cap) and arrive anyway.
        #[prop(unit = "s", min = 0.0)]
        pub static HOLD_TIMEOUT_S: f32 = 20.0;
        /// Once per [`PINCH_COOLDOWN_S`], departing from your own house's common room (not anyone
        /// else's) hands you one free Floo Powder — checked and applied in [`receive_requests`] right
        /// before the cost check, so it can cover the very trip being requested.
        #[prop(unit = "s", min = 0.0)]
        pub static PINCH_COOLDOWN_S: f32 = 300.0;
        /// HL: no fast travel in combat — here, within this long of last being hit (s).
        #[prop(unit = "s", min = 0.0)]
        pub static FLOO_COMBAT_LOCK_S: f32 = 10.0;
    }
}
#[allow(unused_imports)]
pub use self::tuning::*;

/// All usable Floo points this server's world has (loaded once at startup).
#[derive(Resource, Default)]
pub struct FlooPoints(pub Vec<FlooPoint>);

/// `OPENHL_ROR_FLOO=0`: HL's Room of Requirement Floo row stays filtered out, as before the guidance
/// pass (the Room only by its castle door).
pub fn room_floo_enabled() -> bool {
    shared::social::env_on("OPENHL_ROR_FLOO") && crate::dungeons::is_room_of_requirement(crate::dungeons::ROOM_OF_REQUIREMENT)
}

/// Guidance pass (fun-review backlog 4): HL's own Room of Requirement Floo row ([`ROOM_POINT`]):
/// the map's point at the Room's castle door, and the arrival (feet, yaw) in the Room's own frame.
/// A destination only: never in [`FlooPoints`] (so never a flame to depart from, nor a guide
/// waypoint). `None` when off or not in this world's data.
#[derive(Resource, Default)]
pub struct RoomFloo(pub Option<(FlooPoint, Vec3, f32)>);

/// [`RoomFloo`] from the game DB's `FastTravelLocations` and the Room's door marker.
pub fn load_room(db: &Path, door: Option<Vec3>) -> RoomFloo {
    if !room_floo_enabled() {
        return RoomFloo(None);
    }
    let rows = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok().and_then(|c| hlassets::gamedb::fast_travel_rows(&c).ok()).unwrap_or_default();
    RoomFloo(data::room_point(&rows, door))
}

/// During curfew: `Some(free)` when a trip to `to` from `from` may go (your own common room's hearth
/// answers for home and, guidance pass, for the Room of Requirement, which counts as safe; Overland
/// trips stay open and paid), `None` when the castle's fireplaces are dark for it.
pub fn curfew_trip(to: &str, from: &str, house: House) -> Option<bool> {
    let home = common_room_of(house);
    if to == home || (to == ROOM_POINT && from == home && room_floo_enabled()) {
        return Some(true);
    }
    (!to.starts_with("FT_HW_")).then_some(false)
}

/// On a player entity: which points (`FastTravelLocations.Name`) they've discovered.
#[derive(Component, Default)]
pub struct Discovered(pub std::collections::HashSet<String>);

/// On a player entity, while travelling: pinned at `origin` until `target`'s collision is in.
#[derive(Component)]
pub struct FlooHold {
    pub origin: Vec3,
    pub target: Vec3,
    /// This engine's yaw (see `data::ue_yaw_to_bevy`).
    pub target_yaw: f32,
    pub since: f32,
    /// G37: Floo Powder paid for this trip — refunded if it fails ([`advance_floo`]).
    pub cost: u32,
}

/// Owner's ask: "a small free allowance, e.g. a starting stack and a pinch from your own
/// common-room fireplace, so new players aren't stranded." The starting stack is
/// `server::inventory::on_player_spawned` (same place `STARTING_MONEY` lives); this component
/// tracks the other half — a free top-up when departing from your *own* house's common room.
/// Session-only (resets on reconnect, not persisted): a convenience top-up doesn't need a DB
/// migration, and a relog-to-reset pinch is a fine trade for one less table.
#[derive(Component)]
pub struct FlooPinch {
    last: f32,
}

impl Default for FlooPinch {
    /// Eligible immediately (a negative `last` always clears the cooldown), not after
    /// [`PINCH_COOLDOWN_S`] of server uptime.
    fn default() -> Self {
        FlooPinch { last: f32::MIN }
    }
}


/// `FT_HW_<House>CommonRoom` (the same ids [`DEFAULT_DISCOVERED`] would use if the owner's fixed
/// three hadn't superseded the house-based proposal — still the right id for the pinch, which is
/// about *your own house*, not the three fixed hubs). `pub`: also the id the school/curfew system
/// should resolve to for its "one free trip home when caught" compromise (docs/design/floo-map.md
/// "Curfew reconciliation") — call [`start_npc_travel`] with it, same as the NPC hook.
pub fn common_room_of(house: House) -> &'static str {
    match house {
        House::Gryffindor => "FT_HW_GryffindorCommonRoom",
        House::Hufflepuff => "FT_HW_HufflepuffCommonRoom",
        House::Ravenclaw => "FT_HW_RavenclawCommonRoom",
        House::Slytherin => "FT_HW_SlytherinCommonRoom",
    }
}

/// A brand-new character's starting Floo knowledge (owner's ask: "a few key castle Floo Flames
/// are unlocked from the start, as HL does"). **Finding**: `FastTravelLocations` has no real
/// pre-unlock flag — `Available` reads `0`/empty on all 176 rows (one unrelated mission marker
/// aside; checked live), so HL's own save-default isn't recoverable from this table.
///
/// **Owner's override decision** (2026-10-02, supersedes this file's own house-common-room
/// proposal): exactly three Floo Flames, the same three for every player regardless of house —
/// the Great Hall, the Library, and the Transfiguration Courtyard. The nearest real
/// `FastTravelLocations` row to each (all three are real, named, `ShowOnMap` points, not
/// approximated): [`DEFAULT_DISCOVERED`]. Added to every joining character's saved set
/// ([`starting_discovered`], `main.rs`'s join handler).
pub const DEFAULT_DISCOVERED: [&str; 3] = [
    "FT_HW_GreatHall",                 // the Great Hall
    "FT_HW_Library",                   // the Library
    "FT_HW_TransfigurationCourtyard",  // the Transfiguration Courtyard
];

/// See [`DEFAULT_DISCOVERED`]'s doc.
pub fn default_discovered() -> std::collections::HashSet<String> {
    DEFAULT_DISCOVERED.into_iter().map(str::to_owned).collect()
}

/// A joining character's known flames: its saved set plus [`DEFAULT_DISCOVERED`]. The three are
/// everyone's starting knowledge, so they are added on every join, not only to a character with
/// no record: a persisted brand-new character *has* a record (the store writes its row at join,
/// before any discovery exists), and characters made while that went unnoticed never got them
/// (owner's playtest, 2026-10-12: a saved set of 7 flames without the Library or the
/// Transfiguration Courtyard).
pub fn starting_discovered(saved: Option<&[String]>) -> std::collections::HashSet<String> {
    let mut set = default_discovered();
    set.extend(saved.unwrap_or_default().iter().cloned());
    set
}

/// Population/schedule hook (owner's ask, 2026-10-02): "NPC students use Floo travel too" —
/// lets any server system (e.g. `school`'s population/scheduler, not built here) send a
/// non-player entity through the same two-phase hold a player's [`FlooRequest`] starts, with the
/// same client-visible anims/VFX/SFX (`client::floo::travel::watch_fx` keys off [`FlooFx`] alone,
/// not `ServerPlayer`). No validation, no discovery check, no Floo Powder: NPCs are server-driven,
/// not asking permission.
///
/// **Also the curfew compromise's mechanism** (docs/design/floo-map.md "Curfew reconciliation"):
/// a player caught out of bounds gets one free trip home from whatever Flame they're at. Since
/// this hook already skips both the discovery and Floo Powder checks, it works unchanged for a
/// *player* entity too, not just NPCs — the school/curfew system calls it with the caught
/// player's own entity/`Position` and [`common_room_of`] as the destination.
///
/// The caller must already hold the entity's `Position` (for `origin`) and `&mut FlooFx` in its
/// own query (this bumps `departing` the same way [`receive_requests`] does, so a spectating
/// client sees the flame right away) — [`pin_floo_held`] and [`advance_floo`] then carry the hold
/// the rest of the way on their own, reading only `Position`/`Rotation`/`Transform`/`FlooFx`
/// (`PlayerName` is optional, used only for the log line), so a plain
/// `(FlooFx::default(), Position(..), Rotation(..), Transform::from_translation(..))` bundle at
/// spawn is enough to make an NPC Floo-capable. Returns `false` for an unknown point name or an
/// entity already mid-hold (does nothing, doesn't double-bump `departing`).
// Not called from this crate yet: exposed for the population/schedule system (living-castle's
// NPCs) to pick up — same posture as `dungeons::Collision::Ready`'s own "future consumer" allow.
#[allow(dead_code)]
pub fn start_npc_travel(commands: &mut Commands, points: &FlooPoints, now: f32, entity: Entity, origin: Vec3, fx: &mut FlooFx, already_travelling: bool, point_name: &str) -> bool {
    if already_travelling {
        return false;
    }
    let Some(point) = points.0.iter().find(|p| p.name == point_name) else { return false };
    fx.departing += 1;
    commands.entity(entity).insert(FlooHold { origin, target: point.pos, target_yaw: point.yaw, since: now, cost: 0 });
    true
}

/// Opens `db` read-only (the same way `population.rs` does: no `Install`, no pak extraction —
/// the client must have run at least once) and loads the points near `world`'s regions.
pub fn load_points(db: &Path, origin_ue_cm: [f32; 3], region_bounds: &[(Vec3, Vec3)]) -> anyhow::Result<Vec<FlooPoint>> {
    let conn = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| anyhow::anyhow!("{}: {e}", db.display()))?;
    let rows = hlassets::gamedb::fast_travel_rows(&conn)?;
    Ok(data::points_from_rows(rows, origin_ue_cm, region_bounds, REGION_NEAR_M.get()))
}

/// Departure rule (docs/design/floo-map.md "Economy"): the nearest *discovered* point within
/// [`INTERACT_M`] of `origin`, if any — a trip can only start there (not necessarily at the
/// destination). A pure function (no ECS) so it's unit-testable without a `World`; `receive_requests`
/// is its only real caller.
fn nearest_discovered_within<'a>(points: &'a [FlooPoint], discovered: &Discovered, origin: Vec3) -> Option<&'a FlooPoint> {
    discovered.0.iter().filter_map(|n| points.iter().find(|p| &p.name == n)).filter(|p| p.pos.distance(origin) <= INTERACT_M).min_by(|a, b| a.pos.distance(origin).total_cmp(&b.pos.distance(origin)))
}

/// Discovers any points within [`DISCOVER_M`] of `feet` that `discovered` doesn't have yet,
/// returning their names (to notify the client).
fn discover_near(points: &FlooPoints, discovered: &mut Discovered, feet: Vec3) -> Vec<String> {
    let mut found = vec![];
    for p in &points.0 {
        if !discovered.0.contains(&p.name) && p.pos.distance(feet) <= DISCOVER_M.get() {
            discovered.0.insert(p.name.clone());
            found.push(p.name.clone());
        }
    }
    found
}

/// rc122: entering your own common room (HL's location volume, the same test the starter tour's "Find
/// your house's common room" uses) discovers its flame, so the free curfew trip home works without
/// first standing within [`DISCOVER_M`] of the hearth (rc121: refused, "not yet discovered").
fn discover_home(points: &FlooPoints, discovered: &mut Discovered, school: &crate::school::SchoolData, house: House, centre: Vec3) -> Option<String> {
    let name = common_room_of(house);
    if discovered.0.contains(name) || !points.0.iter().any(|p| p.name == name) {
        return None;
    }
    let inside = school.common_rooms[house as usize].and_then(|i| school.places.get(i)).is_some_and(|p| p.contains(centre, 0.5));
    inside.then(|| {
        discovered.0.insert(name.to_owned());
        name.to_owned()
    })
}

static CMDS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Console lines for this module (`/floo`, forwarded by main's console).
pub fn push_command(line: String) {
    CMDS.lock().unwrap_or_else(|e| e.into_inner()).push(line);
}

/// The points a `/floo discover` names: one by its `FastTravelLocations.Name`, or `all`.
fn named_points<'a>(points: &'a [FlooPoint], what: &str) -> Vec<&'a FlooPoint> {
    points.iter().filter(|p| what.eq_ignore_ascii_case("all") || p.name == what).collect()
}

/// rc185-load (load-time tests, operators): `/floo discover <player> <point|all>`: the point (or
/// every point) becomes discovered for that player, as if they had stood at it; their client is
/// told as for a real discovery, and the set persists with the character as usual.
pub fn console(points: Res<FlooPoints>, mut players: Query<(&PlayerName, &mut Discovered, &crate::ServerPlayer)>, mut links: Query<&mut MessageSender<FlooDiscovered>, With<ClientOf>>) {
    let lines = std::mem::take(&mut *CMDS.lock().unwrap_or_else(|e| e.into_inner()));
    for line in lines {
        let w: Vec<&str> = line.split_whitespace().collect();
        let (Some(&"discover"), Some(who), Some(what)) = (w.get(1), w.get(2), w.get(3)) else {
            println!("usage: /floo discover <name> <point|all>");
            continue;
        };
        let Some((_, mut disc, sp)) = players.iter_mut().find(|(n, ..)| n.0.eq_ignore_ascii_case(who)) else {
            println!("floo: no player named {who}");
            continue;
        };
        let mut n = 0;
        for p in named_points(&points.0, what) {
            if disc.0.insert(p.name.clone()) {
                n += 1;
                if let Ok(mut tx) = links.get_mut(sp.link) {
                    tx.send::<ReliableChannel>(FlooDiscovered(p.name.clone()));
                }
            }
        }
        println!("floo: {n} point(s) newly discovered for {who} ({what})");
        info!("floo: console: {n} point(s) newly discovered for {who} ({what})");
    }
}

/// Every second: proximity-discovers Floo points for every player, telling each client about
/// its own new ones. Skips anyone currently in a dungeon (docs/design/dungeons.md): their
/// `Position` is that world's own local frame, not the Overland's.
pub fn discover(
    time: Res<Time>,
    mut next: Local<f32>,
    points: Res<FlooPoints>,
    school: Option<Res<crate::school::SchoolData>>,
    mut players: Query<(&Position, &mut Discovered, &crate::ServerPlayer, &PlayerWorld, Option<&Appearance>)>,
    mut links: Query<&mut MessageSender<FlooDiscovered>, With<ClientOf>>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 1.0;
    for (pos, mut disc, sp, world, look) in &mut players {
        if !crate::dungeons::in_overland(world) {
            continue;
        }
        let feet = pos.0 - Vec3::Y * FLOAT_HEIGHT;
        let mut found = discover_near(&points, &mut disc, feet);
        if let (Some(school), Some(look)) = (school.as_deref(), look) {
            found.extend(discover_home(&points, &mut disc, school, look.house, pos.0));
        }
        for name in found {
            if let Ok(mut tx) = links.get_mut(sp.link) {
                tx.send::<ReliableChannel>(FlooDiscovered(name.clone()));
            }
            info!("floo: discovered \"{name}\"");
        }
    }
}

/// Guidance pass: HL's Room of Requirement Floo is discovered at the Room's castle door (as any
/// flame, within [`DISCOVER_M`]) or by being inside the Room, once a second.
pub fn discover_room(
    time: Res<Time>,
    mut next: Local<f32>,
    room: Option<Res<RoomFloo>>,
    mut players: Query<(&Position, &mut Discovered, &crate::ServerPlayer, &PlayerWorld)>,
    mut links: Query<&mut MessageSender<FlooDiscovered>, With<ClientOf>>,
) {
    let Some((point, ..)) = room.as_deref().and_then(|r| r.0.as_ref()).filter(|_| shared::ror::enabled()) else { return };
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 1.0;
    for (pos, mut disc, sp, world) in &mut players {
        if disc.0.contains(&point.name) {
            continue;
        }
        let inside = matches!(world, PlayerWorld::Dungeon(k) if crate::dungeons::is_room_of_requirement(k));
        let at_door = crate::dungeons::in_overland(world) && (pos.0 - Vec3::Y * FLOAT_HEIGHT).distance(point.pos) <= DISCOVER_M.get();
        if inside || at_door {
            disc.0.insert(point.name.clone());
            if let Ok(mut tx) = links.get_mut(sp.link) {
                tx.send::<ReliableChannel>(FlooDiscovered(point.name.clone()));
            }
            info!("floo: discovered \"{}\"", point.name);
        }
    }
}

/// `FlooRequest` → validated start of a trip (see the module doc for the two-phase hold).
///
/// Owner's ask (2026-10-02): Floo Powder is a real economy sink, not infinite fast travel. Three
/// new gates before the existing "known / discovered / not already travelling" ones even run:
/// **departure range** (must stand within [`INTERACT_M`] of *some* discovered point — the map
/// stays viewable from anywhere, only "Travel" is gated), and **cost** (1+ Floo Powder,
/// distance/world-scaled by [`floo_cost`], refused outright if not carried enough — nothing is
/// taken if any check fails, the powder is debited in the same pass that starts the hold, no
/// separate transaction to race). A Year advisory (never a hard block) rides along on
/// [`ServerNotice`] when the trip's cost reads as dangerous for the traveller's Year
/// ([`advisory_year`]), read from `school::Student` when present (bots / non-school test
/// characters have none — skipped, not denied).
pub fn receive_requests(
    time: Res<Time>,
    points: Res<FlooPoints>,
    mut links: Query<(&mut MessageReceiver<FlooRequest>, &crate::ClientInfo, &mut MessageSender<ServerNotice>), With<ClientOf>>,
    mut players: Query<(
        &Position,
        &mut Discovered,
        &mut FlooFx,
        &mut Inventory,
        &Appearance,
        Option<&mut FlooPinch>,
        Option<&FlooHold>,
        Option<&crate::TpHold>,
        &PlayerWorld,
        Option<&crate::school::Student>,
        Option<&mut crate::persist::Persisted>,
        Option<&shared::combat::CombatState>,
        Option<&shared::combat::PlayerId>,
    )>,
    mut commands: Commands,
    curfew: Option<Res<crate::school::curfew::Curfew>>,
    timeline: Option<Res<lightyear::prelude::LocalTimeline>>,
    mut plugins: Option<ResMut<crate::plugins::PluginHost>>,
    // Guidance pass: the Room of Requirement's own row, and the separate world it opens.
    (room, mut instances, factory, mut dfx): (Option<Res<RoomFloo>>, Option<ResMut<crate::dungeons::DungeonInstances>>, Option<Res<crate::dungeons::DungeonFactory>>, Query<(&mut shared::net::DungeonFx, Has<crate::dungeons::DungeonHold>)>),
) {
    let now = time.elapsed_secs();
    let tick = timeline.map_or(0, |t| t.tick().0);
    for (mut rx, info, mut notice) in &mut links {
        let Some(FlooRequest(name)) = rx.receive().last() else { continue };
        let Some(player) = info.player else { continue };
        let deny = |notice: &mut MessageSender<ServerNotice>, why: &str| {
            notice.send::<ReliableChannel>(ServerNotice { text: format!("{}{why}", shared::net::REFUSED_FLOO), kicked: false });
        };
        // RC63: a closed Room (`ror.enabled` false) has no Floo.
        let room_trip = room.as_deref().and_then(|r| r.0.as_ref()).filter(|r| r.0.name == name && shared::ror::enabled());
        let Some(point) = points.0.iter().find(|p| p.name == name).or(room_trip.map(|r| &r.0)) else {
            let closed = room.as_deref().and_then(|r| r.0.as_ref()).is_some_and(|r| r.0.name == name);
            deny(&mut notice, if closed { "the Room of Requirement is closed on this server" } else { "unknown point" });
            continue;
        };
        if room_trip.is_some() && (factory.is_none() || instances.is_none()) {
            deny(&mut notice, "the Room of Requirement is closed on this server");
            continue;
        }
        if room_trip.is_some() && dfx.get(player).is_ok_and(|d| d.1) {
            deny(&mut notice, shared::net::ALREADY_TRAVELLING);
            continue;
        }
        let Ok((pos, mut disc, mut fx, mut inv, look, pinch, hold, tp, world, student, persisted, combat, pid)) = players.get_mut(player) else { continue };
        if !crate::dungeons::in_overland(world) {
            deny(&mut notice, "not in the Overland");
            continue;
        }
        if hold.is_some() || tp.is_some() {
            deny(&mut notice, shared::net::ALREADY_TRAVELLING);
            continue;
        }
        if !disc.0.contains(&point.name) {
            deny(&mut notice, "not yet discovered");
            continue;
        }
        let origin = pos.0 - Vec3::Y * FLOAT_HEIGHT;
        // Departure rule: the map can be browsed from anywhere, but a trip only starts standing at
        // a Floo Flame you already know (not necessarily the destination one).
        let Some(departure) = nearest_discovered_within(&points.0, &disc, origin) else {
            deny(&mut notice, "Stand at a Floo Flame to travel");
            continue;
        };
        // Free pinch (owner's ask, "Economy"/"Sources"): departing from your own house's common
        // room, once per `PINCH_COOLDOWN_S`, covers one powder of this trip. G37: a discount spent
        // only when the trip actually starts (it used to land in the bag first, so a refused
        // request still paid out a free powder and burned the cooldown).
        let pinch_ok = departure.name == common_room_of(look.house) && pinch.as_ref().is_some_and(|p| now - p.last >= PINCH_COOLDOWN_S.get());
        // HL: no fast travel in combat. G37: nor while knocked out or recently hurt.
        if let Some(st) = combat {
            if st.knocked_out(tick) || tick.saturating_sub(st.last_hit) < shared::combat::ticks(FLOO_COMBAT_LOCK_S.get()) {
                deny(&mut notice, "not during combat");
                continue;
            }
        }
        // SCHOOL-LIFE HOOK (docs/design/progression.md §1A.2, "you are never trapped"): during
        // curfew the castle's fireplaces are dark except your own common room's, and the trip home
        // to it is free (no powder) from any Floo Flame you stand at — not while a watcher is
        // catching you. Overland destinations stay open (and paid): curfew is castle-only.
        let curfew_home = match (curfew.as_deref().filter(|c| c.active), student) {
            (Some(c), Some(_)) => {
                if c.catching_player(player) {
                    deny(&mut notice, "not while you're being caught");
                    continue;
                }
                match curfew_trip(&point.name, &departure.name, look.house) {
                    Some(free) => free,
                    None => {
                        let why = if point.name == ROOM_POINT && room_floo_enabled() {
                            "after curfew the Room of Requirement answers only your own common room's hearth"
                        } else {
                            "the castle's fireplaces are dark after curfew; only your own common room's hearth answers"
                        };
                        deny(&mut notice, why);
                        continue;
                    }
                }
            }
            _ => false,
        };
        let full = if curfew_home { 0 } else { floo_cost(&point.world_name, origin.distance(point.pos)) };
        let pinched = pinch_ok && full > 0;
        let mut cost = trip_cost(full, pinched);
        // Plugins: `player-floo` (cancellable; the powder cost modifiable).
        if let Some(pid) = pid {
            use plugin_host::wit_events as pev;
            let f = pev::Floo { player: pid.0, from: departure.name.clone(), to: point.name.clone(), cost };
            match crate::plugins::gate(plugins.as_deref_mut(), pev::Event::PlayerFloo(f)) {
                Ok(pev::Event::PlayerFloo(f)) => cost = f.cost,
                Ok(_) => {}
                Err(why) => {
                    deny(&mut notice, why.as_deref().unwrap_or("refused"));
                    continue;
                }
            }
        }
        if curfew_home {
            info!("floo: curfew trip home to the {} common room (free)", look.house.key());
        }
        let carried = inv.qty(FLOO_POWDER_ID);
        if carried < cost {
            deny(&mut notice, &format!("Need Floo Powder ({cost} needed, {carried} carried)"));
            continue;
        }
        // Re-discovering the departure point costs nothing and matches HL (every Floo point you
        // leave from is, definitionally, one you already know).
        discover_near(&points, &mut disc, origin);
        inv.take(FLOO_POWDER_ID, cost);
        if pinched && let Some(mut pinch) = pinch {
            pinch.last = now;
            info!("floo: free pinch from the {} common room fireplace", look.house.key());
        }
        // M8 audit row (owner's ask: "consumption is in the same transaction as the travel, with
        // an audit row"): tags the next periodic autosave's inventory diff `kind = 'floo'` instead
        // of falling through `audit_diff`'s generic "item(s) only decreased -> use" heuristic, so
        // the galleons-in/out ledger (progression.md §7.3) can tell a Floo trip from a potion.
        if let Some(mut persisted) = persisted {
            persisted.pending_reason = Some("floo");
        }
        if let (Some((_, arrival, yaw)), Some(instances), Some(factory), Ok((mut dfx, _))) = (room_trip, instances.as_deref_mut(), factory.as_deref(), dfx.get_mut(player)) {
            // Guidance pass: into the Room's own world, through the ordinary entrance hold.
            crate::dungeons::resume_inside(&mut commands, instances, factory, player, origin, crate::dungeons::ROOM_OF_REQUIREMENT, *arrival, *yaw, now, &mut dfx);
            info!("floo: to the Room of Requirement ({cost} Floo Powder)");
            continue;
        }
        fx.departing += 1;
        commands.entity(player).insert(FlooHold { origin, target: point.pos, target_yaw: point.yaw, since: now, cost });
        if let Some(student) = student {
            let rec = advisory_year(cost);
            if student.year < rec {
                notice.send::<ReliableChannel>(ServerNotice { text: format!("This area is dangerous for your Year (Year {rec}+ recommended)"), kicked: false });
            }
        }
        info!("floo: \"{name}\" requested (-> ({:.1}, {:.1}, {:.1}), {cost} Floo Powder)", point.pos.x, point.pos.y, point.pos.z);
    }
}

/// Every fixed tick: a travelling player stays put at the origin (mirrors [`crate::pin_held`]).
pub fn pin_floo_held(mut q: Query<(&FlooHold, &mut Position, &mut LinearVelocity)>) {
    for (h, mut pos, mut vel) in &mut q {
        pos.0 = h.origin + Vec3::Y * (FLOAT_HEIGHT + 0.05);
        vel.0 = Vec3::ZERO;
    }
}

/// Releases a travelling player onto the destination once its collision is in (or the timeout
/// passes) and at least [`MIN_HOLD_S`] has elapsed: snaps to `target` facing `target_yaw`, bumps
/// [`FlooFx::arriving`], and hands off to a plain [`crate::TpHold`] for the final ground snap.
pub fn advance_floo(
    mut commands: Commands,
    time: Res<Time>,
    wc: Option<Res<WorldCollision>>,
    // `PlayerName` is optional: the population/schedule NPC hook (`start_npc_travel`) doesn't
    // require it, only players have one.
    mut q: Query<(Entity, &FlooHold, &mut Position, &mut Rotation, &mut Transform, &mut FlooFx, Option<&PlayerName>, Option<&mut Inventory>, Option<&crate::ServerPlayer>)>,
    mut notices: Query<&mut MessageSender<ServerNotice>, With<ClientOf>>,
) {
    let now = time.elapsed_secs();
    for (e, h, mut pos, mut rot, mut tf, mut fx, name, inv, sp) in &mut q {
        let waited = now - h.since;
        if waited < MIN_HOLD_S.get() {
            continue;
        }
        let ready = wc.as_ref().is_none_or(|wc| wc.ground_ready(h.target));
        if !ready && waited < HOLD_TIMEOUT_S.get() {
            continue;
        }
        // G37 failure recovery: the destination never produced ground. Arriving anyway dropped
        // the traveller into the void; instead they step back out of the fireplace they left
        // (its ground is known — they stood on it) with their powder refunded.
        let (dest, yaw, failed) = floo_outcome(h, ready);
        if failed {
            if let Some(mut inv) = inv
                && h.cost > 0
            {
                inv.add(FLOO_POWDER_ID, h.cost);
            }
            if let Some(mut tx) = sp.and_then(|sp| notices.get_mut(sp.link).ok()) {
                tx.send::<ReliableChannel>(ServerNotice { text: format!("{} — you step back out, powder refunded.", shared::net::FLOO_SPUTTERED), kicked: false });
            }
            warn!("floo: {} — destination ({:.1}, {:.1}, {:.1}) never loaded; returned to origin, {} powder refunded", name.map_or("<npc>", |n| n.0.as_str()), h.target.x, h.target.y, h.target.z, h.cost);
        }
        let feet = dest + Vec3::Y * (FLOAT_HEIGHT + 0.05);
        let r = Quat::from_rotation_y(yaw);
        pos.0 = feet;
        rot.0 = r;
        tf.translation = feet;
        tf.rotation = r;
        fx.arriving += 1;
        commands.entity(e).remove::<FlooHold>().insert(crate::TpHold { feet: dest, since: now });
        if !failed {
            info!("floo: {} arrived at ({:.1}, {:.1}, {:.1})", name.map_or("<npc>", |n| n.0.as_str()), dest.x, dest.y, dest.z);
        }
    }
}


/// G37: what a trip costs: the full [`floo_cost`] less one pinch (never below 0).
fn trip_cost(full: u32, pinched: bool) -> u32 {
    full.saturating_sub(pinched as u32)
}

/// G37: where a finished hold puts the traveller: the destination when its ground loaded, else
/// back at the origin facing as before (`failed` = refund).
fn floo_outcome(h: &FlooHold, ready: bool) -> (Vec3, f32, bool) {
    if ready { (h.target, h.target_yaw, false) } else { (h.origin, h.target_yaw, true) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// rc185-load: `/floo discover` names one point or all of them.
    #[test]
    fn console_discover_names_one_point_or_all() {
        let p = |n: &str| FlooPoint { name: n.into(), world_name: "Hogwarts".into(), pos: Vec3::ZERO, yaw: 0.0, is_floo: false };
        let pts = [p("FT_HW_Library"), p("FT_Hogsmeade_South")];
        assert_eq!(named_points(&pts, "all").len(), 2);
        assert_eq!(named_points(&pts, "ALL").len(), 2);
        assert_eq!(named_points(&pts, "FT_Hogsmeade_South").iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["FT_Hogsmeade_South"]);
        assert!(named_points(&pts, "FT_Nowhere").is_empty());
    }

    /// G37: charging and failure recovery.
    #[test]
    fn floo_charges_and_recovers() {
        assert_eq!(trip_cost(3, false), 3);
        assert_eq!(trip_cost(3, true), 2);
        assert_eq!(trip_cost(1, true), 0);
        assert_eq!(trip_cost(0, true), 0, "curfew home is free; the pinch isn't spent on it");
        let h = FlooHold { origin: Vec3::new(1.0, 0.0, 1.0), target: Vec3::new(500.0, 3.0, -20.0), target_yaw: 1.0, since: 0.0, cost: 4 };
        assert_eq!(floo_outcome(&h, true), (h.target, 1.0, false));
        assert_eq!(floo_outcome(&h, false), (h.origin, 1.0, true));
    }

    /// Guidance pass: during curfew your own hearth answers for home and for the Room of Requirement;
    /// other castle flames stay dark; Overland trips stay open and paid.
    #[test]
    fn curfew_trips() {
        let home = common_room_of(House::Ravenclaw);
        assert_eq!(curfew_trip(home, "FT_HW_GreatHall", House::Ravenclaw), Some(true));
        assert_eq!(curfew_trip(ROOM_POINT, home, House::Ravenclaw), room_floo_enabled().then_some(true));
        assert_eq!(curfew_trip(ROOM_POINT, "FT_HW_GreatHall", House::Ravenclaw), None, "only from your own common room");
        assert_eq!(curfew_trip("FT_HW_Library", home, House::Ravenclaw), None);
        assert_eq!(curfew_trip("FT_OL_Feldcroft", home, House::Ravenclaw), Some(false));
    }

    #[test]
    fn floo_systems_initialise() {
        let mut world = World::new();
        let mut schedule = Schedule::default();
        schedule.add_systems((receive_requests, advance_floo, discover, discover_room));
        schedule.initialize(&mut world).expect("floo systems initialise");
    }

    fn point(name: &str, pos: Vec3) -> FlooPoint {
        FlooPoint { name: name.to_owned(), world_name: "Hogwarts".to_owned(), pos, yaw: 0.0, is_floo: false }
    }

    #[test]
    fn default_discovered_is_exactly_the_owners_three_fixed_points() {
        // Owner's override decision (not house common rooms): the same three for everyone.
        let set = default_discovered();
        assert_eq!(set.len(), 3);
        for n in ["FT_HW_GreatHall", "FT_HW_Library", "FT_HW_TransfigurationCourtyard"] {
            assert!(set.contains(n), "missing default-discovered point {n}");
        }
        // House common rooms are deliberately *not* pre-unlocked (that proposal was superseded).
        for house in [House::Gryffindor, House::Hufflepuff, House::Ravenclaw, House::Slytherin] {
            assert!(!set.contains(common_room_of(house)));
        }
    }

    /// Owner's playtest (2026-10-12): a persisted brand-new character (its store row exists,
    /// with no discoveries) starts with the three flames, and a character saved without them
    /// gets them back; its own discoveries are kept.
    #[test]
    fn every_character_knows_the_three_flames() {
        assert_eq!(starting_discovered(None), default_discovered());
        assert_eq!(starting_discovered(Some(&[])), default_discovered(), "a fresh store row has no discoveries yet");
        let saved = vec!["FT_HW_GreatHall".to_owned(), "FT_HW_TrophyRoom".to_owned()];
        let got = starting_discovered(Some(&saved));
        assert_eq!(got.len(), 4, "the saved set plus the two starting flames it lacked");
        assert!(got.contains("FT_HW_TrophyRoom") && got.is_superset(&default_discovered()));
    }

    /// rc122: walking into your own common room learns its flame (once), so the curfew trip home
    /// passes the discovery check; another house's room doesn't.
    #[test]
    fn own_common_room_discovers_its_flame() {
        let home = common_room_of(House::Gryffindor);
        let points = FlooPoints(vec![point(home, Vec3::new(100.0, 0.0, 0.0)), point(common_room_of(House::Slytherin), Vec3::new(-100.0, 0.0, 0.0))]);
        let mut school = crate::school::SchoolData::default();
        school.places.push(crate::school::data::Place { id: "HOG_GryffindorCommonRoom".into(), feet: Vec3::new(80.0, 0.0, 0.0), vol: None });
        school.common_rooms[House::Gryffindor as usize] = Some(0);
        let mut disc = Discovered(default_discovered());
        assert_eq!(discover_home(&points, &mut disc, &school, House::Gryffindor, Vec3::new(0.0, 0.0, 0.0)), None, "outside the room");
        assert_eq!(discover_home(&points, &mut disc, &school, House::Slytherin, Vec3::new(80.0, 0.0, 0.0)), None, "not your room");
        assert_eq!(discover_home(&points, &mut disc, &school, House::Gryffindor, Vec3::new(82.0, 1.0, 0.0)).as_deref(), Some(home));
        assert!(disc.0.contains(home));
        assert_eq!(discover_home(&points, &mut disc, &school, House::Gryffindor, Vec3::new(82.0, 1.0, 0.0)), None, "only once");
        assert_eq!(curfew_trip(home, "FT_HW_GreatHall", House::Gryffindor), Some(true), "and the trip home is free");
    }

    #[test]
    fn common_room_of_is_distinct_per_house() {
        let rooms: std::collections::HashSet<&str> = [House::Gryffindor, House::Hufflepuff, House::Ravenclaw, House::Slytherin].into_iter().map(common_room_of).collect();
        assert_eq!(rooms.len(), 4, "every house must map to its own common room id");
        for r in rooms {
            assert!(r.starts_with("FT_HW_") && r.ends_with("CommonRoom"));
        }
    }

    #[test]
    fn nearest_discovered_within_requires_actual_discovery() {
        let points = vec![point("A", Vec3::ZERO)];
        let discovered = Discovered::default(); // nothing discovered yet
        assert!(nearest_discovered_within(&points, &discovered, Vec3::ZERO).is_none(), "an undiscovered point must never satisfy the departure-range check, even at distance 0");
    }

    #[test]
    fn nearest_discovered_within_respects_interact_range() {
        let points = vec![point("A", Vec3::new(0.0, 0.0, 0.0))];
        let mut discovered = Discovered::default();
        discovered.0.insert("A".to_owned());
        // Just inside INTERACT_M.
        assert!(nearest_discovered_within(&points, &discovered, Vec3::new(INTERACT_M - 0.1, 0.0, 0.0)).is_some());
        // Just outside it.
        assert!(nearest_discovered_within(&points, &discovered, Vec3::new(INTERACT_M + 0.5, 0.0, 0.0)).is_none());
    }

    #[test]
    fn nearest_discovered_within_picks_the_closest_of_several_discovered_points() {
        let points = vec![point("Near", Vec3::new(1.0, 0.0, 0.0)), point("Far", Vec3::new(3.0, 0.0, 0.0))];
        let mut discovered = Discovered::default();
        discovered.0.insert("Near".to_owned());
        discovered.0.insert("Far".to_owned());
        let got = nearest_discovered_within(&points, &discovered, Vec3::ZERO).expect("one of the two should be in range");
        assert_eq!(got.name, "Near");
    }

    #[test]
    fn nearest_discovered_within_ignores_a_discovered_point_too_far_away() {
        // A player can have discovered dozens of points across the world; only ones actually
        // within interact range of *this* origin should ever count.
        let points = vec![point("FarAway", Vec3::new(500.0, 0.0, 0.0))];
        let mut discovered = Discovered::default();
        discovered.0.insert("FarAway".to_owned());
        assert!(nearest_discovered_within(&points, &discovered, Vec3::ZERO).is_none());
    }
}
