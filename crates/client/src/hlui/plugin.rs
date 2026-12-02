//! Server-plugin UI (docs/design/plugins.md §13, wire types `shared::plugin_ui`), rendered with
//! the HL widgets `hlui` already binds. Plugins send data, never code:
//!
//! | `PluginUi` | Drawn with |
//! |---|---|
//! | `Toast` | HL's text toast ([`HlTextToast`]) |
//! | `Notify` | HL's item notification ([`HlNotify`]) |
//! | `Hint` | HL's HUD hint plate ([`HlHints::plugin_hint`]) |
//! | `ZoneBanner` | HL's zone banner (`HudRequests::banner`) |
//! | `BeaconSet` / `BeaconClear` | HL's compass icons (`HudRequests::beacons`) |
//! | `Confirm`, `Open` | `UI_BP_GenericPopupScreen`: `UI_BP_InventoryIconButton` grid, `UI_BP_InputButton` field, `UI_BP_MenuTextButton` buttons |
//!
//! Rules (owner-approved v1):
//! - **Server content mark:** everything a plugin shows names its plugin (toasts and hints are
//!   prefixed `[plugin]`, the banner's sub-line and every window carry it), so it can't pass as
//!   system UI.
//! - **Esc always closes** the top plugin window (consumed before the Field Guide sees it), and
//!   the server is told (`UiAction::Close`).
//! - **Never over the core menu:** windows sit under every core screen (z 300 < 500) and are
//!   hidden while the Field Guide, map, gear, shop or spell editor is up.
//! - **Despawn-safe patches:** a window is state; its widgets are rebuilt from it, and a patch
//!   whose target is gone is ignored.
//! - Every field is clamped to `shared::plugin_ui::limits` on receipt.

use std::collections::{HashMap, HashSet};

use bevy::input::keyboard::{Key, KeyboardInput};
use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use lightyear::prelude::*;
use shared::combat::PlayerId;
use shared::net::ReliableChannel;
use shared::plugin_ui::{BeaconIcon, Frame, ItemCell, PatchOp, PluginUi, Text, UiAction, UiEvent, limits};

use super::HlUi;
use super::build::{desired_size, set_opacity, set_shown, set_text, set_tint, spawn_widget};
use super::hudextra::{HlTextToast, HudRequests};
use super::notify::HlNotify;
use super::vendor::{ICON_BUTTON, bind_icon, rarity_color};
use crate::camera::{InputBlocked, LocalPlayer};
use crate::net::NetClient;
use crate::ui_theme::{FontRole, UiTheme};

const POPUP: &str = "UI_BP_GenericPopupScreen";
const BUTTON: &str = "UI_BP_MenuTextButton";
const INPUT: &str = "UI_BP_InputButton";

/// A plugin window's state (the widgets are rebuilt from it).
#[derive(Clone, Debug)]
struct Win {
    id: String,
    plugin: String,
    title: Text,
    body: Option<Text>,
    /// `Open` windows: the item grid.
    cells: Vec<ItemCell>,
    columns: u8,
    /// (widget id, placeholder, max chars, typed text).
    input: Option<(String, Text, u16, String)>,
    /// `Confirm` windows: (button id, label). `Open` windows get a Close button.
    buttons: Vec<(String, Text)>,
    disabled: HashSet<String>,
    /// Cell id → replacement text (`SetText` on a cell).
    labels: HashMap<String, Text>,
    /// Cell id → content-pack image (pack index) shown in place of the item's icon (`SetIcon`).
    icons: HashMap<String, u16>,
    selected: Option<String>,
    focused: bool,
    #[allow(dead_code)]
    frame: Frame,
}

struct Beacon {
    plugin: String,
    pos: Vec3,
    follow: Option<u64>,
    icon: BeaconIcon,
    max_distance: Option<f32>,
    expires: Option<f32>,
}

