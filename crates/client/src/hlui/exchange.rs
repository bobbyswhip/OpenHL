//! Economy Stage E (docs/design/economy.md §6.3, §7.2): the **Gringotts Exchange** on HL's own shop
//! screen (`UI_BP_Vendor`; HL has no market screen), and the net side of the Exchange and of
//! commission deliveries, shared by windowed players and headless bots.
//!
//! - **Net** ([`ExchangeNetPlugin`], also headless): sends [`ExchangeRequest`]s and commission
//!   deliveries (`QuestAction::Deliver`) queued by chat lines and bot steps ([`command`]: `/ex ...`,
//!   `/deliver ...`, see `shared::exchange::parse_command`), keeps the server's last
//!   [`ExchangeSync`] ([`ExchangeView`]) and logs each one (the bot harness reads it).
//! - **Screen** (windowed, opened by `/ex` at the counter): HL's nav tabs *Market* (one
//!   `UI_BP_Vendor_ItemGroup` per listed item: best ask, best bid, last trade), *Sell* (your bag by
//!   HL's categories) and *Orders* (your open orders). Click an item to pick it; `[` / `]` change the
//!   price, `-` / `=` the quantity (hold Shift for ×10), `B` places a buy, `S` a sell, `C` cancels
//!   the picked order, `Tab` changes tab, `Esc` closes. Refusals show in HL's error banner.

use std::sync::Mutex;

use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use lightyear::prelude::*;
use shared::{
    exchange::{Command, ExchangeRequest, ExchangeSync, Side},
    net::ReliableChannel,
    quests::QuestAction,
};

use super::HlUi;
use super::anim::HlAnimPlayer;
use super::build::{HlInstance, desired_size, set_shown, set_text, spawn_widget};
use super::vendor::{CATEGORIES, ICON_BUTTON, ITEM_GROUP, LEGEND_ITEM, NAV_BUTTON, VENDOR, bind_icon, category_of};
use crate::camera::InputBlocked;
use crate::inventory::PlayerInventory;
use crate::net::NetClient;
use crate::ui_theme::UiTheme;

const STRIDE: usize = 4;
const WIDGETS: [&str; 5] = [VENDOR, ITEM_GROUP, ICON_BUTTON, NAV_BUTTON, LEGEND_ITEM];

static OUT: Mutex<Vec<Command>> = Mutex::new(Vec::new());

/// Queues a `/ex ...` or `/deliver ...` line; `false` if it is neither.
pub fn command(line: &str) -> bool {
    match shared::exchange::parse_command(line) {
        Some(c) => {
            OUT.lock().unwrap_or_else(|e| e.into_inner()).push(c);
            true
        }
        None => false,
    }
}

fn push(r: ExchangeRequest) {
    OUT.lock().unwrap_or_else(|e| e.into_inner()).push(Command::Exchange(r));
}

/// The Exchange as the server last described it.
#[derive(Resource, Default)]
pub struct ExchangeView {
    pub sync: Option<ExchangeSync>,
    /// Real seconds when `sync` arrived.
    pub at: f32,
    /// The screen is open.
    pub open: bool,
}

pub struct ExchangeNetPlugin;

impl Plugin for ExchangeNetPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<ExchangeView>().add_systems(Update, net_io.in_set(crate::net::NetSet));
    }
}

