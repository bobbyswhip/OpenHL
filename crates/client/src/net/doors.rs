//! M4a: server-owned doors (server `doors.rs`) applied to this client's door
//! objects (the objects module's `InteractState`), matched by the stable object id.
//!
//! Only the server's *changes* are applied, plus "open" on first sight. A door the server has
//! replicated is marked [`ServerDoor`]: from then on the server is its single authority online —
//! the objects module's approach rule (`behave::auto_approach`) leaves it alone, so a server
//! close can never be undone by a local re-open and the two never fight (RC22 handoff). The
//! server's own reach has hysteresis (`server::doors::REACH_HYST`). A door the server hasn't
//! replicated yet keeps the local rule, so it still opens at once on approach. A server-opened
//! door is latched so the local "close behind you" rule doesn't shut it while an NPC or another
//! player is still in the doorway; the server's close unlatches it.
//!
//! **Streaming gate (RC22).** The server opens a door for whoever is near it, on any client's
//! behalf, and knows nothing about what each client has streamed in. A server "open" for a door
//! whose far side this client hasn't drawn yet (`world::areas::AreaState::door_pending`: tier,
//! colliders, visibility, first textures) is deferred — the door stays shut here, as in HL, and
//! the retry each frame applies the open the moment the room is complete. Before, the replicated
//! open bypassed the local gate (which only guarded the auto-open), so doors swung open onto an
//! unloaded, see-through room.
//!
//! **RC24 ("doors open everywhere").** Two more ways a door stood open onto an unloaded area:
//! - *The server's close never arrived.* A replicated door lives in its region's lightyear room;
//!   when this client's interest moved on, the server entity was despawned here while the local
//!   door was still latched open by its last "opened" — no close ever came, and the approach rule
//!   skips `ServerDoor`s, so every door an NPC or player had opened along the way stayed open for
//!   the rest of the session. A server door that disappears now returns to the local rule, shut.
//! - *The gate only covered doors within 25 m.* The streaming gate now judges every door in view
//!   (`AreaState::door_pending`), and a server-open door whose far side stops being drawn here (its
//!   room unloaded, portal-culled or warm-hidden, the exterior hidden) while the player is not in
//!   its doorway is shut again (`AreaState::door_close`) and re-opens when the far side is back.

use std::collections::HashMap;

use bevy::prelude::*;
use lightyear::prelude::client::Remote;
use shared::net::{InteractState as NetDoor, NetLocked, WorldObjectId};

use crate::objects::{InteractState, WorldObject};

/// On a local door object whose state the server replicates: the server decides open / closed
/// (the local approach rule skips it).
#[derive(Component)]
pub struct ServerDoor;

pub struct NetDoorsPlugin;

impl Plugin for NetDoorsPlugin {
    fn build(&self, app: &mut App) {
        // After the streaming gate's pass, so this frame's `door_pending` is what it defers on.
        app.add_systems(Update, (apply_server_doors.after(crate::world::areas::door_gate), apply_server_locks, locked_door_layers).in_set(super::NetSet));
    }
}

