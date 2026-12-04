//! M3 multiplayer client (docs/design/M3-multiplayer.md): `openhl play --connect <addr>`.
//!
//! - **Local player**: the server spawns it and replicates it with a
//!   `PredictionTarget` for us, so it arrives `Predicted + Controlled`. We attach
//!   the usual local-player pieces to that entity (camera controls, visual, streaming
//!   focus), give it a physics body once the world under it is loaded, and send
//!   `PlayerInput` every tick. lightyear rolls back and replays the fixed schedule
//!   (the same tnua/avian movement) whenever a server state disagrees with our
//!   prediction. The rendered body hides the jump: the correction becomes a visual
//!   offset that decays in ~0.1 s ([`VisualOffset`]), or snaps above [`SNAP_M`].
//! - **Remote players**: plain replicated entities (no prediction). Their states
//!   are stamped with the server tick ([`NetLoco`]); [`RemoteSnapshots`] places them
//!   on a server clock estimate and [`RemoteView`] samples it an adaptive delay
//!   behind ([`ServerClock::delay`]: at least `--interp-ms`, default 100 ms, and
//!   above the recent worst snapshot lateness, which a slow frame rate or jitter
//!   raises), by cubic Hermite with velocities, extrapolating up to 250 ms when
//!   packets are late or lost. `avatar.rs` renders that with the student mesh and the same
//!   animation state machine; headless bots compute it too (for the stats).
//! - **Stats** every `--net-stats` s: RTT, rollbacks, correction sizes, remote
//!   extrapolation share/error, bandwidth; logged locally and sent to the server
//!   ([`ClientReport`]).
//!
//! Transform discipline (avian's `transform_to_position` copies a changed
//! `Transform` into `Position`): every replicated entity's `Transform` is pinned to
//! its `Position` right before each physics step, including rollback replays,
//! so stale or visually offset transforms never leak into the simulation.

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

pub mod account;
// The player's OpenHL account and join tickets (docs/design/accounts.md).
pub mod openhl;
pub mod protect;
pub mod avatar;
pub mod bot;
pub mod bot_headless;
pub mod broom;
pub mod doors;
pub mod mount;
pub mod combat;
// Combat feel: targeting + incoming-attack data (docs/design/combat-feel.md).
pub mod lockon;
pub mod creature_weapons;
pub mod creature_fx;
pub mod creatures;
pub mod creature_proxy;
pub mod diag;
pub mod hud;
// NPC schedules & ambient life (docs/design/npc-schedules.md, ambient-life.md).
pub mod npcs;
pub mod npc_life;
pub mod voices;
pub mod vignette;
pub mod spellfx;
/// Spell gameplay: status reactions on bodies (docs/design/spell-gameplay.md).
pub mod status;
pub mod wand;

/// `%LOCALAPPDATA%\OpenHL\scratch` (hlconv exports), registered as the `scratch://` asset source by play.rs.
pub fn scratch_dir() -> Option<std::path::PathBuf> {
    shared::paths::openhl_path("scratch").filter(|p| p.is_dir())
}

use std::{
    collections::VecDeque,
    net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs},
    time::Duration,
};

use anyhow::{Context, bail};
use avian3d::{physics_transform::PhysicsTransformSystems, prelude::*, schedule::PhysicsSystems};
use bevy::prelude::*;
use lightyear::prelude::{
    client::{
        ClientPlugins, InputDelayConfig, InputTimelineConfig, NetcodeClient, NetcodeConfig, Remote,
        input::InputSystems,
    },
    input::native::{ActionState, InputMarker},
    *,
};
use shared::{
    Character, Locomotion, PlayerInput,
    flight::{BroomGait, MountKind, MoveMode},
    movement::{FLOAT_HEIGHT, TICK_HZ},
    net::{
        ClientReport, DEFAULT_PORT, DEV_PRIVATE_KEY, Hello, LinkTraffic, NETCODE_TIMEOUT_SECS, NetLoco, NetState, PROTOCOL_ID, PlayerName, ProtocolPlugin,
        ReliableChannel, ServerNotice, TrafficPlugin, tick_duration,
    },
};

use crate::camera::LocalPlayer;

/// Local corrections larger than this snap instead of smoothing (rubber-band).
pub const SNAP_M: f32 = 1.5;
/// Remote players jump instead of smoothing beyond this.
const REMOTE_SNAP_M: f32 = 8.0;
/// Longest remote extrapolation after the newest snapshot.
const MAX_EXTRAPOLATE_S: f32 = 0.25;
/// Ceiling of the adaptive remote interpolation delay.
const MAX_INTERP_DELAY_S: f64 = 0.4;
/// Decay time constant of the local / remote visual error offsets.
const OFFSET_TAU_S: f32 = 0.1;
const DT: f32 = 1.0 / TICK_HZ as f32;

// ---------------------------------------------------------------------------
// Arguments
// ---------------------------------------------------------------------------

/// Network flags of `openhl play`.
#[derive(Clone, Debug)]
pub struct NetArgs {
    pub server: SocketAddr,
    pub name: String,
    /// `--bot <random-walk|square|file>`: scripted input instead of keyboard/mouse.
    pub bot: Option<String>,
    /// No window, no GPU (requires `--bot`); takes no gpu.lock.
    pub headless: bool,
    /// Receive-side link conditioner (`--lag ms[,jitter[,loss%]]`).
    pub lag: Option<LinkConditionerConfig>,
    /// Stats / report interval, seconds.
    pub stats_secs: f32,
    /// Remote interpolation delay, ms.
    pub interp_ms: f32,
    /// M8: play as an account's character (a per-session connect token) instead of a dev name.
    pub account: Option<AccountJoin>,
}

/// M8: who to join as on an account server.
#[derive(Clone, Debug)]
pub struct AccountJoin {
    pub session: std::sync::Arc<account::AccountSession>,
    pub character: String,
}

pub const USAGE: &str = "  --connect <addr[:port]>   join an openhl-server (default port 5000); without it play stays offline
  --name <name>             dev-token name (default: %USERNAME%); with --account, the character to play
  --account <user>          M8: log in to the server's account endpoints (password from env OPENHL_PASSWORD,
                            or --password-env <VAR>; never on the command line) and join with a connect token;
                            the character (--name) is created on the account if missing
  --register                with --account: create the account first
  --bot <random-walk|square|<file>>  scripted input (file lines: goto x z [walk|jog|sprint] | run <gait> <yaw_deg> <s> | idle <s> | jump | loop)
  --headless                no window/GPU (needs --connect and --bot); takes no gpu.lock
  --lag <ms[,jitter[,loss%]]>  link conditioner on what this client RECEIVES (e.g. 150,30,2)
  --net-stats <secs>        stats/report interval (default 5)
  --interp-ms <ms>          remote player interpolation delay (default 100)";

/// `ms[,jitter_ms[,loss_pct]]` â†’ conditioner config.
pub fn parse_lag(s: &str) -> anyhow::Result<LinkConditionerConfig> {
    let v: Vec<f32> = s.split(',').map(|x| x.trim().parse::<f32>()).collect::<Result<_, _>>().with_context(|| format!("--lag {s}"))?;
    let ms = |x: f32| Duration::from_secs_f32(x.max(0.0) / 1000.0);
    Ok(LinkConditionerConfig::default()
        .with_incoming_latency(ms(v.first().copied().unwrap_or(0.0)))
        .with_incoming_jitter(ms(v.get(1).copied().unwrap_or(0.0)))
        .with_fixed_loss(v.get(2).copied().unwrap_or(0.0).clamp(0.0, 100.0) / 100.0))
}

/// Builder filled by `play::parse`; `finish` validates.
#[derive(Default, Debug)]
pub struct NetFlags {
    pub connect: Option<String>,
    pub name: Option<String>,
    pub bot: Option<String>,
    pub headless: bool,
    pub lag: Option<String>,
    pub stats_secs: Option<f32>,
    pub interp_ms: Option<f32>,
    /// M8 `--account <user>` / `--password-env <VAR>` / `--register`.
    pub account: Option<String>,
    pub password_env: Option<String>,
    pub register: bool,
}

impl NetFlags {
    /// Consumes a network flag; `Ok(false)` if `flag` isn't one.
    pub fn parse_flag(&mut self, flag: &str, mut value: impl FnMut() -> anyhow::Result<String>) -> anyhow::Result<bool> {
        match flag {
            "--connect" => self.connect = Some(value()?),
            "--name" => self.name = Some(value()?),
            "--bot" => self.bot = Some(value()?),
            "--headless" => self.headless = true,
            "--lag" => self.lag = Some(value()?),
            "--net-stats" => self.stats_secs = Some(value()?.parse().context("--net-stats")?),
            "--interp-ms" => self.interp_ms = Some(value()?.parse().context("--interp-ms")?),
            "--account" => self.account = Some(value()?),
            "--password-env" => self.password_env = Some(value()?),
            "--register" => self.register = true,
            _ => return Ok(false),
        }
        Ok(true)
    }

    pub fn finish(self) -> anyhow::Result<Option<NetArgs>> {
        let Some(connect) = self.connect else {
            if self.headless || self.lag.is_some() {
                bail!("--headless / --lag need --connect <addr>");
            }
            if self.bot.is_some() {
                bail!("--bot needs --connect <addr> (offline scripted runs use --autotest)");
            }
            return Ok(None);
        };
        if self.headless && self.bot.is_none() {
            bail!("--headless needs --bot <script> (nothing would drive the player)");
        }
        let with_port = if connect.contains(':') { connect.clone() } else { format!("{connect}:{DEFAULT_PORT}") };
        let server = with_port
            .to_socket_addrs()
            .with_context(|| format!("--connect {connect}"))?
            .find(SocketAddr::is_ipv4)
            .with_context(|| format!("--connect {connect}: no IPv4 address"))?;
        let name = self
            .name
            .or_else(|| std::env::var("USERNAME").ok())
            .unwrap_or_else(|| "player".into());
        // M8: log in now (fail fast on a wrong password); the connect token itself is fetched
        // right before connecting (it lives a minute).
        let account = match &self.account {
            None => None,
            Some(user) => {
                let var = self.password_env.as_deref().unwrap_or("OPENHL_PASSWORD");
                let password = std::env::var(var).with_context(|| format!("--account: set the password in env {var}"))?;
                let session = account::AccountSession::login(&connect, user, &password, self.register).map_err(|e| anyhow::anyhow!("--account {user}: {e}"))?;
                let list = session.characters().map_err(|e| anyhow::anyhow!("--account {user}: {e}"))?;
                let existing = list.characters.iter().find(|c| c.name.eq_ignore_ascii_case(name.trim())).map(|c| c.name.clone());
                let character = match existing {
                    Some(n) => n,
                    None => {
                        let look = crate::appearance::load_character(name.trim()).unwrap_or_default();
                        session
                            .save_character(&shared::account::CharacterEntry { name: name.trim().to_owned(), appearance: look })
                            .map_err(|e| anyhow::anyhow!("--account {user}: creating character \"{name}\": {e}"))?;
                        info!("net: created character \"{name}\" on account \"{user}\"");
                        name.trim().to_owned()
                    }
                };
                info!("net: logged in as \"{}\" ({} character(s)); playing \"{character}\"", session.account(), list.characters.len().max(1));
                Some(AccountJoin { session, character })
            }
        };
        let name = account.as_ref().map_or(name, |a| a.character.clone());
        Ok(Some(NetArgs {
            account,
            server,
            name,
            bot: self.bot,
            headless: self.headless,
            lag: self.lag.as_deref().map(parse_lag).transpose()?,
            stats_secs: self.stats_secs.unwrap_or(5.0).max(0.5),
            interp_ms: self.interp_ms.unwrap_or(100.0).clamp(0.0, 1000.0),
        }))
    }
}

// ---------------------------------------------------------------------------
// Plugin
// ---------------------------------------------------------------------------

/// Components and resources the client side of M3 adds. `headless` = bot without window.
pub struct NetClientPlugin {
    pub args: NetArgs,
    pub headless: bool,
}

#[derive(Resource, Clone)]
pub struct NetSettings {
    pub args: NetArgs,
    pub headless: bool,
}

/// Replicated entity (from the server) we have finished setting up.
#[derive(Component)]
struct NetReady;

/// The local player's decaying correction offset (world space). It moves the
/// visual child and the camera pivot, never the body: the body's `Transform` is
/// eased by avian's interpolation, which treats outside writes as teleports.
#[derive(Component, Default)]
pub struct VisualOffset {
    pub world: Vec3,
    /// Local offset currently added to the visual child.
    applied: Vec3,
    /// WP-FL6 (flight-rendering.md J3): rotation corrections decay the same way instead of
    /// snapping the rider: body yaw (rad, about +Y) and the flight attitude's bank / pitch (rad).
    /// `broom::attitude` adds them to the visual's rotation.
    pub yaw: f32,
    pub bank: f32,
    pub pitch: f32,
}

/// Rotation corrections larger than this snap instead of smoothing (rad, ~30 deg).
const SNAP_RAD: f32 = 0.52;

/// Connection bookkeeping.
#[derive(Resource, Default)]
pub struct NetStatus {
    pub connected: bool,
    pub hello_sent: bool,
    pub joined_as: Option<String>,
    pub started_at: Option<f32>,
    pub remote_players: usize,
    pub rtt_ms: f32,
    /// Time the local player got its physics body (bots start their script then).
    pub placed_at: Option<f32>,
}

