//! Sessions that survive a dropped link (server hardening, 2026-10-30; docs/release/server-hosting.md
//! "Reconnects").
//!
//! - **Parking.** A player's body outlives its link: when a link drops (a crashed client, a lost
//!   network, a closed window) the body stays in the world for `session.park_secs` with
//!   [`Parked`] on it, standing still (its input is held neutral every tick), still visible and
//!   still hittable (no escaping a fight by pulling the cable), then despawns (the existing
//!   `persist::on_player_removed` saves it). A kicked link's body goes at once.
//! - **Taking it back.** A rejoin of the same character (account + character, or a dev name)
//!   while its body is parked, or while the old link has gone quiet, saves and removes that body
//!   first and then loads the character through the ordinary join (`persist::advance_joins`):
//!   the store's FIFO writer puts the save before the load, and every one-shot join sync
//!   (inventory, progress, school, quests, crafting, loadout, bank, Flying Keys) is sent by the
//!   same code as any join, so nothing per module had to learn a "resume". What does not carry
//!   over: spell cooldowns and an in-flight transit (both restart clean).
//! - **Quiet links.** A link that has sent nothing for `session.idle_after_s` drives its body
//!   with a neutral input (lightyear would otherwise repeat the last one: a client that crashed
//!   mid-run kept running for a minute), and one that stays silent for `session.silence_s` once
//!   its player is in the world is unlinked ("timed out"), so the body parks well before
//!   netcode's 60 s timeout (which stays long for the clients' cold-load stalls).
//!
//! Escapes: `OPENHL_SESSION_RESUME=0` (bodies despawn with their link, a dev name already
//! online joins as `name#2`, as before); `OPENHL_SERVER_SILENCE_S=0` (no silence unlink; the idle
//! input hold stays).

use std::collections::HashMap;

use bevy::prelude::*;
use lightyear::prelude::{Disconnected, Lifetime, Unlink, UnlinkReason, input::native::ActionState, server::ClientOf};
use shared::{
    PlayerInput,
    net::{LinkTraffic, PlayerName},
};

use crate::{ClientInfo, ServerPlayer};

pub mod tuning {
    shared::tunables! {
        prefix = "session";
        /// How long a player's body stays in the world after its link drops, waiting for the
        /// player to reconnect and take it back (0: it goes with the link).
        #[prop(unit = "s", min = 0.0, max = 600.0)]
        pub static PARK_SECS: f32 = 60.0;
        /// A link that has sent nothing for this long drives its body with a neutral input
        /// (standing still) until it is heard from again.
        #[prop(unit = "s", min = 0.5, max = 30.0)]
        pub static IDLE_AFTER_S: f32 = 2.0;
        /// A link that has sent nothing for this long, once its player is in the world, is
        /// unlinked ("timed out") and its body parked (`OPENHL_SERVER_SILENCE_S` overrides; 0: never).
        /// Long enough for a client's cold-load stalls (20-26 s measured).
        #[prop(unit = "s", min = 0.0, max = 120.0)]
        pub static SILENCE_S: f32 = 30.0;
    }
}

/// `OPENHL_SESSION_RESUME=0`: bodies despawn with their link (lightyear `SessionBased`), as before.
pub fn resume_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_SESSION_RESUME").is_ok_and(|v| v.trim() == "0"))
}

/// The lifetime a new player body is controlled with.
pub fn lifetime() -> Lifetime {
    if resume_enabled() { Lifetime::Persistent } else { Lifetime::SessionBased }
}

/// The silence unlink in seconds (0: off).
fn silence_s() -> f32 {
    std::env::var("OPENHL_SERVER_SILENCE_S").ok().and_then(|v| v.trim().parse::<f32>().ok()).unwrap_or_else(|| tuning::SILENCE_S.get()).max(0.0)
}