fn apply_server_doors(
    mut commands: Commands,
    server: Query<(&WorldObjectId, &NetDoor), With<Remote>>,
    mut local: Query<(&WorldObject, &mut InteractState)>,
    mut applied: Local<HashMap<String, bool>>,
    mut index: Local<HashMap<String, Entity>>,
    ids: Query<(Entity, &WorldObject)>,
    mut logged: Local<u32>,
    time: Res<Time<Real>>,
    mut retry_at: Local<HashMap<String, f32>>,
    areas: Option<Res<crate::world::areas::AreaState>>,
    mut deferred: Local<HashMap<String, f32>>,
    mut present: Local<std::collections::HashSet<String>>,
) {
    let now = time.elapsed_secs();
    // Server doors that left this client's interest (despawned here): back to the local rule,
    // shut — the close they would have sent can no longer arrive.
    let now_present: std::collections::HashSet<String> = server.iter().map(|(id, _)| id.0.clone()).collect();
    for gone in present.difference(&now_present) {
        deferred.remove(gone);
        retry_at.remove(gone);
        let was_open = applied.remove(gone).unwrap_or(false);
        if let Some(e) = index.remove(gone) {
            commands.entity(e).try_remove::<ServerDoor>();
            if let Ok((_, mut st)) = local.get_mut(e)
                && (was_open || st.latched)
                && (st.open || st.latched)
            {
                st.open = false;
                st.latched = false;
                st.revision += 1;
                if *logged < 40 {
                    *logged += 1;
                    info!("net: door {gone} left this client's interest while open: shut, back to the local rule");
                }
            }
        }
    }
    *present = now_present;
    for (id, door) in &server {
        // The object may not be streamed in yet: retry until it is. Resolved for every replicated
        // door (also one first seen closed), so it is marked server-owned before anyone nears it.
        let e = match index.get(&id.0).copied().filter(|e| local.contains(*e)) {
            Some(e) => e,
            None if retry_at.get(&id.0).is_some_and(|t| now < *t) => continue,
            None => match ids.iter().find(|(_, o)| o.id == id.0) {
                Some((e, o)) => {
                    index.insert(id.0.clone(), e);
                    if o.family == "door" {
                        commands.entity(e).try_insert(ServerDoor);
                    }
                    e
                }
                None => {
                    retry_at.insert(id.0.clone(), now + 1.0);
                    continue;
                }
            },
        };
        // The far side stopped being drawn here while the door stood open (room unloaded or
        // hidden, exterior culled) and nobody local is in the doorway: shut it here and forget the
        // open, so the deferred path re-opens it the moment the far side is back.
        if door.open
            && applied.get(&id.0) == Some(&true)
            && areas.as_ref().is_some_and(|a| a.door_close.contains(&e))
            && let Ok((_, mut st)) = local.get_mut(e)
            && st.open
        {
            st.open = false;
            st.latched = false;
            st.revision += 1;
            applied.remove(&id.0);
            deferred.insert(id.0.clone(), now);
            if *logged < 40 {
                *logged += 1;
                info!("net: door {} shut here: its far side is no longer drawn (re-opens when it is)", id.0);
            }
            continue;
        }
        let first = !applied.contains_key(&id.0);
        let changed = applied.get(&id.0) != Some(&door.open);
        if !changed || (first && !door.open) {
            applied.insert(id.0.clone(), door.open);
            continue;
        }
        let Ok((obj, mut st)) = local.get_mut(e) else { continue };
        if obj.family != "door" {
            applied.insert(id.0.clone(), door.open);
            continue;
        }
        // Streaming gate: the far side isn't drawn here yet — stay shut, retry next frame (not
        // recorded as applied, so the open lands the moment the room is complete).
        if door.open && areas.as_ref().is_some_and(|a| a.door_pending.contains(&e)) {
            deferred.entry(id.0.clone()).or_insert(now);
            continue;
        }
        if let Some(since) = deferred.remove(&id.0)
            && now - since > 0.1
            && *logged < 40
        {
            *logged += 1;
            info!("net: door {} opened by the server, held shut here {:.1} s until its far side was drawn", id.0, now - since);
        }
        if st.open != door.open || st.latched != door.open {
            st.open = door.open;
            st.latched = door.open;
            st.revision += 1;
            if *logged < 40 {
                *logged += 1;
                info!("net: door {} {} by the server", id.0, if door.open { "opened" } else { "closed" });
            }
        }
        applied.insert(id.0.clone(), door.open);
    }
}

