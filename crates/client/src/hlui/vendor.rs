//! HL's own shop screen (`UI_BP_Vendor`) bound to our server-authoritative vendor data
//! (docs/design/gear-inventory.md). `Esc` closes, `Tab` / the nav bar switches Buy and Sell,
//! `PageUp`/`PageDown` cycle vendors.
//!
//! **Shopkeepers in their shops (2026-10-02).** Vendors are now physical NPCs
//! (`NpcKind::Vendor`, placed by the ordinary M4a schedule system — see
//! `shared::ambient::NpcKind::from_subtype` and `server::population`): [`track_vendor_prompt`]
//! shows HL's `UI_BP_InteractButton` over the nearest one within [`INTERACT_M`] (same posture as
//! `floo::prompt`'s Floo Flame), and `E` ([`vendor_interact_key`]) opens *that* shopkeeper's
//! screen — the server independently re-checks the same distance
//! (`server::inventory::near_vendor`) before replying, so a hacked client gains nothing. `J` is
//! now the dev/admin fallback only: it still sends `VendorOpen` (useful at a console with
//! `OPENHL_DEV_VENDOR_ANYWHERE=1` set, matching the server's own env override), but does nothing
//! for anyone else since the server refuses it from out of range.
//!
//! HL's layout, art, fonts, strings and animations; our behaviour, bound by widget name:
//! - `VendorShopName` / `VendorShopIcon`: HL's `VendorShopName_<id>` string and
//!   `UI_T_VendorShopIcon_<id>` art; `categoryText`: `Menu_Buy_Items` / `Menu_Sell_Items`;
//!   `MoneyBar/GalleonsText`: our galleons.
//! - `VendorVerticalBox` / `PlayerVerticalBox` (in HL's `ContentSwitcher`): one
//!   `UI_BP_Vendor_ItemGroup` per HL vendor category (`VendorCategory_*`), its `ItemGrid`
//!   filled with `UI_BP_InventoryIconButton`s (HL's icon, count, selection border) 4 per row
//!   (the blueprint's own `icon_stride`).
//! - `itemDetails` (`UI_BP_FG_VendorDetails`): the selected item's HL name, rarity,
//!   description and price.
//! - `ErrorMessageOverlay` + HL's `TriggerErrorMessage` animation: refused trades.
//! - `Legend/ParentLegendPanel`: `UI_BP_LegendItem` key hints.
//!
//! Clicking an item selects it; clicking it again (or `F` / `Enter`) buys / sells one —
//! each the same `BuyItem` / `SellItem` request the old screen sent (the server decides).
//!
//! Stream G (2026-10-21): the same screen is the **Gringotts vault** when the shopkeeper is the goblin
//! banker (`shared::bank::BANKER_ID`): its first tab lists the account's vault (click twice / `F` to
//! withdraw one), its second the bag (deposit one), `G` / `H` deposit / withdraw
//! [`shared::bank::GOLD_STEP`] galleons; every move is a `BankRequest` the server checks and stores.
//! At Ollivanders, `W` opens the wand creator (`crate::restyle`).

use std::collections::HashSet;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use lightyear::prelude::*;
use shared::{
    ambient::NpcKind,
    bank::{BankRequest, BankSync, GOLD_STEP, is_banker},
    inventory::{BuyItem, Rarity, SellItem, VendorListRequest, VendorOpen},
    net::{Npc, PlayerName, ReliableChannel},
};

use super::HlUi;
use super::anim::HlAnimPlayer;
use super::build::{HlInstance, desired_size, set_image, set_opacity, set_shown, set_text, set_tint, spawn_widget};
use crate::camera::{InputBlocked, LocalPlayer};
use crate::inventory::{LastFeedback, PlayerInventory, VendorBrowser, gear_rarity, is_gear};
use crate::net::NetClient;
use crate::ui_theme::UiTheme;

/// E-interact range for the shopkeeper prompt (matches `server::inventory::VENDOR_INTERACT_M`).
pub const INTERACT_M: f32 = 6.0;

/// `OPENHL_DEV_VENDOR_ANYWHERE=1` (client side of the server's own dev override, `main.rs`'s
/// posture for `OPENHL_DEV_ANCIENT_FULL`): without it, `J` still sends `VendorOpen` but the
/// server refuses anyone not standing by the shopkeeper, so it's a no-op for ordinary play.
pub(crate) fn vendor_dev_override() -> bool {
    static DEV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *DEV.get_or_init(|| std::env::var("OPENHL_DEV_VENDOR_ANYWHERE").is_ok_and(|v| v == "1"))
}

pub const VENDOR: &str = "UI_BP_Vendor";
pub const ITEM_GROUP: &str = "UI_BP_Vendor_ItemGroup";
pub const ICON_BUTTON: &str = "UI_BP_InventoryIconButton";
pub const NAV_BUTTON: &str = "UI_BP_NavBarButton";
pub const LEGEND_ITEM: &str = "UI_BP_LegendItem";
const STRIDE: usize = 4;
const LEGEND_KEYS: [&str; 7] = ["F", "Tab", "PageUp", "PageDown", "Esc", "X", "C"];

/// HL's vendor category order (`UI_BP_Vendor`'s `VendorCategories` default; also the trade window's bag).
pub const CATEGORIES: &[&str] = &[
    "VendorCategory_Gear",
    "VendorCategory_Supplies",
    "VendorCategory_PotionRecipes",
    "VendorCategory_Ingredients",
    "VendorCategory_SeedPackets",
    "VendorCategory_BroomUpgrades",
    "VendorCategory_Brooms",
    "VendorCategory_SanctuaryItems",
    "VendorCategory_GearPatchRecipes",
    "VendorCategory_CombatWheelTools",
    "VendorCategory_TransfigurationSpellcrafts",
    "VendorCategory_Miscellaneous",
];

/// Which vendor category an item id shows under (HL's `GetVendorCategoryForItem` reads the
/// item's type; ids are enough for ours).
pub fn category_of(id: &str) -> &'static str {
    let lc = id.to_ascii_lowercase();
    if is_gear(id) {
        "VendorCategory_Gear"
    } else if shared::brooms::broom_id(id).is_some() {
        // Stream G: HL's own split of brooms and their upgrades.
        "VendorCategory_Brooms"
    } else if lc.starts_with("recipe_transfiguration") {
        "VendorCategory_TransfigurationSpellcrafts"
    } else if lc.starts_with("recipe_wand") {
        "VendorCategory_Miscellaneous"
    } else if lc.starts_with("recipe_") {
        "VendorCategory_PotionRecipes"
    } else if lc.starts_with("seed") || lc.contains("seed_") {
        "VendorCategory_SeedPackets"
    } else if lc.contains("broom") {
        "VendorCategory_BroomUpgrades"
    } else if shared::inventory::consumable(id).is_some() {
        "VendorCategory_Supplies"
    } else if lc.contains("byproduct") || lc.contains("ingredient") {
        "VendorCategory_Ingredients"
    } else {
        "VendorCategory_Miscellaneous"
    }
}

/// HL's own rarity colour (`UI_DT_ColorTable`'s `UI.Rarity.<Tier>.<part>`: `Outline`, `Back`,
/// `Text`, `Glow`), else our palette.
pub fn rarity_color(theme: &UiTheme, r: Rarity, part: &str) -> Color {
    theme.color(&format!("UI.Rarity.{}.{part}", r.name())).unwrap_or_else(|| {
        let c = r.color();
        Color::srgb(c[0], c[1], c[2])
    })
}

#[derive(Resource, Default)]
pub struct HlVendorUi {
    pub open: bool,
    pub sell: bool,
    pub vendor: Option<String>,
    pub selected: Option<String>,
    root: Option<Entity>,
    inst: Option<(Entity, HlInstance)>,
    lists_key: u64,
    texts_key: u64,
    built_scale: f32,
    error_shown_at: f32,
    /// Rebuild the screen from scratch next frame.
    pub rebuild: bool,
}

#[derive(Component)]
struct VendorRoot;

/// What a click on this entity does.
#[derive(Component, Clone, Debug)]
enum VAct {
    Item { id: String, holder: Entity },
    Mode(bool),
}

/// Bot / CLI driven screen commands (no OS input; `net::bot` pushes these).
#[derive(Resource, Default)]
pub struct HlUiBot(pub Vec<HlUiBotCmd>);

