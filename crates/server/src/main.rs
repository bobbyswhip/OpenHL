//! `openhl-server` — the M3 headless authoritative game server
//! (docs/design/M3-multiplayer.md).
//!
//! MinimalPlugins + avian physics + `shared::MovementPlugin` (fixed 60 Hz) +
//! lightyear's server over UDP/netcode. Clients send inputs only; the server
//! simulates every player with the same movement code the clients predict with,
//! and replicates the results (interest-managed by world region) at ~30 Hz.
//!
//! - **Join**: dev token = a name (`Hello` message); the player spawns around
//!   world.json's `player_start` (the courtyard) once the colliders under it are in.
//! - **Collision**: the static colliders of every region within 60 m of a player
//!   (`shared::worldcol`, the client tier loader's shapes, loaded headless).
//! - **Rooms**: one lightyear room per world region; a player is in its region's
//!   room, its client sees its region + neighbours (bounds within 40 m).
//! - **Console** (stdin): `/list`, `/tp <name> <x> <y> <z> | <other> | start`,
//!   `/kick <name> [reason]`, `/say <text>`, `/quit`.
//! - **Logs** every `--stats` s per client: RTT, bandwidth in/out, the client's own
//!   report (rollbacks, correction sizes, remote interpolation quality), position.

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

// NPC schedules & ambient life (docs/design/ambient-life.md): the Grand Staircase.
mod ambient;
mod voices;
mod auth;
// Stream G: the Gringotts vault and the goblin banker.
mod bank;
// Server hardening: the validation ledger, `/cheats` (docs/release/server-hosting.md).
mod cheats;
// Server hardening: parked bodies, rejoin take-back, quiet links (session.rs).
mod session;
// Server hardening: `/status`.
mod status;
// Server hardening: crash reports and guarded schedules (crash.rs).
mod crash;
// Potions, gathering & magical beasts (docs/design/potions-gathering.md).
mod beasts;
mod clock;
mod collectibles;
mod combat;
// Economy integrity (fun review 2026-10-31): the Dark flag's consequences and the Hospital Wing's spawn grace.
mod conduct;
// Contraband pass (fun review #12, #7): moonlit contraband, curfew seizure, the night smuggler.
mod contraband;
// Social pass (docs/design/social.md): study groups, nameplates, mentoring, formal duels.
mod groups;
// Room of Requirement decorating (protocol 0038, store migration 18): per-player Rooms, HL decor.
mod ror;
mod doors;
mod dungeon_loot;
mod dungeon_puzzles;
mod dungeon_world;
mod dungeons;
// Economy Stage A (docs/design/economy.md §10): the gold ledger, prices, budgeted taps.
mod economy;
// Economy Stage F: craft skills and mastery, the Loom's requests, house project donations.
mod crafts;
mod enemies;
// HL combat AI rules (tickets, perception, positioning, status) and combat barks.
mod enemy_ai;
mod enemy_barks;
mod floo;
// Flying Keys (HL COM_19 Daedalian Keys): one shared key per cabinet.
mod flykeys;
mod gathering;
// rc167: rolled gear, HL names, source-gated quality.
mod gear;
// Economy Stage C (docs/design/economy.md §3-§4): Herbology plots, Room of Requirement generators,
// the Vivarium's needs, the poacher fence and raids.
mod plots;
mod vivarium;
mod inventory;
// rc89 fast joins: warm foci, urgent foci, connect-token prefetch, the health gate.
mod joinwarm;
mod locks;
// Combat feel (docs/design/combat-feel.md): HL's four spell sets.
mod loadout;
mod spelldoors;
// rc154: `OPENHL_STALL_PROBE=1`, a long frame broken down by schedule and CPU (diagnostic).
mod stallprobe;
mod utility;
mod vault_dive;
mod nav;
mod npc_stairs;
mod npc_tuning;
mod objcache;
mod netdiag;
mod netstate;
mod perf;
mod persist;
mod population;
mod prebuild;
// Content packs (docs/design/content-packs.md): build, `pack check`, HTTPS serving, props and music.
mod packs;
// Server plugins + the property registry (docs/design/plugins.md).
mod plugins;
mod props_cfg;
// Shared store phase 3: change polling and lease renewal for realms sharing one database.
mod realm_sync;
// Quests, tasks, achievements and collections (docs/design/rp-loop.md).
mod quests;
// School life: timetable, lessons, house points, curfew (docs/design/progression.md §1A).
mod school;
mod seasons;
mod seats;
// Graceful shutdown with a notice to every client (readiness audit H5).
mod shutdown;
// Player social actions: emotes, sitting on seat stations, interaction clips (shared::social).
mod social;
// HL stations & ambient markers (docs/design/npc-schedules.md).
mod stations;
mod store;
mod swim;
// Economy Stage D (docs/design/economy.md §6.1-6.2): the trade window and the Owl Post.
mod owlpost;
// Lore-loop §2: the Daily Prophet (a weekly paper by owl).
mod prophet;
// Lore-loop §8: the Term's Tale (four weekly acts and a Threat; the finale isn't built).
mod tale;
// rc76 (launch audit A3): text mutes and account bans.
mod moderation;
// 1.0 privacy: `/account delete <username>` (an account and everything about it).
mod account_delete;
// rc78 (launch): the roleplay chat layer and the repeatable gold sinks.
mod rp;
mod sinks;
mod trade;
mod train;
mod transit;
use transit::TpHold;
mod voice;
// rc111: the voice relay's room cull (HL's rooms and portals, as the clients hear them).
mod voice_rooms;
mod weather;
mod wildlife;
// Spell ↔ world interactions (docs/design/spell-world-interactions.md).
mod worldevents;
// Economy Stage G (docs/design/economy.md §6.4, §7.3, §8): the world loop, events that change the world, Market Day stalls.
mod worldloop;
mod worldfx;
// rc102: world bosses, HL's Infamous Foes on Contested ground (progression §6.4).
mod worldboss;
// Stream G: wands, brooms, restyling (ownership, venues, use / buy).
mod wardrobe;

use std::{
    io::BufRead,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};

use avian3d::prelude::*;
use bevy::{
    app::{ScheduleRunnerPlugin, TaskPoolOptions, TaskPoolPlugin},
    diagnostic::DiagnosticsPlugin,
    log::LogPlugin,
    prelude::*,
    state::app::StatesPlugin,
};
use lightyear::prelude::{
    input::native::ActionState,
    server::{ClientOf, NetcodeConfig, NetcodeServer, ServerPlugins, ServerUdpIo, Start},
    *,
};
use shared::{
    Character, Locomotion, MovementPlugin, PlayerInput,
    movement::FLOAT_HEIGHT,
    net::{
        Appearance, ClientReport, DEFAULT_PORT, DEV_PRIVATE_KEY, DungeonFx, FlooDiscovered, FlooFx, Hello, LinkTraffic, NetLoco, PROTOCOL_ID, PlayerName, PlayerWorld, SetAppearance,
        ProtocolPlugin, ReliableChannel, SEND_INTERVAL, ServerNotice, TrafficPlugin, tick_duration,
    },
    worldcol::{CollisionFocus, CollisionSettings, CollisionStreamPlugin, TierSource, UrgentFocus, WarmFocus, WorldCollision, WorldIndex},
};