/// Alohomora (`crate::alohomora`): a padlocked door unlocked for us (or locked again) — the
/// server's `NetLocked` onto our copy, so its prompt, its leaf collider ([`locked_door_layers`])
/// and the local approach rule follow our own lock. rc92 (server `doors::UnlockGroup`): an unlock
/// is only for the players at the door when it was picked; each group's `NetLocked` entity is
/// replicated to its members alone, so a door is unlocked here while any server entity with its
/// id says so, and locked again once none does (relocked, or the entity gone: expired, out of
/// interest). Re-checked every second too, for door objects that stream in after the lock.
fn apply_server_locks(
    time: Res<Time<Real>>,
    server: Query<(&WorldObjectId, &NetLocked), With<Remote>>,
    changed: Query<(), (With<Remote>, Changed<NetLocked>)>,
    mut removed: RemovedComponents<NetLocked>,
    mut local: Query<(&WorldObject, &mut InteractState)>,
    mut unlocked_here: Local<std::collections::HashSet<String>>,
    mut next: Local<f32>,
) {
    let now = time.elapsed_secs();
    let gone = removed.read().count() > 0;
    if changed.is_empty() && !gone && now < *next {
        return;
    }
    *next = now + 1.0;
    let want = lock_wants(server.iter().map(|(id, l)| (id.0.as_str(), l.0)), &unlocked_here);
    if want.is_empty() {
        return;
    }
    for (o, mut st) in &mut local {
        let Some(&locked) = want.get(&o.id) else { continue };
        if locked {
            unlocked_here.remove(&o.id);
        } else {
            unlocked_here.insert(o.id.clone());
        }
        if st.locked != locked {
            st.locked = locked;
            st.revision += 1;
            info!("net: door {} {} by the server", o.id, if locked { "locked" } else { "unlocked" });
        }
    }
}

/// rc92: each door's lock here from the server's `NetLocked` entities (id, locked): unlocked while
/// any says so; a door we hold unlocked (`unlocked_here`) with no entity left is locked again.
fn lock_wants<'a>(server: impl Iterator<Item = (&'a str, bool)>, unlocked_here: &std::collections::HashSet<String>) -> HashMap<String, bool> {
    let mut want: HashMap<String, bool> = HashMap::new();
    for (id, locked) in server {
        *want.entry(id.to_owned()).or_insert(true) &= locked;
    }
    for id in unlocked_here {
        want.entry(id.clone()).or_insert(true);
    }
    want
}

/// Authoritative door collision (docs/design/asset-gaps.md "Doors"): the server holds a static
/// collider of a door's leaf exactly while the door is locked, so the predicted local player
/// must collide with the leaf exactly then too — its collider joins the server-visible layers
/// while the (replicated) lock is on and the door is shut, and is client-only otherwise.
fn locked_door_layers(mut commands: Commands, doors: Query<(&InteractState, &crate::objects::behave::Door)>, layers: Query<&avian3d::prelude::CollisionLayers>) {
    static ALL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ALL.get_or_init(|| std::env::var("OPENHL_NET_PREDICT_ALL_COLLIDERS").is_ok_and(|v| v != "0") || std::env::var("OPENHL_DOOR_BLOCKERS").is_ok_and(|v| v == "0")) {
        return;
    }
    for (st, door) in &doors {
        let Some(c) = door.collider() else { continue };
        let Ok(l) = layers.get(c) else { continue };
        let want = if st.locked && !st.open { avian3d::prelude::CollisionLayers::default() } else { shared::net::client_only_layers() };
        if *l != want {
            commands.entity(c).try_insert(want);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// rc92: two groups unlocked for us, one relocks: still unlocked; both gone: locked again;
    /// a door nobody unlocked for us is left alone.
    #[test]
    fn a_door_is_unlocked_here_while_any_group_says_so() {
        let held: std::collections::HashSet<String> = ["d".to_owned()].into();
        let w = lock_wants([("d", true), ("d", false)].into_iter(), &held);
        assert_eq!(w.get("d"), Some(&false), "one group still unlocks it for us");
        let w = lock_wants([("d", true)].into_iter(), &held);
        assert_eq!(w.get("d"), Some(&true), "relocked");
        let w = lock_wants(std::iter::empty(), &held);
        assert_eq!(w.get("d"), Some(&true), "its entity gone (expired / out of interest): locked again");
        let w = lock_wants(std::iter::empty(), &Default::default());
        assert!(w.is_empty(), "nothing unlocked for us: untouched");
    }

    #[test]
    fn apply_server_locks_initialises() {
        let mut world = World::new();
        let mut schedule = Schedule::default();
        schedule.add_systems(apply_server_locks);
        schedule.initialize(&mut world).expect("apply_server_locks initialises");
    }
}