#[derive(Clone, Debug)]
pub enum HlUiBotCmd {
    /// Opens HL's vendor screen on this vendor (`sell` = the Sell tab).
    Vendor { id: String, sell: bool },
    /// Selects an item on the open vendor screen (shows HL's details panel).
    Select(String),
    /// Opens HL's inventory/gear screen.
    Inventory,
    /// rc101: opens HL's inventory screen on its items page, this item selected.
    Items(Option<String>),
    /// rc167: opens HL's gear screen on one slot (`GearSlot::ALL` index), this piece selected (its tooltip).
    Gear(usize, Option<String>),
    Close,
}

pub fn register(app: &mut App) {
    app.init_resource::<HlVendorUi>().init_resource::<VendorBrowser>().init_resource::<HlUiBot>().init_resource::<NearVendor>().init_resource::<BankView>().init_resource::<ShopKeepers>().init_resource::<PendingTalk>().add_systems(
        Update,
        (
            load_keepers.run_if(resource_added::<crate::world::stream::WorldStream>),
            poll_keepers,
            track_vendor_prompt,
            vendor_interact_key,
            bot_cmds,
            toggle,
            bank_net,
            keys,
            build,
            refresh,
            clicks,
            hover_anims,
            error_message,
        )
            .chain()
            .in_set(crate::net::NetSet),
    );
}

/// Stream G: the account's vault as the server last sent it, and whether this opening asked for it.
#[derive(Resource, Default)]
pub struct BankView {
    pub sync: Option<BankSync>,
    asked: bool,
}

/// Stream G: asks for the vault when the banker's screen opens; takes the server's answers (a
/// refusal shows in HL's error banner like a refused trade); `G` / `H` move galleons.
pub(crate) fn bank_net(
    time: Res<Time<Real>>,
    keys: Res<ButtonInput<KeyCode>>,
    state: Res<HlVendorUi>,
    inv: Res<PlayerInventory>,
    mut view: ResMut<BankView>,
    mut feedback: ResMut<LastFeedback>,
    // RC58 econ-netfix (see `trade::net_io`): the receiver only exists once a `BankSync` has arrived,
    // so one tuple query never let the banker's screen ask for the first one.
    mut client: Query<&mut MessageSender<BankRequest>, With<NetClient>>,
    mut rx: Query<&mut MessageReceiver<BankSync>, With<NetClient>>,
) {
    let Ok(mut tx) = client.single_mut() else { return };
    for s in rx.iter_mut().flat_map(|mut rx| rx.receive().collect::<Vec<_>>()) {
        if !s.ok {
            feedback.0 = Some((format!("Gringotts: {}", s.reason), time.elapsed_secs()));
        }
        info!("bank: vault {} galleons, {} stacks{}", s.gold, s.items.len(), if s.ok { String::new() } else { format!(" ({})", s.reason) });
        view.sync = Some(s);
    }
    let banker = state.open && state.vendor.as_deref().is_some_and(is_banker);
    if !banker {
        view.asked = false;
        return;
    }
    if !view.asked {
        view.asked = true;
        tx.send::<ReliableChannel>(BankRequest::Open);
    }
    if keys.just_pressed(KeyCode::KeyG) && inv.money > 0 {
        tx.send::<ReliableChannel>(BankRequest::DepositGold(GOLD_STEP.min(inv.money)));
    }
    let vault_gold = view.sync.as_ref().map_or(0, |s| s.gold);
    if keys.just_pressed(KeyCode::KeyH) && vault_gold > 0 {
        tx.send::<ReliableChannel>(BankRequest::WithdrawGold(GOLD_STEP.min(vault_gold)));
    }
}

/// The shopkeeper NPC currently in E-interact range (entity + its `Npc::character` id), if any —
/// nearest one, same posture as `floo::prompt::NearFlame`.
#[derive(Resource, Default)]
struct NearVendor(Option<(Entity, String)>);

/// rc125: HL's `VendorStocks` keepers (loaded once from the game DB) and where each keeps shop: her `*Vendor*`
/// schedule rows' `Locations` points, in this world's space, each with a [`ShopCounter`] marker.
#[derive(Resource, Default)]
pub struct ShopKeepers {
    stocked: HashSet<String>,
    loaded: bool,
}

/// A keeper's shop spot (at body height, like an NPC's `Position`): the prompt's anchor while she has no body in
/// view. Penny works inside her shop, which has no floor in the world export, so the server keeps her shop open at
/// its door with no body (`server::population::counter_points`, which includes this same point).
#[derive(Component, Clone, Debug)]
pub struct ShopCounter {
    pub id: String,
    pub name: String,
}

#[derive(Resource)]
struct KeepersTask(bevy::tasks::Task<anyhow::Result<(HashSet<String>, Vec<(ShopCounter, Vec3)>)>>);

/// `PendingTalk`: bot `talk` steps, the E press of a script (no OS input, the same posture as `collect::PendingUse`).
#[derive(Resource, Default)]
pub struct PendingTalk(pub u32);

/// Does this NPC body offer the shop prompt? Every `NpcKind::Vendor` (HL's shopkeepers, the banker, the smuggler),
/// or a `VendorStocks` keeper of another kind at her `*Vendor*` activity (Arn the goblin, Penny the house-elf): the
/// server's `keeps_shop` rule, less the vendor-activity townsfolk with nothing to sell.
pub(crate) fn sells(npc: &Npc, stocked: &HashSet<String>) -> bool {
    // The salon's keeper sells nothing: her prompt is the restyle one (`restyle::salon_prompt`).
    let salon = npc.character == crate::restyle::SALON_NPC && !stocked.contains(&npc.character);
    (npc.kind == NpcKind::Vendor && !salon) || (npc.activity.contains("Vendor") && stocked.contains(&npc.character))
}

