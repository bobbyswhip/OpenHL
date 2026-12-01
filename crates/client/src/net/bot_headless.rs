//! rc81: what a headless bot (`net::bot::run_headless`) lacked to play the economy and world loops
//! a player's screens drive. The windowed client's screens own these queues; a headless bot has
//! none of those plugins, so its `buy` / `sell` / `useitem` / `floo` / `use` / `say` steps were
//! queued and never sent. This plugin drains the same queues and sends the same messages the
//! screens send (no server shortcuts, no OS input):
//!
//! - **Shop** ([`crate::inventory::PendingInvBot`]): `vendorlist`, `vendoropen`, `buy`, `sell`,
//!   `equip`, `unequip`, `useitem` through [`crate::inventory::InvSenders`] (the `I` screen's own
//!   senders); `vendorui <id>` is the HL vendor screen opening (its `VendorOpen`). The inventory,
//!   vendor list / catalog and trade / use replies are kept and logged as the windowed client does.
//! - **Floo** ([`crate::floo::PendingBotUi`]): `floo <point>` sends the map screen's `FlooRequest`.
//! - **Use** ([`crate::collect::PendingUse`]): `use` presses E on the nearest chest / collectible /
//!   trial piece within the objects module's reach, read from the region object lists the server
//!   loads too (a headless bot has no objects module), as `collect::send_use_requests` would.
//! - **Chat** ([`crate::hlui::chat::HlChat`]'s bot queue): `say <line>` goes through the same
//!   local-command routing as the chat input (`/ex`, `/trade`, `/owl`, `/stall visit`, ...), a
//!   social action, else a `ChatSend`; `/stall visit <name>` sends the HL vendor screen's
//!   `VendorOpen` on that stall. Chat lines from the server are logged (`chat:`).
//!
//! Real players are untouched: this plugin is only added by `run_headless` (`--bot ... --headless`).

#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::{collections::HashMap, path::PathBuf};

use avian3d::prelude::Position;
use bevy::prelude::*;
use lightyear::prelude::*;
use serde_json::Value;
use shared::{
    inventory::VendorOpen,
    net::{FlooRequest, ObjectUseRequest, PlayerWorld, ReliableChannel},
    plugin_ui::{ChatChannel, ChatLine, ChatSend},
    worldcol::WorldCollision,
};

use super::NetClient;
use crate::camera::LocalPlayer;
use crate::inventory::{InvBotCmd, InvSenders, LastFeedback, PendingInvBot, PlayerInventory, VendorBrowser};

/// The objects module's E reach (`objects::ObjectSettings::interact_radius`).
const USE_REACH_M: f32 = 3.0;
/// Regions whose objects a `use` step reads (the server's door / collectible load radius).
const USE_LOAD_RADIUS_M: f32 = 40.0;
/// Object families an E press sends to the server (`collect::send_use_requests`: chests,
/// collectibles, Merlin Trial pieces; doors and gates stay proximity-driven).
const USE_FAMILIES: [&str; 5] = ["chest", "collectible", "demiguise", "trial_lumos", "trial_pulley"];

pub struct HeadlessBridgePlugin;

impl Plugin for HeadlessBridgePlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<PlayerInventory>()
            .init_resource::<VendorBrowser>()
            .init_resource::<LastFeedback>()
            .init_resource::<PendingInvBot>()
            .init_resource::<crate::floo::PendingBotUi>()
            .init_resource::<crate::collect::PendingUse>()
            .init_resource::<crate::hlui::chat::HlChat>()
            .init_resource::<UseObjects>()
            .add_systems(
                Update,
                (
                    (crate::inventory::receive_sync, crate::inventory::receive_vendor_list, crate::inventory::receive_vendor_catalog, crate::inventory::receive_results, send_inv).chain(),
                    send_floo,
                    send_use,
                    (send_chat, log_chat).chain(),
                )
                    .in_set(super::NetSet),
            );
    }
}

/// Shop / bag steps: the `I` screen's senders; the HL vendor screen opening is its `VendorOpen`.
fn send_inv(mut pending: ResMut<PendingInvBot>, mut senders: InvSenders, mut browser: ResMut<VendorBrowser>, connected: Query<(), (With<NetClient>, With<Connected>)>) {
    if pending.0.is_empty() || connected.is_empty() {
        return;
    }
    for cmd in std::mem::take(&mut pending.0) {
        info!("bot inv: {cmd:?}");
        match senders.send(cmd, &mut browser) {
            None => {}
            Some(InvBotCmd::HlVendor(id, _)) => {
                let _ = senders.send(InvBotCmd::VendorOpen(id), &mut browser);
            }
            Some(other) => info!("bot inv: {other:?} is a screen-only step (headless: nothing to send)"),
        }
    }
}

