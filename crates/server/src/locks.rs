//! Alohomora (docs/design/spell-world-interactions.md, "Alohomora"; rules in `shared::locks`):
//! the server's answer to a solved lock minigame. Doors unlock for the players at them (rc92:
//! `doors::Doors::unlock`, `NetLocked` to their clients only, relocking once they have gone);
//! chests unlock for that player only
//! ([`UnlockedChests`], checked by `collectibles`' loot request).

use std::collections::HashSet;

use avian3d::prelude::*;
use bevy::prelude::*;
use lightyear::prelude::{MessageReceiver, MessageSender, server::ClientOf};
use shared::{
    locks::{DEFAULT_ALOHOMORA_LEVEL, MIN_PICK_SECS, REACH_M, reason},
    net::{PlayerName, ReliableChannel, UnlockRequest, UnlockResult},
};

use crate::{CellRooms, collectibles::WorldObjects, doors::Doors};

/// The padlocked chests this player has picked (this session; looting one is what persists).
#[derive(Component, Default, Debug)]
pub struct UnlockedChests(pub HashSet<String>);

pub struct LocksPlugin;

impl Plugin for LocksPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Update, unlock_requests);
    }
}

/// M01: may this player's request resolve against the Overland's doors/chests? Only from the
/// Overland (a missing `PlayerWorld` is its `Default`, the Overland).
fn overland_lookup(world: Option<&shared::net::PlayerWorld>) -> bool {
    world.is_none_or(crate::dungeons::in_overland)
}

/// The HL key item (`shared::locks::key_items_for`) in this player's bag that opens `lock`, if
/// any (`OPENHL_KEY_LOCKS=0`: none ever does; `OPENHL_LOCK_KEYS` adds rows).
fn held_key(lock: &str, inv: Option<&crate::inventory::Inventory>) -> Option<String> {
    if !shared::locks::key_locks_on() {
        return None;
    }
    let extra = std::env::var("OPENHL_LOCK_KEYS").unwrap_or_default();
    let inv = inv?;
    shared::locks::key_items_for(lock, &extra).into_iter().find(|k| inv.items.iter().any(|s| s.id == *k && s.qty > 0))
}

/// The player's Alohomora (`have`) is below the lock's tier (`None`: a key lock, not a tier): the
/// lore message `reason::LEVEL`. rc92: from a door's inside too — the way out opens without a pick
/// (`doors`, never unlocking it), so a pick there is an ordinary unlock and needs the tier.
pub(crate) fn tier_refuses(level: Option<u8>, have: u8) -> bool {
    level.is_some_and(|l| l > have)
}

/// Within reach of a lock (body origins float ~1.1 m above the feet, as `doors`' check).
fn in_reach(body: Vec3, lock: Vec3) -> bool {
    body.with_y(0.0).distance(lock.with_y(0.0)) <= REACH_M && (body.y - lock.y).abs() < 3.0
}

