//! rc89 fast joins (docs/design/transitions.md "Joining"): a joining player's ground first.
//!
//! - **Resident from boot**: the default spawn and the four common rooms are standing
//!   [`WarmFocus`] foci (built after every player's ring, never unloaded), and `/v1/health` turns
//!   ready only once the ground under each is in ([`prewarm_ready`], capped at
//!   [`tuning::PREWARM_MAX_S`]): a realm that has just woken says it is up when a new character or
//!   a common-room return can be placed at once.
//! - **Urgent**: a joined player not placed yet, and a body held at a teleport / rescue pin, is an
//!   [`UrgentFocus`]: its place radius goes to the front of the collision loader and spawn order,
//!   ahead of other players' rings and the warm-ups ([`sync_urgent`]).
//! - **Prefetch at the connect token**: `/v1/connect` names the character, so its saved ground
//!   starts loading then, before the UDP connect and the Hello ([`note_connect`],
//!   [`prefetch_foci`]).

use std::sync::Mutex;

use avian3d::prelude::Position;
use bevy::prelude::*;
use shared::worldcol::{CollisionFocus, UrgentFocus, WarmFocus, WorldCollision};

use crate::ServerPlayer;

pub mod tuning {
    shared::tunables! {
        prefix = "joinwarm";
        /// rc89: `/v1/health` turns ready once the ground under the default spawn and the four
        /// common rooms is loaded, or after this long (s) since the netcode server started,
        /// whichever is first. 0 = ready at once (before rc89).
        #[prop(unit = "s", min = 0.0, max = 600.0)]
        pub static PREWARM_MAX_S: f32 = 120.0;
        /// rc89: a connect token starts loading the character's saved ground; that focus lives this
        /// long (s) unless the character is placed near it first.
        #[prop(unit = "s", min = 5.0, max = 600.0)]
        pub static PREFETCH_TTL_S: f32 = 90.0;
    }
}
use tuning::{PREFETCH_TTL_S, PREWARM_MAX_S};

/// HL's common-room Floo flames: kept loaded from boot.
pub const COMMON_ROOMS: [&str; 4] = ["FT_HW_GryffindorCommonRoom", "FT_HW_HufflepuffCommonRoom", "FT_HW_RavenclawCommonRoom", "FT_HW_SlytherinCommonRoom"];

/// The standing pre-warm points (name, feet) and the health gate's progress.
#[derive(Resource, Default)]
pub struct Prewarm {
    pub points: Vec<(String, Vec3)>,
    started: Option<f32>,
    pub done: bool,
    next_log: f32,
}

impl Prewarm {
    pub fn new(spawn: Vec3) -> Self {
        Prewarm { points: vec![("spawn".into(), spawn)], ..Default::default() }
    }
}

/// Whether the boot warm-up lets `/v1/health` turn ready: every point's ground is in, or the cap
/// (`max_s`, 0 = no wait) has passed.
pub fn prewarm_ready(points: &[(String, Vec3)], ground_ready: impl Fn(Vec3) -> bool, waited: f32, max_s: f32) -> bool {
    max_s <= 0.0 || waited >= max_s || points.iter().all(|(_, p)| ground_ready(*p))
}