/// A character id as a name (`GerboldOllivander` -> `Gerbold Ollivander`), for a keeper the game DB gives no display name.
fn spaced(id: &str) -> String {
    let mut out = String::with_capacity(id.len() + 2);
    for (i, c) in id.chars().enumerate() {
        if i > 0 && c.is_uppercase() {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

/// The shop prompt for a player at `me`: the nearest selling body within [`INTERACT_M`], or the counter of a keeper
/// with no body in view. `bodies`: every NPC in view (entity, position, NPC, name).
pub(crate) fn shop_prompt<'a>(me: Vec3, bodies: &[(Entity, Vec3, &'a Npc, String)], counters: &[(Entity, Vec3, &'a ShopCounter)], stocked: &HashSet<String>) -> Option<(Entity, String, String)> {
    let near = |at: Vec3| Some(at.distance(me)).filter(|d| *d <= INTERACT_M);
    let body = bodies.iter().filter(|b| sells(b.2, stocked)).filter_map(|(e, at, npc, name)| Some((near(*at)?, *e, npc.character.clone(), name.clone())));
    let counter = counters
        .iter()
        .filter(|(_, _, c)| !bodies.iter().any(|b| b.2.character == c.id))
        .filter_map(|(e, at, c)| Some((near(*at)?, *e, c.id.clone(), c.name.clone())));
    body.chain(counter).min_by(|a, b| a.0.total_cmp(&b.0)).map(|(_, e, id, name)| (e, id, name))
}

/// Once the world streamer is up, reads the keepers and their shop spots from the game DB (background thread).
fn load_keepers(mut commands: Commands, ws: Res<crate::world::stream::WorldStream>) {
    let origin: [f32; 3] = ws.world.origin_ue_cm.as_deref().and_then(|o| o.try_into().ok()).unwrap_or([354430.0, -443246.0, -83000.0]);
    let task = bevy::tasks::AsyncComputeTaskPool::get().spawn(async move {
        let install = hlassets::locate::find_install()?;
        let db = hlassets::gamedb::GameDb::open(&install)?;
        let stocked = db.text_rows("SELECT DISTINCT VendorID FROM VendorStocks")?.into_iter().filter_map(|r| r[0].clone()).collect::<HashSet<_>>();
        let rows = db.text_rows(
            "SELECT DISTINCT s.CharacterID, c.DEV_DisplayName, l.XPos, l.YPos, l.ZPos FROM Schedule_Overland s \
             JOIN ActivityDefinition a ON a.ActivityID = s.ActivityID \
             JOIN Locations l ON l.LocationID = COALESCE(NULLIF(s.OverrideLocationID, ''), a.LocationID) \
             LEFT JOIN CharacterDefinition c ON c.CharacterID = s.CharacterID \
             WHERE s.ActivityID LIKE '%Vendor%' AND s.CharacterID IN (SELECT VendorID FROM VendorStocks)",
        )?;
        let f = |v: &Option<String>| v.as_deref().and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.0);
        let counters = rows
            .into_iter()
            .filter_map(|r| {
                let id = r[0].clone()?;
                let feet = Vec3::new(f(&r[2]) - origin[0], f(&r[4]) - origin[2], f(&r[3]) - origin[1]) * 0.01;
                Some((ShopCounter { name: r[1].clone().filter(|n| !n.is_empty() && *n != id).unwrap_or_else(|| spaced(&id)), id }, feet + Vec3::Y * shared::movement::FLOAT_HEIGHT))
            })
            .collect();
        Ok((stocked, counters))
    });
    commands.insert_resource(KeepersTask(task));
}

fn poll_keepers(mut commands: Commands, task: Option<ResMut<KeepersTask>>, mut keepers: ResMut<ShopKeepers>) {
    let Some(mut t) = task else { return };
    if !t.0.is_finished() {
        return;
    }
    match bevy::tasks::block_on(&mut t.0) {
        Ok((stocked, counters)) => {
            info!("vendor: {} shopkeepers, {} shop spots", stocked.len(), counters.len());
            for (c, at) in counters {
                commands.spawn((c, Transform::from_translation(at)));
            }
            keepers.stocked = stocked;
        }
        Err(e) => warn!("vendor: no shopkeeper data ({e:#}); the prompt shows over Vendor NPCs only"),
    }
    keepers.loaded = true;
    commands.remove_resource::<KeepersTask>();
}

/// Shows HL's `UI_BP_InteractButton` over the nearest shopkeeper within [`INTERACT_M`] (inserted/
/// removed as the player walks in and out of range, mirroring `floo::prompt::track`), or over the
/// shop spot of one with no body in view ([`shop_prompt`]).
fn track_vendor_prompt(
    mut commands: Commands,
    local: Query<&GlobalTransform, With<LocalPlayer>>,
    vendors: Query<(Entity, &GlobalTransform, &Npc, Option<&PlayerName>)>,
    counters: Query<(Entity, &GlobalTransform, &ShopCounter)>,
    keepers: Res<ShopKeepers>,
    mut near: ResMut<NearVendor>,
    mut browser: ResMut<VendorBrowser>,
    mut list_tx: Query<&mut MessageSender<VendorListRequest>, With<NetClient>>,
) {
    let Ok(gt) = local.single() else { return };
    let bodies: Vec<_> = vendors.iter().map(|(e, at, npc, name)| (e, at.translation(), npc, name.map(|n| n.0.clone()).unwrap_or_else(|| npc.character.clone()))).collect();
    let spots: Vec<_> = counters.iter().map(|(e, at, c)| (e, at.translation(), c)).collect();
    let target = shop_prompt(gt.translation(), &bodies, &spots, &keepers.stocked);
    let key = target.as_ref().map(|(e, id, _)| (*e, id.clone()));
    if near.0 != key {
        if let Some((prev, _)) = &near.0 {
            // The previous shopkeeper may have streamed out (despawned) since.
            if let Ok(mut ec) = commands.get_entity(*prev) {
                ec.try_remove::<crate::hlui::world::HlWorldWidget>();
            }
        }
        if let Some((e, id, name)) = &target {
            info!("vendor: prompt Talk to {name} ({id}{})", if counters.contains(*e) { ", at the shop" } else { "" });
            // rc148: the server's shop list says which keepers have anything for sale (`talk_route`).
            if !browser.requested
                && let Ok(mut tx) = list_tx.single_mut()
            {
                tx.send::<ReliableChannel>(VendorListRequest);
                browser.requested = true;
            }
            if crate::hlui::enabled() {
                // Just over the head, measured from the body origin (float height above the feet,
                // like a player's name plate); goblins and house-elves are short.
                let up = match vendors.get(*e).map(|(_, _, npc, _)| npc.kind) {
                    Err(_) => 1.0,
                    Ok(NpcKind::Goblin) => 0.6,
                    Ok(NpcKind::HouseElf) => 0.4,
                    Ok(_) => crate::hlui::combat::PLATE_LIFT,
                };
                commands.entity(*e).try_insert(crate::hlui::world::HlWorldWidget::new("UI_BP_InteractButton", Vec3::Y * up).text("DisplayText", format!("Talk to {name}")));
            }
        }
        near.0 = key;
    }
}

/// `E` near a shopkeeper opens that vendor's screen — the same `HlUiBot` command a bot script
/// sends, so this is just another producer of it, not a second code path. Does nothing if no
/// shopkeeper is in range, or a screen is already open (same guard `floo::prompt::interact_key`
/// uses against double-opening).
/// A bot `talk` step ([`PendingTalk`]) is the same press.
fn vendor_interact_key(keys: Res<ButtonInput<KeyCode>>, near: Res<NearVendor>, state: Res<HlVendorUi>, mut bot: ResMut<HlUiBot>, mut talk: ResMut<PendingTalk>, browser: Res<VendorBrowser>, keepers: Res<ShopKeepers>) {
    let scripted = talk.0 > 0;
    talk.0 = talk.0.saturating_sub(1);
    if !(keys.just_pressed(KeyCode::KeyE) || scripted) || state.open {
        return;
    }
    match &near.0 {
        Some((_, id)) if talk_route(id, &browser.vendors, &keepers.stocked) == Talk::Deliver => {
            info!("vendor: talk: {id} has nothing for sale, delivering");
            super::exchange::command("/deliver");
        }
        Some((_, id)) => bot.0.push(HlUiBotCmd::Vendor { id: id.clone(), sell: false }),
        None if scripted => info!("vendor: talk: no shopkeeper in reach"),
        None => {}
    }
}

pub fn preload(ui: &mut HlUi) {
    for n in [VENDOR, ITEM_GROUP, ICON_BUTTON, NAV_BUTTON, LEGEND_ITEM] {
        ui.request(n);
    }
}

fn open_vendor(state: &mut HlVendorUi, id: Option<String>, browser: &mut VendorBrowser, list_tx: &mut Query<&mut MessageSender<VendorListRequest>, With<NetClient>>, open_tx: &mut Query<&mut MessageSender<VendorOpen>, With<NetClient>>) {
    state.open = true;
    if !browser.requested
        && let Ok(mut tx) = list_tx.single_mut()
    {
        tx.send::<ReliableChannel>(VendorListRequest);
        browser.requested = true;
    }
    let id = id.or_else(|| state.vendor.clone()).or_else(|| browser.open.clone()).or_else(|| browser.vendors.first().map(|v| v.0.clone()));
    if let Some(id) = id {
        // rc168-gather: by owl the server picks the shop: no earlier shop's stock or refusal stands in for its answer.
        if id == shared::inventory::OWL_SHOP_ID {
            browser.catalog = None;
            browser.refused = None;
        }
        if browser.open.as_deref() != Some(id.as_str()) || browser.catalog.as_ref().is_none_or(|c| c.vendor_id != id) {
            browser.open = Some(id.clone());
            if let Ok(mut tx) = open_tx.single_mut() {
                tx.send::<ReliableChannel>(VendorOpen(id.clone()));
            }
        }
        if state.vendor.as_deref() != Some(id.as_str()) {
            state.selected = None;
            // Guidance pass: the legend's extra key (X / C) follows the kind of vendor.
            let keyset = |v: Option<&str>| (route(v, KeyCode::KeyX), route(v, KeyCode::KeyC));
            if state.inst.is_some() && keyset(state.vendor.as_deref()) != keyset(Some(id.as_str())) {
                state.rebuild = true;
            }
        }
        state.vendor = Some(id);
    }
}

fn bot_cmds(
    mut bot: ResMut<HlUiBot>,
    mut state: ResMut<HlVendorUi>,
    mut browser: ResMut<VendorBrowser>,
    mut list_tx: Query<&mut MessageSender<VendorListRequest>, With<NetClient>>,
    mut open_tx: Query<&mut MessageSender<VendorOpen>, With<NetClient>>,
    mut inv_ui: ResMut<super::inventory::HlInventoryUi>,
    mut blocked: ResMut<InputBlocked>,
    mut map: Option<ResMut<crate::floo::map_ui::MapState>>,
) {
    for cmd in bot.0.drain(..) {
        info!("hlui bot: {cmd:?}");
        match cmd {
            HlUiBotCmd::Vendor { id, sell } => {
                inv_ui.open = false;
                state.sell = sell;
                open_vendor(&mut state, Some(id), &mut browser, &mut list_tx, &mut open_tx);
                blocked.0 = true;
            }
            HlUiBotCmd::Select(id) => state.selected = Some(id),
            HlUiBotCmd::Inventory => {
                state.open = false;
                inv_ui.open = true;
                blocked.0 = true;
            }
            HlUiBotCmd::Items(sel) => {
                state.open = false;
                inv_ui.open = true;
                inv_ui.items = true;
                inv_ui.selected = sel;
                blocked.0 = true;
            }
            HlUiBotCmd::Gear(slot, sel) => {
                state.open = false;
                inv_ui.open = true;
                inv_ui.items = false;
                inv_ui.slot = Some(slot.min(5));
                inv_ui.selected = sel;
                blocked.0 = true;
            }
            HlUiBotCmd::Close => {
                state.open = false;
                inv_ui.open = false;
                if let Some(m) = map.as_mut() {
                    m.open = false;
                }
                blocked.0 = false;
            }
        }
    }
}

fn toggle(
    keys: Res<ButtonInput<KeyCode>>,
    mut state: ResMut<HlVendorUi>,
    mut browser: ResMut<VendorBrowser>,
    mut list_tx: Query<&mut MessageSender<VendorListRequest>, With<NetClient>>,
    mut open_tx: Query<&mut MessageSender<VendorOpen>, With<NetClient>>,
    mut blocked: ResMut<InputBlocked>,
    mut ui: ResMut<HlUi>,
) {
    if state.open {
        preload(&mut ui);
    }
    // `J`: dev/admin fallback only (shopkeepers.md / gear-inventory.md "Vendor NPC placement") —
    // closing is always allowed, but opening from anywhere requires the same
    // `OPENHL_DEV_VENDOR_ANYWHERE=1` the server checks (`server::inventory::vendor_dev_override`);
    // ordinary play uses `E` near the shopkeeper (`vendor_interact_key`).
    if keys.just_pressed(KeyCode::KeyJ) && (state.open || vendor_dev_override()) {
        if state.open {
            state.open = false;
        } else {
            open_vendor(&mut state, None, &mut browser, &mut list_tx, &mut open_tx);
        }
        blocked.0 = state.open;
    } else if state.open && keys.just_pressed(KeyCode::Escape) {
        state.open = false;
        blocked.0 = false;
    }
    // The vendor list may arrive after the screen opened.
    if state.open && state.vendor.is_none() && !browser.vendors.is_empty() {
        open_vendor(&mut state, None, &mut browser, &mut list_tx, &mut open_tx);
    }
    // rc168-gather: opened by owl, the screen becomes the shop the server picked; a refusal closes it (its reason on the
    // feedback line).
    if state.open {
        match owl_shop_answer(state.vendor.as_deref(), &browser) {
            Some(Some(real)) => {
                if state.inst.is_some() {
                    state.rebuild = true;
                }
                state.vendor = Some(real);
            }
            Some(None) => {
                state.open = false;
                state.vendor = None;
                blocked.0 = false;
            }
            None => {}
        }
    }
}

/// rc168-gather: for a screen opened by owl ([`shared::inventory::OWL_SHOP_ID`]), the server's answer: `Some(Some(id))`
/// the shop it picked (its catalog arrived), `Some(None)` refused; `None` not opened by owl, or no answer yet.
fn owl_shop_answer(vendor: Option<&str>, browser: &VendorBrowser) -> Option<Option<String>> {
    let owl = shared::inventory::OWL_SHOP_ID;
    if vendor != Some(owl) {
        return None;
    }
    if browser.refused.as_deref() == Some(owl) {
        return Some(None);
    }
    browser.catalog.as_ref().filter(|c| c.vendor_id != owl).map(|c| Some(c.vendor_id.clone()))
}

fn keys(
    keys: Res<ButtonInput<KeyCode>>,
    mut state: ResMut<HlVendorUi>,
    mut browser: ResMut<VendorBrowser>,
    mut list_tx: Query<&mut MessageSender<VendorListRequest>, With<NetClient>>,
    mut open_tx: Query<&mut MessageSender<VendorOpen>, With<NetClient>>,
    mut buy: Query<&mut MessageSender<BuyItem>, With<NetClient>>,
    mut sell: Query<&mut MessageSender<SellItem>, With<NetClient>>,
    mut bank: Query<&mut MessageSender<BankRequest>, With<NetClient>>,
) {
    if !state.open {
        return;
    }
    if keys.just_pressed(KeyCode::Tab) {
        state.sell = !state.sell;
        state.selected = None;
    }
    let step = if keys.just_pressed(KeyCode::PageDown) {
        1
    } else if keys.just_pressed(KeyCode::PageUp) {
        -1
    } else {
        0
    };
    if step != 0 && !browser.vendors.is_empty() {
        let n = browser.vendors.len() as i32;
        let cur = state.vendor.as_ref().and_then(|v| browser.vendors.iter().position(|(id, _)| id == v)).unwrap_or(0) as i32;
        let next = browser.vendors[((cur + step).rem_euclid(n)) as usize].0.clone();
        open_vendor(&mut state, Some(next), &mut browser, &mut list_tx, &mut open_tx);
    }
    if (keys.just_pressed(KeyCode::KeyF) || keys.just_pressed(KeyCode::Enter))
        && let Some(id) = state.selected.clone()
    {
        trade(&state, &id, &mut buy, &mut sell, &mut bank);
    }
    // Guidance pass (fun-review backlog 3): X at the goblin banker opens the Exchange, C at a
    // shopkeeper delivers a commission. Both go through the chat commands' own queues.
    for key in [KeyCode::KeyX, KeyCode::KeyC] {
        if !keys.just_pressed(key) {
            continue;
        }
        match route(state.vendor.as_deref(), key) {
            Some(Route::Exchange) => {
                state.open = false;
                super::exchange::command("/ex");
            }
            Some(Route::Deliver) => {
                super::exchange::command("/deliver");
            }
            None => {}
        }
    }
}

/// What an extra key does on this vendor's screen (guidance pass).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// The goblin banker: the Gringotts Exchange.
    Exchange,
    /// A shopkeeper: deliver the commission this shop posted (the server picks it and checks reach).
    Deliver,
}

