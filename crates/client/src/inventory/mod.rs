//! Gear / inventory / vendors / potions (roadmap item 7, docs/design/gear-inventory.md): the
//! `I` screen — carried items, equipped slots, and a vendor browser — built the same way the
//! map screen is (`crate::floo::map_ui`): a full-screen panel toggled by a key, rebuilt from
//! resources that the network messages update, themed with `crate::ui_theme`. Networked-only
//! (server-authoritative — see `shared::inventory` and `server::inventory`).

#![allow(clippy::too_many_arguments, clippy::type_complexity)]

pub mod ui;

use bevy::prelude::*;
use lightyear::prelude::*;
use shared::{
    inventory::{BuyItem, EquipItem, InventorySync, SellItem, TradeResult, UnequipSlot, UseItem, UseResult, VendorCatalog, VendorList, VendorOpen, VendorListRequest, consumable},
    net::ReliableChannel,
};

use super::net::NetClient;

/// Bot scripts (`net::bot`) have no UI/mouse to click; `vendorlist` / `vendoropen` / `buy` /
/// `sell` / `equip` / `useitem` steps push here instead (same posture as `floo::BotUiCmd`): the
/// exact same network messages a real `I`-screen click sends (`ui::clicks`), with no OS input
/// injection and no UI rendering needed to verify the server round trip.
#[derive(Resource, Default)]
pub struct PendingInvBot(pub Vec<InvBotCmd>);

#[derive(Clone, Debug)]
pub enum InvBotCmd {
    /// Opens the `I` screen exactly like pressing `I` (`ui::toggle`'s own posture:
    /// `InvUiState.open` + the root node's `Display`), so a windowed bot can screenshot it; the
    /// existing `ui::request_vendor_list` system then fires the vendor list on its own the next
    /// frame, the same as a real player opening the screen.
    Open,
    VendorList,
    VendorOpen(String),
    Buy(String, String),
    Sell(String),
    Equip(String),
    Unequip(u8),
    UseItem(String),
    /// HL's real screens (`crate::hlui`): vendor screen on a vendor (+ Sell tab), select an
    /// item on it, the inventory/gear screen, close whichever is open.
    HlVendor(String, bool),
    HlSelect(String),
    HlInventory,
    /// rc101: HL's inventory screen on its items (potions) page, this item selected.
    HlItems(Option<String>),
    /// rc167: HL's gear screen on this slot (`GearSlot::ALL` index), this piece selected.
    HlGear(usize, Option<String>),
    HlClose,
}

/// The `I` screen's / HL vendor screen's requests, one sender per message (shared by the windowed
/// bot path [`apply_bot_inv`] and the headless one, `net::bot_headless`).
#[derive(bevy::ecs::system::SystemParam)]
pub(crate) struct InvSenders<'w, 's> {
    list_tx: Query<'w, 's, &'static mut MessageSender<VendorListRequest>, With<NetClient>>,
    open_tx: Query<'w, 's, &'static mut MessageSender<VendorOpen>, With<NetClient>>,
    buy_tx: Query<'w, 's, &'static mut MessageSender<BuyItem>, With<NetClient>>,
    sell_tx: Query<'w, 's, &'static mut MessageSender<SellItem>, With<NetClient>>,
    equip_tx: Query<'w, 's, &'static mut MessageSender<EquipItem>, With<NetClient>>,
    unequip_tx: Query<'w, 's, &'static mut MessageSender<UnequipSlot>, With<NetClient>>,
    use_tx: Query<'w, 's, &'static mut MessageSender<UseItem>, With<NetClient>>,
}

