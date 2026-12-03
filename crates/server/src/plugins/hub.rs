// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 OpenHL contributors
//! What the plugin host shares between the Bevy side and the host functions (docs/design/plugins.md
//! §17.3): the per-frame snapshot plugins read, the effect queue their writes go into, and the
//! registries (subscriptions, timers, commands, zones, services, storage caches).
//!
//! Host functions run inside a guest call and only ever lock this hub — never the Bevy `World` —
//! so a plugin can't observe or cause a half-applied frame. Effects apply at the `Apply` point.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use bevy::prelude::*;
use plugin_host::{wit_events as ev, wit_host as wh, wit_types as wt};

/// One player as plugins see it this frame.
#[derive(Clone, Debug)]
pub struct PlayerSnap {
    pub id: u64,
    pub entity: Entity,
    pub link: Entity,
    pub name: String,
    pub character_id: i64,
    pub pos: Vec3,
    pub region: Option<String>,
    pub dungeon: Option<String>,
    pub health: f32,
    pub max_health: f32,
    pub house: Option<wt::House>,
    pub bot: bool,
    pub gold: Option<u64>,
    /// Social pass: the study group (0 = none; `crate::groups`), for `/p`.
    pub group: u32,
    /// The player's verified rewards address, if their OpenHL account has a wallet (`crate::auth::wallet`).
    pub wallet: Option<String>,
}

impl PlayerSnap {
    pub fn info(&self) -> wh::PlayerInfo {
        wh::PlayerInfo {
            id: self.id,
            name: self.name.clone(),
            character_id: self.character_id,
            pos: v3(self.pos),
            region: self.region.clone(),
            dungeon: self.dungeon.clone(),
            health: self.health,
            max_health: self.max_health,
            house: self.house,
            bot: self.bot,
        }
    }
}

pub fn v3(v: Vec3) -> wt::Vec3 {
    wt::Vec3 { x: v.x, y: v.y, z: v.z }
}

pub fn from_v3(v: wt::Vec3) -> Vec3 {
    Vec3::new(v.x, v.y, v.z)
}

/// The world as plugins see it (refreshed every frame before dispatch).
#[derive(Default, Clone, Debug)]
pub struct Snapshot {
    pub players: Vec<PlayerSnap>,
    pub npcs: Vec<wh::NpcInfo>,
    pub clock: Option<wh::Clock>,
    pub weather: String,
    pub tick: u32,
}

impl Snapshot {
    pub fn player(&self, id: u64) -> Option<&PlayerSnap> {
        self.players.iter().find(|p| p.id == id)
    }
}

/// A queued write (applied in `Apply`, in plugin order then call order).
#[derive(Clone, Debug)]
pub enum Effect {
    Ui { to: Vec<u64>, msg: shared::plugin_ui::PluginUi },
    Chat { to: Vec<u64>, text: String },
    Teleport { player: u64, to: Vec3, yaw: f32 },
    Kick { player: u64, reason: String },
    Gold { player: u64, delta: i64 },
    Give { player: u64, item: String, qty: u32 },
    Take { player: u64, item: String, qty: u32 },
    AssignNpcs(Vec<wh::Assignment>),
    KvSet { key: String, value: Option<Vec<u8>> },
    DataSet { character: i64, key: String, value: Option<shared::props::PropValue> },
    /// The built-in `openhl.jail` service (Stream W): send `player` to `jail.world` for `minutes`
    /// (`None` = `jail.default_minutes`, 0 = until released), or release them.
    Jail { player: u64, minutes: Option<f32>, release: bool },
}

#[derive(Clone, Debug)]
pub struct Sub {
    pub id: u32,
    pub plugin: String,
    pub kind: ev::EventKind,
    pub prio: wt::Priority,
    pub ignore_cancelled: bool,
    pub filter: Option<ev::Filter>,
}

