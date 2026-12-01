//! The `I` screen's layout and click handling (see the module doc in `mod.rs`).

use bevy::prelude::*;
use lightyear::prelude::*;
use shared::{
    appearance::GearSlot,
    inventory::{BuyItem, EquipItem, SellItem, UnequipSlot, UseItem, VendorListRequest, VendorOpen},
    net::ReliableChannel,
};

use super::{LastFeedback, PlayerInventory, VendorBrowser, display_label, gear_rarity, is_gear};
use crate::{
    camera::InputBlocked,
    net::NetClient,
    ui_theme::{self, FontRole, UiTheme},
};

#[derive(Resource, Default)]
pub struct InvUiState {
    pub open: bool,
}

#[derive(Component)]
pub struct InvRoot;
#[derive(Component)]
pub(super) struct InvBody;

#[derive(Component, Clone, PartialEq)]
pub(super) enum InvAct {
    Close,
    Equip(String),
    Unequip(u8),
    Use(String),
    OpenVendor(String),
    Buy(String, String),
    Sell(String),
}

pub fn build_root(mut commands: Commands) {
    commands.spawn((
        InvRoot,
        Node {
            position_type: PositionType::Absolute,
            left: px(0),
            top: px(0),
            right: px(0),
            bottom: px(0),
            display: Display::None,
            flex_direction: FlexDirection::Column,
            padding: UiRect::all(px(24)),
            overflow: Overflow::clip(),
            ..default()
        },
        BackgroundColor(Color::BLACK.with_alpha(0.88)),
        GlobalZIndex(500),
    ));
}

/// `I` toggles the screen; `Escape` closes it (same posture as the map screen).
pub(super) fn toggle(keys: Res<ButtonInput<KeyCode>>, mut state: ResMut<InvUiState>, mut root: Query<&mut Node, With<InvRoot>>, mut blocked: ResMut<InputBlocked>) {
    // With HL's real screens on, `I` opens HL's gear screen (`crate::hlui::inventory`) and `J`
    // its shop; this hand-built one stays reachable with `OPENHL_HLUI=0` and the `openinv` bot step.
    if crate::hlui::enabled() && !state.open {
        return;
    }
    if keys.just_pressed(crate::bindings::key(crate::bindings::Act::Gear)) {
        state.open = !state.open;
    } else if state.open && keys.just_pressed(KeyCode::Escape) {
        state.open = false;
    } else {
        return;
    }
    if let Ok(mut node) = root.single_mut() {
        node.display = if state.open { Display::Flex } else { Display::None };
    }
    blocked.0 = state.open;
}