#[derive(Resource, Default)]
pub struct PluginUiState {
    /// Open windows, oldest first; only the last one is shown.
    wins: Vec<Win>,
    beacons: HashMap<String, Beacon>,
    dirty: bool,
    /// Cell icons drawn at the last build (an icon arriving later rebuilds the window).
    icons: usize,
    root: Option<Entity>,
    /// We set `InputBlocked` (and must clear it when the last window closes).
    blocking: bool,
    /// Bot presses (`uipress <button id>` / `uipress cell:<id>`), applied as clicks on the top
    /// window: the tester can't click.
    bot: Vec<PAct>,
}

impl PluginUiState {
    /// A plugin window is up (and holds input).
    pub fn open(&self) -> bool {
        !self.wins.is_empty()
    }

    /// A bot's press on the top window: `cell:<id>` selects a cell, anything else is a button
    /// id (`close` closes an `Open` window).
    pub fn bot_press(&mut self, what: &str) {
        self.bot.push(match what.strip_prefix("cell:") {
            Some(c) => PAct::Cell(c.to_owned()),
            None => PAct::Button(what.to_owned()),
        });
    }
}

#[derive(Component, Clone, Debug)]
enum PAct {
    Button(String),
    Cell(String),
    Focus,
}

pub fn register(app: &mut App) {
    app.init_resource::<PluginUiState>()
        .add_systems(PreUpdate, esc_closes.after(bevy::input::InputSystems))
        .add_systems(Update, (receive, beacons, typing, clicks, render).chain().in_set(crate::net::NetSet));
}

fn text(ui: &HlUi, t: &Text) -> String {
    match t {
        Text::Lit(s) => s.clone(),
        Text::Loc(k) => ui.loc(k).map(str::to_owned).unwrap_or_else(|| k.clone()),
    }
}

fn clamp_cell(mut c: ItemCell) -> ItemCell {
    c.id = c.id.chars().take(limits::LABEL_CHARS * 2).collect();
    c.item = c.item.chars().take(128).collect();
    c
}

fn send(tx: &mut Query<&mut MessageSender<UiEvent>, With<NetClient>>, window: &str, widget: &str, action: UiAction) {
    for mut s in tx.iter_mut() {
        s.send::<ReliableChannel>(UiEvent { window: window.to_owned(), widget: widget.to_owned(), action: action.clone() });
    }
}

/// `PluginUi` messages → HUD parts and window state.
#[allow(clippy::too_many_arguments)]
fn receive(
    mut rx: Query<&mut MessageReceiver<PluginUi>, With<NetClient>>,
    mut st: ResMut<PluginUiState>,
    ui: Res<HlUi>,
    time: Res<Time<Real>>,
    mut toasts: MessageWriter<HlTextToast>,
    mut notes: MessageWriter<HlNotify>,
    mut hints: Option<ResMut<super::hints::HlHints>>,
    mut req: ResMut<HudRequests>,
) {
    let msgs: Vec<PluginUi> = rx.iter_mut().flat_map(|mut r| r.receive().collect::<Vec<_>>()).collect();
    for m in msgs {
        apply(m, &mut st, &ui, time.elapsed_secs(), &mut toasts, &mut notes, hints.as_deref_mut(), &mut req);
    }
}

/// Every plugin beacon at once (all plugins together; different `plugin` strings can't escape it).
const BEACONS_TOTAL: usize = 64;

/// The message's plugin name cleaned and capped on arrival (it is printed into toasts, banners
/// and window footers), its ids capped, and a beacon's floats checked.
fn clean(m: &mut PluginUi) {
    use shared::untrusted::{display_text, finite_in};
    let label = |p: &mut String| *p = display_text(p, limits::LABEL_CHARS);
    let id = |p: &mut String| *p = p.chars().take(limits::LABEL_CHARS * 2).collect();
    match m {
        PluginUi::Toast { plugin, .. } | PluginUi::Notify { plugin, .. } | PluginUi::Hint { plugin, .. } | PluginUi::ZoneBanner { plugin, .. } => label(plugin),
        PluginUi::BeaconSet { id: i, pos, max_distance, ttl_secs, plugin, .. } => {
            label(plugin);
            id(i);
            if !shared::untrusted::all_finite(&pos.to_array(), shared::untrusted::MAX_COORD) {
                *pos = Vec3::ZERO;
            }
            *max_distance = max_distance.and_then(|d| finite_in(d, 0.0, 1.0e5));
            *ttl_secs = ttl_secs.and_then(|t| finite_in(t, 0.0, 86_400.0));
        }
        PluginUi::BeaconClear { id: i, plugin } => {
            label(plugin);
            id(i);
        }
        PluginUi::Confirm { window, plugin, .. } | PluginUi::Open { window, plugin, .. } => {
            label(plugin);
            id(window);
        }
        PluginUi::Patch { window, .. } | PluginUi::Close { window } => id(window),
    }
}