/// `X` at the banker, `C` at a shopkeeper (not a player's stall); `OPENHL_ECON_INTERACT=0`: none.
pub fn route(vendor: Option<&str>, key: KeyCode) -> Option<Route> {
    let v = vendor?;
    if !super::project::interact_enabled() || v.starts_with("stall:") {
        return None;
    }
    match (is_banker(v), key) {
        (true, KeyCode::KeyX) => Some(Route::Exchange),
        (false, KeyCode::KeyC) => Some(Route::Deliver),
        _ => None,
    }
}

/// What talking to a shopkeeper does (rc148).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Talk {
    /// Opens the shop window.
    Shop,
    /// Delivers the commission this shop posted (the C key's `/deliver`), no window.
    Deliver,
}

/// rc148: an HL shopkeeper (`stocked`) the server's shop list (`listed`, once it arrived) leaves out has nothing for
/// sale (Tomes and Scrolls while the Room's decor is off): talking to him delivers his commission instead of opening
/// an empty shop window. Anyone else, or no list yet: the shop. The server's `OPENHL_EMPTY_SHOP_UNLISTED=0` lists him.
pub fn talk_route(id: &str, listed: &[(String, String)], stocked: &HashSet<String>) -> Talk {
    let unlisted = !listed.is_empty() && !listed.iter().any(|v| v.0 == id);
    if unlisted && stocked.contains(id) && route(Some(id), KeyCode::KeyC) == Some(Route::Deliver) { Talk::Deliver } else { Talk::Shop }
}

fn trade(
    state: &HlVendorUi,
    id: &str,
    buy: &mut Query<&mut MessageSender<BuyItem>, With<NetClient>>,
    sell: &mut Query<&mut MessageSender<SellItem>, With<NetClient>>,
    bank: &mut Query<&mut MessageSender<BankRequest>, With<NetClient>>,
) {
    // Stream G: at the banker, the tabs are the vault (withdraw) and the bag (deposit).
    if state.vendor.as_deref().is_some_and(is_banker) {
        if let Ok(mut tx) = bank.single_mut() {
            let item = id.to_owned();
            tx.send::<ReliableChannel>(if state.sell { BankRequest::Deposit { item, qty: 1 } } else { BankRequest::Withdraw { item, qty: 1 } });
        }
        return;
    }
    if state.sell {
        if let Ok(mut tx) = sell.single_mut() {
            tx.send::<ReliableChannel>(SellItem { item_id: id.to_owned(), qty: 1 });
        }
    } else if let (Some(v), Ok(mut tx)) = (&state.vendor, buy.single_mut()) {
        tx.send::<ReliableChannel>(BuyItem { vendor_id: v.clone(), item_id: id.to_owned(), qty: 1 });
    }
}

