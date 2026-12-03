// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 OpenHL contributors
//! The host functions (`openhl:plugin/host`, `openhl:plugin/events`), implemented per plugin on
//! [`Ctx`]. Every call validates its arguments and the plugin's granted capabilities, reads the
//! frame snapshot in the [`Hub`], and queues writes as [`Effect`]s (docs/design/plugins.md §7,
//! §16, §17.3). Nothing here can panic on guest input.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex, Weak},
};

use bevy::prelude::*;
use plugin_host::{Grant, Loaded, wit_events as ev, wit_host as wh, wit_types as wt};
use shared::{
    plugin_ui::{self as ui, PluginUi, limits},
    props::{self, PropValue},
};

use super::hub::{CommandReg, Effect, Hub, Sub, Timer, TimerDue, ZoneReg, from_v3};

pub type Peers = Arc<Mutex<HashMap<String, Weak<Mutex<Loaded<Ctx>>>>>>;

/// One plugin's side of the host.
pub struct Ctx {
    pub plugin: String,
    pub requested: Vec<String>,
    pub grant: Grant,
    pub hub: Arc<Mutex<Hub>>,
    pub peers: Peers,
    pub world: Option<Arc<shared::worldcol::WorldIndex>>,
    pub gamedb: Option<PathBuf>,
    gamedb_conn: Option<rusqlite::Connection>,
    log_window: (f64, u32),
}

const KV_KEY_MAX: usize = 128;
const KV_VALUE_MAX: usize = 64 * 1024;
const KV_TOTAL_MAX: usize = 16 << 20;
const DATA_VALUE_MAX: usize = 16 * 1024;
const GAMEDB_ROWS_MAX: usize = 10_000;
const LOG_LINES_PER_SEC: u32 = 50;
const TIMERS_MAX: usize = 1000;
const SERVICE_DEPTH_MAX: usize = 4;

thread_local! {
    /// Plugins on the current inter-plugin call stack (re-entrancy guard).
    static CALL_STACK: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn denied(what: &str) -> wt::Error {
    wt::Error::Denied(format!("capability {what} not granted"))
}

pub fn text(t: wt::Text, max: usize) -> ui::Text {
    match t {
        wt::Text::Lit(s) => ui::Text::Lit(s),
        wt::Text::Loc(s) => ui::Text::Loc(s.chars().take(128).collect()),
    }
    .clamped(max)
}

pub fn to_wit(v: &PropValue) -> wt::PropValue {
    match v {
        PropValue::Bool(b) => wt::PropValue::B(*b),
        PropValue::Int(i) => wt::PropValue::I(*i),
        PropValue::Float(f) => wt::PropValue::F(*f),
        PropValue::Str(s) => wt::PropValue::S(s.clone()),
        PropValue::ListF(l) => wt::PropValue::ListF(l.clone()),
        PropValue::ListS(l) => wt::PropValue::ListS(l.clone()),
    }
}

pub fn from_wit(v: wt::PropValue) -> PropValue {
    match v {
        wt::PropValue::B(b) => PropValue::Bool(b),
        wt::PropValue::I(i) => PropValue::Int(i),
        wt::PropValue::F(f) => PropValue::Float(f),
        wt::PropValue::S(s) => PropValue::Str(s),
        wt::PropValue::ListF(l) => PropValue::ListF(l),
        wt::PropValue::ListS(l) => PropValue::ListS(l),
    }
}

impl Ctx {
    pub fn new(plugin: String, requested: Vec<String>, grant: Grant, hub: Arc<Mutex<Hub>>, peers: Peers, world: Option<Arc<shared::worldcol::WorldIndex>>, gamedb: Option<PathBuf>) -> Ctx {
        Ctx { plugin, requested, grant, hub, peers, world, gamedb, gamedb_conn: None, log_window: (0.0, 0) }
    }

    fn can(&self, cap: &str) -> bool {
        self.grant.allows(&self.requested, cap)
    }

    fn need(&self, cap: &str) -> Result<(), wt::Error> {
        if self.can(cap) { Ok(()) } else { Err(denied(cap)) }
    }

    fn hub(&self) -> std::sync::MutexGuard<'_, Hub> {
        // A poisoned hub only means another plugin call panicked on the host side (a bug);
        // keep serving rather than cascading.
        self.hub.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn running(&self) -> Result<(), wt::Error> {
        if self.hub().running { Ok(()) } else { Err(wt::Error::Unavailable("not during on-load".into())) }
    }

    fn push(&self, e: Effect) {
        let mut h = self.hub();
        h.effects.push((self.plugin.clone(), e));
    }

    /// Player ids a target names (from the snapshot).
    fn targets(&self, t: &wh::Target) -> Result<Vec<u64>, wt::Error> {
        let h = self.hub();
        match t {
            wh::Target::Player(id) => {
                if h.snap.player(*id).is_some() {
                    Ok(vec![*id])
                } else {
                    Err(wt::Error::Stale)
                }
            }
            wh::Target::All => {
                drop(h);
                self.need("ui.broadcast")?;
                Ok(self.hub().snap.players.iter().map(|p| p.id).collect())
            }
            wh::Target::Zone(z) => {
                if !h.zones.contains_key(z) {
                    return Err(wt::Error::Invalid(format!("no zone {z}")));
                }
                let ids = h.snap.players.iter().filter(|p| h.zones_at(p.pos, p.region.as_deref()).iter().any(|r| r.zone.id == *z)).map(|p| p.id).collect();
                drop(h);
                self.need("ui.broadcast")?;
                Ok(ids)
            }
        }
    }

    fn ui_to(&self, to: u64, msg: PluginUi) -> Result<(), wt::Error> {
        self.need("ui.send")?;
        self.running()?;
        if self.hub().snap.player(to).is_none() {
            return Err(wt::Error::Stale);
        }
        self.push(Effect::Ui { to: vec![to], msg });
        Ok(())
    }

    fn character_of(&self, player: u64) -> Result<i64, wt::Error> {
        let h = self.hub();
        let p = h.snap.player(player).ok_or(wt::Error::Stale)?;
        // Unpersisted players (dev bots, --no-db) keep their data in memory under a negative key.
        Ok(if p.character_id > 0 { p.character_id } else { -(player as i64 & i64::MAX) })
    }

    fn gamedb(&mut self) -> Result<&rusqlite::Connection, wt::Error> {
        if self.gamedb_conn.is_none() {
            let path = self.gamedb.clone().ok_or_else(|| wt::Error::Unavailable("no game data DB next to the world".into()))?;
            let mut conn = rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX)
                .map_err(|e| wt::Error::Unavailable(format!("game DB: {e}")))?;
            conn.authorizer(Some(|a: rusqlite::hooks::AuthContext<'_>| {
                use rusqlite::hooks::{AuthAction as A, Authorization};
                match a.action {
                    A::Select | A::Read { .. } | A::Function { .. } | A::Recursive => Authorization::Allow,
                    _ => Authorization::Deny,
                }
            }))
            .map_err(|e| wt::Error::Unavailable(format!("game DB guard: {e}")))?;
            self.gamedb_conn = Some(conn);
        }
        self.gamedb_conn.as_ref().ok_or_else(|| wt::Error::Unavailable("game DB".into()))
    }
}