#[allow(clippy::too_many_arguments)]
fn apply(mut m: PluginUi, st: &mut PluginUiState, ui: &HlUi, now: f32, toasts: &mut MessageWriter<HlTextToast>, notes: &mut MessageWriter<HlNotify>, hints: Option<&mut super::hints::HlHints>, req: &mut HudRequests) {
    clean(&mut m);
    match m {
        PluginUi::Toast { text: t, plugin } => {
            toasts.write(HlTextToast(format!("[{plugin}] {}", text(ui, &t.clamped(limits::TOAST_CHARS)))));
        }
        PluginUi::Notify { header, item, count, plugin } => {
            notes.write(HlNotify { item, header: format!("[{plugin}] {}", text(ui, &header.clamped(limits::TITLE_CHARS))), count });
        }
        PluginUi::Hint { title, body, plugin, .. } => {
            if let Some(h) = hints {
                h.plugin_hint(format!("[{plugin}] {}: {}", text(ui, &title.clamped(limits::TITLE_CHARS)), text(ui, &body.clamped(limits::BODY_CHARS))));
            }
        }
        PluginUi::ZoneBanner { title, subtitle, plugin } => {
            req.banner = Some((text(ui, &title.clamped(limits::TITLE_CHARS)).to_uppercase(), format!("{}  ·  {plugin}", text(ui, &subtitle.clamped(limits::TITLE_CHARS)))));
        }
        PluginUi::BeaconSet { id, pos, follow, icon, max_distance, ttl_secs, plugin, .. } => {
            let mine = st.beacons.values().filter(|b| b.plugin == plugin).count();
            if !st.beacons.contains_key(&id) && (mine >= limits::BEACONS_PER_PLUGIN || st.beacons.len() >= BEACONS_TOTAL) {
                return;
            }
            st.beacons.insert(id, Beacon { plugin, pos, follow, icon, max_distance, expires: ttl_secs.map(|t| now + t) });
        }
        PluginUi::BeaconClear { id, plugin } => {
            if st.beacons.get(&id).is_some_and(|b| b.plugin == plugin) {
                st.beacons.remove(&id);
            }
        }
        PluginUi::Confirm { window, title, body, buttons, plugin } => {
            let buttons = buttons.into_iter().take(limits::CONFIRM_BUTTONS).map(|(id, t)| (id, t.clamped(limits::LABEL_CHARS))).collect();
            open_win(st, Win { id: window, plugin, title: title.clamped(limits::TITLE_CHARS), body: Some(body.clamped(limits::BODY_CHARS)), cells: vec![], columns: 0, input: None, buttons, disabled: HashSet::new(), labels: HashMap::new(), icons: HashMap::new(), selected: None, focused: false, frame: Frame::Popup });
        }
        PluginUi::Open { window, title, frame, body, cells, columns, text_input, plugin } => {
            let cells = cells.into_iter().take(limits::WINDOW_CELLS).map(clamp_cell).collect();
            let input = text_input.map(|(id, ph, max)| (id, ph.clamped(limits::LABEL_CHARS), max.min(limits::INPUT_MAX_CHARS), String::new()));
            open_win(
                st,
                Win {
                    id: window,
                    plugin,
                    title: title.clamped(limits::TITLE_CHARS),
                    body: body.map(|b| b.clamped(limits::BODY_CHARS)),
                    cells,
                    columns: columns.clamp(1, 10),
                    input,
                    buttons: vec![],
                    disabled: HashSet::new(),
                    labels: HashMap::new(),
                    icons: HashMap::new(),
                    selected: None,
                    focused: false,
                    frame,
                },
            );
        }
        PluginUi::Patch { window, ops } => {
            let Some(w) = st.wins.iter_mut().find(|w| w.id == window) else { return };
            for op in ops {
                match op {
                    PatchOp::SetTitle(t) => w.title = t.clamped(limits::TITLE_CHARS),
                    PatchOp::SetText { widget, text: t } if widget == "body" => w.body = Some(t.clamped(limits::BODY_CHARS)),
                    PatchOp::SetText { widget, text: t } => {
                        if w.cells.iter().any(|c| c.id == widget) {
                            w.labels.insert(widget, t.clamped(limits::LABEL_CHARS));
                        }
                    }
                    PatchOp::SetCell(c) => {
                        let c = clamp_cell(c);
                        match w.cells.iter().position(|x| x.id == c.id) {
                            Some(i) => w.cells[i] = c,
                            None if w.cells.len() < limits::WINDOW_CELLS => w.cells.push(c),
                            None => {}
                        }
                    }
                    // A pack image for an existing cell (at most one per cell, so at most
                    // WINDOW_CELLS per window); shown only if this client has it.
                    PatchOp::SetIcon { cell, image } => {
                        if w.cells.iter().any(|c| c.id == cell) {
                            w.icons.insert(cell, image);
                        }
                    }
                    PatchOp::RemoveCell(id) => {
                        w.icons.remove(&id);
                        w.cells.retain(|c| c.id != id);
                        if w.selected.as_ref() == Some(&id) {
                            w.selected = None;
                        }
                    }
                    PatchOp::SetEnabled { widget, enabled } => {
                        if enabled {
                            w.disabled.remove(&widget);
                        } else {
                            w.disabled.insert(widget);
                        }
                    }
                    PatchOp::SetInput(t) => {
                        if let Some(i) = w.input.as_mut() {
                            i.3 = text(ui, &t.clamped(i.2 as usize)).chars().take(i.2 as usize).collect();
                        }
                    }
                }
            }
            st.dirty = true;
        }
        PluginUi::Close { window } => {
            st.wins.retain(|w| w.id != window);
            st.dirty = true;
        }
    }
}