// RC58 econ-netfix (see `trade::net_io`): senders and the receiver are separate queries; the
// receiver only exists once the server's first `ExchangeSync` has arrived.
#[allow(clippy::type_complexity)]
pub(crate) fn net_io(
    time: Res<Time<Real>>,
    mut view: ResMut<ExchangeView>,
    mut client: Query<(&mut MessageSender<ExchangeRequest>, &mut MessageSender<QuestAction>), (With<NetClient>, With<Connected>)>,
    mut rx: Query<&mut MessageReceiver<ExchangeSync>, With<NetClient>>,
) {
    for s in rx.iter_mut().flat_map(|mut rx| rx.receive().collect::<Vec<_>>()) {
        info!(
            "exchange: {} quote(s), {} order(s) of mine, tax {}‰{}{}{}",
            s.quotes.len(),
            s.mine.len(),
            s.tax_permille,
            if s.market_day { ", Market Day" } else { "" },
            if s.event.is_empty() { String::new() } else { format!(", {}", s.event) },
            if s.reason.is_empty() { String::new() } else { format!(": {}", s.reason) }
        );
        for q in &s.quotes {
            info!("exchange:   {} ask {:?} bid {:?} last {:?} 24h {} band {:?}", q.item, q.ask, q.bid, q.last, q.volume_24h, q.band);
        }
        for o in &s.mine {
            info!("exchange:   mine #{} {:?} {} x {} at {} g ({} filled)", o.id, o.side, o.qty, o.item, o.price, o.filled);
        }
        view.sync = Some(s);
        view.at = time.elapsed_secs();
    }
    // Not connected yet: requests stay queued in `OUT` until the link is up.
    let Ok((mut tx, mut qtx)) = client.single_mut() else { return };
    for c in std::mem::take(&mut *OUT.lock().unwrap_or_else(|e| e.into_inner())) {
        match c {
            Command::Exchange(r) => {
                if r == ExchangeRequest::Open {
                    view.open = true;
                }
                info!("exchange: sending {r:?}");
                tx.send::<ReliableChannel>(r);
            }
            Command::Deliver(inst) => {
                info!("commission: delivering to {}", inst.as_deref().unwrap_or("this shop"));
                qtx.send::<ReliableChannel>(QuestAction::Deliver(inst.unwrap_or_default()));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// The screen (windowed)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Tab {
    #[default]
    Market,
    Sell,
    Orders,
}

#[derive(Resource, Default)]
pub struct HlExchangeUi {
    pub tab: Tab,
    /// The picked item (Market / Sell) or order id (Orders).
    pub selected: Option<String>,
    pub price: u32,
    pub qty: u32,
    root: Option<Entity>,
    inst: Option<(Entity, HlInstance)>,
    key: u64,
    built_scale: f32,
    error_shown_at: f32,
}

#[derive(Component)]
struct ExRoot;

#[derive(Component, Clone, Debug)]
enum XAct {
    Item(String),
    Order(i64),
    Tab(Tab),
}

#[derive(Component)]
struct NavEntry(XAct, HlInstance);

pub fn register(app: &mut App) {
    app.init_resource::<HlExchangeUi>().init_resource::<ExchangeView>().add_systems(Update, (keys, build, refresh, clicks, error_banner).chain().in_set(crate::net::NetSet));
}

/// A starting price for a picked item: its best ask (to buy) or the middle of its band.
fn default_price(view: &ExchangeView, item: &str) -> u32 {
    let q = view.sync.as_ref().and_then(|s| s.quotes.iter().find(|q| q.item == item));
    q.and_then(|q| q.ask.map(|a| a.0).or(q.last)).unwrap_or_else(|| q.map_or(10, |q| (q.band.0 + q.band.1) / 8).max(1))
}

fn keys(keys: Res<ButtonInput<KeyCode>>, mut view: ResMut<ExchangeView>, mut ui: ResMut<HlExchangeUi>, mut blocked: ResMut<InputBlocked>, mut was_open: Local<bool>, mut hl: ResMut<HlUi>) {
    if view.open != *was_open {
        blocked.0 = view.open;
        *was_open = view.open;
    }
    if !view.open {
        return;
    }
    for n in WIDGETS {
        hl.request(n);
    }
    if keys.just_pressed(KeyCode::Escape) {
        view.open = false;
        return;
    }
    if keys.just_pressed(KeyCode::Tab) {
        ui.tab = match ui.tab {
            Tab::Market => Tab::Sell,
            Tab::Sell => Tab::Orders,
            Tab::Orders => Tab::Market,
        };
        ui.selected = None;
    }
    let step = if keys.pressed(KeyCode::ShiftLeft) || keys.pressed(KeyCode::ShiftRight) { 10 } else { 1 };
    if keys.just_pressed(KeyCode::BracketRight) {
        ui.price = ui.price.saturating_add(step);
    }
    if keys.just_pressed(KeyCode::BracketLeft) {
        ui.price = ui.price.saturating_sub(step).max(1);
    }
    if keys.just_pressed(KeyCode::Equal) {
        ui.qty = ui.qty.saturating_add(step);
    }
    if keys.just_pressed(KeyCode::Minus) {
        ui.qty = ui.qty.saturating_sub(step).max(1);
    }
    let item = ui.selected.clone().filter(|_| ui.tab != Tab::Orders);
    if let Some(item) = item {
        for (key, side) in [(KeyCode::KeyB, Side::Buy), (KeyCode::KeyS, Side::Sell)] {
            if keys.just_pressed(key) {
                push(ExchangeRequest::Place { side, item: item.clone(), qty: ui.qty.max(1), price: ui.price.max(1) });
            }
        }
    }
    if keys.just_pressed(KeyCode::KeyC)
        && ui.tab == Tab::Orders
        && let Some(id) = ui.selected.as_ref().and_then(|s| s.parse().ok())
    {
        push(ExchangeRequest::Cancel(id));
    }
}

fn window_scale(ui: &HlUi, win: &Query<&Window, With<PrimaryWindow>>) -> (f32, f32) {
    match win.single() {
        Ok(w) => (ui.dpi_scale(crate::shot::view_size(w), w.scale_factor()), w.scale_factor()),
        Err(_) => (1.0, 1.0),
    }
}

fn build(mut commands: Commands, view: Res<ExchangeView>, mut state: ResMut<HlExchangeUi>, mut ui: ResMut<HlUi>, theme: Res<UiTheme>, win: Query<&Window, With<PrimaryWindow>>) {
    let (scale, phys) = window_scale(&ui, &win);
    if !view.open || (state.inst.is_some() && (scale - state.built_scale).abs() > 0.01) {
        if let Some(r) = state.root.take() {
            commands.entity(r).despawn();
        }
        state.inst = None;
        if !view.open {
            return;
        }
    }
    if state.inst.is_some() || !theme.settled() || WIDGETS.iter().any(|n| ui.ready(n).is_none()) || !super::build::keys_ready(&mut ui, &["B", "S", "C", "Tab", "Esc"]) {
        return;
    }
    let root = commands
        .spawn((ExRoot, Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), ..default() }, GlobalZIndex(500), Name::new("HL exchange screen")))
        .id();
    let Some((holder, inst)) = spawn_widget(&mut commands, &ui, &theme, VENDOR, Some(root), None, scale, phys) else { return };
    let mut player = HlAnimPlayer::default();
    for a in ["FadeIn_Shop", "FadeIn_ShopRB", "UI_BP_BackgroundSmoke_Vendor/FadeIn_SmokeFluid_RB", "UI_BP_BackgroundSmoke_Vendor/FadeIn_SmokeFluid_Vortex"] {
        player.play(&inst, a, false);
    }
    commands.entity(holder).insert(player);
    if let Some(list) = inst.get("NavBarHorizontal/CategoryListH") {
        let size = desired_size(&ui, NAV_BUTTON).max(Vec2::new(120.0, 50.0));
        for (tab, key, fallback) in [(Tab::Market, "", "Market"), (Tab::Sell, "Menu_Inventory", "Sell"), (Tab::Orders, "", "Orders")] {
            let node = Node { width: px(size.x * scale), height: px(size.y * scale), margin: UiRect::horizontal(px(6.0 * scale)), ..default() };
            if let Some((_, b)) = spawn_widget(&mut commands, &ui, &theme, NAV_BUTTON, Some(list), Some(node), scale, phys) {
                if let Some(t) = b.get("TheText") {
                    let label = if key.is_empty() { fallback } else { ui.loc(key).unwrap_or(fallback) };
                    set_text(&mut commands, t, label.to_uppercase());
                }
                if let Some(btn) = b.get("TheButton") {
                    commands.entity(btn).insert(XAct::Tab(tab));
                }
                commands.spawn((NavEntry(XAct::Tab(tab), b), Node { display: Display::None, ..default() }, ChildOf(root)));
            }
        }
    }
    if let Some(panel) = inst.get("Legend/ParentLegendPanel") {
        let entries: [(&[&str], &str); 5] = [(&["B"], "Buy"), (&["S"], "Sell"), (&["[", "]"], "Price"), (&["C"], "Cancel"), (&["Esc"], ui.loc("Menu_Back").unwrap_or("Back"))];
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

fn money(g: Option<u32>) -> String {
    g.map_or("-".into(), |g| format!("{g} g"))
}

/// The groups a tab lists: (label, [(tile id, qty, click)]).
fn groups(view: &ExchangeView, ui: &HlUi, tab: Tab, bag: &[(String, u32)]) -> Vec<(String, Vec<(String, u32, XAct)>)> {
    let Some(s) = view.sync.as_ref() else { return vec![] };
    let name = |id: &str| ui.item_name(id).map(str::to_owned).unwrap_or_else(|| crate::inventory::display_label(id));
    match tab {
        Tab::Market => s
            .quotes
            .iter()
            .map(|q| {
                let label = format!("{} · {} / {} · {}", name(&q.item), money(q.ask.map(|a| a.0)), money(q.bid.map(|b| b.0)), money(q.last));
                (label, vec![(q.item.clone(), q.ask.map_or(0, |a| a.1), XAct::Item(q.item.clone()))])
            })
            .collect(),
        Tab::Sell => {
            let mut g = vec![];
            for cat in CATEGORIES {
                let items: Vec<(String, u32, XAct)> = bag.iter().filter(|r| category_of(&r.0) == *cat).map(|(id, q)| (id.clone(), *q, XAct::Item(id.clone()))).collect();
                if !items.is_empty() {
                    g.push((ui.loc(cat).unwrap_or(cat).to_owned(), items));
                }
            }
            g
        }
        Tab::Orders => s
            .mine
            .iter()
            .map(|o| {
                let side = if o.side == Side::Buy { "Buy" } else { "Sell" };
                (format!("{side} {} · {} g", name(&o.item), o.price), vec![(o.item.clone(), o.qty, XAct::Order(o.id))])
            })
            .collect(),
    }
}

#[allow(clippy::too_many_arguments)]
fn refresh(
    mut commands: Commands,
    view: Res<ExchangeView>,
    mut state: ResMut<HlExchangeUi>,
    mut ui: ResMut<HlUi>,
    theme: Res<UiTheme>,
    inv: Res<PlayerInventory>,
    win: Query<&Window, With<PrimaryWindow>>,
    navs: Query<&NavEntry>,
    children: Query<&Children>,
) {
    let Some((_, inst)) = state.inst.clone() else { return };
    let (scale, phys) = window_scale(&ui, &win);
    let bag: Vec<(String, u32)> = inv.items.iter().filter(|i| i.id != shared::inventory::FLOO_POWDER_ID).map(|i| (i.id.clone(), i.qty)).collect();
    let gs = groups(&view, &ui, state.tab, &bag);
    ui.request_icons(gs.iter().flat_map(|g| g.1.iter().map(|t| t.0.as_str())));
    let icons = gs.iter().flat_map(|g| g.1.iter()).filter(|t| ui.item_icon(&t.0).is_some()).count();
    let key = hash_of((state.tab, &state.selected, state.price, state.qty, &view.sync, &bag, inv.money, icons, (scale * 100.0) as i32));
    if key == state.key {
        return;
    }
    state.key = key;
    let s = view.sync.clone().unwrap_or_default();
    if let Some(e) = inst.get("VendorShopName") {
        let mut title = "Gringotts".to_owned();
        if !s.event.is_empty() {
            title = format!("{title} · {}", s.event);
        }
        set_text(&mut commands, e, title);
    }
    if let Some(e) = inst.get("categoryText") {
        let pick = match (&state.selected, state.tab) {
            (Some(id), Tab::Orders) => s.mine.iter().find(|o| o.id.to_string() == *id).map(|o| format!("#{} {} x {} at {} g", o.id, o.qty, crate::inventory::display_label(&o.item), o.price)).unwrap_or_default(),
            (Some(id), _) => format!("{} x {} at {} g", state.qty.max(1), crate::inventory::display_label(id), state.price.max(1)),
            (None, _) => String::new(),
        };
        let tax = format!("{:.1} %", s.tax_permille as f32 / 10.0);
        set_text(&mut commands, e, if pick.is_empty() { tax } else { format!("{pick} · {tax}") });
    }
    if let Some(e) = inst.get("MoneyBar/GalleonsText") {
        set_text(&mut commands, e, inv.money.to_string());
    }
    if let Some(sw) = inst.get("ContentSwitcher") {
        super::anim::set_switcher(&mut commands, &children, sw, if state.tab == Tab::Sell { 1 } else { 0 });
    }
    for n in &navs {
        let on = matches!(n.0, XAct::Tab(t) if t == state.tab);
        for h in ["highlight", "highlightBack"] {
            if let Some(e) = n.1.get(h) {
                set_shown(&mut commands, e, on);
            }
        }
    }
    let list_name = if state.tab == Tab::Sell { "PlayerVerticalBox" } else { "VendorVerticalBox" };
    let Some(list) = inst.get(list_name) else { return };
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
        for (k, (id, qty, act)) in tiles.into_iter().enumerate() {
            let node = Node { grid_row: GridPlacement::start((k / STRIDE + 1) as i16), grid_column: GridPlacement::start((k % STRIDE + 1) as i16), width: px(cell.x * scale), height: px(cell.y * scale), ..default() };
            let Some((_, b)) = spawn_widget(&mut commands, &ui, &theme, ICON_BUTTON, Some(grid), Some(node), scale, phys) else { continue };
            let picked = match &act {
                XAct::Order(o) => state.selected.as_deref() == Some(o.to_string().as_str()),
                _ => state.selected.as_deref() == Some(id.as_str()),
            };
            bind_icon(&mut commands, &ui, &theme, &b, &id, qty, picked);
            if let Some(btn) = b.get("TheButton") {
                commands.entity(btn).insert(act);
            }
        }
    }
}

fn clicks(q: Query<(&Interaction, &XAct), Changed<Interaction>>, mut state: ResMut<HlExchangeUi>, view: Res<ExchangeView>) {
    for (i, act) in &q {
        if *i != Interaction::Pressed {
            continue;
        }
        match act {
            XAct::Item(id) => {
                if state.selected.as_deref() != Some(id.as_str()) {
                    state.selected = Some(id.clone());
                    state.price = default_price(&view, id);
                    state.qty = 1;
                    push(ExchangeRequest::Book(id.clone()));
                }
            }
            XAct::Order(id) => state.selected = Some(id.to_string()),
            XAct::Tab(t) => {
                state.tab = *t;
                state.selected = None;
            }
        }
    }
}

/// A refusal shows in HL's error banner (`ErrorMessageOverlay` + `TriggerErrorMessage`).
fn error_banner(mut commands: Commands, mut state: ResMut<HlExchangeUi>, view: Res<ExchangeView>, mut players: Query<&mut HlAnimPlayer>) {
    let Some((holder, inst)) = state.inst.clone() else { return };
    let Some(s) = view.sync.as_ref() else { return };
    if s.reason.is_empty() || view.at <= state.error_shown_at {
        return;
    }
    state.error_shown_at = view.at;
    if let Some(e) = inst.get("ErrorMessageText") {
        set_text(&mut commands, e, s.reason.clone());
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
    use shared::exchange::{OrderEntry, Quote};

    #[test]
    fn picks_a_sensible_price() {
        let mut v = ExchangeView::default();
        assert_eq!(default_price(&v, "Maxima"), 10, "nothing known");
        v.sync = Some(ExchangeSync { quotes: vec![Quote { item: "Maxima".into(), ask: Some((55, 2)), band: (15, 240), ..default() }, Quote { item: "LeechJuice".into(), band: (5, 80), ..default() }], ..default() });
        assert_eq!(default_price(&v, "Maxima"), 55, "the best ask");
        assert_eq!(default_price(&v, "LeechJuice"), 10, "the band's middle, low");
        let _ = OrderEntry::default();
    }

    #[test]
    fn systems_initialise() {
        let mut world = World::new();
        let mut s = Schedule::default();
        s.add_systems((net_io, keys, build, refresh, clicks, error_banner));
        s.initialize(&mut world).unwrap();
    }
}