impl wt::Host for Ctx {}

impl ev::Host for Ctx {
    fn subscribe(&mut self, kind: ev::EventKind, prio: wt::Priority, ignore_cancelled: bool, f: Option<ev::Filter>) -> u32 {
        let mut h = self.hub();
        h.next_sub += 1;
        let id = h.next_sub;
        let plugin = self.plugin.clone();
        h.subs.push(Sub { id, plugin, kind, prio, ignore_cancelled, filter: f });
        id
    }

    fn unsubscribe(&mut self, sub: u32) {
        let plugin = self.plugin.clone();
        self.hub().subs.retain(|s| !(s.id == sub && s.plugin == plugin));
    }
}

impl wh::Host for Ctx {
    fn log(&mut self, l: wh::Level, msg: String) {
        let now = self.hub().now_s;
        if now - self.log_window.0 >= 1.0 {
            if self.log_window.1 > LOG_LINES_PER_SEC {
                warn!("plugin {}: {} log lines dropped (rate limit {LOG_LINES_PER_SEC}/s)", self.plugin, self.log_window.1 - LOG_LINES_PER_SEC);
            }
            self.log_window = (now, 0);
        }
        self.log_window.1 += 1;
        if self.log_window.1 > LOG_LINES_PER_SEC {
            return;
        }
        let msg: String = msg.chars().take(2000).filter(|c| *c == '\n' || !c.is_control()).collect();
        let p = &self.plugin;
        match l {
            wh::Level::Trace | wh::Level::Debug => debug!("plugin {p}: {msg}"),
            wh::Level::Info => info!("plugin {p}: {msg}"),
            wh::Level::Warn => warn!("plugin {p}: {msg}"),
            wh::Level::Error => error!("plugin {p}: {msg}"),
        }
    }

    fn players(&mut self) -> Vec<wh::PlayerInfo> {
        self.hub().snap.players.iter().map(|p| p.info()).collect()
    }

    fn player(&mut self, id: u64) -> Option<wh::PlayerInfo> {
        self.hub().snap.player(id).map(|p| p.info())
    }

    fn player_by_name(&mut self, name: String) -> Option<wh::PlayerInfo> {
        self.hub().snap.players.iter().find(|p| p.name.eq_ignore_ascii_case(&name)).map(|p| p.info())
    }

    fn has_permission(&mut self, id: u64, node: String) -> bool {
        self.hub().has_permission(id, &node)
    }

    fn teleport(&mut self, id: u64, to: wt::Vec3, yaw: f32) -> Result<(), wt::Error> {
        self.need("player.teleport")?;
        self.running()?;
        let to = from_v3(to);
        if !to.is_finite() || to.abs().max_element() > 1.0e6 || !yaw.is_finite() {
            return Err(wt::Error::Invalid("position/yaw out of range".into()));
        }
        if self.hub().snap.player(id).is_none() {
            return Err(wt::Error::Stale);
        }
        self.push(Effect::Teleport { player: id, to, yaw });
        Ok(())
    }

    fn kick(&mut self, id: u64, reason: String) -> Result<(), wt::Error> {
        self.need("player.kick")?;
        self.running()?;
        if self.hub().snap.player(id).is_none() {
            return Err(wt::Error::Stale);
        }
        self.push(Effect::Kick { player: id, reason: reason.chars().take(limits::BODY_CHARS).collect() });
        Ok(())
    }

    fn add_gold(&mut self, id: u64, delta: i64, _reason: String) -> Result<u64, wt::Error> {
        self.need("economy.gold")?;
        self.running()?;
        let mut h = self.hub();
        let p = h.snap.players.iter_mut().find(|p| p.id == id).ok_or(wt::Error::Stale)?;
        let have = p.gold.ok_or_else(|| wt::Error::Unavailable("no inventory on this server".into()))?;
        let new = have as i64 + delta;
        if new < 0 || new > u32::MAX as i64 {
            return Err(wt::Error::Invalid(format!("balance would be {new}")));
        }
        p.gold = Some(new as u64);
        let plugin = self.plugin.clone();
        h.effects.push((plugin, Effect::Gold { player: id, delta }));
        Ok(new as u64)
    }

