//! HL's character creator frame (`UI_BP_AvatarCreator`) for our creator
//! (`crate::appearance::creator`): HL's section header (title over the gold-leaf curl divider),
//! HL's nav bar of `UI_BP_NavBarButton`s for the tabs (with HL's `UI_BP_NavBarBracket`s), HL's
//! `UI_BP_MenuTextButton`s for the actions and HL's legend bar.
//!
//! A page's content area mixes three kinds of control, exactly as HL's own
//! `UI_BP_CharCreator_*` pages do (`openhl assets ui dump`, 2026-10-02): plain rows
//! (`UI_BP_SettingsDropDownButton`: label, value, gold arrow; the left / right half of a row
//! steps back / forward — opacity sliders, pronoun, voice, heritage, name...), icon grids
//! (`hlui::creator_grid`: body preset, face/eyebrow shape, hairstyle, scars & markings, glasses,
//! gear, dyes) and the dedicated house step (`hlui::house`). [`spawn_frame`] draws the chrome
//! and hands back an empty content column; the creator fills it field by field with
//! [`spawn_row`] / `creator_grid::spawn_grid` / `house::spawn` in HL's own per-page order, then
//! [`spawn_footer`] closes the page with the action buttons and legend.
//!
//! The creator owns behaviour: every spawn function appends the clickable entities (with what
//! each does) to the caller's click list; the creator attaches its own actions to them.

use bevy::input::mouse::{MouseScrollUnit, MouseWheel};
use bevy::prelude::*;
use bevy::ui::{RelativeCursorPosition, ScrollPosition};
use bevy::window::PrimaryWindow;

use super::HlUi;
use super::build::{set_shown, set_text, set_tint, spawn_widget};
use crate::ui_theme::UiTheme;

pub const AVATAR_CREATOR: &str = "UI_BP_AvatarCreator";
pub const ROW: &str = "UI_BP_SettingsDropDownButton";
pub const TAB: &str = "UI_BP_NavBarButton";
pub const ACTION: &str = "UI_BP_MenuTextButton";
pub const LEGEND_ITEM: &str = "UI_BP_LegendItem";

/// One option row: label, current value, optional colour swatch.
pub struct CreatorRow {
    pub label: String,
    pub value: String,
    pub swatch: Option<Color>,
}

/// What a clickable part of the panel does (the creator maps these to its own actions).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CreatorClick {
    Tab(usize),
    /// A row's left/right half: step field `.0` by `.1`.
    Step(usize, i32),
    /// A grid tile or house crest: set field `.0` directly to id/value `.1` (0 = "none" where a
    /// field allows it).
    Pick(usize, i32),
    /// The creator's action list, by index.
    Action(usize),
}

/// The chrome a filled page is built on: where to parent content, and the scale to build it at.
pub struct Frame {
    pub root: Entity,
    /// The content column under the nav bar — rows/grids/the house step are parented here in
    /// field order, each sizing itself; the column (and the panel behind it) grows to fit.
    pub col: Entity,
    /// rc162: where the action buttons go: pinned under the scrolling column (`col` itself with
    /// `OPENHL_CREATOR_LAYOUT=0`, where they scrolled away on long tabs).
    pub foot: Entity,
    /// The `UI_BP_AvatarCreator` instance itself (`spawn_footer` reaches its legend panel).
    pub inst: super::build::HlInstance,
    pub scale: f32,
    pub sf: f32,
}

/// The page's content column: taller pages (Complexion's twelve rows) scroll with the wheel.
#[derive(Component)]
pub struct ColScroll;

/// Wheel over the content column scrolls it — unless the cursor is over an icon grid, which
/// scrolls itself (`anim::scroll_wheel`), so the two never move together.
pub fn scroll_column(
    mut wheel: MessageReader<MouseWheel>,
    grids: Query<&RelativeCursorPosition, With<super::anim::HlScroll>>,
    mut cols: Query<(&RelativeCursorPosition, &mut ScrollPosition, &ComputedNode), With<ColScroll>>,
) {
    let mut dy = 0.0;
    for ev in wheel.read() {
        dy += match ev.unit {
            MouseScrollUnit::Line => ev.y * 48.0,
            MouseScrollUnit::Pixel => ev.y,
        };
    }
    if dy == 0.0 || grids.iter().any(|g| g.cursor_over()) {
        return;
    }
    for (cursor, mut pos, node) in &mut cols {
        if !cursor.cursor_over() {
            continue;
        }
        let max = (node.content_size.y - node.size.y).max(0.0) * node.inverse_scale_factor;
        pos.0.y = (pos.0.y - dy).clamp(0.0, max);
    }
}