/// `floo <point>`: the map screen's `FlooRequest` (`floo::travel::send_requests`).
fn send_floo(mut pending: ResMut<crate::floo::PendingBotUi>, mut links: Query<&mut MessageSender<FlooRequest>, (With<NetClient>, With<Connected>)>) {
    if pending.0.is_empty() {
        return;
    }
    let Ok(mut tx) = links.single_mut() else { return };
    for cmd in std::mem::take(&mut pending.0) {
        match cmd {
            crate::floo::BotUiCmd::Floo(name) => {
                info!("bot floo: travel to {name}");
                tx.send::<ReliableChannel>(FlooRequest(name));
            }
            other => info!("bot floo: {other:?} is a screen-only step (headless: nothing to send)"),
        }
    }
}

/// Region object lists read so far (detail dir -> usable objects: id, family, position).
#[derive(Resource, Default)]
struct UseObjects(HashMap<PathBuf, Vec<(String, String, Vec3)>>);

/// The usable objects (id, family, position) in one region's `objects.json`.
fn usable_objects(v: &Value) -> Vec<(String, String, Vec3)> {
    v.get("objects")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|o| {
            let fam = o.get("family")?.as_str()?;
            if !USE_FAMILIES.contains(&fam) {
                return None;
            }
            let t = o.get("t")?.as_array()?;
            let f = |i: usize| t.get(i).and_then(Value::as_f64).map(|x| x as f32);
            Some((o.get("id")?.as_str()?.to_owned(), fam.to_owned(), Vec3::new(f(0)?, f(1)?, f(2)?)))
        })
        .collect()
}

/// The nearest usable object within [`USE_REACH_M`] of `at` (the body), from the given objects.
fn nearest_usable<'a>(objs: impl Iterator<Item = &'a (String, String, Vec3)>, at: Vec3) -> Option<(&'a str, &'a str, f32)> {
    objs.map(|(id, fam, p)| (id.as_str(), fam.as_str(), p.distance(at))).filter(|o| o.2 <= USE_REACH_M).min_by(|a, b| a.2.total_cmp(&b.2))
}