/// Measurements for the current stats window.
#[derive(Resource, Default)]
struct NetStats {
    window_start: f32,
    frames: u32,
    corrections: u32,
    correction_sum: f32,
    correction_max: f32,
    snaps: u32,
    remote_frames: u32,
    remote_extrap_frames: u32,
    extrap_err_n: u32,
    extrap_err_sum: f32,
    extrap_err_max: f32,
    pop_max: f32,
    /// Largest adaptive interpolation delay used in the window (s).
    delay_max: f32,
    last_rollbacks: (u32, u32),
    last_traffic: LinkTraffic,
}

/// The (fractional) server tick remote players are drawn at this frame; remote
/// spells and their effects are placed on the same timeline.
#[derive(Resource, Default, Clone, Copy)]
pub struct RenderTick(pub f32);

/// Server clock estimate: local real time â‰ˆ `tick * DT + offset` for the fastest
/// packets, and an adaptive interpolation delay (a jitter buffer).
#[derive(Resource, Default)]
pub struct ServerClock {
    offset: Option<f64>,
    /// Recent worst lateness of a snapshot vs `offset` (s), decaying over ~2 s.
    late: f64,
    /// Interpolation delay in use (s): >= `--interp-ms`, and above `late` so the
    /// render time stays inside the received data. Rises fast, relaxes slowly.
    pub delay: f64,
}

/// Every system of the network client, in every schedule. In the player launcher's app
/// ([`NetDeferred`]) the set only runs once [`arm`] has inserted [`NetSettings`]; everywhere
/// else `NetSettings` exists from the start and the set is unconditioned.
#[derive(SystemSet, Clone, Debug, PartialEq, Eq, Hash)]
pub struct NetSet;

/// Inserted before the net plugins by the player launcher (docs/design/launcher.md): its app
/// is built before the player chooses Online or Offline, so the client is built inert and
/// [`arm`]ed on Play (it then connects once the world is loaded, as always).
#[derive(Resource)]
pub struct NetDeferred;

/// The player launcher's session could not connect, or lost the server: what to tell the
/// player. With [`NetDeferred`] a connection failure sets this (the launcher puts it on screen)
/// instead of closing the window, which looked like a silent crash; everywhere else (bots,
/// tests, `openhl play --connect`) the client exits with an error as before.
#[derive(Resource, Clone, Debug)]
pub struct NetFailure(pub String);

/// Reports a connection failure: on screen in the launcher, else exits with an error. `internal`:
/// our bug (offered as an error report); otherwise the server or the network (expected).
fn fail(commands: &mut Commands, deferred: bool, exit: &mut MessageWriter<AppExit>, why: String, internal: bool) {
    if internal {
        crate::release::autoreport::text(bugreport::Kind::Launch, &why);
    } else {
        crate::release::autoreport::expected(&why);
    }
    error!("net: {why}");
    if deferred {
        commands.insert_resource(NetFailure(why));
    } else {
        exit.write(AppExit::error());
    }
}

/// Why the link dropped, in words a player understands (the Disconnected panel shows it; the
/// raw reason goes to the log). lightyear's netcode reports its client state as text in
/// `TransportError` (`ConnectionTimedOut`, `ConnectionDenied`, ...).
pub fn disconnect_sentence(reason: &DisconnectedReason) -> String {
    match reason {
        DisconnectedReason::ByPeer(None) => "the server closed the connection (it may have shut down or restarted)".into(),
        DisconnectedReason::ByPeer(Some(r)) => format!("the server closed the connection ({r})"),
        DisconnectedReason::LinkFailed(UnlinkReason::ServerStopped) => "the server stopped".into(),
        DisconnectedReason::LinkFailed(UnlinkReason::ByPeer(r)) => format!("the server closed the connection ({r})"),
        DisconnectedReason::LinkFailed(other) => format!("the network link failed ({other})"),
        DisconnectedReason::UserRequested(_) => "you left the server".into(),
        DisconnectedReason::TransportError(t) => match t.as_str() {
            "ConnectionTimedOut" => "the server stopped answering (it shut down, or your network dropped)".into(),
            "ConnectionRequestTimedOut" | "ChallengeResponseTimedOut" => "the server didn't answer (is it running, and can its UDP port be reached?)".into(),
            "ConnectionDenied" => "the server refused the connection (it may be full)".into(),
            "ConnectTokenExpired" => "your join ticket expired before the server answered".into(),
            other => format!("a network error ({other})"),
        },
        DisconnectedReason::Unknown => "no reason was given".into(),
    }
}

/// A server kick ([`ServerNotice::kicked`]) as the panel's sentence. A shutdown notice (its
/// text starts "server shutting down", the server's `/quit`) reads as such.
pub fn kick_sentence(server: &str, text: &str) -> String {
    let t = text.trim();
    let lower = t.to_ascii_lowercase();
    if lower.starts_with("server shutting down") || lower.starts_with("shutting down") {
        let rest = t.split_once(':').map(|(_, r)| r.trim()).filter(|r| !r.is_empty());
        return match rest {
            Some(r) => format!("{server} is shutting down: {r}"),
            None => format!("{server} is shutting down"),
        };
    }
    if t.is_empty() { format!("{server} removed you from the game") } else { format!("{server} removed you from the game: {t}") }
}

static ARMED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The launcher's Play (Online): configures the client for `addr` as `name` and removes the
/// offline body (the server spawns ours). Connects once the world is loaded.
/// `account` (M8): join as that account's character with a per-session connect token instead of
/// the dev name join.
pub fn arm(commands: &mut Commands, addr: &str, name: &str, account: Option<AccountJoin>) -> anyhow::Result<()> {
    let flags = NetFlags { connect: Some(addr.trim().to_owned()), name: Some(name.to_owned()).filter(|n| !n.is_empty()), ..default() };
    let mut args = flags.finish()?.context("no server address")?;
    args.account = account;
    info!("net: armed for {} as \"{}\" (connects once the world is loaded)", args.server, args.name);
    commands.insert_resource(NetSettings { args, headless: false });
    ARMED.store(true, std::sync::atomic::Ordering::SeqCst);
    SESSION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    commands.queue(|world: &mut World| {
        let offline: Vec<Entity> = world.query_filtered::<Entity, With<LocalPlayer>>().iter(world).collect();
        for e in offline {
            world.despawn(e);
        }
    });
    Ok(())
}

/// [`arm`] was called (the launcher's session is online).
pub fn armed() -> bool {
    ARMED.load(std::sync::atomic::Ordering::SeqCst)
}

/// Online sessions armed so far in this process (the launcher's Exit to Main Menu ends one with
/// [`disarm`], the next Play may [`arm`] another). Systems that keep per-session `Local` state
/// (a connection watch that fired, a placement timeline, the last dungeon edge) start it afresh
/// when this changes.
static SESSION: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

pub fn session() -> u32 {
    SESSION.load(std::sync::atomic::Ordering::SeqCst)
}

/// Asks the link to disconnect (netcode sends its disconnect packets on the next send, so the
/// server drops us at once instead of timing out); [`disarm`] follows a few frames later.
/// True if there was a link to disconnect.
pub fn begin_disconnect(world: &mut World) -> bool {
    let links: Vec<Entity> = world.query_filtered::<Entity, With<NetClient>>().iter(world).collect();
    for &e in &links {
        let connected = world.get::<Connected>(e).is_some() || world.get::<Connecting>(e).is_some();
        if connected {
            world.trigger(Disconnect { entity: e });
        }
    }
    info!("net: leaving the session ({} link(s))", links.len());
    !links.is_empty()
}

/// Ends the launcher's online session in place (Exit to Main Menu): the link and everything the
/// server replicated to us are despawned (our predicted body and every remote character with
/// their visuals), the net systems stop (no [`NetSettings`]), and the connection bookkeeping is
/// back to a fresh process's, so the next Play can [`arm`] again (any server). The world, the
/// assets and the offline systems stay as they are.
pub fn disarm(world: &mut World) {
    let links: Vec<Entity> = world.query_filtered::<Entity, With<NetClient>>().iter(world).collect();
    for e in links {
        world.despawn(e);
    }
    // Despawning the receiver cleans up what it received; sweep for anything left (a body the
    // local setup re-tagged, interpolated copies) so no server entity outlives the session.
    let mut stale: Vec<Entity> = world.query_filtered::<Entity, Or<(With<Replicated>, With<Predicted>, With<Controlled>, With<RemoteView>, With<LocalPlayer>)>>().iter(world).collect();
    stale.sort_unstable();
    stale.dedup();
    let n = stale.len();
    for e in stale {
        if let Ok(ec) = world.get_entity_mut(e) {
            ec.despawn();
        }
    }
    world.remove_resource::<NetSettings>();
    world.remove_resource::<AccountConnect>();
    world.remove_resource::<NetFailure>();
    world.insert_resource(NetStatus::default());
    world.insert_resource(NetStats::default());
    world.insert_resource(ServerClock::default());
    world.insert_resource(RenderTick::default());
    world.insert_resource(PreRollback::default());
    world.insert_resource(input_timeline(INPUT_MARGIN_MIN_TICKS));
    world.insert_resource(combat::CombatClient::default());
    world.insert_resource(combat::ClientLoadout::default());
    world.insert_resource(combat::ClientCombo::default());
    world.insert_resource(combat::LocalFires::default());
    ARMED.store(false, std::sync::atomic::Ordering::SeqCst);
    // (Despawning the link already cleans up what it received; `n` counts what was left after that.)
    info!("net: session ended (link and its replicated entities despawned; {n} left over, swept); offline");
}