    fn give_item(&mut self, id: u64, item: String, qty: u32, _reason: String) -> Result<u32, wt::Error> {
        self.need("inventory.give")?;
        self.running()?;
        if item.is_empty() || item.len() > 128 || qty == 0 || qty > 999 {
            return Err(wt::Error::Invalid("item id or quantity".into()));
        }
        if self.hub().snap.player(id).and_then(|p| p.gold).is_none() {
            return Err(wt::Error::Unavailable("no inventory for this player".into()));
        }
        self.push(Effect::Give { player: id, item, qty });
        Ok(qty)
    }

    fn take_item(&mut self, id: u64, item: String, qty: u32, _reason: String) -> Result<u32, wt::Error> {
        self.need("inventory.take")?;
        self.running()?;
        if item.is_empty() || item.len() > 128 || qty == 0 {
            return Err(wt::Error::Invalid("item id or quantity".into()));
        }
        if self.hub().snap.player(id).and_then(|p| p.gold).is_none() {
            return Err(wt::Error::Unavailable("no inventory for this player".into()));
        }
        self.push(Effect::Take { player: id, item, qty });
        Ok(qty)
    }

    fn gold(&mut self, id: u64) -> Option<u64> {
        self.hub().snap.player(id).and_then(|p| p.gold)
    }

    fn npcs(&mut self) -> Vec<wh::NpcInfo> {
        self.hub().snap.npcs.clone()
    }

    fn assign_npcs(&mut self, batch: Vec<wh::Assignment>) -> Result<u32, wt::Error> {
        self.need("npc.control")?;
        if batch.len() > 5000 {
            return Err(wt::Error::Invalid("at most 5000 assignments per call".into()));
        }
        let n = batch.len() as u32;
        self.push(Effect::AssignNpcs(batch));
        Ok(n)
    }

    fn now(&mut self) -> wh::Clock {
        self.hub().snap.clock.unwrap_or(wh::Clock { day: 0, weekday: 1, hhmm: 955, scale: 0.0 })
    }

    fn tick(&mut self) -> u32 {
        self.hub().snap.tick
    }

    fn weather(&mut self) -> String {
        self.hub().snap.weather.clone()
    }

    fn region_at(&mut self, at: wt::Vec3) -> Option<String> {
        let w = self.world.as_ref()?;
        w.cell_at(from_v3(at)).map(|c| w.regions[c].key.clone())
    }

    fn ue_to_world(&mut self, p: wt::Vec3) -> wt::Vec3 {
        let o = self.world.as_ref().map_or([354430.0, -443246.0, -83000.0], |w| w.origin_ue_cm);
        super::hub::v3(Vec3::new(p.x - o[0], p.z - o[2], p.y - o[1]) * 0.01)
    }

