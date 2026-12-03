// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 OpenHL contributors
//! Server plugins (docs/design/plugins.md): WebAssembly components loaded from `plugins/`, run by
//! `plugin_host`, wired into the Bevy schedule here.
//!
//! Per frame (Update): [`snapshot`] (what plugins read) → [`collect`] (events from the world,
//! chat, UI and timers) → [`dispatch`] (exclusive: every event through its subscribers in
//! priority order, batched per plugin) → [`apply`] (queued effects: UI, chat, teleports via
//! transit, inventory, NPC assignments, storage). Plugins never touch the `World` directly.
//!
//! Text chat transport (`ChatSend` / `ChatLine`, §9.3) lives here too: it works without any
//! plugin, and `player.chat` lets plugins cancel or rewrite lines.

pub mod ctx;
pub mod hub;

use std::{
    collections::{BTreeSet, HashMap},
    path::PathBuf,
    sync::{Arc, Mutex},
};

use avian3d::prelude::*;
use bevy::prelude::*;
use lightyear::prelude::{server::ClientOf, *};
use plugin_host::{Grant, HostConfig, Loaded, PluginState, Runtime, manifest, wit_events as ev, wit_host as wh, wit_types as wt};
use shared::{
    combat::{PlayerId, Vitals},
    movement::FLOAT_HEIGHT,
    net::{PlayerName, PlayerWorld, ReliableChannel, ServerNotice},
    plugin_ui::{ChatChannel, ChatComplete, ChatCompletions, ChatLine, ChatSend, PluginUi, UiAction, UiEvent, limits},
    props::PropValue,
};

use self::{
    ctx::{Ctx, Peers},
    hub::{Effect, Hub, PlayerSnap, Snapshot, TimerDue, kind_of, owner_only, prio_rank, v3},
};
use crate::{ClientInfo, ServerPlayer, ServerSettings};

/// Host limits and chat rules (`plugins.*`, `chat.*`; docs/properties).
pub mod tuning {
    pub use self::host::*;

    pub mod host {
        shared::tunables! {
            prefix = "plugins";
            /// Hard wall-clock deadline of one plugin call (the epoch watchdog). A call past it traps.
            #[prop(unit = "ms", min = 1.0, max = 1000.0, reload = Restart)]
            pub static CALL_DEADLINE_MS: u64 = 5;
            /// Ceiling for any plugin's requested linear memory.
            #[prop(unit = "MiB", min = 8.0, max = 4096.0, reload = Restart)]
            pub static MAX_MEMORY_MB: u32 = 256;
            /// Traps within a minute that disable a plugin.
            #[prop(min = 1.0, max = 100.0, reload = Restart)]
            pub static MAX_STRIKES: u32 = 3;
            /// Warn when all plugins together spend more than this per 60 Hz tick (averaged over 1 s).
            #[prop(unit = "us", min = 100.0, max = 16000.0)]
            pub static TOTAL_BUDGET_US: u32 = 4000;
            /// Reload a plugin automatically when its `plugin.wasm` changes (dev servers).
            #[prop()]
            pub static WATCH: bool = false;
        }
    }

    pub mod chat {
        shared::tunables! {
            prefix = "chat";
            /// `say` lines reach players within this distance (same world).
            #[prop(unit = "m", min = 1.0, max = 10000.0)]
            pub static SAY_RADIUS_M: f32 = 30.0;
            /// Chat lines + commands a player may send per second (token bucket rate)...
            #[prop(unit = "1/s", min = 0.1, max = 100.0)]
            pub static RATE: f32 = 2.0;
            /// ...and in one burst.
            #[prop(min = 1.0, max = 100.0)]
            pub static BURST: f32 = 6.0;
        }
        // `chat.global` is replicated (the chat box shows whether the channel is open), so it is
        // declared in `shared` where the client registers it too.
        pub use shared::plugin_ui::chat_tuning::GLOBAL;
    }

    pub fn register_all() {
        host::register();
        chat::register();
    }
}

/// Commands the core owns (a plugin can't take the plain name).
pub const CORE_COMMANDS: &[&str] = &[
    "list", "tp", "kick", "say", "quit", "time", "timescale", "season", "floor", "npcs", "tpnpc", "enemies", "spawn", "killenemies", "hurt", "enemygod", "save", "backup", "give", "gold",
    "resetpassword", "vmute", "vunmute", "voice", "school", "setyear", "setcl", "grantspell", "revokespell", "kp", "startlesson", "hp", "standings", "curfew", "patrol", "ko", "startexam",
    "givexp", "portrait", "weather", "dungeon", "event", "plugins", "plugin", "prop", "help", "w", "whisper", "msg", "r", "h", "g", "p", "party",
    // rc78: the roleplay layer (`crate::rp`).
    "me", "ooc", "looc", "roll",
];

/// Chat commands the core routes itself (in `collect`, as `player.chat` events on their channel):
/// (name, help line). Listed by Tab completion and `/help` alongside plugin commands.
pub const CHAT_COMMANDS: &[(&str, &str)] = &[
    ("w", "/w <name> <message> — whisper to a player (also /whisper, /msg)"),
    ("whisper", "/whisper <name> <message> — whisper to a player"),
    ("msg", "/msg <name> <message> — whisper to a player"),
    ("r", "/r <message> — reply to the last player who whispered you"),
    ("h", "/h <message> — talk to your house"),
    ("g", "/g <message> — talk to everyone on the server"),
    ("p", "/p <message> — talk to your study group"),
    // rc78 (`crate::rp`; `OPENHL_RP=0`: not listed).
    ("me", "/me <action> — act it out to everyone near you"),
    ("ooc", "/ooc <message> — out of character, to everyone on the server"),
    ("looc", "/looc <message> — out of character, to those near you"),
    ("roll", "/roll [NdM] — roll dice for those near you (default 1d20)"),
];

/// rc78: the roleplay chat commands (`crate::rp`), left out of `/help` and completion with `OPENHL_RP=0`.
const RP_CHAT: [&str; 4] = ["me", "ooc", "looc", "roll"];

/// [`CHAT_COMMANDS`] as this server routes them.
pub fn chat_commands() -> impl Iterator<Item = &'static (&'static str, &'static str)> {
    let rp = crate::rp::enabled();
    CHAT_COMMANDS.iter().filter(move |(n, _)| rp || !RP_CHAT.contains(n))
}

/// Guidance pass (fun-review backlog 3, "looks broken" 7): the economy and the game loop's chat
/// commands, one line each, for `/help` and tab completion. Most are handled by the client (it turns
/// them into requests) or by core systems, never by a plugin, so they aren't [`CORE_COMMANDS`].
/// `OPENHL_HELP_GAME_COMMANDS=0`: `/help` lists the chat commands only, as before.
pub const GAME_COMMANDS: &[(&str, &str)] = &[
    ("trade", "/trade <name> | yes | no | offer [item:qty ...] [g:N] | accept | confirm | cancel — trade with a player beside you (or T)"),
    ("owl", "/owl [open] | send <name> [item:qty ...] [g:N] [cod:N] <text> | write [name] | order <item> [qty] | collect [id|all] | return [id] — Owl Post at the Owlery or the Post Office (order: Hogsmeade's shops by owl)"),
    ("ex", "/ex [open] | book <item> | buy|sell <item> <qty> <price> | cancel <id> — the Gringotts Exchange (Gringotts' agent behind Honeydukes' counter, X; by owl at the Owlery)"),
    ("deliver", "/deliver [commission] — fill a shopkeeper's commission from your bag (C at the shop's counter), or a castle request in its room"),
    ("room", "/room plot | vivarium | rent [1|2] | conjure|run|take <generator> | feed | brush | release <beast> | breed <species> | licence | pens <biome> | visit <name> | home | invite <name|group> | uninvite <name> | guests group|invited — your Room of Requirement"),
    ("decor", "/decor | conjure <kind> [style N] [colour C] [spot N|near|here] | move <id> [spot N|near|here] | style <id> <N> [colour] | vanish <id> — decorate your Room of Requirement (Conjuration in the Room)"),
    ("fence", "/fence <item> [qty] — sell beast by-products to a poacher at a camp (risky)"),
    ("loom", "/loom [open] | up <gear> off|def | trait <gear> <recipe> | unpick <piece> <gear> off|def | assist <name> — the Enchanted Loom in the Room of Requirement"),
    ("craft", "/craft [master|drop <craft>] — your craft skills and masteries"),
    ("project", "/project [donate <item> [qty]] — your house's project (E at your house chest)"),
    ("group", "/group [invite <name> | accept | decline | leave | kick <name> | lead <name>] — your study group (/p to talk to it)"),
    ("mentor", "/mentor [<name> | accept | decline | end [name]] — mentor a Year 1-2 (Year 5+), or take a mentor"),
    ("duel", "/duel <name> [1|3] [<n>g] | accept | decline | forfeit | ladder | club [leave] — a formal duel (rated and wagers at the Crossed Wands club; the Tuesday bracket)"),
    ("fund", "/fund [<n>g] — give to the Relief Fund at the Owlery or the Post Office to end today's market event early"),
    ("prefect", "/prefect [stand | duty | report <name>] — stand for prefect (Year 5-7); on duty after curfew, report a student out of bed you can see"),
    ("stall", "/stall licence | open | sell <item> <qty> <price> | unlist <item> | close | list | buy <name> <item> <qty> | visit <name> — Market Day stalls in the Plaza (Year 3+)"),
    // rc78: the roleplay layer (`crate::rp`) and the repeatable sinks (`crate::sinks`).
    ("bio", "/bio [text | clear] — your character's bio, shown by /inspect"),
    ("inspect", "/inspect <name> — a player's house, Year, title and bio"),
    ("ignore", "/ignore [name] — hide a player's chat from you (/unignore <name> undoes it)"),
    ("report", "/report <name> <what happened> — tell the admin about a player"),
    ("titles", "/titles [buy <number>] — titles for your nameplate, lettered at Tomes and Scrolls"),
    ("vault", "/vault [expand] — your Gringotts vault's room, and more of it"),
    ("banner", "/banner [<n>g] — give to your house's common-room banner at the Owlery or the Post Office"),
    ("round", "/round [confirm] — buy everyone near you at the Three Broomsticks' bar a round: Well Fed until the next meal"),
];

/// rc124: `/room`'s line while the Room is closed and keepers care for their beasts outside it.
static ROOM_BEASTS: (&str, &str) = ("room", "/room vivarium | feed | brush | release <beast> — your beasts");
static ROOM_REFINER: (&str, &str) = ("room", "/room conjure|run|take refiner — your Material Refiner");
static ROOM_COMPOSTER: (&str, &str) = ("room", "/room conjure|run|take composter — your Dung Composter");
/// Loom-sink pass: `/loom`'s line while the Room is closed and the Loom works at Gladrags (`loom.outside_room`).
static LOOM_GLADRAGS: (&str, &str) = ("loom", "/loom [open] | up <gear> off|def | trait <gear> <recipe> | unpick <piece> <gear> off|def | assist <name> — the Enchanted Loom at Gladrags Wizardwear in Hogsmeade");

/// `/help`'s list of [`GAME_COMMANDS`] (empty with `OPENHL_HELP_GAME_COMMANDS=0`). rc76 (launch audit A5):
/// while the Room of Requirement is closed (`ror.enabled` false) its `/room`, `/decor` and `/loom` are left out
/// (`OPENHL_HIDE_CLOSED_ROOM=0`: listed anyway, rc75).
pub fn game_commands() -> Vec<&'static (&'static str, &'static str)> {
    if !shared::social::env_on("OPENHL_HELP_GAME_COMMANDS") {
        return vec![];
    }
    let hide = !shared::ror::enabled() && shared::social::env_on("OPENHL_HIDE_CLOSED_ROOM");
    let (rp, titles, vault, banner) = (crate::rp::enabled(), crate::sinks::titles_enabled(), crate::sinks::vault_tiers_enabled(), crate::sinks::banner_enabled());
    GAME_COMMANDS
        .iter()
        .filter(|(n, _)| !(hide && matches!(*n, "room" | "decor" | "loom")))
        .filter(|(n, _)| match *n {
            "bio" | "inspect" | "ignore" | "report" => rp,
            "titles" => titles,
            "vault" => vault,
            "banner" => banner,
            "round" => crate::sinks::round_enabled(),
            _ => true,
        })
        // rc124: with the Room closed, its beast commands still work (`vivarium.care_outside_room`).
        .chain((hide && crate::vivarium::care_outside_room()).then_some(&ROOM_BEASTS))
        // rc127: and the Material Refiner (`plots.refiner_outside_room`).
        .chain((hide && crate::plots::refiner_outside_room()).then_some(&ROOM_REFINER))
        // Beast-loop pass: and the Dung Composter (`plots.composter_outside_room`).
        .chain((hide && crate::plots::composter_outside_room()).then_some(&ROOM_COMPOSTER))
        // Loom-sink pass: and the Loom, at Gladrags (`loom.outside_room`).
        .chain((hide && crate::economy::loom::enabled() && crate::economy::loom::outside_room()).then_some(&LOOM_GLADRAGS))
        .collect()
}

/// Where plugins come from.
#[derive(Clone)]
pub struct PluginsConfig {
    /// The installed plugins (`<id>/plugin.toml`, wasm, `config.default.toml`): only read, so a
    /// read-only install folder works and an update can unzip over it.
    pub dir: PathBuf,
    /// This host's plugin state: `<id>/config.toml`, `<id>/data/` and the `.cache` of compiled
    /// components. `plugins/` next to the server.toml in use (`<OPENHL_HOME>/server/plugins` by
    /// default).
    pub state: PathBuf,
    pub toml: crate::props_cfg::ServerToml,
    pub gamedb: Option<PathBuf>,
    /// rc151: false for `--no-plugins`: the host runs (chat, chat commands such as `/stuck`, permissions)
    /// with no plugin loaded and no plugin runtime.
    pub load: bool,
}

/// rc151 (`OPENHL_NO_PLUGINS_CHAT=0`: rc150): `--no-plugins` keeps the plugin host without plugins, so text chat
/// and the core's chat commands (`/stuck`, `/stall`, `/fund`, `/titles`, ...) still work; before, no host meant
/// every `ChatSend` went unhandled.
pub fn host_without_plugins() -> bool {
    shared::social::env_on("OPENHL_NO_PLUGINS_CHAT")
}

pub struct PluginsPlugin(pub PluginsConfig);

/// A command waiting for its plugin (player chat or console).
struct PendingCommand {
    sender: Option<u64>,
    link: Option<Entity>,
    line: String,
}

/// A chat line waiting for `player.chat` handlers.
#[derive(Clone, Debug)]
struct PendingChat {
    from: u64,
    channel: ChatChannel,
    /// Whisper target's name (as resolved, or as the client sent it)...
    to: Option<String>,
    /// ...and id when the core resolved it (`/w`, `/r`).
    to_id: Option<u64>,
    /// rc78: how it is shown (`/me`, `/ooc`, `/roll`; `crate::rp`).
    style: crate::rp::Style,
}

#[derive(Resource)]
pub struct PluginHost {
    rt: Option<Runtime>,
    plugins: Vec<Arc<Mutex<Loaded<Ctx>>>>,
    hub: Arc<Mutex<Hub>>,
    peers: Peers,
    cfg: PluginsConfig,
    world: Option<Arc<shared::worldcol::WorldIndex>>,
    /// Events of this frame (with the chat context of `player.chat` ones).
    pending: Vec<(ev::Event, Option<PendingChat>)>,
    commands: Vec<PendingCommand>,
    /// After dispatch: chat lines to deliver (not cancelled), command replies.
    chat_out: Vec<(PendingChat, String)>,
    replies: Vec<(Option<Entity>, String)>,
    /// Player id → (id, name) of the last player whose whisper reached them (`/r`).
    last_whisper: HashMap<u64, (u64, String)>,
    /// (plugin, wasm mtime) for `plugins.watch`.
    mtimes: HashMap<String, std::time::SystemTime>,
}