fn open_win(st: &mut PluginUiState, w: Win) {
    st.wins.retain(|x| x.id != w.id);
    while st.wins.len() >= limits::OPEN_WINDOWS {
        st.wins.remove(0);
    }
    st.wins.push(w);
    st.dirty = true;
}

/// Esc closes the top plugin window before the Field Guide (or anything else) sees it.
fn esc_closes(mut keys: ResMut<ButtonInput<KeyCode>>, mut st: ResMut<PluginUiState>, mut tx: Query<&mut MessageSender<UiEvent>, With<NetClient>>) {
    if st.wins.is_empty() || !keys.just_pressed(KeyCode::Escape) {
        return;
    }
    keys.clear_just_pressed(KeyCode::Escape);
    if let Some(w) = st.wins.pop() {
        send(&mut tx, &w.id, "", UiAction::Close);
    }
    st.dirty = true;
}

/// Plugin beacons → `HudRequests::beacons` (followed players, range, expiry).
fn beacons(mut st: ResMut<PluginUiState>, mut req: ResMut<HudRequests>, mut ui: ResMut<HlUi>, time: Res<Time<Real>>, players: Query<(&PlayerId, &GlobalTransform)>, me: Query<&GlobalTransform, With<LocalPlayer>>) {
    let now = time.elapsed_secs();
    st.beacons.retain(|_, b| b.expires.is_none_or(|t| t > now));
    let here = me.single().ok().map(|g| g.translation());
    let mut out: Vec<(Vec3, &'static str)> = vec![];
    let mut ids: Vec<&String> = st.beacons.keys().collect();
    ids.sort();
    for id in ids {
        let b = &st.beacons[id];
        let pos = match b.follow {
            Some(p) => match players.iter().find(|(pid, _)| pid.0 == p) {
                Some((_, g)) => g.translation() + Vec3::Y * 2.0,
                None => continue,
            },
            None => b.pos,
        };
        if let (Some(max), Some(h)) = (b.max_distance, here)
            && h.distance(pos) > max
        {
            continue;
        }
        out.push((pos, icon_path(b.icon)));
    }
    ui.request_images(out.iter().map(|o| o.1));
    if req.beacons != out {
        req.beacons = out;
    }
}

fn icon_path(i: BeaconIcon) -> &'static str {
    match i {
        BeaconIcon::Quest => super::map::ICON_ACTIVE,
        BeaconIcon::Objective => super::map::ICON_ASSIGNMENT,
        BeaconIcon::Player => super::map::ICON_OTHER,
        BeaconIcon::Danger => "/Game/UI/Icons/Map/UI_T_Map_EnemyLocation",
        BeaconIcon::Generic => "/Game/UI/Icons/Map/UI_T_Waypoint",
    }
}

