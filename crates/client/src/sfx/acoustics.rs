//! Room acoustics (rc109): how a sound gets from its source to the listener between HL's rooms,
//! the way HL's Wwise Spatial Audio does it.
//!
//! HL's data (read from the player's install by `hlassets::export::ak_rooms` / `hlassets::reverb`):
//! every `AkSpatialAudioVolume` whose `Room` component is enabled is a Wwise room with a priority
//! and a `WallOcclusion` (transmission loss through its walls); every `AkAcousticPortal` is a
//! doorway box joining the rooms (or a room and outdoors) on its two sides, open or closed; and
//! `Init.bnk`'s obstruction / occlusion curves say what diffraction and transmission do to the
//! level and the low-pass. From those, per source:
//!
//! - same room (or both outdoors): heard directly;
//! - another room: the louder of (a) the shortest path through open portals (at most
//!   [`MAX_PORTALS`]): its length is the distance, the bend round each doorway edge is Wwise's
//!   diffraction (sum of the turns / 180 degrees) through the obstruction curve, and the sound
//!   seems to come from the first doorway; and (b) straight through the wall: the larger of the
//!   two rooms' transmission loss through the occlusion curve (HL's castle rooms: 1.0 = silent);
//! - a portal with a door ([`drive`] links HL's doors to the portal they stand in) is as open as
//!   the door's swing; a closed door closes it. rc110: a portal HL starts `Closed` with no door
//!   standing in it opens once our world's collision there is loaded and leaves the opening
//!   passable (a player walks straight through: [`check_doorways`]); a sealed puzzle door, a
//!   portrait or a window that blocks it keeps it shut;
//! - rc110: `OPENHL_ACOUSTICS_LEAK_DB=<dB>` (default 0 = off, HL's behaviour): a room next door
//!   (one portal away, its doors shut or its wall silent) is never quieter than this, heavily
//!   low-passed ([`LEAK_LPF`]): the owner's "muffled, barely anything" to try against HL's silence.
//!
//! - rc111: the graph itself lives in `hlassets::acoustics` (the server's voice relay uses the same
//!   model to skip voices nobody can hear); separate dungeon worlds use HL's rooms of their own
//!   maps ([`set_world`]) where HL gives them at least two.
//!
//! [`hear`] is the whole API: one-shots ([`super::play_queued`]), placed emitters
//! ([`super::emitters`]) and voice chat (`crate::voicechat`) call it at their own low rates
//! (per queued sound, 2 Hz, 5 Hz per speaker); the caller cross-fades gain and filter. Cost: two
//! room lookups (a box test per nearby room) and a search over the portals of the rooms on the
//! way, bounded by depth and path length. `OPENHL_ACOUSTICS=0` turns it off (each caller keeps
//! its previous rule); `OPENHL_SFX_LOG=1` logs each decision ([`describe`]).


use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use bevy::prelude::*;
pub use hlassets::acoustics::{Graph, Heard, Route, SEEN_DIRECT_M, SILENT_DB};

/// rc110: `OPENHL_ACOUSTICS_LEAK_DB` (dB, below 0 to turn it on; 0 = HL's behaviour).
pub fn leak_db() -> f32 {
    static DB: OnceLock<f32> = OnceLock::new();
    *DB.get_or_init(|| std::env::var("OPENHL_ACOUSTICS_LEAK_DB").ok().and_then(|v| v.trim().parse::<f32>().ok()).filter(|v| v.is_finite() && *v < 0.0).map_or(0.0, |v| v.max(-100.0)))
}

/// `OPENHL_ACOUSTICS=0`: no room propagation (one-shots: the one-ray occlusion; emitters: the
/// fixed through-wall offset; voice: the wall count), as rc108.
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_ACOUSTICS").is_ok_and(|v| v.trim() == "0"))
}

/// `OPENHL_SFX_LOG=1`.
pub fn log_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("OPENHL_SFX_LOG").is_ok_and(|v| v == "1"))
}