    fn hl_location(&mut self, id: String) -> Option<wh::Location> {
        // HL `Locations` rows (point + yaw), straight from the game DB.
        // Same columns and conversion as `population::Population::load`.
        let o = self.world.as_ref().map_or([354430.0, -443246.0, -83000.0], |w| w.origin_ue_cm);
        let conn = self.gamedb().ok()?;
        let (x, y, z, rot): (f64, f64, f64, f64) =
            conn.query_row("SELECT XPos, YPos, ZPos, ZRot FROM Locations WHERE LocationID = ?1 LIMIT 1", [&id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, Option<f64>>(3)?.unwrap_or(0.0)))).ok()?;
        let p = Vec3::new(x as f32 - o[0], z as f32 - o[2], y as f32 - o[1]) * 0.01;
        let th = (rot as f32).to_radians();
        Some(wh::Location { id, pos: super::hub::v3(p), yaw: f32::atan2(-th.cos(), -th.sin()) })
    }

    fn gamedb_query(&mut self, sql: String, params: Vec<wt::PropValue>) -> Result<wh::Rows, wt::Error> {
        self.need("gamedb.read")?;
        let head = sql.trim_start().to_ascii_lowercase();
        if !(head.starts_with("select") || head.starts_with("with")) {
            return Err(wt::Error::Invalid("SELECT only".into()));
        }
        let conn = self.gamedb()?;
        let mut st = conn.prepare(&sql).map_err(|e| wt::Error::Invalid(e.to_string()))?;
        let columns: Vec<String> = st.column_names().map(|c| c.to_string()).collect();
        let n = columns.len();
        let ps: Vec<rusqlite::types::Value> = params
            .into_iter()
            .map(|p| match p {
                wt::PropValue::B(b) => rusqlite::types::Value::Integer(b as i64),
                wt::PropValue::I(i) => rusqlite::types::Value::Integer(i),
                wt::PropValue::F(f) => rusqlite::types::Value::Real(f),
                wt::PropValue::S(s) => rusqlite::types::Value::Text(s),
                wt::PropValue::ListF(_) | wt::PropValue::ListS(_) => rusqlite::types::Value::Null,
            })
            .collect();
        let mut rows = st.query(rusqlite::params_from_iter(ps)).map_err(|e| wt::Error::Invalid(e.to_string()))?;
        let mut out = vec![];
        while let Some(r) = rows.next().map_err(|e| wt::Error::Invalid(e.to_string()))? {
            if out.len() >= GAMEDB_ROWS_MAX {
                break;
            }
            let row = (0..n)
                .map(|i| match r.get_ref(i) {
                    Ok(rusqlite::types::ValueRef::Integer(v)) => wt::PropValue::I(v),
                    Ok(rusqlite::types::ValueRef::Real(v)) => wt::PropValue::F(v),
                    Ok(rusqlite::types::ValueRef::Text(t)) => wt::PropValue::S(String::from_utf8_lossy(t).into_owned()),
                    Ok(rusqlite::types::ValueRef::Blob(b)) => wt::PropValue::S(b.iter().map(|x| format!("{x:02x}")).collect()),
                    _ => wt::PropValue::S(String::new()),
                })
                .collect();
            out.push(row);
        }
        Ok(wh::Rows { columns, rows: out })
    }

    fn define_zone(&mut self, z: wh::Zone) -> Result<(), wt::Error> {
        self.need("zones.define")?;
        if z.id.is_empty() || z.id.len() > 64 || z.flags.len() > 32 {
            return Err(wt::Error::Invalid("zone id / flags".into()));
        }
        let ok = match &z.shape {
            wh::Shape::Sphere((c, r)) => from_v3(*c).is_finite() && r.is_finite() && *r > 0.0 && *r < 100_000.0,
            wh::Shape::Box((a, b)) => from_v3(*a).is_finite() && from_v3(*b).is_finite(),
            wh::Shape::Region(p) => !p.is_empty() && p.len() <= 64,
        };
        if !ok {
            return Err(wt::Error::Invalid("zone shape".into()));
        }
        let mut h = self.hub();
        if let Some(other) = h.zones.get(&z.id)
            && other.plugin != self.plugin
        {
            return Err(wt::Error::Invalid(format!("zone {} belongs to {}", z.id, other.plugin)));
        }
        let plugin = self.plugin.clone();
        h.zones.insert(z.id.clone(), ZoneReg { plugin, zone: z });
        Ok(())
    }

    fn remove_zone(&mut self, id: String) {
        let plugin = self.plugin.clone();
        let mut h = self.hub();
        if h.zones.get(&id).is_some_and(|z| z.plugin == plugin) {
            h.zones.remove(&id);
        }
    }

    fn zones_at(&mut self, at: wt::Vec3) -> Vec<String> {
        let pos = from_v3(at);
        let region = self.world.as_ref().and_then(|w| w.cell_at(pos).map(|c| w.regions[c].key.clone()));
        self.hub().zones_at(pos, region.as_deref()).into_iter().map(|z| z.zone.id.clone()).collect()
    }

    fn register_command(&mut self, spec: wh::CommandSpec) -> Result<(), wt::Error> {
        self.need("commands.register")?;
        let name = spec.name.trim_start_matches('/').to_ascii_lowercase();
        if name.is_empty() || name.len() > 32 || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            return Err(wt::Error::Invalid(format!("command name {:?}", spec.name)));
        }
        let mut h = self.hub();
        let plugin = self.plugin.clone();
        let reg = CommandReg { plugin: plugin.clone(), spec: wh::CommandSpec { name: name.clone(), ..spec } };
        // `/<plugin>:<name>` always; the plain name for the first registrant (§9.1).
        h.commands.insert(format!("{plugin}:{name}"), reg.clone());
        if !super::CORE_COMMANDS.contains(&name.as_str()) && h.commands.get(&name).is_none_or(|c| c.plugin == plugin) {
            h.commands.insert(name, reg);
        }
        Ok(())
    }

    fn send_chat(&mut self, to: wh::Target, text: String) -> Result<(), wt::Error> {
        self.need("chat.send")?;
        self.running()?;
        let to = self.targets(&to)?;
        let text: String = text.chars().take(limits::CHAT_CHARS).collect();
        self.push(Effect::Chat { to, text });
        Ok(())
    }

    fn toast(&mut self, to: wh::Target, t: wt::Text) -> Result<(), wt::Error> {
        self.need("ui.send")?;
        self.running()?;
        let to = self.targets(&to)?;
        self.push(Effect::Ui { to, msg: PluginUi::Toast { text: text(t, limits::TOAST_CHARS), plugin: self.plugin.clone() } });
        Ok(())
    }

    fn hint(&mut self, to: u64, id: String, title: wt::Text, body: wt::Text) -> Result<(), wt::Error> {
        let msg = PluginUi::Hint { id: id.chars().take(64).collect(), title: text(title, limits::TITLE_CHARS), body: text(body, limits::BODY_CHARS), plugin: self.plugin.clone() };
        self.ui_to(to, msg)
    }

    fn zone_banner(&mut self, to: u64, title: wt::Text, subtitle: wt::Text) -> Result<(), wt::Error> {
        let msg = PluginUi::ZoneBanner { title: text(title, limits::TITLE_CHARS), subtitle: text(subtitle, limits::LABEL_CHARS * 2), plugin: self.plugin.clone() };
        self.ui_to(to, msg)
    }

    fn beacon_set(&mut self, to: u64, b: wh::Beacon) -> Result<(), wt::Error> {
        let pos = from_v3(b.pos);
        if !pos.is_finite() {
            return Err(wt::Error::Invalid("beacon position".into()));
        }
        {
            let mut h = self.hub();
            let set = h.beacons.entry((to, self.plugin.clone())).or_default();
            if !set.contains(&b.id) && set.len() >= limits::BEACONS_PER_PLUGIN {
                return Err(wt::Error::Invalid(format!("at most {} beacons per plugin", limits::BEACONS_PER_PLUGIN)));
            }
            set.insert(b.id.clone());
        }
        let icon = match b.icon {
            wh::BeaconIcon::Quest => ui::BeaconIcon::Quest,
            wh::BeaconIcon::Objective => ui::BeaconIcon::Objective,
            wh::BeaconIcon::Player => ui::BeaconIcon::Player,
            wh::BeaconIcon::Danger => ui::BeaconIcon::Danger,
            wh::BeaconIcon::Generic => ui::BeaconIcon::Generic,
        };
        let msg = PluginUi::BeaconSet { id: b.id, pos, follow: b.follow, label: text(b.label, limits::LABEL_CHARS), icon, max_distance: b.max_distance, ttl_secs: b.ttl_secs, plugin: self.plugin.clone() };
        self.ui_to(to, msg)
    }

    fn beacon_clear(&mut self, to: u64, id: String) {
        if let Some(set) = self.hub().beacons.get_mut(&(to, self.plugin.clone())) {
            set.remove(&id);
        }
        let _ = self.ui_to(to, PluginUi::BeaconClear { id, plugin: self.plugin.clone() });
    }

    fn confirm(&mut self, to: u64, window: String, title: wt::Text, body: wt::Text, buttons: Vec<wh::Button>) -> Result<(), wt::Error> {
        if buttons.is_empty() || buttons.len() > limits::CONFIRM_BUTTONS {
            return Err(wt::Error::Invalid(format!("1-{} buttons", limits::CONFIRM_BUTTONS)));
        }
        let buttons = buttons.into_iter().map(|b| (b.id, text(b.label, limits::LABEL_CHARS))).collect();
        let msg = PluginUi::Confirm { window: window.clone(), title: text(title, limits::TITLE_CHARS), body: text(body, limits::BODY_CHARS), buttons, plugin: self.plugin.clone() };
        self.ui_to(to, msg)?;
        self.track_window(to, window);
        Ok(())
    }

    fn open_window(&mut self, to: u64, w: wh::Window) -> Result<(), wt::Error> {
        if w.cells.len() > limits::WINDOW_CELLS {
            return Err(wt::Error::Invalid(format!("at most {} cells", limits::WINDOW_CELLS)));
        }
        let cells = w.cells.into_iter().map(cell).collect();
        let frame = match w.frame {
            wh::Frame::Vendor => ui::Frame::Vendor,
            wh::Frame::Popup => ui::Frame::Popup,
        };
        let text_input = w.text_input.map(|(id, ph, max)| (id, text(ph, limits::LABEL_CHARS * 2), max.min(limits::INPUT_MAX_CHARS)));
        let msg = PluginUi::Open {
            window: w.id.clone(),
            title: text(w.title, limits::TITLE_CHARS),
            frame,
            body: w.body.map(|b| text(b, limits::BODY_CHARS)),
            cells,
            columns: w.columns.clamp(1, 12),
            text_input,
            plugin: self.plugin.clone(),
        };
        self.ui_to(to, msg)?;
        self.track_window(to, w.id);
        Ok(())
    }

    fn patch_window(&mut self, to: u64, window: String, ops: Vec<wh::PatchOp>) -> Result<(), wt::Error> {
        if self.hub().windows.owner(to, &window) != Some(self.plugin.as_str()) {
            return Err(wt::Error::Invalid(format!("window {window} isn't open")));
        }
        if ops.len() > limits::WINDOW_CELLS * 2 {
            return Err(wt::Error::Invalid("too many ops".into()));
        }
        let ops = ops
            .into_iter()
            .map(|o| match o {
                wh::PatchOp::SetTitle(t) => ui::PatchOp::SetTitle(text(t, limits::TITLE_CHARS)),
                wh::PatchOp::SetText((w, t)) => ui::PatchOp::SetText { widget: w, text: text(t, limits::BODY_CHARS) },
                wh::PatchOp::SetCell(c) => ui::PatchOp::SetCell(cell(c)),
                wh::PatchOp::RemoveCell(id) => ui::PatchOp::RemoveCell(id),
                wh::PatchOp::SetEnabled((w, e)) => ui::PatchOp::SetEnabled { widget: w, enabled: e },
                wh::PatchOp::SetInput(t) => ui::PatchOp::SetInput(text(t, limits::INPUT_MAX_CHARS as usize)),
            })
            .collect();
        self.ui_to(to, PluginUi::Patch { window, ops })
    }

    fn close_window(&mut self, to: u64, window: String) {
        let mine = self.hub().windows.owner(to, &window) == Some(self.plugin.as_str());
        if mine {
            if let Some(v) = self.hub().windows.0.get_mut(&to) {
                v.retain(|(w, _)| *w != window);
            }
            let _ = self.ui_to(to, PluginUi::Close { window });
        }
    }

    fn schedule(&mut self, first: wh::When, every: Option<wh::When>, token: u64) -> u32 {
        let mut h = self.hub();
        if h.timers.iter().filter(|t| t.plugin == self.plugin).count() >= TIMERS_MAX {
            return 0;
        }
        h.next_timer += 1;
        let id = h.next_timer;
        let due = due_after(&h, first);
        let plugin = self.plugin.clone();
        h.timers.push(Timer { id, plugin, token, due, every });
        id
    }

    fn cancel_timer(&mut self, id: u32) {
        let plugin = self.plugin.clone();
        self.hub().timers.retain(|t| !(t.id == id && t.plugin == plugin));
    }

    fn kv_get(&mut self, key: String) -> Option<Vec<u8>> {
        self.hub().kv.get(&self.plugin)?.get(&key).cloned()
    }

    fn kv_set(&mut self, key: String, value: Vec<u8>) -> Result<(), wt::Error> {
        self.need("storage.kv")?;
        if key.is_empty() || key.len() > KV_KEY_MAX || value.len() > KV_VALUE_MAX {
            return Err(wt::Error::Invalid(format!("key ≤ {KV_KEY_MAX} bytes, value ≤ {KV_VALUE_MAX} bytes")));
        }
        let mut h = self.hub();
        let plugin = self.plugin.clone();
        let map = h.kv.entry(plugin.clone()).or_default();
        let total: usize = map.iter().filter(|(k, _)| **k != key).map(|(k, v)| k.len() + v.len()).sum();
        if total + key.len() + value.len() > KV_TOTAL_MAX {
            return Err(wt::Error::Invalid("plugin KV is full (16 MiB)".into()));
        }
        map.insert(key.clone(), value.clone());
        h.effects.push((plugin, Effect::KvSet { key, value: Some(value) }));
        Ok(())
    }

    fn kv_delete(&mut self, key: String) {
        let mut h = self.hub();
        let plugin = self.plugin.clone();
        if h.kv.get_mut(&plugin).and_then(|m| m.remove(&key)).is_some() {
            h.effects.push((plugin, Effect::KvSet { key, value: None }));
        }
    }

    fn kv_keys(&mut self, prefix: String) -> Vec<String> {
        self.hub().kv.get(&self.plugin).map(|m| m.keys().filter(|k| k.starts_with(&prefix)).take(10_000).cloned().collect()).unwrap_or_default()
    }

    fn data_get(&mut self, player: u64, key: String) -> Option<wt::PropValue> {
        // A reserved, read-only key of the frozen 0.1 API: the player's verified wallet address (`auth::wallet`).
        if key == crate::auth::wallet::DATA_KEY {
            if !self.can(crate::auth::wallet::CAPABILITY) {
                return None;
            }
            let wallet = self.hub().snap.player(player)?.wallet.clone()?;
            return Some(to_wit(&PropValue::Str(wallet)));
        }
        let c = self.character_of(player).ok()?;
        self.hub().data.get(&(self.plugin.clone(), c))?.get(&key).map(to_wit)
    }

    fn data_set(&mut self, player: u64, key: String, value: Option<wt::PropValue>) -> Result<(), wt::Error> {
        let c = self.character_of(player)?;
        let value = value.map(from_wit);
        if key.starts_with("openhl:") {
            return Err(wt::Error::Invalid("keys that start with openhl: are the server's".into()));
        }
        if key.is_empty() || key.len() > KV_KEY_MAX || value.as_ref().is_some_and(|v| format!("{v:?}").len() > DATA_VALUE_MAX) {
            return Err(wt::Error::Invalid("data key/value too large".into()));
        }
        let mut h = self.hub();
        let plugin = self.plugin.clone();
        let m = h.data.entry((plugin.clone(), c)).or_default();
        match &value {
            Some(v) => m.insert(key.clone(), v.clone()),
            None => m.remove(&key),
        };
        if c > 0 {
            h.effects.push((plugin, Effect::DataSet { character: c, key, value }));
        }
        Ok(())
    }

    fn config(&mut self) -> String {
        self.hub().configs.get(&self.plugin).cloned().unwrap_or_default()
    }

    fn get_property(&mut self, key: String) -> Option<wt::PropValue> {
        props::get(&key).map(|v| to_wit(&v))
    }

    fn set_property(&mut self, key: String, value: wt::PropValue) -> Result<(), wt::Error> {
        if !self.can(&format!("properties.write:{key}")) {
            return Err(denied(&format!("properties.write:{key}")));
        }
        crate::props_cfg::with_layers(|l| l.set_plugin(&self.plugin, &key, &from_wit(value))).map_err(wt::Error::Invalid)
    }

    fn clear_property(&mut self, key: String) {
        crate::props_cfg::with_layers(|l| {
            l.clear_plugin(&self.plugin, Some(&key));
            Ok(())
        })
        .ok();
    }

    fn provide_service(&mut self, name: String) -> Result<(), wt::Error> {
        self.need("services.provide")?;
        let mut h = self.hub();
        if let Some(p) = h.services.get(&name)
            && *p != self.plugin
        {
            return Err(wt::Error::Invalid(format!("{name} is provided by {p}")));
        }
        let plugin = self.plugin.clone();
        h.services.insert(name, plugin);
        Ok(())
    }

    fn call_service(&mut self, name: String, method: String, payload: Vec<u8>) -> Result<Vec<u8>, wt::Error> {
        if name == JAIL_SERVICE {
            return self.jail_service(&method, &payload);
        }
        let provider = self.hub().services.get(&name).cloned().ok_or_else(|| wt::Error::Unavailable(format!("no provider for {name}")))?;
        let refuse = CALL_STACK.with(|s| {
            let s = s.borrow();
            s.len() >= SERVICE_DEPTH_MAX || s.contains(&provider) || provider == self.plugin
        });
        if refuse {
            return Err(wt::Error::Invalid("re-entrant or too deep service call".into()));
        }
        let peer = self.peers.lock().ok().and_then(|p| p.get(&provider).and_then(Weak::upgrade)).ok_or(wt::Error::Stale)?;
        let mut guard = peer.try_lock().map_err(|_| wt::Error::Invalid("provider busy".into()))?;
        CALL_STACK.with(|s| s.borrow_mut().push(self.plugin.clone()));
        let r = guard.on_service(&name, &method, &payload);
        CALL_STACK.with(|s| s.borrow_mut().pop());
        match r {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(e)) => Err(wt::Error::Invalid(e)),
            Err(trap) => Err(wt::Error::Unavailable(trap)),
        }
    }
}