const USAGE: &str = "usage: openhl-server [options]
  Hosts an OpenHL world. Players join with this PC's address and the --port below; the world is read from
  your own Hogwarts Legacy install. Type /quit in this window (or press Ctrl+C) to stop it.
 Hosting:
  --port <udp>     UDP port players connect to (default 5000; forward/allow it for internet play)
  --bind <addr>    address to listen on (default 127.0.0.1 = this PC only; 0.0.0.0 for LAN/internet)
  --public         internet hosting preset: --bind 0.0.0.0, --auth openhl, --max-players 32, and a
               port-forwarding checklist at startup (docs/release/server-hosting.md)
  --lan            with --public: players on this PC and its home network can join too
  --max-players <n>  most players at once (default 100); later joins are told the server is full
  --auth <openhl|dev>  openhl: players sign in with their OpenHL account; dev: any name joins, no sign-in
               (default: dev on a loopback --bind, else openhl)
  --auth-port <tcp>  HTTPS login endpoints' TCP port (default: the same number as --port); --no-auth-http: none
  --tls-cert <pem> --tls-key <pem>  a real certificate (default: a self-signed one kept in the store; its
               SHA-256 fingerprint is printed at startup for players to pin)
  --config <file>  server.toml ([properties], [plugin.<id>] grants, [permissions]); default: server.toml next to the
               exe if present, else %LOCALAPPDATA%\\OpenHL\\server\\server.toml (written with documented defaults)
  --plugins <dir>  plugin folder (default: plugins\\ next to the exe if present, else %LOCALAPPDATA%\\OpenHL\\server\\plugins)
  --no-plugins     load no plugins
  --packs <dir>    content pack folder (default: packs\\ next to the exe if present, else %LOCALAPPDATA%\\OpenHL\\server\\packs);
               packs.pack names the pack to serve
  --version       print the version and protocol, then exit
 Saving (docs/design/M8-persistence-accounts.md):
  --db <file>  the server's SQLite store (default %LOCALAPPDATA%\\OpenHL\\server\\openhl.db; env OPENHL_SERVER_DB)
  --save-interval <secs>  position/vitals save period (default 30; inventory/progress save on every change)
  --backup-dir <dir> --backup-hour <0-23 UTC> --backup-keep <n>  nightly WAL-safe copies (default
               <db dir>\\backups, 4, 7)
  --no-db      no persistence at all: nothing survives a restart (dev auth only)
 World & gameplay:
  --clock      game clock start, '<Sun..Sat> HH:MM' (default 'Mon 09:55'): NPC schedules + everyone's day/night
  --clock-scale  game minutes per real second (default 0.5: an HL day lasts 48 real minutes)
  --season <spring|summer|fall|winter>  pins the season calendar (snow weather, seasonal collision, every client's look);
               default: the server's UTC date (/season to change live)
  --weather <clear|overcast|overcastwindy|overcastheavy|lightrain|misty|storm|snow>  start forced on this preset
  --npcs       most NPC bodies at once near players (default 40; 0 = no population)
  --crowd      seat-filler crowd bodies at once (default 90; 0 = none)
  --enemies    most enemy bodies at once (default 24; 0 = no enemies)
  --wildlife   most wildlife agents at once (default 24; 0 = none)
  --enemy-respawn <secs>  before a cleared spawn volume repopulates (default 180)
  --beasts     wild magical beasts at once near players (default 24; 0 = none)
  --harvest-respawn <secs>  before a picked forageable grows back for that player (default 600)
  --progression <on|off|strict>  spells learned in class gate casting (on: everyone but unpersisted dev bots;
               off: all spells, no caps; strict: bots too). Default on
  --lesson-secs <s>  real seconds a lesson session lasts (default 600)
  --detention-secs <s>  real seconds to polish the Trophy Room in detention (default 300)
  --curfew <HH:MM-HH:MM>  night curfew in game time (default 22:30-06:00), castle and grounds only
 Tools:
  openhl-server props dump [--out docs/properties] [--check]   write (or check) the generated property docs
  openhl-server db check [--db <file or postgres:// URL>] [--backup-dir <dir>]   read-only store health report (exit 0 ok, 1 problems, 2 unreadable)
  openhl-server db export [--db <file or postgres:// URL>] --out <file.db>   a portable SQLite copy of the store (holds its secrets)
  openhl-server plugin pack <folder> [--out <dir>]   package a plugin folder as <id>-<version>.ohlp (drop it in the plugins folder)
  openhl-server pack check [<pack folder>] [--canonical <out>] [--config <file>] [--packs <dir>]   validate a content pack exactly as
               players' clients will (exit 0 ok, 1 any rejection); default: the pack packs.pack names
  openhl-server --prebuild-world [--jobs <n>]   build every world tier this server can load into its cache, then exit
               (skips current ones; exit 0 when all are current; default: one tier per core)
 Developer / testing only:
  --world-dir  converted world (the dir holding world.json); default: the direct runtime world
               (%LOCALAPPDATA%\\OpenHL\\cache\\<build>\\rt_v<N>\\world, tiers materialised from the install on
               demand, interiors included); with --cache (or if the install can't be opened): env OPENHL_WORLD,
               else the newest %LOCALAPPDATA%\\OpenHL\\cache\\<build>\\world. Players spawn at its player_start.
  --cache      use the pre-exported hlconv world cache instead of the direct runtime world
  --flat       no world: an infinite floor at y=0 (matches `openhl play --flat` only on open ground)
  --lag <ms>[,<jitter_ms>[,<loss_pct>]]  link conditioner on everything the server RECEIVES (e.g. 75,15,1)
  --stats      per-client log interval, seconds (default 5)
  --radius     world collision radius around players, m (default 60)
  --nav-probe <x,y,z>x,y,z>  log a navigation probe between two points
console: /status | /cheats [reset] | /list | /tp <name> <x> <y> <z> | /tp <name> <other|start> | /kick <name> [reason] | /say <text>
         /quit [seconds|now] [message] | /restart [seconds|now] [message] | /cancel   (a 60 s countdown while players are online)
         /time [<day>] [HH:MM] | /timescale <x> | /npcs | /enemies | /spawn <EnemyID> [n] [player]
         /save | /backup | /give <name> <item> [qty] | /gold <name> <+-amount>
         /account delete <username> [confirm]   (deletes this server's account, its characters and everything about them; an OpenHL account itself is untouched)
         /ban <name> [reason] | /unban <name> | /bans | /ban allow <name> | /ban disallow <name>   (allow: let a player with an OpenHL network ban in)
         /vmute <name> | /vunmute <name> | /voice   (voice chat moderation / stats)
         /school <name> | /setyear <name> <1-8> | /setcl <name> <n> | /grantspell <name> <key|all> | /revokespell <name> <key|all>
         /kp <name> <subject> <n> | /startlesson <name> <subject> [catchup] | /hp <name> <+-n> [reason] | /standings
         /curfew | /patrol <name> | /ko <name>   (school life, docs/design/progression.md)
         /floo discover <name> <point|all>   (Floo flames known to a player, as if visited)
         /weather [kind|auto]";

struct Args {
    bind: IpAddr,
    port: u16,
    world: Option<PathBuf>,
    /// `--cache`: the pre-exported hlconv world instead of the direct runtime world.
    cache: bool,
    flat: bool,
    lag: Option<LinkConditionerConfig>,
    stats_secs: f32,
    radius: f32,
    npcs: usize,
    crowd: usize,
    clock: (u8, f32),
    nav_probe: Vec<(Vec3, Vec3)>,
    enemies: usize,
    wildlife: usize,
    beasts: usize,
    // M8.
    db: Option<PathBuf>,
    no_db: bool,
    /// `--auth`: how joins are authenticated.
    auth: Option<auth::AuthMode>,
    auth_port: Option<u16>,
    no_auth_http: bool,
    tls_cert: Option<PathBuf>,
    tls_key: Option<PathBuf>,
    // `None`: the `persist.*` properties (server.toml / defaults).
    /// Flags that are shortcuts for properties (`--curfew` → `school.curfew_start/_end`, ...):
    /// written into the server.toml layer after the file, so they win over it and `/prop` shows them.
    props: Vec<(&'static str, shared::props::PropValue)>,
    backup_dir: Option<PathBuf>,
    // School life.
    progression: school::Progression,
    // Weather (docs/FEATURE-GAPS.md "Weather (rain/storm)").
    /// `--season winter`: gates snow weather ("snow in winter"); M4d's real server calendar isn't
    /// built yet (`weather.rs`'s module doc), so this is the same dev-preview idea the client's
    /// own `--season` previews with, just read on the server too.
    winter: bool,
    /// M02: `--season <name>` also pins the server calendar (`seasons`) to that season.
    season_pin: Option<u8>,
    /// `--weather <kind>`: starts forced on this preset instead of the automatic rotation.
    weather: Option<shared::weather::WeatherKind>,
    // Plugins & properties (docs/design/plugins.md).
    config: Option<PathBuf>,
    plugins_dir: Option<PathBuf>,
    /// `--packs <dir>`: the content pack folder (`packs::default_root` otherwise).
    packs_dir: Option<PathBuf>,
    no_plugins: bool,
    /// Server hardening: `--public` (bind 0.0.0.0, accounts, 32 players, the hosting checklist at start).
    public: bool,
    bind_set: bool,
    max_players_set: bool,
}

/// `ms[,jitter_ms[,loss_pct]]` → conditioner config.
fn parse_lag(s: &str) -> Result<LinkConditionerConfig, String> {
    let v: Vec<f32> = s.split(',').map(|x| x.trim().parse::<f32>().map_err(|e| format!("--lag {s}: {e}"))).collect::<Result<_, _>>()?;
    let ms = |x: f32| Duration::from_secs_f32(x.max(0.0) / 1000.0);
    Ok(LinkConditionerConfig::default()
        .with_incoming_latency(ms(v.first().copied().unwrap_or(0.0)))
        .with_incoming_jitter(ms(v.get(1).copied().unwrap_or(0.0)))
        .with_fixed_loss(v.get(2).copied().unwrap_or(0.0).clamp(0.0, 100.0) / 100.0))
}

fn parse_args() -> Result<Args, String> {
    parse_args_from(std::env::args().skip(1))
}

fn parse_args_from(mut it: impl Iterator<Item = String>) -> Result<Args, String> {
    use shared::props::PropValue as PV;
    let mut a = Args {
        bind: IpAddr::V4(Ipv4Addr::LOCALHOST),
        port: DEFAULT_PORT,
        world: None,
        cache: false,
        flat: false,
        lag: None,
        stats_secs: 5.0,
        radius: CollisionSettings::default().radius_m,
        npcs: 40,
        crowd: population::DEFAULT_CROWD,
        clock: (1, 595.0),
        nav_probe: vec![],
        enemies: 24,
        wildlife: 24,
        beasts: 24,
        db: None,
        no_db: false,
        auth: None,
        auth_port: None,
        no_auth_http: false,
        tls_cert: None,
        tls_key: None,
        props: vec![],
        backup_dir: None,
        progression: school::Progression::On,
        winter: false,
        season_pin: None,
        weather: None,
        config: None,
        plugins_dir: None,
        packs_dir: None,
        no_plugins: false,
        public: false,
        bind_set: false,
        max_players_set: false,
    };
    while let Some(arg) = it.next() {
        let mut val = |n: &str| it.next().ok_or_else(|| format!("{n} needs a value\n{USAGE}"));
        match arg.as_str() {
            "--port" => a.port = val("--port")?.parse().map_err(|e| format!("--port: {e}"))?,
            "--bind" => {
                a.bind = val("--bind")?.parse().map_err(|e| format!("--bind: {e}"))?;
                a.bind_set = true;
            }
            "--public" => a.public = true,
            "--lan" => a.props.push(("auth.ticket_ip_check", PV::Bool(false))),
            "--max-players" => {
                a.props.push(("server.max_players", PV::Int(val("--max-players")?.parse::<u32>().map_err(|e| format!("--max-players: {e}"))?.clamp(1, 1000) as i64)));
                a.max_players_set = true;
            }
            "--world-dir" => a.world = Some(val("--world-dir")?.into()),
            "--flat" => a.flat = true,
            "--cache" => a.cache = true,
            "--lag" => a.lag = Some(parse_lag(&val("--lag")?)?),
            "--stats" => a.stats_secs = val("--stats")?.parse().map_err(|e| format!("--stats: {e}"))?,
            "--radius" => a.radius = val("--radius")?.parse().map_err(|e| format!("--radius: {e}"))?,
            "--npcs" => a.npcs = val("--npcs")?.parse().map_err(|e| format!("--npcs: {e}"))?,
            "--crowd" => a.crowd = val("--crowd")?.parse().map_err(|e| format!("--crowd: {e}"))?,
            "--clock" => a.clock = clock::parse_clock(&val("--clock")?)?,
            "--nav-probe" => {
                let v = val("--nav-probe")?;
                let pt = |s: &str| -> Result<Vec3, String> {
                    let c: Vec<f32> = s.split(',').map(|x| x.trim().parse::<f32>().map_err(|e| format!("--nav-probe {v}: {e}"))).collect::<Result<_, _>>()?;
                    (c.len() == 3).then(|| Vec3::new(c[0], c[1], c[2])).ok_or(format!("--nav-probe {v}: x,y,z>x,y,z"))
                };
                let (p0, p1) = v.split_once('>').ok_or(format!("--nav-probe {v}: x,y,z>x,y,z"))?;
                let pair = (pt(p0)?, pt(p1)?);
                a.nav_probe.push(pair);
            }
            "--enemies" => a.enemies = val("--enemies")?.parse().map_err(|e| format!("--enemies: {e}"))?,
            "--wildlife" => a.wildlife = val("--wildlife")?.parse().map_err(|e| format!("--wildlife: {e}"))?,
            "--enemy-respawn" => a.props.push(("enemy.respawn_s", PV::Float(val("--enemy-respawn")?.parse::<f64>().map_err(|e| format!("--enemy-respawn: {e}"))?))),
            "--beasts" => a.beasts = val("--beasts")?.parse().map_err(|e| format!("--beasts: {e}"))?,
            "--harvest-respawn" => a.props.push(("gathering.forage_respawn_s", PV::Float(val("--harvest-respawn")?.parse::<f64>().map_err(|e| format!("--harvest-respawn: {e}"))?.max(5.0)))),
            "--clock-scale" => a.props.push(("clock.scale", PV::Float(val("--clock-scale")?.parse::<f64>().map_err(|e| format!("--clock-scale: {e}"))?.max(0.0)))),
            "--db" => a.db = Some(val("--db")?.into()),
            "--no-db" => a.no_db = true,
            "--auth" => {
                let v = val("--auth")?;
                a.auth = Some(auth::parse_auth(&v)?);
            }
            "--auth-port" => a.auth_port = Some(val("--auth-port")?.parse().map_err(|e| format!("--auth-port: {e}"))?),
            "--no-auth-http" => a.no_auth_http = true,
            "--tls-cert" => a.tls_cert = Some(val("--tls-cert")?.into()),
            "--tls-key" => a.tls_key = Some(val("--tls-key")?.into()),
            "--save-interval" => a.props.push(("persist.save_interval_s", PV::Float(val("--save-interval")?.parse::<f64>().map_err(|e| format!("--save-interval: {e}"))?))),
            "--backup-dir" => a.backup_dir = Some(val("--backup-dir")?.into()),
            "--backup-hour" => a.props.push(("persist.backup_hour", PV::Int(val("--backup-hour")?.parse::<u32>().map_err(|e| format!("--backup-hour: {e}"))?.min(23) as i64))),
            "--backup-keep" => a.props.push(("persist.backup_keep", PV::Int(val("--backup-keep")?.parse::<u32>().map_err(|e| format!("--backup-keep: {e}"))?.max(1) as i64))),
            "--progression" => {
                a.progression = match val("--progression")?.as_str() {
                    "on" => school::Progression::On,
                    "off" => school::Progression::Off,
                    "strict" => school::Progression::Strict,
                    s => return Err(format!("--progression {s}: on, off or strict")),
                }
            }
            "--lesson-secs" => a.props.push(("school.lesson_secs", PV::Float(val("--lesson-secs")?.parse::<f64>().map_err(|e| format!("--lesson-secs: {e}"))?.clamp(30.0, 3600.0)))),
            "--detention-secs" => a.props.push(("school.detention_secs", PV::Float(val("--detention-secs")?.parse::<f64>().map_err(|e| format!("--detention-secs: {e}"))?.clamp(20.0, 3600.0)))),
            "--curfew" => {
                let v = val("--curfew")?;
                let (s, e) = v.split_once('-').ok_or(format!("--curfew {v}: HH:MM-HH:MM"))?;
                let hhmm = |t: &str| -> Result<u16, String> {
                    let (_, m) = clock::parse_clock(t)?;
                    Ok((m as u16 / 60) * 100 + (m as u16 % 60))
                };
                a.props.push(("school.curfew_start", PV::Int(hhmm(s)? as i64)));
                a.props.push(("school.curfew_end", PV::Int(hhmm(e)? as i64)));
            }
            "--season" => {
                let v = val("--season")?;
                a.winter = v.eq_ignore_ascii_case("winter");
                a.season_pin = shared::worldcol::season_index(&v);
                if !["spring", "summer", "fall", "winter"].contains(&v.to_ascii_lowercase().as_str()) {
                    return Err(format!("--season {v}: spring, summer, fall or winter"));
                }
            }
            "--weather" => a.weather = Some(shared::weather::WeatherKind::parse(&val("--weather")?).ok_or_else(|| "--weather: clear|overcast|overcastwindy|overcastheavy|lightrain|misty|storm|snow".to_owned())?),
            "--config" => a.config = Some(val("--config")?.into()),
            "--plugins" => a.plugins_dir = Some(val("--plugins")?.into()),
            "--packs" => a.packs_dir = Some(val("--packs")?.into()),
            "--no-plugins" => a.no_plugins = true,
            // main() answers --help before parsing (exit 0); kept for a --help after other flags.
            "-h" | "--help" => return Err(String::new()),
            s => return Err(format!("unknown argument {s}\n{USAGE}")),
        }
    }
    // `--public`: the internet-hosting preset (each part can still be set explicitly).
    if a.public {
        if !a.bind_set {
            a.bind = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
        }
        if a.auth.is_none() {
            a.auth = Some(auth::AuthMode::OpenHl);
        }
        if !a.max_players_set {
            a.props.push(("server.max_players", PV::Int(32)));
        }
    }
    Ok(a)
}

/// `--auth` when none is given: dev on a loopback bind (this PC only), else OpenHL accounts.
fn default_auth(bind: IpAddr) -> auth::AuthMode {
    if bind.is_loopback() { auth::AuthMode::Dev } else { auth::AuthMode::OpenHl }
}

/// The join-ticket checker of `--auth openhl`: the built-in keys, `auth.trust_key` (development) and the
/// service's `/v1/keys` (`auth.service_url`), first fetched in the background now.
fn openhl_verifier() -> auth::ticket::Verifier {
    let trust = auth::tuning::TRUST_KEY.get();
    let dev = auth::ticket::parse_trust_key(&trust);
    match (&dev, trust.trim().is_empty()) {
        (Some(k), _) => warn!("auth: trusting the development ticket key {} (auth.trust_key)", k.kid),
        (None, false) => warn!("auth: auth.trust_key isn't a key ({{\"kid\",\"alg\":\"ES256\",\"x\",\"y\"}}); ignored"),
        _ => {}
    }
    let url = auth::tuning::SERVICE_URL.get();
    let fetch = (!url.trim().is_empty()).then(|| auth::ticket::service_fetch(&url));
    let v = auth::ticket::Verifier::new(auth::ticket::KeySet::with_built_in(dev.into_iter().collect(), fetch));
    if auth::ticket::BUILT_IN_KEYS.is_empty() {
        info!("auth: no built-in OpenHL ticket key in this build; keys come from {}", if url.trim().is_empty() { "nowhere (auth.service_url is empty)" } else { url.trim() });
    }
    v
}

/// This PC's LAN address: the source address the OS would use to reach a public address (a UDP
/// `connect` only picks a route; no packet is sent).
fn lan_address() -> Option<IpAddr> {
    let s = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    s.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    s.local_addr().ok().map(|a| a.ip()).filter(|ip| !ip.is_unspecified())
}

/// Server hardening: the start-up hosting checklist of a server reachable beyond this PC.
fn hosting_checklist(addr: SocketAddr, auth_port: u16, https: bool, db: &Path) -> Vec<String> {
    let lan = lan_address().map_or_else(|| "this PC's LAN address".to_owned(), |ip| ip.to_string());
    let mut v = vec![
        "hosting: players on your network join with".to_owned(),
        format!("hosting:   {lan}:{}", addr.port()),
        format!("hosting: for the internet, forward UDP {} {}on your router to {lan}, allow openhl-server through the firewall,", addr.port(), if https { format!("and TCP {auth_port} ") } else { String::new() }),
        "hosting:   and give players your public address (your router's WAN IP) with the same port".to_owned(),
    ];
    if https {
        v.push("hosting: players pin the certificate fingerprint printed on the auth line above".to_owned());
    }
    v.push(format!("hosting: saves in {} (backups beside it); /status for health, /quit to stop", store::location(db)));
    v
}

/// Opens the player's install and its direct runtime world (index cached after the first launch).
fn open_direct() -> anyhow::Result<hlassets::export::world::RtWorld> {
    let t0 = std::time::Instant::now();
    let install = hlassets::locate::find_install()?;
    let provider = Arc::new(hlassets::provider::Provider::for_install(&install)?);
    let cache = hlassets::locate::cache_dir(&install.build_id)?;
    let rt = hlassets::export::world::RtWorld::open(provider, &install.build_id, &cache)?.for_server();
    info!("direct world {} ({} regions, build {}) ready in {:.0} ms", rt.root.display(), rt.index.regions.len(), install.build_id, t0.elapsed().as_secs_f32() * 1000.0);
    Ok(rt)
}

/// Materialises tiers / meshes of the direct world for the collision loader.
struct RtSource(Arc<hlassets::export::world::RtWorld>);

fn caught<T>(what: &str, f: impl FnOnce() -> anyhow::Result<T>) -> Result<T, String> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(r) => r.map_err(|e| format!("{what}: {e:#}")),
        Err(_) => Err(format!("{what}: panicked")),
    }
}

impl TierSource for RtSource {
    fn ensure_tier(&self, dir: &Path) -> Result<(), String> {
        let Some((region, tier)) = self.0.tier_of_dir(dir) else { return Ok(()) };
        let rep = caught(&format!("{region}/{tier}"), || self.0.ensure_tier(&region, &tier))?;
        if !rep.cached {
            info!("direct: {region}/{tier} materialised in {:.0} ms ({} instances, {} meshes)", rep.ms_total, rep.instances, rep.meshes);
        }
        Ok(())
    }

    fn ensure_mesh(&self, path: &Path) -> Result<(), String> {
        let Some(stem) = path.file_stem().map(|s| s.to_string_lossy().into_owned()) else { return Ok(()) };
        let key = match stem.rfind("_LOD") {
            Some(i) if i + 4 < stem.len() && stem[i + 4..].chars().all(|c| c.is_ascii_digit()) => stem[..i].to_owned(),
            _ => stem,
        };
        caught(&key, || self.0.ensure_mesh(&key))
    }
}

/// `%LOCALAPPDATA%\OpenHL\cache\<build>\world` with the newest world.json.
fn default_world() -> Option<PathBuf> {
    if let Some(w) = std::env::var_os("OPENHL_WORLD") {
        return Some(w.into());
    }
    let cache = shared::paths::openhl_home()?.join("cache");
    std::fs::read_dir(cache)
        .ok()?
        .flatten()
        .map(|e| e.path().join("world"))
        .filter_map(|w| Some((w.join("world.json").metadata().ok()?.modified().ok()?, w)))
        .max_by_key(|(t, _)| *t)
        .map(|(_, w)| w)
}

/// `server stall:` for any update over 250 ms (fixed ticks then catch up), so world-entry physics
/// stalls (avian's tree optimisation) show in server.log as they do in the client's hitch lines.
fn log_stalls(mut last: Local<Option<std::time::Instant>>, fixed: Res<Time<Fixed>>, mut ticks: Local<f64>) {
    let now = std::time::Instant::now();
    let elapsed = fixed.elapsed_secs_f64();
    if let Some(prev) = *last {
        let ms = now.duration_since(prev).as_secs_f64() * 1000.0;
        if ms > 250.0 {
            let step = fixed.timestep().as_secs_f64().max(1e-6);
            warn!("server stall: {ms:.0} ms update ({:.0} fixed ticks run in it)", (elapsed - *ticks) / step);
        }
    }
    *ticks = elapsed;
    *last = Some(now);
}

/// rc153 (`OPENHL_EXPORT_THREAD_CAP`, default on): the tier exporter's worker pool (rayon's global pool, used by
/// every tier a fresh home materialises: a dungeon on first entry or prewarm, an Overland region on first visit) gets
/// a quarter of the cores (2-8) instead of all of them. With all 28 busy, the server's own frame and physics tasks
/// were starved: every cold dungeon export stalled the whole server 0.3-0.5 s (10 `server stall` WARNs in a 23-world
/// cold sweep); capped at 7, none, and the exports took as long (Cairn_Dungeon_13 3.2 s vs 3.7 s). An operator's own
/// `RAYON_NUM_THREADS` wins. Off (`0`): every core (rc152).
fn cap_export_threads() {
    if std::env::var_os("RAYON_NUM_THREADS").is_some() || !shared::social::env_on("OPENHL_EXPORT_THREAD_CAP") {
        return;
    }
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    // SAFETY: first thing in `main`, before any other thread exists (nothing has started rayon, Bevy or the console).
    unsafe { std::env::set_var("RAYON_NUM_THREADS", export_threads(cores).to_string()) };
}

/// rc154 (`OPENHL_SERVER_QOS`, default on): the server is never Windows' background work. Measured with a windowed
/// client on the same PC (rc154 notes): while the client loaded a dungeon (7-10 s, every core busy) the server's
/// process got 0-141 ms of CPU over 194-611 ms frames (`server stall` WARNs 8-15 s after an arrival: 7 in 3 runs), and
/// its dungeon builds ran on E-cores (60 of 64 samples) at about half speed. On: the process opts out of power
/// throttling (`PROCESS_POWER_THROTTLING_EXECUTION_SPEED` off = high QoS, the P-cores of a hybrid CPU), and the threads
/// that produce a frame (the main thread, Bevy's compute pool: systems, physics) run one step above normal, so a game
/// client's normal threads can't preempt them (4 runs: 0 WARNs, builds on E-cores 2 of 96 samples). Background threads
/// (tier export, builds, frees, IO) keep normal priority. A no-op off Windows. `0`: as before (rc153).
fn server_qos_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| shared::social::env_on("OPENHL_SERVER_QOS"))
}

#[cfg(windows)]
mod qos {
    use core::ffi::c_void;
    #[repr(C)]
    struct PowerThrottling {
        version: u32,
        control: u32,
        state: u32,
    }
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn GetCurrentThread() -> *mut c_void;
        fn SetProcessInformation(h: *mut c_void, class: i32, info: *const c_void, len: u32) -> i32;
        fn SetThreadPriority(h: *mut c_void, prio: i32) -> i32;
        #[cfg(test)]
        fn GetThreadPriority(h: *mut c_void) -> i32;
    }
    const PROCESS_POWER_THROTTLING: i32 = 4;
    const EXECUTION_SPEED: u32 = 1;
    const THREAD_PRIORITY_ABOVE_NORMAL: i32 = 1;

    /// High QoS for the whole process (control the execution-speed policy, state off). True when Windows took it.
    pub fn high_qos() -> bool {
        let info = PowerThrottling { version: 1, control: EXECUTION_SPEED, state: 0 };
        // SAFETY: kernel32 on the current process's pseudo handle; `info` outlives the call and `len` is its size.
        unsafe { SetProcessInformation(GetCurrentProcess(), PROCESS_POWER_THROTTLING, (&info as *const PowerThrottling).cast(), std::mem::size_of::<PowerThrottling>() as u32) != 0 }
    }

    /// The calling thread one step above normal. True when Windows took it.
    pub fn frame_thread() -> bool {
        // SAFETY: the current thread's pseudo handle; a plain priority level.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) != 0 }
    }

    /// The calling thread's priority level (0 normal, 1 above normal).
    #[cfg(test)]
    pub fn priority() -> i32 {
        // SAFETY: the current thread's pseudo handle.
        unsafe { GetThreadPriority(GetCurrentThread()) }
    }
}

#[cfg(not(windows))]
mod qos {
    pub fn high_qos() -> bool {
        false
    }
    pub fn frame_thread() -> bool {
        false
    }
    #[cfg(test)]
    pub fn priority() -> i32 {
        0
    }
}

/// rc154: [`server_qos_enabled`]'s process part and the main thread (first thing in `main`).
fn raise_server_qos() {
    if server_qos_enabled() {
        let (p, t) = (qos::high_qos(), qos::frame_thread());
        info!("server qos: high-QoS process {p}, frame threads above normal {t} (OPENHL_SERVER_QOS=0: Windows' default)");
    }
}

/// rc154: Bevy's task pools, the compute pool's threads (the frame's systems and physics) above normal while
/// [`server_qos_enabled`].
fn task_pools() -> TaskPoolPlugin {
    let mut o = TaskPoolOptions::default();
    if server_qos_enabled() {
        o.compute.on_thread_spawn = Some(std::sync::Arc::new(|| {
            qos::frame_thread();
        }));
    }
    TaskPoolPlugin { task_pool_options: o }
}

/// rc153: [`cap_export_threads`]'s pool size for `cores` logical cores.
fn export_threads(cores: usize) -> usize {
    (cores / 4).clamp(2, 8)
}

fn main() {
    // `--help` anywhere: the usage, exit 0 (readiness audit P2: it used to exit 2 as an unknown argument).
    if std::env::args().skip(1).any(|a| a == "-h" || a == "--help" || a == "/?") {
        println!("{USAGE}");
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("{}", shared::version::describe(PROTOCOL_ID));
        return;
    }
    cap_export_threads();
    // `openhl-server props dump [--out <dir>] [--check]`: the generated property docs (no world needed).
    let argv: Vec<String> = std::env::args().skip(1).collect();
    // `openhl-server plugin pack <folder> [--out <dir>]`: a plugin folder → `<id>-<version>.ohlp`.
    if argv.first().map(String::as_str) == Some("plugin") {
        let (Some("pack"), Some(dir)) = (argv.get(1).map(String::as_str), argv.get(2)) else {
            eprintln!("usage: openhl-server plugin pack <plugin folder> [--out <dir>]");
            std::process::exit(2);
        };
        let out = argv.iter().position(|a| a == "--out").and_then(|i| argv.get(i + 1)).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
        match plugin_host::package::pack(std::path::Path::new(dir), &out) {
            Ok(p) => {
                println!("wrote {}", p.display());
                std::process::exit(0);
            }
            Err(e) => {
                eprintln!("plugin pack: {e}");
                std::process::exit(1);
            }
        }
    }
    // `openhl-server seats census [--world <dir>]`: seated stations vs furniture (crate::seats).
    if argv.first().map(String::as_str) == Some("seats") {
        std::process::exit(seats::census_cli(&argv[1..], default_world()));
    }
    // `openhl-server db check [--db <file or URL>] [--backup-dir <dir>]`: a read-only store health report;
    // `openhl-server db export [--db <file or URL>] --out <file.db>`: a portable SQLite copy.
    if argv.first().map(String::as_str) == Some("db") {
        match argv.get(1).map(String::as_str) {
            Some("check") => std::process::exit(store::check::cli(&argv[2..])),
            Some("export") => std::process::exit(store::export::cli(&argv[2..])),
            _ => {
                eprintln!("usage: openhl-server db check [--db <file or postgres:// URL>] [--backup-dir <dir>]\n       openhl-server db export [--db <file or postgres:// URL>] --out <new file.db>");
                std::process::exit(2);
            }
        }
    }
    // `openhl-server pack check [<dir>] [--canonical <out>]`: the client's validator over a pack folder.
    if argv.first().map(String::as_str) == Some("pack") {
        if argv.get(1).map(String::as_str) != Some("check") {
            eprintln!("usage: openhl-server pack check [<pack folder>] [--canonical <out dir>] [--config <file>] [--packs <dir>]");
            std::process::exit(2);
        }
        let mut rest: Vec<String> = vec![];
        let (mut config, mut root) = (None::<PathBuf>, None::<PathBuf>);
        let mut it = argv[2..].iter();
        while let Some(a) = it.next() {
            match a.as_str() {
                "--config" => config = it.next().map(PathBuf::from),
                "--packs" => root = it.next().map(PathBuf::from),
                _ => rest.push(a.clone()),
            }
        }
        // `packs.pack` from server.toml when no folder is named (never writes a default file).
        props_cfg::register_all();
        let config = config.unwrap_or_else(|| std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.join("server.toml"))).filter(|p| p.is_file()).or_else(|| shared::paths::openhl_home().map(|h| h.join("server").join("server.toml"))).unwrap_or_else(|| PathBuf::from("server.toml")));
        if config.is_file()
            && let Ok(t) = props_cfg::load_server_toml(&config)
        {
            let _ = props_cfg::apply_server_toml(&t);
        }
        std::process::exit(packs::check_cli(&rest, &root.unwrap_or_else(packs::default_root)));
    }
    if argv.first().map(String::as_str) == Some("--prebuild-world") {
        std::process::exit(prebuild::cli(&argv[1..]));
    }
    if argv.first().map(String::as_str) == Some("props") {
        if argv.get(1).map(String::as_str) != Some("dump") {
            eprintln!("usage: openhl-server props dump [--out <dir>] [--check]");
            std::process::exit(2);
        }
        std::process::exit(props_cfg::dump(&argv[2..]));
    }
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    // Server hardening: crash reports beside the store (crash.rs).
    crash::install_panic_hook(&store::file_anchor(&args.db.clone().unwrap_or_else(store::default_path)));
    // The property registry + server.toml (docs/design/plugins.md §12): before anything reads a
    // property. A bad server.toml stops the server: the owner's config must never be silently ignored.
    props_cfg::register_all();
    let config_path = args.config.clone().unwrap_or_else(|| {
        std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(|p| p.join("server.toml")))
            .filter(|p| p.is_file())
            .or_else(|| shared::paths::openhl_home().map(|h| h.join("server").join("server.toml")))
            .unwrap_or_else(|| PathBuf::from("server.toml"))
    });
    let server_toml = match props_cfg::load_server_toml(&config_path) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("openhl-server: {e}");
            std::process::exit(1);
        }
    };
    let mut toml_errs = props_cfg::apply_server_toml(&server_toml);
    toml_errs.extend(props_cfg::apply_flags(&args.props));
    if !toml_errs.is_empty() {
        for e in &toml_errs {
            eprintln!("openhl-server: {e}");
        }
        std::process::exit(1);
    }
    // Direct runtime world unless a cache world was asked for.
    let mut direct: Option<Arc<hlassets::export::world::RtWorld>> = None;
    if !args.flat && !args.cache && args.world.is_none() {
        match open_direct() {
            Ok(rt) => direct = Some(Arc::new(rt)),
            Err(e) => eprintln!("openhl-server: direct world unavailable ({e:#}); using the cache world"),
        }
    }
    let world = if args.flat {
        None
    } else {
        match direct.as_ref().map(|rt| rt.root.clone()).or_else(|| args.world.clone()).or_else(default_world) {
            Some(dir) => match WorldIndex::load(&dir) {
                Ok(w) => Some(w),
                Err(e) => {
                    eprintln!("openhl-server: {e}");
                    std::process::exit(1);
                }
            },
            None => {
                eprintln!("openhl-server: no converted world found (pass --world-dir <dir> or --flat)");
                std::process::exit(1);
            }
        }
    };

    let mut app = App::new();
    app.add_plugins((
        // Paced at 120 Hz: the 60 Hz simulation never waits more than half a tick.
        MinimalPlugins.set(ScheduleRunnerPlugin::run_loop(Duration::from_secs_f64(1.0 / 120.0))).set(task_pools()),
        // Server hardening: the last log lines are kept for crash reports (crash.rs).
        LogPlugin { custom_layer: crash::log_layer, ..default() },
        // Ctrl+C: tell the clients, unlink them, then exit (shutdown.rs; replaces Bevy's handler).
        shutdown::ShutdownPlugin,
        TransformPlugin,
        AssetPlugin::default(),
        DiagnosticsPlugin,
        StatesPlugin,
    ));
    // rc154: after the log plugin, so the line shows; still on the main thread.
    raise_server_qos();
    // avian's collider cache listens for mesh asset events.
    app.init_asset::<Mesh>();
    app.add_observer(on_player_body);
    app.add_observer(on_npc_body);
    app.add_systems(FixedUpdate, player_dominance);
    // RC57: avian 0.7 leaves a re-enabled body's colliders flagged `BODY_DISABLED`, which corrupts the
    // constraint graph once the NPC seat pin toggles `RigidBodyDisabled` (shared::phys_disable).
    app.add_plugins(shared::phys_disable::BodyDisableFlagPlugin);
    app.add_plugins((PhysicsPlugins::default().with_collision_hooks::<PlayerPassThrough>(), MovementPlugin, shared::phys_tree::PhysTreePacePlugin))
        // The static tree holds every loaded world collider (~61k); avian's default clones the whole
        // BVH for each optimisation after any insert. In place: no clone. Safe here: the tree is only
        // out between the broad phase and the solver's end, where nothing of ours queries it (the one
        // collision hook, `PlayerPassThrough`, reads a marker component only; spatial queries run in
        // FixedUpdate / Update). `OPENHL_PHYS_TREE_IN_PLACE=0`: A/B.
        // Inline optimisation, as the client (play.rs, render-34 trace): with avian's async tasks
        // `block_on_optimize_trees` waits for a free AsyncComputeTaskPool worker, which arrivals
        // (objcache, region loads) keep busy; paced to ≤512-leaf reinserts (shared::phys_tree) the
        // pass is cheaper inline. `OPENHL_PHYS_TREE_ASYNC=1` = avian's tasks.
        .insert_resource(ColliderTreeOptimization {
            use_async_tasks: std::env::var("OPENHL_PHYS_TREE_ASYNC").is_ok_and(|v| v == "1"),
            optimize_in_place: !std::env::var("OPENHL_PHYS_TREE_IN_PLACE").is_ok_and(|v| v == "0"),
            ..default()
        })
        // avian computes a collider's mass twice: in its insert hook, then again in
        // `update_collider_mass_properties` for every Changed collider, i.e. every new one: 0.3-0.5 s
        // per arrival for the static world colliders' trimeshes (docs/design/transitions.md §6f).
        // Static world colliders never change after insert (the hook's value is final), but any other
        // new collider (a door blocker) made avian's pass walk every world collider added since:
        // one 110-270 ms fixed tick per arrival. So avian's pass is off and ours skips world colliders.
        // `OPENHL_COLLIDER_MASS_ALWAYS=1`: avian's own pass (A/B).
        .configure_sets(
            FixedPostUpdate,
            avian3d::dynamics::rigid_body::mass_properties::MassPropertySystems::UpdateColliderMassProperties.run_if(collider_mass_avian),
        )
        .add_systems(
            FixedPostUpdate,
            update_non_world_collider_mass
                .run_if(not(collider_mass_avian))
                .in_set(avian3d::schedule::PhysicsSystems::Prepare)
                .after(avian3d::dynamics::rigid_body::mass_properties::MassPropertySystems::UpdateColliderMassProperties)
                .before(avian3d::dynamics::rigid_body::mass_properties::MassPropertySystems::QueueRecomputation),
        )
        .add_plugins(ServerPlugins { tick_duration: tick_duration() })
        .add_plugins((ProtocolPlugin, RoomPlugin, TrafficPlugin, netstate::NetStatePlugin))
        .insert_resource(ReplicationMetadata::new(SEND_INTERVAL));

    // One room per world region (+ one for a flat world).
    let (spawn, cell_rooms) = {
        let mut alloc = app.world_mut().resource_mut::<RoomAllocator>();
        let flat = alloc.allocate();
        match &world {
            Some(w) => {
                let rooms: Vec<RoomId> = w.regions.iter().map(|_| alloc.allocate()).collect();
                let neighbours = (0..w.regions.len()).map(|i| w.neighbours(i, 40.0)).collect();
                (world_start(w), CellRooms { rooms, neighbours, flat })
            }
            None => ((Vec3::ZERO, 0.0), CellRooms { rooms: vec![], neighbours: vec![], flat }),
        }
    };
    let world = world.map(Arc::new);
    match &world {
        Some(w) => {
            info!(
                "world {} ({} regions); spawn feet ({:.2}, {:.2}, {:.2}) in {}",
                w.dir.display(),
                w.regions.len(),
                spawn.0.x,
                spawn.0.y,
                spawn.0.z,
                w.cell_at(spawn.0).map_or("?", |i| w.regions[i].key.as_str())
            );
            let src: Option<Arc<dyn TierSource>> = direct.clone().map(|rt| Arc::new(RtSource(rt)) as Arc<dyn TierSource>);
            info!("world source: {}", if src.is_some() { "direct runtime world (tiers materialised on demand)" } else { "pre-exported cache" });
            // Object parts outside level.json (the Grand Staircase's proxies) materialise through it too.
            app.insert_resource(ambient::TierSourceRes(src.clone()));
            app.insert_resource(WorldCollision::with_source(
                (**w).clone(),
                CollisionSettings {
                    radius_m: args.radius,
                    // A/B only (docs/design/M3-multiplayer.md "Join rollback storm"): colliders spawned per frame.
                    spawn_per_frame: std::env::var("OPENHL_COLLIDER_SPAWN_PER_FRAME").ok().and_then(|v| v.parse().ok()).unwrap_or(CollisionSettings::default().spawn_per_frame),
                    ..default()
                },
                src,
            ))
            .add_plugins(CollisionStreamPlugin);
            // Warm the spawn area before anyone joins (rc89: a standing warm focus, and `/v1/health`
            // waits for its ground, `joinwarm`).
            app.world_mut().spawn((Name::new("SpawnWarmup"), CollisionFocus, WarmFocus, Transform::from_translation(spawn.0)));
            app.insert_resource(joinwarm::Prewarm::new(spawn.0));
        }
        None => {
            info!("flat world: infinite floor at y = 0");
            app.world_mut().spawn((Name::new("Floor"), RigidBody::Static, Collider::half_space(Vec3::Y)));
        }
    }

    let addr = SocketAddr::new(args.bind, args.port);

    // M8 persistence & accounts (docs/design/M8-persistence-accounts.md).
    let auth_mode = args.auth.unwrap_or_else(|| default_auth(args.bind));
    if args.no_db && auth_mode == auth::AuthMode::OpenHl {
        eprintln!("openhl-server: --auth openhl needs the store (drop --no-db)");
        std::process::exit(2);
    }
    let store = if args.no_db {
        warn!("persist: off (--no-db): nothing survives a restart");
        None
    } else {
        let path = args.db.clone().unwrap_or_else(store::default_path);
        match store::Store::open(&path) {
            Ok(s) => {
                info!("persist: store {}", store::location(&path));
                // M06: `persist.world.*` = reset kinds start fresh (before any loader reads them).
                match persist::apply_world_policy(&s.0) {
                    Ok(0) => {}
                    Ok(n) => info!("persist: cleared {n} world-state row(s) of kinds set to reset (persist.world.*)"),
                    Err(e) => warn!("persist: applying persist.world.*: {e:#}"),
                }
                Some(s)
            }
            Err(e) => {
                eprintln!("openhl-server: can't open the store {}: {e:#}", store::location(&path));
                std::process::exit(1);
            }
        }
    };
    let netcode_key = match auth_mode {
        auth::AuthMode::Dev => DEV_PRIVATE_KEY,
        auth::AuthMode::OpenHl => auth::random_netcode_key().unwrap_or_else(|e| {
            eprintln!("openhl-server: {e:#}");
            std::process::exit(1);
        }),
    };
    let issued = auth::IssuedTokens::default();
    let mut status = auth::ServerStatus::new();
    // Server hardening: `/v1/health`'s capacity is the real cap (`server.max_players`, `--max-players`).
    status.capacity = server_tuning::MAX_PLAYERS.get() as usize;
    // RC64 cold start: /v1/health, login and connect wait for the netcode server (`mark_ready`).
    status.starting();
    // Content packs (docs/design/content-packs.md §7.3): built and validated before anything is served.
    let served_pack = packs::load_configured(&args.packs_dir.clone().unwrap_or_else(packs::default_root));
    let pack_serve = served_pack.clone().map(|p| Arc::new(packs::Serve::new(p, packs::tuning::REQUIRED.get(), packs::tuning::MAX_DOWNLOADS.get() as usize)));
    app.insert_resource(packs::ServedPack(served_pack)).add_plugins(packs::PacksPlugin);
    if let Some((s, _)) = &store
        && !args.no_auth_http
    {
        let auth_addr = SocketAddr::new(args.bind, args.auth_port.unwrap_or(args.port));
        let started = (|| -> anyhow::Result<(SocketAddr, auth::tls::TlsSetup)> {
            let tls = auth::tls::setup(s, args.tls_cert.as_deref(), args.tls_key.as_deref())?;
            let session_key = s.call_blocking(|r| r.secret("session_hmac_key", 32))??;
            let openhl = (auth_mode == auth::AuthMode::OpenHl).then(|| Arc::new(auth::Central::new(openhl_verifier(), &tls.fingerprint, auth_addr.ip())));
            if let Some(c) = openhl.clone() {
                // The keys are fetched now, not on the first player's sign-in.
                std::thread::spawn(move || c.verifier.keys.refresh(store::now(), false));
            }
            let ctx = auth::AuthContext {
                store: s.clone(),
                session_key: Arc::new(session_key),
                netcode_key,
                protocol_id: PROTOCOL_ID,
                game_addr: addr,
                issued: issued.clone(),
                limits: Arc::new(auth::limit::Limits::default()),
                status: status.clone(),
                attests: Default::default(),
                openhl,
                pack: pack_serve.clone(),
            };
            Ok((auth::http::start(ctx, tls.config.clone(), auth_addr)?, tls))
        })();
        match started {
            Ok((at, tls)) => info!(
                "auth: https on tcp {at} ({} certificate, SHA-256 {})",
                if tls.self_signed { "self-signed" } else { "configured" },
                shared::account::fingerprint_hex(&tls.fingerprint)
            ),
            Err(e) => {
                eprintln!("openhl-server: auth endpoints: {e:#}");
                std::process::exit(1);
            }
        }
    }
    info!(
        "auth: {} mode{}",
        match auth_mode {
            auth::AuthMode::Dev => "DEV (all-zero netcode key: any name joins; never expose this to the internet)",
            auth::AuthMode::OpenHl => "OpenHL accounts (join tickets: no password reaches this server; per-session connect tokens only)",
        },
        if store.is_some() { "; characters persist" } else { "" }
    );
    let persist_cfg = persist::PersistConfig {
        mode: auth_mode,
        save_every_s: persist::tuning::SAVE_INTERVAL_S.get().max(5.0),
        backup_dir: args.backup_dir.clone().unwrap_or_else(|| {
            let db = store::file_anchor(&args.db.clone().unwrap_or_else(store::default_path));
            db.parent().map_or_else(|| PathBuf::from("backups"), |d| d.join("backups"))
        }),
        backup_hour_utc: persist::tuning::BACKUP_HOUR.get().min(23),
        backup_keep: (persist::tuning::BACKUP_KEEP.get() as usize).max(1),
        db_backups: store.as_ref().and_then(|_| persist::PersistConfig::db_backups_for(&args.db.clone().unwrap_or_else(store::default_path))),
    };

    let (tx, rx) = mpsc::channel::<String>();
    std::thread::Builder::new()
        .name("console".into())
        .spawn(move || {
            for line in std::io::stdin().lock().lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        })
        .expect("console thread");

    // M4a: the game DB sits in the build's cache dir, a level or two above the world.
    let db = world.as_ref().and_then(|w| w.dir.ancestors().skip(1).take(3).map(|p| p.join("PhoenixGameData.sqlite")).find(|p| p.is_file()));
    // Floo fast travel (docs/design/floo-map.md): needs both the game DB and a real world (no
    // points without somewhere to stream them into).
    let floo_points = match (&db, &world) {
        (Some(db), Some(w)) => {
            let region_bounds: Vec<(Vec3, Vec3)> = w.regions.iter().filter(|r| !r.is_backdrop()).filter_map(|r| r.bounds).collect();
            match floo::load_points(db, w.origin_ue_cm, &region_bounds) {
                Ok(pts) => {
                    info!("floo: {} fast-travel points near this world", pts.len());
                    // rc150: each flame's arrival, for arrival sweeps (`RUST_LOG=...,openhl_server::floo_points=debug`).
                    for p in &pts {
                        debug!(target: "openhl_server::floo_points", "floo point {} {:.2} {:.2} {:.2}", p.name.replace(' ', "_"), p.pos.x, p.pos.y, p.pos.z);
                    }
                    pts
                }
                Err(e) => {
                    warn!("floo: no fast-travel points ({e:#})");
                    vec![]
                }
            }
        }
        (None, _) => {
            warn!("floo: off (no PhoenixGameData.sqlite next to the world)");
            vec![]
        }
        (_, None) => vec![],
    };
    // Dungeons & separate worlds (docs/design/dungeons.md, backlog item 4): the install's
    // provider/build id (only when the server opened its own direct runtime world — a `--cache`
    // server has nothing to build a separate world's content from) + every `DungeonEntrances`
    // marker (needs the game DB, like Floo).
    let dungeon_factory = direct.as_ref().and_then(|rt| {
        let install = hlassets::locate::find_install().ok()?;
        let cache_root = hlassets::locate::cache_dir(&install.build_id).ok()?;
        Some(dungeons::DungeonFactory { provider: rt.provider.clone(), build: rt.build.clone(), cache_root })
    });
    if dungeon_factory.is_none() {
        warn!("dungeons: off (no direct runtime world; pass neither --cache nor --world-dir to enable one)");
    }
    let dungeon_points = match (&db, dungeon_factory.is_some()) {
        (Some(db), true) => {
            let origin = world.as_ref().map_or([354430.0, -443246.0, -83000.0], |w| w.origin_ue_cm);
            match dungeons::load_points(db, origin) {
                Ok(pts) => {
                    info!("dungeons: {} entrance/exit marker(s)", pts.len());
                    pts
                }
                Err(e) => {
                    warn!("dungeons: no entrance data ({e:#})");
                    vec![]
                }
            }
        }
        _ => vec![],
    };
    // Whether the home's world cache is current (a realm host's snapshot predates a tier format bump:
    // every region is gathered again on first visit). Tier reports only, off the main thread.
    if let (Some(rt), Some(w)) = (direct.clone(), world.clone()) {
        let mut keys: Vec<String> = dungeon_points.iter().map(|m| m.world_key.clone()).collect();
        keys.sort();
        keys.dedup();
        std::thread::spawn(move || {
            let t = std::time::Instant::now();
            let c = prebuild::census(&rt, &w, &keys);
            info!("{} ({:.0} ms)", c.line(), t.elapsed().as_secs_f64() * 1000.0);
        });
    }
    // rc153: dungeon tiers the home's cache lacks are exported in the background now, not by a traveller's first entry.
    if let Some(f) = &dungeon_factory {
        dungeons::prewarm(f, &dungeon_points);
    }
    // World interactivity (backlog item 6, docs/design/collectibles.md): needs both the game DB
    // and a real world, same posture as Floo.
    let collectible_db = match (&db, &world) {
        (Some(db), Some(w)) => {
            let region_bounds: Vec<(Vec3, Vec3)> = w.regions.iter().filter(|r| !r.is_backdrop()).filter_map(|r| r.bounds).collect();
            match collectibles::load_points(db, w.origin_ue_cm, &region_bounds) {
                Ok(d) => {
                    info!("collectibles: {} collectible(s), {} Merlin Trial(s) near this world", d.collectibles.len(), d.trials.len());
                    d
                }
                Err(e) => {
                    warn!("collectibles: no collectible/puzzle data ({e:#})");
                    collectibles::CollectibleDb::default()
                }
            }
        }
        (None, _) => {
            warn!("collectibles: off (no PhoenixGameData.sqlite next to the world)");
            collectibles::CollectibleDb::default()
        }
        (_, None) => collectibles::CollectibleDb::default(),
    };

    let react_world = worldfx::ReactWorld::new(store.as_ref().map(|(s, _)| s.clone()));
    let world_objects = match &store {
        Some((s, _)) => collectibles::WorldObjects::with_store(db.clone(), s.clone()),
        None => collectibles::WorldObjects::new(db.clone()),
    };
    app.insert_resource(status::StoreInfo {
        mode: match auth_mode {
            auth::AuthMode::Dev => "dev mode",
            auth::AuthMode::OpenHl => "OpenHL accounts",
        },
        db: store.as_ref().map(|_| args.db.clone().unwrap_or_else(store::default_path)),
        backups: persist_cfg.backup_dir.clone(),
        db_backups: persist_cfg.db_backups.clone(),
    });
    if let Some((s, thread)) = store {
        match &persist_cfg.db_backups {
            Some(how) => info!("backups: {how}"),
            None => persist::backup_on_start(&s, persist_cfg.backup_dir.clone()),
        }
        app.insert_resource(s).insert_resource(thread);
    }
    app.insert_resource(persist_cfg)
        .insert_resource(issued)
        .insert_resource(status)
        .add_systems(Update, count_players)
        .init_resource::<persist::PersistCommands>()
        .add_message::<persist::CollectibleClaimed>()
        .add_message::<persist::ChestClaimed>()
        .add_observer(persist::on_player_removed)
        .add_systems(
            Update,
            (persist::advance_joins, spawn_joins, persist::apply_restore, persist::save_changes, persist::save_claims).chain().after(receive_hello),
        )
        .add_systems(Update, (persist::resume_dungeons, persist::admin_commands.after(console), persist::nightly_backup, persist::checkpoint_wal))
        .add_systems(Last, (persist::flush_on_exit, log_stalls))
        // rc153: the frame's own work, for the dungeon spawns' spare-time budget (`dungeons::spawn_budget_ms`).
        .add_systems(First, dungeons::frame_start)
        .add_systems(Last, dungeons::frame_end.after(log_stalls));

    // The all-zero world.json placeholder with no tier report to correct it: `place_players` drops
    // it onto the floor in its column once the colliders there are in.
    // HL's dive transitions (`vault_dive`, world index v20): the underwater vaults' way in and out.
    let dives = direct.as_ref().map_or_else(vault_dive::Dives::default, |rt| vault_dive::Dives::from_index(&rt.index.swim_teleports, world.as_ref().map_or([354430.0, -443246.0, -83000.0], |w| w.origin_ue_cm)));
    if !dives.0.is_empty() {
        info!("dives: {} underwater-vault whirlpool(s)", dives.0.len());
    }
    // Guidance pass (fun-review backlog 4): HL's Room of Requirement Floo row, mapped at the Room's door.
    let room_floo = match &db {
        Some(db) => {
            let door = dungeon_points.iter().filter(|m| !m.is_exit && dungeons::is_room_of_requirement(&m.world_key)).min_by_key(|m| m.dungeon_name != m.world_key).map(|m| m.pos);
            let r = floo::load_room(db, door);
            if let Some((p, arrival, _)) = &r.0 {
                info!("floo: the Room of Requirement's Floo at its door ({:.1}, {:.1}, {:.1}), arriving at ({:.1}, {:.1}, {:.1}) in the Room", p.pos.x, p.pos.y, p.pos.z, arrival.x, arrival.y, arrival.z);
            }
            r
        }
        None => floo::RoomFloo(None),
    };
    let spawn_unresolved = world.as_ref().is_some_and(|_| spawn.0 == Vec3::ZERO);
    app.insert_resource(ServerSettings { addr, lag: args.lag.clone(), spawn, spawn_unresolved, world, stats_every: args.stats_secs.max(0.5), netcode_key })
        .insert_resource(cell_rooms)
        .insert_resource(Console(Mutex::new(rx)))
        .insert_resource(floo::FlooPoints(floo_points))
        .insert_resource(room_floo)
        .add_systems(Update, floo::discover_room)
        .insert_resource(dungeons::DungeonPoints(dungeon_points))
        .insert_resource(dives)
        .init_resource::<dungeons::DungeonInstances>()
        .init_resource::<dungeons::DungeonRooms>()
        .init_resource::<dungeons::ConsoleLeaves>()
        .init_resource::<dungeons::PluginTeleports>()
        .insert_resource(collectible_db)
        .insert_resource(world_objects)
        .insert_resource(react_world)
        .add_systems(Startup, (start_server, joinwarm::spawn_warm_foci.run_if(resource_exists::<joinwarm::Prewarm>)))
        .add_systems(Update, (mark_ready, joinwarm::sync_urgent, joinwarm::prefetch_foci))
        .add_observer(on_new_link)
        .add_observer(on_connected)
        .add_observer(on_disconnected)
        .add_systems(FixedLast, (write_netloco, log_mode_changes))
        .add_systems(FixedUpdate, (floo::pin_floo_held, dungeons::pin_dungeon_held))
        // Every long jump's shared hold / release (docs/design/transitions.md).
        .add_plugins(transit::TransitPlugin)
        .add_plugins((combat::ServerCombatPlugin, loadout::LoadoutPlugin, doors::DoorsPlugin, collectibles::CollectiblesPlugin, swim::SwimPlugin, worldfx::WorldFxPlugin, ambient::AmbientPlugin, locks::LocksPlugin, utility::UtilityPlugin, spelldoors::SpellDoorsPlugin))
        // M9 voice chat relay (docs/design/M9-voice-chat.md).
        .add_plugins(voice::VoicePlugin)
        // The game clock (NPC schedules + everyone's day/night), with or without the population.
        .add_plugins(clock::ClockPlugin { start_day: args.clock.0, start_min: args.clock.1 })
        // Weather (docs/FEATURE-GAPS.md "Weather (rain/storm)"); same posture as the clock.
        .add_plugins(weather::WeatherPlugin { winter: args.winter, initial: args.weather })
        // M02: the server-owned season/holiday calendar (replicated; drives collision + snow).
        .add_plugins(seasons::SeasonsPlugin { pin: args.season_pin })
        .init_resource::<population::PopulationCommands>()
        .init_resource::<enemies::EnemyCommands>()
        // rc185-load: `/floo discover` (console lines forwarded by `console`).
        .add_systems(Update, floo::console.after(console))
        .add_systems(
            Update,
            (
                receive_hello,
                place_players,
                floo::advance_floo,
                floo::discover,
                floo::receive_requests,
                dungeons::poll_instance_builds,
                dungeons::receive_requests,
                dungeons::advance,
                dungeons::console_leaves.after(console).before(dungeons::advance),
                dungeons::plugin_teleports.before(dungeons::console_leaves),
                dungeons::record_landing.after(dungeons::advance),
                dungeons::leave_on_respawn.after(dungeons::advance),
                dungeons::unload_idle.after(dungeons::leave_on_respawn),
                vault_dive::dive.after(dungeons::advance),
                update_rooms,
                receive_reports,
                receive_appearance,
                console,
                kick_expiry,
                log_stats,
            ),
        )
        // rc156: only players in the Overland stream its collision (`dungeons::overland_focus`).
        .add_systems(Update, dungeons::overland_focus.after(dungeons::advance).after(dungeons::leave_on_respawn).before(shared::worldcol::CollisionStreamSystems))
        // rc158: bodies spawned without collision layers walk on the Overland's only (`dungeons::overland_layers`).
        .add_systems(PreUpdate, dungeons::overland_layers);
    if let Some(f) = dungeon_factory {
        app.insert_resource(f);
    }
    // Open-world dungeons (docs/design/dungeons-open-world.md): puzzles, gates, chests, Contested
    // PvP inside every shared dungeon instance.
    app.add_plugins(dungeon_world::DungeonWorldPlugin);
    // Flying Keys (HL COM_19): the keys' splines are read from the install when there is one.
    app.add_plugins(flykeys::FlyingKeysPlugin { provider: direct.as_ref().map(|rt| rt.provider.clone()) });
    app.add_plugins(perf::PerfPlugin { every_s: args.stats_secs.max(0.5) });
    app.add_plugins((cheats::CheatsPlugin, session::SessionPlugin, status::StatusPlugin, crash::CrashPlugin, realm_sync::RealmSyncPlugin));
    if netdiag::enabled() {
        app.add_plugins(netdiag::NetDiagPlugin);
    }
    if !args.nav_probe.is_empty() {
        app.add_plugins(nav::NavProbePlugin(args.nav_probe.clone()));
    }
    // Gear / inventory / vendors / potions (roadmap item 7, docs/design/gear-inventory.md):
    // needs the game DB for GearItems/ItemDefinition/VendorStocks, same as everything else here.
    if let Some(db) = &db {
        app.add_plugins(inventory::InventoryPlugin { db: db.clone() });
        // Economy Stage A: the ledger's book, chest coin per account, `/economy`.
        app.add_plugins(economy::EconomyPlugin);
    } else {
        warn!("inventory: off (no PhoenixGameData.sqlite next to the world)");
    }
    match (db.clone(), args.npcs) {
        (_, 0) => info!("population: off (--npcs 0)"),
        (None, _) => warn!("population: off (no PhoenixGameData.sqlite next to the world)"),
        (Some(db), max_bodies) => {
            app.add_plugins((
                population::PopulationPlugin(population::PopulationConfig { db, max_bodies, max_crowd: args.crowd, provider: direct.as_ref().map(|rt| rt.provider.clone()) }),
                seats::SeatsPlugin,
                // NPC voices and barks (docs/design/npc-schedules.md "Voices").
                voices::VoicesPlugin(direct.as_ref().map(|rt| rt.provider.clone())),
            ));
        }
    }
    // Player emotes, sitting and interaction clips (after the population: shares its station table).
    app.add_plugins(social::SocialPlugin);
    // Economy integrity: the Dark flag's consequences and the spawn grace (server only).
    app.add_plugins(conduct::ConductPlugin);
    // Social pass (docs/design/social.md): study groups, nameplates, mentoring, formal duels.
    app.add_plugins(groups::GroupsPlugin);
    // Room of Requirement decorating (ror-decor pass): per-player Rooms, HL's conjurable decor, visits.
    app.add_plugins(ror::RorPlugin { db: db.clone() });
    // Stream G: wands / brooms / restyling rules, and Gringotts (HL `Locations` + the banker's HL look).
    {
        let origin = app.world().resource::<ServerSettings>().world.as_ref().map_or([354430.0, -443246.0, -83000.0], |w| w.origin_ue_cm);
        app.add_plugins((
            wardrobe::WardrobePlugin { db: db.clone(), origin },
            bank::BankPlugin { db: db.clone(), origin, provider: direct.as_ref().map(|rt| rt.provider.clone()) },
        ));
        // Economy Stage D: the trade window (HL's bound item types) and the Owl Post (HL's Owlery and Post Office).
        app.add_plugins((trade::TradePlugin { db: db.clone() }, owlpost::OwlPostPlugin { db: db.clone(), origin }));
        app.add_plugins((prophet::ProphetPlugin, tale::TalePlugin, moderation::ModerationPlugin, rp::RpPlugin, sinks::SinksPlugin, account_delete::AccountDeletePlugin));
        // Economy Stage E (docs/design/economy.md §6.3, §7.1): the Gringotts Exchange and the shops' living stock.
        app.add_plugins((economy::exchange::ExchangePlugin, economy::stock::StockPlugin));
        // Lore-loop §3-4: shop talk and the Relief Fund.
        app.add_plugins((economy::shoptalk::ShopTalkPlugin, economy::fund::FundPlugin));
        // Economy Stage G (docs/design/economy.md §6.4, §7.3, §8): events that change the world, Market Day and its stalls.
        app.add_plugins(worldloop::WorldLoopPlugin { db: db.clone() });
        // Contraband pass: moonlit contraband and the night smuggler of the Hog's Head alley.
        app.add_plugins(contraband::ContrabandPlugin);
        // Economy Stage F (docs/design/economy.md §5.1, §5.3, §8): craft mastery, the Enchanted Loom, house projects.
        app.add_plugins(crafts::CraftsPlugin { db: db.clone() });
    }
    // M4b: HL's placed spawn volumes (swept once from the cooked levels, cached next to the
    // runtime world), then the enemies and the ambient wildlife.
    if let Some(db) = &db
        && (args.enemies > 0 || args.wildlife > 0)
    {
        let t0 = std::time::Instant::now();
        let volumes = match (&direct, app.world().resource::<ServerSettings>().world.as_ref()) {
            (Some(rt), _) => {
                let path = rt.root.parent().unwrap_or(&rt.root).join("encounters.json");
                match hlassets::export::encounters::load_or_scan(&rt.provider, &path) {
                    Ok((v, cached)) => {
                        info!("spawn volumes: {} ({}) in {:.0} ms", v.len(), if cached { "cached" } else { "swept from the levels" }, t0.elapsed().as_secs_f32() * 1000.0);
                        v
                    }
                    Err(e) => {
                        warn!("spawn volumes: sweep failed ({e:#}); none");
                        vec![]
                    }
                }
            }
            (None, Some(w)) => {
                // A cache world: use a sweep cached next to a runtime world, if any.
                let path = w.dir.ancestors().skip(1).take(3).flat_map(|d| std::fs::read_dir(d).ok().into_iter().flatten().flatten().map(|e| e.path().join("encounters.json"))).find(|p| p.is_file());
                path.and_then(|p| std::fs::read(&p).ok())
                    .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                    .and_then(|v| serde_json::from_value(v["dovs"].clone()).ok())
                    .unwrap_or_default()
            }
            _ => vec![],
        };
        if args.enemies > 0 {
            // M4b dungeon enemies (docs/design/dungeons.md "Next"): only route a swept volume to a
            // separate world when it's a real one (an actual `DungeonEntrances` destination), not
            // just because its level path happens to look like one.
            let dungeon_keys = app.world().get_resource::<dungeons::DungeonPoints>().map(|p| p.0.iter().map(|m| m.world_key.clone()).collect()).unwrap_or_default();
            app.add_plugins(enemies::EnemiesPlugin(enemies::EnemiesConfig { db: db.clone(), volumes: volumes.clone(), max_enemies: args.enemies, dungeon_keys }));
            // Economy Stage C: the poacher fence deals at HL's poacher camps.
            let origin = app.world().resource::<ServerSettings>().world.as_ref().map_or([354430.0, -443246.0, -83000.0], |w| w.origin_ue_cm);
            let spots = vivarium::FenceSpots::from_volumes(&volumes, origin);
            info!("vivarium: the poacher fence deals at {} poacher camp(s)", spots.0.len());
            app.insert_resource(spots);
            // HL's combat barks (`VO_Enemy_*`), separate from the parked ambient chatter.
            app.add_plugins(enemy_barks::EnemyBarksPlugin(direct.as_ref().map(|rt| rt.provider.clone())));
            // rc102: world bosses (`worldboss.enabled`, off by default).
            app.add_plugins(worldboss::WorldBossPlugin { db: Some(db.clone()), provider: direct.as_ref().map(|rt| rt.provider.clone()) });
        }
        if args.wildlife > 0 {
            // HL's world-event rule book (DT_WorldEventDataTable), cached next to the spawn volumes; the creature events
            // run on the wildlife herds (docs/design/polish-ledger.md "World life").
            let events = match (&direct, app.world().resource::<ServerSettings>().world.as_ref()) {
                (Some(rt), _) => {
                    let path = rt.root.parent().unwrap_or(&rt.root).join("worldevents.json");
                    match hlassets::export::worldevents::load_or_build(&rt.provider, &path) {
                        Ok((v, _)) => v,
                        Err(e) => {
                            warn!("world events: table unavailable ({e:#}); none");
                            vec![]
                        }
                    }
                }
                (None, Some(w)) => w
                    .dir
                    .ancestors()
                    .skip(1)
                    .take(3)
                    .flat_map(|d| std::fs::read_dir(d).ok().into_iter().flatten().flatten().map(|e| e.path().join("worldevents.json")))
                    .find_map(|p| hlassets::export::worldevents::load_cached(&p))
                    .unwrap_or_default(),
                _ => vec![],
            };
            // The Hogwarts Express runs along HL's track spline (docs/design/polish-ledger.md "World life").
            if let Some(rt) = &direct {
                let origin = app.world().resource::<ServerSettings>().world.as_ref().map_or([354430.0, -443246.0, -83000.0], |w| w.origin_ue_cm);
                match hlassets::export::express::load_or_build(&rt.provider, origin, &rt.root.parent().unwrap_or(&rt.root).join("expressline.json")) {
                    Ok((line, _)) => {
                        app.add_plugins(train::TrainPlugin(line));
                    }
                    Err(e) => warn!("train: Hogwarts Express line unavailable ({e:#})"),
                }
            }
            app.add_plugins(wildlife::WildlifePlugin(wildlife::WildlifeConfig { db: db.clone(), volumes: volumes.clone(), max_agents: args.wildlife }));
            if !events.is_empty() {
                // Solved SceneRig timelines of the scripted events (`scenerigs.json` next to `worldevents.json`; clients read it too).
                let rigs = match &direct {
                    Some(rt) => {
                        let path = rt.root.parent().unwrap_or(&rt.root).join("scenerigs.json");
                        match hlassets::export::scenerig::load_or_build(&rt.provider, &events, &path) {
                            Ok((v, _)) => v,
                            Err(e) => {
                                warn!("world events: scene rigs unavailable ({e:#})");
                                vec![]
                            }
                        }
                    }
                    None => app
                        .world()
                        .resource::<ServerSettings>()
                        .world
                        .as_ref()
                        .and_then(|w| w.dir.ancestors().skip(1).take(3).flat_map(|d| std::fs::read_dir(d).ok().into_iter().flatten().flatten().map(|e| e.path().join("scenerigs.json"))).find_map(|p| hlassets::export::scenerig::load_cached(&p)))
                        .unwrap_or_default(),
                };
                app.add_plugins(worldevents::WorldEventsPlugin(worldevents::WorldEventsConfig { events, volumes, rigs }));
            }
        }
    }
    // Potions, gathering & magical beasts (docs/design/potions-gathering.md): HL's harvest points,
    // stations and dens, swept once from the cooked levels (cached next to the runtime world, like
    // the M4b spawn volumes), then the crafting rules and the wild beasts.
    if let Some(db) = &db {
        let t0 = std::time::Instant::now();
        let points = match (&direct, app.world().resource::<ServerSettings>().world.as_ref()) {
            (Some(rt), _) => {
                let path = rt.root.parent().unwrap_or(&rt.root).join("gathering.json");
                match hlassets::export::gathering::load_or_scan(&rt.provider, &path) {
                    Ok((v, cached)) => {
                        info!("gathering points: {} ({}) in {:.0} ms", v.len(), if cached { "cached" } else { "swept from the levels" }, t0.elapsed().as_secs_f32() * 1000.0);
                        v
                    }
                    Err(e) => {
                        warn!("gathering points: sweep failed ({e:#}); none");
                        vec![]
                    }
                }
            }
            (None, Some(w)) => w
                .dir
                .ancestors()
                .skip(1)
                .take(3)
                .flat_map(|d| std::fs::read_dir(d).ok().into_iter().flatten().flatten().map(|e| e.path().join("gathering.json")))
                .find_map(|p| hlassets::export::gathering::load_cached(&p))
                .unwrap_or_default(),
            _ => vec![],
        };
        // Economy Stage B: HL's region outlines (allowance ring / Wilds / Contested), cached next to
        // the gathering points.
        let regions = match (&direct, app.world().resource::<ServerSettings>().world.as_ref()) {
            (Some(rt), _) => {
                let path = rt.root.parent().unwrap_or(&rt.root).join("regions.json");
                match hlassets::export::regions::load_or_scan(&rt.provider, &path) {
                    Ok((v, cached)) => {
                        info!("region outlines: {} region(s) ({})", v.len(), if cached { "cached" } else { "read from Overland_Global_Map" });
                        v
                    }
                    Err(e) => {
                        warn!("region outlines: read failed ({e:#}); none");
                        vec![]
                    }
                }
            }
            (None, Some(w)) => w
                .dir
                .ancestors()
                .skip(1)
                .take(3)
                .flat_map(|d| std::fs::read_dir(d).ok().into_iter().flatten().flatten().map(|e| e.path().join("regions.json")))
                .find_map(|p| hlassets::export::regions::load_cached(&p))
                .unwrap_or_default(),
            _ => vec![],
        };
        // rc94 locomotion: HL's per-region flight ceilings (`DA_BroomFlyHeights` on the region
        // outlines); the predicting client builds the same table from its own install.
        if let Some(rt) = &direct {
            let origin = app.world().resource::<ServerSettings>().world.as_ref().map_or([354430.0, -443246.0, -83000.0], |w| w.origin_ue_cm);
            match (hlassets::export::regions::flight_shapes(&rt.provider), hlassets::export::regions::fly_heights(&rt.provider)) {
                (Ok(shapes), Ok(heights)) => {
                    let c = shared::flight::FlightCeilings::new(shapes.into_iter().map(|s| (s.key, s.outlines)).collect(), &heights, origin);
                    info!("flight ceilings: {} region(s) of {} height rows", c.regions.len(), heights.len());
                    app.insert_resource(c);
                }
                (a, b) => warn!("flight ceilings: unavailable ({:?} / {:?}); the single castle ceiling applies", a.err(), b.err()),
            }
        }
        app.add_plugins(gathering::GatheringPlugin(gathering::GatheringConfig { db: db.clone(), points: points.clone(), forage_respawn: gathering::tuning::FORAGE_RESPAWN_S.get().max(5.0), regions }));
        if args.beasts > 0 && app.world().contains_resource::<gathering::CraftCatalog>() {
            app.add_plugins(beasts::BeastsPlugin(beasts::BeastsConfig { db: db.clone(), points, max_agents: args.beasts }));
        }
        // Economy Stage C: the fence, raids and the Vivarium's systems (rules on `gathering::act`).
        if app.world().contains_resource::<gathering::CraftCatalog>() {
            app.add_plugins(vivarium::VivariumPlugin);
        }
    }
    // School life (docs/design/progression.md §1A): records + spell gating + house points always;
    // the timetable, lessons and patrols need the game DB.
    app.add_plugins(school::SchoolPlugin(school::SchoolConfig {
        db: db.clone(),
        settings: school::SchoolSettings::from_properties(args.progression),
    }));
    // Quests, tasks, achievements, collections (docs/design/rp-loop.md): after school life (it reads
    // the Student record and pays house points through its ledger).
    app.add_plugins(quests::QuestsPlugin { db: db.clone(), provider: direct.as_ref().map(|rt| rt.provider.clone()) });
    // Server plugins (docs/design/plugins.md): loaded and enabled before the server listens, so the
    // first player to join already sees every rule. Then the property layers close for boot.
    info!("config: {}", config_path.display());
    // rc151: `--no-plugins` still runs the host, with nothing loaded, so chat and `/stuck` work
    // (`OPENHL_NO_PLUGINS_CHAT=0`: no host at all, rc150).
    if args.no_plugins && !plugins::host_without_plugins() {
        info!("plugins: off (--no-plugins)");
    } else {
        app.add_plugins(plugins::PluginsPlugin(plugins::PluginsConfig {
            dir: args.plugins_dir.clone().unwrap_or_else(plugins::default_dir),
            state: config_path.parent().unwrap_or(std::path::Path::new("")).join("plugins"),
            toml: server_toml.clone(),
            gamedb: db.clone(),
            load: !args.no_plugins,
        }));
    }
    app.insert_resource(server_toml).add_plugins(props_cfg::PropsPlugin);
    info!("{}", shared::version::describe(PROTOCOL_ID));
    info!("openhl-server listening on udp {addr} (protocol {PROTOCOL_ID:#x}){}", if args.lag.is_some() { " with receive-side lag" } else { "" });
    if !args.bind.is_loopback() || args.public {
        for l in hosting_checklist(addr, args.auth_port.unwrap_or(args.port), !args.no_auth_http && !args.no_db, &args.db.clone().unwrap_or_else(store::default_path)) {
            info!("{l}");
        }
    }
    // The shutdown's exit code: 0 (`/quit`, `/restart`), 101 (repeated panics, crash.rs), 75 (idle,
    // `server.idle_exit_s`), 69 (the shared store's database unreachable for `realm.outage_stop_s`),
    // 130 (Ctrl+C / SIGTERM; `OPENHL_SERVER_EXIT_CODES=0`: 0, as before RC63).
    // Last: its markers go round every schedule the plugins above added.
    if stallprobe::enabled() {
        app.add_plugins(stallprobe::StallProbePlugin);
    }
    if let AppExit::Error(code) = app.run() {
        let code = code.get();
        if code != shutdown::CTRL_C_EXIT || shared::social::env_on("OPENHL_SERVER_EXIT_CODES") {
            std::process::exit(code.into());
        }
    }
}

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