impl InvSenders<'_, '_> {
    /// Sends what `cmd` sends on the wire (the same message a click sends); `cmd` back if it is a
    /// screen-only command (open / select / close).
    pub(crate) fn send(&mut self, cmd: InvBotCmd, browser: &mut VendorBrowser) -> Option<InvBotCmd> {
        match cmd {
            InvBotCmd::VendorList => {
                if let Ok(mut tx) = self.list_tx.single_mut() {
                    tx.send::<ReliableChannel>(VendorListRequest);
                    browser.requested = true;
                }
            }
            InvBotCmd::VendorOpen(id) => {
                browser.open = Some(id.clone());
                if let Ok(mut tx) = self.open_tx.single_mut() {
                    tx.send::<ReliableChannel>(VendorOpen(id));
                }
            }
            InvBotCmd::Buy(vendor_id, item_id) => {
                if let Ok(mut tx) = self.buy_tx.single_mut() {
                    tx.send::<ReliableChannel>(BuyItem { vendor_id, item_id, qty: 1 });
                }
            }
            InvBotCmd::Sell(item_id) => {
                if let Ok(mut tx) = self.sell_tx.single_mut() {
                    tx.send::<ReliableChannel>(SellItem { item_id, qty: 1 });
                }
            }
            InvBotCmd::Equip(item_id) => {
                if let Ok(mut tx) = self.equip_tx.single_mut() {
                    tx.send::<ReliableChannel>(EquipItem(item_id));
                }
            }
            InvBotCmd::Unequip(slot) => {
                if let Ok(mut tx) = self.unequip_tx.single_mut() {
                    tx.send::<ReliableChannel>(UnequipSlot(slot));
                }
            }
            InvBotCmd::UseItem(item_id) => {
                if let Ok(mut tx) = self.use_tx.single_mut() {
                    tx.send::<ReliableChannel>(UseItem(item_id));
                }
            }
            other => return Some(other),
        }
        None
    }
}

fn apply_bot_inv(
    mut pending: ResMut<PendingInvBot>,
    mut state: ResMut<ui::InvUiState>,
    mut root: Query<&mut Node, With<ui::InvRoot>>,
    mut senders: InvSenders,
    mut browser: ResMut<VendorBrowser>,
    hl: Option<ResMut<crate::hlui::vendor::HlUiBot>>,
) {
    let mut hl = hl;
    for cmd in pending.0.drain(..) {
        info!("bot inv: {cmd:?}");
        let Some(cmd) = senders.send(cmd, &mut browser) else { continue };
        match cmd {
            InvBotCmd::Open => {
                state.open = true;
                if let Ok(mut node) = root.single_mut() {
                    node.display = Display::Flex;
                }
            }
            InvBotCmd::VendorList | InvBotCmd::VendorOpen(_) | InvBotCmd::Buy(..) | InvBotCmd::Sell(_) | InvBotCmd::Equip(_) | InvBotCmd::Unequip(_) | InvBotCmd::UseItem(_) => {}
            InvBotCmd::HlVendor(id, sell) => {
                if let Some(h) = hl.as_mut() {
                    h.0.push(crate::hlui::vendor::HlUiBotCmd::Vendor { id, sell });
                }
            }
            InvBotCmd::HlSelect(id) => {
                if let Some(h) = hl.as_mut() {
                    h.0.push(crate::hlui::vendor::HlUiBotCmd::Select(id));
                }
            }
            InvBotCmd::HlInventory => {
                if let Some(h) = hl.as_mut() {
                    h.0.push(crate::hlui::vendor::HlUiBotCmd::Inventory);
                }
            }
            InvBotCmd::HlItems(sel) => {
                if let Some(h) = hl.as_mut() {
                    h.0.push(crate::hlui::vendor::HlUiBotCmd::Items(sel));
                }
            }
            InvBotCmd::HlGear(slot, sel) => {
                if let Some(h) = hl.as_mut() {
                    h.0.push(crate::hlui::vendor::HlUiBotCmd::Gear(slot, sel));
                }
            }
            InvBotCmd::HlClose => {
                if let Some(h) = hl.as_mut() {
                    h.0.push(crate::hlui::vendor::HlUiBotCmd::Close);
                }
            }
        }
    }
}

/// This client's own copy of the server's [`InventorySync`] (money, carried items, equipped
/// `GearID`s per slot — `shared::appearance::GearSlot::ALL` order).
#[derive(Resource, Default, Clone)]
pub struct PlayerInventory {
    pub money: u32,
    pub items: Vec<shared::inventory::ItemStack>,
    pub equipped: [Option<String>; 6],
    /// Economy Stage F: gear instances (Loom-worked or bound pieces).
    pub gear: Vec<shared::inventory::GearInst>,
}

/// Every known vendor (id, display name) and, once opened, its stock.
#[derive(Resource, Default)]
pub struct VendorBrowser {
    pub vendors: Vec<(String, String)>,
    pub requested: bool,
    pub open: Option<String>,
    pub catalog: Option<VendorCatalog>,
    /// rc168-gather: the last refused open's vendor id (a screen opened by owl closes on it).
    pub refused: Option<String>,
}