#[derive(Clone, Debug)]
pub struct Timer {
    pub id: u32,
    pub plugin: String,
    pub token: u64,
    pub due: TimerDue,
    pub every: Option<wh::When>,
}

#[derive(Clone, Copy, Debug)]
pub enum TimerDue {
    /// Server tick.
    Tick(u32),
    /// Real seconds since start.
    Real(f64),
    /// Game minutes since the clock's day 0 (`days * 1440 + minutes`).
    Game(f64),
}

#[derive(Clone, Debug)]
pub struct CommandReg {
    pub plugin: String,
    pub spec: wh::CommandSpec,
}

#[derive(Clone, Debug)]
pub struct ZoneReg {
    pub plugin: String,
    pub zone: wh::Zone,
}

/// Plugin-owned windows open on a player (for validating `UiEvent`s and the limits).
#[derive(Clone, Debug, Default)]
pub struct OpenWindows(pub BTreeMap<u64, Vec<(String, String)>>);

impl OpenWindows {
    pub fn owner(&self, player: u64, window: &str) -> Option<&str> {
        self.0.get(&player)?.iter().find(|(w, _)| w == window).map(|(_, p)| p.as_str())
    }
}

#[derive(Default)]
pub struct Hub {
    /// `true` from the first `on-enable` on: world calls are allowed.
    pub running: bool,
    pub snap: Snapshot,
    pub effects: Vec<(String, Effect)>,
    pub subs: Vec<Sub>,
    pub next_sub: u32,
    pub timers: Vec<Timer>,
    pub next_timer: u32,
    pub commands: BTreeMap<String, CommandReg>,
    pub zones: BTreeMap<String, ZoneReg>,
    pub services: BTreeMap<String, String>,
    /// plugin → key → bytes (loaded from the store at boot; writes are write-behind).
    pub kv: HashMap<String, BTreeMap<String, Vec<u8>>>,
    /// (plugin, character id) → key → value.
    pub data: HashMap<(String, i64), BTreeMap<String, shared::props::PropValue>>,
    pub windows: OpenWindows,
    /// Beacons per (player, plugin), for the per-plugin cap.
    pub beacons: HashMap<(u64, String), BTreeSet<String>>,
    /// Permission nodes declared by manifests: node → default ("everyone" | "admin" | "nobody").
    pub node_defaults: BTreeMap<String, String>,
    /// From `server.toml [permissions]`: lower-cased admin names and per-name grants.
    pub admins: BTreeSet<String>,
    pub grants: BTreeMap<String, BTreeSet<String>>,
    /// Each plugin's effective config.toml text.
    pub configs: HashMap<String, String>,
    /// Real seconds since start (scheduler).
    pub now_s: f64,
    /// Game minutes since day 0 (scheduler).
    pub game_min: f64,
    /// Owners of timers that fired this frame (one-shots are already gone from `timers`).
    pub fired_owner: HashMap<u32, String>,
    /// Last budget accounting (real s).
    pub budget_at: f64,
    /// Content packs (`openhl:packs/packs`): the served pack and the game thread's op queue.
    pub pack: Option<(std::sync::Arc<crate::packs::Pack>, crate::packs::PackQueue)>,
    /// Props by id → the plugin that spawned them (move / remove only by their owner).
    pub pack_props: HashMap<u64, String>,
    /// Prop calls per plugin in the current second: (window start s, count).
    pub pack_ops: HashMap<String, (f64, u32)>,
    pub pack_handle: u32,
}

impl Hub {
    pub fn has_permission(&self, player: u64, node: &str) -> bool {
        let Some(p) = self.snap.player(player) else { return false };
        let name = p.name.to_ascii_lowercase();
        if self.admins.contains(&name) {
            return true;
        }
        let granted = |n: &str| {
            self.grants.get(&name).is_some_and(|g| {
                g.iter().any(|x| x == n || x == "*" || (x.ends_with(".*") && n.starts_with(&x[..x.len() - 1])))
            })
        };
        if granted(node) {
            return true;
        }
        match self.node_defaults.get(node).map(String::as_str) {
            Some("everyone") => true,
            _ => false,
        }
    }