#[derive(Resource)]
struct ServerSettings {
    addr: SocketAddr,
    lag: Option<LinkConditionerConfig>,
    /// The start (feet, yaw): world.json `player_start`, else the origin tier's ([`world_start`]).
    spawn: (Vec3, f32),
    /// `spawn` is still the world.json origin placeholder (y not on any known floor yet).
    spawn_unresolved: bool,
    world: Option<Arc<WorldIndex>>,
    stats_every: f32,
    /// M8: the netcode private key (all-zero in `--auth dev`, random per process otherwise).
    netcode_key: [u8; 32],
}

/// Lightyear room per world region, and each region's neighbourhood.
#[derive(Resource)]
struct CellRooms {
    rooms: Vec<RoomId>,
    neighbours: Vec<Vec<usize>>,
    flat: RoomId,
}

impl CellRooms {
    fn player_rooms(&self, cell: Option<usize>) -> Rooms {
        Rooms::single(cell.and_then(|c| self.rooms.get(c).copied()).unwrap_or(self.flat))
    }

    fn viewer_rooms(&self, cell: Option<usize>) -> Rooms {
        let mut r = Rooms::single(self.flat);
        if let Some(n) = cell.and_then(|c| self.neighbours.get(c)) {
            for &j in n {
                r.add_room(self.rooms[j]);
            }
        }
        r
    }
}