/// Typing into the focused window's field; Enter submits.
fn typing(mut keys: MessageReader<KeyboardInput>, mut st: ResMut<PluginUiState>, mut tx: Query<&mut MessageSender<UiEvent>, With<NetClient>>) {
    let Some(w) = st.wins.last_mut().filter(|w| w.focused && w.input.is_some()) else {
        keys.clear();
        return;
    };
    let mut changed = false;
    for k in keys.read() {
        if !k.state.is_pressed() {
            continue;
        }
        let Some((id, _, max, value)) = w.input.as_mut() else { break };
        match &k.logical_key {
            Key::Enter => {
                send(&mut tx, &w.id, id, UiAction::Submit(value.clone()));
            }
            Key::Backspace => {
                value.pop();
                changed = true;
            }
            Key::Character(c) => {
                for ch in c.chars().filter(|c| !c.is_control()) {
                    if value.chars().count() < *max as usize {
                        value.push(ch);
                        changed = true;
                    }
                }
            }
            Key::Space if value.chars().count() < *max as usize => {
                value.push(' ');
                changed = true;
            }
            _ => {}
        }
    }
    if changed {
        st.dirty = true;
    }
}

fn clicks(q: Query<(&Interaction, &PAct), Changed<Interaction>>, mut st: ResMut<PluginUiState>, mut tx: Query<&mut MessageSender<UiEvent>, With<NetClient>>) {
    for act in std::mem::take(&mut st.bot) {
        info!("hlui: plugin window (bot) press {act:?}");
        press(&act, &mut st, &mut tx);
    }
    for (i, act) in &q {
        if *i != Interaction::Pressed {
            continue;
        }
        press(act, &mut st, &mut tx);
        return;
    }
}

fn press(act: &PAct, st: &mut PluginUiState, tx: &mut Query<&mut MessageSender<UiEvent>, With<NetClient>>) {
    let Some(w) = st.wins.last_mut() else { return };
    match act {
        PAct::Button(b) if b == "close" && w.buttons.is_empty() => {
            send(tx, &w.id, "", UiAction::Close);
            st.wins.pop();
        }
        PAct::Button(b) => {
            send(tx, &w.id, b, UiAction::Click);
            // A confirm dialog is answered by any of its buttons.
            if !w.buttons.is_empty() {
                st.wins.pop();
            }
        }
        PAct::Cell(c) => {
            w.selected = Some(c.clone());
            send(tx, &w.id, c, UiAction::Select(c.clone()));
        }
        PAct::Focus => w.focused = true,
    }
    st.dirty = true;
}