fn cell(c: wh::ItemCell) -> ui::ItemCell {
    ui::ItemCell { id: c.id, item: c.item, count: c.count, price: c.price, rarity: None, enabled: c.enabled }
}

/// The server's built-in jail service (Stream W, 2026-10-21; no WIT change: plugins reach it with
/// the existing `call-service`). Methods, JSON payloads:
/// - `send` `{"player": <entity-id>, "minutes": <f32, optional; 0 = until released>}`
/// - `release` `{"player": <entity-id>}`
/// - `status` `{}` -> `{"enabled": bool, "world": "<key>", "default_minutes": f32}`
///
/// `send` / `release` need the `player.teleport` capability (they move a player between worlds);
/// `send` fails `unavailable` while `jail.enabled` is off. `OPENHL_PLUGIN_JAIL=0`: the service is not
/// offered (a call fails like any unknown service).
pub const JAIL_SERVICE: &str = "openhl.jail";

fn jail_service_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("OPENHL_PLUGIN_JAIL").map_or(true, |v| v.trim() != "0"))
}

/// A jail request's payload (see [`JAIL_SERVICE`]).
#[derive(serde::Deserialize, Debug, PartialEq)]
pub struct JailPayload {
    pub player: u64,
    #[serde(default)]
    pub minutes: Option<f32>,
}