fn unlock_requests(
    mut commands: Commands,
    time: Res<Time<Real>>,
    rooms: Res<CellRooms>,
    mut doors: ResMut<Doors>,
    objects: Res<WorldObjects>,
    mut links: Query<(&mut MessageReceiver<UnlockRequest>, &crate::ClientInfo, &mut MessageSender<UnlockResult>), With<ClientOf>>,
    mut players: Query<(&Position, &PlayerName, Option<&mut UnlockedChests>, Option<&shared::net::PlayerWorld>, Option<&crate::inventory::Inventory>)>,
    // rc92: who is at a door when it is picked (its unlock group).
    peers: Query<(Entity, &Position, &crate::ServerPlayer, Option<&shared::net::PlayerWorld>)>,
    gate: Option<Res<crate::school::SpellGate>>,
    mut dungeons: Option<ResMut<crate::dungeon_world::DungeonWorlds>>,
    // M07: when each link last asked (server time). `pick_secs` is the client's own clock, so the
    // server also requires `MIN_PICK_SECS` between one link's requests: a forged instant pick
    // can't open locks faster than a real one.
    mut last_ask: Local<std::collections::HashMap<Entity, f32>>,
) {
    let now = time.elapsed_secs();
    last_ask.retain(|_, t| now - *t < 60.0);
    for (mut rx, info, mut tx) in &mut links {
        // M07: a bounded number per frame (the rest of a flood is dropped with the drain).
        for req in rx.receive().take(4) {
            let Some(player) = info.player else { continue };
            let Ok((pos, name, chests, world, inv)) = players.get_mut(player) else { continue };
            // Open-world dungeons: the padlocks of the dungeon this player is in.
            let dungeon = match world {
                Some(shared::net::PlayerWorld::Dungeon(k)) => dungeons.as_deref_mut().and_then(|d| d.worlds.get_mut(k)),
                _ => None,
            };
            let mut answer = |ok: bool, why: &str| {
                tx.send::<ReliableChannel>(UnlockResult { id: req.id.clone(), ok, reason: why.to_owned() });
            };
            // What is it: a padlocked door (shared) or chest (per player)?
            let mut dungeon_gate = false;
            let (at, level, locked, chest) = if let Some((at, level, locked)) = dungeon.as_ref().and_then(|d| d.lock_of(&req.id)) {
                dungeon_gate = true;
                (at, level, locked, false)
            } else if let Some((at, level)) = dungeon.as_ref().and_then(|d| d.chest_lock(&req.id)) {
                (at, level, !chests.as_ref().is_some_and(|c| c.0.contains(&req.id)), true)
            // M01: the Overland's doors/chests only answer an Overland player — a dungeon's frame
            // overlaps the castle's coordinates, so reach alone would let a player inside a
            // dungeon pick an Overland lock (or vice versa, handled by `dungeon` being `None`).
            } else if !overland_lookup(world) {
                info!("locks: {} asked for {} from another world: refused", name.0, req.id);
                answer(false, reason::UNKNOWN);
                continue;
            } else if let Some((at, level, locked)) = doors.lock_of(&req.id, player) {
                (at, level, locked, false)
            } else if let Some((at, level)) = objects.chest_lock(&req.id) {
                (at, level, !chests.as_ref().is_some_and(|c| c.0.contains(&req.id)), true)
            } else {
                answer(false, reason::UNKNOWN);
                continue;
            };
            let asked_before = last_ask.insert(player, now);
            // `NeedsKey`: HL's key item for this lock in the player's bag opens it (no minigame).
            let key = level.is_none().then(|| held_key(&req.id, inv)).flatten();
            let refuse = if !in_reach(pos.0, at) {
                Some(reason::TOO_FAR)
            } else if !locked {
                Some(reason::NOT_LOCKED)
            } else if level.is_none() && key.is_none() {
                Some(reason::NEEDS_KEY)
            } else if key.is_some() {
                None
            } else if tier_refuses(level, gate.as_deref().map_or(DEFAULT_ALOHOMORA_LEVEL, |g| g.alohomora(player))) {
                Some(reason::LEVEL)
            } else if !req.pick_secs.is_finite()
                || req.pick_secs < MIN_PICK_SECS
                || asked_before.is_some_and(|t| now - t < MIN_PICK_SECS)
            {
                Some(reason::TOO_FAST)
            } else {
                None
            };
            if let Some(why) = refuse {
                info!("locks: {} could not unlock {} ({why})", name.0, req.id);
                if why == reason::TOO_FAST { crate::cheats::note(&name.0, crate::cheats::Check::UnlockFast, &req.id); }
                answer(false, why);
                continue;
            }
            if chest {
                match chests {
                    Some(mut c) => {
                        c.0.insert(req.id.clone());
                    }
                    None => {
                        commands.entity(player).insert(UnlockedChests(HashSet::from([req.id.clone()])));
                    }
                }
            } else if dungeon_gate {
                if let Some(d) = dungeon {
                    d.unlock(&req.id);
                }
            } else {
                // rc92: for the picker and every Overland player within `doors.unlock_group_m` now.
                let group_m = crate::doors::UNLOCK_GROUP_M.get();
                let group: Vec<_> = peers.iter().filter(|(e, p, _, w)| *e == player || (overland_lookup(*w) && p.0.distance(at) < group_m)).map(|(e, _, sp, _)| (e, sp.peer)).collect();
                doors.unlock(&mut commands, &rooms, &req.id, now, group);
            }
            match &key {
                Some(k) => info!("locks: {} unlocked {} ({} lock) with HL's {k}", name.0, req.id, if chest { "chest" } else { "door" }),
                None => info!("locks: {} unlocked {} ({} lock, Alohomora level {:?}, picked in {:.1} s)", name.0, req.id, if chest { "chest" } else { "door" }, level, req.pick_secs),
            }
            answer(true, "");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shared::net::PlayerWorld;

    /// M01: a player inside a dungeon never resolves an Overland lock id (overlapping frames).
    #[test]
    fn overland_locks_only_from_overland() {
        assert!(overland_lookup(None));
        assert!(overland_lookup(Some(&PlayerWorld::Overland)));
        assert!(!overland_lookup(Some(&PlayerWorld::Dungeon("Dungeon_04".into()))));
    }

    /// rc92: Alohomora 0 at a level-1 lock is refused wherever the player stands (an inside exit
    /// opens without a pick and never unlocks: `doors`).
    #[test]
    fn the_tier_refuses_a_weak_pick() {
        assert!(tier_refuses(Some(1), 0), "too weak: refused");
        assert!(!tier_refuses(Some(1), 1), "strong enough");
        assert!(!tier_refuses(None, 0), "a key lock is not a tier");
    }

    #[test]
    fn unlock_requests_initialises() {
        let mut world = World::new();
        let mut schedule = Schedule::default();
        schedule.add_systems(unlock_requests);
        schedule.initialize(&mut world).expect("unlock_requests initialises");
    }
}