#[derive(Resource)]
struct Console(Mutex<mpsc::Receiver<String>>);

/// On a player entity.
#[derive(Component)]
struct ServerPlayer {
    link: Entity,
    peer: PeerId,
    placed: bool,
    spawned_at: f32,
    cell: Option<usize>,
}

/// Server-wide limits (`server.*`; docs/properties/server.md; server hardening 2026-10-30).
pub mod server_tuning {
    shared::tunables! {
        prefix = "server";
        /// Most players in the game at once (`--max-players`; parked bodies of dropped links
        /// don't count). A join over it is refused with "the server is full"; `/v1/health`
        /// reports it as the server's capacity.
        #[prop(min = 1.0, max = 1000.0, reload = Restart)]
        pub static MAX_PLAYERS: u32 = 100;
        /// Caught frame panics allowed within 60 s: the server reports each one, saves and keeps
        /// running; one more and it saves and stops instead (`OPENHL_SERVER_PANIC_RESUME=0`: stop
        /// at the first).
        #[prop(min = 1.0, max = 100.0, reload = Restart)]
        pub static PANIC_RESUME_MAX: u32 = 3;
        /// RC63 (cloud realms that sleep): with no player in the game, no parked body and no link
        /// connecting for this long, the server shuts down as `/quit` does (players saved, the
        /// shutdown backup) and exits with code 75 so its host can stop the machine. 0: never.
        #[prop(unit = "s", min = 0.0)]
        pub static IDLE_EXIT_S: f32 = 0.0;
        /// `/restart` and `/quit` from the console count down this long while players are online:
        /// everyone is told how long is left (chat and a toast), then saved and disconnected.
        /// `/restart <seconds>` picks another time, `/restart now` skips it, `/cancel` calls it off.
        /// 0: no countdown.
        #[prop(unit = "s", min = 0.0, max = 3600.0)]
        pub static RESTART_COUNTDOWN_S: f32 = 60.0;
        /// Where this server is: an ISO 3166-1 alpha-2 country code in capitals (`GB`, `US`, `DE`).
        /// `/v1/health` reports it as `country` and the launcher's server list shows its flag.
        /// Empty (or anything but two capital letters): not reported.
        #[prop()]
        pub static COUNTRY: String = String::new();
    }
}