/// Console lines for `/plugins`, `/plugin ...` and unknown commands (plugin commands).
#[derive(Resource, Default)]
pub struct PluginConsole(pub Vec<String>);

impl Plugin for PluginsPlugin {
    fn build(&self, app: &mut App) {
        let world = app.world().get_resource::<ServerSettings>().and_then(|s| s.world.clone());
        let hub = Arc::new(Mutex::new(Hub::default()));
        // Content packs for plugins: the served pack and the props/audio queue (`packs::PacksPlugin`).
        if let (Some(p), Some(q)) = (app.world().get_resource::<crate::packs::ServedPack>().and_then(|s| s.0.clone()), app.world().get_resource::<crate::packs::PackQueue>()) {
            hub.lock().unwrap_or_else(|e| e.into_inner()).pack = Some((p, q.clone()));
        }
        let peers: Peers = Arc::default();
        let config = HostConfig {
            cache_dir: Some(self.0.state.join(".cache")),
            max_memory_mb: tuning::MAX_MEMORY_MB.get(),
            call_deadline_ms: tuning::CALL_DEADLINE_MS.get(),
            max_strikes: tuning::MAX_STRIKES.get() as usize,
            ..default()
        };
        // rc151: `--no-plugins` (`load` false) runs the host with no runtime and nothing loaded.
        let rt = match self.0.load.then(|| Runtime::new(config)) {
            None => None,
            Some(Ok(r)) => Some(r),
            Some(Err(e)) => {
                error!("plugins: runtime unavailable ({e:#}); no plugins");
                None
            }
        };
        let mut host = PluginHost {
            rt,
            plugins: vec![],
            hub: hub.clone(),
            peers,
            cfg: self.0.clone(),
            world,
            pending: vec![],
            commands: vec![],
            chat_out: vec![],
            replies: vec![],
            last_whisper: HashMap::new(),
            mtimes: HashMap::new(),
        };
        // Permissions + persisted plugin storage, before any plugin code runs.
        {
            let mut h = hub.lock().unwrap_or_else(|p| p.into_inner());
            // rc76 (owner ruling 3): the one admin is the character `admin` of the `admin` account (made with
            // the console's `/admin claim`) unless server.toml names its own admins.
            h.admins = [crate::auth::names::ADMIN.to_owned()].into();
            if let Some(p) = self.0.toml.section("permissions") {
                h.admins = p.get("admins").and_then(|a| a.as_array()).map(|a| a.iter().filter_map(|x| x.as_str()).map(str::to_ascii_lowercase).collect()).unwrap_or_else(|| [crate::auth::names::ADMIN.to_owned()].into());
                if let Some(g) = p.get("grants").and_then(|g| g.as_table()) {
                    for (name, nodes) in g {
                        let set: BTreeSet<String> = nodes.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect()).unwrap_or_default();
                        h.grants.insert(name.to_ascii_lowercase(), set);
                    }
                }
            }
            if let Some(store) = app.world().get_resource::<crate::store::Store>() {
                match store.call_blocking(|r| r.world_state()) {
                    Ok(Ok(rows)) => load_storage(&mut h, rows),
                    Ok(Err(e)) | Err(e) => warn!("plugins: stored plugin data unavailable ({e:#})"),
                }
            }
        }
        if self.0.load {
            host.load_all();
        }
        let n = host.plugins.len();
        app.insert_resource(host)
            .init_resource::<PluginConsole>()
            .add_systems(Update, (snapshot, collect, dispatch, apply, console).chain().after(crate::receive_hello));
        // Plugin side of combat's HitGate (§17.2): wherever hits are proposed.
        app.add_systems(Update, hit_gate.in_set(crate::combat::HitGate))
            .add_systems(FixedUpdate, hit_gate.in_set(crate::combat::HitGate))
            .add_systems(FixedPostUpdate, hit_gate.in_set(crate::combat::HitGate));
        // `player-teleport`: every tagged `TpHold` (transit::begin), whichever schedule began it,
        // is gated the moment it is inserted, before any tick pins the body.
        app.add_observer(gate_teleport);
        // `server-stopping`, then every plugin's `on-disable("stop")`, before persist closes the store.
        app.add_systems(Last, stopping.before(crate::persist::flush_on_exit));
        if self.0.load {
            info!("plugins: {n} enabled from {} (state in {})", self.0.dir.display(), self.0.state.display());
        } else {
            info!("plugins: off (--no-plugins); chat and its commands run without them");
        }
    }
}

