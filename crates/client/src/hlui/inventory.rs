//! HL's gear screen (`UI_BP_FG_GearScreen`) bound to our server-authoritative inventory
//! (docs/design/gear-inventory.md). `I` opens it (the hand-built screen stays behind
//! `OPENHL_HLUI=0`), `Esc` steps back / closes, `Tab` switches Gear and Items.
//!
//! - Slots view: HL's six gear slot buttons (`gear_Headwear`, `gear_Face`, `gear_Neckwear`,
//!   `gear_Robes`, `gear_Gloves`, `gear_Outfit`, each a `UI_BP_GearButton`) show what's
//!   equipped (HL's icon, rarity frame); `playerInfo` shows the name and galleons. The wand /
//!   broom / mount slots are hidden (not gear in our game).
//! - Clicking a slot opens HL's `InventoryBox` for it: `gearTypeTitle` = HL's slot title, the
//!   `inventoryScrollBox` grid filled with `UI_BP_InventoryIconButton`s for every carried piece
//!   of that slot (the equipped one first, marked). Click selects (HL's `inventoryToolTip`
//!   shows name, rarity, description); click again equips — or unequips the equipped one.
//! - Items (`Tab`): the same grid with consumables and materials; click again uses one. HL's sort
//!   bar steps Newest / Alphabetical / Type (U06).
//!
//! Every action is the same `EquipItem` / `UnequipSlot` / `UseItem` request the old screen
//! sent; the server decides.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use lightyear::prelude::*;
use shared::{
    appearance::GearSlot,
    inventory::{EquipItem, UnequipSlot, UseItem},
    net::ReliableChannel,
};

use super::HlUi;
use super::anim::HlAnimPlayer;
use super::build::{HlInstance, desired_size, set_image, set_opacity, set_shown, set_text, set_tint, spawn_widget};
use super::vendor::{ICON_BUTTON, bind_icon, rarity_color};
use crate::camera::InputBlocked;
use crate::inventory::{PlayerInventory, gear_rarity, gear_slot_guess, is_gear};
use crate::net::NetClient;
use crate::ui_theme::UiTheme;

pub const GEAR_SCREEN: &str = "UI_BP_FG_GearScreen";
/// HL's inventory page (Items mode): category bar, item grid, details panel.
pub const INVENTORY_SCREEN: &str = "UI_BP_FG_InventoryScreen";
pub const CATEGORY_NAV: &str = "UI_BP_FG_CategoryNavBar";
const STRIDE: usize = 4;
const ITEM_STRIDE: usize = 5;

/// The inventory page's categories: (HL string key, fallback, icon id, consumables?).
const ITEM_CATS: [(&str, &str, &str, bool); 2] = [("Category_Potions", "Tools", "Category_Potions", true), ("Category_ResourceInventory", "Resources", "Category_ResourceInventory", false)];

/// U06: HL's sort modes for the item grid (`SortFilter`: `InventorySortText` between the
/// left / right buttons): (HL string key, fallback).
const SORTS: [(&str, &str); 3] = [("Inventory_Sort_Newest", "Sort by Newest"), ("Inventory_Sort_Alphabetical", "Sort Alphabetically"), ("Inventory_Sort_Type", "Sort by Type")];

/// The category's stacks in `sort` order (`SORTS`; the inventory lists oldest first).
fn sorted_rows(ui: &HlUi, inv: &PlayerInventory, cat: usize, sort: usize) -> Vec<(String, u32)> {
    let mut rows: Vec<(String, u32)> = inv.items.iter().filter(|s| in_cat(&s.id, cat)).map(|s| (s.id.clone(), s.qty)).collect();
    match sort % SORTS.len() {
        0 => rows.reverse(),
        1 => rows.sort_by_cached_key(|(id, _)| ui.item_name(id).map(str::to_owned).unwrap_or_else(|| crate::inventory::display_label(id)).to_lowercase()),
        _ => rows.sort_by(|a, b| a.0.cmp(&b.0)),
    }
    rows
}

