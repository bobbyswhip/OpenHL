//! Shared store, phase 3 (docs/design/shared-store.md): the running realm's side of sharing one database with
//! other realms (`store::realm` is the database side).
//!
//! - **Refresh**: every `realm.refresh_s` the realm reads the other realms' change counters (`store_changes`)
//!   and counts a new generation for each topic that moved ([`Refresh::generation`]); the caches watching a topic
//!   (the Exchange book, the commission board, the Relief Funds, house projects, social standings, shared
//!   world state) reload in the background when their generation changes. Only a shared (Postgres) store
//!   polls: a SQLite store has no other realm.
//! - **Leases**: every `realm.lease_renew_s` the realm renews the account lease of everyone in it (parked
//!   bodies included). An account another realm holds now (this realm lost the database for longer than
//!   `realm.lease_s`, and the player joined elsewhere) is frozen and unlinked here at once, so the two never
//!   play on.
//!
//! - **Outages** (phase 6a): while the store can't reach its database the ledgers are closed (money actions
//!   answer `store::LEDGERS_CLOSED`), new joins and the HTTPS login/connect answer 503, and play goes on with
//!   saves held in order. After `realm.outage_stop_s` (or `realm.outage_queue_max` held jobs) the realm saves
//!   what it can and stops with exit 69 (`shutdown::STORE_EXIT`), so systemd starts it again.
//!
//! Escapes: `OPENHL_REALM_REFRESH=0`, `OPENHL_LEASE=0`, `OPENHL_LEASE_GUARD=0` (`store::realm`),
//! `OPENHL_STORE_OUTAGE=0` (`store`).

use std::{
    collections::HashMap,
    sync::{Mutex, mpsc},
};

use bevy::prelude::*;
use lightyear::prelude::{MessageSender, server::ClientOf};
use shared::net::{PlayerName, ReliableChannel, ServerNotice};

use crate::{
    ClientInfo, ServerPlayer,
    persist::Persisted,
    store::{Store, now, realm},
};

/// Per topic, how many times other realms' changes were seen (caches compare it with the last they loaded).
#[derive(Resource, Default, Debug)]
pub struct Refresh {
    gens: HashMap<String, u64>,
    /// (topic, realm) -> the last counter seen.
    seen: HashMap<(String, String), i64>,
    polling: Option<Mutex<mpsc::Receiver<anyhow::Result<Vec<(String, String, i64)>>>>>,
    next: f32,
}

impl Refresh {
    /// The generation of `topic` (0 until another realm changes it).
    pub fn generation(&self, topic: &str) -> u64 {
        self.gens.get(topic).copied().unwrap_or(0)
    }

    /// Takes a poll's counters; returns the topics that moved. The first sight of a counter only records it
    /// (the caches loaded after it at startup).
    pub fn take(&mut self, rows: Vec<(String, String, i64)>, first: bool) -> Vec<String> {
        let mut moved = vec![];
        for (topic, realm, seq) in rows {
            let last = self.seen.insert((topic.clone(), realm), seq);
            if last != Some(seq) && !(first && last.is_none()) && !moved.contains(&topic) {
                moved.push(topic);
            }
        }
        for t in &moved {
            *self.gens.entry(t.clone()).or_default() += 1;
        }
        moved
    }
}

/// Polls the other realms' change counters (a shared store only).
fn poll_changes(time: Res<Time<Real>>, store: Option<Res<Store>>, mut r: ResMut<Refresh>, mut polls: Local<u32>) {
    let Some(store) = store.as_deref().filter(|s| s.shared()) else { return };
    if !realm::refresh_enabled() {
        return;
    }
    if let Some(rx) = r.polling.take() {
        match rx.lock().map(|x| x.try_recv()).unwrap_or(Err(mpsc::TryRecvError::Disconnected)) {
            Err(mpsc::TryRecvError::Empty) => r.polling = Some(rx),
            Ok(Ok(rows)) => {
                let first = *polls == 0;
                *polls += 1;
                let moved = r.take(rows, first);
                if !moved.is_empty() {
                    debug!("realm: other realms changed {}", moved.join(", "));
                }
            }
            other => warn!("realm: polling other realms' changes failed ({:?})", other.err()),
        }
        return;
    }
    let t = time.elapsed_secs();
    if t < r.next {
        return;
    }
    r.next = t + realm::tuning::REFRESH_S.get();
    r.polling = Some(Mutex::new(store.call(|repo| repo.changes())));
}

