//! The collection log screen (docs/design/collectibles.md "Collection log"): `L` opens a simple
//! HL-themed panel listing how many of each collectible this player has found/looted, built from
//! `crate::ui_theme` the same way the Floo map screen is (`floo::map_ui`) — a much smaller screen
//! (totals, not a browsable per-item list) since this is the first pass; see the design doc's
//! "Not done / known gaps". A short toast banner (top-centre, auto-hides) shows new finds.

use bevy::prelude::*;

use super::progress::{Announce, Progress};
use crate::{
    camera::InputBlocked,
    ui_theme::{self, FontRole, UiTheme},
};

/// Every kind the log shows a row for, in display order (docs/design/collectibles.md's table).
const KINDS: [(&str, &str); 5] =
    [("field_guide_page", "Field Guide pages"), ("moth_painting", "Moth paintings"), ("astronomy_table", "Astronomy tables"), ("demiguise_statue", "Demiguise statues"), ("balloon", "Balloons popped")];

#[derive(Resource, Default)]
pub struct LogState {
    pub open: bool,
}

#[derive(Component)]
pub(super) struct LogRoot;

pub fn build_root(mut commands: Commands) {
    commands.spawn((
        LogRoot,
        Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), display: Display::None, justify_content: JustifyContent::Center, align_items: AlignItems::Center, ..default() },
        BackgroundColor(Color::BLACK.with_alpha(0.6)),
        GlobalZIndex(500),
    ));
}

/// `L` toggles the screen (and `Escape` closes it, matching the map screen).
pub(super) fn toggle(keys: Res<ButtonInput<KeyCode>>, mut state: ResMut<LogState>, mut root: Query<&mut Node, With<LogRoot>>, mut blocked: ResMut<InputBlocked>) {
    // With HL's real screens on, `L` opens HL's collections page (`crate::hlui::collections`).
    if crate::hlui::enabled() && !state.open {
        return;
    }
    if keys.just_pressed(crate::bindings::key(crate::bindings::Act::Collections)) {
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

/// Rebuilds the panel whenever it's open and progress changed (cheap: a handful of text rows;
/// same "despawn + respawn under root" approach as `floo::map_ui::rebuild`).
pub(super) fn rebuild(state: Res<LogState>, progress: Res<Progress>, theme: Res<UiTheme>, root: Query<Entity, With<LogRoot>>, children: Query<&Children>, mut commands: Commands) {
    if !state.open || !(state.is_changed() || progress.is_changed()) {
        return;
    }
    let Ok(root) = root.single() else { return };
    if let Ok(kids) = children.get(root) {
        for &k in kids {
            commands.entity(k).despawn();
        }
    }
    let panel = ui_theme::spawn_panel(&mut commands, root, &theme, Node { flex_direction: FlexDirection::Column, width: px(440), padding: UiRect::all(px(20)), row_gap: px(6), ..default() });
    commands.entity(panel).with_children(|b| {
        b.spawn(theme.text("Collection Log", 22.0, theme.gold, FontRole::Header));
        b.spawn(Node { height: px(10), ..default() });
        for (wire, label) in KINDS {
            let n = progress.count(wire);
            b.spawn((
                Node { flex_direction: FlexDirection::Row, justify_content: JustifyContent::SpaceBetween, ..default() },
                children![theme.text(label, 16.0, theme.text, FontRole::Body), theme.text(format!("{n}"), 16.0, theme.gold, FontRole::Body)],
            ));
        }
        let looted = progress.looted.len();
        b.spawn((
            Node { flex_direction: FlexDirection::Row, justify_content: JustifyContent::SpaceBetween, margin: UiRect::top(px(6)), ..default() },
            children![theme.text("Chests looted", 16.0, theme.text, FontRole::Body), theme.text(format!("{looted}"), 16.0, theme.gold, FontRole::Body)],
        ));
        b.spawn(Node { height: px(10), ..default() });
        b.spawn(theme.text("L to close", 12.0, theme.dim, FontRole::BodyItalic));
    });
}

// ---------------------------------------------------------------------------
// Toast banner
// ---------------------------------------------------------------------------

#[derive(Component)]
struct ToastRoot;
#[derive(Component)]
pub(super) struct ToastText;
#[derive(Resource, Default)]
pub(super) struct ToastTimer(f32);

pub fn build_toast(mut commands: Commands) {
    let root = commands
        .spawn((ToastRoot, Node { position_type: PositionType::Absolute, top: percent(14), left: px(0), right: px(0), justify_content: JustifyContent::Center, ..default() }, GlobalZIndex(400)))
        .id();
    commands.spawn((ToastText, ChildOf(root), Node { padding: UiRect::axes(px(16), px(8)), display: Display::None, ..default() }, BackgroundColor(Color::BLACK.with_alpha(0.75))));
}

/// Shows the newest `Announce` for a few seconds (several finds in a row just restart the timer).
#[allow(clippy::too_many_arguments)]
pub(super) fn toast(
    mut events: MessageReader<Announce>,
    mut timer: ResMut<ToastTimer>,
    time: Res<Time>,
    theme: Res<UiTheme>,
    mut text: Query<(Entity, &mut Node), With<ToastText>>,
    children: Query<&Children>,
    mut commands: Commands,
    hl: Option<MessageWriter<crate::hlui::notify::HlNotify>>,
) {
    let Ok((e, mut node)) = text.single_mut() else { return };
    // With HL's screens on, finds go to HL's own notification strip (authenticity pass).
    if let Some(mut hl) = hl.filter(|_| crate::hlui::enabled()) {
        for Announce(msg) in events.read() {
            hl.write(crate::hlui::notify::HlNotify { item: None, header: msg.clone(), count: 0 });
        }
        return;
    }
    if let Some(Announce(msg)) = events.read().last() {
        if let Ok(kids) = children.get(e) {
            for &k in kids {
                commands.entity(k).despawn();
            }
        }
        commands.entity(e).with_children(|b| {
            b.spawn(theme.text(msg.clone(), 18.0, theme.gold, FontRole::Body));
        });
        node.display = Display::Flex;
        timer.0 = 3.0;
    } else if timer.0 > 0.0 {
        timer.0 -= time.delta_secs();
        if timer.0 <= 0.0 {
            node.display = Display::None;
        }
    }
}