/// Asks for the vendor list once, the first time the screen opens.
pub(super) fn request_vendor_list(state: Res<InvUiState>, mut browser: ResMut<VendorBrowser>, mut client: Query<&mut MessageSender<VendorListRequest>, With<NetClient>>) {
    if !state.open || browser.requested {
        return;
    }
    if let Ok(mut tx) = client.single_mut() {
        tx.send::<shared::net::ReliableChannel>(VendorListRequest);
        browser.requested = true;
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn clicks(
    buttons: Query<(&Interaction, &InvAct), Changed<Interaction>>,
    mut state: ResMut<InvUiState>,
    mut root: Query<&mut Node, With<InvRoot>>,
    mut blocked: ResMut<InputBlocked>,
    mut browser: ResMut<VendorBrowser>,
    mut equip: Query<&mut MessageSender<EquipItem>, With<NetClient>>,
    mut unequip: Query<&mut MessageSender<UnequipSlot>, With<NetClient>>,
    mut use_item: Query<&mut MessageSender<UseItem>, With<NetClient>>,
    mut open_vendor: Query<&mut MessageSender<VendorOpen>, With<NetClient>>,
    mut buy: Query<&mut MessageSender<BuyItem>, With<NetClient>>,
    mut sell: Query<&mut MessageSender<SellItem>, With<NetClient>>,
) {
    for (interaction, act) in &buttons {
        if *interaction != Interaction::Pressed {
            continue;
        }
        match act {
            InvAct::Close => {
                state.open = false;
                if let Ok(mut node) = root.single_mut() {
                    node.display = Display::None;
                }
                blocked.0 = false;
            }
            InvAct::Equip(id) => {
                if let Ok(mut tx) = equip.single_mut() {
                    tx.send::<ReliableChannel>(EquipItem(id.clone()));
                }
            }
            InvAct::Unequip(slot) => {
                if let Ok(mut tx) = unequip.single_mut() {
                    tx.send::<ReliableChannel>(UnequipSlot(*slot));
                }
            }
            InvAct::Use(id) => {
                if let Ok(mut tx) = use_item.single_mut() {
                    tx.send::<ReliableChannel>(UseItem(id.clone()));
                }
            }
            InvAct::OpenVendor(id) => {
                browser.open = Some(id.clone());
                if let Ok(mut tx) = open_vendor.single_mut() {
                    tx.send::<ReliableChannel>(VendorOpen(id.clone()));
                }
            }
            InvAct::Buy(vendor, item) => {
                if let Ok(mut tx) = buy.single_mut() {
                    tx.send::<ReliableChannel>(BuyItem { vendor_id: vendor.clone(), item_id: item.clone(), qty: 1 });
                }
            }
            InvAct::Sell(item) => {
                if let Ok(mut tx) = sell.single_mut() {
                    tx.send::<ReliableChannel>(SellItem { item_id: item.clone(), qty: 1 });
                }
            }
        }
    }
}

/// Rebuilds the whole panel whenever something shown on it changed (same "rebuild from a
/// comparable key" posture as `floo::map_ui::rebuild`): cheap at this scale (a handful of
/// items/vendors), far simpler than patching individual widgets.
pub(super) fn rebuild(
    mut commands: Commands,
    state: Res<InvUiState>,
    inv: Res<PlayerInventory>,
    browser: Res<VendorBrowser>,
    feedback: Res<LastFeedback>,
    time: Res<Time<Real>>,
    theme: Res<UiTheme>,
    root: Query<Entity, With<InvRoot>>,
    old_body: Query<Entity, With<InvBody>>,
    mut last: Local<(bool, u32, usize, usize, Option<String>, usize, bool)>,
) {
    let feedback_shown = feedback.0.as_ref().is_some_and(|(_, at)| time.elapsed_secs() - at < 4.0);
    let key = (state.open, inv.money, inv.items.len(), browser.vendors.len(), browser.open.clone(), browser.catalog.as_ref().map_or(0, |c| c.lines.len()), feedback_shown);
    if !state.open || key == *last || !theme.settled() {
        *last = key;
        return;
    }
    *last = key;
    let Ok(root) = root.single() else { return };
    for e in &old_body {
        commands.entity(e).despawn();
    }
    let body = commands.spawn((InvBody, Node { flex_direction: FlexDirection::Column, row_gap: px(10), width: percent(100), height: percent(100), ..default() }, ChildOf(root))).id();

    // Header: title, money, close.
    let header = commands.spawn((Node { flex_direction: FlexDirection::Row, justify_content: JustifyContent::SpaceBetween, align_items: AlignItems::Center, ..default() }, ChildOf(body))).id();
    commands.spawn((theme.text("Bag & Vendors", 28.0, theme.gold, FontRole::Header), ChildOf(header)));
    commands.spawn((theme.text(format!("{} Galleons", inv.money), 20.0, theme.text, FontRole::Body), ChildOf(header)));
    ui_theme::spawn_button(&mut commands, header, &theme, "Close [Esc]", InvAct::Close, false, 16.0);
    if feedback_shown
        && let Some((msg, _)) = &feedback.0
    {
        commands.spawn((theme.text(msg.clone(), 15.0, theme.dim, FontRole::Body), ChildOf(body)));
    }

    let columns = commands.spawn((Node { flex_direction: FlexDirection::Row, column_gap: px(16), flex_grow: 1.0, overflow: Overflow::clip(), ..default() }, ChildOf(body))).id();

    // Equipped slots.
    let equipped_panel = ui_theme::spawn_panel(&mut commands, columns, &theme, Node { flex_direction: FlexDirection::Column, width: px(260), padding: UiRect::all(px(10)), row_gap: px(6), ..default() });
    commands.spawn((theme.text("Equipped", 18.0, theme.gold, FontRole::Header), ChildOf(equipped_panel)));
    for (i, slot) in GearSlot::ALL.iter().enumerate() {
        let row = commands.spawn((Node { flex_direction: FlexDirection::Row, justify_content: JustifyContent::SpaceBetween, align_items: AlignItems::Center, ..default() }, ChildOf(equipped_panel))).id();
        let label = match &inv.equipped[i] {
            Some(id) => format!("{}: {}", slot.key(), display_label(id)),
            None => format!("{}: (empty)", slot.key()),
        };
        commands.spawn((theme.text(label, 13.0, theme.text, FontRole::Body), ChildOf(row)));
        if inv.equipped[i].is_some() {
            ui_theme::spawn_button(&mut commands, row, &theme, "Unequip", InvAct::Unequip(i as u8), false, 11.0);
        }
    }

    // Carried items.
    let bag_panel = ui_theme::spawn_panel(&mut commands, columns, &theme, Node { flex_direction: FlexDirection::Column, width: px(360), padding: UiRect::all(px(10)), row_gap: px(6), overflow: Overflow::clip_y(), ..default() });
    commands.spawn((theme.text("Carried", 18.0, theme.gold, FontRole::Header), ChildOf(bag_panel)));
    if inv.items.is_empty() {
        commands.spawn((theme.text("(nothing yet — loot, or buy from a vendor)", 13.0, theme.dim, FontRole::Body), ChildOf(bag_panel)));
    }
    for stack in &inv.items {
        let row = commands.spawn((Node { flex_direction: FlexDirection::Row, justify_content: JustifyContent::SpaceBetween, align_items: AlignItems::Center, ..default() }, ChildOf(bag_panel))).id();
        let color = gear_rarity(&stack.id).map(|r| { let c = r.color(); Color::srgb(c[0], c[1], c[2]) }).unwrap_or(theme.text);
        commands.spawn((theme.text(format!("{} x{}", display_label(&stack.id), stack.qty), 13.0, color, FontRole::Body), ChildOf(row)));
        let actions = commands.spawn((Node { flex_direction: FlexDirection::Row, column_gap: px(4), ..default() }, ChildOf(row))).id();
        if is_gear(&stack.id) {
            ui_theme::spawn_button(&mut commands, actions, &theme, "Equip", InvAct::Equip(stack.id.clone()), false, 11.0);
        } else if shared::inventory::consumable(&stack.id).is_some() {
            ui_theme::spawn_button(&mut commands, actions, &theme, "Use", InvAct::Use(stack.id.clone()), false, 11.0);
        }
        if browser.open.is_some() {
            ui_theme::spawn_button(&mut commands, actions, &theme, "Sell", InvAct::Sell(stack.id.clone()), false, 11.0);
        }
    }

    // Vendors.
    let vendor_panel = ui_theme::spawn_panel(&mut commands, columns, &theme, Node { flex_direction: FlexDirection::Column, flex_grow: 1.0, padding: UiRect::all(px(10)), row_gap: px(6), overflow: Overflow::clip_y(), ..default() });
    commands.spawn((theme.text("Vendors", 18.0, theme.gold, FontRole::Header), ChildOf(vendor_panel)));
    if browser.vendors.is_empty() {
        commands.spawn((theme.text("loading…", 13.0, theme.dim, FontRole::Body), ChildOf(vendor_panel)));
    }
    let list = commands.spawn((Node { flex_direction: FlexDirection::Row, flex_wrap: FlexWrap::Wrap, column_gap: px(4), row_gap: px(4), ..default() }, ChildOf(vendor_panel))).id();
    for (id, name) in &browser.vendors {
        let selected = browser.open.as_deref() == Some(id.as_str());
        ui_theme::spawn_button(&mut commands, list, &theme, name, InvAct::OpenVendor(id.clone()), selected, 11.0);
    }
    if let Some(cat) = &browser.catalog {
        commands.spawn((theme.text(format!("{}'s stock", browser.vendors.iter().find(|(i, _)| *i == cat.vendor_id).map_or(cat.vendor_id.as_str(), |(_, n)| n)), 15.0, theme.text, FontRole::Body), ChildOf(vendor_panel)));
        for line in &cat.lines {
            let row = commands.spawn((Node { flex_direction: FlexDirection::Row, justify_content: JustifyContent::SpaceBetween, align_items: AlignItems::Center, ..default() }, ChildOf(vendor_panel))).id();
            let afford = inv.money >= line.price;
            commands.spawn((theme.text(format!("{} — {}g", display_label(&line.item_id), line.price), 13.0, if afford { theme.text } else { theme.error }, FontRole::Body), ChildOf(row)));
            ui_theme::spawn_button(&mut commands, row, &theme, "Buy", InvAct::Buy(cat.vendor_id.clone(), line.item_id.clone()), false, 11.0);
        }
    }
}