/// U06 gear-grid order (HL's gear screen has no sort control; its native list puts the best
/// pieces first): rarity, highest first, then HL's item name. The equipped piece stays ahead
/// of these (the caller puts it first).
fn gear_sorted(ui: &HlUi, mut rows: Vec<(String, u32, bool)>) -> Vec<(String, u32, bool)> {
    rows.sort_by_cached_key(|(id, ..)| (std::cmp::Reverse(gear_rarity(id).map_or(0, |r| r as u8)), ui.item_name(id).map(str::to_owned).unwrap_or_else(|| crate::inventory::display_label(id)).to_lowercase(), id.clone()));
    rows
}

fn in_cat(id: &str, cat: usize) -> bool {
    !is_gear(id) && (shared::inventory::consumable(id).is_some() == ITEM_CATS[cat.min(ITEM_CATS.len() - 1)].3)
}

/// Our gear slots → HL's slot button and its title text, `GearSlot::ALL` order.
pub const SLOT_WIDGETS: [(&str, &str); 6] = [
    ("gear_Headwear", "headwearTitle"),
    ("gear_Face", "faceTitle"),
    ("gear_Neckwear", "neckwearTitle"),
    ("gear_Robes", "robesTitle"),
    ("gear_Gloves", "glovesTitle_1"),
    ("gear_Outfit", "outfitTitle"),
];

#[derive(Resource, Default)]
pub struct HlInventoryUi {
    pub open: bool,
    /// The slot whose gear grid is open (None = the slots view).
    pub slot: Option<usize>,
    /// Items mode (consumables and materials) instead of gear.
    pub items: bool,
    pub selected: Option<String>,
    /// Items mode: the category (`ITEM_CATS` index).
    pub cat: usize,
    /// Items mode: the sort (`SORTS` index).
    pub sort: usize,
    root: Option<Entity>,
    /// Which screen the instance is (HL's inventory page for Items, else the gear screen).
    built_items: bool,
    cats: Vec<HlInstance>,
    inst: Option<(Entity, HlInstance)>,
    key: u64,
    built_scale: f32,
}

#[derive(Component)]
struct GearRoot;

#[derive(Component, Clone, Debug)]
enum GAct {
    Slot(usize),
    Cat(usize),
    Sort(i32),
    Item { id: String, holder: Entity },
}

pub fn register(app: &mut App) {
    app.init_resource::<HlInventoryUi>().add_systems(Update, (toggle, build, refresh, clicks, hovers).chain().in_set(crate::net::NetSet));
}

fn toggle(keys: Res<ButtonInput<KeyCode>>, mut state: ResMut<HlInventoryUi>, mut blocked: ResMut<InputBlocked>, mut ui: ResMut<HlUi>, vendor: Res<super::vendor::HlVendorUi>) {
    if state.open {
        ui.request(GEAR_SCREEN);
        ui.request(ICON_BUTTON);
        ui.request(INVENTORY_SCREEN);
        ui.request(CATEGORY_NAV);
        ui.request(super::settings::CATEGORY_BUTTON);
        ui.request_icons(ITEM_CATS.iter().map(|c| c.2));
    }
    if keys.just_pressed(crate::bindings::key(crate::bindings::Act::Gear)) && !vendor.open {
        state.open = !state.open;
        state.slot = None;
        state.selected = None;
        blocked.0 = state.open;
    } else if state.open && keys.just_pressed(KeyCode::Escape) {
        if state.slot.is_some() || state.items {
            state.slot = None;
            state.items = false;
            state.selected = None;
        } else {
            state.open = false;
            blocked.0 = false;
        }
    } else if state.open && keys.just_pressed(KeyCode::Tab) {
        state.items = !state.items;
        state.slot = None;
        state.selected = None;
    }
}

fn window_scale(ui: &HlUi, win: &Query<&Window, With<PrimaryWindow>>) -> (f32, f32) {
    match win.single() {
        Ok(w) => (ui.dpi_scale(crate::shot::view_size(w), w.scale_factor()), w.scale_factor()),
        Err(_) => (1.0, 1.0),
    }
}