/// A body whose link dropped, waiting `session.park_secs` for its player.
#[derive(Component, Clone, Copy, Debug)]
pub struct Parked {
    /// Real seconds (server uptime) it was parked at.
    pub since: f32,
}

/// Links that have been quiet for `session.idle_after_s`, with the seconds they've been quiet.
#[derive(Resource, Default, Debug)]
pub struct QuietLinks(pub HashMap<Entity, f32>);

impl QuietLinks {
    /// True when `link` has been quiet at least `secs`.
    pub fn quiet_for(&self, link: Entity, secs: f32) -> bool {
        self.0.get(&link).is_some_and(|q| *q >= secs)
    }
}

pub struct SessionPlugin;

impl Plugin for SessionPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<QuietLinks>()
            .add_observer(park_on_disconnect)
            .add_systems(Update, (watch_links, park_expiry))
            .add_systems(FixedUpdate, hold_neutral.before(shared::net::apply_net_input));
    }
}

/// A link dropped: its body parks (or goes, when it was kicked or the feature is off).
fn park_on_disconnect(
    trigger: On<Add, Disconnected>,
    time: Res<Time<Real>>,
    mut commands: Commands,
    links: Query<&ClientInfo, With<ClientOf>>,
    players: Query<(&PlayerName, &ServerPlayer, Option<&crate::persist::Persisted>)>,
) {
    if !resume_enabled() {
        return;
    }
    let Ok(info) = links.get(trigger.entity) else { return };
    let Some(body) = info.player else { return };
    let Ok((name, sp, persisted)) = players.get(body) else { return };
    if sp.link != trigger.entity {
        return;
    }
    let frozen = persisted.is_some_and(|p| p.frozen);
    if info.kicked || frozen || tuning::PARK_SECS.get() <= 0.0 {
        info!("session: {} left ({}); body removed", name.0, if info.kicked { "kicked" } else if frozen { "replaced" } else { "parking off" });
        commands.entity(body).try_despawn();
    } else {
        info!("session: {} dropped; body parked for {:.0} s", name.0, tuning::PARK_SECS.get());
        commands.entity(body).try_insert(Parked { since: time.elapsed_secs() });
    }
}

/// Parked bodies nobody came back for: despawned (and saved, by `persist::on_player_removed`).
fn park_expiry(time: Res<Time<Real>>, mut commands: Commands, parked: Query<(Entity, &PlayerName, &Parked)>) {
    let now = time.elapsed_secs();
    let limit = tuning::PARK_SECS.get();
    for (e, name, p) in &parked {
        if now - p.since >= limit {
            info!("session: {}'s parked body removed (nobody came back in {limit:.0} s)", name.0);
            commands.entity(e).try_despawn();
        }
    }
}

/// Per link: inbound packet count and the real time it last changed.
#[derive(Default)]
struct Heard {
    packets: u64,
    at: f32,
}

/// 4 Hz: how long each link has been quiet; a placed player's link quiet for `session.silence_s`
/// is unlinked.
fn watch_links(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    mut heard: Local<HashMap<Entity, Heard>>,
    mut quiet: ResMut<QuietLinks>,
    mut commands: Commands,
    mut links: Query<(Entity, &LinkTraffic, &mut ClientInfo), With<ClientOf>>,
    players: Query<&ServerPlayer>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 0.25;
    let (idle, limit) = (tuning::IDLE_AFTER_S.get(), silence_s());
    quiet.0.clear();
    for (link, traffic, mut info) in &mut links {
        let h = heard.entry(link).or_insert(Heard { packets: traffic.packets_in, at: now });
        if traffic.packets_in != h.packets {
            h.packets = traffic.packets_in;
            h.at = now;
        }
        let q = now - h.at;
        if q >= idle {
            quiet.0.insert(link, q);
        }
        let placed = info.player.and_then(|p| players.get(p).ok()).is_some_and(|sp| sp.placed && now - sp.spawned_at > limit);
        if resume_enabled() && limit > 0.0 && q >= limit && placed && info.kick_at.is_none() && !info.timed_out {
            info.timed_out = true;
            warn!("session: {} timed out (nothing received for {q:.0} s); unlinking", info.name.as_deref().unwrap_or("?"));
            commands.trigger(Unlink { entity: link, reason: UnlinkReason::UserRequested(Some("timed out".into())) });
        }
    }
    if heard.len() > links.iter().len() + 64 {
        heard.retain(|e, _| links.contains(*e));
    }
}

