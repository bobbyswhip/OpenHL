//! Guidance pass (docs/design/fun-review.md backlog 3): the **house project** at your house's chest,
//! on HL's own shop screen (`UI_BP_Vendor`, as the Exchange and the trade window are).
//!
//! `E` at your own house chest in the common room with no House Tokens to deposit
//! (`crate::flykeys::NearHouseChest`) opens it; so does `/project` in chat (the old way, kept). The
//! first tab lists the term's needs (HL tiles: what the house has given / what it needs), the second
//! your bag. Click a need you carry, then `F` / `Enter` gives all you carry of it (the server clamps to
//! what is still needed and pays house points within the weekly cap); `Esc` closes. Every donation
//! is the same `CraftsRequest::Donate` the chat command sends.
//!
//! Escape: `OPENHL_ECON_INTERACT=0` (no chest screen; `/project` in chat as before).

use std::sync::atomic::{AtomicBool, Ordering};

use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use shared::crafts::ProjectInfo;

use super::HlUi;
use super::anim::HlAnimPlayer;
use super::build::{HlInstance, desired_size, set_shown, set_text, spawn_widget};
use super::loom::CraftsView;
use super::vendor::{CATEGORIES, ICON_BUTTON, ITEM_GROUP, LEGEND_ITEM, NAV_BUTTON, VENDOR, bind_icon, category_of};
use crate::camera::InputBlocked;
use crate::inventory::PlayerInventory;
use crate::ui_theme::UiTheme;

const STRIDE: usize = 4;
const WIDGETS: [&str; 5] = [VENDOR, ITEM_GROUP, ICON_BUTTON, NAV_BUTTON, LEGEND_ITEM];

/// `OPENHL_ECON_INTERACT=0`: the economy's HL interactions are off (chat commands only, as before).
pub fn interact_enabled() -> bool {
    shared::social::env_on("OPENHL_ECON_INTERACT")
}

static OPEN: AtomicBool = AtomicBool::new(false);

/// Opens the screen on the next frame (the house chest's `E`, bot steps).
pub fn open() {
    OPEN.store(true, Ordering::Relaxed);
}

#[derive(Resource, Default)]
pub struct HlProjectUi {
    pub open: bool,
    /// The bag tab (else the project's needs).
    pub bag: bool,
    pub selected: Option<String>,
    root: Option<Entity>,
    inst: Option<(Entity, HlInstance)>,
    key: u64,
    built_scale: f32,
    error_shown_at: f32,
}

#[derive(Component)]
struct ProjectRoot;

#[derive(Component, Clone, Debug)]
enum PAct {
    Item(String),
    Tab(bool),
}

#[derive(Component)]
struct NavEntry(PAct, HlInstance);

pub fn register(app: &mut App) {
    app.init_resource::<HlProjectUi>().init_resource::<CraftsView>().add_systems(Update, (keys, build, refresh, clicks, error_banner).chain().in_set(crate::net::NetSet));
}

/// What a donation of `item` gives now: all you carry, clamped to what is still needed (0: nothing).
pub fn donation(p: &ProjectInfo, inv: &PlayerInventory, item: &str) -> u32 {
    let carried: u32 = inv.items.iter().filter(|s| s.id == item).map(|s| s.qty).sum();
    let open = p.needs.iter().find(|n| n.0 == item).map_or(0, |n| n.1.saturating_sub(n.2));
    if p.done { 0 } else { carried.min(open) }
}

fn keys(keys: Res<ButtonInput<KeyCode>>, view: Res<CraftsView>, inv: Res<PlayerInventory>, mut ui: ResMut<HlProjectUi>, mut blocked: ResMut<InputBlocked>, mut hl: ResMut<HlUi>) {
    if OPEN.swap(false, Ordering::Relaxed) && !ui.open {
        ui.open = true;
        ui.bag = false;
        ui.selected = None;
        blocked.0 = true;
        super::loom::command("/project");
    }
    if !ui.open {
        return;
    }
    for n in WIDGETS {
        hl.request(n);
    }
    if keys.just_pressed(KeyCode::Escape) {
        ui.open = false;
        blocked.0 = false;
        return;
    }
    if keys.just_pressed(KeyCode::Tab) {
        ui.bag = !ui.bag;
        ui.selected = None;
    }
    if (keys.just_pressed(KeyCode::KeyF) || keys.just_pressed(KeyCode::Enter))
        && let (Some(item), Some(p)) = (ui.selected.clone(), view.sync.as_ref().and_then(|s| s.project.as_ref()))
    {
        let qty = donation(p, &inv, &item).max(1);
        super::loom::command(&format!("/project donate {item} {qty}"));
    }
}