fn build(mut commands: Commands, mut state: ResMut<HlInventoryUi>, ui: Res<HlUi>, theme: Res<UiTheme>, win: Query<&Window, With<PrimaryWindow>>) {
    let (scale, phys) = window_scale(&ui, &win);
    if !state.open || (state.inst.is_some() && ((scale - state.built_scale).abs() > 0.01 || state.built_items != state.items)) {
        if let Some(r) = state.root.take() {
            commands.entity(r).despawn();
        }
        state.inst = None;
        if !state.open {
            return;
        }
    }
    if state.inst.is_some() || !theme.settled() || ui.ready(GEAR_SCREEN).is_none() || ui.ready(ICON_BUTTON).is_none() {
        return;
    }
    if state.items {
        if [INVENTORY_SCREEN, CATEGORY_NAV, super::settings::CATEGORY_BUTTON].iter().any(|n| ui.ready(n).is_none()) {
            return;
        }
        build_items(&mut commands, &mut state, &ui, &theme, scale, phys);
        return;
    }
    let root = commands
        .spawn((
            GearRoot,
            Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), ..default() },
            // HL dims the world behind the field guide; the character stays visible in the middle.
            BackgroundColor(Color::srgba(0.0, 0.0, 0.0, 0.45)),
            GlobalZIndex(500),
            Name::new("HL gear screen"),
        ))
        .id();
    let Some((holder, inst)) = spawn_widget(&mut commands, &ui, &theme, GEAR_SCREEN, Some(root), None, scale, phys) else { return };
    for show in ["SlotsPanel", "leftSlots", "rightSlots", "playerInfoBorder"] {
        if let Some(e) = inst.get(show) {
            set_shown(&mut commands, e, true);
        }
    }
    for hide in ["gear_WandStyle", "WandTitle", "MountSlot", "flyingMountTitle", "BroomSlot", "broomTitle", "broomUpgradePanel", "playerLevelMeter", "playerStats", "DraggableActorPanel"] {
        if let Some(e) = inst.get(hide) {
            set_shown(&mut commands, e, false);
        }
    }
    for (i, (button, _)) in SLOT_WIDGETS.iter().enumerate() {
        if let Some(b) = inst.get(&format!("{button}/TheButton")) {
            commands.entity(b).insert(GAct::Slot(i));
        }
    }
    // HL sizes the gear grid's scroll box from code: room for four tiles across, 650 tall.
    if let Some(sb) = inst.get("inventoryScrollBox/UI_BP_SimpleScrollBox") {
        let cell = desired_size(&ui, ICON_BUTTON).max(Vec2::splat(64.0));
        let (w, h) = ((cell.x * STRIDE as f32 + 10.0 * (STRIDE as f32 - 1.0) + 20.0) * scale, 650.0 * scale);
        commands.queue(move |world: &mut World| {
            let parent = world.get::<ChildOf>(sb).map(|c| c.parent());
            for e in [Some(sb), parent].into_iter().flatten() {
                if let Some(mut n) = world.get_mut::<Node>(e) {
                    n.width = px(w);
                    n.height = px(h);
                }
            }
        });
    }
    let _ = holder;
    state.root = Some(root);
    state.inst = Some((holder, inst));
    state.built_scale = scale;
    state.built_items = false;
    state.key = 0;
}