fn window_scale(ui: &HlUi, win: &Query<&Window, With<PrimaryWindow>>) -> (f32, f32) {
    match win.single() {
        Ok(w) => (ui.dpi_scale(crate::shot::view_size(w), w.scale_factor()), w.scale_factor()),
        Err(_) => (1.0, 1.0),
    }
}

fn build(
    mut commands: Commands,
    mut state: ResMut<HlVendorUi>,
    mut ui: ResMut<HlUi>,
    theme: Res<UiTheme>,
    win: Query<&Window, With<PrimaryWindow>>,
    mut players: Query<&mut HlAnimPlayer>,
) {
    let (scale, phys) = window_scale(&ui, &win);
    if state.open && state.inst.is_some() && ((scale - state.built_scale).abs() > 0.01 || state.rebuild) {
        state.rebuild = false;
        // Resolution changed: rebuild at the new DPI scale.
        if let Some(r) = state.root.take() {
            commands.entity(r).despawn();
        }
        state.inst = None;
    }
    if !state.open {
        if let Some(r) = state.root.take() {
            commands.entity(r).despawn();
            state.inst = None;
        }
        return;
    }
    if state.inst.is_some() || !theme.settled() {
        return;
    }
    if [VENDOR, ITEM_GROUP, ICON_BUTTON, NAV_BUTTON, LEGEND_ITEM].iter().any(|n| ui.ready(n).is_none()) || !super::build::keys_ready(&mut ui, &LEGEND_KEYS) {
        return;
    }
    let root = commands
        .spawn((VendorRoot, Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), ..default() }, GlobalZIndex(500), Name::new("HL vendor screen")))
        .id();
    let Some((holder, inst)) = spawn_widget(&mut commands, &ui, &theme, VENDOR, Some(root), None, scale, phys) else { return };
    // HL's intro: the shop column and the smoke behind it fade in.
    let mut player = HlAnimPlayer::default();
    for a in ["FadeIn_Shop", "FadeIn_ShopRB", "UI_BP_BackgroundSmoke_Vendor/FadeIn_SmokeFluid_RB", "UI_BP_BackgroundSmoke_Vendor/FadeIn_SmokeFluid_Vortex"] {
        player.play(&inst, a, false);
    }
    if let Ok(mut p) = players.get_mut(holder) {
        *p = player;
    } else {
        commands.entity(holder).insert(player);
    }
    // Nav bar: Buy / Sell tabs (HL's nav buttons).
    if let Some(list) = inst.get("NavBarHorizontal/CategoryListH") {
        let size = desired_size(&ui, NAV_BUTTON).max(Vec2::new(120.0, 50.0));
        for (sell, key, fallback) in [(false, "Menu_Buy_Items", "Buy"), (true, "Menu_Sell_Items", "Sell")] {
            let holder_node = Node { width: px(size.x * scale), height: px(size.y * scale), margin: UiRect::horizontal(px(6.0 * scale)), ..default() };
            if let Some((_, b)) = spawn_widget(&mut commands, &ui, &theme, NAV_BUTTON, Some(list), Some(holder_node), scale, phys) {
                if let Some(t) = b.get("TheText") {
                    set_text(&mut commands, t, ui.loc(key).unwrap_or(fallback).to_uppercase());
                }
                if let Some(btn) = b.get("TheButton") {
                    commands.entity(btn).insert(VAct::Mode(sell));
                }
                commands.entity(list).insert(Name::new("nav"));
                commands.spawn((NavTab { sell, inst: b }, Node { display: Display::None, ..default() }, ChildOf(root)));
            }
        }
    }
    // Legend: HL's key hints (guidance pass: the Exchange at the banker, deliveries at a shop).
    if let Some(panel) = inst.get("Legend/ParentLegendPanel") {
        let mut entries: Vec<(&[&str], &str)> = vec![(&["F"], "Buy / Sell"), (&["Tab"], "Buy · Sell"), (&["PageUp", "PageDown"], "Vendor"), (&["Esc"], ui.loc("Menu_Back").unwrap_or("Back"))];
        if route(state.vendor.as_deref(), KeyCode::KeyX).is_some() {
            entries.insert(0, (&["X"], "Exchange"));
        } else if route(state.vendor.as_deref(), KeyCode::KeyC).is_some() {
            entries.insert(1, (&["C"], "Deliver"));
        }
        for (keys, label) in entries {
            if let Some((_, l)) = spawn_widget(&mut commands, &ui, &theme, LEGEND_ITEM, Some(panel), Some(Node { margin: UiRect::horizontal(px(12.0 * scale)), ..default() }), scale, phys) {
                super::build::bind_legend(&mut commands, &ui, &l, keys, label, scale);
            }
        }
    }
    state.root = Some(root);
    state.inst = Some((holder, inst));
    state.built_scale = scale;
    state.lists_key = 0;
    state.texts_key = 0;
}

/// One Buy/Sell tab of the nav bar.
#[derive(Component)]
struct NavTab {
    sell: bool,
    inst: HlInstance,
}

fn hash_of(h: impl Hash) -> u64 {
    let mut s = DefaultHasher::new();
    h.hash(&mut s);
    s.finish()
}