/// A gold frame over a selected tile / crest (HL's own selected-state art is animation-driven
/// and stays invisible without its animation; this is the guaranteed marker).
pub fn spawn_selection_frame(commands: &mut Commands, theme: &UiTheme, on: Entity, scale: f32) {
    commands.spawn((
        Node { position_type: PositionType::Absolute, left: px(0), right: px(0), top: px(0), bottom: px(0), border: UiRect::all(px((3.0 * scale).max(2.0))), ..default() },
        BorderColor::all(theme.gold),
        ZIndex(30),
        ChildOf(on),
    ));
}

/// Requests every widget the panel draws (not the grid/house pages' own widgets — see
/// `creator_grid::ready` / `house::ready`, requested only once that page is open); true once
/// ready.
pub fn ready(ui: &mut HlUi) -> bool {
    let names = [AVATAR_CREATOR, ROW, TAB, ACTION, LEGEND_ITEM];
    for n in names {
        ui.request(n);
    }
    let keys = super::build::keys_ready(ui, &["R", "P", "Control", "S", "Tab"]);
    names.iter().all(|n| ui.ready(n).is_some()) && keys
}

/// `OPENHL_CREATOR_FIT=0`: rc83's creator layout (HL's nav-bar brackets over the outer tabs, icon
/// grids a fixed 180 units tall, cutting rows in half).
pub fn fit_on() -> bool {
    std::env::var("OPENHL_CREATOR_FIT").as_deref() != Ok("0")
}

/// rc162: HL's widgets in the creator get their designed size (a hex tile scaled to its grid cell, the action buttons
/// their own height, room under the last row): at 1280x720 the tiles overlapped and the Save / Back row was cut off at
/// the content column's edge. `OPENHL_CREATOR_LAYOUT=0`: as before.
pub fn layout_on() -> bool {
    shared::social::env_on("OPENHL_CREATOR_LAYOUT")
}

/// rc162: an action button's height (design units): 54, or the button's own design height when taller.
pub fn action_height(desired_y: f32, on: bool) -> f32 {
    if on { desired_y.max(54.0) } else { 54.0 }
}