/// The health gate's step (`mark_ready`): true once the warm-up allows ready. Logs progress every
/// 10 s and the time it took.
pub fn gate(pre: &mut Prewarm, wc: Option<&WorldCollision>, now: f32) -> bool {
    if pre.done {
        return true;
    }
    let started = *pre.started.get_or_insert(now);
    let waited = now - started;
    let Some(wc) = wc else {
        pre.done = true;
        return true;
    };
    let max = PREWARM_MAX_S.get();
    if prewarm_ready(&pre.points, |p| wc.ground_ready(p), waited, max) {
        pre.done = true;
        let all = pre.points.iter().all(|(_, p)| wc.ground_ready(*p));
        let names: Vec<&str> = pre.points.iter().map(|(n, _)| n.as_str()).collect();
        if all {
            info!("joinwarm: ground in under {} ({:.1} s after the netcode server started)", names.join(", "), waited);
        } else {
            let missing: Vec<&str> = pre.points.iter().filter(|(_, p)| !wc.ground_ready(*p)).map(|(n, _)| n.as_str()).collect();
            warn!("joinwarm: going ready after {waited:.0} s without the ground under {} (joinwarm.PREWARM_MAX_S)", missing.join(", "));
        }
        return true;
    }
    if now >= pre.next_log {
        pre.next_log = now + 10.0;
        let (ready, loading, _) = wc.summary();
        let missing: Vec<String> = pre.points.iter().filter(|(_, p)| !wc.ground_ready(*p)).map(|(n, p)| format!("{n} ({})", wc.ground_pending(*p).len())).collect();
        info!("joinwarm: /v1/health waits for the ground under {} ({ready} regions ready, {loading} loading; {waited:.0} s)", missing.join(", "));
    }
    false
}

/// Startup: the common rooms join the spawn as standing warm foci (the spawn's own focus is spawned
/// with the world, `main`).
pub fn spawn_warm_foci(mut commands: Commands, floo: Option<Res<crate::floo::FlooPoints>>, wc: Option<Res<WorldCollision>>, mut pre: ResMut<Prewarm>) {
    if wc.is_none() {
        return;
    }
    let Some(floo) = floo else { return };
    for name in COMMON_ROOMS {
        let Some(p) = floo.0.iter().find(|p| p.name == name) else { continue };
        commands.spawn((Name::new(format!("Warm {name}")), CollisionFocus, WarmFocus, Transform::from_translation(p.pos), GlobalTransform::from_translation(p.pos)));
        pre.points.push((name.trim_start_matches("FT_HW_").to_owned(), p.pos));
    }
    info!("joinwarm: kept loaded from boot: {}", pre.points.iter().map(|(n, p)| format!("{n} ({:.0}, {:.0}, {:.0})", p.x, p.y, p.z)).collect::<Vec<_>>().join(", "));
}

/// Players waiting on ground are urgent foci: not placed yet, or held at a teleport / rescue / Floo
/// / dungeon pin.
type UrgentQuery<'a> = (Entity, &'a ServerPlayer, Has<UrgentFocus>, Has<crate::transit::TpHold>, Has<crate::floo::FlooHold>, Has<crate::dungeons::DungeonHold>);

pub fn sync_urgent(mut commands: Commands, q: Query<UrgentQuery>) {
    for (e, sp, urgent, tp, floo, dungeon) in &q {
        let want = !sp.placed || tp || floo || dungeon;
        if want != urgent {
            if want {
                commands.entity(e).try_insert(UrgentFocus);
            } else {
                commands.entity(e).try_remove::<UrgentFocus>();
            }
        }
    }
}

/// Saved Overland feet of characters that just got a connect token (from the auth thread).
static PREFETCH: Mutex<Vec<Vec3>> = Mutex::new(Vec::new());

/// Most prefetch foci at once (a token storm can't make the loader chase hundreds of points).
const PREFETCH_MAX: usize = 16;

/// `/v1/connect` issued a token for a character whose save says it stands at `feet` in `world`:
/// its ground starts loading now ([`prefetch_foci`]). Overland saves only (a dungeon is built at
/// the join), and not for a knocked-out save (it wakes in the infirmary, kept loaded).
pub fn note_connect(world: &str, feet: [f32; 3], hp: f32) {
    let p = Vec3::from_array(feet);
    if world != "overland" || !p.is_finite() || hp <= 0.0 {
        return;
    }
    let mut q = PREFETCH.lock().unwrap_or_else(|e| e.into_inner());
    if q.len() < PREFETCH_MAX {
        q.push(p);
    }
}

/// A prefetch focus and when it lapses.
#[derive(Component)]
pub struct PrefetchFocus {
    until: f32,
}