fn window_scale(ui: &HlUi, win: &Query<&Window, With<PrimaryWindow>>) -> (f32, f32) {
    match win.single() {
        Ok(w) => (ui.dpi_scale(crate::shot::view_size(w), w.scale_factor()), w.scale_factor()),
        Err(_) => (1.0, 1.0),
    }
}

fn build(mut commands: Commands, mut state: ResMut<HlProjectUi>, mut ui: ResMut<HlUi>, theme: Res<UiTheme>, win: Query<&Window, With<PrimaryWindow>>) {
    let (scale, phys) = window_scale(&ui, &win);
    if !state.open || (state.inst.is_some() && (scale - state.built_scale).abs() > 0.01) {
        if let Some(r) = state.root.take() {
            commands.entity(r).despawn();
        }
        state.inst = None;
        if !state.open {
            return;
        }
    }
    if state.inst.is_some() || !theme.settled() || WIDGETS.iter().any(|n| ui.ready(n).is_none()) || !super::build::keys_ready(&mut ui, &["F", "Tab", "Esc"]) {
        return;
    }
    let root = commands
        .spawn((ProjectRoot, Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), ..default() }, GlobalZIndex(500), Name::new("HL house project screen")))
        .id();
    let Some((holder, inst)) = spawn_widget(&mut commands, &ui, &theme, VENDOR, Some(root), None, scale, phys) else { return };
    let mut player = HlAnimPlayer::default();
    for a in ["FadeIn_Shop", "FadeIn_ShopRB", "UI_BP_BackgroundSmoke_Vendor/FadeIn_SmokeFluid_RB", "UI_BP_BackgroundSmoke_Vendor/FadeIn_SmokeFluid_Vortex"] {
        player.play(&inst, a, false);
    }
    commands.entity(holder).insert(player);
    if let Some(list) = inst.get("NavBarHorizontal/CategoryListH") {
        let size = desired_size(&ui, NAV_BUTTON).max(Vec2::new(120.0, 50.0));
        for (bag, key, fallback) in [(false, "", "Project"), (true, "Menu_Inventory", "Inventory")] {
            let node = Node { width: px(size.x * scale), height: px(size.y * scale), margin: UiRect::horizontal(px(6.0 * scale)), ..default() };
            if let Some((_, b)) = spawn_widget(&mut commands, &ui, &theme, NAV_BUTTON, Some(list), Some(node), scale, phys) {
                if let Some(t) = b.get("TheText") {
                    let label = if key.is_empty() { fallback } else { ui.loc(key).unwrap_or(fallback) };
                    set_text(&mut commands, t, label.to_uppercase());
                }
                if let Some(btn) = b.get("TheButton") {
                    commands.entity(btn).insert(PAct::Tab(bag));
                }
                commands.spawn((NavEntry(PAct::Tab(bag), b), Node { display: Display::None, ..default() }, ChildOf(root)));
            }
        }
    }
    if let Some(panel) = inst.get("Legend/ParentLegendPanel") {
        let entries: [(&[&str], &str); 3] = [(&["F"], "Donate"), (&["Tab"], "Project · Inventory"), (&["Esc"], ui.loc("Menu_Back").unwrap_or("Back"))];
        for (keys, label) in entries {
            if let Some((_, l)) = spawn_widget(&mut commands, &ui, &theme, LEGEND_ITEM, Some(panel), Some(Node { margin: UiRect::horizontal(px(12.0 * scale)), ..default() }), scale, phys) {
                super::build::bind_legend(&mut commands, &ui, &l, keys, label, scale);
            }
        }
    }
    for hide in ["VendorShopIcon", "itemDetails"] {
        if let Some(e) = inst.get(hide) {
            set_shown(&mut commands, e, false);
        }
    }
    state.root = Some(root);
    state.inst = Some((holder, inst));
    state.built_scale = scale;
    state.key = 0;
}

fn hash_of(h: impl std::hash::Hash) -> u64 {
    use std::hash::Hasher;
    let mut s = std::collections::hash_map::DefaultHasher::new();
    h.hash(&mut s);
    s.finish()
}