    /// Zones containing `pos` (highest priority first).
    pub fn zones_at(&self, pos: Vec3, region: Option<&str>) -> Vec<&ZoneReg> {
        let mut v: Vec<&ZoneReg> = self.zones.values().filter(|z| shape_contains(&z.zone.shape, pos, region)).collect();
        v.sort_by(|a, b| b.zone.priority.cmp(&a.zone.priority).then(a.zone.id.cmp(&b.zone.id)));
        v
    }

    /// The winning value of a zone flag at `pos` (highest-priority zone that sets it).
    pub fn flag_at(&self, pos: Vec3, region: Option<&str>, flag: &str) -> Option<String> {
        self.zones_at(pos, region).into_iter().find_map(|z| z.zone.flags.iter().find(|(k, _)| k == flag).map(|(_, v)| v.clone()))
    }
}

/// `*` glob over a region key (`hw_*`, `*_int`, `hm_*_shop`).
pub fn glob(pattern: &str, s: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern.eq_ignore_ascii_case(s);
    }
    let s = s.to_ascii_lowercase();
    let mut rest = s.as_str();
    for (i, p) in parts.iter().enumerate() {
        let p = p.to_ascii_lowercase();
        if i == 0 {
            if !rest.starts_with(&p) {
                return false;
            }
            rest = &rest[p.len()..];
        } else if i == parts.len() - 1 {
            return rest.ends_with(&p);
        } else if let Some(k) = rest.find(&p) {
            rest = &rest[k + p.len()..];
        } else {
            return false;
        }
    }
    true
}

pub fn shape_contains(shape: &wh::Shape, pos: Vec3, region: Option<&str>) -> bool {
    match shape {
        wh::Shape::Sphere((c, r)) => from_v3(*c).distance_squared(pos) <= r * r,
        wh::Shape::Box((a, b)) => {
            let (a, b) = (from_v3(*a), from_v3(*b));
            let (lo, hi) = (a.min(b), a.max(b));
            pos.cmpge(lo).all() && pos.cmple(hi).all()
        }
        wh::Shape::Region(pat) => region.is_some_and(|r| glob(pat, r)),
    }
}

/// Is `kind` delivered only to the plugin that owns the thing (its window / its timer)?
pub fn owner_only(kind: ev::EventKind) -> bool {
    matches!(kind, ev::EventKind::PlayerUi | ev::EventKind::TimerFired)
}

pub fn kind_of(e: &ev::Event) -> ev::EventKind {
    use ev::{Event as E, EventKind as K};
    match e {
        E::ServerStarted => K::ServerStarted,
        E::ServerStopping => K::ServerStopping,
        E::PlayerPreLogin(_) => K::PlayerPreLogin,
        E::PlayerJoin(_) => K::PlayerJoin,
        E::PlayerQuit(_) => K::PlayerQuit,
        E::PlayerRegionChange(_) => K::PlayerRegionChange,
        E::PlayerZoneEnter(_) => K::PlayerZoneEnter,
        E::PlayerZoneLeave(_) => K::PlayerZoneLeave,
        E::PlayerChat(_) => K::PlayerChat,
        E::PlayerUi(_) => K::PlayerUi,
        E::EntityDamage(_) => K::EntityDamage,
        E::EntityKo(_) => K::EntityKo,
        E::WorldMinute(_) => K::WorldMinute,
        E::WorldTimeSet(_) => K::WorldTimeSet,
        E::WorldWeatherChange(_) => K::WorldWeatherChange,
        E::WorldSeasonChange(_) => K::WorldSeasonChange,
        E::NpcActivityChange(_) => K::NpcActivityChange,
        E::TimerFired(_) => K::TimerFired,
        E::PlayerTeleport(_) => K::PlayerTeleport,
        E::PlayerFloo(_) => K::PlayerFloo,
        E::ObjectInteract(_) => K::ObjectInteract,
        E::VendorOpen(_) => K::VendorOpen,
        E::VendorBuy(_) => K::VendorBuy,
        E::VendorSell(_) => K::VendorSell,
        E::PlayerCommand(_) => K::PlayerCommand,
    }
}