/// `plugin:<id>:kv:<key>` → hex bytes; `plugin:<id>:data:<character>:<key>` → JSON value.
fn load_storage(h: &mut Hub, rows: Vec<(String, String)>) {
    for (k, v) in rows {
        let Some(rest) = k.strip_prefix("plugin:") else { continue };
        let Some((plugin, rest)) = rest.split_once(':') else { continue };
        if let Some(key) = rest.strip_prefix("kv:") {
            if let Some(bytes) = unhex(&v) {
                h.kv.entry(plugin.to_owned()).or_default().insert(key.to_owned(), bytes);
            }
        } else if let Some(rest) = rest.strip_prefix("data:")
            && let Some((c, key)) = rest.split_once(':')
            && let Ok(c) = c.parse::<i64>()
            && let Ok(val) = serde_json::from_str::<PropValue>(&v)
        {
            h.data.entry((plugin.to_owned(), c)).or_default().insert(key.to_owned(), val);
        }
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    (s.len() % 2 == 0).then(|| (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect::<Option<Vec<u8>>>())?
}

impl PluginHost {
    fn hub(&self) -> std::sync::MutexGuard<'_, Hub> {
        self.hub.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Does online player `player` hold permission `node` (`server.toml [permissions]` admins / grants,
    /// manifest defaults)? Core rules outside the plugin loop use it (stream G: `wardrobe::DEV_NODE`).
    pub(crate) fn has_permission(&self, player: u64, node: &str) -> bool {
        self.hub().has_permission(player, node)
    }

    fn plugin(&self, id: &str) -> Option<Arc<Mutex<Loaded<Ctx>>>> {
        self.plugins.iter().find(|p| p.lock().is_ok_and(|p| p.id() == id)).cloned()
    }

    fn order_of(&self, id: &str) -> usize {
        self.plugins.iter().position(|p| p.lock().is_ok_and(|p| p.id() == id)).unwrap_or(usize::MAX)
    }

    /// The server owner's `[plugin.<id>]`: (enabled, grant).
    fn owner_settings(&self, id: &str) -> (bool, Grant) {
        let t = self.cfg.toml.section("plugin").and_then(|p| p.get(id)).and_then(|v| v.as_table());
        let enabled = t.and_then(|t| t.get("enabled")).and_then(|v| v.as_bool()).unwrap_or(true);
        let grant = match t.and_then(|t| t.get("grant")) {
            Some(toml::Value::String(s)) if s == "all-requested" => Grant::AllRequested,
            Some(toml::Value::Array(a)) => Grant::List(a.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect()),
            _ => Grant::List(BTreeSet::new()),
        };
        (enabled, grant)
    }

    /// Discovers, orders, instantiates, loads and enables every plugin (docs/design/plugins.md §8.2).
    fn load_all(&mut self) {
        let (found, bad) = plugin_host::package::discover_all(&self.cfg.dir, &self.cfg.state.join(".packages"));
        let found: Vec<manifest::Found> = found.into_iter().map(|f| f.with_state_root(&self.cfg.state)).collect();
        for (dir, e) in bad {
            error!("plugins: {}: {e}", dir.display());
        }
        let (order, refused) = manifest::load_order(&found);
        for (id, why) in refused {
            error!("plugins: {id} not loaded: {why}");
        }
        for id in order {
            let Some(f) = found.iter().find(|f| f.manifest.id() == id) else { continue };
            if let Some(p) = self.instantiate(f) {
                self.plugins.push(p);
            }
        }
        // on-load for all, then on-enable for all (both in load order).
        let mut loaded = vec![];
        for p in &self.plugins {
            let mut g = p.lock().unwrap_or_else(|e| e.into_inner());
            match g.on_load() {
                Ok(()) => loaded.push(p.clone()),
                Err(e) => {
                    error!("plugins: {e}");
                    g.state = PluginState::Failed;
                }
            }
        }
        self.hub().running = true;
        for p in loaded {
            let mut g = p.lock().unwrap_or_else(|e| e.into_inner());
            match g.on_enable() {
                Ok(()) => info!("plugins: {} {} enabled", g.id(), g.manifest.plugin.version),
                Err(e) => {
                    error!("plugins: {e}");
                    g.state = PluginState::Failed;
                    let id = g.id().to_owned();
                    drop(g);
                    self.forget(&id);
                }
            }
        }
    }

    fn instantiate(&mut self, f: &manifest::Found) -> Option<Arc<Mutex<Loaded<Ctx>>>> {
        let id = f.manifest.id().to_owned();
        let (enabled, grant) = self.owner_settings(&id);
        if !enabled {
            info!("plugins: {id} disabled in server.toml");
            return None;
        }
        let missing = f.manifest.missing_grants(&grant);
        if !missing.is_empty() {
            error!("plugins: {id} not loaded: server.toml [plugin.{id}] doesn't grant {}", missing.join(", "));
            return None;
        }
        let rt = self.rt.as_ref()?;
        // config.toml: the owner's file in this host's state folder, seeded from the plugin's
        // config.default.toml (or, once, from a config.toml an older server left in the install
        // folder).
        let cfg_path = f.state_dir.join("config.toml");
        if !cfg_path.exists() {
            let legacy = f.dir.join("config.toml");
            let seed = if f.state_dir != f.dir && legacy.is_file() { legacy } else { f.dir.join("config.default.toml") };
            if let Ok(d) = std::fs::read_to_string(&seed) {
                let _ = std::fs::create_dir_all(&f.state_dir);
                match std::fs::write(&cfg_path, d) {
                    Ok(()) => info!("plugins: {id}: wrote {} (from {})", cfg_path.display(), seed.display()),
                    Err(e) => warn!("plugins: {id}: can't write {} ({e}); using the defaults", cfg_path.display()),
                }
            }
        }
        let cfg_text = std::fs::read_to_string(&cfg_path).unwrap_or_default();
        if let Err(e) = cfg_text.parse::<toml::Table>() {
            error!("plugins: {id} not loaded: {}: {e}", cfg_path.display());
            return None;
        }
        {
            let mut h = self.hub();
            h.configs.insert(id.clone(), cfg_text);
            for n in &f.manifest.permission_nodes {
                h.node_defaults.insert(n.node.clone(), n.default.clone());
            }
        }
        let ctx = Ctx::new(id.clone(), f.manifest.permissions.capabilities.clone(), grant, self.hub.clone(), self.peers.clone(), self.world.clone(), self.cfg.gamedb.clone());
        match Loaded::instantiate(rt, f, ctx) {
            Ok(l) => {
                if let Ok(m) = std::fs::metadata(f.dir.join(&f.manifest.plugin.entry)).and_then(|m| m.modified()) {
                    self.mtimes.insert(id.clone(), m);
                }
                let p = Arc::new(Mutex::new(l));
                if let Ok(mut peers) = self.peers.lock() {
                    peers.insert(id, Arc::downgrade(&p));
                }
                Some(p)
            }
            Err(e) => {
                error!("plugins: {id} not loaded: {e}");
                None
            }
        }
    }

    /// Drops everything a plugin registered (subscriptions, timers, commands, zones, services,
    /// property overrides). Its storage and windows' data stay.
    fn forget(&mut self, id: &str) {
        let mut h = self.hub();
        h.subs.retain(|s| s.plugin != id);
        h.timers.retain(|t| t.plugin != id);
        h.commands.retain(|_, c| c.plugin != id);
        h.zones.retain(|_, z| z.plugin != id);
        h.services.retain(|_, p| p != id);
        h.effects.retain(|(p, _)| p != id);
        // Its pack props go with it (docs/design/content-packs.md §5.2).
        h.pack_props.retain(|_, p| p != id);
        if let Some((_, q)) = &h.pack {
            q.push(crate::packs::Op::RemoveOwned { owner: id.to_owned() });
        }
        drop(h);
        crate::props_cfg::with_layers(|l| {
            l.clear_plugin(id, None);
            Ok(())
        })
        .ok();
    }

    /// `/plugin reload <id>`: disable, re-read the folder, instantiate, load, enable.
    fn reload(&mut self, id: &str) -> String {
        let Some(old) = self.plugin(id) else { return format!("no plugin {id}") };
        // Re-discover (folders and `.ohlp` packages): a replaced package unpacks afresh.
        let (all, bad) = plugin_host::package::discover_all(&self.cfg.dir, &self.cfg.state.join(".packages"));
        let found = match all.into_iter().find(|f| f.manifest.id() == id) {
            Some(f) => f.with_state_root(&self.cfg.state),
            None => {
                let why = bad.iter().map(|(p, e)| format!("{}: {e}", p.display())).collect::<Vec<_>>().join("; ");
                return format!("{id}: not found any more{} (kept the running version)", if why.is_empty() { String::new() } else { format!(" ({why})") });
            }
        };
        let Some(new) = self.instantiate(&found) else { return format!("{id}: the new version didn't load (kept the running version)") };
        if let Ok(mut g) = old.lock() {
            g.on_disable("reload");
        }
        self.forget(id);
        let ix = self.order_of(id);
        let r = {
            let mut g = new.lock().unwrap_or_else(|e| e.into_inner());
            g.on_load().and_then(|_| g.on_enable())
        };
        if ix < self.plugins.len() {
            self.plugins[ix] = new;
        }
        match r {
            Ok(()) => format!("{id} reloaded"),
            Err(e) => {
                self.forget(id);
                format!("{id}: reload failed: {e}")
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Snapshot
// ---------------------------------------------------------------------------------------------

type PlayerRow<'a> = (
    Entity,
    &'a ServerPlayer,
    &'a PlayerName,
    Option<&'a PlayerId>,
    &'a Position,
    Option<&'a Vitals>,
    Option<&'a crate::combat::MaxHealth>,
    Option<&'a PlayerWorld>,
    Option<&'a crate::persist::Persisted>,
    Option<&'a crate::inventory::Inventory>,
    Option<&'a crate::school::Student>,
);

fn house(h: shared::appearance::House) -> wt::House {
    match h {
        shared::appearance::House::Gryffindor => wt::House::Gryffindor,
        shared::appearance::House::Hufflepuff => wt::House::Hufflepuff,
        shared::appearance::House::Ravenclaw => wt::House::Ravenclaw,
        shared::appearance::House::Slytherin => wt::House::Slytherin,
    }
}

fn snapshot(
    host: Res<PluginHost>,
    time: Res<Time<Real>>,
    timeline: Res<LocalTimeline>,
    settings: Res<ServerSettings>,
    clock: Option<Res<crate::clock::GameClock>>,
    weather: Option<Res<crate::weather::WeatherDirector>>,
    pop: Option<Res<crate::population::Population>>,
    players: Query<PlayerRow>,
    links: Query<&ClientInfo, With<ClientOf>>,
) {
    let region = |c: Option<usize>| c.and_then(|c| settings.world.as_ref().map(|w| w.regions[c].key.clone()));
    let snap_players = players
        .iter()
        .filter_map(|(e, sp, name, pid, pos, vit, maxh, world, persisted, inv, student)| {
            Some(PlayerSnap {
                id: pid?.0,
                entity: e,
                link: sp.link,
                name: name.0.clone(),
                character_id: persisted.map_or(0, |p| p.character_id),
                pos: pos.0 - Vec3::Y * FLOAT_HEIGHT,
                region: region(sp.cell),
                dungeon: match world {
                    Some(PlayerWorld::Dungeon(k)) => Some(k.clone()),
                    _ => None,
                },
                health: vit.map_or(0.0, |v| v.hp),
                max_health: crate::combat::max_hp(maxh),
                house: student.map(|s| house(s.house)),
                bot: links.get(sp.link).is_ok_and(|l| l.bot),
                gold: inv.map(|i| i.money as u64),
                group: crate::groups::group_of_id(pid?.0),
                wallet: persisted.and_then(|p| crate::auth::wallet::of_account(p.account_id)),
            })
        })
        .collect();
    let npcs = pop
        .map(|p| {
            p.summaries()
                .into_iter()
                .map(|n| wh::NpcInfo { id: n.id, name: n.name, kind: format!("{:?}", n.kind).to_ascii_lowercase(), house: None, year: 0, student: n.student, embodied: n.embodied, activity: n.activity, location: n.location })
                .collect()
        })
        .unwrap_or_default();
    let mut h = host.hub();
    h.snap.players = snap_players;
    h.snap.npcs = npcs;
    h.snap.tick = timeline.tick().0 as u32;
    h.snap.clock = clock.as_ref().map(|c| wh::Clock { day: c.days, weekday: c.day, hhmm: c.hhmm(), scale: c.scale });
    h.snap.weather = weather.map(|w| w.state.kind.name().to_owned()).unwrap_or_default();
    h.now_s = time.elapsed_secs_f64();
    if let Some(c) = &clock {
        h.game_min = c.days as f64 * 1440.0 + c.minutes as f64;
    }
}

// ---------------------------------------------------------------------------------------------
// Collect events
// ---------------------------------------------------------------------------------------------

#[derive(Default)]
struct Seen {
    players: HashMap<u64, (String, Option<String>)>,
    zones: HashMap<u64, BTreeSet<String>>,
    zones_next: f64,
    minute: Option<(u32, u16)>,
    weather: Option<String>,
    season: Option<(u8, u8)>,
    buckets: HashMap<Entity, (f64, f32)>,
    /// `server-started` went out (once, on the first frame).
    started: bool,
    /// NPC id → (location, activity) as last seen (`npc-activity-change`).
    npcs: HashMap<String, (Option<String>, String)>,
}

fn rate_ok(buckets: &mut HashMap<Entity, (f64, f32)>, link: Entity, now: f64) -> bool {
    let (rate, burst) = (tuning::chat::RATE.get(), tuning::chat::BURST.get());
    let b = buckets.entry(link).or_insert((now, burst));
    b.1 = (b.1 + ((now - b.0) as f32) * rate).min(burst);
    b.0 = now;
    if b.1 >= 1.0 {
        b.1 -= 1.0;
        true
    } else {
        false
    }
}

const SEASONS: [&str; 5] = ["", "fall", "winter", "spring", "summer"];
const HOLIDAYS: [&str; 3] = ["", "halloween", "christmas"];

fn collect(
    mut host: ResMut<PluginHost>,
    mut seen: Local<Seen>,
    season: Option<Res<crate::seasons::ServerSeason>>,
    mut kos: MessageReader<crate::combat::KnockedOut>,
    // Receivers are `Option`: lightyear inserts a link's `MessageReceiver<M>` lazily, on the first
    // `M` that link sends (senders are required components). Requiring all three made this query
    // skip every client that hadn't yet sent a chat line, a UI event *and* a completion, so their
    // chat was dropped as "Unhandled messages" (ui-18).
    mut links: Query<
        (Entity, &ClientInfo, Option<&mut MessageReceiver<ChatSend>>, Option<&mut MessageReceiver<UiEvent>>, Option<&mut MessageReceiver<ChatComplete>>, &mut MessageSender<ChatCompletions>),
        With<ClientOf>,
    >,
) {
    let host = &mut *host;
    let mut events: Vec<(ev::Event, Option<PendingChat>)> = vec![];
    let (snap, now_s, zones_due) = {
        let h = host.hub();
        (h.snap.clone(), h.now_s, h.now_s >= seen.zones_next)
    };
    if !seen.started {
        seen.started = true;
        events.push((ev::Event::ServerStarted, None));
    }
    // Joins, quits, region changes.
    for p in &snap.players {
        match seen.players.get(&p.id) {
            None => events.push((ev::Event::PlayerJoin(ev::PlayerJoin { player: p.id, name: p.name.clone(), character_id: p.character_id, first_join: p.character_id == 0, pos: v3(p.pos) }), None)),
            Some((_, r)) if *r != p.region => {
                events.push((ev::Event::PlayerRegionChange(ev::RegionChange { player: p.id, from: r.clone(), to: p.region.clone() }), None));
            }
            _ => {}
        }
        seen.players.insert(p.id, (p.name.clone(), p.region.clone()));
    }
    let gone: Vec<u64> = seen.players.keys().copied().filter(|id| snap.player(*id).is_none()).collect();
    for id in gone {
        if let Some((name, _)) = seen.players.remove(&id) {
            events.push((ev::Event::PlayerQuit(ev::PlayerQuit { player: id, name }), None));
        }
        seen.zones.remove(&id);
        let mut h = host.hub();
        h.windows.0.remove(&id);
        h.beacons.retain(|(p, _), _| *p != id);
    }
    // Zone enter / leave (4 Hz), with the HL zone banner for `banner` zones.
    if zones_due {
        seen.zones_next = now_s + 0.25;
        let mut h = host.hub();
        for p in &snap.players {
            let now: BTreeSet<String> = h.zones_at(p.pos, p.region.as_deref()).iter().map(|z| z.zone.id.clone()).collect();
            let before = seen.zones.remove(&p.id).unwrap_or_default();
            for z in now.difference(&before) {
                events.push((ev::Event::PlayerZoneEnter(ev::ZoneChange { player: p.id, zone: z.clone() }), None));
                if let Some(reg) = h.zones.get(z).filter(|r| r.zone.banner) {
                    let msg = PluginUi::ZoneBanner { title: shared::plugin_ui::Text::lit(reg.zone.name.clone()).clamped(limits::TITLE_CHARS), subtitle: shared::plugin_ui::Text::lit(""), plugin: reg.plugin.clone() };
                    let owner = reg.plugin.clone();
                    h.effects.push((owner, Effect::Ui { to: vec![p.id], msg }));
                }
            }
            for z in before.difference(&now) {
                events.push((ev::Event::PlayerZoneLeave(ev::ZoneChange { player: p.id, zone: z.clone() }), None));
            }
            seen.zones.insert(p.id, now);
        }
    }
    // Game clock, weather, season.
    if let Some(c) = snap.clock {
        let key = (c.day, c.hhmm);
        if let Some(prev) = seen.minute
            && prev != key
        {
            let m = ev::Minute { day: c.day, weekday: c.weekday, hhmm: c.hhmm };
            // A jump of more than a few minutes is an admin `/time` (or a big --clock-scale step).
            let prev_min = prev.0 as i64 * 1440 + (prev.1 / 100 * 60 + prev.1 % 100) as i64;
            let now_min = c.day as i64 * 1440 + (c.hhmm / 100 * 60 + c.hhmm % 100) as i64;
            events.push((if (now_min - prev_min).abs() > 5 { ev::Event::WorldTimeSet(m) } else { ev::Event::WorldMinute(m) }, None));
        }
        seen.minute = Some(key);
    }
    if seen.weather.as_ref() != Some(&snap.weather) {
        if let Some(prev) = seen.weather.replace(snap.weather.clone()) {
            events.push((ev::Event::WorldWeatherChange(ev::Weather { from: prev, to: snap.weather.clone() }), None));
        }
    }
    if let Some(s) = season.as_deref() {
        let key = (s.season, s.holiday);
        if seen.season.replace(key).is_some_and(|k| k != key) {
            let holiday = HOLIDAYS.get(s.holiday as usize).filter(|h| !h.is_empty()).map(|h| h.to_string());
            events.push((ev::Event::WorldSeasonChange(ev::Season { season: SEASONS.get(s.season as usize).unwrap_or(&"").to_string(), holiday }), None));
        }
    }
    // NPC schedule changes (the population's summaries, diffed; the first sight of an NPC is
    // not a change).
    {
        let wanted = host.wants(ev::EventKind::NpcActivityChange);
        for n in &snap.npcs {
            let now = (n.location.clone(), n.activity.clone());
            match seen.npcs.get_mut(&n.id) {
                Some(prev) if *prev != now => {
                    if wanted {
                        events.push((ev::Event::NpcActivityChange(ev::NpcActivity { npc: n.id.clone(), location: now.0.clone(), activity: now.1.clone() }), None));
                    }
                    *prev = now;
                }
                Some(_) => {}
                None => {
                    seen.npcs.insert(n.id.clone(), now);
                }
            }
        }
    }
    // Knock-outs (combat's KO edge).
    for k in kos.read() {
        let is_player = |id: u64| snap.player(id).is_some();
        events.push((
            ev::Event::EntityKo(ev::Ko { victim: k.victim_id, killer: k.killer_id, victim_is_player: is_player(k.victim_id), killer_is_player: k.killer_id.is_some_and(is_player), pos: v3(k.pos) }),
            None,
        ));
    }
    // Timers due.
    {
        let mut h = host.hub();
        let (tick, game) = (h.snap.tick, h.game_min);
        let mut fired = vec![];
        let mut i = 0;
        while i < h.timers.len() {
            let due = match h.timers[i].due {
                TimerDue::Tick(t) => tick.wrapping_sub(t) < u32::MAX / 2,
                TimerDue::Real(t) => now_s >= t,
                TimerDue::Game(t) => game >= t,
            };
            if !due {
                i += 1;
                continue;
            }
            let t = h.timers[i].clone();
            fired.push((t.plugin.clone(), ev::Timer { id: t.id, token: t.token }));
            match t.every {
                Some(w) => {
                    let next = ctx::due_after(&h, w);
                    h.timers[i].due = next;
                    i += 1;
                }
                None => {
                    h.timers.remove(i);
                }
            }
        }
        for (plugin, t) in fired {
            h.fired_owner.insert(t.id, plugin);
            events.push((ev::Event::TimerFired(t), None));
        }
    }
    // Chat, commands, UI events, completions from clients.
    let name_of = |id: u64| snap.player(id).map(|p| p.name.clone());
    let mut chat_as = take_chat_as();
    for (link, info, chat, uiev, comp, mut comp_tx) in &mut links {
        let mut chat_in: Vec<ChatSend> = chat.map(|mut r| r.receive().collect()).unwrap_or_default();
        let ui_in: Vec<UiEvent> = uiev.map(|mut r| r.receive().collect()).unwrap_or_default();
        let comp_in: Vec<ChatComplete> = comp.map(|mut r| r.receive().collect()).unwrap_or_default();
        let Some(me) = info.player.and_then(|e| snap.players.iter().find(|p| p.entity == e)) else {
            continue;
        };
        // rc77 test hook (console `/chatas`): this player's queued lines join what their client sent this frame.
        chat_in.extend(chat_as.extract_if(.., |(n, _)| n.eq_ignore_ascii_case(&me.name)).map(|(_, text)| ChatSend { channel: ChatChannel::Say, to: None, text }));
        for msg in chat_in {
            if !rate_ok(&mut seen.buckets, link, now_s) {
                continue;
            }
            let text: String = msg.text.chars().filter(|c| !c.is_control()).take(limits::CHAT_CHARS).collect();
            let text = text.trim().to_owned();
            if text.is_empty() {
                continue;
            }
            let global_ok = || tuning::chat::GLOBAL.get() || host.hub().has_permission(me.id, "openhl.chat.global");
            // rc76 (A3): a moderator's `/kick`, `/mute`, `/ban` ... from chat; a muted account's chat is dropped.
            if text.starts_with('/') && crate::moderation::intercept(link, &text, host.hub().has_permission(me.id, crate::moderation::NODE)) {
                continue;
            }
            // rc78: `/bio`, `/inspect`, `/ignore`, `/report`, `/reports` (`crate::rp`; it checks the mute where it applies).
            if text.starts_with('/') && crate::rp::intercept(link, &text, host.hub().has_permission(me.id, crate::moderation::NODE)) {
                continue;
            }
            let chat_like = !text.starts_with('/') || chat_command(&text, me, &snap, &host.last_whisper, || true).is_some();
            if chat_like && crate::moderation::is_muted(me.character_id) {
                host.replies.push((Some(link), "You are muted on this server.".into()));
                continue;
            }
            // `/w`, `/r`, `/h`, `/g` are chat on a channel; any other `/` line is a command.
            let routed = if text.starts_with('/') {
                match chat_command(&text, me, &snap, &host.last_whisper, global_ok) {
                    Some(r) => r,
                    None => {
                        // Economy Stage G: `/stall ...` is the server's own Market Day stall command
                        // (`crate::worldloop::stalls`; `OPENHL_MARKET_STALLS=0` leaves it to the plugins).
                        if crate::worldloop::stalls::intercept(link, &text) {
                            continue;
                        }
                        // Lore-loop §4: `/fund ...` is the Relief Fund (`crate::economy::fund`).
                        if crate::economy::fund::intercept(link, &text) {
                            continue;
                        }
                        // Lore-loop §7: `/prefect ...` (`crate::school::prefects`).
                        if crate::school::prefects::intercept(link, &text) {
                            continue;
                        }
                        // rc89: `/stuck` (`crate::transit`: back to the last safe ground, rate-limited).
            if text.starts_with('/') && crate::transit::intercept_stuck(link, &text) {
                continue;
            }
            // rc78: `/titles`, `/vault`, `/banner` (`crate::sinks`).
                        if crate::sinks::intercept(link, &text) {
                            continue;
                        }
                        // rc124: `/room release <beast>` (`crate::vivarium`).
                        if crate::vivarium::intercept(link, &text) {
                            continue;
                        }
                        // Gear pass: `/loom unpick ...` (`crate::economy::loom`).
                        if crate::economy::loom::intercept(link, &text) {
                            continue;
                        }
                        host.commands.push(PendingCommand { sender: Some(me.id), link: Some(link), line: text });
                        continue;
                    }
                }
            } else if msg.channel == ChatChannel::System {
                continue;
            } else {
                route_chat(msg.channel, msg.to.as_deref(), me, &snap, global_ok).map(|c| (c, text))
            };
            match routed {
                Ok((chat, text)) => {
                    let channel = format!("{:?}", chat.channel).to_ascii_lowercase();
                    events.push((ev::Event::PlayerChat(ev::Chat { player: me.id, channel, text }), Some(chat)));
                }
                Err(why) => host.replies.push((Some(link), why)),
            }
        }
        for e in ui_in {
            let owner = host.hub().windows.owner(me.id, &e.window).map(str::to_owned);
            let Some(owner) = owner else { continue };
            let (action, value) = match &e.action {
                UiAction::Click => (ev::UiActionKind::Click, String::new()),
                UiAction::Submit(s) => (ev::UiActionKind::Submit, s.chars().take(limits::INPUT_MAX_CHARS as usize).collect()),
                UiAction::Select(s) => (ev::UiActionKind::Select, s.chars().take(128).collect()),
                UiAction::Close => (ev::UiActionKind::Close, String::new()),
            };
            if action == ev::UiActionKind::Close
                && let Some(v) = host.hub().windows.0.get_mut(&me.id)
            {
                v.retain(|(w, _)| *w != e.window);
            }
            let _ = owner;
            events.push((ev::Event::PlayerUi(ev::UiEvent { player: me.id, window: e.window.clone(), widget: e.widget.chars().take(128).collect(), action, value }), None));
        }
        for ChatComplete(line) in comp_in {
            if !rate_ok(&mut seen.buckets, link, now_s) {
                continue;
            }
            let words: Vec<&str> = line.trim_start_matches('/').split_whitespace().collect();
            let word = words.first().copied().unwrap_or("").to_ascii_lowercase();
            // `/w Be<Tab>` completes the player name.
            let options: Vec<String> = if matches!(word.as_str(), "w" | "whisper" | "msg") && words.len() == 2 && !line.ends_with(char::is_whitespace) {
                let part = words[1].to_lowercase();
                snap.players.iter().filter(|p| p.id != me.id && p.name.to_lowercase().starts_with(&part)).map(|p| format!("/{word} {} ", p.name)).take(20).collect()
            } else {
                let h = host.hub();
                chat_commands()
                    .chain(game_commands())
                    .map(|(n, _)| *n)
                    .filter(|n| n.starts_with(&word))
                    .map(|n| format!("/{n}"))
                    .chain(
                        h.commands
                            .iter()
                            .filter(|(n, c)| n.starts_with(&word) && !n.contains(':') && c.spec.permission.as_deref().is_none_or(|p| h.has_permission(me.id, p)))
                            .map(|(n, _)| format!("/{n}")),
                    )
                    .take(20)
                    .collect()
            };
            comp_tx.send::<ReliableChannel>(ChatCompletions { line, options });
        }
    }
    let _ = name_of;
    for (n, text) in chat_as {
        println!("/chatas: {n} is not online (\"{text}\" dropped)");
    }
    host.pending.extend(events);
}

// ---------------------------------------------------------------------------------------------
// Dispatch (exclusive: plugin calls only lock the hub, never the World)
// ---------------------------------------------------------------------------------------------

fn event_player(e: &ev::Event) -> Option<u64> {
    use ev::Event as E;
    match e {
        E::PlayerJoin(j) => Some(j.player),
        E::PlayerQuit(q) => Some(q.player),
        E::PlayerRegionChange(r) => Some(r.player),
        E::PlayerZoneEnter(z) | E::PlayerZoneLeave(z) => Some(z.player),
        E::PlayerChat(c) => Some(c.player),
        E::PlayerUi(u) => Some(u.player),
        E::EntityDamage(d) => d.victim_is_player.then_some(d.victim),
        E::EntityKo(k) => k.victim_is_player.then_some(k.victim),
        E::PlayerTeleport(t) => Some(t.player),
        E::PlayerFloo(f) => Some(f.player),
        E::ObjectInteract(i) => Some(i.player),
        E::VendorOpen(v) => Some(v.player),
        E::VendorBuy(t) | E::VendorSell(t) => Some(t.player),
        E::PlayerCommand(c) => Some(c.player),
        _ => None,
    }
}

fn matches_filter(h: &Hub, f: &ev::Filter, e: &ev::Event) -> bool {
    let player = event_player(e);
    if f.players_only && player.is_none() && !matches!(e, ev::Event::EntityDamage(_) | ev::Event::EntityKo(_)) {
        return false;
    }
    if let (ev::Event::EntityDamage(d), true) = (e, f.players_only)
        && !d.victim_is_player
    {
        return false;
    }
    if !f.zones.is_empty() {
        let Some(p) = player.and_then(|id| h.snap.player(id)) else { return false };
        let in_zones = h.zones_at(p.pos, p.region.as_deref());
        if !in_zones.iter().any(|z| f.zones.contains(&z.zone.id)) {
            return false;
        }
    }
    if !f.windows.is_empty()
        && let ev::Event::PlayerUi(u) = e
        && !f.windows.contains(&u.window)
    {
        return false;
    }
    true
}

/// Owner of an owner-only event (the window's or the timer's plugin).
fn owner_of(h: &Hub, e: &ev::Event, timer_owner: &HashMap<u32, String>) -> Option<String> {
    match e {
        ev::Event::PlayerUi(u) => h.windows.owner(u.player, &u.window).map(str::to_owned),
        ev::Event::TimerFired(t) => timer_owner.get(&t.id).cloned(),
        _ => None,
    }
}

fn apply_mut(e: &mut ev::Event, m: ev::EventMut) {
    match (e, m) {
        (ev::Event::PlayerChat(c), ev::EventMut::PlayerChat(cm)) => {
            if let Some(t) = cm.text {
                c.text = t.chars().filter(|c| !c.is_control()).take(limits::CHAT_CHARS).collect();
            }
        }
        (ev::Event::EntityDamage(d), ev::EventMut::EntityDamage(dm)) => {
            if let Some(a) = dm.amount.filter(|a| a.is_finite()) {
                d.amount = a.clamp(0.0, 1.0e6);
            }
        }
        (ev::Event::PlayerTeleport(t), ev::EventMut::PlayerTeleport(tm)) => {
            if let Some(to) = tm.to.filter(|v| v.x.is_finite() && v.y.is_finite() && v.z.is_finite() && v.x.abs().max(v.y.abs()).max(v.z.abs()) < 1.0e6) {
                t.to = to;
            }
        }
        (ev::Event::PlayerCommand(c), ev::EventMut::PlayerCommand(cm)) => {
            if let Some(l) = cm.line {
                c.line = l.chars().filter(|c| !c.is_control()).take(limits::CHAT_CHARS).collect();
            }
        }
        (ev::Event::PlayerFloo(f), ev::EventMut::PlayerFloo(fm)) => {
            if let Some(c) = fm.cost {
                f.cost = c.min(10_000);
            }
        }
        (ev::Event::VendorBuy(t), ev::EventMut::VendorBuy(tm)) | (ev::Event::VendorSell(t), ev::EventMut::VendorSell(tm)) => {
            if let Some(q) = tm.qty {
                t.qty = q.min(10_000);
            }
            if let Some(p) = tm.unit_price {
                t.unit_price = p.min(10_000_000);
            }
        }
        _ => {}
    }
}

fn dispatch(world: &mut World) {
    world.resource_scope(|_world, mut host: Mut<PluginHost>| {
        let pending = std::mem::take(&mut host.pending);
        let commands = std::mem::take(&mut host.commands);
        if !pending.is_empty() {
            run_events(&mut host, pending);
        }
        for mut c in commands {
            // `player-command` (pre-process): cancel swallows the line, modify rewrites it.
            if let Some(p) = c.sender {
                match host.gate(ev::Event::PlayerCommand(ev::PlayerCommand { player: p, line: c.line.clone() })) {
                    Ok(ev::Event::PlayerCommand(pc)) => c.line = pc.line,
                    Ok(_) => {}
                    Err(why) => {
                        host.replies.push((c.link, why.unwrap_or_default()));
                        continue;
                    }
                }
            }
            let reply = run_command(&mut host, c.sender, &c.line);
            host.replies.push((c.link, reply));
        }
        account(&mut host);
    });
}

/// Delivers a frame's events (see [`deliver`]); chat lines that survive go out in `apply`.
fn run_events(host: &mut PluginHost, pending: Vec<(ev::Event, Option<PendingChat>)>) {
    // Timer ids → owner (one-shot timers fired this frame are already gone from the registry).
    let timer_owner: HashMap<u32, String> = {
        let mut h = host.hub();
        let mut m: HashMap<u32, String> = h.timers.iter().map(|t| (t.id, t.plugin.clone())).collect();
        m.extend(std::mem::take(&mut h.fired_owner));
        m
    };
    let (mut evs, chats): (Vec<Delivering>, Vec<Option<PendingChat>>) = {
        let h = host.hub();
        pending.into_iter().map(|(e, c)| (Delivering { owner: owner_of(&h, &e, &timer_owner), ev: e, cancelled: false, reason: None }, c)).unzip()
    };
    deliver(host, &mut evs);
    for (d, chat) in evs.into_iter().zip(chats) {
        if let (ev::Event::PlayerChat(c), false, Some(pc)) = (d.ev, d.cancelled, chat) {
            host.chat_out.push((pc, c.text));
        }
    }
}

/// rc77 test hook: chat lines the console enters for an online player (`/chatas <name> <line>`).
static CHAT_AS: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());

/// Console `/chatas <name> <line>`: `<line>` enters the chat loop as if `<name>`'s client had sent it (a Say
/// `ChatSend` on that player's link, before the rate limit, moderation, mutes and routing), so headless bots
/// without a chat box can be tested. Console only: players can't reach it.
pub fn push_chat_as(rest: &str) -> Result<(), &'static str> {
    let (name, text) = rest.trim().split_once(char::is_whitespace).ok_or("usage: /chatas <name> <chat line>")?;
    let text = text.trim();
    if text.is_empty() {
        return Err("usage: /chatas <name> <chat line>");
    }
    CHAT_AS.lock().map_err(|_| "chatas: poisoned")?.push((name.to_owned(), text.to_owned()));
    Ok(())
}

fn take_chat_as() -> Vec<(String, String)> {
    CHAT_AS.lock().map(|mut q| std::mem::take(&mut *q)).unwrap_or_default()
}

// ---------------------------------------------------------------------------------------------
// Chat channels: `/w` `/r` `/h` `/g` and their routing
// ---------------------------------------------------------------------------------------------

/// The online player `name` names: case-insensitive, an exact name first, else a unique prefix.
/// Err is the line for the sender.
fn find_player<'a>(snap: &'a Snapshot, name: &str, me: u64) -> Result<&'a PlayerSnap, String> {
    let want = name.to_lowercase();
    let found = match snap.players.iter().find(|p| p.name.to_lowercase() == want) {
        Some(p) => p,
        None => {
            let hits: Vec<&PlayerSnap> = snap.players.iter().filter(|p| p.name.to_lowercase().starts_with(&want)).collect();
            match hits.as_slice() {
                [] => return Err(format!("No player named \"{name}\" is online.")),
                [p] => *p,
                many => {
                    let names: Vec<&str> = many.iter().take(6).map(|p| p.name.as_str()).collect();
                    return Err(format!("\"{name}\" matches {} players: {}. Type more of the name.", many.len(), names.join(", ")));
                }
            }
        }
    };
    if found.id == me {
        return Err("You can't whisper yourself.".into());
    }
    Ok(found)
}

/// Checks that `me` may send on `channel` (to `to`, for a whisper) and resolves the target.
/// Err is the line for the sender.
fn route_chat(channel: ChatChannel, to: Option<&str>, me: &PlayerSnap, snap: &Snapshot, global_ok: impl FnOnce() -> bool) -> Result<PendingChat, String> {
    let mut chat = PendingChat { from: me.id, channel, to: None, to_id: None, style: crate::rp::Style::Plain };
    match channel {
        ChatChannel::Whisper => {
            let name = to.map(str::trim).filter(|n| !n.is_empty()).ok_or("Usage: /w <name> <message>")?;
            let p = find_player(snap, name, me.id)?;
            chat.to = Some(p.name.clone());
            chat.to_id = Some(p.id);
        }
        ChatChannel::House if me.house.is_none() => return Err("You haven't been sorted into a house yet, so there's no house chat for you.".into()),
        ChatChannel::Global if !global_ok() => return Err("Global chat is closed on this server.".into()),
        ChatChannel::Group if me.group == 0 => return Err("You aren't in a study group: /group invite <name> starts one.".into()),
        ChatChannel::System => return Err("You can't send system lines.".into()),
        _ => {}
    }
    Ok(chat)
}

/// `/w name text` (`/whisper`, `/msg`), `/r text`, `/h text`, `/g text` → the routed line and its
/// text; None when `line` is another command. Err is the line for the sender.
fn chat_command(
    line: &str,
    me: &PlayerSnap,
    snap: &Snapshot,
    last_whisper: &HashMap<u64, (u64, String)>,
    global_ok: impl FnOnce() -> bool,
) -> Option<Result<(PendingChat, String), String>> {
    let rest = line.strip_prefix('/')?;
    let (cmd, rest) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let cmd = cmd.to_ascii_lowercase();
    let rest = rest.trim();
    let body = |usage: &str, text: &str| if text.is_empty() { Err(format!("Usage: {usage}")) } else { Ok(text.to_owned()) };
    Some(match cmd.as_str() {
        "w" | "whisper" | "msg" => {
            let (name, text) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            if name.is_empty() {
                return Some(Err(format!("Usage: /{cmd} <name> <message>")));
            }
            route_chat(ChatChannel::Whisper, Some(name), me, snap, global_ok)
                .and_then(|c| body(&format!("/{cmd} {} <message>", c.to.as_deref().unwrap_or(name)), text.trim()).map(|t| (c, t)))
        }
        "r" => match last_whisper.get(&me.id) {
            None => Err("Nobody has whispered you yet.".into()),
            Some((id, name)) => match snap.player(*id) {
                None => Err(format!("{name} is offline.")),
                Some(p) => body("/r <message>", rest).map(|t| (PendingChat { from: me.id, channel: ChatChannel::Whisper, to: Some(p.name.clone()), to_id: Some(p.id), style: crate::rp::Style::Plain }, t)),
            },
        },
        "h" => body("/h <message>", rest).and_then(|t| route_chat(ChatChannel::House, None, me, snap, global_ok).map(|c| (c, t))),
        "g" => body("/g <message>", rest).and_then(|t| route_chat(ChatChannel::Global, None, me, snap, global_ok).map(|c| (c, t))),
        // Social pass: the study group.
        "p" | "party" => body("/p <message>", rest).and_then(|t| route_chat(ChatChannel::Group, None, me, snap, global_ok).map(|c| (c, t))),
        // rc78 (`crate::rp`): roleplay lines, routed (and muted) like the channels they go out on.
        "me" | "ooc" | "looc" | "roll" if crate::rp::enabled() => {
            let styled = |channel: ChatChannel, style: crate::rp::Style, t: String| {
                route_chat(channel, None, me, snap, global_ok).map(|mut c| {
                    c.style = style;
                    (c, t)
                })
            };
            match cmd.as_str() {
                "me" => body("/me <action>", rest).and_then(|t| styled(ChatChannel::Say, crate::rp::Style::Me, t)),
                "ooc" => body("/ooc <message>", rest).and_then(|t| styled(ChatChannel::Global, crate::rp::Style::Ooc, t)),
                "looc" => body("/looc <message>", rest).and_then(|t| styled(ChatChannel::Say, crate::rp::Style::Ooc, t)),
                _ => crate::rp::parse_roll(rest).and_then(|(n, m)| styled(ChatChannel::Say, crate::rp::Style::Roll, crate::rp::roll_text(n, m, crate::rp::os_rand))),
            }
        }
        _ => return None,
    })
}

/// The server log's line for a delivered chat line. Public lines (nearby, house, everyone) carry the
/// sender's name and the text; a whisper or a study-group line only that it happened (the sender's
/// character id), never its text or recipient.
fn chat_log_line(pc: &PendingChat, from_name: &str, from_character: i64, text: &str, recipients: usize) -> String {
    let style = if pc.style == crate::rp::Style::Plain { String::new() } else { format!(" {:?}", pc.style) };
    match pc.channel {
        ChatChannel::Whisper | ChatChannel::Group => format!("chat [{:?}{style}] from character {from_character} ({recipients} recipient(s))", pc.channel),
        _ => format!("chat [{:?}{style}] {from_name}: {text} ({recipients} recipient(s))", pc.channel),
    }
}

/// Who a delivered line reaches. `house_of` is the live house (school's `Student`); `global_open`
/// is `chat.global` or the sender's `openhl.chat.global` (closed: only the sender sees it).
fn chat_recipients<'a, H: PartialEq>(pc: &PendingChat, snap: &'a Snapshot, say_r2: f32, house_of: impl Fn(&PlayerSnap) -> Option<H>, global_open: bool) -> Vec<&'a PlayerSnap> {
    let Some(from) = snap.player(pc.from) else { return vec![] };
    match pc.channel {
        ChatChannel::Say => snap.players.iter().filter(|p| p.dungeon == from.dungeon && p.pos.distance_squared(from.pos) <= say_r2).collect(),
        ChatChannel::House => {
            let h = house_of(from);
            snap.players.iter().filter(|p| h.is_some() && house_of(p) == h).collect()
        }
        ChatChannel::Whisper => match pc.to_id {
            Some(to) => snap.players.iter().filter(|p| p.id == from.id || p.id == to).collect(),
            None => {
                let to = pc.to.as_deref().unwrap_or("");
                snap.players.iter().filter(|p| p.id == from.id || p.name.eq_ignore_ascii_case(to)).collect()
            }
        },
        ChatChannel::Global if global_open => snap.players.iter().collect(),
        ChatChannel::Global => vec![from],
        ChatChannel::Group => snap.players.iter().filter(|p| from.group != 0 && p.group == from.group).collect(),
        ChatChannel::System => vec![],
    }
}