impl Plugin for NetClientPlugin {
    fn build(&self, app: &mut App) {
        // The server's replicated / predicted properties (`receive_property_sync` below applies them).
        shared::plugin_ui::register_shared_properties();
        let deferred = app.world().contains_resource::<NetDeferred>();
        app.add_plugins(ClientPlugins { tick_duration: tick_duration() })
            .add_plugins((ProtocolPlugin, TrafficPlugin))
            .insert_resource(PredictionManager {
                rollback_policy: RollbackPolicy { max_rollback_ticks: 40, ..default() },
                ..default()
            })
            // Our own inputs apply immediately: the local character never waits for the network.
            .insert_resource(input_timeline(INPUT_MARGIN_MIN_TICKS))
            .init_resource::<NetStatus>()
            .init_resource::<NetStats>()
            .init_resource::<ServerClock>()
            .init_resource::<RenderTick>()
            .init_resource::<PreRollback>()
            // Catch-up cap (see [`adapt_catch_up`]): never below Bevy's 250 ms online (a smaller cap
            // desynchronises prediction), up to 500 ms while ticks are cheap.
            // (`OPENHL_CATCHUP_ADAPTIVE=1` / `OPENHL_CATCHUP_FIXED=1` = round 1's adaptive 100 ms-floor /
            // flat 100 ms caps, `OPENHL_CATCHUP_250=1` = flat 250 ms; A/B only.)
            .init_resource::<CatchUp>()
            .add_systems(Startup, |mut t: ResMut<Time<Virtual>>| {
                t.set_max_delta(if env_flag("OPENHL_CATCHUP_FIXED") || env_flag("OPENHL_CATCHUP_ADAPTIVE") { MAX_CATCH_UP } else { MAX_CATCH_UP_CEIL });
            })
            .add_systems(RunFixedMainLoop, catch_up_loop_start.in_set(bevy::app::RunFixedMainLoopSystems::BeforeFixedMainLoop))
            .add_systems(RunFixedMainLoop, adapt_catch_up.in_set(bevy::app::RunFixedMainLoopSystems::AfterFixedMainLoop))
            // Baseline frame-time pass: a short catch-up cap after the window regains focus
            // (`OPENHL_FOCUS_CATCHUP_CAP=0` = off).
            // (server2: a headless bot has no window plugin, so register the message it reads; idempotent.)
            .add_message::<bevy::window::WindowFocused>()
            .add_systems(First, note_focus_regained)
            .add_systems(FixedFirst, |mut c: ResMut<CatchUp>| c.ticks += 1)
            .add_systems(First, catch_up_frame_start)
            .add_systems(PreUpdate, (catch_up_rollback_start.before(PredictionSystems::Rollback), catch_up_rollback_end.after(PredictionSystems::Rollback)))
            .add_plugins(combat::CombatClientPlugin { headless: self.headless })
            // Predicted collision against nearby enemies (gameplay v9).
            .add_plugins(creature_proxy::CreatureProxyPlugin)
            // Every long jump's curtain, prefetch, hold and reveal (docs/design/transitions.md).
            .add_plugins(crate::transit::TransitPlugin { headless: self.headless })
            // Economy Stage D: trade window and Owl Post requests / answers (bots too).
            .add_plugins(crate::hlui::trade::TradeNetPlugin)
            // Economy Stage E: the Gringotts Exchange and commission deliveries (bots too).
            .add_plugins(crate::hlui::exchange::ExchangeNetPlugin)
            // Economy Stage F: craft skills, the Enchanted Loom and house projects (bots too).
            .add_plugins(crate::hlui::loom::LoomNetPlugin)
            // Social pass: study groups, mentoring and formal duels (bots too).
            .add_plugins(crate::hlui::groups::GroupsNetPlugin)
            // Room of Requirement decorating and visits (bots too).
            .add_plugins(crate::ror::RorNetPlugin)
            // Client-only colliders (objects module) never touch the predicted player.
            .add_observer(tag_client_only_collider)
            .add_systems(
                Update,
                (
                    connect_when_ready,
                    send_hello,
                    receive_notices,
                    receive_time,
                    receive_season,
                    watch_connection,
                    attach_local_player,
                    place_local_player.after(attach_local_player),
                    log_stats,
                    // Server properties (replicated / predicted scope): HUD maxima, KO time, spell
                    // tuning. `register_shared_properties` runs once in `build` above.
                    shared::plugin_ui::receive_property_sync,
                )
                    .in_set(NetSet),
            )
            .add_systems(FixedPreUpdate, write_net_input.in_set(InputSystems::WriteClientInputs).in_set(NetSet))
            // Record prediction history only after the body has moved this tick.
            .configure_sets(FixedPostUpdate, PredictionSystems::UpdateHistory.after(PhysicsSystems::Last))
            // Rollback replays only re-simulate what can differ: the predicted bodies. avian's
            // transform propagation and Transform -> Position sync walk every physics entity
            // (tens of thousands of static world colliders on a windowed client) each tick; in a
            // replay nothing writes a Transform except `pin_transforms`, which keeps them equal to
            // Position, so both are skipped there (`OPENHL_ROLLBACK_TRANSFORM_SYNC=1`: A/B only).
            .configure_sets(
                FixedPostUpdate,
                (PhysicsTransformSystems::Propagate, PhysicsTransformSystems::TransformToPosition)
                    .run_if(transform_sync_this_tick),
            )
            .add_systems(
                FixedPostUpdate,
                pin_transforms.in_set(PhysicsSystems::Prepare).before(PhysicsTransformSystems::Propagate).in_set(NetSet),
            )
            .add_systems(FixedPostUpdate, mark_transform_synced.in_set(PhysicsSystems::Prepare).after(PhysicsTransformSystems::TransformToPosition))
            // docs/design/security.md "Floats": every replicated float is checked the frame it
            // arrives, before prediction, interpolation or physics read it.
            .add_systems(
                PreUpdate,
                (
                    sanitize_replicated::<Position>,
                    sanitize_replicated::<Rotation>,
                    sanitize_replicated::<LinearVelocity>,
                    sanitize_replicated::<AngularVelocity>,
                    sanitize_replicated::<shared::flight::Flight>,
                    sanitize_replicated::<shared::combat::Vitals>,
                    sanitize_replicated::<shared::combat::Projectile>,
                    sanitize_replicated::<shared::net::Transit>,
                    // Server text on replicated components (docs/design/security.md "Server text").
                    sanitize_replicated::<PlayerName>,
                    sanitize_replicated::<shared::net::Npc>,
                    sanitize_replicated::<shared::net::NpcSpeech>,
                )
                    .after(ReplicationSystems::Receive)
                    .before(PredictionSystems::Rollback)
                    .before(apply_net_state)
                    .before(capture_snapshots)
                    .in_set(NetSet),
            )
            .add_systems(
                PreUpdate,
                (
                    sample_before_rollback.before(PredictionSystems::Rollback),
                    measure_correction.after(PredictionSystems::Rollback),
                    apply_net_state.after(ReplicationSystems::Receive).before(capture_snapshots).before(local_clock_sample),
                    capture_snapshots.after(ReplicationSystems::Receive),
                    local_clock_sample.after(ReplicationSystems::Receive).before(sample_remotes),
                    sample_remotes.after(capture_snapshots).after(PredictionSystems::Rollback),
                )
                    .in_set(NetSet),
            );
        // Server content packs in the world: props (grey boxes without the pack), pack audio, icons. Windowed clients
        // only: its systems need the render asset stores (`Assets<StandardMaterial>`, meshes, images), which a headless
        // bot does not have; added unconditionally, every headless bot panicked at startup (trailer3, 2026-12-01).
        if !self.headless {
            app.add_plugins(crate::packs::PacksWorldPlugin);
        }
        if diag::enabled() {
            app.add_plugins(diag::NetDiagPlugin).add_systems(Last, log_tick_jumps);
        }
        if let Some(ms) = slow_frame_ms() {
            info!("net: OPENHL_SLOW_FRAME_MS={ms:?}: every frame padded to imitate a slow windowed client (test only)");
            app.add_systems(Last, slow_frame);
        }
        if deferred {
            app.add_systems(Update, spawn_client.run_if(resource_added::<NetSettings>).before(NetSet));
            app.configure_sets(PreUpdate, NetSet.run_if(resource_exists::<NetSettings>))
                .configure_sets(Update, NetSet.run_if(resource_exists::<NetSettings>))
                .configure_sets(PostUpdate, NetSet.run_if(resource_exists::<NetSettings>))
                .configure_sets(FixedPreUpdate, NetSet.run_if(resource_exists::<NetSettings>))
                .configure_sets(FixedPostUpdate, NetSet.run_if(resource_exists::<NetSettings>));
        } else {
            app.insert_resource(NetSettings { args: self.args.clone(), headless: self.headless }).add_systems(Startup, spawn_client);
        }
        if !self.headless {
            app.add_systems(Startup, preload_character)
                .add_systems(Update, preload_rig.run_if(resource_exists::<CharacterPreload>))
                .add_systems(Update, adapt_input_margin.in_set(NetSet))
                .add_systems(
                    PostUpdate,
                    apply_visual_offset.before(crate::camera::follow).before(bevy::transform::TransformSystems::Propagate).in_set(NetSet),
                );
        }
    }
}

// ---------------------------------------------------------------------------
// Connection
// ---------------------------------------------------------------------------

/// The client link entity (spawned at startup, connected once the world is up).
#[derive(Component)]
pub(crate) struct NetClient;

/// M8: an account join waiting for its connect token (fetched once the world is ready, on a
/// worker thread â€” see [`connect_when_ready`]); the link entity is spawned with it.
#[derive(Resource)]
struct AccountConnect {
    join: AccountJoin,
    rx: Option<std::sync::Mutex<std::sync::mpsc::Receiver<Result<Vec<u8>, (bool, String)>>>>,
}

fn spawn_client(mut commands: Commands, settings: Res<NetSettings>) {
    let a = &settings.args;
    if let Some(join) = &a.account {
        info!("net: \"{}\" as account \"{}\" -> {} (connect token fetched once the world is ready)", join.character, join.session.account(), a.server);
        commands.insert_resource(AccountConnect { join: join.clone(), rx: None });
        return;
    }
    let client_id = {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
        (t ^ ((std::process::id() as u64) << 32)).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1
    };
    // Dev mode (M3): mints its own token under the all-zero key; only `--auth dev` servers accept it.
    let auth = Authentication::Manual { server_addr: a.server, client_id, private_key: DEV_PRIVATE_KEY, protocol_id: PROTOCOL_ID };
    spawn_link(&mut commands, a, auth, format!("{client_id:#x}"));
}

/// The client link entity, authenticating with `auth`.
fn spawn_link(commands: &mut Commands, a: &NetArgs, auth: Authentication, who: String) {
    // Loopback servers get a loopback socket (no firewall prompt for a wildcard bind).
    let local_ip = if a.server.ip().is_loopback() { IpAddr::V4(Ipv4Addr::LOCALHOST) } else { IpAddr::V4(Ipv4Addr::UNSPECIFIED) };
    // Generous timeout: a main-thread stall (cold-home first load, 20-26 s in render-129) must not
    // drop the session; see `shared::net::NETCODE_TIMEOUT_SECS`.
    let netcode = match NetcodeClient::new(auth, NetcodeConfig { client_timeout_secs: NETCODE_TIMEOUT_SECS, token_expire_secs: -1, ..default() }) {
        Ok(n) => n,
        Err(e) => {
            error!("net: cannot build the netcode client: {e:?}");
            return;
        }
    };
    commands.spawn((
        Name::new("NetClient"),
        NetClient,
        Client,
        ReplicationReceiver,
        Link::default().with_conditioner(a.lag.clone().map(RecvLinkConditioner::new)),
        LocalAddr(SocketAddr::new(local_ip, 0)),
        PeerAddr(a.server),
        netcode,
        UdpIo::default(),
        LinkTraffic::default(),
    ));
    info!(
        "net: client {who} \"{}\" -> {}{}",
        a.name,
        a.server,
        if a.lag.is_some() { " (receive-side lag conditioner on)" } else { "" }
    );
}

/// Windowed: character assets loaded at startup so the first remote avatar (and
/// our own body) can spawn animated instead of waiting for them: the plain
/// character glb, and M4's shared avatar rig skeleton once its catalog is known.
#[derive(Resource, Default)]
struct CharacterPreload {
    mesh: Option<Handle<bevy::gltf::Gltf>>,
    rig: Option<Handle<bevy::gltf::Gltf>>,
}

impl CharacterPreload {
    fn ready(&self, assets: &AssetServer) -> bool {
        [&self.mesh, &self.rig]
            .into_iter()
            .flatten()
            .all(|h| assets.is_loaded_with_dependencies(h) || assets.load_state(h).is_failed())
    }
}

fn preload_character(mut commands: Commands, mesh: Option<Res<crate::play::PlayerMesh>>, assets: Res<AssetServer>) {
    let mesh = mesh.and_then(|m| m.0.clone()).map(|p| assets.load::<bevy::gltf::Gltf>(p));
    commands.insert_resource(CharacterPreload { mesh, rig: None });
}

fn preload_rig(
    mut preload: ResMut<CharacterPreload>,
    catalog: Option<Res<crate::appearance::catalog::Catalog>>,
    assets: Res<AssetServer>,
) {
    if preload.rig.is_none()
        && let Some(c) = catalog
    {
        preload.rig = Some(assets.load(format!("{}://{}.glb", crate::appearance::SOURCE, c.skeleton)));
    }
}

/// Connects once the local world is loaded (a windowed client's first load can
/// stall frames for seconds; better to join after it) and the character mesh and
/// animation sets are ready (so remote players animate from their first frame).
fn connect_when_ready(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut status: ResMut<NetStatus>,
    level: Option<Res<crate::world::LevelState>>,
    anims: Option<Res<crate::anim::AnimLibrary>>,
    preload: Option<Res<CharacterPreload>>,
    assets: Option<Res<AssetServer>>,
    client: Query<Entity, (With<NetClient>, Without<Connected>, Without<Connecting>)>,
    settings: Res<NetSettings>,
    account: Option<ResMut<AccountConnect>>,
    mut exit: MessageWriter<AppExit>,
    deferred: Option<Res<NetDeferred>>,
    failed: Option<Res<NetFailure>>,
) {
    // (A failed account join must not fall through to a plain name join below.)
    if status.started_at.is_some() || failed.is_some() {
        return;
    }
    if let Some(l) = &level
        && !matches!(l.phase, crate::world::LevelPhase::Ready | crate::world::LevelPhase::Failed)
    {
        return;
    }
    if anims.as_ref().is_some_and(|a| !a.settled()) {
        return;
    }
    if let (Some(p), Some(assets)) = (preload.as_deref(), &assets)
        && !p.ready(assets)
    {
        return;
    }
    // M8: an account join first fetches its single-use connect token (worker thread), then
    // spawns the link with it; the connect itself happens on a following frame.
    if let Some(mut acct) = account {
        match &acct.rx {
            None => {
                let (tx, rx) = std::sync::mpsc::channel();
                let join = acct.join.clone();
                std::thread::spawn(move || {
                    let _ = tx.send(join.session.connect_token(&join.character).map_err(|e| (crate::release::autoreport::internal_account(&e), e.to_string())));
                });
                acct.rx = Some(std::sync::Mutex::new(rx));
                info!("net: requesting a connect token for \"{}\"", acct.join.character);
            }
            Some(rx) => {
                let got = rx.lock().ok().and_then(|r| r.try_recv().ok());
                match got {
                    None => {}
                    Some(Ok(bytes)) => match lightyear::netcode::ConnectToken::try_from_bytes(&bytes) {
                        Ok(token) => {
                            let who = format!("account {} / {}", acct.join.session.account(), acct.join.character);
                            spawn_link(&mut commands, &settings.args, Authentication::Token(token), who);
                            commands.remove_resource::<AccountConnect>();
                        }
                        Err(e) => {
                            fail(&mut commands, deferred.is_some(), &mut exit, format!("the server {} sent an unusable connect token: {e:?}", settings.args.server), true);
                            commands.remove_resource::<AccountConnect>();
                        }
                    },
                    Some(Err((internal, e))) => {
                        fail(&mut commands, deferred.is_some(), &mut exit, format!("couldn't join {}: {e}", settings.args.server), internal);
                        commands.remove_resource::<AccountConnect>();
                    }
                }
            }
        }
        return;
    }
    let Ok(e) = client.single() else { return };
    status.started_at = Some(time.elapsed_secs());
    info!("net: connecting (world, character mesh and animations ready at {:.1} s)", time.elapsed_secs());
    commands.trigger(Connect { entity: e });
}

fn send_hello(
    settings: Res<NetSettings>,
    mut status: ResMut<NetStatus>,
    mut client: Query<&mut MessageSender<Hello>, (With<NetClient>, With<Connected>)>,
    look: Option<Res<crate::appearance::LocalAppearance>>,
) {
    if status.hello_sent {
        return;
    }
    let Ok(mut tx) = client.single_mut() else { return };
    tx.send::<ReliableChannel>(Hello {
        name: settings.args.name.clone(),
        version: env!("CARGO_PKG_VERSION").into(),
        // `OPENHL_BOT_PERSIST=1` (dev/verification): a scripted bot joins as a person, so a
        // dev-auth server persists its character (reconnect / crash-durability checks, G35 / M05).
        bot: settings.args.bot.is_some() && !std::env::var("OPENHL_BOT_PERSIST").is_ok_and(|v| v == "1"),
        // M4: `--character <name>` (default look without one).
        appearance: look.map(|l| l.0.clone()).unwrap_or_default(),
    });
    status.hello_sent = true;
    status.connected = true;
    info!("net: connected; sent Hello as \"{}\"", settings.args.name);
}