impl Ctx {
    fn jail_service(&mut self, method: &str, payload: &[u8]) -> Result<Vec<u8>, wt::Error> {
        if !jail_service_on() {
            return Err(wt::Error::Unavailable(format!("no provider for {JAIL_SERVICE}")));
        }
        if method == "status" {
            let v = serde_json::json!({
                "enabled": crate::dungeons::jail_tuning::ENABLED.get(),
                "world": crate::dungeons::jail_tuning::WORLD.get(),
                "default_minutes": crate::dungeons::jail_tuning::DEFAULT_MINUTES.get(),
            });
            return Ok(v.to_string().into_bytes());
        }
        let release = match method {
            "send" => false,
            "release" => true,
            m => return Err(wt::Error::Invalid(format!("{JAIL_SERVICE}: unknown method {m:?} (send | release | status)"))),
        };
        self.need("player.teleport")?;
        self.running()?;
        let p: JailPayload = serde_json::from_slice(payload).map_err(|e| wt::Error::Invalid(format!("{JAIL_SERVICE}.{method}: {e}")))?;
        if p.minutes.is_some_and(|m| !m.is_finite() || !(0.0..=525_600.0).contains(&m)) {
            return Err(wt::Error::Invalid("minutes out of range (0..=525600)".into()));
        }
        if !release && !crate::dungeons::jail_tuning::ENABLED.get() {
            return Err(wt::Error::Unavailable("the jail is off (jail.enabled)".into()));
        }
        if self.hub().snap.player(p.player).is_none() {
            return Err(wt::Error::Stale);
        }
        self.push(Effect::Jail { player: p.player, minutes: p.minutes, release });
        Ok(b"{}".to_vec())
    }