/// Body tunables (`bodies.*`; docs/properties/bodies.md).
pub mod body_tuning {
    shared::tunables! {
        prefix = "bodies";
        /// Players' bodies push each other (false: they pass through each other, as in most MMOs).
        /// The owner's prediction can't model another player's body (it only sees it ~100 ms late,
        /// interpolated), so with this on every bump mispredicts: a rollback per snapshot while two
        /// bodies touch (gameplay v6: game-14's 149-rollback jog, the swarm runs' ~150 per 5 s).
        #[prop()]
        pub static PLAYERS_COLLIDE: bool = false;
        /// Players' bodies push NPCs (students, staff, vendors, ambient people) and are pushed by
        /// them (false: they pass through each other; owner, 2026-10-07). Creatures and enemies
        /// (beasts, trolls, spiders, dark wizards: anything with a `Creature`) always block.
        /// Clients never model an NPC's body, so with this on every bump mispredicts (a rollback per snapshot while touching).
        #[prop()]
        pub static PLAYERS_COLLIDE_NPCS: bool = false;
        /// Creatures and enemies can push a player who isn't walking into them (false: a player
        /// standing, or moving any way but into a touching creature, is immovable to creatures;
        /// they still block a player who walks into them). Clients have no creature colliders, so
        /// with this on every press mispredicts (gameplay v8 A/B: an idle player among 4 attacking
        /// spiders took 2-12 rollbacks per 5 s with it on, 2-4 off, all hit knockback). Melee hits'
        /// knockback is separate and unaffected.
        #[prop()]
        pub static CREATURES_PUSH_PLAYERS: bool = false;
    }
}

/// Gameplay v6/v7: player bodies don't collide with each other unless `bodies.players_collide`
/// (see [`body_tuning::PLAYERS_COLLIDE`]), nor with NPC bodies (`shared::net::Npc`) unless
/// `bodies.players_collide_npcs`. Creatures and enemies still block. Players carry
/// `ActiveCollisionHooks::FILTER_PAIRS`. No client mirror is needed: a client's only body is its
/// own player (remote players, NPCs and creatures are interpolated visuals without colliders),
/// so its prediction already passes through them; this makes the server agree.
#[derive(bevy::ecs::system::SystemParam)]
struct PlayerPassThrough<'w, 's> {
    players: Query<'w, 's, (), With<ServerPlayer>>,
    npcs: Query<'w, 's, (), (With<shared::net::Npc>, Without<shared::enemy::Creature>)>,
}

impl CollisionHooks for PlayerPassThrough<'_, '_> {
    fn filter_pairs(&self, a: Entity, b: Entity, _commands: &mut Commands) -> bool {
        let (pa, pb) = (self.players.contains(a), self.players.contains(b));
        if pa && pb {
            return body_tuning::PLAYERS_COLLIDE.get();
        }
        if (pa && self.npcs.contains(b)) || (pb && self.npcs.contains(a)) {
            return body_tuning::PLAYERS_COLLIDE_NPCS.get();
        }
        true
    }
}

/// Gameplay v8: a player is immovable to creatures ([`Dominance`] above theirs) unless it is
/// walking into one it touches; then equal dominance, so the creature still blocks it as before.
/// With `enemy.client_proxies` on (gameplay v9) the walking player is *below* the creature instead:
/// the creature doesn't give way at all, exactly like the client's kinematic proxy of it, so the
/// owner's prediction of the contact matches (equal dominance let the player nudge the creature
/// along, which the proxy can't predict).
/// A creature pressing on an idle (or retreating, strafing) player can't shove it, which its
/// client (no creature collider) could never predict. `bodies.creatures_push_players` restores the
/// old mutual pushing. Static and kinematic bodies always dominate anyway.
fn player_dominance(
    mut commands: Commands,
    players: Query<(Entity, &Position, &PlayerInput, &PlayerWorld, Option<&Dominance>), With<ServerPlayer>>,
    creatures: Query<(&Position, &PlayerWorld, Option<&shared::enemy::HitBody>), With<shared::enemy::Creature>>,
) {
    let push = body_tuning::CREATURES_PUSH_PLAYERS.get();
    for (e, pos, input, world, dom) in &players {
        let want = if push { 0 } else { player_dominance_for(pos.0, input.world_move(), world, creatures.iter().map(|(p, w, h)| (p.0, w, h.map_or(shared::movement::CAPSULE_RADIUS, |h| h.radius)))) };
        if dom.map_or(0, |d| d.0) != want {
            commands.entity(e).try_insert(Dominance(want));
        }
    }
}

/// 1 (immovable to creatures) unless `mv` heads into a creature of `world` touching the capsule.
fn player_dominance_for<'a>(pos: Vec3, mv: Vec3, world: &PlayerWorld, creatures: impl Iterator<Item = (Vec3, &'a PlayerWorld, f32)>) -> i8 {
    let into = if shared::enemy::tuning::CLIENT_PROXIES.get() { -1 } else { 0 };
    if mv.length_squared() < 1e-4 {
        return 1;
    }
    for (cp, cw, r) in creatures {
        if cw != world {
            continue;
        }
        let to = (cp - pos).with_y(0.0);
        let touch = r + shared::movement::CAPSULE_RADIUS + 0.15;
        if (cp.y - pos.y).abs() < 3.0 && to.length_squared() < touch * touch && mv.dot(to) > 0.0 {
            return into;
        }
    }
    1
}

/// Tags a new player body for the pass-through hook, and makes it no platform for other
/// characters' ground sensors: tnua's sensor is a spatial cast that collision hooks don't filter,
/// so a body passing through a player would otherwise float up onto it.
fn on_player_body(add: On<Add, ServerPlayer>, mut commands: Commands) {
    commands.entity(add.entity).try_insert((ActiveCollisionHooks::FILTER_PAIRS, shared::movement::TnuaNotPlatform));
}

/// NPC bodies are no platform either (see [`on_player_body`]): a player walking through one
/// mustn't stand on it, which its client (no NPC collider) could never predict.
fn on_npc_body(add: On<Add, shared::net::Npc>, mut commands: Commands) {
    commands.entity(add.entity).try_insert(shared::movement::TnuaNotPlatform);
}

/// On a client link entity.
#[derive(Component, Default)]
struct ClientInfo {
    name: Option<String>,
    player: Option<Entity>,
    bot: bool,
    last_traffic: LinkTraffic,
    last_stats_at: f32,
    report: Option<ClientReport>,
    kick_at: Option<f32>,
    /// M8: a `Hello` was accepted and the player is being loaded (`persist::PendingJoin`).
    joining: bool,
    /// Server hardening: unlinked by a kick (its body goes at once instead of parking).
    kicked: bool,
    /// Server hardening: unlinked for silence (`session::watch_links`), once.
    timed_out: bool,
}

// ---------------------------------------------------------------------------
// Connection lifecycle
// ---------------------------------------------------------------------------

fn start_server(mut commands: Commands, settings: Res<ServerSettings>) {
    let server = commands
        .spawn((
            Name::new("Server"),
            NetcodeServer::new(NetcodeConfig { protocol_id: PROTOCOL_ID, private_key: settings.netcode_key, ..default() }),
            LocalAddr(settings.addr),
            ServerUdpIo::default(),
            Server::new(settings.lag.clone().map(RecvLinkConditioner::new)),
        ))
        .id();
    commands.trigger(Start { entity: server });
}

/// RC64 cold start: once lightyear's netcode server has started (UDP answering), `/v1/health` turns
/// ready and login / connect issue tokens again (`auth::ServerStatus::ready`). rc89: and once the
/// ground under the default spawn and the common rooms is in (`joinwarm::gate`, capped).
fn mark_ready(
    status: Option<Res<auth::ServerStatus>>,
    started: Query<(), (With<NetcodeServer>, With<lightyear::prelude::server::Started>)>,
    time: Option<Res<Time>>,
    wc: Option<Res<WorldCollision>>,
    prewarm: Option<ResMut<joinwarm::Prewarm>>,
    mut done: Local<bool>,
) {
    if *done || started.is_empty() {
        return;
    }
    if let Some(mut pre) = prewarm
        && !joinwarm::gate(&mut pre, wc.as_deref(), time.as_ref().map_or(0.0, |t| t.elapsed_secs()))
    {
        return;
    }
    *done = true;
    if let Some(s) = status
        && !s.is_ready()
    {
        s.ready.store(true, std::sync::atomic::Ordering::Relaxed);
        info!("auth: the netcode server is listening; /v1/health is ready and connect tokens are issued");
    }
}

fn on_new_link(trigger: On<Add, LinkOf>, mut commands: Commands) {
    commands
        .entity(trigger.entity)
        .insert((ReplicationSender, Name::new("ClientLink"), LinkTraffic::default(), ClientInfo::default()));
}

fn on_connected(trigger: On<Add, Connected>, q: Query<&RemoteId, With<ClientOf>>) {
    if let Ok(id) = q.get(trigger.entity) {
        info!("peer {:?} connected (link {:?}); waiting for Hello", id.0, trigger.entity);
    }
}

fn on_disconnected(trigger: On<Add, Disconnected>, q: Query<(Option<&RemoteId>, &ClientInfo), With<ClientOf>>) {
    if let Ok((id, info)) = q.get(trigger.entity) {
        info!("{} ({:?}) disconnected", info.name.as_deref().unwrap_or("<no name>"), id.map(|i| i.0));
    }
}

/// The first `Hello` of a link: who is this (M8: an account-bound connect token, a dev name, or
/// nobody to persist — `persist::identify`)? Accepted links get a `persist::PendingJoin`; the
/// player spawns once its character is loaded (`spawn_joins`).
fn receive_hello(
    mut commands: Commands,
    time: Res<Time>,
    cfg: Res<persist::PersistConfig>,
    store: Option<Res<store::Store>>,
    issued: Res<auth::IssuedTokens>,
    mut links: Query<(Entity, &RemoteId, &mut MessageReceiver<Hello>, &mut MessageSender<ServerNotice>, &mut ClientInfo, Option<&lightyear::netcode::TokenUserData>, Option<&PeerAddr>), With<ClientOf>>,
    // Server hardening: the player cap (parked bodies of dropped links don't count).
    in_game: Query<(), (With<ServerPlayer>, Without<session::Parked>)>,
) {
    let cap = server_tuning::MAX_PLAYERS.get() as usize;
    let mut joining = links.iter().filter(|l| l.4.joining).count();
    for (link, remote, mut rx, mut tx, mut info, user_data, peer) in &mut links {
        for hello in rx.receive() {
            if info.player.is_some() || info.joining || info.kick_at.is_some() {
                if info.player.is_some() {
                    cheats::note(info.name.as_deref().unwrap_or("?"), cheats::Check::HelloRepeat, "");
                }
                continue;
            }
            if in_game.iter().count() + joining >= cap {
                warn!("join refused for peer {:?}: the server is full ({cap} players)", remote.0);
                tx.send::<ReliableChannel>(ServerNotice { text: format!("the server is full ({cap} players); try again later"), kicked: true });
                info.kick_at = Some(time.elapsed_secs() + 0.5);
                continue;
            }
            let client_id = match remote.0 {
                PeerId::Netcode(id) => Some(id),
                _ => None,
            };
            match persist::identify(cfg.mode, store.is_some(), client_id, user_data.map(|u| &u.0), &hello, Some(&issued), peer.map(|p| p.0.ip())) {
                Ok(identity) => {
                    info.joining = true;
                    joining += 1;
                    info.bot = hello.bot;
                    commands.entity(link).insert(persist::PendingJoin::new(hello, identity));
                }
                Err(why) => {
                    warn!("join refused for peer {:?}: {why}", remote.0);
                    tx.send::<ReliableChannel>(ServerNotice { text: why, kicked: true });
                    info.kick_at = Some(time.elapsed_secs() + 0.5);
                }
            }
        }
    }
}