static GRAPH: OnceLock<Graph> = OnceLock::new();
/// The listener is in the Overland's frame (else in the separate world [`WORLD`] names).
static OVERLAND: AtomicBool = AtomicBool::new(true);
/// rc111: the separate world (dungeon) the listener is in, and its graph once built: HL's rooms
/// and portals of that world's own maps, in its frame (origin 0). A `None` graph: HL gives it
/// fewer than two rooms (most dungeons: one room over everything, no portals) or HL's rooms are
/// not loaded yet; the callers keep their previous rules there.
static WORLD: Mutex<Option<(String, Option<&'static Graph>)>> = Mutex::new(None);
/// rc111: every separate world's graph built so far (a few KB each, kept for the process).
static WORLDS: Mutex<Option<HashMap<String, Option<&'static Graph>>>> = Mutex::new(None);

/// The graph of the listener's world, if any.
pub fn graph() -> Option<&'static Graph> {
    if OVERLAND.load(Ordering::Relaxed) {
        return GRAPH.get();
    }
    WORLD.lock().unwrap().as_ref().and_then(|w| w.1)
}

/// rc111: the listener is in separate world `key` (`None`: the Overland). Builds that world's
/// graph the first time HL's rooms are loaded.
pub fn set_world(key: Option<&str>) {
    OVERLAND.store(key.is_none(), Ordering::Relaxed);
    let Some(key) = key else { return };
    let mut w = WORLD.lock().unwrap();
    if w.as_ref().is_some_and(|(k, _)| k == key) && WORLDS.lock().unwrap().as_ref().is_some_and(|m| m.contains_key(key)) {
        return;
    }
    let g = world_graph(key);
    *w = Some((key.to_owned(), g));
}

/// rc111: separate world `key`'s graph (built once HL's rooms are loaded; `None` for good when
/// the world's own maps hold fewer than two of HL's rooms).
fn world_graph(key: &str) -> Option<&'static Graph> {
    let mut all = WORLDS.lock().unwrap();
    let all = all.get_or_insert_with(HashMap::new);
    if let Some(g) = all.get(key) {
        return *g;
    }
    let (data, rt) = super::reverb::shared_rt()?;
    let g = hlassets::acoustics::separate_world_levels(rt, key).and_then(|levels| {
        let (rooms, portals) = hlassets::acoustics::of_levels(&data.rooms, &data.portals, &levels);
        let mut g = Graph::new(&rooms, &portals, data.envs.as_ref(), [0.0; 3]);
        info!(
            "sfx: room acoustics in {key}: {} Wwise rooms, {} portals{}",
            g.room_count(),
            g.portal_count(),
            if g.room_count() < 2 { " (fewer than two rooms: the previous rules there)" } else { "" }
        );
        g.leak_db = leak_db();
        (g.room_count() >= 2).then(|| &*Box::leak(Box::new(g)))
    });
    all.insert(key.to_owned(), g);
    g
}

/// rc110: doors known only from the server (a headless bot has no objects module): (key, Bevy
/// position, 0 shut .. 1 open), read by [`drive`].
static NET_DOORS: Mutex<Vec<(u64, Vec3, f32)>> = Mutex::new(Vec::new());

pub fn set_net_doors(doors: Vec<(u64, Vec3, f32)>) {
    *NET_DOORS.lock().unwrap() = doors;
}

/// What reaches a listener at `listener` from a source at `source` (Bevy space). `None`: off
/// (`OPENHL_ACOUSTICS=0`), HL's rooms not loaded yet, or a separate world HL gives no rooms.
pub fn hear(listener: Vec3, source: Vec3) -> Option<Heard> {
    if !enabled() {
        return None;
    }
    graph().map(|g| g.hear(listener, source))
}