    fn track_window(&self, to: u64, window: String) {
        let mut h = self.hub();
        let plugin = self.plugin.clone();
        let list = h.windows.0.entry(to).or_default();
        list.retain(|(w, _)| *w != window);
        list.push((window, plugin));
        while list.len() > limits::OPEN_WINDOWS {
            list.remove(0);
        }
    }
}

pub fn due_after(h: &Hub, w: wh::When) -> TimerDue {
    match w {
        wh::When::Ticks(t) => TimerDue::Tick(h.snap.tick.wrapping_add(t.max(1))),
        wh::When::Millis(ms) => TimerDue::Real(h.now_s + ms.max(1) as f64 / 1000.0),
        wh::When::GameMinutes(m) => TimerDue::Game(h.game_min + m.max(1) as f64),
    }
}

// ---------------------------------------------------------------------------------------------
// Content packs (`openhl:packs/packs`, docs/design/content-packs.md §5.2)
// ---------------------------------------------------------------------------------------------

use plugin_host::wit_packs as wp;
use shared::packs::{PackAudio, SCALE_MAX, SCALE_MIN};

/// Prop calls (spawn, move, remove) per plugin per second.
const PROP_OPS_PER_S: u32 = 200;

impl Ctx {
    /// The served pack and its queue, or `unavailable`.
    fn pack(&self) -> Result<(Arc<crate::packs::Pack>, crate::packs::PackQueue), wt::Error> {
        self.hub().pack.clone().ok_or_else(|| wt::Error::Unavailable("this server serves no content pack".into()))
    }

    /// The pack index of `name` as `kind` (`invalid` for an unknown name or the wrong kind).
    fn asset(pack: &crate::packs::Pack, name: &str, kind: packs::Kind) -> Result<u16, wt::Error> {
        pack.index(name, kind).ok_or_else(|| wt::Error::Invalid(format!("no {kind} {name:?} in the pack")))
    }

    /// One prop call under the per-plugin rate (`invalid` with the cap past it, as beacons do).
    fn prop_op(&self) -> Result<(), wt::Error> {
        let mut h = self.hub();
        let now = h.now_s;
        let e = h.pack_ops.entry(self.plugin.clone()).or_insert((now, 0));
        if now - e.0 >= 1.0 {
            *e = (now, 0);
        }
        if e.1 >= PROP_OPS_PER_S {
            return Err(wt::Error::Invalid(format!("at most {PROP_OPS_PER_S} prop calls per second")));
        }
        e.1 += 1;
        Ok(())
    }

    fn transform(pos: wt::Vec3, rot: wp::Quat, scale: f32) -> Result<(Vec3, Quat, f32), wt::Error> {
        let p = from_v3(pos);
        let q = Quat::from_xyzw(rot.x, rot.y, rot.z, rot.w);
        if !shared::untrusted::all_finite(&p.to_array(), shared::untrusted::MAX_COORD) {
            return Err(wt::Error::Invalid("prop position".into()));
        }
        if !q.is_finite() || q.length() < 0.5 {
            return Err(wt::Error::Invalid("prop rotation".into()));
        }
        if !(scale.is_finite() && (SCALE_MIN..=SCALE_MAX).contains(&scale)) {
            return Err(wt::Error::Invalid(format!("prop scale must be {SCALE_MIN}..={SCALE_MAX}")));
        }
        Ok((p, q.normalize(), scale))
    }
}