/// One event on its way through the subscribers.
pub struct Delivering {
    pub ev: ev::Event,
    pub cancelled: bool,
    /// For owner-only kinds (UI, timers): the only plugin that may see it.
    pub owner: Option<String>,
    /// The last cancelling handler's reason (shown to the player by gates that have one).
    pub reason: Option<String>,
}

impl Delivering {
    pub fn new(ev: ev::Event) -> Self {
        Self { ev, cancelled: false, owner: None, reason: None }
    }
}

impl PluginHost {
    /// Does any enabled plugin subscribe to `kind`? (One hub lock; gates call this first so an
    /// unsubscribed event costs nothing.)
    pub fn wants(&self, kind: ev::EventKind) -> bool {
        self.hub().subs.iter().any(|s| s.kind == kind)
    }

    /// Queues an informational event for this frame's dispatch (or the next frame's, when the
    /// caller runs after it). Dropped when nobody subscribes.
    pub fn notify(&mut self, e: ev::Event) {
        if self.wants(kind_of(&e)) {
            self.pending.push((e, None));
        }
    }

    /// A synchronous gate for one cancellable / mutable event from a core system: every
    /// subscriber runs now, in priority order. `Ok` = go ahead with the (possibly modified)
    /// event; `Err(reason)` = a handler cancelled it.
    pub fn gate(&mut self, e: ev::Event) -> Result<ev::Event, Option<String>> {
        if !self.wants(kind_of(&e)) {
            return Ok(e);
        }
        let mut d = [Delivering::new(e)];
        deliver(self, &mut d);
        let [d] = d;
        if d.cancelled { Err(d.reason) } else { Ok(d.ev) }
    }
}