/// HL's inventory page (`UI_BP_FG_InventoryScreen`): HL's category bar (`UI_BP_FG_CategoryNavBar`
/// with `UI_BP_FG_CategoryBarButton`s, as the settings page) in its `AsyncNavBar`, the item grid
/// in its `InventoryScrollBox`, HL's details panel for the selection.
fn build_items(commands: &mut Commands, state: &mut HlInventoryUi, ui: &HlUi, theme: &UiTheme, scale: f32, phys: f32) {
    let root = commands
        .spawn((
            GearRoot,
            Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), ..default() },
            BackgroundColor(Color::srgba(0.0, 0.0, 0.0, 0.45)),
            GlobalZIndex(500),
            Name::new("HL inventory screen"),
        ))
        .id();
    let Some((holder, inst)) = spawn_widget(commands, ui, theme, INVENTORY_SCREEN, Some(root), None, scale, phys) else { return };
    for show in ["Root", "detailsPanel", "detailsPanel/item"] {
        if let Some(e) = inst.get(show) {
            set_shown(commands, e, true);
            set_opacity(commands, e, 1.0);
        }
    }
    // HL's sort bar: our sort modes, stepped by its arrows.
    for (n, t) in [("NavigateLeftText", "<"), ("NavigateRightText", ">")] {
        if let Some(e) = inst.get(n) {
            set_text(commands, e, t);
        }
    }
    for (n, d) in [("SortLeftButton", -1), ("SortRightButton", 1)] {
        if let Some(e) = inst.get(n) {
            commands.entity(e).insert(GAct::Sort(d));
        }
    }
    for hide in [
        "LoadingWidget",
        "InspectablePanel",
        "detailsPanel/destroyNotification",
        "detailsPanel/SellValue",
        "detailsPanel/detailsLegend",
        "detailsPanel/beastVivariumNotice",
        "detailsPanel/itemHeader/albinoIcon",
        "detailsPanel/itemHeader/genderIcon",
    ] {
        if let Some(e) = inst.get(hide) {
            set_shown(commands, e, false);
        }
    }
    state.cats.clear();
    // The bar's wrapper is auto-sized and centred on its slot (x = -800 from the middle): give
    // the bar its real size (HL's category buttons stacked) so the wrapper has one to centre.
    let btn = desired_size(ui, super::settings::CATEGORY_BUTTON).max(Vec2::new(100.0, 110.0));
    // Placed by hand at `AsyncNavBar`'s slot (anchor top-centre, x -800, y 150, alignment
    // (0.5, 0)) under the page's root: the async wrapper itself lays out at the wrong place.
    let (w, h) = (btn.x * scale, (btn.y + 12.0) * ITEM_CATS.len() as f32 * scale);
    let nav_node = Node { position_type: PositionType::Absolute, left: percent(50), top: px(150.0 * scale), margin: UiRect::left(px(-800.0 * scale - w * 0.5)), width: px(w), height: px(h), ..default() };
    if let Some(e) = inst.get("AsyncNavBar") {
        set_shown(commands, e, false);
    }
    if let Some(page) = inst.get("Root").or(Some(holder))
        && let Some((_, nav)) = spawn_widget(commands, ui, theme, CATEGORY_NAV, Some(page), Some(nav_node), scale, phys)
    {
        for hide in ["Overlay_5", "Overlay_4"] {
            if let Some(e) = nav.get(hide) {
                set_shown(commands, e, false);
            }
        }
        if let Some(list) = nav.get("CategoryList") {
            let size = desired_size(ui, super::settings::CATEGORY_BUTTON).max(Vec2::new(100.0, 110.0));
            for (i, (key, fallback, ..)) in ITEM_CATS.iter().enumerate() {
                let node = Node { width: px(size.x * scale), height: px(size.y * scale), margin: UiRect::vertical(px(6.0 * scale)), flex_shrink: 0.0, ..default() };
                let Some((_, b)) = spawn_widget(commands, ui, theme, super::settings::CATEGORY_BUTTON, Some(list), Some(node), scale, phys) else { continue };
                if let Some(t) = b.get("categoryTitle") {
                    set_text(commands, t, ui.loc(key).unwrap_or(fallback));
                }
                if let Some(btn) = b.get("TheButton") {
                    commands.entity(btn).insert(GAct::Cat(i));
                }
                state.cats.push(b);
            }
        }
    }
    // HL sizes the grid from code: ITEM_STRIDE tiles across, 650 tall.
    if let Some(sb) = inst.get("InventoryScrollBox/UI_BP_SimpleScrollBox") {
        let cell = desired_size(ui, ICON_BUTTON).max(Vec2::splat(64.0));
        let (w, h) = ((cell.x * ITEM_STRIDE as f32 + 10.0 * (ITEM_STRIDE as f32 - 1.0) + 20.0) * scale, 650.0 * scale);
        commands.queue(move |world: &mut World| {
            let parent = world.get::<ChildOf>(sb).map(|c| c.parent());
            for e in [Some(sb), parent].into_iter().flatten() {
                if let Some(mut n) = world.get_mut::<Node>(e) {
                    n.width = px(w);
                    n.height = px(h);
                }
            }
        });
    }
    state.root = Some(root);
    state.inst = Some((holder, inst));
    state.built_scale = scale;
    state.built_items = true;
    state.key = 0;
}