/// One `OPENHL_SFX_LOG` line: listener room, source room, path, gain, low-pass.
pub fn describe(h: &Heard) -> String {
    match graph() {
        Some(g) => hlassets::acoustics::describe_in(g, h),
        None => format!("{h:?}"),
    }
}

/// rc110: a source the rooms put behind a wall is heard directly after all: within
/// [`SEEN_DIRECT_M`], `clear` (no world collider on the straight line, the caller's ray) and no
/// shut portal on the line.
pub fn in_plain_view(h: &Heard, listener: Vec3, source: Vec3, clear: impl FnOnce() -> bool) -> bool {
    h.through_wall() && listener.distance(source) < SEEN_DIRECT_M && graph().is_some_and(|g| !g.shut_between_ue(g.to_ue(listener), g.to_ue(source))) && clear()
}

/// rc110: [`Graph::probe`] on the loaded graph (`None`: off or not loaded).
pub fn probe(ear: Vec3, r: f32, sees: impl Fn(Vec3, Vec3) -> bool) -> Option<Vec<String>> {
    if !enabled() {
        return None;
    }
    graph().map(|g| g.probe(ear, r, sees))
}

/// rc110 (1 Hz, where avian runs): judges each empty doorway HL starts shut within
/// [`DOORWAY_JUDGE_M`] of the local player (where our world's collision is complete), again each
/// second while it stays that near: once a ray down from its centre meets the floor within 4 m,
/// if two rays across the opening (1.0 and 1.6 m above that floor, along its front / back axis)
/// both meet something it stays shut (a sealed puzzle door, a portrait, glass), else it opens:
/// what a player can walk through, sound goes through. Characters standing in it are ignored.
/// Never judged (far away): shut, as HL starts it.
pub fn check_doorways(
    time: Res<Time<Real>>,
    spatial: avian3d::prelude::SpatialQuery,
    chars: Query<Entity, With<shared::Character>>,
    me: Query<&GlobalTransform, With<crate::camera::LocalPlayer>>,
    mut next: Local<f32>,
) {
    if !enabled() {
        return;
    }
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 1.0;
    let Some(g) = graph() else { return };
    let Some(at) = me.iter().next().map(GlobalTransform::translation) else { return };
    let filter = avian3d::prelude::SpatialQueryFilter::from_excluded_entities(chars.iter());
    for (i, c, axis, half_m) in g.empty_doorways().into_iter().filter(|d| d.1.distance(at) <= DOORWAY_JUDGE_M) {
        let Some(floor) = spatial.cast_ray(c + Vec3::Y * 0.5, Dir3::NEG_Y, 4.5, true, &filter) else { continue };
        let floor_y = c.y + 0.5 - floor.distance;
        let Ok(dir) = Dir3::new(axis) else { continue };
        let reach = half_m + 0.6;
        let blocked = [1.0, 1.6].iter().all(|h| {
            let from = Vec3::new(c.x, floor_y + h, c.z) - *dir * reach;
            spatial.cast_ray(from, dir, reach * 2.0, true, &filter).is_some()
        });
        if g.set_walkable(i, !blocked) != Some(!blocked) {
            info!("acoustics: {} {}", g.portal_label(i), if blocked { "shut: something blocks the doorway in our world" } else { "open: nothing blocks the doorway in our world" });
        }
    }
}

/// rc110: empty doorways are judged within this distance of the local player (m).
const DOORWAY_JUDGE_M: f32 = 25.0;

#[derive(Default)]
pub struct DriveState {
    next: f32,
    /// Door (entity bits, or a server door's key) -> the portals it stands in.
    doors: HashMap<u64, Vec<u32>>,
    /// rc111: the graph those links are for (they are cleared on a world change).
    linked_for: usize,
}