/// The server's game clock â†’ this client's (day/night, objects' clocks).
/// A replicated component's floats made finite and in range ([`shared::untrusted::Sanitize`]);
/// only a value that had to be fixed is marked changed again, with one log line per type.
fn sanitize_replicated<T: Component<Mutability = bevy::ecs::component::Mutable> + shared::untrusted::Sanitize>(mut q: Query<(Entity, &mut T), Changed<T>>, mut warned: Local<bool>) {
    for (e, mut c) in &mut q {
        if c.bypass_change_detection().sanitize() {
            c.set_changed();
            if !std::mem::replace(&mut *warned, true) {
                warn!("net: {e} had a non-finite or out-of-range {} from the server; replaced", std::any::type_name::<T>());
            }
        }
    }
}

fn receive_time(time: Res<Time<Real>>, mut client: Query<&mut MessageReceiver<shared::net::TimeSync>, With<NetClient>>, game: Option<ResMut<crate::daynight::GameTime>>) {
    let Ok(mut rx) = client.single_mut() else { return };
    let Some(mut game) = game else {
        rx.receive().for_each(drop);
        return;
    };
    let now = time.elapsed_secs_f64();
    for mut s in rx.receive() {
        use shared::untrusted::Sanitize;
        s.sanitize();
        game.server_sync(s.days, s.weekday.min(6), s.minutes, s.scale, now);
    }
}

/// M02: the server calendar's season / holiday -> `world::seasons` (a dev `--season` preview wins).
/// Headless clients have no world/seasons plugin (no `SetSeason` messages): drained and ignored.
fn receive_season(mut client: Query<&mut MessageReceiver<shared::net::SeasonSync>, With<NetClient>>, set: Option<ResMut<Messages<crate::world::seasons::SetSeason>>>) {
    let Ok(mut rx) = client.single_mut() else { return };
    let Some(mut set) = set else {
        rx.receive().for_each(drop);
        return;
    };
    for s in rx.receive() {
        set.write(crate::world::seasons::SetSeason::from_sync(s));
    }
}

/// The server told us it is shutting down (a [`shared::net::ServerShutdown`] notice; real seconds
/// when it arrived). Outside the launcher the drop that follows is the expected end of the session.
#[derive(Resource, Clone, Copy, Debug)]
pub struct ServerShuttingDown {
    pub at: f32,
}

/// After a shutdown notice, a link this quiet (s) is the server gone: it unlinks 0.5 s after the
/// notice and exits 0.25 s later, and its unlink packet does not always arrive.
const SHUTDOWN_SILENCE_S: f32 = 1.0;
/// After a shutdown notice, the most we wait for the link to drop (s).
const SHUTDOWN_MAX_WAIT_S: f32 = 10.0;

/// `openhl play` (bots, gates, tests) ends cleanly (exit 0) when the server shut down as it
/// announced, about a second after the notice. Before 2026-10-28 it waited for 6 s of silence and
/// reported a lost connection (exit 1) after every `/quit`. `OPENHL_NET_SHUTDOWN_EXIT=0`: as before.
fn shutdown_exit_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_NET_SHUTDOWN_EXIT").is_ok_and(|v| v.trim() == "0"))
}

fn receive_notices(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut client: Query<&mut MessageReceiver<ServerNotice>, With<NetClient>>,
    mut exit: MessageWriter<AppExit>,
    mut refused: MessageWriter<crate::transit::TravelRefused>,
    deferred: Option<Res<NetDeferred>>,
    settings: Res<NetSettings>,
) {
    let Ok(mut rx) = client.single_mut() else { return };
    for n in rx.receive() {
        // Server text: what is shown or logged is cleaned and capped (docs/design/security.md
        // "Server text"); the raw text is only matched against our own fixed prefixes.
        let shown = shared::untrusted::display_text(&n.text, 300);
        if n.kicked {
            warn!("net: kicked by the server: {shown}");
            // The launcher shows it on the Disconnected panel (Reconnect / Server list); a plain
            // `openhl play` exits as before.
            if deferred.is_some() {
                commands.insert_resource(NetFailure(kick_sentence(&settings.args.server.to_string(), &shown)));
            } else {
                exit.write(AppExit::Success);
            }
        } else if let Some(sd) = shared::net::ServerShutdown::from_notice(&n) {
            // /quit, /restart, Ctrl+C on the server: the link drops 0.5 s later. The launcher's
            // Disconnected panel says so (a restart reconnects by itself); `openhl play` reports
            // the drop as before.
            let text = shared::untrusted::display_text(&sd.player_text(), 300);
            warn!("net: {text}");
            if deferred.is_some() {
                commands.insert_resource(NetFailure(text));
            } else if shutdown_exit_enabled() {
                commands.insert_resource(ServerShuttingDown { at: time.elapsed_secs() });
            }
        } else {
            info!("net: server: {shown}");
            // A refused or failed travel request: its destination prefetch is released.
            if let Some(kind) = shared::net::travel_refusal(&n.text) {
                refused.write(crate::transit::TravelRefused(kind));
            }
        }
    }
}

/// How long a first connect may take in all, and how many times an unanswered connection request
/// is sent again in that time. A server that is still starting (a fresh install builds its cache
/// and binds its port only then) answers a later request; the netcode request itself gives up
/// after 15 s. render-110 S1: a client started 4 s after its server timed out once at 20 s.
const CONNECT_BUDGET_S: f32 = 60.0;
const CONNECT_RETRIES: u32 = 3;

/// A connected link that has received nothing for this long (real seconds, with the client's own
/// frames running) is dead: the server was killed or its host vanished without a disconnect packet,
/// and netcode would only notice after [`NETCODE_TIMEOUT_SECS`] (60 s). The server sends a packet
/// every tick, so a healthy link is never this quiet. `OPENHL_NET_SILENCE_S` overrides.
const SILENCE_S: f32 = 6.0;

/// Tracks inbound packet activity for [`SILENCE_S`].
#[derive(Default)]
struct SilenceWatch {
    packets: u64,
    /// Real time of the last inbound packet (or of a client-side stall, which cannot be blamed on the server).
    active_at: f32,
    last_now: f32,
    armed: bool,
}

impl SilenceWatch {
    /// Feeds one frame; true when the link has been silent for `limit` seconds.
    fn silent(&mut self, now: f32, packets_in: u64, limit: f32) -> bool {
        // A frame gap over 1 s means we were stalled (cold-home loads do that): the packets that
        // arrived meanwhile are counted next frame, so give the link a fresh window.
        let stalled = self.armed && now - self.last_now > 1.0;
        if !self.armed || packets_in != self.packets || stalled {
            self.packets = packets_in;
            self.active_at = now;
            self.armed = true;
        }
        self.last_now = now;
        now - self.active_at >= limit
    }
}

/// Exits when the connection fails or drops (bots and tests must not hang). Before the first
/// connect succeeds, an unanswered request is retried (up to [`CONNECT_RETRIES`] times within
/// [`CONNECT_BUDGET_S`]).
fn watch_connection(
    mut commands: Commands,
    time: Res<Time<Real>>,
    status: Res<NetStatus>,
    settings: Res<NetSettings>,
    client: Query<(Entity, Has<Connected>, Has<Connecting>, Option<&Disconnected>, Option<&LinkTraffic>), With<NetClient>>,
    mut exit: MessageWriter<AppExit>,
    deferred: Option<Res<NetDeferred>>,
    failed: Option<Res<NetFailure>>,
    shutting_down: Option<Res<ServerShuttingDown>>,
    mut state: Local<(u32, bool, u32)>,
    mut silence: Local<SilenceWatch>,
) {
    // (Per session: a watch that fired for the last one must watch the next.)
    if state.0 != session() {
        *state = (session(), false, 0);
    }
    let retries = state.2;
    let done = &mut state.1;
    // (A failure already reported, e.g. a kick or shutdown notice, keeps its own words.)
    if *done || failed.is_some() {
        return;
    }
    let Ok((entity, connected, connecting, disconnected, traffic)) = client.single() else { return };
    let Some(started) = status.started_at else { return };
    let server = &settings.args.server;
    // The server said it is going: its drop (or a short silence) ends the session cleanly.
    if let Some(sd) = shutting_down.as_deref()
        && deferred.is_none()
        && status.connected
    {
        let now = time.elapsed_secs();
        let quiet = connected && traffic.is_some_and(|t| silence.silent(now, t.packets_in, SHUTDOWN_SILENCE_S));
        if !connected || quiet || now - sd.at > SHUTDOWN_MAX_WAIT_S {
            info!("net: the server at {server} shut down as announced ({:.1} s after its notice); ending the session", now - sd.at);
            if connected {
                commands.trigger(Disconnect { entity });
            }
            exit.write(AppExit::Success);
            *done = true;
            return;
        }
    }
    if !connected {
        *silence = SilenceWatch::default();
    } else if let Some(t) = traffic {
        let limit = std::env::var("OPENHL_NET_SILENCE_S").ok().and_then(|v| v.parse::<f32>().ok()).filter(|v| *v > 0.0).unwrap_or(SILENCE_S);
        if silence.silent(time.elapsed_secs(), t.packets_in, limit) {
            let why = format!("lost the connection to {server}: the server stopped answering (nothing received for {limit:.0} s; it shut down, or your network dropped)");
            fail(&mut commands, deferred.is_some(), &mut exit, why, false);
            commands.trigger(Disconnect { entity });
            *done = true;
            return;
        }
    }
    if status.connected && !connected {
        if let Some(d) = disconnected {
            info!("net: disconnect reason {:?}", d.reason);
        }
        let why = format!("lost the connection to {server}: {}", disconnected.map_or_else(|| "no reason was given".to_owned(), |d| disconnect_sentence(&d.reason)));
        fail(&mut commands, deferred.is_some(), &mut exit, why, false);
        *done = true;
    } else if !status.connected && !connected {
        let waited = time.elapsed_secs() - started;
        // The request went unanswered (no Connecting any more): send it again while the budget lasts.
        // (waited > 1 s: the initial Disconnected stays until the first Connect has been applied.)
        if waited > 1.0 && !connecting && disconnected.is_some() && retries < CONNECT_RETRIES && waited < CONNECT_BUDGET_S - 5.0 {
            info!("net: no answer from {server} after {waited:.0} s (it may still be starting); trying again ({}/{CONNECT_RETRIES})", retries + 1);
            commands.trigger(Connect { entity });
            state.2 += 1;
        } else if waited > CONNECT_BUDGET_S || (waited > 1.0 && !connecting && disconnected.is_some() && retries >= CONNECT_RETRIES) {
            if let Some(d) = disconnected {
                info!("net: connect failed: {:?} (protocol {PROTOCOL_ID:#x})", d.reason);
            }
            let why = format!(
                "couldn't connect to {server} within {:.0} s{}. Is the server running, and on the same OpenHL version as you?",
                waited.min(CONNECT_BUDGET_S),
                disconnected.map_or(String::new(), |d| format!(": {}", disconnect_sentence(&d.reason)))
            );
            fail(&mut commands, deferred.is_some(), &mut exit, why, false);
            state.1 = true;
        }
    }
}

// ---------------------------------------------------------------------------
// Local player
// ---------------------------------------------------------------------------

/// Turns our predicted, controlled player entity into the local player.
fn attach_local_player(
    mut commands: Commands,
    settings: Res<NetSettings>,
    mut status: ResMut<NetStatus>,
    new: Query<(Entity, &PlayerName, &Position), (With<Predicted>, With<Controlled>, Without<NetReady>)>,
    mesh: Option<Res<crate::play::PlayerMesh>>,
    assets: Option<Res<AssetServer>>,
    mut meshes: Option<ResMut<Assets<Mesh>>>,
    mut materials: Option<ResMut<Assets<StandardMaterial>>>,
) {
    for (e, name, pos) in &new {
        info!("net: joined as \"{}\" (entity {e:?}) at ({:.2}, {:.2}, {:.2})", name.0, pos.x, pos.y - FLOAT_HEIGHT, pos.z);
        status.joined_as = Some(name.0.clone());
        commands.entity(e).insert((
            NetReady,
            InputMarker::<PlayerInput>::default(),
            VisualOffset::default(),
            Transform::from_translation(pos.0),
        ));
        // Predict against the server's world only (see `shared::net::CLIENT_ONLY_LAYER`;
        // `OPENHL_NET_PREDICT_ALL_COLLIDERS=1` = the old behaviour, for A/B only).
        if !env_flag("OPENHL_NET_PREDICT_ALL_COLLIDERS") {
            commands.entity(e).insert(shared::net::predicted_player_layers());
        }
        if settings.headless {
            commands.entity(e).insert((
                Name::new("LocalPlayer"),
                LocalPlayer,
                Locomotion::IDLE,
                PlayerInput::default(),
                shared::worldcol::CollisionFocus,
            ));
        } else {
            commands.entity(e).insert((crate::play::local_player_bundle(), crate::camera::PivotOffset::default()));
            if let (Some(mesh), Some(assets), Some(meshes), Some(materials)) = (&mesh, &assets, &mut meshes, &mut materials) {
                crate::play::spawn_character_visual(&mut commands, e, &mesh.0, assets, meshes, materials, true);
            }
        }
    }
}