/// Items mode: the category's stacks in HL's grid, the selection in HL's details panel.
fn refresh_items(commands: &mut Commands, state: &HlInventoryUi, ui: &HlUi, theme: &UiTheme, inv: &PlayerInventory, scale: f32, phys: f32) {
    let Some((_, inst)) = state.inst.as_ref() else { return };
    let cat = state.cat.min(ITEM_CATS.len() - 1);
    if let Some(e) = inst.get("menuBoxTitle") {
        set_text(commands, e, ui.loc("Category_Inventory").unwrap_or("Inventory"));
    }
    if let (Some(e), Some(img)) = (inst.get("categoryIcon"), ui.icon(ITEM_CATS[cat].2)) {
        set_image(commands, e, img);
    }
    for (i, tab) in state.cats.iter().enumerate() {
        let on = i == cat;
        if let Some(e) = tab.get("categoryTitle") {
            set_tint(commands, e, if on { Color::srgb(0.88, 0.70, 0.26) } else { Color::WHITE });
        }
        if let (Some(e), Some(img)) = (tab.get("TheImage"), ui.icon(ITEM_CATS[i].2)) {
            set_image(commands, e, img);
        }
        if let Some(e) = tab.get("categoryCount") {
            let n = inv.items.iter().filter(|s| in_cat(&s.id, i)).count();
            set_text(commands, e, n.to_string());
        }
        for n in ["highlight", "BackGlitter"] {
            if let Some(e) = tab.get(n) {
                set_shown(commands, e, on);
                set_opacity(commands, e, if on { 1.0 } else { 0.0 });
            }
        }
    }
    if let Some(e) = inst.get("InventorySortText") {
        let (k, f) = SORTS[state.sort % SORTS.len()];
        set_text(commands, e, ui.loc(k).unwrap_or(f));
    }
    let rows = sorted_rows(ui, inv, cat, state.sort);
    if let Some(content) = inst.get("InventoryScrollBox/UI_BP_SimpleScrollBox/ScrollContent") {
        commands.entity(content).despawn_children();
        let cell = desired_size(ui, ICON_BUTTON).max(Vec2::splat(64.0));
        let grid = commands
            .spawn((
                Node {
                    display: Display::Grid,
                    grid_template_columns: vec![RepeatedGridTrack::px(ITEM_STRIDE as u16, cell.x * scale)],
                    grid_auto_rows: vec![GridTrack::px(cell.y * scale)],
                    column_gap: px(10.0 * scale),
                    row_gap: px(10.0 * scale),
                    ..default()
                },
                ChildOf(content),
            ))
            .id();
        for (k, (id, qty)) in rows.iter().enumerate() {
            let node = Node { grid_row: GridPlacement::start((k / ITEM_STRIDE + 1) as i16), grid_column: GridPlacement::start((k % ITEM_STRIDE + 1) as i16), width: px(cell.x * scale), height: px(cell.y * scale), ..default() };
            let Some((h, b)) = spawn_widget(commands, ui, theme, ICON_BUTTON, Some(grid), Some(node), scale, phys) else { continue };
            bind_icon(commands, ui, theme, &b, id, *qty, state.selected.as_deref() == Some(id.as_str()));
            if let Some(btn) = b.get("TheButton") {
                commands.entity(btn).insert(GAct::Item { id: id.clone(), holder: h });
            }
        }
    }
    // Details: the selection, else HL's empty message.
    let sel = state.selected.as_deref().filter(|id| rows.iter().any(|r| r.0 == *id));
    let d = |n: &str| inst.get(&format!("detailsPanel/{n}"));
    if let Some(e) = d("itemHeader") {
        set_shown(commands, e, sel.is_some());
    }
    if let Some(e) = d("itemHeader/itemTitle") {
        let name = sel.map(|id| ui.item_name(id).map(str::to_owned).unwrap_or_else(|| crate::inventory::display_label(id))).unwrap_or_default();
        set_text(commands, e, name);
    }
    if let Some(e) = d("detailsDescription") {
        let desc = sel.and_then(|id| ui.item_desc(id)).map(super::build::plain_text).unwrap_or_default();
        set_shown(commands, e, !desc.is_empty());
        set_text(commands, e, desc);
    }
    if let Some(e) = d("emptyInventoryMessage") {
        set_shown(commands, e, rows.is_empty());
        if rows.is_empty() {
            set_text(commands, e, ui.loc("InventoryEmpty").unwrap_or("Nothing here yet"));
        }
    }
}