/// 4 Hz: builds the graph once HL's rooms are loaded ([`super::reverb`]), follows the world, and
/// opens / closes door portals with their doors' swing.
pub fn drive(
    time: Res<Time<Real>>,
    world: Option<Res<crate::dungeons::travel::CurrentWorld>>,
    doors: Query<(Entity, &GlobalTransform, &crate::objects::behave::Door)>,
    mut st: Local<DriveState>,
) {
    if !enabled() {
        return;
    }
    let now = time.elapsed_secs();
    if now < st.next {
        return;
    }
    st.next = now + 0.25;
    match world.as_deref() {
        Some(crate::dungeons::travel::CurrentWorld::Dungeon(k)) => set_world(Some(k)),
        Some(crate::dungeons::travel::CurrentWorld::Overland) => set_world(None),
        None => {
            // A headless bot sets its world itself (`set_world`); a world whose rooms were not
            // loaded yet is retried here.
            let pending = WORLD.lock().unwrap().as_ref().filter(|w| w.1.is_none()).map(|w| w.0.clone());
            if !OVERLAND.load(Ordering::Relaxed)
                && let Some(k) = pending
            {
                set_world(Some(&k));
            }
        }
    }
    if GRAPH.get().is_none()
        && let Some((data, origin)) = super::reverb::shared()
    {
        let mut g = Graph::new(&data.rooms, &data.portals, data.envs.as_ref(), origin);
        g.leak_db = leak_db();
        let (hl_shut, with_door) = g.shut_counts();
        info!(
            "sfx: room acoustics: {} Wwise rooms, {} portals ({hl_shut} shut at start by HL: {with_door} with a door follow it, {} empty doorways open where our world lets a player through), HL curves {}, next-door leak {}",
            g.room_count(),
            g.portal_count(),
            hl_shut - with_door,
            data.envs.is_some(),
            if g.leak_db < 0.0 { format!("{:.0} dB", g.leak_db) } else { "off".into() }
        );
        if log_enabled() {
            for (i, label) in g.empty_shut() {
                info!("acoustics: portal {i} {label} shut at start with no door: judged against the collision");
            }
        }
        let _ = GRAPH.set(g);
    }
    let Some(g) = graph() else { return };
    let key = g as *const Graph as usize;
    if st.linked_for != key {
        st.doors.clear();
        st.linked_for = key;
    }
    // Doors: each portal with a door is as open as its leaf; the rest keep their InitialState.
    let mut linked: Vec<(u32, f32)> = vec![];
    let net = NET_DOORS.lock().unwrap().clone();
    let live: std::collections::HashSet<u64> = doors.iter().map(|(e, ..)| e.to_bits()).chain(net.iter().map(|d| d.0)).collect();
    st.doors.retain(|k, _| live.contains(k));
    let all = doors.iter().map(|(e, tf, door)| (e.to_bits(), tf.translation(), door.alpha())).chain(net);
    for (k, at, alpha) in all {
        let ps = st.doors.entry(k).or_insert_with(|| g.portals_at_door(g.to_ue(at)));
        linked.extend(ps.iter().map(|&p| (p, alpha)));
    }
    // rc110: the new state is built whole and swapped in at once (`Graph::set_state`): `hear`
    // runs on other threads (voice chat).
    let mut by_portal: HashMap<u32, f32> = HashMap::new();
    for (p, a) in linked {
        let v = by_portal.entry(p).or_insert(0.0);
        *v = v.max(a);
    }
    let before = g.set_state(&by_portal);
    if log_enabled() {
        for (&p, &a) in &by_portal {
            if before.get(p as usize).is_some_and(|b| (b - a).abs() > 0.5) {
                info!("acoustics: {} {} by its door", g.portal_label(p), if a > 0.5 { "opened" } else { "closed" });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drive_initialises() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_systems(Update, drive);
        app.update();
    }

    #[test]
    fn check_doorways_initialises() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, TransformPlugin, AssetPlugin::default(), avian3d::prelude::PhysicsPlugins::default())).init_asset::<Mesh>().add_systems(Update, check_doorways);
        app.update();
    }
}