/// Spawns the frame (a full-screen root, `GlobalZIndex(10)`): header, nav bar and an empty
/// content column. `None` if HL's widgets aren't ready (the creator then draws its own).
pub fn spawn_frame(commands: &mut Commands, ui: &HlUi, theme: &UiTheme, win: &Query<&Window, With<PrimaryWindow>>, tabs: &[&str], tab: usize, clicks: &mut Vec<(Entity, CreatorClick)>) -> Option<Frame> {
    if [AVATAR_CREATOR, ROW, TAB, ACTION, LEGEND_ITEM].iter().any(|n| ui.ready(n).is_none()) {
        return None;
    }
    let (wsize, sf) = win.single().map(|w| (crate::shot::view_size(w), w.scale_factor())).unwrap_or((Vec2::new(1920.0, 1080.0), 1.0));
    let scale = ui.dpi_scale(wsize, sf);
    let root = commands.spawn((Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), ..default() }, GlobalZIndex(10), Name::new("HL creator panel"))).id();
    let (_, inst) = spawn_widget(commands, ui, theme, AVATAR_CREATOR, Some(root), None, scale, sf)?;
    if let Some(e) = inst.get("ScaleBox_3") {
        set_shown(commands, e, true);
    }
    for hide in ["creatorSwitcher", "burst1", "burst2", "backGlitter", "FinalizedButton", "letter"] {
        if let Some(e) = inst.get(hide) {
            set_shown(commands, e, false);
        }
    }
    if let Some(e) = inst.get("sectionText") {
        set_text(commands, e, ui.loc(&format!("CC_{}", tabs.get(tab).copied().unwrap_or(""))).unwrap_or(tabs.get(tab).copied().unwrap_or("")).to_uppercase());
    }
    // Tabs on HL's nav bar.
    if let Some(list) = inst.get("NavBarHorizontal/CategoryListH") {
        for (i, t) in tabs.iter().enumerate() {
            let node = Node { width: px(100.0 * scale), height: px(50.0 * scale), margin: UiRect::horizontal(px(2.0 * scale)), ..default() };
            let Some((_, b)) = spawn_widget(commands, ui, theme, TAB, Some(list), Some(node), scale * 0.8, sf) else { continue };
            if let Some(e) = b.get("TheText") {
                set_text(commands, e, t.to_uppercase());
                set_tint(commands, e, if i == tab { theme.gold } else { Color::WHITE });
            }
            for n in ["highlight", "highlightBack"] {
                if let Some(e) = b.get(n) {
                    set_shown(commands, e, i == tab);
                }
            }
            if let Some(e) = b.get("TheButton") {
                clicks.push((e, CreatorClick::Tab(i)));
            }
        }
    }
    // RC84 (owner: "the tab header art is misaligned with its frame"): HL's brackets sit at the
    // ends of a six-tab bar (its width is fixed when the widget is built); our ten tabs run under
    // them. The tabs stand alone instead.
    if fit_on() {
        for hide in ["leftBracket", "rightBracket"] {
            if let Some(e) = inst.get(hide) {
                set_shown(commands, e, false);
            }
        }
    }
    for hide in ["NavBarHorizontal/LeftButtonOverlay", "NavBarHorizontal/RightButtonOverlay"] {
        if let Some(e) = inst.get(hide) {
            set_shown(commands, e, false);
        }
    }
    // HL's content column holds its async icon-grid pages; ours sit in the same spot under the
    // nav bar (HL's page area starts 230 design units down, 60 in). A plain flex column: each
    // row/grid/house block sizes itself (grids and the house step fix their own height; rows are
    // a fixed 58 px), so the page grows to fit whatever the field list puts in it.
    // rc162: the page is a box (the same place and size) holding the scrolling column and, under it, the action row,
    // so Save is on screen on every tab whatever the page's length (Complexion and Gear scrolled it away at 1280x720,
    // Face cut it at 1920x1080).
    let pinned = layout_on();
    let page = commands
        .spawn((
            Node { position_type: PositionType::Absolute, left: px(60.0 * scale), top: px(230.0 * scale), flex_direction: FlexDirection::Column, width: px(640.0 * scale), max_height: px(640.0 * scale), padding: UiRect::bottom(px(16.0 * scale)), ..default() },
            ZIndex(5),
            ChildOf(root),
        ))
        .id();
    let col_node = if pinned {
        Node { flex_direction: FlexDirection::Column, row_gap: px(8.0 * scale), width: percent(100), flex_shrink: 1.0, min_height: px(0), overflow: Overflow::scroll_y(), ..default() }
    } else {
        Node { position_type: PositionType::Absolute, left: px(60.0 * scale), top: px(230.0 * scale), flex_direction: FlexDirection::Column, row_gap: px(8.0 * scale), width: px(640.0 * scale), max_height: px(640.0 * scale), overflow: Overflow::scroll_y(), ..default() }
    };
    let col = commands.spawn((col_node, ScrollPosition::default(), RelativeCursorPosition::default(), ColScroll, ZIndex(5), ChildOf(if pinned { page } else { root }))).id();
    let foot = if pinned { commands.spawn((Node { flex_direction: FlexDirection::Column, flex_shrink: 0.0, width: percent(100), ..default() }, ChildOf(page))).id() } else { col };
    Some(Frame { root, col, foot, inst, scale, sf })
}