/// Rebuilds the top window when its state changed; hides it under the core screens.
#[allow(clippy::too_many_arguments)]
fn render(
    mut commands: Commands,
    mut st: ResMut<PluginUiState>,
    mut ui: ResMut<HlUi>,
    theme: Res<UiTheme>,
    win: Query<&Window, With<PrimaryWindow>>,
    mut blocked: ResMut<InputBlocked>,
    core: (Option<Res<super::fieldguide::HlFieldGuide>>, Option<Res<super::map::HlMapUi>>, Option<Res<super::inventory::HlInventoryUi>>, Option<Res<super::vendor::HlVendorUi>>, Option<Res<super::spellsel::HlSpellSel>>),
    mut vis: Query<&mut Visibility>,
    (pack_images, mut pack_rev): (Option<Res<crate::packs::world::PackImages>>, Local<u64>),
) {
    // A pack icon that finished loading redraws the window.
    if let Some(p) = pack_images.as_deref()
        && p.rev != *pack_rev
    {
        *pack_rev = p.rev;
        st.dirty = true;
    }
    // Input: held while a window is up; released (once) when the last one closes.
    if st.open() && !blocked.0 {
        blocked.0 = true;
        st.blocking = true;
    } else if !st.open() && st.blocking {
        st.blocking = false;
        blocked.0 = false;
    }
    let covered = core.0.is_some_and(|f| f.open) || core.1.is_some_and(|m| m.is_open()) || core.2.is_some_and(|i| i.open) || core.3.is_some_and(|v| v.open) || core.4.is_some_and(|s| s.open);
    if let Some(r) = st.root
        && let Ok(mut v) = vis.get_mut(r)
    {
        let want = if covered { Visibility::Hidden } else { Visibility::Inherited };
        if *v != want {
            *v = want;
        }
    }
    // Preloaded (cheap once requested): a window loading on demand took ~1 s to appear.
    for n in [POPUP, BUTTON, INPUT, ICON_BUTTON] {
        ui.request(n);
    }
    let Some(w) = st.wins.last().cloned() else {
        if let Some(r) = st.root.take() {
            commands.entity(r).try_despawn();
        }
        st.dirty = false;
        return;
    };
    ui.request_icons(w.cells.iter().map(|c| c.item.as_str()));
    let icons = w.cells.iter().filter(|c| ui.item_icon(&c.item).is_some()).count();
    if !st.dirty && st.root.is_some() && icons == st.icons {
        return;
    }
    if !theme.settled() || [POPUP, BUTTON, INPUT, ICON_BUTTON].iter().any(|n| ui.ready(n).is_none()) {
        return;
    }
    st.dirty = false;
    st.icons = icons;
    if let Some(r) = st.root.take() {
        commands.entity(r).try_despawn();
    }
    let (dpi, sf) = win.single().map(|w| (ui.dpi_scale(crate::shot::view_size(w), w.scale_factor()), w.scale_factor())).unwrap_or((1.0, 1.0));
    let root = commands
        .spawn((
            Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), ..default() },
            GlobalZIndex(300),
            if covered { Visibility::Hidden } else { Visibility::Inherited },
            Name::new(format!("Plugin window {} ({})", w.id, w.plugin)),
        ))
        .id();
    st.root = Some(root);
    let Some((_, b)) = spawn_widget(&mut commands, &ui, &theme, POPUP, Some(root), None, dpi, sf) else { return };
    if let Some(e) = b.get("popupTitle") {
        set_text(&mut commands, e, text(&ui, &w.title).to_uppercase());
    }
    if let Some(e) = b.get("popupBody") {
        set_text(&mut commands, e, w.body.as_ref().map(|t| text(&ui, t)).unwrap_or_default());
    }
    for n in ["PleaseWaitSection", "popupLegend"] {
        if let Some(e) = b.get(n) {
            set_shown(&mut commands, e, false);
        }
    }
    let parent = b.get("TooltipContentContainer").unwrap_or(root);
    set_shown(&mut commands, parent, true);
    let col = commands.spawn((Node { flex_direction: FlexDirection::Column, align_items: AlignItems::Center, row_gap: px(6.0 * dpi), ..default() }, ChildOf(parent))).id();
    // Server content mark.
    commands.spawn((theme.text(format!("Server content · {}", w.plugin), 13.0 * dpi, theme.dim, FontRole::BodyItalic), ChildOf(col)));
    // Item grid.
    if !w.cells.is_empty() {
        let cell = desired_size(&ui, ICON_BUTTON).max(Vec2::splat(64.0));
        let k = dpi * 0.8;
        let grid_w = (cell.x * k + 8.0 * dpi) * w.columns.max(1) as f32;
        let grid = commands.spawn((Node { flex_direction: FlexDirection::Row, flex_wrap: FlexWrap::Wrap, width: px(grid_w), column_gap: px(8.0 * dpi), row_gap: px(8.0 * dpi), max_height: px(420.0 * dpi), overflow: Overflow::scroll_y(), ..default() }, ScrollPosition::default(), ChildOf(col))).id();
        for c in &w.cells {
            let slot = commands.spawn((Node { flex_direction: FlexDirection::Column, align_items: AlignItems::Center, width: px(cell.x * k), ..default() }, ChildOf(grid))).id();
            let holder = Node { width: px(cell.x * k), height: px(cell.y * k), flex_shrink: 0.0, ..default() };
            let Some((h, cb)) = spawn_widget(&mut commands, &ui, &theme, ICON_BUTTON, Some(slot), Some(holder), k, sf) else { continue };
            bind_icon(&mut commands, &ui, &theme, &cb, &c.item, c.count, w.selected.as_ref() == Some(&c.id));
            // A content-pack icon replaces the item's own once this client has it (§5.6 fallback:
            // the HL icon above).
            if let (Some(idx), Some(p), Some(e)) = (w.icons.get(&c.id), pack_images.as_deref(), cb.get("TheImage")) {
                match p.get(*idx) {
                    Some(img) => super::build::set_image(&mut commands, e, img),
                    None => p.want(*idx),
                }
            }
            if let (Some(e), Some(r)) = (cb.get("Outline"), c.rarity) {
                set_tint(&mut commands, e, rarity_color(&theme, r, "Outline"));
            }
            let enabled = c.enabled && !w.disabled.contains(&c.id);
            if enabled {
                if let Some(btn) = cb.get("TheButton").or_else(|| cb.get("theButton")) {
                    commands.entity(btn).insert(PAct::Cell(c.id.clone()));
                } else {
                    commands.entity(h).insert((Button, PAct::Cell(c.id.clone())));
                }
            } else {
                set_opacity(&mut commands, h, 0.4);
            }
            let label = w.labels.get(&c.id).map(|t| text(&ui, t)).or_else(|| c.price.map(|p| format!("{p} G"))).unwrap_or_else(|| ui.item_name(&c.item).map(str::to_owned).unwrap_or_else(|| crate::inventory::display_label(&c.item)));
            commands.spawn((theme.text(label, 12.0 * dpi, if c.price.is_some() { theme.gold } else { theme.text }, FontRole::Body), ChildOf(slot)));
        }
    }
    // Text field.
    if let Some((_, ph, _, value)) = &w.input {
        let fs = desired_size(&ui, INPUT);
        let (fw, fh) = (if fs.x >= 200.0 { fs.x.min(520.0) } else { 500.0 }, fs.y.max(60.0));
        let holder = Node { width: px(fw * dpi), height: px(fh * dpi), flex_shrink: 0.0, ..default() };
        if let Some((_, ib)) = spawn_widget(&mut commands, &ui, &theme, INPUT, Some(col), Some(holder), dpi, sf) {
            if let Some(e) = ib.get("inputText") {
                let empty = value.is_empty() && !w.focused;
                set_text(&mut commands, e, if empty { text(&ui, ph) } else { format!("{value}{}", if w.focused { "_" } else { "" }) });
                if empty {
                    set_tint(&mut commands, e, theme.dim);
                }
                let (top, inset) = (((fh - 38.4) * 0.5).max(0.0) * dpi, 16.0 * dpi);
                commands.entity(e).queue(move |mut ew: EntityWorldMut| {
                    if let Some(mut n) = ew.get_mut::<Node>() {
                        n.top = px(top);
                        n.bottom = Val::Auto;
                        n.height = Val::Auto;
                        n.left = px(inset);
                        n.right = px(inset);
                    }
                });
            }
            if let Some(e) = ib.get("inputButton") {
                commands.entity(e).insert(PAct::Focus);
            }
        }
    }
    // Buttons: the confirm's own, else Close.
    let buttons: Vec<(String, String)> = if w.buttons.is_empty() { vec![("close".into(), ui.loc("Close").unwrap_or("Close").to_owned())] } else { w.buttons.iter().map(|(id, t)| (id.clone(), text(&ui, t))).collect() };
    let row = commands.spawn((Node { flex_direction: FlexDirection::Row, column_gap: px(8.0 * dpi), margin: UiRect::top(px(6.0 * dpi)), ..default() }, ChildOf(col))).id();
    for (i, (id, label)) in buttons.iter().enumerate() {
        let bw = (label.chars().count() as f32 * 11.0 + 90.0).max(170.0);
        let holder = Node { width: px(bw * dpi), height: px(54.0 * dpi), flex_shrink: 0.0, ..default() };
        let Some((h, bb)) = spawn_widget(&mut commands, &ui, &theme, BUTTON, Some(row), Some(holder), dpi, sf) else { continue };
        if let Some(e) = bb.get("TheText") {
            set_text(&mut commands, e, label.to_uppercase());
            if i == 0 {
                set_tint(&mut commands, e, theme.gold);
            }
        }
        if w.disabled.contains(id) {
            set_opacity(&mut commands, h, 0.4);
        } else if let Some(e) = bb.get("TheButton") {
            commands.entity(e).insert(PAct::Button(id.clone()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn systems_initialise() {
        let mut world = World::new();
        let mut s = Schedule::default();
        s.add_systems((receive, beacons, typing, clicks, render, esc_closes));
        s.initialize(&mut world).unwrap();
    }

    /// F8: the plugin name is cleaned and capped on arrival, and a beacon's floats are checked.
    #[test]
    fn plugin_messages_are_cleaned() {
        let mut m = PluginUi::Toast { text: Text::lit("hi"), plugin: format!("evil\u{202e}\n{}", "p".repeat(500)) };
        clean(&mut m);
        let PluginUi::Toast { plugin, .. } = m else { unreachable!() };
        assert!(plugin.starts_with("evil p") && plugin.chars().count() == limits::LABEL_CHARS);
        let mut b = PluginUi::BeaconSet { id: "x".repeat(1000), pos: Vec3::new(f32::NAN, 0.0, 0.0), follow: None, label: Text::lit(""), icon: Default::default(), max_distance: Some(f32::INFINITY), ttl_secs: Some(f32::NAN), plugin: "p".into() };
        clean(&mut b);
        let PluginUi::BeaconSet { id, pos, max_distance, ttl_secs, .. } = b else { unreachable!() };
        assert_eq!((id.chars().count(), pos, max_distance, ttl_secs), (limits::LABEL_CHARS * 2, Vec3::ZERO, None, None));
        assert_eq!(Text::lit("a\u{1b}[2Jb\u{200b}").clamped(limits::TITLE_CHARS), Text::lit("a[2Jb"));
    }

    fn win(id: &str) -> Win {
        Win { id: id.into(), plugin: "p".into(), title: Text::lit("t"), body: None, cells: vec![], columns: 1, input: None, buttons: vec![], disabled: HashSet::new(), labels: HashMap::new(), icons: HashMap::new(), selected: None, focused: false, frame: Frame::Popup }
    }

    /// At most `OPEN_WINDOWS`; a reopened id replaces its old window.
    #[test]
    fn windows_are_capped_and_replaced() {
        let mut st = PluginUiState::default();
        for id in ["a", "b", "c", "b"] {
            open_win(&mut st, win(id));
        }
        let ids: Vec<&str> = st.wins.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, ["c", "b"]);
    }
}
