//! `/status` (server hardening, 2026-10-30): one operator view of a running server: uptime,
//! players against the cap (and parked bodies), the simulation's pace, total traffic, the world
//! collision stream, the store's size and backups, and the validation ledger.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::Mutex,
};

use bevy::prelude::*;
use lightyear::prelude::server::ClientOf;
use shared::{
    net::{LinkTraffic, PlayerName},
    worldcol::WorldCollision,
};

use crate::{ServerPlayer, perf::PerfSnapshot, session::Parked};

static QUEUE: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The console's `/status` (queued; answered by [`answer`] the same frame or the next).
pub fn push_command(line: String) {
    QUEUE.lock().unwrap_or_else(|e| e.into_inner()).push(line);
}

/// Where the store and its backups live (`None`: `--no-db`).
#[derive(Resource, Clone, Debug, Default)]
pub struct StoreInfo {
    /// "dev mode" / "local accounts" / "OpenHL accounts".
    pub mode: &'static str,
    pub db: Option<PathBuf>,
    pub backups: PathBuf,
    /// A Postgres store's backups (`persist.db_backups`); `None`: file backups in `backups`.
    pub db_backups: Option<String>,
}

/// Total traffic over the last 5 s sample (all links).
#[derive(Resource, Clone, Copy, Debug, Default)]
pub struct NetTotals {
    pub in_kbs: f32,
    pub out_kbs: f32,
    pub links: usize,
}

pub struct StatusPlugin;

impl Plugin for StatusPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<NetTotals>().init_resource::<StoreInfo>().add_systems(Update, (sample_traffic, answer));
    }
}

/// Every 5 s: bytes in/out per second summed over every link (per-link deltas, so a link that
/// leaves doesn't read as negative traffic).
fn sample_traffic(time: Res<Time<Real>>, mut next: Local<f32>, mut last: Local<(f32, HashMap<Entity, (u64, u64)>)>, mut totals: ResMut<NetTotals>, links: Query<(Entity, &LinkTraffic), With<ClientOf>>) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 5.0;
    let dt = (now - last.0).max(0.001);
    let (mut din, mut dout) = (0u64, 0u64);
    let mut seen = HashMap::new();
    for (e, t) in &links {
        let (pi, po) = last.1.get(&e).copied().unwrap_or((t.bytes_in, t.bytes_out));
        din += t.bytes_in.saturating_sub(pi);
        dout += t.bytes_out.saturating_sub(po);
        seen.insert(e, (t.bytes_in, t.bytes_out));
    }
    *totals = NetTotals { in_kbs: din as f32 / dt / 1024.0, out_kbs: dout as f32 / dt / 1024.0, links: seen.len() };
    *last = (now, seen);
}

/// `/status`.
fn answer(
    time: Res<Time<Real>>,
    perf: Res<PerfSnapshot>,
    net: Res<NetTotals>,
    store: Res<StoreInfo>,
    wc: Option<Res<WorldCollision>>,
    panics: Option<Res<crate::crash::PanicLog>>,
    players: Query<(&PlayerName, Has<Parked>, Option<&crate::persist::Persisted>), With<ServerPlayer>>,
) {
    let lines: Vec<String> = std::mem::take(&mut *QUEUE.lock().unwrap_or_else(|e| e.into_inner()));
    if lines.is_empty() {
        return;
    }
    let up = time.elapsed_secs() as u64;
    let (n, parked) = players.iter().fold((0, 0), |(n, p), (_, pk, _)| (n + 1, p + pk as usize));
    let cap = crate::server_tuning::MAX_PLAYERS.get();
    let mut out = vec![format!("status: up {}h{:02}m{:02}s | {} {}", up / 3600, up / 60 % 60, up % 60, shared::version::describe(shared::net::PROTOCOL_ID), store.mode)];
    out.push(format!(
        "  players {}/{cap}{} | sim {:.1} ticks/s, {:.0} frames/s, frame mean {:.2} ms p99 {:.2} ms, load {:.0} %",
        n - parked,
        if parked > 0 { format!(" (+{parked} parked)") } else { String::new() },
        perf.ticks_s,
        perf.frames_s,
        perf.busy_mean_ms,
        perf.busy_p99_ms,
        perf.load_pct
    ));
    let per = if net.links > 0 { format!(", {:.1} / {:.1} KB/s per link", net.out_kbs / net.links as f32, net.in_kbs / net.links as f32) } else { String::new() };
    out.push(format!("  traffic: out {:.1} KB/s, in {:.1} KB/s over {} link(s){per}", net.out_kbs, net.in_kbs, net.links));
    if let Some(wc) = &wc {
        let (ready, loading, colliders) = wc.summary();
        out.push(format!("  world: {ready} regions ready, {loading} loading, {colliders} colliders"));
    }
    match &store.db {
        Some(db) if store.db_backups.is_some() => {
            out.push(format!("  store: {} | backups: {}", crate::store::location(db), store.db_backups.as_deref().unwrap_or_default()));
        }
        Some(db) => {
            let (size, wal) = crate::store::check::file_sizes(db);
            let copies = crate::store::check::backups_in(&store.backups);
            let newest = copies.last().and_then(|(t, _)| t.elapsed().ok()).map_or("none".to_owned(), |d| format!("newest {:.1} h old", d.as_secs_f64() / 3600.0));
            out.push(format!(
                "  store: {} ({}, WAL {}) | backups: {} in {} ({newest})",
                crate::store::location(db),
                size.map_or("?".to_owned(), crate::store::check::mib),
                wal.map_or("0".to_owned(), crate::store::check::mib),
                copies.len(),
                store.backups.display()
            ));
        }
        None => out.push("  store: off (--no-db)".into()),
    }
    // Players let in with an OpenHL network ban (allowed, or `auth.reject_banned` off): only the flag and its reason.
    let flagged: Vec<String> = players.iter().filter_map(|(name, _, p)| crate::moderation::network_ban(p?.account_id).map(|why| format!("{} ({why})", name.0))).collect();
    if !flagged.is_empty() {
        out.push(format!("  OpenHL network bans online: {}", flagged.join(", ")));
    }
    let (events, pairs) = crate::cheats::totals();
    out.push(format!(
        "  cheats: {events} event(s), {pairs} offender/check pair(s) (/cheats for the table) | panics caught: {}",
        panics.map_or(0, |p| p.caught)
    ));
    for l in &out {
        println!("{l}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `/status` and the traffic sampler initialise in a World and answer with no world or store.
    #[test]
    fn status_initialises_and_answers() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).init_resource::<PerfSnapshot>().add_plugins(StatusPlugin);
        app.world_mut().spawn((PlayerName("Ada".into()), ServerPlayer { link: Entity::PLACEHOLDER, peer: lightyear::prelude::PeerId::Netcode(1), placed: true, spawned_at: 0.0, cell: None }, Parked { since: 0.0 }));
        push_command("/status".into());
        app.update();
        assert!(QUEUE.lock().unwrap().is_empty());
    }
}