/// Spawns each loaded join: at its saved spot (M8) or the first free slot around the start.
fn spawn_joins(
    mut commands: Commands,
    time: Res<Time>,
    settings: Res<ServerSettings>,
    rooms: Res<CellRooms>,
    cfg: Res<persist::PersistConfig>,
    dungeon_points: Res<dungeons::DungeonPoints>,
    respawn: Option<Res<combat::RespawnPoint>>,
    mut links: Query<(Entity, &RemoteId, &mut persist::PendingJoin, &mut MessageSender<ServerNotice>, &mut MessageSender<FlooDiscovered>, &mut ClientInfo), With<ClientOf>>,
    players: Query<(&PlayerName, &Position, Option<&persist::Persisted>, Has<session::Parked>, Entity)>,
    mut plugin_gate: Option<ResMut<plugins::PluginHost>>,
) {
    // Names / positions of players spawned during this run (their commands are deferred).
    let mut fresh: Vec<(String, Vec3)> = vec![];
    for (link, remote, mut pending, mut tx, mut floo_tx, mut info) in &mut links {
        if let Some(why) = pending.failed() {
            warn!("join failed for peer {:?}: {why}", remote.0);
            tx.send::<ReliableChannel>(ServerNotice { text: format!("couldn't load your character: {why}"), kicked: true });
            info.kick_at = Some(time.elapsed_secs() + 0.5);
            info.joining = false;
            commands.entity(link).remove::<persist::PendingJoin>();
            continue;
        }
        let Some(record) = pending.take_ready() else { continue };
        commands.entity(link).remove::<persist::PendingJoin>();
        info.joining = false;
        let hello = pending.hello.clone();
        // Plugins: `player-pre-login` (cancellable; the reason is the kick text). Fires once the
        // character is loaded (so `character-id` / `first-join` are known), before any spawn.
        {
            use plugin_host::wit_events as pev;
            let (account, character_id, ephemeral) = match &pending.identity {
                persist::Identity::Account { account_id, character_id } => (format!("account:{account_id}"), *character_id, false),
                persist::Identity::Dev { name } => (format!("dev:{}", name.to_ascii_lowercase()), 0, false),
                persist::Identity::Ephemeral => (String::new(), 0, true),
            };
            let name = record.as_ref().map_or_else(|| hello.name.trim().chars().filter(|c| !c.is_control()).take(24).collect(), |r| r.row.name.clone());
            let pre = pev::PreLogin { name, character_id, account, bot: hello.bot, first_join: record.is_none() && !ephemeral };
            if let Err(why) = plugins::gate(plugin_gate.as_deref_mut(), pev::Event::PlayerPreLogin(pre)) {
                let why = why.unwrap_or_else(|| "this server refused the join".into());
                warn!("join refused by a plugin for peer {:?}: {why}", remote.0);
                tx.send::<ReliableChannel>(ServerNotice { text: why, kicked: true });
                info.kick_at = Some(time.elapsed_secs() + 0.5);
                continue;
            }
        }
        {
            // Unique display name (an account character's own name; a kicked older session of
            // the same account doesn't count — it's on its way out).
            let base: String = match &record {
                Some(r) => r.row.name.clone(),
                None => hello.name.trim().chars().filter(|c| !c.is_control()).take(24).collect(),
            };
            let base = if base.is_empty() { "player".to_owned() } else { base };
            // (A parked body doesn't hold its name: an unpersisted one of the same name gives way below.)
            let taken = |n: &str| {
                players.iter().any(|p| !p.2.is_some_and(|p| p.frozen) && !p.3 && p.0.0.eq_ignore_ascii_case(n)) || fresh.iter().any(|f| f.0.eq_ignore_ascii_case(n))
            };
            let mut name = base.clone();
            let mut k = 2;
            while taken(&name) {
                name = format!("{base}#{k}");
                k += 1;
            }
            // M8: a saved character comes back where it left (a dungeon: at that dungeon's exit,
            // then back inside — `persist::ResumeDungeon`).
            let saved = persist::spawn_point(record.as_deref(), &dungeon_points.0, respawn.as_deref().map(|r| r.feet));
            // Else the first free slot of a golden-angle spiral around the start (no body within 1.3 m).
            let (start, start_yaw) = settings.spawn;
            let occupied = |p: Vec3| {
                players.iter().any(|(_, q, ..)| (q.0 - p).with_y(0.0).length() < 1.3 && (q.0.y - p.y).abs() < 3.0)
                    || fresh.iter().any(|f| (f.1 - p).with_y(0.0).length() < 1.3)
            };
            let (feet, yaw, resume) = match saved {
                Some((feet, yaw, resume)) => (feet, yaw, resume),
                None => (
                    (0..64)
                        .map(|k| {
                            let (ang, r) = (k as f32 * 2.399_963, 1.3 * (k as f32).sqrt());
                            start + Vec3::new(ang.cos(), 0.0, ang.sin()) * r
                        })
                        .find(|p| !occupied(*p))
                        .unwrap_or(start),
                    start_yaw,
                    None,
                ),
            };
            fresh.push((name.clone(), feet));
            for (n, _, p, parked, e) in &players {
                if parked && p.is_none() && n.0.eq_ignore_ascii_case(&name) {
                    info!("session: \"{name}\" is back; the unsaved parked body gives way");
                    commands.entity(e).try_despawn();
                }
            }
            let look = record.as_ref().map_or_else(|| hello.appearance.clone(), |r| r.row.appearance.clone());
            // Floo fast travel (docs/design/floo-map.md "Unlocks"): every character knows 3 Floo
            // Flames from the start (the owner's override decision: Great Hall, Library,
            // Transfiguration Courtyard, the same three for every house), plus its saved ones.
            // Owner's playtest (2026-10-12): a persisted join *always* has a record — the store
            // creates a brand-new character's row before this runs (`persist::advance_joins`) —
            // so `None` alone never meant "new" there and new characters started knowing no
            // flame. `floo::starting_discovered` adds the three to every join's saved set.
            let discovered = floo::Discovered(floo::starting_discovered(record.as_ref().map(|r| r.floo.as_slice())));
            // A restored character's full set reaches the client via `persist::apply_restore`'s
            // `ProgressSync.floo` (a `Restore` component, inserted below); a brand-new one has no
            // such sync, so without this its pre-seeded `DEFAULT_DISCOVERED` set would sit on the
            // server only — the map/prompt would wrongly show Great Hall/Library/Transfiguration
            // Courtyard as undiscovered (found live, docs/design/floo-map.md "Unlocks").
            let new_floo_names: Vec<String> = if record.is_none() { discovered.0.iter().cloned().collect() } else { vec![] };
            let collected = collectibles::Collected(
                record.as_ref().map(|r| r.collectibles.iter().map(|c| c.0.clone()).chain(r.chests.iter().map(|c| c.0.clone())).collect()).unwrap_or_default(),
            );
            let body = feet + Vec3::Y * (FLOAT_HEIGHT + 0.05);
            let cell = settings.world.as_ref().and_then(|w| w.cell_at(feet));
            let rot = Quat::from_rotation_y(yaw);
            let player = commands
                .spawn((
                    Name::new(format!("Player {name}")),
                    PlayerName(name.clone()),
                    ServerPlayer { link, peer: remote.0, placed: false, spawned_at: time.elapsed_secs(), cell },
                    Transform::from_translation(body).with_rotation(rot),
                    Position(body),
                    Rotation(rot),
                    ActionState::<PlayerInput>::default(),
                    NetLoco::default(),
                    // M4: the character's look (replicated to everyone, once / on change): the
                    // stored one (M8), else the client's own.
                    look,
                    // Floo fast travel (docs/design/floo-map.md): discovery is server-owned (and,
                    // M8, persisted); the periodic proximity scan picks up the spawn point within 1 s.
                    // Dungeons & separate worlds (docs/design/dungeons.md): every player joins in
                    // the Overland (M8: one saved inside a dungeon is then taken back in).
                    // (Nested: bevy's tuple `Bundle` impl has an arity limit.)
                    (FlooFx::default(), discovered, floo::FlooPinch::default(), PlayerWorld::default(), DungeonFx::default(), collected),
                    // rc89: urgent until placed (its ground first, `joinwarm::sync_urgent` keeps it).
                    (CollisionFocus, UrgentFocus),
                    rooms.player_rooms(cell),
                    Replicate::to_clients(NetworkTarget::All),
                    PredictionTarget::to_clients(NetworkTarget::Single(remote.0)),
                    // Server hardening: the body outlives a dropped link (`session`; OPENHL_SESSION_RESUME=0: not).
                    ControlledBy { owner: link, lifetime: session::lifetime() },
                ))
                .id();
            commands.entity(link).insert(rooms.viewer_rooms(cell));
            let persisted = record.is_some();
            if let Some(rec) = record {
                commands.entity(player).insert((persist::Persisted::new(rec.row.account_id, rec.row.id, time.elapsed_secs(), Some(&rec), cfg.save_every_s), persist::Restore(rec)));
            }
            if let Some(r) = resume {
                commands.entity(player).insert(r);
            }
            info!(
                "join: \"{name}\" (peer {:?}, client {}{}{}) -> player {player:?} at ({:.2}, {:.2}, {:.2}) region {}",
                remote.0,
                hello.version,
                if hello.bot { ", bot" } else { "" },
                match (&pending.identity, persisted) {
                    (persist::Identity::Account { .. }, _) => ", account",
                    (persist::Identity::Dev { .. }, true) => ", dev, persisted",
                    _ => ", not persisted",
                },
                feet.x,
                feet.y,
                feet.z,
                cell.and_then(|c| settings.world.as_ref().map(|w| w.regions[c].key.clone())).unwrap_or_else(|| "flat".into())
            );
            tx.send::<ReliableChannel>(ServerNotice { text: format!("welcome, {name}"), kicked: false });
            for n in &new_floo_names {
                floo_tx.send::<ReliableChannel>(FlooDiscovered(n.clone()));
            }
            info.name = Some(name);
            info.player = Some(player);
            info.bot = hello.bot;
        }
    }
}

/// The start point (feet, yaw). world.json's `player_start`, unless it is the direct runtime world's
/// all-zero placeholder (`hlassets::export::world` writes the world origin there; RC31: `/tp start`
/// and every new character went to (0, 0, 0)): then the start the exporter dropped onto the ground
/// of the origin's tier, from that tier's `tier_report.json` (the client reads the same value
/// from its level.json, `world::tier`). Still the placeholder when no such tier is exported yet:
/// [`place_players`] then finds the floor in that column once its colliders are in.
fn world_start(w: &shared::worldcol::WorldIndex) -> (Vec3, f32) {
    match w.player_start {
        Some(s) if s.0 != Vec3::ZERO => s,
        _ => origin_tier_start(w).unwrap_or((Vec3::ZERO, w.player_start.map_or(0.0, |s| s.1))),
    }
}

fn origin_tier_start(w: &shared::worldcol::WorldIndex) -> Option<(Vec3, f32)> {
    let mut best: Option<(f32, (Vec3, f32))> = None;
    for r in w.regions.iter().filter(|r| !r.is_backdrop() && r.bounds.is_some_and(|b| shared::worldcol::aabb_dist(Vec3::ZERO, b) == 0.0)) {
        let Some(dir) = &r.detail else { continue };
        let Ok(bytes) = std::fs::read(dir.join("tier_report.json")) else { continue };
        let Ok(rep) = serde_json::from_slice::<serde_json::Value>(&bytes) else { continue };
        let Some(p) = rep.get("player_start").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_f64()).map(|x| x as f32).collect::<Vec<f32>>()) else { continue };
        let Some(s) = shared::worldcol::player_start(&p) else { continue };
        // Several tiers may hold the origin (seasonal / holiday variants): the highest floor.
        if best.is_none_or(|b| s.0.y > b.0) {
            best = Some((s.0.y, s));
        }
        info!("spawn: origin tier {} drops the start to y {:.3}", r.key, s.0.y);
    }
    best.map(|b| b.1)
}

/// rc89: a join waits this long (s) for its ground before going to known-good ground instead (the
/// nearest Floo flame whose ground is in, else the spawn); before rc89 it was placed where it stood,
/// ground or not (the owner's live joins on 2026-11-16 were both placed by this, 59.9 s in).
const PLACE_FALLBACK_S: f32 = 60.0;
/// rc89: and is placed regardless after this long (s) (a world with no ground anywhere loaded).
const PLACE_GIVE_UP_S: f32 = 170.0;
/// rc89: a save's ground has been in this long (s) with no floor in its column: known-good ground
/// instead (timed from the ground's arrival, not the join: fresh colliders need a physics step).
const NO_FLOOR_WAIT_S: f32 = 3.0;