/// `OPENHL_NET_DIAG=1`: a frame whose local tick moved by more than the fixed steps it ran (a
/// lightyear resync / tick jump: the predicted body skips that motion, and the next rollback snaps
/// it) or by fewer (game time dropped by the catch-up cap). Rollback replays don't move the tick.
fn log_tick_jumps(timeline: Res<LocalTimeline>, c: Res<CatchUp>, real: Res<Time<Real>>, mut last: Local<Option<i64>>) {
    let now = timeline.tick().0 as i64;
    // `ticks` counts FixedFirst runs, rollback replays included: those don't advance the tick.
    if let Some(prev) = *last {
        let moved = now - prev;
        let ran = c.ticks as i64 - c.replay_ticks as i64;
        if moved != ran {
            info!("netdiag: tick jump: local tick moved {moved} in a {:.0} ms frame that ran {ran} fixed step(s) ({} replayed)", real.delta_secs() * 1000.0, c.replay_ticks);
        }
    }
    *last = Some(now);
}

/// `OPENHL_SLOW_FRAME_MS=<min>[,<max>]` (headless tests only): pad every frame to a pseudo-random
/// length in [min, max] ms, so a 60 fps headless bot predicts like a windowed client at 5-15 fps
/// (catch-up bursts, late input sends) and its rollbacks can be studied without a window.
/// A third and fourth value add a stall of `<spike>` ms every `<n>` frames (`40,80,300,200`).
fn slow_frame_ms() -> Option<(u64, u64, u64, u64)> {
    let v = std::env::var("OPENHL_SLOW_FRAME_MS").ok()?;
    let mut it = v.split(',').filter_map(|x| x.trim().parse::<u64>().ok());
    let a = it.next()?;
    let b = it.next().unwrap_or(a).max(a);
    Some((a, b, it.next().unwrap_or(0), it.next().unwrap_or(0)))
}

fn slow_frame(mut seed: Local<u64>, mut t0: Local<Option<std::time::Instant>>, mut n: Local<u64>) {
    let Some((lo, hi, spike, every)) = slow_frame_ms() else { return };
    *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    *n += 1;
    let ms = if every > 0 && *n % every == 0 { spike } else { lo + (*seed >> 33) % (hi - lo + 1) };
    let want = std::time::Duration::from_millis(ms);
    let now = std::time::Instant::now();
    if let Some(prev) = *t0 {
        let spent = now - prev;
        if spent < want {
            std::thread::sleep(want - spent);
        }
    }
    *t0 = Some(std::time::Instant::now());
}

/// `OPENHL_*` A/B switch (set and not "0").
fn env_flag(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| v != "0")
}

/// avian's transform sync runs on ordinary ticks, not in rollback replays (see the plugin).
///
/// Also only on the **first** tick of a frame: between two fixed ticks of the same frame nothing
/// outside physics writes a `Transform` (render interpolation and every gameplay system run in
/// the frame's Update, `pin_transforms` keeps the replicated ones equal to `Position`), so the
/// later ticks' propagation + `transform_to_position` (which walks every static collider —
/// tens of thousands on a windowed client — computing its transform: perf-1 measured ~8 ms a
/// frame at 6 ticks a frame) can only re-find what the first tick already synced.
/// `OPENHL_PHYS_SYNC_EVERY_TICK=1`: A/B only, the stock per-tick sync.
fn transform_sync_this_tick(rollback: Option<Res<Rollback>>, c: Res<CatchUp>) -> bool {
    static FORCE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    static EVERY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    (rollback.is_none() || *FORCE.get_or_init(|| env_flag("OPENHL_ROLLBACK_TRANSFORM_SYNC"))) && (!c.synced || *EVERY.get_or_init(|| env_flag("OPENHL_PHYS_SYNC_EVERY_TICK")))
}

/// Marks this frame's transform sync done (see [`transform_sync_this_tick`]); replays don't count.
fn mark_transform_synced(rollback: Option<Res<Rollback>>, mut c: ResMut<CatchUp>) {
    if rollback.is_none() && !c.synced {
        c.synced = true;
    }
}

/// Every collider the objects module spawns (door leaves, interior parts) is client-only: the
/// server doesn't simulate it, so the predicted local player must not collide with it either
/// (`shared::net::CLIENT_ONLY_LAYER`). Offline characters still do. The exception is a
/// [`crate::objects::behave::SharedCollider`]: a proxy the server simulates identically (the Grand
/// Staircase's landed sections, `server::ambient`) keeps the default layers, so the prediction
/// stands on it exactly as the server does (RC22: tagged client-only, the client predicted a fall
/// through stairs the server stood the player on — a rollback storm, the body stuck under the steps).
fn tag_client_only_collider(trigger: On<Add, crate::objects::ObjectOwned>, mut commands: Commands, q: Query<(&CollisionLayers, Has<crate::objects::behave::SharedCollider>), With<Collider>>) {
    // (`CollisionLayers` is a required component of `Collider`: only replace the default.)
    if q.get(trigger.entity).is_ok_and(|(l, shared)| !shared && *l == CollisionLayers::default()) {
        commands.entity(trigger.entity).insert(object_only_layers());
    }
}

/// Layers of an object-owned client-only collider (door leaves, interior object parts) on a
/// networked client: the client-only bit, colliding with nothing. The predicted player, the
/// client's only body, ignores that bit already (remote players, NPCs and creatures carry no
/// body), so with `ALL` filters the only pairs these colliders made were with the static world:
/// at the Clock Tower entrance the kinematic door leaves held 250 contact pairs with the walls
/// around them, none touching, which the narrow phase updated on every fixed tick. Spatial queries
/// still see them (by membership). `OPENHL_NET_PREDICT_ALL_COLLIDERS=1` (the player collides with
/// them) or `OPENHL_OBJECT_COLLIDER_FILTERS=0` keep `ALL`.
pub(crate) fn object_only_layers() -> CollisionLayers {
    static OLD: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *OLD.get_or_init(|| env_flag("OPENHL_NET_PREDICT_ALL_COLLIDERS") || std::env::var("OPENHL_OBJECT_COLLIDER_FILTERS").is_ok_and(|v| v.trim() == "0")) {
        return shared::net::client_only_layers();
    }
    CollisionLayers::new(shared::net::CLIENT_ONLY_LAYER, avian3d::prelude::LayerMask::NONE)
}

/// Gives the local player its physics body once the world under the server's
/// position is loaded (and the server has placed it: its NetLoco ticks).
fn place_local_player(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut status: ResMut<NetStatus>,
    level: Option<Res<crate::world::LevelState>>,
    wc: Option<Res<shared::worldcol::WorldCollision>>,
    spatial: SpatialQuery,
    sync: Option<Res<LocalTimelineSync>>,
    player: Query<(Entity, &Position, &NetLoco), (With<LocalPlayer>, Without<Character>)>,
    mut since: Local<Option<f32>>,
    mut wait: Local<PlaceWait>,
) {
    if wait.session != session() {
        *wait = PlaceWait { session: session(), ..default() };
        *since = None;
    }
    let Ok((e, pos, loco)) = player.single() else { return };
    let now = time.elapsed_secs();
    let joined = *wait.joined.get_or_insert(now);
    // What we're waiting on (logged every 2 s and in the summary: the loading screen covers it).
    let waiting = if loco.tick == 0 {
        "the server to place us (its collision under the spawn)"
    } else if level.as_ref().is_some_and(|l| l.phase != crate::world::LevelPhase::Ready) {
        "the local world's initial set"
    } else if wc.as_ref().is_some_and(|wc| !wc.ground_ready(pos.0)) {
        "local collision under the spawn"
    } else if !sync.as_ref().is_some_and(|s| s.is_synced()) {
        // Released only once our tick runs ahead of the server's: before that, inputs reach the
        // server after it simulated their ticks (it repeats stale ones) and every early state
        // mismatches the prediction. The loading screen holds until we're placed.
        "the clock sync with the server"
    } else {
        ""
    };
    if loco.tick != 0 && wait.server_placed.is_none() {
        wait.server_placed = Some(now);
        info!("net: the server placed us {:.1} s after joining", now - joined);
    }
    if !waiting.is_empty() {
        if now >= wait.next_log {
            wait.next_log = now + 2.0;
            info!("net: not placed yet ({:.1} s after joining): waiting for {waiting}", now - joined);
        }
        return;
    }
    let t0 = *since.get_or_insert(now);
    let hit = spatial.cast_ray(pos.0, Dir3::NEG_Y, FLOAT_HEIGHT + 2.0, true, &SpatialQueryFilter::from_excluded_entities([e]).with_mask(avian3d::prelude::LayerMask(!crate::net::creature_proxy::PROXY_LAYER)));
    if hit.is_none() && now - t0 < 15.0 {
        if now >= wait.next_log {
            wait.next_log = now + 2.0;
            info!("net: not placed yet ({:.1} s after joining): waiting for a ground collider under us", now - joined);
        }
        return; // colliders enter the query pipeline after a physics step
    }
    if hit.is_none() {
        warn!("net: no ground under the local player after 15 s; enabling physics anyway");
    }
    commands.entity(e).insert(Character);
    status.placed_at = Some(now);
    let server = wait.server_placed.map_or(0.0, |s| s - joined);
    info!(
        "net: local player placed at ({:.2}, {:.2}, {:.2}), {:.1} s after joining (server placement {server:.1} s, then {:.1} s locally)",
        pos.x,
        pos.y - FLOAT_HEIGHT,
        pos.z,
        now - joined,
        now - joined - server
    );
}

/// [`place_local_player`]'s timeline (for its logs).
#[derive(Default)]
struct PlaceWait {
    /// The [`session`] this timeline belongs to.
    session: u32,
    joined: Option<f32>,
    server_placed: Option<f32>,
    next_log: f32,
}

/// Live `PlayerInput` â†’ the networked action state (none until placed).
fn write_net_input(mut q: Query<(&PlayerInput, &mut ActionState<PlayerInput>, Has<Character>), With<InputMarker<PlayerInput>>>) {
    for (input, mut net, placed) in &mut q {
        let want = if placed { input.clone() } else { input.neutral() };
        if net.0 != want {
            net.0 = want;
        }
    }
}

/// Least game time one slow frame may always simulate (6 ticks at 60 Hz; see [`adapt_catch_up`]).
const MAX_CATCH_UP: std::time::Duration = std::time::Duration::from_millis(100);
/// Bevy's own default (15 ticks): the online floor.
const MAX_CATCH_UP_CEIL: std::time::Duration = std::time::Duration::from_millis(250);
/// Online ceiling while ticks are cheap (30 ticks).
const MAX_CATCH_UP_CHEAP: std::time::Duration = std::time::Duration::from_millis(500);
/// Fixed-loop CPU one catch-up frame may spend (ms).
const CATCH_UP_BUDGET_MS: f32 = 40.0;

/// Simulation cost tracking for [`adapt_catch_up`]: this frame's rollback replay and fixed loop.
#[derive(Resource)]
struct CatchUp {
    t0: std::time::Instant,
    /// Ticks simulated this frame (replayed + new: `FixedFirst` runs in both).
    ticks: u32,
    /// Rollback replay time this frame (ms), and the ticks it replayed.
    rollback_ms: f32,
    replay_ticks: u32,
    replay_mark: u32,
    /// Per-tick cost (ms), peak-held with a ~2 s decay.
    tick_ms: f32,
    /// Real frame time (s), smoothed over ~1 s.
    frame_s: f32,
    /// avian's transform sync already ran on a tick this frame.
    synced: bool,
    applied: std::time::Duration,
    /// Real time (s) until which the focus-regain cap applies ([`note_focus_regained`]).
    focus_until: f32,
}

impl Default for CatchUp {
    fn default() -> Self {
        Self { t0: std::time::Instant::now(), ticks: 0, rollback_ms: 0.0, tick_ms: 0.0, replay_ticks: 0, replay_mark: 0, frame_s: DT, synced: false, applied: MAX_CATCH_UP, focus_until: 0.0 }
    }
}

fn catch_up_frame_start(mut c: ResMut<CatchUp>) {
    c.ticks = 0;
    c.rollback_ms = 0.0;
    c.replay_ticks = 0;
    c.synced = false;
}

fn catch_up_rollback_start(mut c: ResMut<CatchUp>) {
    c.t0 = std::time::Instant::now();
    c.replay_mark = c.ticks;
}

fn catch_up_rollback_end(mut c: ResMut<CatchUp>) {
    c.rollback_ms += c.t0.elapsed().as_secs_f32() * 1000.0;
    c.replay_ticks += c.ticks - c.replay_mark;
}

fn catch_up_loop_start(mut c: ResMut<CatchUp>) {
    c.t0 = std::time::Instant::now();
}