fn refresh(
    mut commands: Commands,
    mut state: ResMut<HlVendorUi>,
    mut ui: ResMut<HlUi>,
    theme: Res<UiTheme>,
    inv: Res<PlayerInventory>,
    browser: Res<VendorBrowser>,
    win: Query<&Window, With<PrimaryWindow>>,
    tabs: Query<&NavTab>,
    children: Query<&Children>,
    bank: Res<BankView>,
) {
    let Some((_, inst)) = state.inst.clone() else { return };
    let (scale, phys) = window_scale(&ui, &win);
    let vendor = state.vendor.clone().unwrap_or_default();
    let catalog = browser.catalog.as_ref().filter(|c| c.vendor_id == vendor);
    // The rows on show: (id, qty, price).
    let banker = is_banker(&vendor);
    let vault_gold = bank.sync.as_ref().map_or(0, |s| s.gold);
    let rows: Vec<(String, u32, u32)> = if state.sell {
        inv.items.iter().map(|s| (s.id.clone(), s.qty, 0)).collect()
    } else if banker {
        bank.sync.as_ref().map(|s| s.items.iter().map(|i| (i.id.clone(), i.qty, 0)).collect()).unwrap_or_default()
    } else {
        catalog.map(|c| c.lines.iter().map(|l| (l.item_id.clone(), 1, l.price)).collect()).unwrap_or_default()
    };
    ui.request_icons(rows.iter().map(|r| r.0.as_str()));
    let shop_icon = format!("/Game/UI/Icons/Vendors/UI_T_VendorShopIcon_{vendor}");
    ui.request_images([shop_icon.as_str()]);
    let icons_ready = rows.iter().filter(|r| ui.item_icon(&r.0).is_some()).count();

    // Texts / header.
    let tkey = hash_of((&vendor, state.sell, inv.money, vault_gold, &state.selected, ui.image(&shop_icon).is_some(), ui.loc.is_some(), rows.len()));
    if tkey != state.texts_key {
        state.texts_key = tkey;
        let name = if banker {
            "Gringotts Vault".to_owned()
        } else {
            ui.loc(&format!("VendorShopName_{vendor}")).map(str::to_owned).or_else(|| browser.vendors.iter().find(|v| v.0 == vendor).map(|v| v.1.clone())).unwrap_or_else(|| shop_title(&vendor))
        };
        if let Some(e) = inst.get("VendorShopName") {
            set_text(&mut commands, e, name);
        }
        if let (Some(e), Some((img, _))) = (inst.get("VendorShopIcon"), ui.image(&shop_icon)) {
            set_image(&mut commands, e, img);
        }
        if let Some(e) = inst.get("categoryText") {
            if banker {
                let t = if state.sell { format!("Deposit (G: {GOLD_STEP} galleons)") } else { format!("Your vault: {vault_gold} galleons (H: withdraw {GOLD_STEP})") };
                set_text(&mut commands, e, t);
            } else {
                let (k, f) = if state.sell { ("Menu_Sell_Items", "Sell Items") } else { ("Menu_Buy_Items", "Buy") };
                set_text(&mut commands, e, ui.loc(k).unwrap_or(f));
            }
        }
        if let Some(e) = inst.get("MoneyBar/GalleonsText") {
            set_text(&mut commands, e, inv.money.to_string());
        }
        if let Some(sw) = inst.get("ContentSwitcher") {
            super::anim::set_switcher(&mut commands, &children, sw, if state.sell { 1 } else { 0 });
        }
        for tab in &tabs {
            if let Some(h) = tab.inst.get("highlight") {
                set_shown(&mut commands, h, tab.sell == state.sell);
            }
            if let Some(h) = tab.inst.get("highlightBack") {
                set_shown(&mut commands, h, tab.sell == state.sell);
            }
        }
        details(&mut commands, &ui, &theme, &inst, &state, &rows);
    }

    // Item lists.
    let lkey = hash_of((&vendor, state.sell, &rows, icons_ready, &state.selected, (scale * 100.0) as i32));
    if lkey == state.lists_key {
        return;
    }
    state.lists_key = lkey;
    // RC61 follow-ups: what the grid holds, for gate logs (`vendor Smuggler buy grid: 3 tile(s), 3 with HL icons`).
    info!("hlui vendor: {vendor} {} grid: {} tile(s), {icons_ready} with HL icons", if state.sell { "sell" } else { "buy" }, rows.len());
    let list_name = if state.sell { "PlayerVerticalBox" } else { "VendorVerticalBox" };
    let Some(list) = inst.get(list_name) else { return };
    commands.entity(list).despawn_children();
    let cell = desired_size(&ui, ICON_BUTTON).max(Vec2::splat(64.0));
    let gap = 8.0;
    let mut groups: Vec<(&str, Vec<&(String, u32, u32)>)> = CATEGORIES.iter().map(|c| (*c, vec![])).collect();
    for r in &rows {
        let c = category_of(&r.0);
        if let Some(g) = groups.iter_mut().find(|g| g.0 == c) {
            g.1.push(r);
        }
    }
    if rows.is_empty() {
        let msg = if state.sell {
            "Your bag is empty"
        } else if banker {
            if bank.sync.is_some() { "Your vault is empty" } else { "…" }
        } else if catalog.is_none() {
            "…"
        } else {
            "This shop has nothing for sale"
        };
        commands.spawn((theme.text(msg, 18.0 * scale, theme.dim, crate::ui_theme::FontRole::Body), Node { margin: UiRect::all(px(20.0 * scale)), ..default() }, ChildOf(list)));
    }
    for (cat, items) in groups.into_iter().filter(|g| !g.1.is_empty()) {
        let rows_n = items.len().div_ceil(STRIDE);
        let height = 40.0 + rows_n as f32 * (cell.y + gap) + 16.0;
        let Some((_, g)) = spawn_widget(&mut commands, &ui, &theme, ITEM_GROUP, Some(list), Some(Node { width: percent(100), height: px(height * scale), flex_shrink: 0.0, ..default() }), scale, phys) else { continue };
        if let Some(t) = g.get("ItemCategoryLabel") {
            set_text(&mut commands, t, ui.loc(cat).unwrap_or(cat));
        }
        let Some(grid) = g.get("ItemGrid") else { continue };
        commands.entity(grid).entry::<Node>().and_modify(move |mut n| {
            n.display = Display::Grid;
            n.grid_template_columns = vec![RepeatedGridTrack::px(STRIDE as u16, cell.x * scale)];
            n.grid_auto_rows = vec![GridTrack::px(cell.y * scale)];
            n.grid_template_rows = vec![];
            n.column_gap = px(gap * scale);
            n.row_gap = px(gap * scale);
        });
        for (k, (id, qty, _price)) in items.iter().map(|r| (&r.0, r.1, r.2)).enumerate() {
            let node = Node { grid_row: GridPlacement::start((k / STRIDE + 1) as i16), grid_column: GridPlacement::start((k % STRIDE + 1) as i16), width: px(cell.x * scale), height: px(cell.y * scale), ..default() };
            let Some((h, b)) = spawn_widget(&mut commands, &ui, &theme, ICON_BUTTON, Some(grid), Some(node), scale, phys) else { continue };
            let selected = state.selected.as_deref() == Some(id.as_str());
            bind_icon(&mut commands, &ui, &theme, &b, id, qty, selected);
            if selected {
                // HL's own selection animation (border + ripple fade in).
                let inst = b.clone();
                commands.entity(h).queue(move |mut ew: EntityWorldMut| {
                    if let Some(mut p) = ew.get_mut::<HlAnimPlayer>() {
                        p.play(&inst, "ShowSelected", false);
                    }
                });
            }
            if let Some(btn) = b.get("TheButton") {
                commands.entity(btn).insert(VAct::Item { id: id.clone(), holder: h });
            }
        }
    }
}

/// Fills one `UI_BP_InventoryIconButton` for an item.
pub fn bind_icon(commands: &mut Commands, ui: &HlUi, theme: &UiTheme, b: &HlInstance, id: &str, qty: u32, selected: bool) {
    if let (Some(e), Some(img)) = (b.get("TheImage"), ui.item_icon(id)) {
        set_image(commands, e, img);
    }
    if let Some(e) = b.get("ItemCountNumber") {
        set_text(commands, e, qty.to_string());
        set_shown(commands, e, qty > 1);
    }
    if let Some(e) = b.get("Overlay_Amount") {
        set_shown(commands, e, qty > 1);
    }
    if let Some(e) = b.get("selectedBorder") {
        set_shown(commands, e, selected);
    }
    if let Some(e) = b.get("selected") {
        set_shown(commands, e, selected);
    }
    // HL tints the item frame by rarity; rc101: an Exceptional potion wears HL's Epic frame.
    if let (Some(e), Some(r)) = (b.get("Outline"), gear_rarity(id).or_else(|| shared::inventory::exceptional_base(id).map(|_| shared::inventory::Rarity::Epic))) {
        set_tint(commands, e, rarity_color(theme, r, "Outline"));
    }
}

/// rc171-play: a shop with no name of its own: a player's stall reads "<name>'s stall" (the shop list arriving after
/// `/stall visit` replaced its entry and the header read "STALL:BEA"); anything else its id, as before.
/// `OPENHL_STALL_TITLE=0`: the id for a stall too.
fn shop_title(vendor: &str) -> String {
    match vendor.strip_prefix("stall:").filter(|_| shared::social::env_on("OPENHL_STALL_TITLE")) {
        Some(name) => format!("{name}'s stall"),
        None => vendor.to_owned(),
    }
}

/// rc171-play: `OPENHL_VENDOR_RARITY_INSIDE=0`: the rarity word keeps HL's overhang.
fn rarity_inside() -> bool {
    shared::social::env_on("OPENHL_VENDOR_RARITY_INSIDE")
}

/// rc171-play: the rarity word starts [`RARITY_INSET_PCT`] of the panel's width in, in line with the description.
fn rarity_inset(n: &mut Node) {
    n.margin.left = Val::Percent(RARITY_INSET_PCT);
}

/// rc171-play: the details text column's indent, as a share of the panel's width (52 of 330 px at 720p).
const RARITY_INSET_PCT: f32 = 15.0;

