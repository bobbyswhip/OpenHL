//! Potions, gathering & magical beasts on the client (docs/design/potions-gathering.md). The
//! server owns everything (`server::gathering`, `server::beasts`); this module shows it and asks
//! for things:
//!
//! - [`GatheringNetPlugin`] (windowed and headless bots): keeps [`CraftView`] (the owner's
//!   [`CraftSync`]: brews, pots, regrowing nodes, known recipes, captured beasts) and the last
//!   [`GatherResult`], logs every reply at `info!` (a bot run's log is the audit trail), and runs
//!   the `craft ...` bot steps ([`PendingCraftBot`]) as the same requests a key press sends.
//! - [`GatheringClientPlugin`] (windowed): the interaction prompt + `E`, the brewing / potting
//!   panel, hiding the nodes regrowing for you, and HL's drink animation + potion sounds for
//!   every player ([`ui`]).
//!
//! UI hooks for HL's real screens (`crate::hlui`, docs/design/hl-ui.md): [`CraftView`] is the
//! data, [`GatherInput`] the one message every screen sends; nothing here assumes our own panel.

#![allow(clippy::too_many_arguments, clippy::type_complexity)]

pub mod hl_screen;
pub mod living;
pub mod turrets;
pub mod ui;
pub mod vivarium_screen;

use avian3d::prelude::Position;
use bevy::prelude::*;
use lightyear::prelude::*;
use shared::{
    gathering::*,
    inventory::{BuyItem, UseItem},
    net::ReliableChannel,
};

use crate::{camera::LocalPlayer, net::NetClient};

/// The owner's crafting state as the server last sent it.
#[derive(Resource, Default, Clone)]
pub struct CraftView {
    pub sync: CraftSync,
    /// Real seconds (this app's clock) when `sync` arrived: countdowns run from here.
    pub synced_at: f32,
    /// The last reply and when it arrived.
    pub last: Option<(GatherResult, f32)>,
}

impl CraftView {
    /// The server's Unix time now (from the last sync + local elapsed time).
    pub fn server_now(&self, real_now: f32) -> i64 {
        self.sync.server_unix + (real_now - self.synced_at).max(0.0) as i64
    }

    /// Seconds until `node` grows back for us (`None`: pickable).
    pub fn node_wait(&self, node: u64, real_now: f32) -> Option<i64> {
        let now = self.server_now(real_now);
        self.sync.cooldowns.iter().find(|(id, _)| *id == node).map(|(_, t)| t - now).filter(|s| *s > 0)
    }

    /// Can we pick `n` now? Not while it regrows for us (allowance ring) and not once a shared
    /// node is picked clean for everyone (economy Stage B, [`HarvestNode::stock`]).
    pub fn node_ready(&self, n: &HarvestNode, real_now: f32) -> bool {
        !n.depleted() && self.node_wait(n.id, real_now).is_none()
    }

    /// Our jobs on `station`.
    pub fn jobs_at(&self, station: u64) -> impl Iterator<Item = &CraftJob> {
        self.sync.jobs.iter().filter(move |j| j.station == station)
    }
}

/// What any screen (ours, or HL's real ones in `crate::hlui`) asks the server for.
#[derive(Message, Clone, Debug)]
pub struct GatherInput(pub GatherAction);

/// `OPENHL_BOT_ROOM_DIRECT=0`: a headless bot's `craft room|fence ...` is queued for the (absent)
/// Vivarium screen, as before RC62 fixes.
fn bot_room_direct() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_BOT_ROOM_DIRECT").is_ok_and(|v| v.trim() == "0"))
}

/// `craft <verb> [args]` bot steps (`net::bot`): no keys or mouse, the same requests.
#[derive(Resource, Default)]
pub struct PendingCraftBot(pub Vec<Vec<String>>);

pub struct GatheringNetPlugin;

impl Plugin for GatheringNetPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<CraftView>()
            .init_resource::<PendingCraftBot>()
            .add_message::<GatherInput>()
            .add_systems(Update, (receive, run_bot_steps, send_inputs).chain().in_set(crate::net::NetSet));
    }
}

/// Windowed: [`GatheringNetPlugin`] + the prompt, panel, node hiding and drink cues.
pub struct GatheringClientPlugin;