/// The groups a tab lists: (label, [(tile id, count)]). Needs: one group per need, the tile's count
/// what you carry; the bag: by HL's categories, needs only.
pub fn groups(p: Option<&ProjectInfo>, bag: &[(String, u32)], tab_bag: bool, name: impl Fn(&str) -> String) -> Vec<(String, Vec<(String, u32)>)> {
    let Some(p) = p else { return vec![] };
    let carried = |id: &str| bag.iter().filter(|b| b.0 == id).map(|b| b.1).sum::<u32>();
    if !tab_bag {
        return p.needs.iter().map(|(id, need, got)| (format!("{} · {got} / {need}", name(id)), vec![(id.clone(), carried(id))])).collect();
    }
    let wanted = |id: &str| p.needs.iter().any(|n| n.0 == id && n.2 < n.1);
    let mut g = vec![];
    for cat in CATEGORIES {
        let items: Vec<(String, u32)> = bag.iter().filter(|r| category_of(&r.0) == *cat && wanted(&r.0)).cloned().collect();
        if !items.is_empty() {
            g.push(((*cat).to_owned(), items));
        }
    }
    g
}

#[allow(clippy::too_many_arguments)]
fn refresh(
    mut commands: Commands,
    view: Res<CraftsView>,
    mut state: ResMut<HlProjectUi>,
    mut ui: ResMut<HlUi>,
    theme: Res<UiTheme>,
    inv: Res<PlayerInventory>,
    win: Query<&Window, With<PrimaryWindow>>,
    navs: Query<&NavEntry>,
    children: Query<&Children>,
) {
    let Some((_, inst)) = state.inst.clone() else { return };
    let (scale, phys) = window_scale(&ui, &win);
    let project = view.sync.as_ref().and_then(|s| s.project.clone());
    let bag: Vec<(String, u32)> = inv.items.iter().map(|i| (i.id.clone(), i.qty)).collect();
    let gs = {
        let ui_ref = &*ui;
        groups(project.as_ref(), &bag, state.bag, |id| ui_ref.item_name(id).map(str::to_owned).unwrap_or_else(|| crate::inventory::display_label(id)))
    };
    let gs: Vec<(String, Vec<(String, u32)>)> = gs.into_iter().map(|(l, t)| (if state.bag { ui.loc(&l).unwrap_or(&l).to_owned() } else { l }, t)).collect();
    ui.request_icons(gs.iter().flat_map(|g| g.1.iter().map(|t| t.0.as_str())));
    let icons = gs.iter().flat_map(|g| g.1.iter()).filter(|t| ui.item_icon(&t.0).is_some()).count();
    let key = hash_of((state.bag, &state.selected, format!("{project:?}"), &bag, inv.money, icons, (scale * 100.0) as i32));
    if key == state.key {
        return;
    }
    state.key = key;
    if let Some(e) = inst.get("VendorShopName") {
        set_text(&mut commands, e, project.as_ref().map_or_else(|| "House project".to_owned(), |p| p.title.clone()));
    }
    if let Some(e) = inst.get("categoryText") {
        let line = match &project {
            Some(p) if p.done => shared::crafts::ProjectPerk::of(&p.id).map_or_else(|| "Finished: thank you!".to_owned(), |k| format!("Finished: {}", k.line())),
            Some(p) => format!("{} given · {} / {} house points this week", p.mine, p.hp_week, p.hp_week_cap),
            None => "No project this term".to_owned(),
        };
        set_text(&mut commands, e, line);
    }
    if let Some(e) = inst.get("MoneyBar/GalleonsText") {
        set_text(&mut commands, e, inv.money.to_string());
    }
    if let Some(sw) = inst.get("ContentSwitcher") {
        super::anim::set_switcher(&mut commands, &children, sw, if state.bag { 1 } else { 0 });
    }
    for n in &navs {
        let on = matches!(n.0, PAct::Tab(b) if b == state.bag);
        for h in ["highlight", "highlightBack"] {
            if let Some(e) = n.1.get(h) {
                set_shown(&mut commands, e, on);
            }
        }
    }
    let Some(list) = inst.get(if state.bag { "PlayerVerticalBox" } else { "VendorVerticalBox" }) else { return };
    commands.entity(list).despawn_children();
    let cell = desired_size(&ui, ICON_BUTTON).max(Vec2::splat(64.0));
    let gap = 8.0;
    for (label, tiles) in gs {
        let rows = tiles.len().div_ceil(STRIDE).max(1);
        let height = 40.0 + rows as f32 * (cell.y + gap) + 16.0;
        let Some((_, g)) = spawn_widget(&mut commands, &ui, &theme, ITEM_GROUP, Some(list), Some(Node { width: percent(100), height: px(height * scale), flex_shrink: 0.0, ..default() }), scale, phys) else { continue };
        if let Some(t) = g.get("ItemCategoryLabel") {
            set_text(&mut commands, t, label);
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
        for (k, (id, qty)) in tiles.into_iter().enumerate() {
            let node = Node { grid_row: GridPlacement::start((k / STRIDE + 1) as i16), grid_column: GridPlacement::start((k % STRIDE + 1) as i16), width: px(cell.x * scale), height: px(cell.y * scale), ..default() };
            let Some((_, b)) = spawn_widget(&mut commands, &ui, &theme, ICON_BUTTON, Some(grid), Some(node), scale, phys) else { continue };
            bind_icon(&mut commands, &ui, &theme, &b, &id, qty, state.selected.as_deref() == Some(id.as_str()));
            if let Some(btn) = b.get("TheButton") {
                commands.entity(btn).insert(PAct::Item(id));
            }
        }
    }
}

fn clicks(q: Query<(&Interaction, &PAct), Changed<Interaction>>, mut state: ResMut<HlProjectUi>) {
    for (i, act) in &q {
        if *i != Interaction::Pressed {
            continue;
        }
        match act {
            PAct::Item(id) => state.selected = Some(id.clone()),
            PAct::Tab(b) => {
                state.bag = *b;
                state.selected = None;
            }
        }
    }
}

/// A refusal shows in HL's error banner.
fn error_banner(mut commands: Commands, mut state: ResMut<HlProjectUi>, view: Res<CraftsView>, mut players: Query<&mut HlAnimPlayer>) {
    let Some((holder, inst)) = state.inst.clone() else { return };
    let Some(s) = view.sync.as_ref() else { return };
    if s.ok || s.text.is_empty() || view.at <= state.error_shown_at {
        return;
    }
    state.error_shown_at = view.at;
    if let Some(e) = inst.get("ErrorMessageText") {
        set_text(&mut commands, e, s.text.clone());
    }
    if let Some(e) = inst.get("ErrorMessageOverlay") {
        set_shown(&mut commands, e, true);
    }
    if let Ok(mut p) = players.get_mut(holder) {
        p.play(&inst, "TriggerErrorMessage", false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shared::inventory::ItemStack;

    fn project() -> ProjectInfo {
        ProjectInfo { title: "Restore the Greenhouses".into(), needs: vec![("Dittany_Byproduct".into(), 400, 390), ("Mandrake_Byproduct".into(), 60, 0)], ..default() }
    }

    #[test]
    fn donations_give_what_you_carry_up_to_the_need() {
        let p = project();
        let inv = PlayerInventory { items: vec![ItemStack { id: "Dittany_Byproduct".into(), qty: 25 }, ItemStack { id: "Mandrake_Byproduct".into(), qty: 3 }], ..default() };
        assert_eq!(donation(&p, &inv, "Dittany_Byproduct"), 10, "only 10 more are needed");
        assert_eq!(donation(&p, &inv, "Mandrake_Byproduct"), 3);
        assert_eq!(donation(&p, &inv, "Moonstone"), 0);
        assert_eq!(donation(&ProjectInfo { done: true, ..p }, &inv, "Mandrake_Byproduct"), 0);
    }

    #[test]
    fn needs_and_bag_groups() {
        let p = project();
        let bag = vec![("Dittany_Byproduct".to_owned(), 25), ("Wiggenweld".to_owned(), 2)];
        let g = groups(Some(&p), &bag, false, |id| id.to_owned());
        assert_eq!(g[0], ("Dittany_Byproduct · 390 / 400".to_owned(), vec![("Dittany_Byproduct".to_owned(), 25)]));
        assert_eq!(g[1].1, vec![("Mandrake_Byproduct".to_owned(), 0)]);
        let b = groups(Some(&p), &bag, true, |id| id.to_owned());
        assert!(b.iter().all(|(_, t)| t.iter().all(|x| x.0 == "Dittany_Byproduct")), "the bag tab lists only what the project wants: {b:?}");
        assert!(groups(None, &bag, false, |id| id.to_owned()).is_empty());
    }

    #[test]
    fn systems_initialise() {
        let mut world = World::new();
        let mut s = Schedule::default();
        s.add_systems((keys, build, refresh, clicks, error_banner));
        s.initialize(&mut world).unwrap();
    }
}