/// Fills HL's details panel (`itemDetails`) for the selection.
fn details(commands: &mut Commands, ui: &HlUi, theme: &UiTheme, inst: &HlInstance, state: &HlVendorUi, rows: &[(String, u32, u32)]) {
    let Some(panel) = inst.get("itemDetails") else { return };
    let sel = state.selected.as_ref().and_then(|s| rows.iter().find(|r| &r.0 == s));
    let Some((id, _qty, price)) = sel else {
        set_shown(commands, panel, false);
        return;
    };
    set_shown(commands, panel, true);
    set_opacity(commands, panel, 1.0);
    let name = ui.item_name(id).map(str::to_owned).unwrap_or_else(|| crate::inventory::display_label(id));
    let desc = ui.item_desc(id).map(str::to_owned).unwrap_or_default();
    let gear = is_gear(id);
    let g = |n: &str| inst.get(&format!("itemDetails/{n}"));
    if let Some(e) = g("gearContent") {
        set_shown(commands, e, gear);
    }
    if let Some(e) = g("itemContent") {
        set_shown(commands, e, !gear);
    }
    for hide in ["requiredLevelShield", "itemRequiredLevelShield", "stats", "gearUpgrades", "gearTraits", "OutOfStock", "destroyNotification", "GearDeleteMessage", "albinoIcon", "genderIcon", "detailsLegend"] {
        if let Some(e) = g(hide) {
            set_shown(commands, e, false);
        }
    }
    if gear {
        if let Some(e) = g("gearHeader/gearTitle") {
            set_text(commands, e, name.clone());
        }
        if let Some(e) = g("gearHeader/gearRarityTitle") {
            commands.entity(e).entry::<TextLayout>().and_modify(|mut l| l.justify = Justify::Center);
            // rc171-play: HL's slot lays the word flush with the details panel's outer left edge (HL draws a tab behind
            // it; this screen doesn't), so half of it stood on and past the frame (rc169's Sell screen, rc171's stall).
            // It now starts in line with the description below. `OPENHL_VENDOR_RARITY_INSIDE=0`: as before.
            // Its slot wrapper sits in a box spanning the panel, so a share of the width there is a share of the panel.
            if rarity_inside() {
                commands.queue(move |w: &mut World| {
                    if let Some(slot) = w.get::<ChildOf>(e).map(|c| c.parent())
                        && let Some(mut n) = w.get_mut::<Node>(slot)
                    {
                        rarity_inset(&mut n);
                    }
                });
            }
            let r = gear_rarity(id).map(|r| ui.loc(r.name()).unwrap_or(r.name()).to_owned()).unwrap_or_default();
            set_text(commands, e, r);
            if let Some(rr) = gear_rarity(id) {
                set_tint(commands, e, rarity_color(theme, rr, "Text"));
                if let Some(h) = g("gearHeader/rarityHeaderBack") {
                    set_tint(commands, h, rarity_color(theme, rr, "Back"));
                }
            }
        }
        // rc167: the piece's two numbers lead its description (stall listings use this screen too).
        let desc = crate::inventory::with_stats(id, &desc);
        if let Some(e) = g("gearDesc") {
            set_text(commands, e, desc.clone());
            set_shown(commands, e, !desc.is_empty());
        }
    } else {
        if let Some(e) = g("itemTitle") {
            set_text(commands, e, name.clone());
        }
        if let Some(e) = g("detailsDescription") {
            set_text(commands, e, desc.clone());
        }
    }
    // Price row: buy price, or the server's sell price (HL shows "Sell Value").
    if let Some(e) = g("sellValue") {
        set_shown(commands, e, !state.sell || *price > 0);
    }
    if let Some(e) = g("SellValueText") {
        let label = if state.sell { ui.loc("Menu_SellValue").unwrap_or("Sell Value:") } else { ui.loc("Menu_Price").unwrap_or("Price:") };
        set_text(commands, e, label);
    }
    if let Some(e) = g("ItemValue/moneyBar/GalleonsText") {
        set_text(commands, e, price.to_string());
    }
}

fn clicks(
    q: Query<(&Interaction, &VAct), Changed<Interaction>>,
    mut state: ResMut<HlVendorUi>,
    mut buy: Query<&mut MessageSender<BuyItem>, With<NetClient>>,
    mut sell: Query<&mut MessageSender<SellItem>, With<NetClient>>,
    mut bank: Query<&mut MessageSender<BankRequest>, With<NetClient>>,
) {
    for (i, act) in &q {
        if *i != Interaction::Pressed {
            continue;
        }
        match act {
            VAct::Item { id, .. } => {
                if state.selected.as_deref() == Some(id.as_str()) {
                    trade(&state, id, &mut buy, &mut sell, &mut bank);
                } else {
                    state.selected = Some(id.clone());
                }
            }
            VAct::Mode(sell) => {
                if state.sell != *sell {
                    state.sell = *sell;
                    state.selected = None;
                }
            }
        }
    }
}

/// HL's hover animations on the icon buttons.
fn hover_anims(q: Query<(&Interaction, &VAct), Changed<Interaction>>, mut holders: Query<(&HlInstance, &mut HlAnimPlayer)>) {
    for (i, act) in &q {
        let VAct::Item { holder, .. } = act else { continue };
        let Ok((inst, mut p)) = holders.get_mut(*holder) else { continue };
        match i {
            Interaction::Hovered => {
                p.play(inst, "OnHoverAnimation", false);
            }
            Interaction::None => {
                p.play(inst, "ResetHover", false);
            }
            _ => {}
        }
    }
}

/// Refused trades show in HL's error banner (`ErrorMessageOverlay` + `TriggerErrorMessage`).
fn error_message(mut commands: Commands, mut state: ResMut<HlVendorUi>, feedback: Res<LastFeedback>, mut players: Query<&mut HlAnimPlayer>) {
    let Some((holder, inst)) = state.inst.clone() else { return };
    let Some((msg, at)) = &feedback.0 else { return };
    if *at <= state.error_shown_at {
        return;
    }
    state.error_shown_at = *at;
    if msg.starts_with("Trade complete") {
        return;
    }
    if let Some(e) = inst.get("ErrorMessageText") {
        set_text(&mut commands, e, msg.clone());
    }
    if let Some(e) = inst.get("ErrorMessageOverlay") {
        set_shown(&mut commands, e, true);
    }
    if let Ok(mut p) = players.get_mut(holder) {
        p.play(&inst, "TriggerErrorMessage", false);
    }
}

#[cfg(test)]
mod guidance_tests {
    use super::*;

    /// Guidance pass: X at the goblin banker opens the Exchange; C at a shopkeeper delivers; neither
    /// at a player's stall or with no vendor.
    #[test]
    fn interaction_routes() {
        let banker = shared::bank::BANKER_ID;
        assert_eq!(route(Some(banker), KeyCode::KeyX), Some(Route::Exchange));
        assert_eq!(route(Some(banker), KeyCode::KeyC), None, "the banker posts no commissions");
        assert_eq!(route(Some("PercivalPippin"), KeyCode::KeyC), Some(Route::Deliver));
        assert_eq!(route(Some("PercivalPippin"), KeyCode::KeyX), None);
        assert_eq!(route(Some("stall:Ada"), KeyCode::KeyC), None);
        assert_eq!(route(None, KeyCode::KeyX), None);
        // The routes are the chat commands' own requests.
        assert!(matches!(shared::exchange::parse_command("/ex"), Some(shared::exchange::Command::Exchange(shared::exchange::ExchangeRequest::Open))));
        assert!(matches!(shared::exchange::parse_command("/deliver"), Some(shared::exchange::Command::Deliver(None))));
    }
    /// rc168-gather: a screen opened by owl waits for the server's pick, then shows that shop; a refusal closes it; an
    /// ordinary shop's screen is left alone.
    #[test]
    fn a_screen_opened_by_owl_becomes_the_shop_picked() {
        let owl = shared::inventory::OWL_SHOP_ID;
        let mut b = VendorBrowser::default();
        assert_eq!(owl_shop_answer(Some(owl), &b), None, "no answer yet");
        b.catalog = Some(shared::inventory::VendorCatalog { vendor_id: "PercivalPippin".into(), lines: vec![], ok: true, reason: String::new() });
        assert_eq!(owl_shop_answer(Some(owl), &b), Some(Some("PercivalPippin".into())));
        assert_eq!(owl_shop_answer(Some("PercivalPippin"), &b), None, "a shop opened at its counter");
        b.refused = Some(owl.into());
        assert_eq!(owl_shop_answer(Some(owl), &b), Some(None), "refused: closed");
    }
}

#[cfg(test)]
mod smuggler_grid_tests {
    use super::*;

    /// RC61 follow-ups: the smuggler's lines are HL beast by-products: one Ingredients group, each with
    /// HL's own icon (`UI_T_<Beast>_Byproduct`, HL's own casing such as `UI_T_Unicorn_ByProduct`).
    #[test]
    fn smuggler_lines_find_hl_icons() {
        let mut idx = std::collections::HashMap::new();
        for p in ["/Game/UI/Icons/Ingredients/UI_T_Unicorn_ByProduct", "/Game/UI/Icons/Ingredients/UI_T_Thestral_ByProduct", "/Game/UI/Icons/Ingredients/UI_T_Graphorn_Byproduct", "/Game/UI/Icons/Ingredients/UI_T_Hippogriff_Byproduct"] {
            idx.insert(p.rsplit('/').next().unwrap().to_ascii_lowercase(), p.to_owned());
        }
        for id in ["Unicorn_Byproduct", "Thestral_Byproduct", "Graphorn_Byproduct", "Hippogriff_Byproduct"] {
            assert_eq!(category_of(id), "VendorCategory_Ingredients", "{id}");
            assert!(super::super::icon_path(&idx, id).is_some(), "{id} has HL's icon");
        }
    }
}