/// `use`: E on the nearest chest / collectible / trial piece in reach (`collect::apply_bot_use` +
/// `send_use_requests`, with the region object lists in place of the objects module's entities).
fn send_use(
    mut pending: ResMut<crate::collect::PendingUse>,
    mut cache: ResMut<UseObjects>,
    wc: Option<Res<WorldCollision>>,
    me: Query<(&Position, Option<&PlayerWorld>), With<LocalPlayer>>,
    mut client: Query<&mut MessageSender<ObjectUseRequest>, (With<NetClient>, With<Connected>)>,
    mut own_index: Local<Option<Option<shared::worldcol::WorldIndex>>>,
) {
    if pending.0 == 0 {
        return;
    }
    let (Ok((pos, world)), Ok(mut tx)) = (me.single(), client.single_mut()) else { return };
    pending.0 -= 1;
    // From the body, as `collect::apply_bot_use` measures from the player's transform.
    let me_at = pos.0;
    let mut dirs: Vec<PathBuf> = vec![];
    // A bot without `--world` has no collision index: the world's own region list (loaded once).
    let index = match wc.as_deref() {
        Some(wc) => Some(&*wc.index),
        None => own_index
            .get_or_insert_with(|| {
                let Some(dir) = crate::world::stream::resolve_world(None).ok().flatten() else {
                    warn!("bot use: no world to read objects from (run the bot with --world)");
                    return None;
                };
                shared::worldcol::WorldIndex::load(&dir).map_err(|e| warn!("bot use: no region index in {}: {e}", dir.display())).ok()
            })
            .as_ref(),
    };
    if let Some(index) = index {
        for r in &index.regions {
            if let Some(dir) = &r.detail
                && r.bounds.is_none_or(|b| shared::worldcol::aabb_dist(pos.0, b) < USE_LOAD_RADIUS_M)
            {
                dirs.push(dir.clone());
            }
        }
    }
    if let Some(PlayerWorld::Dungeon(k)) = world
        && let Ok(dir) = crate::world::direct::enter_dungeon(k)
    {
        dirs.push(dir.join("regions").join("dungeon").join("detail"));
    }
    for dir in &dirs {
        if !cache.0.contains_key(dir) {
            // The direct runtime world writes a region's tier on demand (the dungeon one is written on entry).
            if !dir.join("objects.json").is_file()
                && let Err(e) = crate::world::direct::ensure(dir)
            {
                warn!("bot use: {}: {e:#}", dir.display());
            }
            let objs = std::fs::read(dir.join("objects.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).map(|v| usable_objects(&v)).unwrap_or_default();
            cache.0.insert(dir.clone(), objs);
        }
    }
    match nearest_usable(dirs.iter().filter_map(|d| cache.0.get(d)).flatten(), me_at) {
        Some((id, fam, d)) => {
            info!("bot use: {fam} {id} at {d:.1} m");
            tx.send::<ReliableChannel>(ObjectUseRequest(id.to_owned()));
        }
        None => warn!("bot use: nothing to use within {USE_REACH_M} m ({} region object list(s) read)", dirs.len()),
    }
}

/// `say <line>` / `chatopen` + `chatsend`: the chat input's routing (`hlui::chat::local_command`,
/// a social action, else said nearby).
fn send_chat(
    mut chat: ResMut<crate::hlui::chat::HlChat>,
    mut send: Query<&mut MessageSender<ChatSend>, (With<NetClient>, With<Connected>)>,
    mut social: Option<ResMut<crate::social::PendingSocial>>,
    mut vendor: Query<&mut MessageSender<VendorOpen>, (With<NetClient>, With<Connected>)>,
    mut draft: Local<String>,
) {
    use crate::hlui::chat::BotChat;
    // Not connected yet: the steps stay queued.
    if send.is_empty() {
        return;
    }
    for c in std::mem::take(&mut chat.bot) {
        let line = match c {
            BotChat::Open(t) => {
                *draft = t;
                None
            }
            BotChat::Send => Some(std::mem::take(&mut *draft)),
            BotChat::Tab => None,
            BotChat::Say(t) => Some(t),
        };
        let Some(text) = line.map(|t| t.trim().chars().take(shared::plugin_ui::limits::CHAT_CHARS).collect::<String>()).filter(|t| !t.is_empty()) else { continue };
        info!("bot chat: {text:?}");
        if crate::hlui::chat::local_command(&text) {
            continue;
        }
        if let (Some(req), Some(p)) = (crate::social::intercept(&text), social.as_mut()) {
            p.0.push(req);
            continue;
        }
        for mut s in send.iter_mut() {
            s.send::<ReliableChannel>(ChatSend { channel: ChatChannel::Say, to: None, text: text.clone() });
        }
    }
    // `/stall visit <name>`: the HL vendor screen opens on the stall with its `VendorOpen`.
    for name in crate::hlui::stall::take_visits() {
        info!("bot chat: visiting {name}'s stall");
        for mut tx in vendor.iter_mut() {
            tx.send::<ReliableChannel>(VendorOpen(crate::hlui::stall::vendor_id(&name)));
        }
    }
}

/// The server's chat lines (command replies, whispers, system lines) in the bot's log.
fn log_chat(mut rx: Query<&mut MessageReceiver<ChatLine>, With<NetClient>>) {
    for mut r in rx.iter_mut() {
        for l in r.receive() {
            info!("chat: [{:?}] {}{}", l.channel, l.from.map(|f| format!("{f}: ")).unwrap_or_default(), l.text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The plugin's systems initialise in a headless app (no window, no UI plugins), and a queued
    /// shop / Floo / use / chat step with no link yet stays queued (sent once connected).
    #[test]
    fn bridge_initialises_and_keeps_steps_until_connected() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).init_resource::<crate::social::PendingSocial>().add_plugins(HeadlessBridgePlugin);
        app.world_mut().resource_mut::<PendingInvBot>().0.push(InvBotCmd::Buy("AlbieWeekes".into(), "ITEM_BroomWindWisp".into()));
        app.world_mut().resource_mut::<crate::floo::PendingBotUi>().0.push(crate::floo::BotUiCmd::Floo("FT_HW_Greenhouses".into()));
        app.world_mut().resource_mut::<crate::collect::PendingUse>().0 += 1;
        app.world_mut().resource_mut::<crate::hlui::chat::HlChat>().bot.push(crate::hlui::chat::BotChat::Say("/stall open".into()));
        app.update();
        app.update();
        assert_eq!(app.world().resource::<PendingInvBot>().0.len(), 1);
        assert_eq!(app.world().resource::<crate::floo::PendingBotUi>().0.len(), 1);
        assert_eq!(app.world().resource::<crate::collect::PendingUse>().0, 1);
        assert_eq!(app.world().resource::<crate::hlui::chat::HlChat>().bot.len(), 1);
    }

    /// `use` picks the nearest chest / collectible / trial piece in reach from a region's object list,
    /// never a door or something out of reach.
    #[test]
    fn use_picks_the_nearest_usable_in_reach() {
        let v = serde_json::json!({"objects": [
            {"id": "door1", "family": "door", "t": [0.5, 0.0, 0.0, 0, 0, 0, 1]},
            {"id": "far_chest", "family": "chest", "t": [10.0, 0.0, 0.0, 0, 0, 0, 1]},
            {"id": "chest2", "family": "chest", "t": [2.0, 0.0, 0.0, 0, 0, 0, 1]},
            {"id": "page", "family": "collectible", "t": [0.0, 0.0, 1.5, 0, 0, 0, 1]},
        ]});
        let objs = usable_objects(&v);
        assert_eq!(objs.len(), 3, "the door is not E-usable: {objs:?}");
        let (id, fam, _) = nearest_usable(objs.iter(), Vec3::ZERO).expect("one in reach");
        assert_eq!((id, fam), ("page", "collectible"));
        assert!(nearest_usable(objs.iter(), Vec3::new(30.0, 0.0, 0.0)).is_none());
    }
}