impl wp::Host for Ctx {
    fn play_sound(&mut self, to: wh::Target, sound: String, at: Option<wt::Vec3>, follow: Option<u64>, opts: wp::SoundOpts) -> Result<u32, wt::Error> {
        self.need("packs.audio")?;
        self.running()?;
        let (pack, queue) = self.pack()?;
        let idx = Self::asset(&pack, &sound, packs::Kind::Sound)?;
        let ids = self.targets(&to)?;
        let at = at.map(from_v3);
        if let Some(p) = at
            && !shared::untrusted::all_finite(&p.to_array(), shared::untrusted::MAX_COORD)
        {
            return Err(wt::Error::Invalid("sound position".into()));
        }
        if let Some(f) = follow
            && self.hub().snap.player(f).is_none()
        {
            return Err(wt::Error::Stale);
        }
        let handle = {
            let mut h = self.hub();
            h.pack_handle = h.pack_handle.wrapping_add(1).max(1);
            h.pack_handle
        };
        let msg = PackAudio::Play { handle, sound: idx, at, follow, volume_db: opts.volume_db, pitch: opts.pitch, max_distance: opts.max_distance, looped: opts.looped };
        // Clamped here as on the client; the per-player start rate is applied by the game thread.
        let msg = msg.cleaned().ok_or_else(|| wt::Error::Invalid("sound parameters".into()))?;
        queue.push(crate::packs::Op::Audio { to: ids, msg });
        Ok(handle)
    }

    fn stop_sound(&mut self, to: wh::Target, handle: u32, fade_ms: u32) {
        let Ok((_, queue)) = self.pack() else { return };
        if self.need("packs.audio").is_err() {
            return;
        }
        if let Ok(ids) = self.targets(&to) {
            queue.push(crate::packs::Op::Audio { to: ids, msg: PackAudio::Stop { handle, fade_ms: fade_ms.min(shared::packs::FADE_MS_MAX) } });
        }
    }

    fn play_music(&mut self, to: wh::Target, track: String, fade_ms: u32, looped: bool) -> Result<(), wt::Error> {
        self.need("packs.audio")?;
        self.running()?;
        let (pack, queue) = self.pack()?;
        let idx = Self::asset(&pack, &track, packs::Kind::Music)?;
        let ids = self.targets(&to)?;
        queue.push(crate::packs::Op::Music { to: ids, track: Some(idx), fade_ms: fade_ms.min(shared::packs::FADE_MS_MAX), looped });
        Ok(())
    }

    fn stop_music(&mut self, to: wh::Target, fade_ms: u32) {
        let Ok((_, queue)) = self.pack() else { return };
        if self.need("packs.audio").is_err() {
            return;
        }
        if let Ok(ids) = self.targets(&to) {
            queue.push(crate::packs::Op::Music { to: ids, track: None, fade_ms: fade_ms.min(shared::packs::FADE_MS_MAX), looped: false });
        }
    }

    fn spawn_prop(&mut self, p: wp::Prop) -> Result<u64, wt::Error> {
        self.need("packs.props")?;
        self.running()?;
        let (pack, queue) = self.pack()?;
        let model = Self::asset(&pack, &p.model, packs::Kind::Model)?;
        let texture = p.texture.as_deref().map(|t| Self::asset(&pack, t, packs::Kind::Image)).transpose()?;
        let (pos, rot, scale) = Self::transform(p.pos, p.rot, p.scale)?;
        self.prop_op()?;
        let id = queue.reserve().ok_or_else(|| wt::Error::Invalid(format!("at most {} props per server", shared::packs::MAX_PROPS)))?;
        self.hub().pack_props.insert(id, self.plugin.clone());
        queue.push(crate::packs::Op::Spawn { id, spec: crate::packs::PropSpec { model, texture, pos, rot, scale, collide: p.collide }, owner: Some(self.plugin.clone()) });
        Ok(id)
    }

    fn move_prop(&mut self, id: u64, pos: wt::Vec3, rot: wp::Quat, scale: f32) -> Result<(), wt::Error> {
        self.need("packs.props")?;
        let (_, queue) = self.pack()?;
        if self.hub().pack_props.get(&id).map(String::as_str) != Some(self.plugin.as_str()) {
            return Err(wt::Error::Stale);
        }
        let (pos, rot, scale) = Self::transform(pos, rot, scale)?;
        self.prop_op()?;
        queue.push(crate::packs::Op::Move { id, pos, rot, scale });
        Ok(())
    }

    fn remove_prop(&mut self, id: u64) {
        let Ok((_, queue)) = self.pack() else { return };
        let mine = self.hub().pack_props.get(&id).map(String::as_str) == Some(self.plugin.as_str());
        if mine && self.prop_op().is_ok() {
            self.hub().pack_props.remove(&id);
            queue.push(crate::packs::Op::Remove { id });
        }
    }

    fn cell_icon(&mut self, to: u64, window: String, cell: String, image: String) -> Result<(), wt::Error> {
        let (pack, _) = self.pack()?;
        let idx = Self::asset(&pack, &image, packs::Kind::Image)?;
        if self.hub().windows.owner(to, &window) != Some(self.plugin.as_str()) {
            return Err(wt::Error::Invalid(format!("window {window} isn't open")));
        }
        if cell.is_empty() || cell.len() > 64 {
            return Err(wt::Error::Invalid("cell id".into()));
        }
        self.ui_to(to, PluginUi::Patch { window, ops: vec![ui::PatchOp::SetIcon { cell, image: idx }] })
    }
}