impl Plugin for GatheringClientPlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(GatheringNetPlugin).add_plugins(ui::GatheringUiPlugin).add_plugins(living::LivingForagePlugin).add_plugins(turrets::PlantTurretPlugin);
        // HL's own potion station / herbology screens (docs/design/hl-ui.md); `OPENHL_HLUI=0` keeps ours.
        if crate::hlui::enabled() {
            hl_screen::register(app);
            // Economy Stage C: HL's Vivarium screen and the `/room` / `/fence` commands.
            vivarium_screen::register(app);
        }
    }
}

fn receive(time: Res<Time<Real>>, mut view: ResMut<CraftView>, mut syncs: Query<&mut MessageReceiver<CraftSync>, With<NetClient>>, mut results: Query<&mut MessageReceiver<GatherResult>, With<NetClient>>) {
    let now = time.elapsed_secs();
    let latest = syncs.iter_mut().filter_map(|mut rx| rx.receive().last()).last();
    if let Some(s) = latest {
        info!(
            "gathering: sync — {} job(s) {:?}, {} recipe(s) {:?}, {} node(s) regrowing, {} beast(s) {:?}",
            s.jobs.len(),
            s.jobs.iter().map(|j| format!("{:?} {} x{} ready in {} s", j.kind, j.item, j.qty, j.ready_at - s.server_unix)).collect::<Vec<_>>(),
            s.recipes.len(),
            s.recipes.iter().map(|r| &r.potion).collect::<Vec<_>>(),
            s.cooldowns.len(),
            s.beasts.len(),
            s.beasts.iter().map(|b| format!("{} (by-products in {} s)", b.species, b.byproduct_at - s.server_unix)).collect::<Vec<_>>()
        );
        view.sync = s;
        view.synced_at = now;
    }
    for r in results.iter_mut().flat_map(|mut rx| rx.receive().collect::<Vec<_>>()) {
        info!("gathering: {} {} — {} (gained {:?}, spent {:?})", r.action, if r.ok { "ok" } else { "refused" }, r.text, r.gained, r.lost);
        view.last = Some((r, now));
    }
}

fn send_inputs(
    time: Res<Time<Real>>,
    view: Res<CraftView>,
    mut asked: Local<f32>,
    mut inputs: MessageReader<GatherInput>,
    mut client: Query<&mut MessageSender<GatherRequest>, (With<NetClient>, With<Connected>)>,
) {
    let Ok(mut tx) = client.single_mut() else {
        inputs.clear();
        return;
    };
    // The server's join-time sync can arrive while this client is still loading (unread messages
    // are dropped then): ask until one lands.
    let now = time.elapsed_secs();
    if view.sync.server_unix == 0 && now - *asked > 3.0 {
        *asked = now;
        tx.send::<ReliableChannel>(GatherRequest(GatherAction::Sync));
    }
    for GatherInput(a) in inputs.read() {
        debug!("gathering: request {a:?}");
        tx.send::<ReliableChannel>(GatherRequest(a.clone()));
    }
}

/// Body position of the local player.
fn me(players: &Query<&Position, With<LocalPlayer>>) -> Option<Vec3> {
    players.iter().next().map(|p| p.0)
}