/// [`PluginHost::gate`] for a system's `Option<ResMut<PluginHost>>` (no host: always allowed).
pub fn gate(host: Option<&mut PluginHost>, e: ev::Event) -> Result<ev::Event, Option<String>> {
    match host {
        Some(h) => h.gate(e),
        None => Ok(e),
    }
}

/// Per kind, each subscription in (priority, load order, id) order gets one call with every
/// eligible event of that kind; outcomes apply in sequence (Bukkit semantics, batched).
pub fn deliver(host: &mut PluginHost, evs: &mut [Delivering]) {
    let mut kinds: Vec<ev::EventKind> = vec![];
    for d in evs.iter() {
        let k = kind_of(&d.ev);
        if !kinds.contains(&k) {
            kinds.push(k);
        }
    }
    for kind in kinds {
        let mut subs: Vec<hub::Sub> = host.hub().subs.iter().filter(|s| s.kind == kind).cloned().collect();
        subs.sort_by_key(|s| (prio_rank(s.prio), host.order_of(&s.plugin), s.id));
        for sub in subs {
            let idx: Vec<usize> = {
                let h = host.hub();
                evs.iter()
                    .enumerate()
                    .filter(|(_, d)| {
                        kind_of(&d.ev) == kind
                            && !(sub.ignore_cancelled && d.cancelled)
                            && (!owner_only(kind) || d.owner.as_deref() == Some(sub.plugin.as_str()))
                            && sub.filter.as_ref().is_none_or(|f| matches_filter(&h, f, &d.ev))
                    })
                    .map(|(i, _)| i)
                    .collect()
            };
            if idx.is_empty() {
                continue;
            }
            let Some(p) = host.plugin(&sub.plugin) else { continue };
            let ds: Vec<ev::Delivery> = idx.iter().map(|&i| ev::Delivery { sub: sub.id, cancelled: evs[i].cancelled, ev: evs[i].ev.clone() }).collect();
            let outcomes = {
                let mut g = p.lock().unwrap_or_else(|e| e.into_inner());
                if !g.alive() {
                    continue;
                }
                let r = if ds.len() == 1 { g.on_event(&ds[0]).map(|o| vec![o]) } else { g.on_batch(&ds) };
                if g.state == PluginState::Failed {
                    error!("plugins: {} disabled after repeated traps; last: {}", g.id(), g.last_error.as_deref().unwrap_or("?"));
                }
                r
            };
            let outcomes = match outcomes {
                Ok(o) => o,
                Err(e) => {
                    warn!("plugins: {e}");
                    if host.plugin(&sub.plugin).is_some_and(|p| p.lock().is_ok_and(|g| g.state == PluginState::Failed)) {
                        host.forget(&sub.plugin);
                    }
                    continue;
                }
            };
            if sub.prio == wt::Priority::Monitor {
                continue;
            }
            for (&i, o) in idx.iter().zip(outcomes) {
                match o {
                    ev::Outcome::Pass => {}
                    ev::Outcome::Cancel(r) => {
                        evs[i].cancelled = true;
                        evs[i].reason = r.map(|r| r.chars().filter(|c| !c.is_control()).take(limits::TOAST_CHARS).collect());
                    }
                    ev::Outcome::Uncancel => {
                        evs[i].cancelled = false;
                        evs[i].reason = None;
                    }
                    ev::Outcome::Modify(m) => apply_mut(&mut evs[i].ev, m),
                }
            }
        }
    }
}

/// The plugin side of `combat::HitGate` (docs/design/plugins.md §17.2), in every schedule hits
/// are proposed in: first the native zone flag `pvp=deny` (player vs player, either one inside
/// such a zone: cancelled, no plugin call), then `entity-damage` subscribers, synchronously.
pub fn hit_gate(world: &mut World) {
    let Some(mut pending) = world.get_resource_mut::<crate::combat::PendingHits>() else { return };
    if pending.0.is_empty() {
        return;
    }
    let mut hits = std::mem::take(&mut pending.0);
    if world.contains_resource::<PluginHost>() {
        world.resource_scope(|_, mut host: Mut<PluginHost>| gate_hits(&mut host, &mut hits));
    }
    if let Some(mut pending) = world.get_resource_mut::<crate::combat::PendingHits>() {
        hits.append(&mut pending.0);
        pending.0 = hits;
    }
}

fn gate_hits(host: &mut PluginHost, hits: &mut [crate::combat::PendingHit]) {
    let world_ix = host.world.clone();
    let region = |p: Vec3| world_ix.as_ref().and_then(|w| w.cell_at(p).map(|c| w.regions[c].key.clone()));
    {
        let h = host.hub();
        if !h.zones.is_empty() {
            for hit in hits.iter_mut().filter(|h| h.victim_is_player && h.attacker_is_player && !h.cancelled) {
                let deny = |p: Vec3| h.flag_at(p, region(p).as_deref(), "pvp").as_deref() == Some("deny");
                if deny(hit.victim_pos) || hit.attacker_pos.is_some_and(deny) {
                    hit.cancelled = true;
                }
            }
        }
    }
    if !host.hub().subs.iter().any(|s| s.kind == ev::EventKind::EntityDamage) {
        return;
    }
    let cause = |c: crate::combat::HitCause| match c {
        crate::combat::HitCause::Spell => ev::DamageCause::Spell,
        crate::combat::HitCause::Combo => ev::DamageCause::Combo,
        crate::combat::HitCause::Finisher => ev::DamageCause::Finisher,
        crate::combat::HitCause::Melee => ev::DamageCause::Melee,
        crate::combat::HitCause::Explosion => ev::DamageCause::Explosion,
        crate::combat::HitCause::Takedown => ev::DamageCause::Takedown,
        crate::combat::HitCause::Reflect => ev::DamageCause::Reflect,
    };
    let mut evs: Vec<Delivering> = hits
        .iter()
        .map(|h| Delivering {
            ev: ev::Event::EntityDamage(ev::Damage {
                victim: h.victim_id,
                attacker: h.attacker_id,
                victim_is_player: h.victim_is_player,
                attacker_is_player: h.attacker_is_player,
                cause: cause(h.cause),
                spell: h.spell.map(|s| s.name().to_owned()),
                base: h.base,
                amount: h.amount,
                blocked: h.blocked,
                pos: v3(h.victim_pos),
            }),
            cancelled: h.cancelled,
            owner: None,
            reason: None,
        })
        .collect();
    deliver(host, &mut evs);
    for (hit, d) in hits.iter_mut().zip(evs) {
        hit.cancelled = d.cancelled;
        if let ev::Event::EntityDamage(dm) = d.ev
            && dm.amount.is_finite()
            && dm.amount != hit.amount
        {
            hit.amount = dm.amount.max(0.0);
        }
    }
}

/// Graceful shutdown (`/quit`, Ctrl+C): `server-stopping` to every subscriber, then each
/// plugin's `on-disable("stop")` in reverse load order; storage they write on the way out is
/// saved before the store closes.
fn stopping(mut exits: MessageReader<AppExit>, host: Option<ResMut<PluginHost>>, store: Option<Res<crate::store::Store>>) {
    if exits.read().next().is_none() {
        return;
    }
    let Some(mut host) = host else { return };
    let host = &mut *host;
    deliver(host, &mut [Delivering::new(ev::Event::ServerStopping)]);
    for p in host.plugins.iter().rev() {
        if let Ok(mut g) = p.lock()
            && g.alive()
        {
            g.on_disable("stop");
        }
    }
    let effects = std::mem::take(&mut host.hub().effects);
    let Some(s) = store else { return };
    for (plugin, e) in effects {
        match e {
            Effect::KvSet { key, value } => {
                let k = format!("plugin:{plugin}:kv:{key}");
                let v = value.map(|b| hex(&b));
                s.save("plugin-kv", move |r| r.set_world_state(&k, v.as_deref(), crate::store::now()));
            }
            Effect::DataSet { character, key, value } => {
                let k = format!("plugin:{plugin}:data:{character}:{key}");
                let v = value.and_then(|v| serde_json::to_string(&v).ok());
                s.save("plugin-data", move |r| r.set_world_state(&k, v.as_deref(), crate::store::now()));
            }
            _ => {}
        }
    }
}

/// `player-teleport` (cancellable; `to` modifiable). A plain `TpHold` without a
/// `TransitKindTag` is the landing of a Floo / dungeon trip, already gated as that trip.
/// Cancelling removes the hold: the player stays where they are (a cancelled respawn wakes where
/// they fell).
fn gate_teleport(
    on: On<Insert, crate::transit::TpHold>,
    host: Option<ResMut<PluginHost>>,
    mut q: Query<(&mut crate::transit::TpHold, Option<&crate::transit::TransitKindTag>, &PlayerId, &Position)>,
    mut commands: Commands,
) {
    let Some(mut host) = host else { return };
    if !host.wants(ev::EventKind::PlayerTeleport) {
        return;
    }
    let e = on.entity;
    let Ok((mut hold, Some(tag), pid, pos)) = q.get_mut(e) else { return };
    use shared::net::TransitKind as T;
    let cause = match tag.0 {
        T::Teleport => ev::TeleportCause::Teleport,
        T::Floo => ev::TeleportCause::Floo,
        T::Dungeon => ev::TeleportCause::Dungeon,
        T::Respawn => ev::TeleportCause::Respawn,
        T::Curfew => ev::TeleportCause::Curfew,
        // A fall guard rescue (collision dungeon-1): plugins saw it as a teleport before; the
        // plugin API has no cause of its own for it yet.
        T::Rescue => ev::TeleportCause::Teleport,
    };
    let t = ev::Teleport { player: pid.0, from: v3(pos.0 - Vec3::Y * FLOAT_HEIGHT), to: v3(hold.feet), cause };
    match host.gate(ev::Event::PlayerTeleport(t)) {
        Ok(ev::Event::PlayerTeleport(t)) => {
            let to = hub::from_v3(t.to);
            if to != hold.feet {
                hold.feet = to;
            }
        }
        Ok(_) => {}
        Err(why) => {
            info!("plugins: teleport of player {} cancelled{}", pid.0, why.map(|w| format!(" ({w})")).unwrap_or_default());
            commands.entity(e).try_remove::<(crate::transit::TpHold, crate::transit::TransitKindTag, crate::transit::TransitFrom)>();
        }
    }
}

/// A command line from a player (`sender`) or the console.
fn run_command(host: &mut PluginHost, sender: Option<u64>, line: &str) -> String {
    let mut words = shell_words(line.trim_start_matches('/'));
    if words.is_empty() {
        return String::new();
    }
    let name = words.remove(0).to_ascii_lowercase();
    if sender.is_some() && name == "help" {
        let h = host.hub();
        let chat = chat_commands().chain(game_commands()).filter(|(n, _)| !matches!(*n, "whisper" | "msg")).map(|(_, help)| help.to_string());
        let mine: Vec<String> = chat.chain(h.commands.iter().filter(|(n, c)| !n.contains(':') && c.spec.permission.as_deref().is_none_or(|p| sender.is_some_and(|s| h.has_permission(s, p)))).map(|(_, c)| format!("{} — {}", c.spec.usage, c.spec.description))).collect();
        return if mine.is_empty() { "no commands".into() } else { mine.join("\n") };
    }
    let reg = host.hub().commands.get(&name).cloned();
    let Some(reg) = reg else { return format!("unknown command /{name}") };
    if let (Some(s), Some(perm)) = (sender, reg.spec.permission.as_deref())
        && !host.hub().has_permission(s, perm)
    {
        return format!("/{name}: you don't have permission ({perm})");
    }
    if sender.is_none() && !reg.spec.console {
        return format!("/{name}: players only");
    }
    let Some(p) = host.plugin(&reg.plugin) else { return format!("/{name}: {} isn't running", reg.plugin) };
    let r = p.lock().unwrap_or_else(|e| e.into_inner()).on_command(sender, &reg.spec.name, &words);
    match r {
        Ok(Ok(s)) | Ok(Err(s)) => s.chars().take(2000).collect(),
        Err(e) => {
            warn!("plugins: {e}");
            format!("/{name}: the plugin failed")
        }
    }
}