/// Gives a joined player its physics body once the colliders under it are in. rc89: a save under
/// the world (below its kill plane) or with no floor once its ground is in goes to the nearest
/// loaded Floo flame / the spawn instead, as does a join whose ground never comes.
fn place_players(
    mut commands: Commands,
    time: Res<Time>,
    wc: Option<Res<WorldCollision>>,
    // SpatialQuery reads every Position, so it can't coexist with the &mut query.
    mut set: ParamSet<(SpatialQuery, Query<(Entity, &PlayerName, &mut ServerPlayer, &mut Position, &mut Transform), Without<Character>>)>,
    mut next_log: Local<f32>,
    mut settings: ResMut<ServerSettings>,
    floo_points: Option<Res<floo::FlooPoints>>,
    mut planes: Local<Option<transit::KillPlanes>>,
    mut relocated: Local<std::collections::HashSet<Entity>>,
    mut ground_at: Local<std::collections::HashMap<Entity, f32>>,
    stairs: Option<Res<ambient::Staircases>>,
    stair_defs: Option<Res<shared::stairs::StairDefs>>,
) {
    let now = time.elapsed_secs();
    let planes = planes.get_or_insert_with(|| wc.as_deref().map(|wc| transit::KillPlanes::new(&wc.index)).unwrap_or_default());
    if !relocated.is_empty() {
        let q = set.p1();
        relocated.retain(|e| q.get(*e).is_ok_and(|p| !p.2.placed));
    }
    if !ground_at.is_empty() {
        let q = set.p1();
        ground_at.retain(|e, _| q.get(*e).is_ok_and(|p| !p.2.placed));
    }
    // What a joined, unplaced player (whose client can't move yet) is waiting on.
    if now >= *next_log {
        *next_log = now + 2.0;
        for (_, name, sp, pos, _) in set.p1().iter().filter(|(_, _, sp, ..)| !sp.placed) {
            if let Some(wc) = &wc {
                let (ready, near) = wc.ground_progress(pos.0);
                let (all_ready, loading, _) = wc.summary();
                info!(
                    "{} waiting for ground: {ready}/{near} regions within {:.0} m ready ({all_ready} ready, {loading} loading in all; waited {:.1} s)",
                    name.0,
                    wc.settings.place_radius_m,
                    now - sp.spawned_at
                );
            }
        }
    }
    let ground_ready = |p: Vec3| wc.as_ref().is_none_or(|wc| wc.ground_ready(p));
    let floo_list = floo_points.as_ref().map_or(&[][..], |f| f.0.as_slice());
    let spawn = settings.spawn.0;
    // Known-good ground for a join that can't stand where it was saved (rc89).
    let fallback = |from: Vec3| transit::fallback_footing(None, Some(spawn), floo_list, from, &ground_ready);
    let mut moves: Vec<(Entity, Vec3, &'static str)> = vec![];
    let mut todo: Vec<(Entity, Vec3, f32)> = vec![];
    for (e, _, sp, pos, _) in set.p1().iter().filter(|(_, _, sp, ..)| !sp.placed) {
        let waited = now - sp.spawned_at;
        let feet = pos.0 - Vec3::Y * (FLOAT_HEIGHT + 0.05);
        let first_move = !relocated.contains(&e);
        if first_move && wc.is_some() && planes.at(feet, transit::tuning::KILL_PLANE_MARGIN_M.get()).is_some_and(|k| feet.y < k) {
            moves.push((e, fallback(feet), "its saved position is under the world"));
        } else if ground_ready(pos.0) {
            // Only the ground under the spawn and what is right around it (`ground_ready`): the
            // rest of the collision radius keeps streaming, nearest first, after the player is in.
            let since = *ground_at.entry(e).or_insert(now);
            // rc93: saved on a flying stair that is not standing ground yet (this waiting body
            // builds it, `ambient::drive_staircases`): wait for the flight instead of landing on
            // whatever is under it.
            if now - since < transit::STAIR_HOLD_WAIT_S
                && let (Some(st), Some(defs)) = (&stairs, &stair_defs)
                && st.pending_at(defs, settings.world.as_deref(), pos.0)
            {
                continue;
            }
            todo.push((e, pos.0, waited));
        } else if waited >= PLACE_FALLBACK_S && first_move {
            let to = fallback(feet);
            if to.distance(feet) > 2.0 && ground_ready(to + Vec3::Y * (FLOAT_HEIGHT + 0.05)) {
                moves.push((e, to, "its ground is still not loaded"));
            } else {
                relocated.insert(e);
            }
        } else if waited >= PLACE_GIVE_UP_S {
            todo.push((e, pos.0, waited));
        }
    }
    for (e, to, why) in moves {
        relocated.insert(e);
        let mut q = set.p1();
        let Ok((_, name, sp, mut pos, mut tf)) = q.get_mut(e) else { continue };
        warn!("{}: {why} (waited {:.1} s); joining at ({:.2}, {:.2}, {:.2}) instead", name.0, now - sp.spawned_at, to.x, to.y, to.z);
        pos.0 = to + Vec3::Y * (FLOAT_HEIGHT + 0.05);
        tf.translation = pos.0;
    }
    for (e, at, waited) in todo {
        let probe = at + Vec3::Y * 2.0;
        let mut hit = set.p0().cast_ray(probe, Dir3::NEG_Y, 12.0, true, &SpatialQueryFilter::default()).map(|h| h.distance);
        // Nothing 2 m above / 10 m below (the world.json origin placeholder start, a stale saved
        // height): the floor in the whole column, as a transit landing finds it (after a moment:
        // colliders spawned this frame enter the query pipeline after the next physics step).
        if hit.is_none() && waited >= 1.0 {
            let filter = SpatialQueryFilter::from_excluded_entities([e]);
            hit = transit::column_floor(&set.p0(), &filter, &|x| x == e, at - Vec3::Y * (FLOAT_HEIGHT + 0.05)).map(|y| probe.y - y);
        }
        // rc89: the ground has been in for a while (colliders spawned this frame enter the query
        // pipeline only after the next physics step) and there is still no floor in the column (a
        // save in a hole, under a floor): known-good ground instead of a drop into the void.
        let ground_for = ground_at.get(&e).map_or(0.0, |t| now - t);
        if hit.is_none() && ground_for >= NO_FLOOR_WAIT_S && !relocated.contains(&e) && wc.is_some() {
            let feet = at - Vec3::Y * (FLOAT_HEIGHT + 0.05);
            let to = fallback(feet);
            relocated.insert(e);
            if to.distance(feet) > 2.0 {
                let mut q = set.p1();
                if let Ok((_, name, _, mut pos, mut tf)) = q.get_mut(e) {
                    warn!("{}: no floor under its saved position ({:.2}, {:.2}, {:.2}) once its ground loaded; joining at ({:.2}, {:.2}, {:.2}) instead", name.0, feet.x, feet.y, feet.z, to.x, to.y, to.z);
                    pos.0 = to + Vec3::Y * (FLOAT_HEIGHT + 0.05);
                    tf.translation = pos.0;
                }
                continue;
            }
        }
        // Colliders spawned this frame enter the query pipeline after the next physics step.
        if hit.is_none() && waited < 20.0 {
            continue;
        }
        let mut q = set.p1();
        let Ok((_, name, mut sp, mut pos, mut tf)) = q.get_mut(e) else { continue };
        match hit {
            Some(d) => {
                pos.0.y = probe.y - d + FLOAT_HEIGHT + 0.05;
                tf.translation = pos.0;
                // The placeholder start's own column (the spiral's first slot): its floor is the
                // start from now on (`/tp <name> start`, later new characters).
                if settings.spawn_unresolved && (pos.0 - settings.spawn.0).with_y(0.0).length() < 0.01 {
                    settings.spawn.0.y = probe.y - d;
                    settings.spawn_unresolved = false;
                    info!("spawn: start resolved onto the floor at ({:.2}, {:.2}, {:.2})", settings.spawn.0.x, settings.spawn.0.y, settings.spawn.0.z);
                }
            }
            None => warn!("{}: no ground under the spawn after {waited:.0} s; placing anyway", name.0),
        }
        commands.entity(e).insert(Character);
        sp.placed = true;
        relocated.remove(&e);
        info!("{} placed at ({:.2}, {:.2}, {:.2}) after {waited:.1} s", name.0, pos.x, pos.y - FLOAT_HEIGHT, pos.z);
    }
}

/// Stamps each player's state with lightyear's tick (the numbering every peer
/// shares: remote interpolation, projectiles and combat deadlines all use it).
fn write_netloco(timeline: Res<LocalTimeline>, mut q: Query<(&Locomotion, &mut NetLoco)>) {
    let tick = timeline.tick().0;
    for (loco, mut net) in &mut q {
        *net = NetLoco {
            tick,
            grounded: loco.grounded,
            mode: loco.mode,
            gait: loco.gait,
            bank: loco.bank,
            pitch: loco.pitch,
            mount_kind: loco.mount_kind,
            seated: loco.seated,
            phase: loco.phase,
            wading: (loco.wading.clamp(0.0, 1.0) * 255.0).round() as u8,
        };
    }
}

/// Logs every player's movement-mode / phase change (traversal polish: the headless bots'
/// broom / mount / landing checks read these lines).
fn log_mode_changes(mut last: Local<std::collections::HashMap<Entity, (shared::flight::MoveMode, shared::flight::MovePhase)>>, q: Query<(Entity, &PlayerName, &Locomotion, &Position), With<ServerPlayer>>) {
    for (e, name, loco, pos) in &q {
        let now = (loco.mode, loco.phase);
        let prev = last.insert(e, now);
        if prev.is_some_and(|p| p != now) {
            let (pm, pp) = prev.unwrap_or_default();
            info!(
                "move: {} {pm:?}/{pp:?} -> {:?}/{:?}{} at ({:.1}, {:.1}, {:.1})",
                name.0,
                loco.mode,
                loco.phase,
                if matches!(loco.mode, shared::flight::MoveMode::MountGround | shared::flight::MoveMode::MountFly) { format!(" ({:?})", loco.mount_kind) } else { String::new() },
                pos.x,
                pos.y - FLOAT_HEIGHT,
                pos.z
            );
        }
    }
    if last.len() > q.iter().len() + 64 {
        last.retain(|e, _| q.contains(*e));
    }
}

/// Interest management: rooms follow the region each player stands in. Skips anyone currently in
/// a dungeon (docs/design/dungeons.md): their `Position` is that world's own local frame, which
/// has nothing to do with the Overland's regions; `dungeons::advance` owns their room instead.
fn update_rooms(
    mut commands: Commands,
    time: Res<Time>,
    mut next: Local<f32>,
    settings: Res<ServerSettings>,
    rooms: Res<CellRooms>,
    mut players: Query<(Entity, &PlayerName, &Position, &mut ServerPlayer, &PlayerWorld)>,
) {
    let Some(w) = &settings.world else { return };
    if time.elapsed_secs() < *next {
        return;
    }
    *next = time.elapsed_secs() + 0.25;
    for (e, name, pos, mut sp, world) in &mut players {
        if !dungeons::in_overland(world) {
            continue;
        }
        let cell = w.cell_at(pos.0 - Vec3::Y * FLOAT_HEIGHT);
        if cell != sp.cell {
            info!(
                "{}: region {} -> {}",
                name.0,
                sp.cell.map_or("?", |c| w.regions[c].key.as_str()),
                cell.map_or("?", |c| w.regions[c].key.as_str())
            );
            sp.cell = cell;
            commands.entity(e).insert(rooms.player_rooms(cell));
            commands.entity(sp.link).insert(rooms.viewer_rooms(cell));
        }
    }
}

fn receive_reports(mut links: Query<(&mut MessageReceiver<ClientReport>, &mut ClientInfo), With<ClientOf>>) {
    for (mut rx, mut info) in &mut links {
        if let Some(r) = rx.receive().last() {
            info.report = Some(r);
        }
    }
}

/// M4: a player re-dressed (the creator in play); everyone sees the new look.
///
/// M07: at most one re-dress per [`REDRESS_SECS`] per link (each one re-replicates to everyone),
/// and a slot holding equipped gear always shows that gear (`inventory::reapply_equipped`'s
/// look), whatever the client sent. The house is locked by `school::lock_house`.
fn receive_appearance(
    time: Res<Time<Real>>,
    mut last: Local<std::collections::HashMap<Entity, f32>>,
    mut links: Query<(Entity, &mut MessageReceiver<SetAppearance>, &ClientInfo, &mut MessageSender<ServerNotice>), With<ClientOf>>,
    mut players: Query<(&mut Appearance, Option<&inventory::Inventory>, Option<&Position>, Option<&PlayerWorld>, Option<&shared::combat::PlayerId>)>,
    gear: Option<Res<inventory::GearCatalog>>,
    // Stream G: restyles at the salon, wands at Ollivanders, only owned handles / brooms (`wardrobe`).
    venues: Option<Res<wardrobe::Venues>>,
    wardrobe_sw: Option<Res<wardrobe::WardrobeSwitches>>,
    // Dev players (`wardrobe::DEV_NODE`, server.toml [permissions]) restyle anywhere.
    plugin_host: Option<Res<plugins::PluginHost>>,
) {
    const REDRESS_SECS: f32 = 1.0;
    let now = time.elapsed_secs();
    last.retain(|_, t| now - *t < 60.0);
    for (link, mut rx, info, mut notice) in &mut links {
        let Some(SetAppearance(mut look)) = rx.receive().last() else { continue };
        if last.get(&link).is_some_and(|t| now - t < REDRESS_SECS) {
            info!("appearance: {}'s re-dress dropped (rate)", info.name.as_deref().unwrap_or("?"));
            cheats::note(info.name.as_deref().unwrap_or("?"), cheats::Check::AppearanceRate, "");
            continue;
        }
        let Some(p) = info.player else { continue };
        let Ok((mut a, inv, pos, world, pid)) = players.get_mut(p) else { continue };
        let dev = matches!((plugin_host.as_deref(), pid), (Some(h), Some(id)) if h.has_permission(id.0, wardrobe::DEV_NODE));
        if let (Some(venues), Some(sw)) = (venues.as_deref(), wardrobe_sw.as_deref()) {
            if let Some(why) = wardrobe::gate_look(&a, &mut look, wardrobe::overland_feet(pos, world), venues, *sw, dev) {
                info!("appearance: {}'s change held back ({why})", info.name.as_deref().unwrap_or("?"));
                notice.send::<ReliableChannel>(ServerNotice { text: why.to_owned(), kicked: false });
            }
            if sw.ownership
                && let Some(inv) = inv
            {
                let cleared = wardrobe::strip_unowned(&mut look, inv);
                if !cleared.is_empty() {
                    info!("appearance: {}'s look kept to what they own ({})", info.name.as_deref().unwrap_or("?"), cleared.join(", "));
                }
            }
        }
        if let (Some(inv), Some(cat)) = (inv, gear.as_deref()) {
            for slot in shared::appearance::GearSlot::ALL {
                if let Some(id) = &inv.equipped[slot as usize] {
                    let aid = cat.appearance_id(id);
                    if aid != 0 && look.gear[slot as usize] != aid {
                        info!("appearance: {}'s {slot:?} kept on the equipped {id}", info.name.as_deref().unwrap_or("?"));
                        look.set_gear(slot, aid);
                    }
                }
            }
        }
        if *a != look {
            last.insert(link, now);
            info!("appearance: {} re-dressed", info.name.as_deref().unwrap_or("?"));
            *a = look;
        }
    }
}

/// Per-client stats every `--stats` seconds.
/// `OPENHL_COLLIDER_MASS_ALWAYS=1`: avian's own collider mass pass (see the physics setup in `main`).
fn collider_mass_avian(mut always: Local<Option<bool>>) -> bool {
    *always.get_or_insert_with(|| std::env::var("OPENHL_COLLIDER_MASS_ALWAYS").is_ok_and(|v| v == "1"))
}

/// avian's `update_collider_mass_properties`, minus static world colliders.
#[allow(clippy::type_complexity)]
fn update_non_world_collider_mass(
    mut q: Query<
        (Ref<Collider>, &ColliderDensity, &mut ColliderMassProperties, Has<dungeons::DungeonCollider>),
        (Or<(Changed<Collider>, Changed<ColliderDensity>)>, Without<Sensor>, Without<shared::worldcol::WorldCollider>),
    >,
) {
    for (c, density, mut props, dungeon) in &mut q {
        // rc153 (`OPENHL_DUNGEON_FAST_INSERT`): a dungeon collider just spawned already has them (the build thread's,
        // set by `dungeons::spawn_collider`).
        if dungeon && c.is_added() && dungeons::fast_insert_enabled() && dungeons::paced_enabled() {
            continue;
        }
        *props = ColliderMassProperties::from(c.mass_properties(density.0));
    }
}

fn log_stats(
    time: Res<Time>,
    mut next: Local<f32>,
    settings: Res<ServerSettings>,
    wc: Option<Res<WorldCollision>>,
    mut links: Query<(&mut ClientInfo, &LinkTraffic, Option<&PingManager>), With<ClientOf>>,
    players: Query<(&Position, &LinearVelocity, &ServerPlayer, Option<&shared::flight::Flight>)>,
    // What avian's per-tick transform sync walks (bodies with a GlobalTransform), and how many of
    // those are static world colliders (should be none: they carry no Transform).
    synced: Query<(Has<shared::worldcol::WorldCollider>, Option<&RigidBody>), (With<GlobalTransform>, With<Position>, With<Rotation>)>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + settings.stats_every;
    if let Some(wc) = &wc {
        let (ready, loading, colliders) = wc.summary();
        let (mut n, mut world, mut stat) = (0, 0, 0);
        for (w, rb) in &synced {
            n += 1;
            world += w as usize;
            stat += rb.is_some_and(|r| r.is_static()) as usize;
        }
        info!(
            "stats: {} clients | world collision: {ready} regions ready, {loading} loading, {colliders} colliders | transform-synced bodies {n} ({world} world colliders, {stat} static)",
            links.iter().count()
        );
    }
    for (mut info, traffic, ping) in &mut links {
        let Some(name) = info.name.clone() else { continue };
        let dt = (now - info.last_stats_at).max(0.001);
        let rate = |a: u64, b: u64| (a - b) as f32 / dt;
        let (bin, bout) = (rate(traffic.bytes_in, info.last_traffic.bytes_in), rate(traffic.bytes_out, info.last_traffic.bytes_out));
        let (pin, pout) = (rate(traffic.packets_in, info.last_traffic.packets_in), rate(traffic.packets_out, info.last_traffic.packets_out));
        info.last_traffic = *traffic;
        info.last_stats_at = now;
        let (pos, speed, cell, flying) = info.player.and_then(|p| players.get(p).ok()).map_or((Vec3::NAN, 0.0, None, None), |(p, v, sp, f)| {
            let f = f.filter(|f| f.flying());
            // Flying: full 3D speed and the broom gait (M3b).
            let speed = if f.is_some() { v.length() } else { Vec2::new(v.x, v.z).length() };
            (p.0, speed, sp.cell, f.map(|f| (f.mode, f.gait)))
        });
        let mode = flying.map_or(String::new(), |(m, g)| format!(" {m:?} ({g:?})"));
        let region = cell.and_then(|c| settings.world.as_ref().map(|w| w.regions[c].key.as_str())).unwrap_or("-");
        info!(
            "client {name}{}: rtt {:.0} ms (jitter {:.0}) | out {:.1} KB/s {pout:.0} pkt/s, in {:.1} KB/s {pin:.0} pkt/s | pos ({:.1}, {:.1}, {:.1}) {speed:.1} m/s{mode} in {region}",
            if info.bot { " [bot]" } else { "" },
            ping.map_or(f32::NAN, |p| p.rtt().as_secs_f32() * 1000.0),
            ping.map_or(f32::NAN, |p| p.jitter().as_secs_f32() * 1000.0),
            bout / 1024.0,
            bin / 1024.0,
            pos.x,
            pos.y - FLOAT_HEIGHT,
            pos.z,
        );
        if let Some(r) = info.report.take() {
            info!(
                "  report {name}: client rtt {:.0} ms, {} rollbacks ({} ticks resimulated), corrections n={} mean {:.3} m max {:.3} m snaps {} | remote: delay {:.0} ms, extrapolating {:.1} % of frames, extrap error mean {:.3} m max {:.3} m, max pop {:.3} m | client in {:.1} KB/s out {:.1} KB/s, {:.0} fps",
                r.rtt_ms,
                r.rollbacks,
                r.rollback_ticks,
                r.corrections,
                r.correction_mean_m,
                r.correction_max_m,
                r.snaps,
                r.remote_delay_ms,
                r.remote_extrapolating_pct,
                r.remote_extrap_err_mean_m,
                r.remote_extrap_err_max_m,
                r.remote_pop_max_m,
                r.bytes_in_per_s / 1024.0,
                r.bytes_out_per_s / 1024.0,
                r.fps,
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Admin console
// ---------------------------------------------------------------------------

fn console(
    time: Res<Time>,
    rx: Res<Console>,
    settings: Res<ServerSettings>,
    mut links: Query<(Entity, &mut ClientInfo, &mut MessageSender<ServerNotice>, Option<&PingManager>), With<ClientOf>>,
    mut players: Query<(Entity, &PlayerName, &ServerPlayer, &mut Position, &mut LinearVelocity, &mut Transform)>,
    mut commands: Commands,
    mut shutdown: ResMut<shutdown::Shutdown>,
    mut population: ResMut<population::PopulationCommands>,
    mut enemy_cmds: ResMut<enemies::EnemyCommands>,
    mut clock_cmds: ResMut<clock::ClockCommands>,
    mut persist_cmds: ResMut<persist::PersistCommands>,
    mut voice_cmds: ResMut<voice::VoiceCommands>,
    mut school_cmds: ResMut<school::SchoolCommands>,
    mut weather_cmds: ResMut<weather::WeatherCommands>,
    mut floor_cmds: ResMut<swim::FloorCommands>,
    (mut dungeon_cmds, mut season_cmds, mut plugin_console, mut prop_cmds, (worlds, mut leaves)): (
        ResMut<dungeon_world::DungeonCommands>,
        ResMut<seasons::SeasonCommands>,
        Option<ResMut<plugins::PluginConsole>>,
        ResMut<props_cfg::PropCommands>,
        (Query<&PlayerWorld>, ResMut<dungeons::ConsoleLeaves>),
    ),
) {
    let lines: Vec<String> = rx.0.lock().map(|r| r.try_iter().collect()).unwrap_or_default();
    for line in lines {
        // Piped consoles (e.g. .NET redirected stdin) may lead with a UTF-8 BOM.
        let mut words = line.trim_start_matches('\u{feff}').split_whitespace();
        let Some(cmd) = words.next() else { continue };
        let rest: Vec<&str> = words.collect();
        let find = |name: &str| players.iter().find(|p| p.1.0.eq_ignore_ascii_case(name)).map(|p| p.0);
        let world_of = |e: Entity| worlds.get(e).cloned().unwrap_or_default();
        match cmd {
            "/list" => {
                let n = players.iter().count();
                println!("{n} player(s):");
                for (e, name, sp, pos, vel, _) in &players {
                    let rtt = links.get(sp.link).ok().and_then(|l| l.3).map_or(f32::NAN, |p| p.rtt().as_secs_f32() * 1000.0);
                    let region = sp.cell.and_then(|c| settings.world.as_ref().map(|w| w.regions[c].key.as_str())).unwrap_or("-");
                    println!(
                        "  {:<16} peer {:?} feet ({:.1}, {:.1}, {:.1}) {:.1} m/s {region} rtt {rtt:.0} ms{}",
                        name.0,
                        sp.peer,
                        pos.x,
                        pos.y - FLOAT_HEIGHT,
                        pos.z,
                        Vec2::new(vel.x, vel.z).length(),
                        if sp.placed { "" } else { " (loading)" }
                    );
                    if let PlayerWorld::Dungeon(k) = world_of(e) {
                        println!("    in {k}");
                    }
                }
            }
            "/tp" => {
                let Some(who) = rest.first().and_then(|n| find(n)) else {
                    println!("usage: /tp <name> <x> <y> <z> | /tp <name> <other> | /tp <name> start");
                    continue;
                };
                let target = match rest.len() {
                    4 => rest[1..].iter().map(|s| s.parse::<f32>()).collect::<Result<Vec<_>, _>>().ok().map(|v| Vec3::new(v[0], v[1], v[2])),
                    2 if rest[1] == "start" => Some(settings.spawn.0),
                    2 => find(rest[1]).and_then(|o| players.get(o).ok()).map(|p| p.3.0 - Vec3::Y * FLOAT_HEIGHT + Vec3::X * 1.0),
                    _ => None,
                };
                let Some(feet) = target else {
                    println!("/tp: bad target");
                    continue;
                };
                // rc149: coordinates and `start` are the Overland's; another player's spot is in their world.
                let to_world = if rest.len() == 2 && rest[1] != "start" { find(rest[1]).map(world_of).unwrap_or_default() } else { PlayerWorld::Overland };
                match dungeons::tp_route(&world_of(who), &to_world) {
                    dungeons::TpRoute::Here => {}
                    dungeons::TpRoute::Leave => {
                        leaves.0.push((who, feet));
                        continue;
                    }
                    dungeons::TpRoute::Refuse(k) => {
                        println!("/tp: {} is in {k}: /dungeon send {} {k} <x y z>", rest[1], rest[0]);
                        continue;
                    }
                }
                if let Ok((e, name, _, mut pos, mut vel, mut tf)) = players.get_mut(who) {
                    // Where it started, in case the target has no ground at all.
                    let from = pos.0 - Vec3::Y * (FLOAT_HEIGHT + 0.05);
                    pos.0 = feet + Vec3::Y * (FLOAT_HEIGHT + 0.05);
                    tf.translation = pos.0;
                    vel.0 = Vec3::ZERO;
                    // Held there until the destination's colliders are in (else a far
                    // teleport falls through the unloaded floor) and the client has it loaded
                    // behind its loading screen (docs/design/transitions.md).
                    transit::begin(&mut commands, e, feet, shared::net::TransitKind::Teleport, time.elapsed_secs());
                    commands.entity(e).insert(transit::TransitFrom(from));
                    // Where it really lands (the spot asked, or the nearest free one) is printed and told to the
                    // player on release (`transit::release_held`), as is a failure and why.
                    println!("teleported {} to ({:.1}, {:.1}, {:.1})", name.0, feet.x, feet.y, feet.z);
                }
            }
            "/status" => status::push_command(line.clone()),
            // Server hardening: the validation ledger (cheats.rs).
            "/cheats" => {
                if rest.first() == Some(&"reset") {
                    cheats::reset();
                    println!("cheats: counters reset");
                } else {
                    println!("{}", cheats::summary());
                }
            }
            "/kick" => {
                let Some((name, link)) = rest.first().and_then(|n| players.iter().find(|p| p.1.0.eq_ignore_ascii_case(n))).map(|p| (p.1.0.clone(), p.2.link)) else {
                    println!("usage: /kick <name> [reason]");
                    continue;
                };
                let reason = if rest.len() > 1 { rest[1..].join(" ") } else { "kicked by admin".into() };
                if let Ok((_, mut info, mut tx, _)) = links.get_mut(link) {
                    tx.send::<ReliableChannel>(ServerNotice { text: reason.clone(), kicked: true });
                    // Give the notice a moment to leave before the link drops.
                    info.kick_at = Some(time.elapsed_secs() + 0.5);
                } else if let Some(body) = find(&name) {
                    // Server hardening: a parked body (no link) goes at once.
                    commands.entity(body).try_despawn();
                }
                println!("kicking {name}: {reason}");
            }
            "/say" => {
                let text = rest.join(" ");
                for (_, _, mut tx, _) in &mut links {
                    tx.send::<ReliableChannel>(ServerNotice { text: format!("[server] {text}"), kicked: false });
                }
                println!("said: {text}");
            }
            // Every client is told first (shutdown.rs), then unlinked, then the server exits.
            // `/restart` only changes what players read ("restarting"): relaunching is up to the host.
            // With players online it counts down first (`server.restart_countdown_s`, `/cancel`).
            "/quit" | "/restart" => {
                let (secs, notice) = shutdown::console_schedule(cmd == "/restart", &rest, !links.is_empty());
                if shutdown.counting() {
                    println!("a countdown is already running (/cancel calls it off)");
                } else if secs > 0.0 {
                    println!("{} in {}: /cancel calls it off", if cmd == "/restart" { "restarting" } else { "shutting down" }, shutdown::span(secs as u32));
                }
                shutdown.schedule(notice, AppExit::Success, secs);
            }
            "/cancel" => println!("{}", if shutdown.cancel() { "countdown called off" } else { "no countdown is running" }),
            // The game clock (clock.rs: NPC schedules + everyone's day/night).
            "/time" | "/timescale" => clock_cmds.0.push(line.trim_start_matches('\u{feff}').to_owned()),
            // M02: the season calendar (seasons.rs).
            "/season" => season_cmds.0.push(rest.join(" ")),
            // M4a (population.rs).
            "/floor" => floor_cmds.0.push(line.trim_start_matches('\u{feff}').to_owned()),
            // rc185-load (floo.rs): /floo discover <name> <point|all>.
            "/floo" => floo::push_command(line.trim_start_matches('\u{feff}').to_owned()),
            "/npcs" | "/tpnpc" | "/stage" => population.0.push(line.trim_start_matches('\u{feff}').to_owned()),
            // M4b (enemies.rs).
            "/enemies" | "/spawn" | "/killenemies" | "/hurt" | "/enemygod" => enemy_cmds.0.push(line.trim_start_matches('\u{feff}').to_owned()),
            // M8 (persist.rs).
            "/save" | "/backup" | "/give" | "/gold" => persist_cmds.0.push(line.trim_start_matches('\u{feff}').to_owned()),
            // M9 voice chat (voice.rs).
            "/vmute" | "/vunmute" | "/voice" => voice_cmds.0.push(line.trim_start_matches('\u{feff}').to_owned()),
            // School life (school/).
            "/school" | "/setyear" | "/setcl" | "/grantspell" | "/revokespell" | "/kp" | "/startlesson" | "/hp" | "/standings" | "/clubs" | "/curfew" | "/patrol" | "/ko" | "/startexam" | "/givexp" | "/portrait" => {
                school_cmds.0.push(line.trim_start_matches('\u{feff}').to_owned())
            }
            // Weather (docs/FEATURE-GAPS.md "Weather (rain/storm)").
            "/weather" => weather_cmds.0.push(line.trim_start_matches('\u{feff}').to_owned()),
            // Open-world dungeons (dungeon_world.rs).
            "/dungeon" => dungeon_cmds.0.push(line.trim_start_matches('\u{feff}').to_owned()),
            // World-event vignettes (worldevents.rs).
            "/event" => worldevents::push_command(line.trim_start_matches('\u{feff}').to_owned()),
            // Quests, achievements, collections, happenings (quests/).
            "/quest" => quests::push_command(line.trim_start_matches('\u{feff}').to_owned()),
            // Economy Stage A (economy/): /economy report [24h|7d], /economy player <name>.
            "/economy" => economy::push_command(line.trim_start_matches('\u{feff}').to_owned()),
            // Economy Stage C (vivarium.rs): /vivarium give <player> <species> | fence | raid.
            "/vivarium" => vivarium::push_command(line.trim_start_matches('\u{feff}').to_owned()),
            // rc98 (crafts.rs): /crafts <name> [<craft> <points> [master]] | /crafts stations.
            "/crafts" => crafts::push_command(line.trim_start_matches('\u{feff}').to_owned()),
            // Contraband pass (contraband.rs): /smuggler [heat <n>].
            "/smuggler" => contraband::push_command(line.trim_start_matches('\u{feff}').to_owned()),
            // Economy Stage G (worldloop/): /worldevent [list] | start <id> [days] | stop <id> | marketday on|off|auto.
            "/worldevent" => worldloop::push_command(line.trim_start_matches('\u{feff}').to_owned()),
            // Lore-loop §3-4 (operators, tests): `/fund <name> <n>` gives as that player through the Relief
            // Fund's own handler; `/shoptalk <name> <vendor>` is that player opening the shop.
            "/fund" => economy::fund::push_console(line.trim_start_matches('\u{feff}').to_owned()),
            "/shoptalk" => economy::shoptalk::push_console(line.trim_start_matches('\u{feff}').to_owned()),
            // Lore-loop §7: `/prefect` (rosters, shifts, patrol spots), `/prefect <name> appoint`, `/prefect <name> <words>`.
            "/prefect" => school::prefects::push_console(line.trim_start_matches('\u{feff}').to_owned()),
            // Lore-loop §8: `/tale` (term, act, Threat, weights), `/tale advance [days]` (tests), `/tale reset`.
            "/tale" => tale::push_console(line.trim_start_matches('\u{feff}').to_owned()),
            // rc102: `/worldboss` (the slots), `/worldboss spawn <region|all>` (the next foe now).
            "/worldboss" => worldboss::push_console(line.trim_start_matches('\u{feff}').to_owned()),
            // rc76 (A3): `/mute <name> [min]`, `/unmute`, `/ban <name|account|username> [reason]`, `/unban`, `/bans`.
            "/mute" | "/unmute" | "/ban" | "/unban" | "/bans" => moderation::push_console(line.trim_start_matches('\u{feff}').to_owned()),
            // rc78: `/reports [n]` (players' reports, `rp`); `/sink <name> </titles ...|/vault ...|/banner ...>` (tests).
            // 1.0 privacy: `/account delete <username> [confirm]` (account_delete.rs).
            "/account" => account_delete::push_console(line.trim_start_matches('\u{feff}').to_owned()),
            "/reports" => rp::push_console(line.trim_start_matches('\u{feff}').to_owned()),
            "/sink" => sinks::push_console(line.trim_start_matches('\u{feff}').to_owned()),
            "/stuck" => match rest.first().and_then(|n| find(n)).and_then(|e| players.get(e).ok()) {
                // rc89: as if the player had typed `/stuck` (same cooldown and refusals).
                Some(p) if transit::intercept_stuck(p.2.link, "/stuck") => println!("/stuck: {} asked", p.1.0),
                _ => println!("usage: /stuck <name>"),
            },
            // rc77 test hook: `/chatas <name> <line>` enters a chat line as that player's client would.
            "/chatas" => {
                if let Err(e) = plugins::push_chat_as(&rest.join(" ")) {
                    println!("{e}");
                }
            }
            // Properties (docs/design/plugins.md §12): /prop get|set|reset|list.
            "/prop" => prop_cmds.0.push(line.trim_start_matches('\u{feff}').to_owned()),
            // Plugins: /plugins, /plugin ..., and any other command a plugin registered.
            _ if plugin_console.is_some() => {
                if let Some(c) = plugin_console.as_mut() {
                    c.0.push(line.trim_start_matches('\u{feff}').to_owned());
                }
            }
            _ => println!("commands: /list | /tp <name> <x> <y> <z> | /tp <name> <other|start> | /kick <name> [reason] | /say <text> | /quit [seconds|now] [message] | /cancel | /restart [seconds|now] [message] | /event ... | /prop ..."),
        }
    }
}

fn kick_expiry(mut commands: Commands, time: Res<Time>, mut links: Query<(Entity, &mut ClientInfo), With<ClientOf>>) {
    for (link, mut info) in &mut links {
        if info.kick_at.is_some_and(|t| time.elapsed_secs() >= t) {
            info.kick_at = None;
            info.kicked = true;
            info!("unlinking {} (kicked)", info.name.as_deref().unwrap_or("?"));
            commands.trigger(Unlink { entity: link, reason: UnlinkReason::UserRequested(Some("kicked".into())) });
        }
    }
}

/// Keeps `/v1/health`'s player count (the front-end server list) current.
fn count_players(players: Query<(Option<&persist::Persisted>, Option<&PlayerName>), With<ServerPlayer>>, status: Res<auth::ServerStatus>) {
    status.players.store(players.iter().count(), std::sync::atomic::Ordering::Relaxed);
    // The launcher's friends presence (`GET /v1/players`).
    let mut names: Vec<String> = players.iter().filter_map(|(_, n)| n.map(|n| n.0.clone())).collect();
    names.sort_unstable();
    if let Ok(mut on) = status.online_names.lock()
        && *on != names
    {
        *on = names;
    }
    // M11: who's in the game (a rename of an online character is refused).
    let ids: std::collections::HashSet<i64> = players.iter().filter_map(|(p, _)| p).map(|p| p.character_id).collect();
    let mut online = status.online.lock().unwrap_or_else(|e| e.into_inner());
    if *online != ids {
        *online = ids;
    }
}

#[cfg(test)]
mod body_tests {
    use super::*;
    use bevy::ecs::system::SystemState;

    /// `--lan` turns the ticket address check off for loopback and private peers; `--auth local` is refused.
    #[test]
    fn auth_flags() {
        let args = |v: &[&str]| parse_args_from(v.iter().map(|s| s.to_string()));
        let a = args(&["--public", "--lan"]).unwrap();
        assert_eq!((a.auth, a.props.iter().find(|p| p.0 == "auth.ticket_ip_check").map(|p| &p.1)), (Some(auth::AuthMode::OpenHl), Some(&shared::props::PropValue::Bool(false))));
        assert_eq!(args(&["--auth", "dev"]).unwrap().auth, Some(auth::AuthMode::Dev));
        for old in ["local", "accounts"] {
            assert_eq!(args(&["--auth", old]).err().unwrap(), format!("--auth {old}: servers use OpenHL sign-in: use --auth openhl, or dev on this PC only"));
        }
        assert!(args(&["--auth", "OpenHL"]).is_err());
        assert_eq!((default_auth(IpAddr::V4(Ipv4Addr::LOCALHOST)), default_auth(IpAddr::V4(Ipv4Addr::UNSPECIFIED))), (auth::AuthMode::Dev, auth::AuthMode::OpenHl));
    }

    /// rc153: the exporter's pool is a quarter of the cores, 2 at least, 8 at most (this PC: 28 -> 7).
    #[test]
    fn export_pool_is_a_quarter_of_the_cores() {
        assert_eq!(export_threads(28), 7);
        assert_eq!(export_threads(4), 2);
        assert_eq!(export_threads(1), 2);
        assert_eq!(export_threads(64), 8);
    }

    /// rc154: the compute pool gets the frame-thread hook exactly when `OPENHL_SERVER_QOS` is on, and on Windows both
    /// calls take (a spawned thread's priority, the process's QoS: this test process's own).
    #[test]
    fn server_qos_raises_frame_threads() {
        assert_eq!(task_pools().task_pool_options.compute.on_thread_spawn.is_some(), server_qos_enabled());
        assert!(task_pools().task_pool_options.io.on_thread_spawn.is_none() && task_pools().task_pool_options.async_compute.on_thread_spawn.is_none());
        let (raised, level) = std::thread::spawn(|| (qos::frame_thread(), qos::priority())).join().unwrap();
        assert_eq!((raised, level), if cfg!(windows) { (true, 1) } else { (false, 0) });
        assert_eq!(std::thread::spawn(qos::priority).join().unwrap(), 0, "other threads keep normal priority");
        assert_eq!(qos::high_qos(), cfg!(windows));
    }

    /// Gameplay v6: two players' bodies pass through each other; a player and anything else
    /// (a creature, a world collider) still collide. The observer tags new players.
    #[test]
    fn players_pass_through_each_other() {
        let mut w = World::new();
        w.add_observer(on_player_body);
        let sp = || ServerPlayer { link: Entity::PLACEHOLDER, peer: PeerId::Netcode(1), placed: true, spawned_at: 0.0, cell: None };
        let (a, b) = (w.spawn(sp()).id(), w.spawn(sp()).id());
        let other = w.spawn_empty().id();
        w.flush();
        assert!(w.get::<ActiveCollisionHooks>(a).is_some_and(|h| h.contains(ActiveCollisionHooks::FILTER_PAIRS)));
        let mut state: SystemState<(PlayerPassThrough, Commands)> = SystemState::new(&mut w);
        let (hooks, mut commands) = state.get_mut(&mut w).expect("params valid");
        assert!(!hooks.filter_pairs(a, b, &mut commands));
        assert!(hooks.filter_pairs(a, other, &mut commands));
        assert!(hooks.filter_pairs(other, b, &mut commands));
    }

    /// Gameplay v7 (owner, 2026-10-07): players pass through NPC bodies (students, staff,
    /// vendors) but creatures and enemies still block; NPCs are no tnua platform. NPC vs NPC and
    /// NPC vs creature pairs are untouched.
    #[test]
    fn players_pass_through_npcs_not_creatures() {
        use shared::{ambient::{NpcKind, NpcTask}, enemy::Creature, net::Npc};
        let mut w = World::new();
        w.add_observer(on_player_body);
        w.add_observer(on_npc_body);
        let sp = ServerPlayer { link: Entity::PLACEHOLDER, peer: PeerId::Netcode(1), placed: true, spawned_at: 0.0, cell: None };
        let npc = || Npc { character: "Student".into(), activity: String::new(), kind: NpcKind::default(), task: NpcTask::Idle, look: None };
        let troll = || Creature { kind: "troll".into(), def: "Troll".into(), variant: 0, hostile: true, level: 1, max_hp: 100.0 };
        let p = w.spawn(sp).id();
        let (n, n2) = (w.spawn(npc()).id(), w.spawn(npc()).id());
        let c = w.spawn(troll()).id();
        w.flush();
        assert!(w.get::<shared::movement::TnuaNotPlatform>(n).is_some());
        assert!(w.get::<shared::movement::TnuaNotPlatform>(p).is_some());
        assert!(w.get::<shared::movement::TnuaNotPlatform>(c).is_none());
        let mut state: SystemState<(PlayerPassThrough, Commands)> = SystemState::new(&mut w);
        let (hooks, mut commands) = state.get_mut(&mut w).expect("params valid");
        assert!(!hooks.filter_pairs(p, n, &mut commands));
        assert!(!hooks.filter_pairs(n, p, &mut commands));
        assert!(hooks.filter_pairs(p, c, &mut commands));
        assert!(hooks.filter_pairs(c, p, &mut commands));
        assert!(hooks.filter_pairs(n, n2, &mut commands));
        assert!(hooks.filter_pairs(n, c, &mut commands));
    }

    /// Gameplay v8: an idle player, or one moving away from / past a touching creature, is
    /// immovable to it (dominance 1); walking into it, equal dominance (the creature blocks).
    #[test]
    fn creatures_cannot_shove_players() {
        let (ov, dg) = (PlayerWorld::Overland, PlayerWorld::Dungeon("d".into()));
        let troll = [(Vec3::new(1.0, 0.0, 0.0), &ov, 0.6)];
        let p = Vec3::ZERO;
        assert_eq!(player_dominance_for(p, Vec3::ZERO, &ov, troll.into_iter()), 1, "idle");
        assert_eq!(player_dominance_for(p, Vec3::X, &ov, troll.into_iter()), 0, "walking into it");
        assert_eq!(player_dominance_for(p, Vec3::NEG_X, &ov, troll.into_iter()), 1, "walking away");
        assert_eq!(player_dominance_for(p, Vec3::Z, &ov, troll.into_iter()), 1, "sideways");
        assert_eq!(player_dominance_for(p, Vec3::X, &dg, troll.into_iter()), 1, "other world");
        let far = [(Vec3::new(3.0, 0.0, 0.0), &ov, 0.6)];
        assert_eq!(player_dominance_for(p, Vec3::X, &ov, far.into_iter()), 1, "not touching");
    }

    /// `player_dominance` initialises and runs in a World (and tags an idle player).
    #[test]
    fn player_dominance_initialises_in_world() {
        let mut w = World::new();
        let sp = ServerPlayer { link: Entity::PLACEHOLDER, peer: PeerId::Netcode(1), placed: true, spawned_at: 0.0, cell: None };
        let p = w.spawn((sp, Position(Vec3::ZERO), PlayerInput::default(), PlayerWorld::Overland)).id();
        let mut sched = Schedule::default();
        sched.add_systems(player_dominance);
        sched.run(&mut w);
        assert_eq!(w.get::<Dominance>(p).map(|d| d.0), Some(1));
    }

    /// M11: `count_players` (now also the online character set) initialises and runs.
    #[test]
    fn count_players_initialises_in_world() {
        let mut w = World::new();
        w.insert_resource(auth::ServerStatus::new());
        w.spawn(ServerPlayer { link: Entity::PLACEHOLDER, peer: PeerId::Netcode(1), placed: true, spawned_at: 0.0, cell: None });
        let mut sched = Schedule::default();
        sched.add_systems(count_players);
        sched.run(&mut w);
        let st = w.resource::<auth::ServerStatus>();
        assert_eq!(st.players.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert!(st.online.lock().unwrap().is_empty(), "a body without a persisted character");
    }

    /// RC64 cold start: `mark_ready` initialises in a World and turns `/v1/health` ready only once the
    /// netcode server has `Started`.
    #[test]
    fn mark_ready_waits_for_the_started_server() {
        let mut w = World::new();
        let st = auth::ServerStatus::new();
        st.ready.store(false, std::sync::atomic::Ordering::Relaxed);
        w.insert_resource(st.clone());
        // `Started`'s hook records the server in lightyear's metadata.
        w.init_resource::<lightyear::prelude::NetworkingMetadata>();
        let mut sched = Schedule::default();
        sched.add_systems(mark_ready);
        sched.run(&mut w);
        assert!(!st.is_ready(), "no server yet");
        let e = w.spawn(NetcodeServer::new(NetcodeConfig { protocol_id: PROTOCOL_ID, private_key: [0u8; 32], ..default() })).id();
        sched.run(&mut w);
        assert!(!st.is_ready(), "spawned but not started");
        w.entity_mut(e).insert(lightyear::prelude::server::Started);
        sched.run(&mut w);
        assert!(st.is_ready());
    }

    /// Both hooks' observers and the collision hook's params initialise in a World.
    #[test]
    fn pass_through_initialises_in_world() {
        let mut w = World::new();
        w.add_observer(on_player_body);
        w.add_observer(on_npc_body);
        let mut state: SystemState<PlayerPassThrough> = SystemState::new(&mut w);
        let _ = state.get(&w);
    }
    /// RC31: a direct runtime world's world.json start is the all-zero placeholder; the origin
    /// tier's report has the ground-dropped one (the highest when seasonal variants also hold the
    /// origin); a real world.json start always wins; nothing exported yet keeps the placeholder.
    #[test]
    fn world_start_replaces_the_origin_placeholder() {
        use shared::worldcol::{Region, WorldIndex};
        let root = std::env::temp_dir().join("openhl-world-start-test");
        let tier = |name: &str, report: Option<&str>| {
            let d = root.join(name);
            std::fs::create_dir_all(&d).expect("tier dir");
            if let Some(r) = report {
                std::fs::write(d.join("tier_report.json"), r).expect("report");
            }
            d
        };
        let region = |key: &str, kind: &str, b: (Vec3, Vec3), detail: PathBuf| Region { key: key.into(), kind: kind.into(), always_loaded: false, bounds: Some(b), detail: Some(detail) };
        let around = (Vec3::splat(-50.0), Vec3::splat(50.0));
        let regions = vec![
            region("shell", "shell", around, tier("shell", Some(r#"{"player_start": [0.0, 99.0, 0.0, 0.0]}"#))),
            region("courtyard", "castle_wing", around, tier("courtyard", Some(r#"{"player_start": [0.0, -0.002, 0.0, 0.0]}"#))),
            region("courtyard@winter", "seasonal", around, tier("winter", Some(r#"{"player_start": [0.0, 0.08, 0.0, 0.0]}"#))),
            region("airlocks", "interior", around, tier("airlocks", Some(r#"{"instances": 3}"#))),
            region("far", "castle_wing", (Vec3::splat(100.0), Vec3::splat(200.0)), tier("far", Some(r#"{"player_start": [0.0, 7.0, 0.0, 0.0]}"#))),
        ];
        let mut w = WorldIndex { dir: root.clone(), regions, player_start: Some((Vec3::ZERO, 0.0)), origin_ue_cm: [0.0; 3] };
        let s = world_start(&w);
        assert!((s.0 - Vec3::new(0.0, 0.08, 0.0)).length() < 1e-5, "{s:?}");
        w.player_start = Some((Vec3::new(1.0, 2.0, 3.0), 0.5));
        assert_eq!(world_start(&w), (Vec3::new(1.0, 2.0, 3.0), 0.5));
        w.player_start = None;
        w.regions.retain(|r| r.kind == "interior");
        assert_eq!(world_start(&w).0, Vec3::ZERO, "no tier report yet: the placeholder (resolved at placement)");
    }
}