pub fn prio_rank(p: wt::Priority) -> u8 {
    match p {
        wt::Priority::Lowest => 0,
        wt::Priority::Low => 1,
        wt::Priority::Normal => 2,
        wt::Priority::High => 3,
        wt::Priority::Highest => 4,
        wt::Priority::Monitor => 5,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs_and_shapes() {
        assert!(glob("hw_*", "hw_greathall"));
        assert!(glob("*_int", "hwi_westhall_int"));
        assert!(!glob("hm_*", "hw_x"));
        assert!(glob("hm_*_shop", "hm_high_street_shop"));
        assert!(glob("HW_X", "hw_x"));
        let s = wh::Shape::Sphere((v3(Vec3::ZERO), 30.0));
        assert!(shape_contains(&s, Vec3::new(10.0, 0.0, 20.0), None));
        assert!(!shape_contains(&s, Vec3::new(30.0, 1.0, 0.0), None));
        let b = wh::Shape::Box((v3(Vec3::new(1.0, 1.0, 1.0)), v3(Vec3::new(-1.0, -1.0, -1.0))));
        assert!(shape_contains(&b, Vec3::ZERO, None));
        assert!(shape_contains(&wh::Shape::Region("hw_*".into()), Vec3::ZERO, Some("hw_courtyard")));
    }

    #[test]
    fn zone_flags_by_priority() {
        let mut h = Hub::default();
        let z = |id: &str, prio: i32, v: &str| ZoneReg {
            plugin: "p".into(),
            zone: wh::Zone { id: id.into(), name: id.into(), shape: wh::Shape::Sphere((v3(Vec3::ZERO), 50.0)), priority: prio, flags: vec![("pvp".into(), v.into())], banner: false },
        };
        h.zones.insert("castle".into(), z("castle", 0, "deny"));
        h.zones.insert("arena".into(), z("arena", 10, "allow"));
        assert_eq!(h.flag_at(Vec3::ZERO, None, "pvp").as_deref(), Some("allow"));
        assert_eq!(h.flag_at(Vec3::new(100.0, 0.0, 0.0), None, "pvp"), None);
    }

    /// Stream G: the dev restyle node (`wardrobe::DEV_NODE`) is an admin's (server.toml
    /// `[permissions] admins`) or a grant's, nobody else's.
    #[test]
    fn dev_restyle_is_admin_only() {
        let mut h = Hub::default();
        let snap = |id: u64, name: &str| PlayerSnap {
            id,
            entity: Entity::PLACEHOLDER,
            link: Entity::PLACEHOLDER,
            name: name.into(),
            character_id: 0,
            pos: Vec3::ZERO,
            region: None,
            dungeon: None,
            health: 1.0,
            max_health: 1.0,
            house: None,
            bot: false,
            gold: None,
            group: 0,
            wallet: None,
        };
        h.snap.players = vec![snap(1, "Ava"), snap(2, "Ada"), snap(3, "Tester")];
        h.admins.insert("ava".into());
        h.grants.insert("tester".into(), [crate::wardrobe::DEV_NODE.to_owned()].into());
        assert!(h.has_permission(1, crate::wardrobe::DEV_NODE));
        assert!(!h.has_permission(2, crate::wardrobe::DEV_NODE));
        assert!(h.has_permission(3, crate::wardrobe::DEV_NODE));
        assert!(!h.has_permission(9, crate::wardrobe::DEV_NODE), "unknown player");
    }
}