#[cfg(test)]
mod prompt_tests {
    use super::*;

    fn npc(id: &str, kind: NpcKind, activity: &str) -> Npc {
        Npc { character: id.into(), activity: activity.into(), kind, task: Default::default(), look: None }
    }

    fn stocked() -> HashSet<String> {
        ["Penny", "Arn", "AlbieWeekes"].map(String::from).into()
    }

    /// rc125: the prompt shows over every shopkeeper a player trades with: Vendor NPCs (and the banker), and the
    /// `VendorStocks` keepers of other kinds at their vendor activity; not over vendor-activity townsfolk with no stock,
    /// nor a keeper off work.
    #[test]
    fn ids_read_as_names() {
        assert_eq!(spaced("GerboldOllivander"), "Gerbold Ollivander");
        assert_eq!(spaced("Penny"), "Penny");
    }

    #[test]
    fn the_salon_keeper_keeps_her_restyle_prompt() {
        assert!(!sells(&npc(crate::restyle::SALON_NPC, NpcKind::Vendor, "Vendor"), &stocked()));
    }

    #[test]
    fn who_offers_the_shop_prompt() {
        let s = stocked();
        assert!(sells(&npc("AlbieWeekes", NpcKind::Vendor, "HM_SpintwitchesVendor"), &s));
        assert!(sells(&npc(shared::bank::BANKER_ID, NpcKind::Vendor, "Bank"), &s), "the banker has no stock row");
        assert!(sells(&npc("Arn", NpcKind::Goblin, "TravelVendor_HS_AI_BigBridge_Morning"), &s), "a goblin keeper");
        assert!(sells(&npc("Penny", NpcKind::HouseElf, "HM_AvatarShop_PennyVendor"), &s), "a house-elf keeper");
        assert!(!sells(&npc("Arn", NpcKind::Goblin, "GoToBed"), &s), "off work");
        assert!(!sells(&npc("Sirona", NpcKind::Student, "HM_ThreeBroomsVendorHours"), &s), "nothing to sell");
        assert!(!sells(&npc("Arn", NpcKind::Goblin, "TravelVendor_HS_AI_BigBridge_Morning"), &HashSet::new()), "no keeper data: Vendor NPCs only");
    }

    /// A keeper with no body in view offers the prompt at her shop spot; her body, once in view, takes it over; the
    /// nearest wins; nothing beyond `INTERACT_M`.
    #[test]
    fn a_bodiless_keeper_is_talked_to_at_her_shop() {
        let s = stocked();
        let mut w = World::new();
        let (e_spot, e_penny, e_albie) = (w.spawn_empty().id(), w.spawn_empty().id(), w.spawn_empty().id());
        let spot = Vec3::new(376.4, -2.1, -681.4);
        let penny_c = ShopCounter { id: "Penny".into(), name: "Penny".into() };
        let counters = [(e_spot, spot, &penny_c)];
        let door = spot + Vec3::new(3.0, 0.0, -2.8);
        assert_eq!(shop_prompt(door, &[], &counters, &s), Some((e_spot, "Penny".into(), "Penny".into())), "at her door, no body");
        assert_eq!(shop_prompt(spot + Vec3::X * (INTERACT_M + 0.5), &[], &counters, &s), None, "out of reach");
        let penny = npc("Penny", NpcKind::HouseElf, "HM_AvatarShop_PennyVendor");
        let far = [(e_penny, spot + Vec3::X * 40.0, &penny, "Penny".to_owned())];
        assert_eq!(shop_prompt(door, &far, &counters, &s), None, "her body is in view elsewhere: not at the empty shop");
        let here = [(e_penny, door + Vec3::X, &penny, "Penny".to_owned())];
        assert_eq!(shop_prompt(door, &here, &counters, &s).map(|t| t.0), Some(e_penny), "her body");
        let albie = npc("AlbieWeekes", NpcKind::Vendor, "HM_SpintwitchesVendor");
        let both = [(e_albie, door + Vec3::X * 5.0, &albie, "Albie Weekes".to_owned())];
        assert_eq!(shop_prompt(door, &both, &counters, &s).map(|t| t.1), Some("Penny".into()), "the nearer one");
        assert_eq!(shop_prompt(door + Vec3::X * 3.0, &both, &counters, &s).map(|t| t.1), Some("AlbieWeekes".into()));
    }

    /// The prompt and E systems initialise and run in a World: a goblin keeper gets the prompt, a scripted `talk`
    /// opens his shop.
    #[test]
    fn prompt_systems_initialise() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).init_resource::<ButtonInput<KeyCode>>().init_resource::<HlVendorUi>().init_resource::<HlUiBot>().init_resource::<NearVendor>();
        app.init_resource::<ShopKeepers>().init_resource::<PendingTalk>().init_resource::<VendorBrowser>().add_systems(Update, (track_vendor_prompt, vendor_interact_key).chain());
        app.world_mut().resource_mut::<ShopKeepers>().stocked = stocked();
        app.world_mut().spawn((LocalPlayer, GlobalTransform::from_translation(Vec3::new(204.0, -64.0, 744.0))));
        app.world_mut().spawn((npc("Arn", NpcKind::Goblin, "TravelVendor_HS_AI_BigBridge_Morning"), GlobalTransform::from_translation(Vec3::new(204.2, -64.0, 745.4))));
        app.world_mut().spawn((ShopCounter { id: "Penny".into(), name: "Penny".into() }, GlobalTransform::from_translation(Vec3::new(376.4, -2.1, -681.4))));
        app.update();
        assert_eq!(app.world().resource::<NearVendor>().0.as_ref().map(|n| n.1.as_str()), Some("Arn"));
        app.world_mut().resource_mut::<PendingTalk>().0 = 1;
        app.update();
        assert!(matches!(app.world().resource::<HlUiBot>().0.as_slice(), [HlUiBotCmd::Vendor { id, sell: false }] if id == "Arn"));
        assert_eq!(app.world().resource::<PendingTalk>().0, 0);
        // rc148: the server's list (asked for when the prompt shows; no link here) leaves Arn out: the talk opens no window.
        app.world_mut().resource_mut::<HlUiBot>().0.clear();
        app.world_mut().resource_mut::<VendorBrowser>().vendors = vec![("PercivalPippin".into(), "J. Pippin's Potions".into())];
        app.world_mut().resource_mut::<PendingTalk>().0 = 1;
        app.update();
        assert!(app.world().resource::<HlUiBot>().0.is_empty());
    }

    /// rc148: talking to an HL shopkeeper the server's shop list leaves out (nothing for sale) delivers; a listed
    /// one, no list yet, the banker, a player's stall or a keeper HL has no stock rows for opens the shop.
    #[test]
    fn a_keeper_with_nothing_for_sale_takes_deliveries() {
        let s: HashSet<String> = ["ThomasBrown", "PercivalPippin", shared::bank::BANKER_ID].map(String::from).into();
        let listed = vec![("PercivalPippin".to_owned(), "J. Pippin's Potions".to_owned())];
        assert_eq!(talk_route("ThomasBrown", &listed, &s), Talk::Deliver);
        assert_eq!(talk_route("PercivalPippin", &listed, &s), Talk::Shop);
        assert_eq!(talk_route("ThomasBrown", &[], &s), Talk::Shop, "no list yet");
        assert_eq!(talk_route(shared::bank::BANKER_ID, &listed, &s), Talk::Shop);
        assert_eq!(talk_route("stall:Ava", &listed, &s), Talk::Shop);
        assert_eq!(talk_route("Smuggler", &listed, &s), Talk::Shop);
    }

    /// rc171-play: a stall without a shop-list entry still reads as the keeper's stall; the rarity word starts inside
    /// the frame.
    #[test]
    fn stall_title_and_rarity_inset() {
        if shared::social::env_on("OPENHL_STALL_TITLE") {
            assert_eq!(shop_title("stall:Bea"), "Bea's stall");
        }
        assert_eq!(shop_title("PercivalPippin"), "PercivalPippin");
        let mut n = Node::default();
        rarity_inset(&mut n);
        assert_eq!(n.margin.left, Val::Percent(RARITY_INSET_PCT));
    }
}