/// J2 (docs/research/flight-rendering.md): a flat 100 ms cap turned every streaming hitch into
/// a slow-fast wobble: a 200 ms frame advanced the world 100 ms (the broom visibly covered half
/// the distance) and lightyear's input timeline then ran 5 % fast for ~2 s to win the time back.
/// The cap exists against the "wedged broom" spiral (render-7 / render-7b: a slow frame ran more
/// catch-up ticks plus rollback replays, each costing several ms, which made the next frame
/// slower still), and that is a statement about the *cost of a tick*, not about one frame. So the
/// cap follows it: a frame may simulate as many ticks as fit in [`CATCH_UP_BUDGET_MS`] at the
/// recent worst per-tick cost (rollback replays included). Cheap ticks (normal flight: well under
/// 1 ms) catch a lone 200 ms hitch up in full; expensive ticks, or a client that is slow frame
/// after frame (smoothed frame time over 50 ms: a spiral in the making, whatever the tick costs),
/// stay at the 100 ms floor.
///
/// **Measured against prediction (2026-10-04), so no longer the default.** Any cap below the frame
/// time throws game time away, and lightyear's tick count does not lose it: the client's tick
/// numbers run on while fewer fixed steps ran, so its predicted position at a tick lacks the
/// skipped motion and every clipped frame becomes a rollback. A headless flyer padded to 60-200 ms
/// frames (`OPENHL_SLOW_FRAME_MS=60,200`, `OPENHL_NET_DIAG=1`): with the 100 ms floor, 278
/// rollbacks / 218 snaps in 240 s, each with *identical* replicated flight state and the server
/// ~1 m ahead (= the skipped ticks x 4.6 m/s climb); at Bevy's 250 ms, 0 in cruise. The replays a
/// rollback costs (~depth ticks) are what the cap meant to save, so clipping was net-negative
/// online, and render-7b's spiral (53-109 ticks resimulated per 5 s) was partly made by it. The
/// tick costs it guarded against (wedged-broom contacts, collider bookkeeping) are fixed at the
/// source (wall slide, play.rs's in-place tree + mass pass). Online: 250 ms. This adaptive rule
/// stays behind `OPENHL_CATCHUP_ADAPTIVE=1`.
fn adapt_catch_up(mut c: ResMut<CatchUp>, mut t: ResMut<Time<Virtual>>, real: Res<Time<Real>>) {
    let dt = real.delta_secs().min(1.0);
    c.frame_s += (dt - c.frame_s) * (dt / 1.0).min(1.0);
    if c.ticks > 0 {
        let per = (c.t0.elapsed().as_secs_f32() * 1000.0 + c.rollback_ms) / c.ticks as f32;
        let decay = (-dt / 2.0).exp();
        c.tick_ms = per.max(c.tick_ms * decay);
    }
    if env_flag("OPENHL_CATCHUP_FIXED") || env_flag("OPENHL_CATCHUP_250") {
        return;
    }
    let want = if real.elapsed_secs() < c.focus_until {
        // Just refocused: the window's first frames (cursor grab, swapchain, the frames queued
        // while the compositor held it) run 150-300 ms, and each simulated 9-17 catch-up ticks
        // (owner's RC55b log, 119.6-121.2 s). Six ticks a frame for FOCUS_CATCHUP_SECS; the
        // skipped time costs at most a rollback, once, instead of feeding the next slow frame.
        MAX_CATCH_UP
    } else if !env_flag_cached_catch_up() {
        // Default (render-25, 2026-10-04: its only two flight snaps, 2.5 / 4.0 m, came with the
        // run's only frames over 250 ms, 316 and 446 ms): a frame over the cap still drops game time
        // and costs one rollback, so while ticks are cheap the cap reaches 500 ms. Never below 250.
        let ticks = (CATCH_UP_BUDGET_MS / c.tick_ms.max(0.05)).floor();
        std::time::Duration::from_secs_f32(ticks * DT).clamp(MAX_CATCH_UP_CEIL, MAX_CATCH_UP_CHEAP)
    } else if c.frame_s > 0.05 {
        MAX_CATCH_UP
    } else {
        let ticks = (CATCH_UP_BUDGET_MS / c.tick_ms.max(0.05)).floor();
        std::time::Duration::from_secs_f32(ticks * DT).clamp(MAX_CATCH_UP, MAX_CATCH_UP_CEIL)
    };
    // Whole ticks only, and only on a real change.
    if (want.as_secs_f32() - c.applied.as_secs_f32()).abs() >= DT * 0.5 {
        c.applied = want;
        t.set_max_delta(want);
    }
}

/// Seconds after a focus regain during which one frame simulates at most [`MAX_CATCH_UP`].
const FOCUS_CATCHUP_SECS: f32 = 2.0;

/// Baseline frame-time pass: starts the focus-regain window of [`adapt_catch_up`].
/// `OPENHL_FOCUS_CATCHUP_CAP=0`: off (Bevy's 250-500 ms cap applies as before).
fn note_focus_regained(mut focused: MessageReader<bevy::window::WindowFocused>, mut c: ResMut<CatchUp>, real: Res<Time<Real>>) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let regained = focused.read().filter(|e| e.focused).count() > 0;
    if regained && *ON.get_or_init(|| std::env::var("OPENHL_FOCUS_CATCHUP_CAP").map_or(true, |v| v != "0")) {
        c.focus_until = real.elapsed_secs() + FOCUS_CATCHUP_SECS;
    }
}

/// `OPENHL_CATCHUP_ADAPTIVE=1`: [`adapt_catch_up`] drives the cap (A/B only; the cost is still
/// measured either way).
fn env_flag_cached_catch_up() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| env_flag("OPENHL_CATCHUP_ADAPTIVE"))
}

/// Fixed lead margin (ticks) over RTT/2 + 4 x jitter: lightyear's default 1, plus
/// one tick of slack for a frame that sends a little late.
const INPUT_MARGIN_MIN_TICKS: f32 = 2.0;

/// Our input timeline: no input delay (the local character never waits), and a
/// lead margin of `margin` ticks.
///
/// `max_error_margin` (lightyear: 10 ticks): beyond it the timeline *resyncs*, i.e. jumps its tick
/// without simulating, which shows as a rollback of 0 ticks and a snap the size of the jump.
/// flightmv-4's one post-settle snap (3.75 m, "rollbacks 1 (0 ticks)") sat on a 286 ms stall:
/// the stall alone moves the sync objective by more than 10 ticks (the objective carries 4x the
/// measured jitter, and a stalled frame reads as jitter), although the frame itself catches up in
/// full under the 250-500 ms catch-up cap. **Hypothesis, unverified** (a headless bot with 300 ms
/// stalls every 150 frames never resynced): so the default stays lightyear's 10 and
/// `OPENHL_RESYNC_TICKS=<n>` is the experiment; `OPENHL_NET_DIAG=1` logs every tick jump.
fn input_timeline(margin: f32) -> InputTimelineConfig {
    InputTimelineConfig::default()
        .with_input_delay(InputDelayConfig::no_input_delay())
        .with_sync_config(lightyear::prelude::SyncConfig { jitter_margin: margin, max_error_margin: resync_ticks(), ..default() })
}

/// Sync offset (ticks) beyond which the input timeline resyncs (see [`input_timeline`]).
const RESYNC_TICKS: f32 = 10.0;

fn resync_ticks() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_RESYNC_TICKS").ok().and_then(|v| v.parse().ok()).unwrap_or(RESYNC_TICKS))
}

/// A client renders and sends once per frame, so at low fps a whole burst of
/// ticks leaves at the frame's end and the first of them reach the server after it
/// simulated them (their inputs are lost: missed key presses, a character that
/// doesn't move). The lead margin tracks the recent worst frame time: the client
/// simply runs that much further ahead of the server (more prediction, no added
/// input latency).
fn adapt_input_margin(mut commands: Commands, time: Res<Time<Real>>, mut peak: Local<f32>, mut applied: Local<f32>, mut next: Local<f32>) {
    let dt = time.delta_secs().min(0.5);
    // Peak-hold with a ~3 s decay.
    *peak = dt.max(*peak * (-time.delta_secs() / 3.0).exp());
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 0.5;
    if *applied == 0.0 {
        *applied = INPUT_MARGIN_MIN_TICKS;
    }
    let target = (INPUT_MARGIN_MIN_TICKS + (*peak / DT).ceil()).clamp(INPUT_MARGIN_MIN_TICKS, 16.0);
    // Step at most +2 / -1 tick per 0.5 s (`OPENHL_MARGIN_STEP_FREE=1`: A/B, the old jump). The
    // margin is part of lightyear's sync objective, and a jump of `max_error_margin` (10 ticks) or
    // more makes it *resync* (a tick jump) instead of speeding up: flightmv-3's only two flight
    // snaps (2.5 m / 9 ticks, 2.75 m / 13 ticks) each followed a 6 -> 16 / 10 -> 16 jump on a
    // 246 / 263 ms frame. A ramp is absorbed by the 1.05x speed-up instead.
    let want = if env_flag("OPENHL_MARGIN_STEP_FREE") { target } else { target.clamp(*applied - 1.0, *applied + 2.0) };
    if (want - *applied).abs() >= 1.0 {
        info!("net: input lead margin {:.0} -> {want:.0} ticks (target {target:.0}, worst recent frame {:.0} ms)", *applied, *peak * 1000.0);
        *applied = want;
        commands.insert_resource(input_timeline(want));
    }
}

/// `Transform := Position/Rotation` for every server-replicated entity right
/// before physics (see the module docs).
fn pin_transforms(mut q: Query<(&Position, &Rotation, &mut Transform), With<Remote>>) {
    for (p, r, mut tf) in &mut q {
        if tf.translation != p.0 || tf.rotation != r.0 {
            tf.translation = p.0;
            tf.rotation = r.0;
        }
    }
}

/// The local body before this frame's rollback check: position, rotation, flight bank / pitch.
#[derive(Resource, Default)]
struct PreRollback(Option<(Vec3, Quat, Vec2)>);

fn sample_before_rollback(mut pre: ResMut<PreRollback>, player: Query<(&Position, &Rotation, Option<&shared::flight::Flight>), (With<LocalPlayer>, With<Character>)>) {
    pre.0 = player.single().ok().map(|(p, r, f)| (p.0, r.0, f.map_or(Vec2::ZERO, |f| Vec2::new(f.bank, f.pitch))));
}

/// Body yaw (rad) of a rotation, `PlayerInput::yaw` convention.
fn yaw_of(r: Quat) -> f32 {
    let f = r * Vec3::NEG_Z;
    f32::atan2(-f.x, -f.z)
}

fn wrap_pi(a: f32) -> f32 {
    (a + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI
}

/// A rollback moved the local body: keep drawing it where it was and let the
/// difference decay (or snap if it's big).
fn measure_correction(
    pre: Res<PreRollback>,
    mut stats: ResMut<NetStats>,
    mut player: Query<(&Position, &Rotation, Option<&shared::flight::Flight>, &mut VisualOffset), (With<LocalPlayer>, With<Character>)>,
) {
    let (Some((before, rot_before, att_before)), Ok((pos, rot, flight, mut off))) = (pre.0, player.single_mut()) else { return };
    // Rotation (WP-FL6): yaw and the flight attitude glide back like the position does.
    let dyaw = wrap_pi(yaw_of(rot_before) - yaw_of(rot.0));
    if dyaw.abs() > 1e-4 {
        off.yaw = if dyaw.abs() > SNAP_RAD { 0.0 } else { wrap_pi(off.yaw + dyaw).clamp(-SNAP_RAD, SNAP_RAD) };
    }
    if let Some(f) = flight {
        let datt = att_before - Vec2::new(f.bank, f.pitch);
        if datt.length_squared() > 1e-8 {
            off.bank = (off.bank + datt.x).clamp(-SNAP_RAD, SNAP_RAD);
            off.pitch = (off.pitch + datt.y).clamp(-SNAP_RAD, SNAP_RAD);
        }
    }
    let delta = before - pos.0;
    let d = delta.length();
    if d < 1e-4 {
        return;
    }
    stats.corrections += 1;
    stats.correction_sum += d;
    stats.correction_max = stats.correction_max.max(d);
    if d > SNAP_M {
        stats.snaps += 1;
        off.world = Vec3::ZERO;
        warn!("net: correction of {d:.2} m: snapping");
    } else {
        off.world = (off.world + delta).clamp_length_max(SNAP_M);
    }
}

fn apply_visual_offset(
    time: Res<Time>,
    mut bodies: Query<(&Transform, &mut VisualOffset, &mut crate::camera::PivotOffset, &Children), With<LocalPlayer>>,
    mut visuals: Query<&mut Transform, (With<crate::play::PlayerVisual>, Without<LocalPlayer>)>,
) {
    let k = (-time.delta_secs() / OFFSET_TAU_S).exp();
    for (body, mut off, mut pivot, children) in &mut bodies {
        off.world *= k;
        if off.world.length_squared() < 1e-8 {
            off.world = Vec3::ZERO;
        }
        let o = &mut *off;
        for a in [&mut o.yaw, &mut o.bank, &mut o.pitch] {
            *a *= k;
            if a.abs() < 1e-5 {
                *a = 0.0;
            }
        }
        let local = body.rotation.inverse() * off.world;
        if local != off.applied {
            for c in children.iter() {
                if let Ok(mut v) = visuals.get_mut(c) {
                    v.translation += local - off.applied;
                }
            }
            off.applied = local;
        }
        if pivot.0 != off.world {
            pivot.0 = off.world;
        }
    }
}

// ---------------------------------------------------------------------------
// Remote players: snapshot interpolation
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct Snap {
    tick: u32,
    pos: Vec3,
    rot: Quat,
    vel: Vec3,
    grounded: bool,
    /// M3b: mode / gait / bank / pitch.
    fl: FlightView,
}

/// M3b: a remote player's flight attitude (from [`NetLoco`]).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FlightView {
    pub mode: MoveMode,
    pub gait: BroomGait,
    pub bank: f32,
    pub pitch: f32,
    /// M3b: which creature is mounted; a plain edge, never blended.
    pub mount_kind: MountKind,
    /// M4a: sitting in a real seat (NPCs only); a plain edge, never blended.
    pub seated: bool,
    /// Traversal polish: the scripted stretch (a plain edge) and the wading amount (blended).
    pub phase: shared::flight::MovePhase,
    pub wading: f32,
}