fn hash_of(h: impl Hash) -> u64 {
    let mut s = DefaultHasher::new();
    h.hash(&mut s);
    s.finish()
}

/// HL's title for a gear slot (its own slot label, localized).
fn slot_title(ui: &HlUi, inst: &HlInstance, i: usize) -> String {
    let _ = inst;
    let slot = shared::appearance::GearSlot::ALL[i.min(5)];
    ui.loc(shared::inventory::slot_title_key(slot)).unwrap_or(shared::inventory::slot_word(slot)).to_owned()
}

fn refresh(
    mut commands: Commands,
    mut state: ResMut<HlInventoryUi>,
    mut ui: ResMut<HlUi>,
    theme: Res<UiTheme>,
    inv: Res<PlayerInventory>,
    names: Option<Res<crate::net::NetSettings>>,
    win: Query<&Window, With<PrimaryWindow>>,
) {
    let Some((holder, inst)) = state.inst.clone() else { return };
    let (scale, phys) = window_scale(&ui, &win);
    let equipped: Vec<&str> = inv.equipped.iter().flatten().map(String::as_str).collect();
    ui.request_icons(inv.items.iter().map(|s| s.id.as_str()).chain(equipped.iter().copied()));
    let icons = inv.items.iter().map(|s| s.id.as_str()).chain(equipped.iter().copied()).filter(|id| ui.item_icon(id).is_some()).count();
    let key = hash_of((&inv.items.iter().map(|s| (&s.id, s.qty)).collect::<Vec<_>>(), &inv.equipped, inv.money, state.slot, state.items, state.cat, state.sort, &state.selected, icons, ui.loc.is_some()));
    if key == state.key {
        return;
    }
    state.key = key;
    if state.built_items {
        refresh_items(&mut commands, &state, &ui, &theme, &inv, scale, phys);
        let _ = holder;
        return;
    }

    // Player info + slots.
    if let Some(e) = inst.get("name") {
        let n = names.as_ref().map(|n| n.args.name.clone()).unwrap_or_default();
        set_text(&mut commands, e, n);
    }
    if let Some(e) = inst.get("moneyBar/GalleonsText") {
        set_text(&mut commands, e, inv.money.to_string());
    }
    for (i, (button, title)) in SLOT_WIDGETS.iter().enumerate() {
        if let Some(t) = inst.get(title) {
            set_text(&mut commands, t, slot_title(&ui, &inst, i));
        }
        let eq = inv.equipped[i].as_deref();
        if let Some(img) = inst.get(&format!("{button}/TheImage")) {
            match eq.and_then(|id| ui.item_icon(id)) {
                Some(h) => {
                    set_image(&mut commands, img, h);
                    set_shown(&mut commands, img, true);
                }
                None => set_shown(&mut commands, img, false),
            }
        }
        if let Some(o) = inst.get(&format!("{button}/Outline_1")) {
            let c = eq.and_then(gear_rarity).map(|r| rarity_color(&theme, r, "Outline")).unwrap_or(Color::WHITE);
            set_tint(&mut commands, o, c);
        }
        if let Some(s) = inst.get(&format!("{button}/selectedOutline")) {
            set_shown(&mut commands, s, state.slot == Some(i));
        }
        for hide in ["upgradeArrow", "traitPulseRing", "buttonHighlight", "highlightBurst"] {
            if let Some(e) = inst.get(&format!("{button}/{hide}")) {
                set_shown(&mut commands, e, false);
            }
        }
    }

    // Grid view (a slot's gear, or the items).
    let grid_open = state.slot.is_some() || state.items;
    for e in ["leftSlots", "rightSlots", "playerInfoBorder"].iter().filter_map(|n| inst.get(n)) {
        set_shown(&mut commands, e, !grid_open);
    }
    if let Some(e) = inst.get("InventoryBox") {
        set_shown(&mut commands, e, grid_open);
    }
    let rows: Vec<(String, u32, bool)> = match (state.items, state.slot) {
        (true, _) => inv.items.iter().filter(|s| !is_gear(&s.id)).map(|s| (s.id.clone(), s.qty, false)).collect(),
        (false, Some(i)) => {
            let key = GearSlot::ALL[i].key();
            let mut v: Vec<(String, u32, bool)> = inv.equipped[i].iter().map(|id| (id.clone(), 1, true)).collect();
            v.extend(gear_sorted(&ui, inv.items.iter().filter(|s| gear_slot_guess(&s.id) == Some(key)).map(|s| (s.id.clone(), s.qty, false)).collect()));
            v
        }
        _ => vec![],
    };
    if let Some(e) = inst.get("gearTypeTitle") {
        let t = match (state.items, state.slot) {
            (true, _) => ui.loc("Category_Inventory").unwrap_or("Inventory").to_owned(),
            (false, Some(i)) => slot_title(&ui, &inst, i),
            _ => String::new(),
        };
        set_text(&mut commands, e, t);
    }
    if let Some(e) = inst.get("gearCount") {
        set_shown(&mut commands, e, false);
    }
    if let Some(grid) = inst.get("inventoryScrollBox/IconGrid") {
        commands.entity(grid).despawn_children();
        let cell = desired_size(&ui, ICON_BUTTON).max(Vec2::splat(64.0));
        let gap = 10.0;
        commands.entity(grid).entry::<Node>().and_modify(move |mut n| {
            n.display = Display::Grid;
            n.grid_template_columns = vec![RepeatedGridTrack::px(STRIDE as u16, cell.x * scale)];
            n.grid_template_rows = vec![];
            n.grid_auto_rows = vec![GridTrack::px(cell.y * scale)];
            n.column_gap = px(gap * scale);
            n.row_gap = px(gap * scale);
        });
        for (k, (id, qty, worn)) in rows.iter().enumerate() {
            let node = Node { grid_row: GridPlacement::start((k / STRIDE + 1) as i16), grid_column: GridPlacement::start((k % STRIDE + 1) as i16), width: px(cell.x * scale), height: px(cell.y * scale), ..default() };
            let Some((h, b)) = spawn_widget(&mut commands, &ui, &theme, ICON_BUTTON, Some(grid), Some(node), scale, phys) else { continue };
            bind_icon(&mut commands, &ui, &theme, &b, id, *qty, state.selected.as_deref() == Some(id.as_str()) || *worn);
            if let Some(btn) = b.get("TheButton") {
                commands.entity(btn).insert(GAct::Item { id: id.clone(), holder: h });
            }
        }
        if rows.is_empty() && grid_open {
            let msg = if state.items { "No items" } else { "No gear for this slot — buy some (J)" };
            commands.spawn((theme.text(msg, 18.0 * scale, theme.dim, crate::ui_theme::FontRole::Body), Node { grid_row: GridPlacement::start(1), grid_column: GridPlacement::span(STRIDE as u16), ..default() }, ChildOf(grid)));
        }
    }

    // Tooltip for the selection.
    let tip = if grid_open { "inventoryToolTip" } else { "gearTooltip" };
    let other = if grid_open { "gearTooltip" } else { "inventoryToolTip" };
    if let Some(e) = inst.get(other) {
        set_shown(&mut commands, e, false);
    }
    let sel = state.selected.clone();
    tooltip(&mut commands, &ui, &theme, &inst, tip, sel.as_deref(), rows.iter().any(|r| r.2 && Some(r.0.as_str()) == sel.as_deref()));
    let _ = holder;
}