/// `craft harvest [item]`, `brew <potion>`, `collect`, `plant <seed>`, `harvestplant`,
/// `capture [species]`, `byproducts`, `sync`, `buy <vendor> <item>`, `drink <item>`, `status`,
/// `openstation` / `openpots` / `closestation` (windowed: the station screen). Economy Stage C:
/// `fertilise`, `plotplant <seed>`, `plotharvest`, `plotfertilise`, `openplot`, `vivarium` / `closevivarium`
/// (windowed), and `room ...` / `fence ...` (the chat commands, `vivarium_screen::parse`).
fn run_bot_steps(
    mut pending: ResMut<PendingCraftBot>,
    time: Res<Time<Real>>,
    view: Res<CraftView>,
    players: Query<&Position, With<LocalPlayer>>,
    nodes: Query<&HarvestNode>,
    stations: Query<&CraftStation>,
    beasts: Query<(&Beast, &Position)>,
    mut out: MessageWriter<GatherInput>,
    mut client: Query<(&mut MessageSender<BuyItem>, &mut MessageSender<UseItem>), (With<NetClient>, With<Connected>)>,
    mut panel: Option<ResMut<ui::CraftPanel>>,
    viv: Option<Res<vivarium_screen::VivariumScreen>>,
) {
    if pending.0.is_empty() {
        return;
    }
    let Some(at) = me(&players) else { return };
    let now = time.elapsed_secs();
    for w in std::mem::take(&mut pending.0) {
        let arg = |i: usize| w.get(i).cloned().unwrap_or_default();
        let nearest_station = |kind: StationKind| stations.iter().filter(|s| s.kind == kind).min_by(|a, b| a.pos.distance(at).total_cmp(&b.pos.distance(at)));
        match w.first().map(String::as_str) {
            Some("harvest") => {
                let want = arg(1);
                let n = nodes.iter().filter(|n| want.is_empty() || n.item.eq_ignore_ascii_case(&want)).filter(|n| view.node_ready(n, now)).min_by(|a, b| a.pos.distance(at).total_cmp(&b.pos.distance(at)));
                match n {
                    Some(n) => {
                        info!("bot craft: harvest {} at {:.1} m", n.item, n.pos.distance(at - Vec3::Y * shared::movement::FLOAT_HEIGHT));
                        out.write(GatherInput(GatherAction::Harvest { node: n.id }));
                    }
                    None => warn!("bot craft: no {} harvest node in view ({} nodes replicated)", if want.is_empty() { "pickable" } else { &want }, nodes.iter().count()),
                }
            }
            Some(v @ ("brew" | "collect")) => match nearest_station(StationKind::Brewing) {
                Some(s) => {
                    info!("bot craft: {v} at the potion station {:.1} m away", s.pos.distance(at));
                    out.write(GatherInput(if v == "brew" { GatherAction::Brew { station: s.id, potion: arg(1) } } else { GatherAction::Collect { station: s.id } }));
                }
                None => warn!("bot craft: no potion station replicated"),
            },
            Some(v @ ("plant" | "harvestplant")) => match nearest_station(StationKind::Potting) {
                Some(s) => {
                    info!("bot craft: {v} at the potting table {:.1} m away", s.pos.distance(at));
                    out.write(GatherInput(if v == "plant" { GatherAction::Plant { station: s.id, seed: arg(1) } } else { GatherAction::HarvestPlant { station: s.id } }));
                }
                None => warn!("bot craft: no potting table replicated"),
            },
            Some("capture") => {
                let want = arg(1);
                let b = beasts.iter().filter(|(b, _)| want.is_empty() || b.species.eq_ignore_ascii_case(&want)).min_by(|a, b| a.1.0.distance(at).total_cmp(&b.1.0.distance(at)));
                match b {
                    Some((b, p)) => {
                        info!("bot craft: capture the {} {:.1} m away", b.species, p.0.distance(at));
                        out.write(GatherInput(GatherAction::Capture { beast: b.id }));
                    }
                    None => warn!("bot craft: no beast in view"),
                }
            }
            Some("beasts") => {
                for (b, p) in &beasts {
                    info!("bot craft: beast {} #{} at ({:.1}, {:.1}, {:.1}), {:.1} m", b.species, b.id, p.0.x, p.0.y, p.0.z, p.0.distance(at));
                }
            }
            Some(v @ ("openstation" | "openpots")) => {
                let kind = if v == "openstation" { StationKind::Brewing } else { StationKind::Potting };
                match (nearest_station(kind), panel.as_mut()) {
                    (Some(s), Some(p)) => p.set(Some((s.id, kind))),
                    (None, _) => warn!("bot craft: no station of that kind replicated"),
                    (_, None) => warn!("bot craft: `{v}` needs a window"),
                }
            }
            Some("closestation") => {
                if let Some(p) = panel.as_mut() {
                    p.set(None);
                }
            }
            Some("byproducts") => {
                out.write(GatherInput(GatherAction::CollectByproducts));
            }
            // Economy Stage C.
            Some("fertilise") => match nearest_station(StationKind::Potting) {
                Some(s) => {
                    out.write(GatherInput(GatherAction::Fertilise { station: s.id }));
                }
                None => warn!("bot craft: no potting table replicated"),
            },
            Some("plotplant") => {
                out.write(GatherInput(GatherAction::Plant { station: ROR_PLOT_STATION, seed: arg(1) }));
            }
            Some("plotharvest") => {
                out.write(GatherInput(GatherAction::HarvestPlant { station: ROR_PLOT_STATION }));
            }
            Some("plotfertilise") => {
                out.write(GatherInput(GatherAction::Fertilise { station: ROR_PLOT_STATION }));
            }
            Some("openplot") => match panel.as_mut() {
                Some(p) => p.set(Some((ROR_PLOT_STATION, StationKind::Potting))),
                None => warn!("bot craft: `openplot` needs a window"),
            },
            Some(v @ ("vivarium" | "closevivarium")) => {
                if !vivarium_screen::command(if v == "vivarium" { "/room vivarium" } else { "/room close" }) && v == "closevivarium" {
                    vivarium_screen::close();
                }
            }
            Some("room" | "fence") => {
                let line = format!("/{}", w.join(" "));
                // RC62 fixes: headless (no Vivarium screen to drain the chat queue) the request goes
                // straight to the server; `OPENHL_BOT_ROOM_DIRECT=0`: queued as before (dropped headless).
                match vivarium_screen::parse(&line) {
                    Some(vivarium_screen::RoomCmd::Act(a)) if viv.is_none() && bot_room_direct() => {
                        info!("bot craft: {line} (headless: sent directly)");
                        out.write(GatherInput(a));
                    }
                    Some(_) if viv.is_none() && bot_room_direct() => warn!("bot craft: `{line}` needs a window"),
                    _ => {
                        if !vivarium_screen::command(&line) {
                            warn!("bot craft: {w:?}: not a room / fence command");
                        }
                    }
                }
            }
            Some("sync") => {
                out.write(GatherInput(GatherAction::Sync));
            }
            Some("buy") => {
                if let Ok((mut tx, _)) = client.single_mut() {
                    info!("bot craft: buy {} from {}", arg(2), arg(1));
                    tx.send::<ReliableChannel>(BuyItem { vendor_id: arg(1), item_id: arg(2), qty: w.get(3).and_then(|q| q.parse().ok()).unwrap_or(1) });
                }
            }
            Some("drink" | "use") => {
                if let Ok((_, mut tx)) = client.single_mut() {
                    info!("bot craft: use {}", arg(1));
                    tx.send::<ReliableChannel>(UseItem(arg(1)));
                }
            }
            Some("status") => {
                let s = &view.sync;
                info!(
                    "bot craft: status — {} node(s) / {} station(s) / {} beast(s) in view; jobs {:?}; beasts {:?}",
                    nodes.iter().count(),
                    stations.iter().count(),
                    beasts.iter().count(),
                    s.jobs.iter().map(|j| format!("{} ready in {} s", j.item, j.ready_at - view.server_now(now))).collect::<Vec<_>>(),
                    s.beasts.iter().map(|b| &b.species).collect::<Vec<_>>()
                );
            }
            other => warn!("bot craft: unknown step {other:?}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Resource, Default)]
    struct Sent(Vec<GatherAction>);

    fn sent(mut r: MessageReader<GatherInput>, mut out: ResMut<Sent>) {
        out.0.extend(r.read().map(|g| g.0.clone()));
    }

    /// RC62 fixes: a headless bot's `craft room rent 1` (and `room feed`, `fence ...`) reaches the
    /// server. The `/room` queue is drained only by the windowed Vivarium screen, so headless the
    /// request was dropped and the gate could not rent a plot or feed a beast. Initialise-in-World.
    #[test]
    fn headless_room_commands_reach_the_server() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .add_message::<GatherInput>()
            .init_resource::<CraftView>()
            .init_resource::<PendingCraftBot>()
            .init_resource::<Sent>()
            .add_systems(Update, (run_bot_steps, sent).chain());
        app.world_mut().spawn((LocalPlayer, Position(Vec3::ZERO)));
        app.world_mut().resource_mut::<PendingCraftBot>().0.extend([vec!["room".into(), "rent".into(), "1".into()], vec!["room".into(), "feed".into()], vec!["fence".into(), "Unicorn_Byproduct".into(), "2".into()]]);
        app.update();
        let got = std::mem::take(&mut app.world_mut().resource_mut::<Sent>().0);
        assert_eq!(
            got,
            vec![GatherAction::PayRent { tier: 1 }, GatherAction::Feed { beast: 0 }, GatherAction::FenceSell { item: "Unicorn_Byproduct".into(), qty: 2 }],
            "headless: straight to the server"
        );
    }
}