/// Splits on whitespace, keeping "quoted strings" together.
fn shell_words(s: &str) -> Vec<String> {
    let (mut out, mut cur, mut q) = (vec![], String::new(), false);
    for c in s.chars() {
        match c {
            '"' => q = !q,
            c if c.is_whitespace() && !q => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out.truncate(32);
    out
}

/// Once a second: plugin time per tick vs the budget (a warning; the hard stop is the deadline).
fn account(host: &mut PluginHost) {
    let now = host.hub().now_s;
    let mut total = std::time::Duration::ZERO;
    let mut over = vec![];
    for p in &host.plugins {
        let Ok(g) = p.lock() else { continue };
        total += g.stats.window;
        let budget = std::time::Duration::from_micros(g.manifest.limits.tick_budget_us as u64 * 60);
        if g.stats.window > budget * 2 {
            over.push(format!("{} {:.1} ms/s", g.id(), g.stats.window.as_secs_f64() * 1000.0));
        }
    }
    let mut h = host.hub();
    if now - h.budget_at < 1.0 {
        return;
    }
    h.budget_at = now;
    drop(h);
    for p in &host.plugins {
        if let Ok(mut g) = p.lock() {
            g.stats.window = std::time::Duration::ZERO;
        }
    }
    if !over.is_empty() || total > std::time::Duration::from_micros(tuning::TOTAL_BUDGET_US.get() as u64 * 60) {
        warn!("plugins: over budget in the last second ({:.1} ms total): {}", total.as_secs_f64() * 1000.0, over.join(", "));
    }
}

// ---------------------------------------------------------------------------------------------
// Apply effects
// ---------------------------------------------------------------------------------------------

/// A plugin teleport of a body within its world (`host.teleport`): through `transit::begin`, from where it stood.
#[allow(clippy::too_many_arguments)]
pub(crate) fn teleport_body(commands: &mut Commands, e: Entity, pos: &mut Position, vel: &mut LinearVelocity, tf: &mut Transform, to: Vec3, yaw: f32, now: f32) {
    let from = pos.0 - Vec3::Y * (FLOAT_HEIGHT + 0.05);
    pos.0 = to + Vec3::Y * (FLOAT_HEIGHT + 0.05);
    tf.translation = pos.0;
    tf.rotation = Quat::from_rotation_y(yaw);
    vel.0 = Vec3::ZERO;
    crate::transit::begin(commands, e, to, shared::net::TransitKind::Teleport, now);
    commands.entity(e).insert(crate::transit::TransitFrom(from));
}

fn apply(
    mut commands: Commands,
    mut host: ResMut<PluginHost>,
    time: Res<Time>,
    store: Option<Res<crate::store::Store>>,
    assignments: Option<ResMut<crate::population::PluginAssignments>>,
    mut links: Query<(&mut ClientInfo, &mut MessageSender<PluginUi>, &mut MessageSender<ChatLine>, &mut MessageSender<ServerNotice>, &mut MessageSender<shared::inventory::InventorySync>), With<ClientOf>>,
    mut bodies: Query<(&mut Position, &mut LinearVelocity, &mut Transform)>,
    mut invs: Query<(&mut crate::inventory::Inventory, Option<&mut crate::persist::Persisted>)>,
    students: Query<&crate::school::Student>,
    mut jail: Option<ResMut<crate::dungeons::JailRequests>>,
    mut plugin_tps: Option<ResMut<crate::dungeons::PluginTeleports>>,
) {
    let mut assignments = assignments;
    let host = &mut *host;
    let (effects, snap) = {
        let mut h = host.hub();
        (std::mem::take(&mut h.effects), h.snap.clone())
    };
    let link_of = |id: u64| snap.player(id).map(|p| p.link);
    for (plugin, e) in effects {
        match e {
            Effect::Ui { to, msg } => {
                for id in to {
                    if let Some(l) = link_of(id)
                        && let Ok((_, mut tx, ..)) = links.get_mut(l)
                    {
                        tx.send::<ReliableChannel>(msg.clone());
                    }
                }
            }
            Effect::Chat { to, text } => {
                for id in to {
                    if let Some(l) = link_of(id)
                        && let Ok((_, _, mut tx, ..)) = links.get_mut(l)
                    {
                        tx.send::<ReliableChannel>(ChatLine { channel: ChatChannel::System, from: Some(plugin.clone()), text: text.clone(), system: false });
                    }
                }
            }
            Effect::Teleport { player, to, yaw } => {
                let Some(p) = snap.player(player) else { continue };
                // rc158: a player inside a dungeon: inside it or out to the Overland (`dungeons::plugin_teleports`).
                if p.dungeon.is_some()
                    && let Some(q) = plugin_tps.as_mut()
                {
                    q.0.push((p.entity, to, yaw, plugin.to_string()));
                    continue;
                }
                if let Ok((mut pos, mut vel, mut tf)) = bodies.get_mut(p.entity) {
                    teleport_body(&mut commands, p.entity, &mut pos, &mut vel, &mut tf, to, yaw, time.elapsed_secs());
                    info!("plugin {plugin}: teleported {} to ({:.1}, {:.1}, {:.1})", p.name, to.x, to.y, to.z);
                }
            }
            Effect::Kick { player, reason } => {
                let Some(l) = link_of(player) else { continue };
                if let Ok((mut info, _, _, mut notice, _)) = links.get_mut(l) {
                    notice.send::<ReliableChannel>(ServerNotice { text: reason.clone(), kicked: true });
                    info.kick_at = Some(time.elapsed_secs() + 0.5);
                    info!("plugin {plugin}: kicking {}: {reason}", snap.player(player).map_or("?", |p| p.name.as_str()));
                }
            }
            Effect::Gold { player, .. } | Effect::Give { player, .. } | Effect::Take { player, .. } => {
                let Some(p) = snap.player(player) else { continue };
                let Ok((mut inv, persisted)) = invs.get_mut(p.entity) else { continue };
                match &e {
                    Effect::Gold { delta, .. } => {
                        crate::economy::adjust(&mut inv, *delta, crate::economy::Reason::Plugin(plugin.to_string()));
                    }
                    Effect::Give { item, qty, .. } => inv.add(item, *qty),
                    Effect::Take { item, qty, .. } => {
                        inv.take(item, *qty);
                    }
                    _ => {}
                }
                if let Some(mut pp) = persisted {
                    pp.pending_reason = Some("plugin");
                }
                if let Ok((.., mut inv_tx)) = links.get_mut(p.link) {
                    inv_tx.send::<ReliableChannel>(inv.sync());
                }
            }
            Effect::AssignNpcs(batch) => {
                let Some(a) = assignments.as_mut() else { continue };
                for x in batch {
                    let v = crate::population::PluginAssignment { location: x.location, activity: x.activity.chars().take(64).collect(), kind: x.station_pref };
                    if a.0.get(&x.npc) != Some(&v) {
                        a.0.insert(x.npc, v);
                    }
                }
            }
            Effect::KvSet { key, value } => {
                if let Some(s) = &store {
                    let k = format!("plugin:{plugin}:kv:{key}");
                    let v = value.map(|b| hex(&b));
                    s.save("plugin-kv", move |r| r.set_world_state(&k, v.as_deref(), crate::store::now()));
                }
            }
            Effect::Jail { player, minutes, release } => {
                let Some(p) = snap.player(player) else { continue };
                match jail.as_mut() {
                    Some(j) => j.0.push(crate::dungeons::JailRequest { player: p.entity, minutes, release, by: format!("plugin {plugin}") }),
                    None => warn!("plugin {plugin}: jail request for {} dropped (no jail on this server)", p.name),
                }
            }
            Effect::DataSet { character, key, value } => {
                if let Some(s) = &store {
                    let k = format!("plugin:{plugin}:data:{character}:{key}");
                    let v = value.and_then(|v| serde_json::to_string(&v).ok());
                    s.save("plugin-data", move |r| r.set_world_state(&k, v.as_deref(), crate::store::now()));
                }
            }
        }
    }
    // Chat delivery (after `player.chat` handlers).
    let say_r2 = tuning::chat::SAY_RADIUS_M.get().powi(2);
    let admins_only_global = !tuning::chat::GLOBAL.get();
    for (pc, text) in std::mem::take(&mut host.chat_out) {
        let Some(from) = snap.player(pc.from) else { continue };
        let house_of = |p: &PlayerSnap| students.get(p.entity).ok().map(|s| s.house);
        let global_open = !admins_only_global || host.hub().has_permission(from.id, "openhl.chat.global");
        let recipients = chat_recipients(&pc, &snap, say_r2, house_of, global_open);
        // rc78: an account's chat never reaches those who ignore it (`crate::rp`).
        let recipients: Vec<&PlayerSnap> = recipients.into_iter().filter(|r| r.id == from.id || !crate::rp::ignored(r.character_id, from.character_id)).collect();
        info!("{}", chat_log_line(&pc, &from.name, from.character_id, &text, recipients.len()));
        for r in recipients {
            // The sender's own whisper echo names who it went to.
            let shown = match (pc.channel, r.id == from.id, pc.to.as_deref()) {
                (ChatChannel::Whisper, true, Some(to)) => format!("To {to}"),
                _ => from.name.clone(),
            };
            if pc.channel == ChatChannel::Whisper && r.id != from.id {
                host.last_whisper.insert(r.id, (from.id, from.name.clone()));
            }
            if let Ok((_, _, mut tx, ..)) = links.get_mut(r.link) {
                tx.send::<ReliableChannel>(crate::rp::styled(pc.channel, pc.style, &from.name, shown, &text));
            }
        }
    }
    // Command replies.
    for (link, text) in std::mem::take(&mut host.replies) {
        match link {
            Some(l) => {
                if let Ok((_, _, mut tx, ..)) = links.get_mut(l) {
                    // rc78: 40 (was 20): `/help` grew past 20 lines.
                    for line in text.lines().take(40) {
                        tx.send::<ReliableChannel>(ChatLine { channel: ChatChannel::System, from: None, text: line.to_owned(), system: true });
                    }
                }
            }
            None => println!("{text}"),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Console: /plugins, /plugin ..., plugin commands; hot reload
// ---------------------------------------------------------------------------------------------

fn console(mut host: ResMut<PluginHost>, mut lines: ResMut<PluginConsole>, mut next_watch: Local<f64>) {
    let host = &mut *host;
    for line in std::mem::take(&mut lines.0) {
        let w: Vec<&str> = line.split_whitespace().collect();
        match w.first().copied() {
            Some("/plugins") => println!("{}", host.list()),
            Some("/plugin") => {
                let out = match (w.get(1).copied(), w.get(2).copied()) {
                    (Some("reload"), Some(id)) => host.reload(id),
                    (Some("disable"), Some(id)) => match host.plugin(id) {
                        Some(p) => {
                            if let Ok(mut g) = p.lock() {
                                g.on_disable("stop");
                            }
                            host.forget(id);
                            format!("{id} disabled")
                        }
                        None => format!("no plugin {id}"),
                    },
                    (Some("enable"), Some(id)) => {
                        let alive = host.plugin(id).is_some_and(|p| p.lock().is_ok_and(|g| g.alive()));
                        if alive { format!("{id} is already enabled") } else { host.reload(id) }
                    }
                    (Some("info"), Some(id)) => host.info(id),
                    (Some("timings"), _) => host.timings(),
                    _ => "usage: /plugins | /plugin enable|disable|reload|info <id> | /plugin timings".into(),
                };
                println!("{out}");
            }
            Some(_) => {
                // Not a core command: a plugin's (console sender).
                let out = run_command(host, None, &line);
                println!("{out}");
            }
            None => {}
        }
    }
    // Hot reload (`plugins.watch`).
    let now = host.hub().now_s;
    if tuning::WATCH.get() && now >= *next_watch {
        *next_watch = now + 1.0;
        let changed: Vec<String> = host
            .plugins
            .iter()
            .filter_map(|p| {
                let g = p.lock().ok()?;
                let m = std::fs::metadata(g.dir.join(&g.manifest.plugin.entry)).and_then(|m| m.modified()).ok()?;
                (host.mtimes.get(g.id()) != Some(&m)).then(|| g.id().to_owned())
            })
            .collect();
        for id in changed {
            info!("plugins: {} changed on disk: {}", id, host.reload(&id));
        }
    }
}

impl PluginHost {
    fn list(&self) -> String {
        let mut out = format!("{} plugin(s) from {}:", self.plugins.len(), self.cfg.dir.display());
        for p in &self.plugins {
            let Ok(g) = p.lock() else { continue };
            let avg = if g.stats.calls > 0 { g.stats.total.as_secs_f64() * 1e6 / g.stats.calls as f64 } else { 0.0 };
            out.push_str(&format!(
                "\n  {:<22} {:<8} {:?}  calls {}  avg {:.0} us  max {:.2} ms  traps {}",
                g.id(),
                g.manifest.plugin.version,
                g.state,
                g.stats.calls,
                avg,
                g.stats.max.as_secs_f64() * 1000.0,
                g.stats.traps
            ));
        }
        out
    }

    fn info(&self, id: &str) -> String {
        let Some(p) = self.plugin(id) else { return format!("no plugin {id}") };
        let Ok(g) = p.lock() else { return "busy".into() };
        let h = self.hub();
        let subs: Vec<String> = h.subs.iter().filter(|s| s.plugin == id).map(|s| format!("{:?}@{:?}", s.kind, s.prio)).collect();
        let cmds: Vec<String> = h.commands.iter().filter(|(n, c)| c.plugin == id && !n.contains(':')).map(|(n, _)| format!("/{n}")).collect();
        let zones: Vec<String> = h.zones.values().filter(|z| z.plugin == id).map(|z| z.zone.id.clone()).collect();
        format!(
            "{} {} ({:?}) — {}\n  dir {}\n  capabilities: {}\n  subscriptions: {}\n  commands: {}\n  zones: {}\n  timers: {}\n  last error: {}",
            g.manifest.plugin.name,
            g.manifest.plugin.version,
            g.state,
            g.manifest.plugin.description,
            g.dir.display(),
            g.manifest.permissions.capabilities.join(", "),
            subs.join(", "),
            cmds.join(" "),
            zones.join(", "),
            h.timers.iter().filter(|t| t.plugin == id).count(),
            g.last_error.as_deref().unwrap_or("-")
        )
    }

    fn timings(&self) -> String {
        let mut rows: Vec<(String, f64, u64, f64)> = self
            .plugins
            .iter()
            .filter_map(|p| p.lock().ok().map(|g| (g.id().to_owned(), g.stats.total.as_secs_f64() * 1000.0, g.stats.calls, g.stats.max.as_secs_f64() * 1000.0)))
            .collect();
        rows.sort_by(|a, b| b.1.total_cmp(&a.1));
        let mut out = String::from("plugin timings since start (total ms, calls, max ms):");
        for (id, t, c, m) in rows {
            out.push_str(&format!("\n  {id:<22} {t:>10.2} {c:>10} {m:>8.2}"));
        }
        out
    }
}

/// The plugin folder: `--plugins <dir>`, else `plugins/` next to the server exe, else
/// `<OpenHL home>/server/plugins`.
pub fn default_dir() -> PathBuf {
    if let Some(d) = std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.join("plugins"))).filter(|d| d.is_dir()) {
        return d;
    }
    shared::paths::openhl_home().map(|h| h.join("server").join("plugins")).unwrap_or_else(|| PathBuf::from("plugins"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Content packs (docs/design/content-packs.md §5.2): one linker carries `openhl:plugin@0.1.0`
    /// and `openhl:packs/packs`, so a `plugin-packs` component (the `pack-demo` sample) links, and
    /// its calls reach the pack queue resolved to pack indices. Needs the built sample
    /// (`OPENHL_TEST_PACK_DEMO_WASM`, default `plugins/pack-demo/target/wasm32-wasip2/release/pack_demo.wasm`);
    /// skips without it.
    #[test]
    fn a_packs_plugin_links_both_packages() {
        let wasm = std::env::var_os("OPENHL_TEST_PACK_DEMO_WASM").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugins/pack-demo/target/wasm32-wasip2/release/pack_demo.wasm"));
        if !wasm.is_file() {
            eprintln!("{} missing (cargo build --manifest-path plugins/pack-demo/Cargo.toml --target wasm32-wasip2 --release); skipping", wasm.display());
            return;
        }
        let root = crate::packs::tests::temp_dir("plugin");
        let pack = Arc::new(crate::packs::scan(&crate::packs::tests::write_sample(&root, "test"), None).pack.expect("sample pack"));
        let dir = root.join("pack-demo");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::copy(&wasm, dir.join("plugin.wasm")).unwrap();
        let manifest_src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugins/pack-demo/plugin.toml");
        let found = manifest::Found::new(dir, manifest::Manifest::parse(&std::fs::read_to_string(manifest_src).unwrap()).unwrap());
        let rt = Runtime::new(HostConfig { call_deadline_ms: 2000, ..default() }).unwrap();
        let hub = Arc::new(Mutex::new(Hub::default()));
        let queue = crate::packs::PackQueue::default();
        {
            let mut h = hub.lock().unwrap();
            h.pack = Some((pack.clone(), queue.clone()));
            h.snap.players.push(hub::PlayerSnap {
                id: 7,
                entity: Entity::PLACEHOLDER,
                link: Entity::PLACEHOLDER,
                name: "Ada".into(),
                character_id: 1,
                pos: Vec3::new(1.0, 2.0, 3.0),
                region: None,
                dungeon: None,
                health: 100.0,
                max_health: 100.0,
                house: None,
                bot: false,
                gold: None,
                group: 0,
                wallet: None,
            });
        }
        let ctx = Ctx::new("pack-demo".into(), found.manifest.permissions.capabilities.clone(), Grant::AllRequested, hub.clone(), Arc::default(), None, None);
        let mut p = Loaded::instantiate(&rt, &found, ctx).expect("a plugin-packs component links against both packages");
        p.on_load().unwrap();
        hub.lock().unwrap().running = true;
        p.on_enable().unwrap();
        let reply = p.on_command(Some(7), "packdemo", &[]).unwrap();
        assert!(reply.is_ok(), "{reply:?}");
        let ops = queue.ops.lock().unwrap().clone();
        let bell = pack.index("bell", packs::Kind::Sound).unwrap();
        let model = pack.index("props/crate", packs::Kind::Model).unwrap();
        assert!(ops.iter().any(|o| matches!(o, crate::packs::Op::Audio { to, msg: shared::packs::PackAudio::Play { sound, .. } } if *to == vec![7] && *sound == bell)), "{ops:?}");
        assert!(ops.iter().any(|o| matches!(o, crate::packs::Op::Spawn { spec, owner: Some(own), .. } if spec.model == model && own == "pack-demo")), "{ops:?}");
        // Disabling the plugin removes its props.
        host_forget_props(&hub, "pack-demo");
        assert!(queue.ops.lock().unwrap().iter().any(|o| matches!(o, crate::packs::Op::RemoveOwned { owner } if owner == "pack-demo")));
    }

    /// docs/design/login.md "Game servers": a plugin with `player.wallet` reads a player's verified wallet
    /// address through the frozen `data-get` under the reserved key; without the capability, for a player
    /// with no wallet, or for an unknown player it reads nothing; no plugin can write the key.
    #[test]
    fn a_plugin_reads_the_wallet_address_with_its_capability() {
        use plugin_host::wit_host::Host as _;
        const ADDR: &str = "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed";
        let hub = Arc::new(Mutex::new(Hub::default()));
        {
            let mut h = hub.lock().unwrap();
            let snap = |id: u64, wallet: Option<&str>| hub::PlayerSnap {
                id,
                entity: Entity::PLACEHOLDER,
                link: Entity::PLACEHOLDER,
                name: format!("P{id}"),
                character_id: id as i64,
                pos: Vec3::ZERO,
                region: None,
                dungeon: None,
                health: 100.0,
                max_health: 100.0,
                house: None,
                bot: false,
                gold: None,
                group: 0,
                wallet: wallet.map(str::to_owned),
            };
            h.snap.players.push(snap(7, Some(ADDR)));
            h.snap.players.push(snap(8, None));
        }
        let key = crate::auth::wallet::DATA_KEY.to_owned();
        let mut paid = Ctx::new("rewards".into(), vec!["player.wallet".into()], Grant::AllRequested, hub.clone(), Arc::default(), None, None);
        assert!(matches!(paid.data_get(7, key.clone()), Some(wt::PropValue::S(a)) if a == ADDR));
        assert!(paid.data_get(8, key.clone()).is_none(), "a player with no wallet");
        assert!(paid.data_get(99, key.clone()).is_none(), "nobody");
        assert!(paid.data_set(7, key.clone(), Some(wt::PropValue::S("0x0000000000000000000000000000000000000000".into()))).is_err(), "read-only");
        assert!(paid.data_set(7, "openhl:anything".into(), None).is_err());
        assert!(matches!(paid.data_get(7, key.clone()), Some(wt::PropValue::S(a)) if a == ADDR), "unchanged");
        let mut other = Ctx::new("chat".into(), vec!["chat.send".into()], Grant::AllRequested, hub.clone(), Arc::default(), None, None);
        assert!(other.data_get(7, key.clone()).is_none(), "not without the capability");
        let mut denied = Ctx::new("rewards".into(), vec!["player.wallet".into()], Grant::List(Default::default()), hub.clone(), Arc::default(), None, None);
        assert!(denied.data_get(7, key).is_none(), "requested but not granted");
        assert!(manifest::CAPABILITIES.contains(&crate::auth::wallet::CAPABILITY));
        // A plugin's own keys work as before.
        paid.data_set(7, "seen".into(), Some(wt::PropValue::I(3))).unwrap();
        assert!(matches!(paid.data_get(7, "seen".into()), Some(wt::PropValue::I(3))));
    }

    /// What `Host::forget` does for packs (the host itself needs a Bevy app).
    fn host_forget_props(hub: &Arc<Mutex<Hub>>, id: &str) {
        let mut h = hub.lock().unwrap();
        h.pack_props.retain(|_, p| p != id);
        if let Some((_, q)) = &h.pack {
            q.push(crate::packs::Op::RemoveOwned { owner: id.to_owned() });
        }
    }

    /// Whispers and study-group lines reach the log without their text or recipient; public lines keep both.
    #[test]
    fn private_chat_text_never_reaches_the_log() {
        let pc = |channel, to: Option<&str>| PendingChat { from: 1, channel, to: to.map(str::to_owned), to_id: None, style: crate::rp::Style::Plain };
        for ch in [ChatChannel::Whisper, ChatChannel::Group] {
            let l = chat_log_line(&pc(ch, Some("Bea")), "Ada", 7, "meet me at the bridge", 2);
            assert!(!l.contains("bridge") && !l.contains("Bea") && !l.contains("Ada") && l.contains("character 7"), "{l}");
        }
        for ch in [ChatChannel::Say, ChatChannel::House, ChatChannel::Global] {
            let l = chat_log_line(&pc(ch, None), "Ada", 7, "hello all", 3);
            assert!(l.contains("Ada: hello all") && l.contains("3 recipient(s)"), "{l}");
        }
    }

    #[test]
    fn words_and_hex() {
        assert_eq!(shell_words("safezone add \"Great Hall\" 30"), vec!["safezone", "add", "Great Hall", "30"]);
        assert_eq!(unhex(&hex(&[0, 1, 254, 255])), Some(vec![0, 1, 254, 255]));
        assert_eq!(unhex("abc"), None);
    }

    #[test]
    fn storage_rows_load() {
        let mut h = Hub::default();
        load_storage(
            &mut h,
            vec![
                ("plugin:p:kv:zones".into(), hex(b"hi")),
                ("plugin:p:data:42:kos".into(), serde_json::to_string(&PropValue::Int(3)).unwrap()),
                ("react:abc".into(), "gone".into()),
            ],
        );
        assert_eq!(h.kv["p"]["zones"], b"hi");
        assert_eq!(h.data[&("p".into(), 42)]["kos"], PropValue::Int(3));
    }

    /// NPC-scheduling pilot parity (docs/design/plugins.md §18.3): for every minute of a game week,
    /// the `openhl-schedules` plugin assigns every character exactly where the built-in scheduler
    /// puts them. Local only (needs the player's game DB and the built plugin):
    /// `OPENHL_TEST_GAMEDB=<PhoenixGameData.sqlite>` (default: the newest in the OpenHL cache) and
    /// `OPENHL_TEST_SCHEDULES_WASM` (default: the wasm32-wasip2 release build in target/agents).
    /// Skips (with a message) where either is missing (NPC alive round 2: un-ignored, the port
    /// caught up with the 2026-10-30 scheduler).
    #[test]
    fn schedules_plugin_parity() {
        let db = std::env::var_os("OPENHL_TEST_GAMEDB").map(PathBuf::from).or_else(|| {
            let cache = shared::paths::openhl_home()?.join("cache");
            std::fs::read_dir(cache).ok()?.flatten().map(|e| e.path().join("PhoenixGameData.sqlite")).filter(|p| p.is_file()).max_by_key(|p| p.metadata().and_then(|m| m.modified()).ok())
        });
        let Some(db) = db else {
            eprintln!("no game DB; skipping");
            return;
        };
        let wasm = std::env::var_os("OPENHL_TEST_SCHEDULES_WASM").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/agents/wasm32-wasip2/release/openhl_schedules.wasm"));
        if !wasm.is_file() {
            eprintln!("{} missing (build the plugins: cargo build --manifest-path plugins/Cargo.toml -p openhl-schedules --target wasm32-wasip2 --release); skipping", wasm.display());
            return;
        }
        // A throwaway plugin folder (scratch, never the real plugins dir).
        let dir = shared::paths::openhl_home().unwrap().join("scratch").join("plugin-parity").join("openhl-schedules");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::copy(&wasm, dir.join("plugin.wasm")).unwrap();
        let manifest_src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugins/openhl-schedules/plugin.toml");
        let found = manifest::Found::new(dir.clone(), manifest::Manifest::parse(&std::fs::read_to_string(manifest_src).unwrap()).unwrap());
        crate::props_cfg::register_all();
        // rc183: the port predates HL's roster rule (`OPENHL_NPC_HL_ROSTER`); it mirrors the scheduler without it.
        let pop = crate::population::Population::load_roster(&db, [354430.0, -443246.0, -83000.0], 40, 0, false).unwrap();

        let rt = Runtime::new(HostConfig { call_deadline_ms: 2000, ..default() }).unwrap();
        let hub = Arc::new(Mutex::new(Hub::default()));
        let ctx = Ctx::new("openhl-schedules".into(), found.manifest.permissions.capabilities.clone(), Grant::AllRequested, hub.clone(), Arc::default(), None, Some(db));
        let mut p = Loaded::instantiate(&rt, &found, ctx).unwrap();
        p.on_load().unwrap();
        hub.lock().unwrap().running = true;
        p.on_enable().unwrap();
        let mut got: HashMap<String, Option<(String, String)>> = HashMap::new();
        let drain = |hub: &Arc<Mutex<Hub>>, got: &mut HashMap<String, Option<(String, String)>>| {
            for (_, e) in std::mem::take(&mut hub.lock().unwrap().effects) {
                if let Effect::AssignNpcs(b) = e {
                    for a in b {
                        got.insert(a.npc, a.location.map(|l| (l, a.activity)));
                    }
                }
            }
        };
        drain(&hub, &mut got);
        let (mut mismatches, mut checked) = (0, 0usize);
        for day in 0..7u8 {
            for m in 0..1440u16 {
                let hhmm = m / 60 * 100 + m % 60;
                let d = ev::Delivery { sub: 1, cancelled: false, ev: ev::Event::WorldMinute(ev::Minute { day: day as u32, weekday: day, hhmm }) };
                p.on_event(&d).unwrap();
                drain(&hub, &mut got);
                for (id, want) in pop.native_answers(day, hhmm) {
                    checked += 1;
                    let have = got.get(&id).cloned().unwrap_or(None);
                    if have != want {
                        mismatches += 1;
                        if mismatches <= 20 {
                            eprintln!("day {day} {hhmm:04}: {id}: native {want:?}, plugin {have:?}");
                        }
                    }
                }
            }
        }
        eprintln!("schedules parity: {checked} answers over a week, {mismatches} mismatches");
        assert!(checked > 0);
        assert_eq!(mismatches, 0, "plugin and built-in scheduler disagree");
    }

    /// Every system of this module initialises in a bare World (no conflicting borrows: B0001).
    #[test]
    fn systems_initialise() {
        let mut world = World::new();
        let mut a = IntoSystem::into_system(snapshot);
        a.initialize(&mut world);
        let mut b = IntoSystem::into_system(collect);
        b.initialize(&mut world);
        let mut c = IntoSystem::into_system(dispatch);
        c.initialize(&mut world);
        let mut d = IntoSystem::into_system(apply);
        d.initialize(&mut world);
        let mut e = IntoSystem::into_system(console);
        e.initialize(&mut world);
        let mut g = IntoSystem::into_system(hit_gate);
        g.initialize(&mut world);
        let mut s = IntoSystem::into_system(stopping);
        s.initialize(&mut world);
    }

    /// ui-18 regression: a fresh link has senders but no receivers yet (lightyear inserts a
    /// receiver on the first message of its type); `collect`'s link query must still match it.
    #[test]
    fn collect_matches_links_without_receivers() {
        let mut world = World::new();
        world.spawn((ClientOf, ClientInfo::default(), MessageSender::<ChatCompletions>::default()));
        let mut q = world.query_filtered::<
            (Entity, &ClientInfo, Option<&mut MessageReceiver<ChatSend>>, Option<&mut MessageReceiver<UiEvent>>, Option<&mut MessageReceiver<ChatComplete>>, &mut MessageSender<ChatCompletions>),
            With<ClientOf>,
        >();
        assert_eq!(q.iter_mut(&mut world).count(), 1);
    }

    fn bare_host() -> PluginHost {
        PluginHost {
            rt: None,
            plugins: vec![],
            hub: Arc::default(),
            peers: Arc::default(),
            cfg: PluginsConfig { dir: PathBuf::new(), state: PathBuf::new(), toml: Default::default(), gamedb: None, load: false },
            world: None,
            pending: vec![],
            commands: vec![],
            chat_out: vec![],
            replies: vec![],
            last_whisper: HashMap::new(),
            mtimes: HashMap::new(),
        }
    }

    /// rc151: `--no-plugins` (`load` false) still builds the host, so chat and `/stuck` are handled: no runtime,
    /// nothing loaded from the plugin folder (one that holds a plugin folder), and server.toml's admins apply.
    #[test]
    fn no_plugins_keeps_the_chat_host() {
        assert!(host_without_plugins(), "on by default");
        let dir = std::env::temp_dir().join(format!("openhl-rc151-noplugins-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("some_plugin")).unwrap();
        std::fs::write(dir.join("some_plugin").join("plugin.toml"), "id = \"some_plugin\"\nversion = \"1.0.0\"\n").unwrap();
        let table: toml::Table = toml::from_str("[permissions]\nadmins = [\"Ava\"]\n").unwrap();
        let mut app = App::new();
        app.add_plugins(PluginsPlugin(PluginsConfig { dir: dir.clone(), state: dir.join("state"), toml: crate::props_cfg::ServerToml { path: None, table }, gamedb: None, load: false }));
        let host = app.world().resource::<PluginHost>();
        assert!(host.rt.is_none() && host.plugins.is_empty());
        assert!(host.hub().admins.contains("ava"));
        assert!(!dir.join("state").join(".cache").exists(), "no runtime cache made");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Gates: no subscriber (or a subscriber whose plugin is gone) lets the event through
    /// unchanged; `notify` drops unsubscribed events.
    #[test]
    fn gates_pass_without_handlers() {
        let mut host = bare_host();
        let buy = || ev::Event::VendorBuy(ev::VendorTrade { player: 7, vendor: "v".into(), item: "i".into(), qty: 2, unit_price: 5 });
        assert!(!host.wants(ev::EventKind::VendorBuy));
        assert!(matches!(host.gate(buy()), Ok(ev::Event::VendorBuy(t)) if t.qty == 2 && t.unit_price == 5));
        assert!(gate(None, buy()).is_ok());
        host.notify(ev::Event::NpcActivityChange(ev::NpcActivity { npc: "n".into(), location: None, activity: "a".into() }));
        assert!(host.pending.is_empty());
        host.hub().subs.push(hub::Sub { id: 1, plugin: "gone".into(), kind: ev::EventKind::VendorBuy, prio: wt::Priority::Normal, ignore_cancelled: false, filter: None });
        assert!(host.wants(ev::EventKind::VendorBuy));
        assert!(host.gate(buy()).is_ok());
    }

    /// Mutations are clamped; a cancel's reason survives to the gate.
    #[test]
    fn event_mutations_clamped() {
        let mut e = ev::Event::VendorSell(ev::VendorTrade { player: 1, vendor: "v".into(), item: "i".into(), qty: 1, unit_price: 1 });
        apply_mut(&mut e, ev::EventMut::VendorSell(ev::VendorTradeMut { qty: Some(u32::MAX), unit_price: Some(3) }));
        assert!(matches!(e, ev::Event::VendorSell(ref t) if t.qty == 10_000 && t.unit_price == 3));
        let mut t = ev::Event::PlayerTeleport(ev::Teleport { player: 1, from: v3(Vec3::ZERO), to: v3(Vec3::ONE), cause: ev::TeleportCause::Teleport });
        apply_mut(&mut t, ev::EventMut::PlayerTeleport(ev::TeleportMut { to: Some(v3(Vec3::splat(f32::NAN))) }));
        assert!(matches!(t, ev::Event::PlayerTeleport(ref x) if x.to.x == 1.0));
        apply_mut(&mut t, ev::EventMut::PlayerTeleport(ev::TeleportMut { to: Some(v3(Vec3::new(5.0, 2.0, 3.0))) }));
        assert!(matches!(t, ev::Event::PlayerTeleport(ref x) if x.to.x == 5.0));
    }

    /// The `player-teleport` observer initialises and leaves a hold alone with a host that has
    /// no live handler.
    #[test]
    fn teleport_gate_observer() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_observer(gate_teleport);
        app.insert_resource(bare_host());
        app.world_mut().resource_mut::<PluginHost>().hub().subs.push(hub::Sub {
            id: 1,
            plugin: "gone".into(),
            kind: ev::EventKind::PlayerTeleport,
            prio: wt::Priority::Normal,
            ignore_cancelled: false,
            filter: None,
        });
        let p = app
            .world_mut()
            .spawn((PlayerId(3), Position(Vec3::ZERO), crate::transit::TpHold { feet: Vec3::new(1.0, 0.0, 1.0), since: 0.0 }, crate::transit::TransitKindTag(shared::net::TransitKind::Teleport)))
            .id();
        app.update();
        assert_eq!(app.world().get::<crate::transit::TpHold>(p).map(|h| h.feet), Some(Vec3::new(1.0, 0.0, 1.0)));
    }

    // ---- chat channels: /w /r /h /g ----

    fn chat_snap() -> Snapshot {
        let p = |id: u64, name: &str, house: Option<wt::House>, x: f32| PlayerSnap {
            id,
            entity: Entity::PLACEHOLDER,
            link: Entity::PLACEHOLDER,
            name: name.into(),
            character_id: id as i64,
            pos: Vec3::new(x, 0.0, 0.0),
            region: None,
            dungeon: None,
            health: 100.0,
            max_health: 100.0,
            house,
            bot: false,
            gold: None,
            group: if id <= 2 { 9 } else { 0 },
            wallet: None,
        };
        Snapshot {
            players: vec![
                p(1, "Ben", Some(wt::House::Gryffindor), 0.0),
                p(2, "Bella", Some(wt::House::Slytherin), 5000.0),
                p(3, "Cora", Some(wt::House::Gryffindor), 9000.0),
                p(4, "Dan", None, 1.0),
            ],
            ..default()
        }
    }

    fn ids(v: Vec<&PlayerSnap>) -> Vec<u64> {
        let mut v: Vec<u64> = v.into_iter().map(|p| p.id).collect();
        v.sort();
        v
    }

    fn chat_run(line: &str, me: u64, last: &HashMap<u64, (u64, String)>, global: bool) -> Option<Result<(PendingChat, String), String>> {
        let snap = chat_snap();
        let me = snap.player(me).unwrap().clone();
        chat_command(line, &me, &snap, last, || global)
    }

    fn recipients(pc: &PendingChat) -> Vec<u64> {
        let snap = chat_snap();
        ids(chat_recipients(pc, &snap, 30.0f32.powi(2), |p| p.house, true))
    }

    /// `/w` resolves names case-insensitively (exact, else unique prefix) and reaches only the
    /// target and the sender; `/whisper` and `/msg` are the same command.
    #[test]
    fn whisper_reaches_target_and_sender_only() {
        let none = HashMap::new();
        for line in ["/w cora hi there", "/whisper CORA hi there", "/msg co hi there", "/W Cora   hi there"] {
            let (pc, text) = chat_run(line, 1, &none, true).unwrap().unwrap();
            assert_eq!((pc.channel, pc.to.as_deref(), pc.to_id, text.as_str()), (ChatChannel::Whisper, Some("Cora"), Some(3), "hi there"), "{line}");
            assert_eq!(recipients(&pc), vec![1, 3], "{line}");
        }
        // An exact name wins over a longer name it prefixes ("Ben" vs "Bella" is a prefix clash
        // only for "be").
        let (pc, _) = chat_run("/w ben yo", 3, &none, true).unwrap().unwrap();
        assert_eq!(pc.to_id, Some(1));
    }

    #[test]
    fn whisper_errors() {
        let none = HashMap::new();
        let err = |line: &str| chat_run(line, 1, &none, true).unwrap().unwrap_err();
        assert!(err("/w").starts_with("Usage: /w <name>"));
        assert!(err("/msg").starts_with("Usage: /msg <name>"));
        assert!(err("/w zed hello").contains("No player named \"zed\""));
        assert!(err("/w cora").starts_with("Usage: /w Cora <message>"));
        assert_eq!(err("/w ben hi"), "You can't whisper yourself.");
        // Ambiguous prefix: "b" is Ben and Bella (seen from Cora).
        let amb = chat_run("/w b hi", 3, &none, true).unwrap().unwrap_err();
        assert!(amb.contains("matches 2 players") && amb.contains("Ben") && amb.contains("Bella"), "{amb}");
    }

    /// `/r` replies to whoever last whispered you, while they are online.
    #[test]
    fn reply_targets_last_whisperer() {
        let mut last = HashMap::new();
        assert_eq!(chat_run("/r hey", 3, &last, true).unwrap().unwrap_err(), "Nobody has whispered you yet.");
        last.insert(3, (1, "Ben".to_string()));
        let (pc, text) = chat_run("/r hey back", 3, &last, true).unwrap().unwrap();
        assert_eq!((pc.channel, pc.to_id, text.as_str()), (ChatChannel::Whisper, Some(1), "hey back"));
        assert_eq!(recipients(&pc), vec![1, 3]);
        assert_eq!(chat_run("/r", 3, &last, true).unwrap().unwrap_err(), "Usage: /r <message>");
        last.insert(3, (99, "Gone".to_string()));
        assert_eq!(chat_run("/r hey", 3, &last, true).unwrap().unwrap_err(), "Gone is offline.");
    }

    /// `/h` reaches the same house only (any distance); no house = an error.
    #[test]
    fn house_reaches_same_house_only() {
        let none = HashMap::new();
        let (pc, text) = chat_run("/h meet at the common room", 1, &none, true).unwrap().unwrap();
        assert_eq!((pc.channel, text.as_str()), (ChatChannel::House, "meet at the common room"));
        assert_eq!(recipients(&pc), vec![1, 3]);
        assert!(chat_run("/h hi", 4, &none, true).unwrap().unwrap_err().contains("sorted into a house"));
        assert_eq!(chat_run("/h", 1, &none, true).unwrap().unwrap_err(), "Usage: /h <message>");
    }

    /// rc78: `/me`, `/looc`, `/roll` go out on say (its range), `/ooc` on global (its rules); each keeps its style.
    #[test]
    fn roleplay_lines_route_like_their_channels() {
        if !crate::rp::enabled() {
            return;
        }
        let none = HashMap::new();
        let (pc, text) = chat_run("/me waves.", 1, &none, true).unwrap().unwrap();
        assert_eq!((pc.channel, pc.style, text.as_str()), (ChatChannel::Say, crate::rp::Style::Me, "waves."));
        assert_eq!(recipients(&pc), recipients(&chat_run("/looc hi", 1, &none, true).unwrap().unwrap().0), "say range");
        let (pc, text) = chat_run("/roll 3d4", 1, &none, true).unwrap().unwrap();
        assert_eq!((pc.channel, pc.style), (ChatChannel::Say, crate::rp::Style::Roll));
        assert!(text.starts_with("3d4: "), "{text}");
        let (pc, _) = chat_run("/ooc brb", 1, &none, true).unwrap().unwrap();
        assert_eq!((pc.channel, pc.style), (ChatChannel::Global, crate::rp::Style::Ooc));
        assert_eq!(chat_run("/ooc brb", 1, &none, false).unwrap().unwrap_err(), "Global chat is closed on this server.");
        assert_eq!(chat_run("/me", 1, &none, true).unwrap().unwrap_err(), "Usage: /me <action>");
        assert!(chat_run("/roll 0d6", 1, &none, true).unwrap().unwrap_err().starts_with("Usage: /roll"));
        assert!(chat_run("/bio hi", 1, &none, true).is_none(), "/bio is a command, not a chat line");
    }

    /// Social pass: `/p` reaches the sender's study group only (players 1 and 2 share group 9); no
    /// group = an error.
    #[test]
    fn group_reaches_the_study_group_only() {
        let none = HashMap::new();
        let (pc, text) = chat_run("/p meet at the Viaduct", 1, &none, true).unwrap().unwrap();
        assert_eq!((pc.channel, text.as_str()), (ChatChannel::Group, "meet at the Viaduct"));
        assert_eq!(recipients(&pc), vec![1, 2]);
        assert!(chat_run("/p hi", 3, &none, true).unwrap().unwrap_err().contains("aren't in a study group"));
        assert_eq!(chat_run("/p", 1, &none, true).unwrap().unwrap_err(), "Usage: /p <message>");
    }

    /// `/g` reaches everyone (when open); closed = an error for the sender, and a closed line that
    /// still arrives (client `ChatSend`) only echoes back.
    #[test]
    fn global_reaches_all() {
        let none = HashMap::new();
        let (pc, _) = chat_run("/g anyone up for a duel", 2, &none, true).unwrap().unwrap();
        assert_eq!(pc.channel, ChatChannel::Global);
        assert_eq!(recipients(&pc), vec![1, 2, 3, 4]);
        assert_eq!(chat_run("/g hi", 2, &none, false).unwrap().unwrap_err(), "Global chat is closed on this server.");
        let snap = chat_snap();
        assert_eq!(ids(chat_recipients(&pc, &snap, 900.0, |p| p.house, false)), vec![2]);
        // Say stays local.
        let say = PendingChat { from: 1, channel: ChatChannel::Say, to: None, to_id: None, style: crate::rp::Style::Plain };
        assert_eq!(recipients(&say), vec![1, 4]);
    }

    /// Other slash lines stay commands; plain text isn't a chat command.
    #[test]
    fn non_chat_commands_pass_through() {
        let none = HashMap::new();
        for line in ["/help", "/list", "/warp home", "/hp", "/reply hi", "hello"] {
            assert!(chat_run(line, 1, &none, true).is_none(), "{line}");
        }
    }

    /// The routed line goes through the `player.chat` path: with no handler it isn't cancelled
    /// and reaches `chat_out` with its channel and target.
    #[test]
    fn chat_commands_go_through_player_chat_events() {
        let mut host = bare_host();
        let (pc, text) = chat_run("/w cora psst", 1, &HashMap::new(), true).unwrap().unwrap();
        let e = ev::Event::PlayerChat(ev::Chat { player: 1, channel: format!("{:?}", pc.channel).to_ascii_lowercase(), text: text.clone() });
        assert!(matches!(&e, ev::Event::PlayerChat(c) if c.channel == "whisper"));
        run_events(&mut host, vec![(e, Some(pc))]);
        assert_eq!(host.chat_out.len(), 1);
        let (out, t) = &host.chat_out[0];
        assert_eq!((out.channel, out.to_id, t.as_str()), (ChatChannel::Whisper, Some(3), "psst"));
    }

    /// rc77: the console's `/chatas` queue (the chat loop drains it per link).
    #[test]
    fn chat_as_queues_lines() {
        assert!(push_chat_as("Ada").is_err() && push_chat_as("Ada   ").is_err());
        push_chat_as("Ada hello there").unwrap();
        push_chat_as("Bea /mute Ada 5").unwrap();
        let q = take_chat_as();
        assert!(q.contains(&("Ada".into(), "hello there".into())) && q.contains(&("Bea".into(), "/mute Ada 5".into())));
    }

    /// Tab completion and `/help` know the chat commands, and plugins can't take their names.
    #[test]
    fn chat_commands_are_core() {
        for (n, _) in CHAT_COMMANDS {
            assert!(CORE_COMMANDS.contains(n), "{n}");
        }
        let mut host = bare_host();
        let help = run_command(&mut host, Some(1), "/help");
        assert!(help.contains("/w <name> <message>") && help.contains("/r <message>") && help.contains("/h <message>") && help.contains("/g <message>"), "{help}");
        // Guidance pass: every economy and loop command has its line.
        for cmd in ["/trade ", "/owl ", "/ex ", "/deliver ", "/fence ", "/craft ", "/project ", "/stall "] {
            assert!(help.lines().any(|l| l.starts_with(cmd)), "{cmd} missing from /help:\n{help}");
        }
        // rc76 (A5): the Room's commands only while the Room is open.
        for cmd in ["/room ", "/loom ", "/decor "] {
            // rc124: `/room`'s beast line stays while keepers care for their beasts outside the Room.
            let want = shared::ror::enabled()
                || (cmd == "/room " && (crate::vivarium::care_outside_room() || crate::plots::refiner_outside_room() || crate::plots::composter_outside_room()))
                || (cmd == "/loom " && crate::economy::loom::enabled() && crate::economy::loom::outside_room());
            assert_eq!(help.lines().any(|l| l.starts_with(cmd)), want, "{cmd} in /help with the Room open: {}", shared::ror::enabled());
        }
        assert!(shared::ror::enabled() || help.contains("release <beast>") == crate::vivarium::care_outside_room(), "{help}");
        assert!(shared::ror::enabled() || help.contains("take composter") == crate::plots::composter_outside_room(), "{help}");
        assert!(shared::ror::enabled() || help.contains("Loom at Gladrags") == (crate::economy::loom::enabled() && crate::economy::loom::outside_room()), "{help}");
        for (n, line) in GAME_COMMANDS {
            assert!(line.starts_with(&format!("/{n} ")) && line.contains(" — "), "{line}");
        }
    }
}