/// The last server reply, shown as a small feedback line (cleared after a few seconds).
#[derive(Resource, Default)]
pub struct LastFeedback(pub Option<(String, f32)>);

pub struct InventoryClientPlugin;

impl Plugin for InventoryClientPlugin {
    fn build(&self, app: &mut App) {
        // HL's real vendor / inventory / HUD screens (docs/design/hl-ui.md); `OPENHL_HLUI=0` = the
        // hand-built ones below only.
        if crate::hlui::enabled() {
            app.add_plugins(crate::hlui::HlScreensPlugin);
        }
        app.init_resource::<PlayerInventory>()
            .init_resource::<VendorBrowser>()
            .init_resource::<LastFeedback>()
            .init_resource::<PendingInvBot>()
            .init_resource::<ui::InvUiState>()
            .add_systems(Startup, ui::build_root)
            .add_systems(
                Update,
                (
                    receive_sync,
                    receive_vendor_list,
                    receive_vendor_catalog,
                    receive_results,
                    ui::toggle,
                    ui::request_vendor_list,
                    apply_bot_inv,
                    ui::clicks,
                    ui::rebuild,
                )
                    .chain()
                    .in_set(super::net::NetSet),
            );
    }
}

pub(crate) fn receive_sync(mut inv: ResMut<PlayerInventory>, mut client: Query<&mut MessageReceiver<InventorySync>, With<NetClient>>) {
    let Ok(mut rx) = client.single_mut() else { return };
    if let Some(s) = rx.receive().last() {
        info!("inventory: sync {} galleons, {} item stack(s), equipped {:?}", s.money, s.items.len(), s.equipped);
        inv.money = s.money;
        inv.items = s.items;
        inv.equipped = s.equipped;
        inv.gear = s.gear;
    }
}

pub(crate) fn receive_vendor_list(mut browser: ResMut<VendorBrowser>, mut client: Query<&mut MessageReceiver<VendorList>, With<NetClient>>) {
    let Ok(mut rx) = client.single_mut() else { return };
    if let Some(VendorList(v)) = rx.receive().last() {
        info!("inventory: vendor list ({} vendors): {:?}", v.len(), v.iter().map(|(id, _)| id).collect::<Vec<_>>());
        browser.vendors = v;
    }
}

pub(crate) fn receive_vendor_catalog(time: Res<Time<Real>>, mut feedback: ResMut<LastFeedback>, mut browser: ResMut<VendorBrowser>, mut client: Query<&mut MessageReceiver<VendorCatalog>, With<NetClient>>) {
    let Ok(mut rx) = client.single_mut() else { return };
    if let Some(c) = rx.receive().last() {
        // Shopkeeper proximity (2026-10-02): the server refuses `VendorOpen` from out of range
        // (`server::inventory::near_vendor`) with `ok: false` instead of an empty catalog, so this
        // doesn't render as "this shop has nothing for sale" — same feedback line trades use.
        if !c.ok {
            info!("inventory: vendor {} refused: {}", c.vendor_id, c.reason);
            feedback.0 = Some((format!("Can't trade: {}", c.reason), time.elapsed_secs()));
            browser.refused = Some(c.vendor_id);
            return;
        }
        browser.refused = None;
        info!("inventory: vendor {} catalog ({} item(s)): {:?}", c.vendor_id, c.lines.len(), c.lines.iter().map(|l| &l.item_id).collect::<Vec<_>>());
        browser.open = Some(c.vendor_id.clone());
        browser.catalog = Some(c);
    }
}

pub(crate) fn receive_results(
    time: Res<Time<Real>>,
    mut feedback: ResMut<LastFeedback>,
    mut use_rx: Query<&mut MessageReceiver<UseResult>, With<NetClient>>,
    mut trade_rx: Query<&mut MessageReceiver<TradeResult>, With<NetClient>>,
) {
    let now = time.elapsed_secs();
    if let Ok(mut rx) = use_rx.single_mut() {
        for r in rx.receive() {
            let msg = if r.ok {
                consumable(&r.item_id).map(|d| format!("Used {}", d.name)).unwrap_or_else(|| format!("Used {}", r.item_id))
            } else {
                format!("Can't {} {}: {}", if is_gear(&r.item_id) { "wear" } else { "use" }, display_label(&r.item_id), r.reason)
            };
            info!("inventory: {msg}");
            feedback.0 = Some((msg, now));
        }
    }
    if let Ok(mut rx) = trade_rx.single_mut() {
        for r in rx.receive() {
            let msg = if r.ok { "Trade complete".to_owned() } else { format!("Trade refused: {}", r.reason) };
            info!("inventory: {msg}");
            feedback.0 = Some((msg, now));
        }
    }
}