/// Renews the leases of everyone in this realm; a lease lost to another realm unlinks its player here.
fn renew_leases(
    time: Res<Time<Real>>,
    store: Option<Res<Store>>,
    mut next: Local<f32>,
    mut pending: Local<Option<Mutex<mpsc::Receiver<anyhow::Result<Vec<i64>>>>>>,
    mut commands: Commands,
    mut players: Query<(Entity, &mut Persisted, &ServerPlayer, &PlayerName)>,
    mut links: Query<(&mut ClientInfo, &mut MessageSender<ServerNotice>), With<ClientOf>>,
) {
    let Some(store) = store.as_deref() else { return };
    if !realm::lease_enabled() {
        return;
    }
    if let Some(rx) = pending.take() {
        match rx.lock().map(|x| x.try_recv()).unwrap_or(Err(mpsc::TryRecvError::Disconnected)) {
            Err(mpsc::TryRecvError::Empty) => *pending = Some(rx),
            Ok(Ok(lost)) if !lost.is_empty() => {
                let t = time.elapsed_secs();
                for (e, mut p, sp, name) in &mut players {
                    if p.frozen || !lost.contains(&p.account_id) {
                        continue;
                    }
                    // Nothing more is written from this body: the account plays in another realm now.
                    p.frozen = true;
                    warn!("realm: {}'s account is held by another realm now; unlinked here", name.0);
                    if let Ok((mut info, mut tx)) = links.get_mut(sp.link) {
                        tx.send::<ReliableChannel>(ServerNotice { text: "your account is playing in another realm".into(), kicked: true });
                        info.kick_at = Some(t + 0.3);
                        info.player = None;
                    }
                    commands.entity(e).try_despawn();
                }
            }
            Ok(Ok(_)) => {}
            other => warn!("realm: renewing leases failed ({:?}); retrying next round", other.err()),
        }
        return;
    }
    let t = time.elapsed_secs();
    if *next == 0.0 {
        *next = t + realm::tuning::LEASE_RENEW_S.get();
    }
    if t < *next {
        return;
    }
    *next = t + realm::tuning::LEASE_RENEW_S.get();
    let mut accounts: Vec<i64> = players.iter().filter(|p| !p.1.frozen && p.1.account_id > 0).map(|p| p.1.account_id).collect();
    accounts.sort_unstable();
    accounts.dedup();
    if accounts.is_empty() {
        return;
    }
    *pending = Some(Mutex::new(store.call(move |r| r.renew_leases(&accounts, now()))));
}

/// Phase 6a: should a realm whose database has been unreachable for `down` (with `queued` jobs held) stop now?
pub fn outage_stop(down: Option<std::time::Duration>, queued: usize) -> bool {
    down.is_some_and(|d| d.as_secs_f32() >= realm::tuning::OUTAGE_STOP_S.get() || queued as f32 >= realm::tuning::OUTAGE_QUEUE_MAX.get())
}

/// Phase 6a: logs the ledgers closing and opening, and stops the realm after `realm.outage_stop_s` without its
/// database (the shutdown saves everyone; the store then waits `realm.outage_flush_s` for the database).
fn watch_store(store: Option<Res<Store>>, shutdown: Option<ResMut<crate::shutdown::Shutdown>>, mut was_down: Local<bool>) {
    let Some(store) = store.as_deref() else { return };
    let down = store.down_for();
    match down {
        Some(_) if !*was_down => {
            *was_down = true;
            warn!("realm: the database is unreachable: ledgers closed, new joins refused, play goes on ({} job(s) held)", store.queued());
        }
        None if *was_down => {
            *was_down = false;
            info!("realm: the database is back: ledgers open, joins welcome (outage {} since the start)", store.outages());
        }
        _ => {}
    }
    let Some(mut shutdown) = shutdown else { return };
    if !shutdown.in_progress() && outage_stop(down, store.queued()) {
        let msg = format!(
            "realm: the database has been unreachable for {:.0} s with {} job(s) held; saving what it can and stopping (exit {})",
            down.unwrap_or_default().as_secs_f32(),
            store.queued(),
            crate::shutdown::STORE_EXIT
        );
        error!("{msg}");
        println!("{msg}");
        shutdown.request(shared::net::ServerShutdown { restarting: true, message: String::new() }, AppExit::from_code(crate::shutdown::STORE_EXIT));
    }
}

pub struct RealmSyncPlugin;

impl Plugin for RealmSyncPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<Refresh>().add_systems(Update, (poll_changes, renew_leases, watch_store));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A topic's generation moves only when another realm's counter for it moves (not at the first sight).
    #[test]
    fn generations_follow_other_realms_counters() {
        let mut r = Refresh::default();
        let row = |t: &str, realm: &str, s| (t.to_owned(), realm.to_owned(), s);
        assert!(r.take(vec![row("exchange", "B", 4), row("board", "B", 1)], true).is_empty(), "startup: recorded only");
        assert_eq!(r.generation("exchange"), 0);
        assert_eq!(r.take(vec![row("exchange", "B", 5), row("board", "B", 1)], false), vec!["exchange".to_owned()]);
        assert_eq!((r.generation("exchange"), r.generation("board")), (1, 0));
        // A realm seen for the first time after startup counts as a change.
        assert_eq!(r.take(vec![row("exchange", "B", 5), row("board", "B", 1), row("board", "C", 1)], false), vec!["board".to_owned()]);
        assert_eq!(r.generation("board"), 1);
        assert!(r.take(vec![row("exchange", "B", 5), row("board", "B", 1), row("board", "C", 1)], false).is_empty());
    }

    /// Phase 6a: the realm stops after `realm.outage_stop_s` without its database (300 s), or once
    /// `realm.outage_queue_max` (20000) jobs are held; never while the database answers.
    #[test]
    fn an_outage_stops_the_realm_at_its_limits() {
        use std::time::Duration;
        assert!(!outage_stop(None, 1_000_000), "a long queue while the database answers just drains");
        assert!(!outage_stop(Some(Duration::from_secs(299)), 10));
        assert!(outage_stop(Some(Duration::from_secs(300)), 10));
        assert!(outage_stop(Some(Duration::from_secs(1)), 20_000), "the queue's bound stops it early");
        assert_eq!(crate::shutdown::STORE_EXIT, 69, "distinct from 0, 75 (idle), 101 (panics), 130 (signal)");
    }

    /// The plugin's systems initialise and run together in a World (no store: they do nothing).
    #[test]
    fn realm_sync_systems_initialise() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_plugins(RealmSyncPlugin);
        app.update();
        app.update();
        assert_eq!(app.world().resource::<Refresh>().generation("exchange"), 0);
    }
}