impl FlightView {
    fn lerp(a: Self, b: Self, u: f32) -> Self {
        let n = if u < 0.5 { a } else { b };
        // Across a mount/dismount, don't blend attitude with the ground zeros.
        if a.mode != b.mode {
            return n;
        }
        Self { bank: a.bank + (b.bank - a.bank) * u, pitch: a.pitch + (b.pitch - a.pitch) * u, wading: a.wading + (b.wading - a.wading) * u, ..n }
    }
}

/// Server states of one remote player, oldest first.
#[derive(Component, Default)]
pub struct RemoteSnapshots {
    buf: VecDeque<Snap>,
    /// We were extrapolating past the newest snapshot when the next one arrived.
    was_extrapolating: bool,
}

/// Where a remote player is drawn this frame (body origin), and how it moves.
#[derive(Component, Clone, Copy, Debug, Default)]
pub struct RemoteView {
    pub pos: Vec3,
    pub rot: Quat,
    pub vel: Vec3,
    pub grounded: bool,
    pub extrapolating: bool,
    /// M3b: flight attitude at the render time.
    pub fl: FlightView,
    /// Displayed = target + offset (hides discontinuities; decays).
    offset: Vec3,
    last_target: Option<Vec3>,
}

impl RemoteView {
    pub fn locomotion(&self) -> Locomotion {
        let fwd = self.rot * Vec3::NEG_Z;
        Locomotion {
            ground_speed: Vec2::new(self.vel.x, self.vel.z).length(),
            velocity: self.vel,
            grounded: self.grounded,
            vertical_speed: self.vel.y,
            facing_yaw: f32::atan2(-fwd.x, -fwd.z),
            mode: self.fl.mode,
            gait: self.fl.gait,
            bank: self.fl.bank,
            pitch: self.fl.pitch,
            mount_kind: self.fl.mount_kind,
            seated: self.fl.seated,
            phase: self.fl.phase,
            wading: self.fl.wading,
        }
    }
}

/// M09: the server sends one compact [`NetState`] per body (`server::netstate`). Rebuild
/// `NetLoco` from it on every body, and `Position` / `Rotation` / `LinearVelocity` on the bodies we
/// don't predict (our own arrive as avian components, only to us). `NetLoco` changes only when its
/// fields do, so `Changed<NetLoco>` still means "a new server stamp".
#[allow(clippy::type_complexity)]
pub fn apply_net_state(
    mut commands: Commands,
    mut q: Query<
        (Entity, &NetState, Option<&mut NetLoco>, Option<&mut Position>, Option<&mut Rotation>, Option<&mut LinearVelocity>, Has<Predicted>, Has<Controlled>),
        Changed<NetState>,
    >,
) {
    for (e, st, loco, pos, rot, vel, predicted, controlled) in &mut q {
        let new = st.loco();
        match loco {
            Some(mut l) => {
                l.set_if_neq(new);
            }
            None => {
                commands.entity(e).try_insert(new);
            }
        }
        if predicted || controlled {
            continue;
        }
        let (p, r, v) = (st.position(), st.rotation(), st.velocity());
        match (pos, rot, vel) {
            (Some(mut pos), Some(mut rot), Some(mut vel)) => {
                pos.0 = p;
                rot.0 = r;
                vel.0 = v;
            }
            _ => {
                commands.entity(e).try_insert((Position(p), Rotation(r), LinearVelocity(v)));
            }
        }
    }
}

/// Our own server-stamped state also feeds the server clock, so [`RenderTick`] runs when no other
/// player is in range (world effects — thaws, burn fronts, ground marks, throws — are timed on it).
fn local_clock_sample(time: Res<Time<Real>>, mut clock: ResMut<ServerClock>, q: Query<&NetLoco, (With<LocalPlayer>, Changed<NetLoco>)>) {
    let now = time.elapsed_secs_f64();
    for loco in &q {
        if loco.tick == 0 {
            continue;
        }
        let sample = now - loco.tick as f64 * DT as f64;
        let offset = match clock.offset {
            Some(o) if sample >= o => o + (sample - o) * 0.002,
            _ => sample,
        };
        clock.offset = Some(offset);
        clock.late = clock.late.max(sample - offset);
    }
}

/// New server states of remote players â†’ their snapshot buffers + the server clock.
fn capture_snapshots(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut clock: ResMut<ServerClock>,
    mut stats: ResMut<NetStats>,
    mut q: Query<
        (Entity, &NetLoco, &Position, &Rotation, &LinearVelocity, Option<&mut RemoteSnapshots>),
        (With<Remote>, With<PlayerName>, Without<Predicted>, Changed<NetLoco>),
    >,
) {
    let now = time.elapsed_secs_f64();
    for (e, loco, pos, rot, vel, snaps) in &mut q {
        let fl = FlightView {
            mode: loco.mode,
            gait: loco.gait,
            bank: loco.bank,
            pitch: loco.pitch,
            mount_kind: loco.mount_kind,
            seated: loco.seated,
            phase: loco.phase,
            wading: loco.wading as f32 / 255.0,
        };
        let snap = Snap { tick: loco.tick, pos: pos.0, rot: rot.0, vel: vel.0, grounded: loco.grounded, fl };
        if loco.tick == 0 {
            continue; // not placed by the server yet
        }
        // An entity's first state can be old (a standing crowd NPC is stamped once, when it
        // was placed; docs/design/npc-schedules.md): only later, live states time the server clock.
        let Some(mut s) = snaps else {
            let mut s = RemoteSnapshots::default();
            s.buf.push_back(snap);
            commands.entity(e).try_insert((s, RemoteView { pos: snap.pos, rot: snap.rot, ..default() }));
            continue;
        };
        // Clock: the fastest packets define the offset; drift slowly toward later ones.
        let sample = now - loco.tick as f64 * DT as f64;
        let offset = match clock.offset {
            Some(o) if sample >= o => o + (sample - o) * 0.002,
            _ => sample,
        };
        clock.offset = Some(offset);
        // How late this one is (network jitter + our frame time + the send interval).
        clock.late = clock.late.max(sample - offset);
        let Some(last) = s.buf.back().copied() else {
            s.buf.push_back(snap);
            continue;
        };
        if snap.tick <= last.tick {
            continue; // stale or duplicate
        }
        if s.was_extrapolating {
            // How far off was the extrapolation we drew for this tick?
            let dt = ((snap.tick - last.tick) as f32 * DT).min(MAX_EXTRAPOLATE_S);
            let guess = last.pos + extrap_vel(&last) * dt;
            let err = guess.distance(snap.pos);
            stats.extrap_err_n += 1;
            stats.extrap_err_sum += err;
            stats.extrap_err_max = stats.extrap_err_max.max(err);
            s.was_extrapolating = false;
        }
        s.buf.push_back(snap);
        while s.buf.len() > 2 && s.buf.front().is_some_and(|f| snap.tick.saturating_sub(f.tick) > 120) {
            s.buf.pop_front();
        }
    }
}

/// Grounded players don't extrapolate vertically (float-spring noise would sink them).
fn extrap_vel(s: &Snap) -> Vec3 {
    if s.grounded { s.vel.with_y(0.0) } else { s.vel }
}

fn hermite(p0: Vec3, m0: Vec3, p1: Vec3, m1: Vec3, t: f32) -> Vec3 {
    let (t2, t3) = (t * t, t * t * t);
    p0 * (2.0 * t3 - 3.0 * t2 + 1.0) + m0 * (t3 - 2.0 * t2 + t) + p1 * (-2.0 * t3 + 3.0 * t2) + m1 * (t3 - t2)
}

/// Samples each remote buffer `interp_ms` behind the estimated server clock.
fn sample_remotes(
    time: Res<Time<Real>>,
    settings: Res<NetSettings>,
    mut clock: ResMut<ServerClock>,
    mut stats: ResMut<NetStats>,
    mut status: ResMut<NetStatus>,
    mut render_tick: ResMut<RenderTick>,
    mut q: Query<(&mut RemoteSnapshots, &mut RemoteView)>,
) {
    status.remote_players = q.iter().count();
    let Some(offset) = clock.offset else { return };
    let now = time.elapsed_secs_f64();
    let dt_frame = time.delta_secs();
    // Adaptive delay: the floor, or the recent worst lateness plus one tick.
    let dt64 = dt_frame as f64;
    clock.late *= (-dt64 / 2.0).exp();
    // (Capped: a multi-second hitch must not leave everyone a second behind.)
    let target = (settings.args.interp_ms as f64 / 1000.0).max((clock.late + DT as f64).min(MAX_INTERP_DELAY_S));
    clock.delay = if clock.delay == 0.0 {
        target
    } else if target > clock.delay {
        // Catch up within ~0.25 s (remote time runs slower meanwhile).
        (clock.delay + dt64 * 0.5).min(target)
    } else {
        (clock.delay - dt64 * 0.05).max(target)
    };
    stats.delay_max = stats.delay_max.max(clock.delay as f32);
    let rt = ((now - offset - clock.delay) / DT as f64) as f32;
    render_tick.0 = rt;
    for (mut snaps, mut view) in &mut q {
        let (Some(first), Some(newest)) = (snaps.buf.front().copied(), snaps.buf.back().copied()) else { continue };
        let (target, rot, vel, grounded, extrapolating, fl) = if rt >= newest.tick as f32 {
            let ahead = (rt - newest.tick as f32) * DT;
            let e = ahead.min(MAX_EXTRAPOLATE_S);
            let v = extrap_vel(&newest);
            // Past the extrapolation window: hold still (idle) until data returns.
            let vel = if ahead > MAX_EXTRAPOLATE_S { Vec3::ZERO } else { v };
            (newest.pos + v * e, newest.rot, vel, newest.grounded, ahead > 0.0, newest.fl)
        } else if rt <= first.tick as f32 {
            (first.pos, first.rot, first.vel, first.grounded, false, first.fl)
        } else {
            let i = snaps.buf.iter().position(|s| s.tick as f32 > rt).unwrap_or(snaps.buf.len() - 1);
            let (a, b) = (snaps.buf[i - 1], snaps.buf[i]);
            let span = (b.tick - a.tick) as f32;
            let u = ((rt - a.tick as f32) / span).clamp(0.0, 1.0);
            let h = span * DT;
            let p = hermite(a.pos, a.vel * h, b.pos, b.vel * h, u);
            (p, a.rot.slerp(b.rot, u), a.vel.lerp(b.vel, u), if u < 0.5 { a.grounded } else { b.grounded }, false, FlightView::lerp(a.fl, b.fl, u))
        };
        snaps.was_extrapolating = extrapolating;
        // A standing crowd NPC sends one state and nothing after (docs/design/npc-schedules.md):
        // holding it isn't extrapolation worth reporting.
        if snaps.buf.len() > 1 {
            stats.remote_frames += 1;
            stats.remote_extrap_frames += extrapolating as u32;
        }
        // Discontinuity (beyond what the velocity explains) â†’ absorb into the offset.
        if let Some(prev) = view.last_target {
            let pop = (target - prev) - vel * dt_frame;
            let d = pop.length();
            stats.pop_max = stats.pop_max.max(d);
            if d > REMOTE_SNAP_M {
                view.offset = Vec3::ZERO;
            } else if d > 0.05 {
                view.offset -= pop;
            }
        }
        view.offset *= (-dt_frame / OFFSET_TAU_S).exp();
        view.last_target = Some(target);
        view.pos = target + view.offset;
        view.rot = rot;
        view.vel = vel;
        view.grounded = grounded;
        view.extrapolating = extrapolating;
        view.fl = fl;
    }
}

// ---------------------------------------------------------------------------
// Stats
// ---------------------------------------------------------------------------