/// Fills one of HL's `UI_BP_FG_GearInvTooltip`s.
fn tooltip(commands: &mut Commands, ui: &HlUi, theme: &UiTheme, inst: &HlInstance, tip: &str, id: Option<&str>, worn: bool) {
    let Some(panel) = inst.get(tip) else { return };
    let Some(id) = id else {
        set_shown(commands, panel, false);
        return;
    };
    set_shown(commands, panel, true);
    set_opacity(commands, panel, 1.0);
    let g = |n: &str| inst.get(&format!("{tip}/{n}"));
    let name = ui.item_name(id).map(str::to_owned).unwrap_or_else(|| crate::inventory::display_label(id));
    let desc = ui.item_desc(id).map(str::to_owned).unwrap_or_default();
    if let Some(e) = g("GearContent") {
        set_shown(commands, e, true);
    }
    for hide in ["SimpleContent", "emptyContent", "broomUpgradeDesc", "requiredLevelShield", "stats", "gearUpgrades", "itemTraits", "SellValue", "detailsLegend", "GearRarityFlame"] {
        if let Some(e) = g(hide) {
            set_shown(commands, e, false);
        }
    }
    if let Some(e) = g("equippedTitle") {
        set_shown(commands, e, worn);
    }
    // rc167: the name carries the rarity colour (as the pop-up does); HL's rarity word line sat over the frame's edge.
    if let Some(e) = g("itemTitle") {
        set_text(commands, e, name);
        if let Some(rr) = gear_rarity(id) {
            set_tint(commands, e, rarity_color(theme, rr, "Text"));
        }
    }
    if let Some(e) = g("itemType") {
        set_shown(commands, e, false);
    }
    // rc167: the piece's two numbers lead its description.
    let desc = crate::inventory::with_stats(id, &desc);
    if let Some(e) = g("itemDesc") {
        set_text(commands, e, desc.clone());
        set_shown(commands, e, !desc.is_empty());
    }
}