/// Spawns one option row (`UI_BP_SettingsDropDownButton`) into the frame's content column at
/// field index `index`; pushes its left/right `Step` clicks.
#[allow(clippy::too_many_arguments)]
pub fn spawn_row(commands: &mut Commands, ui: &HlUi, theme: &UiTheme, frame: &Frame, index: usize, row: &CreatorRow, selected: bool, clicks: &mut Vec<(Entity, CreatorClick)>) {
    let (scale, sf) = (frame.scale, frame.sf);
    let holder = Node { width: percent(100), height: px(58.0 * scale), flex_shrink: 0.0, ..default() };
    let Some((h, b)) = spawn_widget(commands, ui, theme, ROW, Some(frame.col), Some(holder), scale, sf) else { return };
    if let Some(e) = b.get("ComboBox/titleText") {
        set_text(commands, e, row.label.trim().to_uppercase());
        if selected {
            set_tint(commands, e, theme.gold);
        }
    }
    if let Some(e) = b.get("ComboBox/ActiveItemHeaderText") {
        set_text(commands, e, row.value.clone());
    }
    if let (Some(c), Some(e)) = (row.swatch, b.get("ComboBox/Overlay_arrowL")) {
        commands.spawn((Node { position_type: PositionType::Absolute, right: px(46.0 * scale), width: px(26.0 * scale), height: px(26.0 * scale), align_self: AlignSelf::Center, ..default() }, BackgroundColor(c), ChildOf(e)));
    }
    // Left / right halves step back / forward.
    for (left, d) in [(true, -1), (false, 1)] {
        let half = commands
            .spawn((
                Button,
                Node { position_type: PositionType::Absolute, top: px(0), bottom: px(0), left: if left { px(0) } else { percent(50) }, width: percent(50), ..default() },
                ZIndex(20),
                ChildOf(h),
            ))
            .id();
        clicks.push((half, CreatorClick::Step(index, d)));
    }
}

/// A small caption line above a grid or the house step (those widgets have no inline label of
/// their own — `hlui::creator_grid`'s module doc explains why).
pub fn spawn_caption(commands: &mut Commands, theme: &UiTheme, frame: &Frame, text: &str) {
    commands.spawn((theme.text(text.to_uppercase(), 15.0 * frame.scale, theme.dim, crate::ui_theme::FontRole::Body), Node { flex_shrink: 0.0, margin: UiRect::top(px(4.0 * frame.scale)), ..default() }, ChildOf(frame.col)));
}

/// Closes the page: the action buttons and HL's legend bar of our key hints.
#[allow(clippy::too_many_arguments)]
pub fn spawn_footer(commands: &mut Commands, ui: &HlUi, theme: &UiTheme, frame: &Frame, actions: &[(String, bool)], hints: &[(&[&str], &str)], status: &str, clicks: &mut Vec<(Entity, CreatorClick)>) {
    let (scale, sf) = (frame.scale, frame.sf);
    let acts = commands.spawn((Node { flex_wrap: FlexWrap::Wrap, flex_shrink: 0.0, column_gap: px(10.0 * scale), row_gap: px(10.0 * scale), margin: UiRect::top(px(16.0 * scale)), ..default() }, ChildOf(frame.foot))).id();
    for (i, (label, primary)) in actions.iter().enumerate() {
        let w = (label.chars().count() as f32 * 11.0 + 90.0).max(200.0);
        let holder = Node { width: px(w * scale), height: px(action_height(super::build::desired_size(ui, ACTION).y, layout_on()) * scale), flex_shrink: 0.0, ..default() };
        let Some((_, b)) = spawn_widget(commands, ui, theme, ACTION, Some(acts), Some(holder), scale, sf) else { continue };
        if let Some(e) = b.get("TheText") {
            set_text(commands, e, label.to_uppercase());
            if *primary {
                set_tint(commands, e, theme.gold);
            }
        }
        if let Some(e) = b.get("TheButton") {
            clicks.push((e, CreatorClick::Action(i)));
        }
    }
    if !status.is_empty() {
        commands.spawn((theme.text(status.to_owned(), 16.0 * scale, theme.dim, crate::ui_theme::FontRole::Body), Node { flex_shrink: 0.0, margin: UiRect::top(px(8.0 * scale)), ..default() }, ChildOf(frame.foot)));
    }
    // HL's legend: our keys.
    if let Some(panel) = frame.inst.get("LegendBar/ParentLegendPanel") {
        for (key, label) in hints {
            if let Some((_, l)) = spawn_widget(commands, ui, theme, LEGEND_ITEM, Some(panel), Some(Node { margin: UiRect::horizontal(px(12.0 * scale)), ..default() }), scale, sf) {
                super::build::bind_legend(commands, ui, &l, key, label, scale);
            }
        }
    }
}