fn log_stats(
    time: Res<Time<Real>>,
    settings: Res<NetSettings>,
    mut stats: ResMut<NetStats>,
    mut status: ResMut<NetStatus>,
    metrics: Option<Res<PredictionMetrics>>,
    mut client: Query<(&LinkTraffic, Option<&PingManager>, &mut MessageSender<ClientReport>), (With<NetClient>, With<Connected>)>,
    player: Query<(&Position, &Locomotion), With<LocalPlayer>>,
) {
    stats.frames += 1;
    let now = time.elapsed_secs();
    let Ok((traffic, ping, mut tx)) = client.single_mut() else {
        stats.window_start = now;
        return;
    };
    status.rtt_ms = ping.map_or(0.0, |p| p.rtt().as_secs_f32() * 1000.0);
    let dt = now - stats.window_start;
    if dt < settings.args.stats_secs {
        return;
    }
    let (rb, rbt) = metrics.map_or((0, 0), |m| (m.rollbacks, m.rollback_ticks));
    let s = &mut *stats;
    let report = ClientReport {
        rtt_ms: status.rtt_ms,
        rollbacks: rb.wrapping_sub(s.last_rollbacks.0),
        rollback_ticks: rbt.wrapping_sub(s.last_rollbacks.1),
        corrections: s.corrections,
        correction_mean_m: if s.corrections > 0 { s.correction_sum / s.corrections as f32 } else { 0.0 },
        correction_max_m: s.correction_max,
        snaps: s.snaps,
        remote_extrapolating_pct: 100.0 * s.remote_extrap_frames as f32 / s.remote_frames.max(1) as f32,
        remote_extrap_err_mean_m: if s.extrap_err_n > 0 { s.extrap_err_sum / s.extrap_err_n as f32 } else { 0.0 },
        remote_extrap_err_max_m: s.extrap_err_max,
        remote_pop_max_m: s.pop_max,
        remote_delay_ms: s.delay_max * 1000.0,
        bytes_in_per_s: (traffic.bytes_in - s.last_traffic.bytes_in) as f32 / dt,
        bytes_out_per_s: (traffic.bytes_out - s.last_traffic.bytes_out) as f32 / dt,
        fps: s.frames as f32 / dt,
    };
    let (pos, speed) = player.single().map_or((Vec3::NAN, 0.0), |(p, l)| (p.0, l.ground_speed));
    info!(
        "net stats: rtt {:.0} ms | rollbacks {} ({} ticks) | corrections n={} mean {:.3} m max {:.3} m snaps {} | remotes {}: delay {:.0} ms, extrapolating {:.1} %, extrap err mean {:.3} max {:.3} m, max pop {:.3} m | in {:.1} KB/s out {:.1} KB/s | {:.0} fps | me ({:.1}, {:.1}, {:.1}) {speed:.1} m/s",
        report.rtt_ms,
        report.rollbacks,
        report.rollback_ticks,
        report.corrections,
        report.correction_mean_m,
        report.correction_max_m,
        report.snaps,
        status.remote_players,
        report.remote_delay_ms,
        report.remote_extrapolating_pct,
        report.remote_extrap_err_mean_m,
        report.remote_extrap_err_max_m,
        report.remote_pop_max_m,
        report.bytes_in_per_s / 1024.0,
        report.bytes_out_per_s / 1024.0,
        report.fps,
        pos.x,
        pos.y - FLOAT_HEIGHT,
        pos.z,
    );
    tx.send::<ReliableChannel>(report);
    *s = NetStats { window_start: now, last_rollbacks: (rb, rbt), last_traffic: *traffic, ..default() };
}

#[cfg(test)]
mod net_state_tests {
    use super::*;

    /// M09 initialise-in-World: a remote body gets `NetLoco` and its avian body from `NetState`;
    /// our own (controlled) body only gets `NetLoco`, its body stays the predicted one.
    #[test]
    fn net_state_rebuilds_remote_bodies_only() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_systems(Update, apply_net_state);
        let loco = NetLoco { tick: 42, grounded: true, ..default() };
        let st = NetState::encode(&loco, Vec3::new(3.0, 1.0, -2.0), Quat::from_rotation_y(0.7), Vec3::new(1.5, 0.0, 0.0));
        let remote = app.world_mut().spawn(st).id();
        let mine = app.world_mut().spawn((st, Controlled, Position(Vec3::new(9.0, 9.0, 9.0)))).id();
        app.update();
        let w = app.world();
        assert_eq!(w.get::<NetLoco>(remote).map(|l| l.tick), Some(42));
        assert!(w.get::<Position>(remote).is_some_and(|p| p.0.distance(Vec3::new(3.0, 1.0, -2.0)) < 0.002));
        assert!(w.get::<LinearVelocity>(remote).is_some_and(|v| (v.0.x - 1.5).abs() < 0.01));
        assert_eq!(w.get::<NetLoco>(mine).map(|l| l.tick), Some(42));
        assert_eq!(w.get::<Position>(mine).map(|p| p.0), Some(Vec3::new(9.0, 9.0, 9.0)));
        assert!(w.get::<Rotation>(mine).is_none());
    }
}

#[cfg(test)]
mod disconnect_tests {
    use super::*;

    #[test]
    fn reasons_read_as_sentences_not_debug_dumps() {
        let cases = [
            DisconnectedReason::ByPeer(None),
            DisconnectedReason::TransportError("ConnectionTimedOut".into()),
            DisconnectedReason::TransportError("ConnectionDenied".into()),
            DisconnectedReason::LinkFailed(UnlinkReason::ServerStopped),
            DisconnectedReason::Unknown,
        ];
        for r in &cases {
            let t = disconnect_sentence(r);
            assert!(!t.contains("Some(") && !t.contains("TransportError") && !t.contains("ByPeer"), "{t}");
        }
        assert!(disconnect_sentence(&cases[1]).contains("stopped answering"));
    }

    #[test]
    fn shutdown_notice_and_kicks() {
        assert_eq!(kick_sentence("1.2.3.4:5000", "server shutting down"), "1.2.3.4:5000 is shutting down");
        assert_eq!(kick_sentence("h:5000", "Server shutting down: back in 5 minutes"), "h:5000 is shutting down: back in 5 minutes");
        assert_eq!(kick_sentence("h:5000", "kicked by admin"), "h:5000 removed you from the game: kicked by admin");
    }

    #[test]
    fn silence_watch_fires_only_on_quiet_running_links() {
        let mut w = SilenceWatch::default();
        let mut t = 10.0;
        assert!(!w.silent(t, 5, 6.0));
        // Quiet, but frames keep running (0.5 s steps): fires once 6 s have passed.
        let mut fired_at = None;
        for _ in 0..20 {
            t += 0.5;
            if w.silent(t, 5, 6.0) {
                fired_at = Some(t);
                break;
            }
        }
        assert_eq!(fired_at, Some(16.0));
        // A packet resets the window.
        let mut w = SilenceWatch::default();
        assert!(!w.silent(0.0, 1, 6.0));
        assert!(!w.silent(0.5, 1, 6.0));
        for i in 1..=20 {
            assert!(!w.silent(0.5 + i as f32 * 0.5, 1 + i, 6.0));
        }
        // A client-side stall (frame gap > 1 s) is not the server's silence.
        let mut w = SilenceWatch::default();
        assert!(!w.silent(0.0, 1, 6.0));
        assert!(!w.silent(30.0, 1, 6.0));
        assert!(!w.silent(35.0, 1, 6.0)); // gap again: still a fresh window
        assert!(!w.silent(35.5, 1, 6.0));
    }

    /// initialise-in-World: the notice and watch systems' parameters stay valid together.
    #[test]
    fn notice_and_watch_systems_initialise() {
        let mut world = World::new();
        let mut s = Schedule::default();
        s.add_systems((receive_notices, watch_connection).chain());
        s.initialize(&mut world).unwrap();
    }
}

#[cfg(test)]
mod focus_catch_up_tests {
    use super::*;

    /// Baseline frame-time pass: the focus-regain cap runs in a headless app (no window plugin, so
    /// nothing else registers `WindowFocused`: the first version crashed every headless bot), and
    /// a focus regain opens the capped window.
    #[test]
    fn focus_regain_system_runs_headless_and_opens_the_window() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .init_resource::<CatchUp>()
            .add_message::<bevy::window::WindowFocused>()
            .add_systems(First, note_focus_regained);
        app.update();
        assert_eq!(app.world().resource::<CatchUp>().focus_until, 0.0);
        app.world_mut().write_message(bevy::window::WindowFocused { window: Entity::PLACEHOLDER, focused: false });
        app.update();
        assert_eq!(app.world().resource::<CatchUp>().focus_until, 0.0, "losing focus does not cap");
        app.world_mut().write_message(bevy::window::WindowFocused { window: Entity::PLACEHOLDER, focused: true });
        app.update();
        assert!(app.world().resource::<CatchUp>().focus_until > 0.0);
    }
}

#[cfg(test)]
mod stair_layer_tests {
    use super::*;

    /// An object-owned client-only collider (a kinematic door leaf) pairs with nothing: not the
    /// static world around it (the per-tick narrow-phase pairs this removes), not the predicted
    /// player (as before); rays and casts still see it.
    #[test]
    fn object_colliders_pair_with_nothing_and_stay_queryable() {
        let o = object_only_layers();
        if o == shared::net::client_only_layers() {
            return; // OPENHL_OBJECT_COLLIDER_FILTERS=0 / OPENHL_NET_PREDICT_ALL_COLLIDERS=1
        }
        assert!(shared::net::client_only_layers().interacts_with(CollisionLayers::default()), "before: a door leaf paired with every static");
        assert!(!o.interacts_with(CollisionLayers::default()));
        assert!(!o.interacts_with(shared::net::predicted_player_layers()));
        assert!(!o.interacts_with(crate::world::colliders::blocker_layers(avian3d::prelude::LayerMask::DEFAULT.0)));
        for mask in [avian3d::prelude::LayerMask::ALL, crate::world::colliders::WITHOUT_BLOCKERS] {
            assert_ne!(o.memberships & mask, avian3d::prelude::LayerMask::NONE, "spatial queries keep seeing it");
        }
    }

    /// rc92 (owner log 2026-11-17 10:03: climbing the Grand Staircase with `grounded=0 anim=Fall`,
    /// 54-145 rollbacks per 5 s): a stair proxy the server simulates must keep the default layers
    /// the predicted player collides with, through the real observer and command order. Before,
    /// `SharedCollider` arrived one command after `ObjectOwned`, the observer tagged the proxy
    /// client-only and prediction fell through every flight. An ordinary object collider is still
    /// tagged client-only.
    #[test]
    fn shared_stair_proxies_stay_on_the_predicted_layers() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_observer(tag_client_only_collider);
        let (stair, door, old) = {
            let world = app.world_mut();
            let mut queue = bevy::ecs::world::CommandQueue::default();
            let mut commands = Commands::new(&mut queue, world);
            let stair = crate::objects::behave::spawn_shared_stair_collider(&mut commands, 0, Collider::cuboid(1.0, 0.2, 1.0), Transform::default()).id();
            let door = commands.spawn((RigidBody::Static, Collider::cuboid(1.0, 1.0, 0.1), crate::objects::ObjectOwned)).id();
            // The rc91 order (the marker one command later): the bug this pins.
            let old = commands.spawn((RigidBody::Static, Collider::cuboid(1.0, 0.2, 1.0), crate::objects::ObjectOwned)).id();
            commands.entity(old).insert(crate::objects::behave::SharedCollider);
            queue.apply(world);
            (stair, door, old)
        };
        app.update();
        assert_eq!(*app.world().get::<CollisionLayers>(stair).unwrap(), CollisionLayers::default(), "the stair proxy stays server-simulated");
        assert_eq!(*app.world().get::<CollisionLayers>(door).unwrap(), object_only_layers(), "an ordinary object collider is client-only");
        assert_eq!(*app.world().get::<CollisionLayers>(old).unwrap(), object_only_layers(), "rc91 order: tagged client-only (the owner's rollbacks)");
    }

    /// rc93 (owner log 2026-11-17 12:57, rc92 client + server: `grounded=0 anim=Fall` standing on
    /// `UpperMiddle` at (87.82, 17.5, -112.79), 78-151 rollbacks per 5 s): the tier streams a
    /// built flight in before the server's phase reaches the object, so its proxies are spawned
    /// offline (client-only, through the real observer); once the phase is there they must become
    /// the server-simulated ones. In rc92 they stayed client-only for as long as the flight stood.
    #[test]
    fn stair_proxies_spawned_before_the_server_phase_become_shared() {
        use crate::objects::behave::sync_stair_proxies;
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_observer(tag_client_only_collider);
        // UpperMiddle's first two sections (two proxies each), at the owner's flight.
        let cols: Vec<(usize, Collider, Transform)> = (0..2).flat_map(|s| (0..2).map(move |_| (s, Collider::cuboid(2.0, 0.2, 2.0), Transform::from_xyz(87.82, 17.0 + s as f32, -112.79)))).collect();
        let mut live = vec![];
        let sync = |app: &mut App, live: &mut Vec<(usize, Entity, bool)>, landed: usize, online: bool| {
            let world = app.world_mut();
            let mut queue = bevy::ecs::world::CommandQueue::default();
            let mut commands = Commands::new(&mut queue, world);
            sync_stair_proxies(&mut commands, &cols, live, landed, online, None);
            queue.apply(world);
            app.update();
        };
        // The tier is in, the phase is not: the local build's proxies, client-only.
        sync(&mut app, &mut live, 2, false);
        assert_eq!(live.len(), 4);
        let first: Vec<Entity> = live.iter().map(|l| l.1).collect();
        for &e in &first {
            assert_eq!(*app.world().get::<CollisionLayers>(e).unwrap(), object_only_layers(), "offline proxies are client-only");
        }
        // The phase arrives with the flight built: every proxy is now one the prediction stands on.
        sync(&mut app, &mut live, 2, true);
        assert_eq!(live.len(), 4);
        for l in &live {
            assert!(l.2, "live proxies are recorded as shared");
            assert_eq!(*app.world().get::<CollisionLayers>(l.1).unwrap(), CollisionLayers::default(), "the built flight's proxies are server-simulated once the phase is in");
        }
        for &e in &first {
            assert!(app.world().get_entity(e).is_err(), "the client-only proxy is gone");
        }
        assert_eq!(app.world_mut().query::<&Collider>().iter(app.world()).count(), 4, "no duplicate proxies");
        // Steady state: nothing respawns.
        let steady: Vec<Entity> = live.iter().map(|l| l.1).collect();
        sync(&mut app, &mut live, 2, true);
        assert_eq!(live.iter().map(|l| l.1).collect::<Vec<_>>(), steady);
        // Offline again (disconnected): back to client-only; apart: none.
        sync(&mut app, &mut live, 2, false);
        for l in &live {
            assert_eq!(*app.world().get::<CollisionLayers>(l.1).unwrap(), object_only_layers());
        }
        sync(&mut app, &mut live, 0, true);
        assert!(live.is_empty());
        assert_eq!(app.world_mut().query::<&Collider>().iter(app.world()).count(), 0);
    }
}