/// Spawns a focus per prefetched point; drops it once a placed player stands near it, or after
/// [`PREFETCH_TTL_S`].
pub fn prefetch_foci(mut commands: Commands, time: Res<Time>, wc: Option<Res<WorldCollision>>, foci: Query<(Entity, &Transform, &PrefetchFocus)>, players: Query<(&ServerPlayer, &Position)>) {
    let now = time.elapsed_secs();
    let new = std::mem::take(&mut *PREFETCH.lock().unwrap_or_else(|e| e.into_inner()));
    let mut live = foci.iter().count();
    for p in new {
        if wc.is_none() || live >= PREFETCH_MAX {
            continue;
        }
        live += 1;
        info!("joinwarm: connect token: loading the ground at ({:.1}, {:.1}, {:.1}) before the join", p.x, p.y, p.z);
        commands.spawn((Name::new("PrefetchFocus"), CollisionFocus, UrgentFocus, PrefetchFocus { until: now + PREFETCH_TTL_S.get() }, Transform::from_translation(p), GlobalTransform::from_translation(p)));
    }
    for (e, tf, f) in &foci {
        let taken = players.iter().any(|(sp, pos)| sp.placed && pos.0.distance(tf.translation) < 15.0);
        if taken || now >= f.until {
            commands.entity(e).try_despawn();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn health_waits_for_every_warm_point_up_to_the_cap() {
        let pts = vec![("spawn".to_owned(), Vec3::ZERO), ("Hufflepuff".to_owned(), Vec3::new(93.0, -7.5, -49.0))];
        let only_spawn = |p: Vec3| p == Vec3::ZERO;
        assert!(!prewarm_ready(&pts, only_spawn, 10.0, 120.0), "a common room still loading");
        assert!(prewarm_ready(&pts, |_| true, 10.0, 120.0));
        assert!(prewarm_ready(&pts, only_spawn, 120.0, 120.0), "the cap");
        assert!(prewarm_ready(&pts, |_| false, 0.0, 0.0), "0 = no wait (before rc89)");
    }

    #[test]
    fn connect_prefetch_takes_overland_saves_only() {
        PREFETCH.lock().unwrap().clear();
        note_connect("overland", [1.0, 2.0, 3.0], 50.0);
        note_connect("dungeon:Cairn_Dungeon_8", [1.0, 2.0, 3.0], 50.0);
        note_connect("overland", [1.0, 2.0, 3.0], 0.0);
        note_connect("overland", [f32::NAN, 0.0, 0.0], 50.0);
        assert_eq!(*PREFETCH.lock().unwrap(), vec![Vec3::new(1.0, 2.0, 3.0)]);
        for _ in 0..40 {
            note_connect("overland", [0.0; 3], 1.0);
        }
        assert_eq!(PREFETCH.lock().unwrap().len(), PREFETCH_MAX, "capped");
        PREFETCH.lock().unwrap().clear();
    }

    /// The urgent sync and the prefetch foci initialise and run in a World: an unplaced player is
    /// urgent, a placed one is not; a prefetch focus spawns, and goes once its player is placed near.
    #[test]
    fn urgent_and_prefetch_systems_run_in_world() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_systems(Update, (sync_urgent, prefetch_foci));
        let sp = |placed| ServerPlayer { link: Entity::PLACEHOLDER, peer: lightyear::prelude::PeerId::Netcode(77), placed, spawned_at: 0.0, cell: None };
        let waiting = app.world_mut().spawn((sp(false), Position(Vec3::new(5.0, 0.0, 5.0)))).id();
        let placed = app.world_mut().spawn((sp(true), Position(Vec3::ZERO), UrgentFocus)).id();
        app.update();
        assert!(app.world().get::<UrgentFocus>(waiting).is_some());
        assert!(app.world().get::<UrgentFocus>(placed).is_none());
        // No world collision: prefetches are dropped (nothing to load).
        PREFETCH.lock().unwrap().clear();
        note_connect("overland", [5.0, 0.0, 5.0], 10.0);
        app.update();
        let n = app.world_mut().query::<&PrefetchFocus>().iter(app.world()).count();
        assert_eq!(n, 0, "no WorldCollision: no prefetch focus");
    }
}