// ---------------------------------------------------------------------------
// Cosmetic-only item display (never authoritative — the server is; see the module doc)
// ---------------------------------------------------------------------------

/// HL gear ids are `<Slot>_<NNN>_<Rarity>` (e.g. `Back_002_Rare`, confirmed live against
/// `GearItems`): cheap enough to read straight off the string for a UI label, no DB needed. rc167: a rolled
/// piece (`<GearID>~<defence>.<damage>`) reads its `GearID`.
pub fn gear_rarity(gear_id: &str) -> Option<shared::inventory::Rarity> {
    use shared::inventory::Rarity;
    let suffix = shared::inventory::split_roll(gear_id).0.rsplit('_').next()?;
    Some(match suffix {
        "Basic" => Rarity::Basic,
        "Common" => Rarity::Common,
        "Rare" => Rarity::Rare,
        "Epic" => Rarity::Epic,
        "Legendary" => Rarity::Legendary,
        _ => return None,
    })
}

pub fn gear_slot_guess(gear_id: &str) -> Option<&'static str> {
    shared::inventory::gear_slot_of_id(gear_id).map(|s| s.key())
}

/// Is `item_id` a gear piece (has a slot-shaped id) or a plain stackable item?
pub fn is_gear(item_id: &str) -> bool {
    gear_slot_guess(item_id).is_some()
}

/// rc167: a gear piece's (defence, damage) %: its id's roll, else its rarity's fixed roll (what the server adds).
pub fn gear_stats(item_id: &str) -> Option<(u8, u8)> {
    let r = gear_rarity(item_id).filter(|_| is_gear(item_id))?;
    Some(shared::inventory::gear_roll(item_id, r))
}

/// rc167: the two numbers a piece shows (`Defence 7 · Damage 3`).
pub fn stats_line(item_id: &str) -> Option<String> {
    gear_stats(item_id).map(|(d, o)| format!("Defence {d} \u{b7} Damage {o}"))
}

/// rc167: a gear description led by the piece's two numbers on their own line (anything else: `desc` as it is).
pub fn with_stats(item_id: &str, desc: &str) -> String {
    match stats_line(item_id) {
        Some(s) if desc.is_empty() => s,
        Some(s) => format!("{s}\n{desc}"),
        None => desc.to_owned(),
    }
}

/// A readable label: a curated consumable name, else (gear without HL's name at hand) the slot's title, else the
/// raw id with underscores turned to spaces.
pub fn display_label(item_id: &str) -> String {
    if let Some(def) = consumable(item_id) {
        return def.name.to_owned();
    }
    if let Some(slot) = shared::inventory::gear_slot_of_id(item_id) {
        return shared::inventory::slot_word(slot).to_owned();
    }
    item_id.replace('_', " ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use shared::inventory::Rarity;

    /// rc167: a rolled id reads as its HL piece; no HL name -> the slot's title, never "Legendary"; the numbers shown
    /// are what the server adds.
    #[test]
    fn rolled_gear_labels() {
        assert_eq!(gear_rarity("Hand_001_Legendary~7.3"), Some(Rarity::Legendary));
        assert_eq!(gear_slot_guess("Hand_001_Legendary~7.3"), Some("Hand"));
        assert_eq!(gear_stats("Hand_001_Legendary~7.3"), Some((7, 3)));
        assert_eq!(gear_stats("Hand_001_Legendary"), Some((6, 6)), "a piece from before rolls");
        assert_eq!(gear_stats("Moonstone"), None);
        assert_eq!(stats_line("Back_002_Rare~3.1").as_deref(), Some("Defence 3 \u{b7} Damage 1"));
        assert_eq!(display_label("Back_013_Legendary~4.4"), "Cloaks and Robes");
        assert!(!display_label("Hand_001_Legendary").contains("Legendary"));
        assert_eq!(display_label("Moon_stone"), "Moon stone");
        assert_eq!(with_stats("Back_002_Rare~3.1", "A robe"), "Defence 3 \u{b7} Damage 1\nA robe");
        assert_eq!(with_stats("Moonstone", "A stone"), "A stone");
    }
}