/// Every tick: a parked body, or one whose link is quiet, stands still (its facing kept).
fn hold_neutral(quiet: Res<QuietLinks>, mut bodies: Query<(&ServerPlayer, &mut ActionState<PlayerInput>, Has<Parked>)>) {
    if !resume_enabled() {
        return;
    }
    let idle = tuning::IDLE_AFTER_S.get();
    for (sp, mut input, parked) in &mut bodies {
        if parked || quiet.quiet_for(sp.link, idle) {
            let n = input.0.neutral();
            if input.0 != n {
                input.0 = n;
            }
        }
    }
}

/// The parked (or quiet-linked) bodies a rejoining identity may take back: `true` when `body`
/// is parked or its link has been quiet for 3 s or more.
pub fn takeable(parked: bool, link: Entity, quiet: &QuietLinks) -> bool {
    parked || quiet.quiet_for(link, 3.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use avian3d::prelude::Position;
    use bevy::ecs::system::RunSystemOnce;

    /// Parked bodies and bodies of quiet links stand still with their facing kept; a healthy
    /// link's input passes; the expiry despawns a parked body after `session.park_secs`.
    #[test]
    fn parked_and_quiet_bodies_stand_still_and_expire() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).init_resource::<QuietLinks>().add_systems(Update, (hold_neutral, park_expiry, watch_links));
        let moving = PlayerInput { move_dir: Vec2::Y, sprint: true, yaw: 1.2, broom_presses: 3, ..default() };
        let link_ok = app.world_mut().spawn_empty().id();
        let link_quiet = app.world_mut().spawn_empty().id();
        let sp = |link| ServerPlayer { link, peer: lightyear::prelude::PeerId::Netcode(1), placed: true, spawned_at: 0.0, cell: None };
        let healthy = app.world_mut().spawn((PlayerName("A".into()), sp(link_ok), ActionState(moving.clone()), Position::default())).id();
        let quiet_b = app.world_mut().spawn((PlayerName("B".into()), sp(link_quiet), ActionState(moving.clone()), Position::default())).id();
        let parked = app.world_mut().spawn((PlayerName("C".into()), sp(link_ok), ActionState(moving.clone()), Parked { since: -1000.0 }, Position::default())).id();
        app.world_mut().resource_mut::<QuietLinks>().0.insert(link_quiet, 5.0);
        // `watch_links` clears the quiet set at its first run: run the hold directly once.
        app.world_mut().run_system_once(hold_neutral).unwrap();
        let input = |app: &App, e| app.world().get::<ActionState<PlayerInput>>(e).map(|a| a.0.clone());
        assert_eq!(input(&app, healthy), Some(moving.clone()));
        let n = input(&app, quiet_b).unwrap();
        assert_eq!((n.move_dir, n.sprint, n.yaw, n.broom_presses), (Vec2::ZERO, false, 1.2, 3));
        assert_eq!(input(&app, parked).unwrap().move_dir, Vec2::ZERO);
        app.update();
        assert!(app.world().get_entity(parked).is_err(), "expired");
        assert!(app.world().get_entity(healthy).is_ok());
        assert!(takeable(true, link_ok, &QuietLinks::default()));
        let mut q = QuietLinks::default();
        q.0.insert(link_quiet, 3.5);
        assert!(takeable(false, link_quiet, &q) && !takeable(false, link_ok, &q));
    }
}