fn clicks(
    q: Query<(&Interaction, &GAct), Changed<Interaction>>,
    mut state: ResMut<HlInventoryUi>,
    inv: Res<PlayerInventory>,
    mut equip: Query<&mut MessageSender<EquipItem>, With<NetClient>>,
    mut unequip: Query<&mut MessageSender<UnequipSlot>, With<NetClient>>,
    mut use_item: Query<&mut MessageSender<UseItem>, With<NetClient>>,
) {
    for (i, act) in &q {
        if *i != Interaction::Pressed {
            continue;
        }
        match act {
            GAct::Cat(c) => {
                state.cat = *c;
                state.selected = None;
            }
            GAct::Sort(d) => state.sort = (state.sort as i32 + d).rem_euclid(SORTS.len() as i32) as usize,
            GAct::Slot(s) => {
                state.items = false;
                state.slot = Some(*s);
                state.selected = inv.equipped[*s].clone();
            }
            GAct::Item { id, .. } => {
                if state.selected.as_deref() != Some(id.as_str()) {
                    state.selected = Some(id.clone());
                    continue;
                }
                if state.items {
                    if let Ok(mut tx) = use_item.single_mut() {
                        tx.send::<ReliableChannel>(UseItem(id.clone()));
                    }
                } else if let Some(s) = inv.equipped.iter().position(|e| e.as_deref() == Some(id.as_str())) {
                    if let Ok(mut tx) = unequip.single_mut() {
                        tx.send::<ReliableChannel>(UnequipSlot(s as u8));
                    }
                } else if let Ok(mut tx) = equip.single_mut() {
                    tx.send::<ReliableChannel>(EquipItem(id.clone()));
                }
            }
        }
    }
}

fn hovers(q: Query<(&Interaction, &GAct), Changed<Interaction>>, mut holders: Query<(&HlInstance, &mut HlAnimPlayer)>) {
    for (i, act) in &q {
        let GAct::Item { holder, .. } = act else { continue };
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

#[cfg(test)]
mod tests {
    use super::*;

    /// U06: the gear grid lists the rarest pieces first, then by name.
    #[test]
    fn gear_grid_sorts_by_rarity_then_name() {
        let ui = HlUi::default();
        let rows = ["Hat_B_Common", "Hat_A_Legendary", "Hat_C_Rare", "Hat_A_Rare"].map(|id| (id.to_owned(), 1, false)).to_vec();
        let ids: Vec<String> = gear_sorted(&ui, rows).into_iter().map(|r| r.0).collect();
        assert_eq!(ids, ["Hat_A_Legendary", "Hat_A_Rare", "Hat_C_Rare", "Hat_B_Common"]);
    }
}
